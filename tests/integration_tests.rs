use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use http_body_util::BodyExt;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;
use uuid::Uuid;
use voxtray::api::build_router;
use voxtray::audio::resample::{decode_wav_to_16k_mono, encode_wav_16k_mono, resample_mono};
use voxtray::audio::vad::VadSegmenter;
use voxtray::config::{AppConfig, AudioConfig};
use voxtray::engine::AppEngine;
use voxtray::events::compute_hmac_sha256;
use voxtray::models::Speaker;
use voxtray::storage::Storage;

fn test_engine(auth_token: Option<String>) -> Arc<AppEngine> {
    let mut cfg = AppConfig::default();
    cfg.stt.provider = "mock".into();
    cfg.server.auth_token = auth_token;
    cfg.audio.capture_mic_default = false;
    cfg.audio.capture_system_default = false;
    let storage = Storage::open_in_memory().expect("in-memory sqlite");
    AppEngine::new(cfg, storage).expect("engine init")
}

fn synth_sine_wav(duration_ms: usize, freq_hz: f32) -> Vec<u8> {
    let sample_count = (16_000 * duration_ms) / 1000;
    let samples: Vec<f32> = (0..sample_count)
        .map(|i| {
            let t = i as f32 / 16_000.0;
            (2.0 * std::f32::consts::PI * freq_hz * t).sin() * 0.4
        })
        .collect();
    encode_wav_16k_mono(&samples).expect("encode wav")
}

#[test]
fn resample_and_wav_roundtrip() {
    // 1 second of 48kHz tone downsampled to 16kHz should yield ~16,000 samples.
    let src: Vec<f32> = (0..48_000)
        .map(|i| (2.0 * std::f32::consts::PI * 440.0 * (i as f32 / 48_000.0)).sin() * 0.5)
        .collect();
    let down = resample_mono(&src, 48_000, 16_000);
    assert!((down.len() as i32 - 16_000).abs() <= 2);

    let wav = encode_wav_16k_mono(&down).expect("wav encode");
    let decoded = decode_wav_to_16k_mono(&wav).expect("wav decode");
    assert_eq!(decoded.len(), down.len());
}

#[test]
fn vad_segments_speech_and_flushes_trailing_audio() {
    let cfg = AudioConfig {
        vad_rms_threshold: 0.02,
        vad_silence_ms: 400,
        vad_min_speech_ms: 200,
        vad_max_chunk_ms: 10_000,
        vad_pre_roll_ms: 100,
        ..Default::default()
    };
    let sid = Uuid::new_v4();
    let mut vad = VadSegmenter::new(sid, Speaker::Remote, &cfg, Some("en".into()));

    // 300ms silence -> 500ms tone -> 500ms silence -> should emit 1 segment
    let silence = vec![0.0f32; 16_000 * 3 / 10];
    let speech: Vec<f32> = (0..8_000)
        .map(|i| (i as f32 * 0.08).sin() * 0.25)
        .collect();
    let trailing_silence = vec![0.0f32; 8_000];

    let (e1, _, _) = vad.push_samples(&silence);
    assert!(e1.is_empty());
    let (e2, _, speaking) = vad.push_samples(&speech);
    assert!(e2.is_empty());
    assert!(speaking);
    let (e3, _, _) = vad.push_samples(&trailing_silence);
    assert_eq!(e3.len(), 1);
    assert_eq!(e3[0].speaker, Speaker::Remote);
    assert!(e3[0].samples.len() >= 8_000);

    // Second utterance without trailing silence -> flushed on stop
    let (e4, _, _) = vad.push_samples(&speech);
    assert!(e4.is_empty());
    let flushed = vad.flush().expect("expected flushed trailing utterance");
    assert_eq!(flushed.speaker, Speaker::Remote);
}

#[test]
fn vad_handles_long_quiet_multi_utterance_and_short_trailing_flush() {
    // Reproduces a real laptop mic with room noise (~0.003 RMS), a louder first phrase,
    // followed by quieter phrases across 20+ seconds and a short trailing word (~120ms) right before stop.
    let cfg = AudioConfig::default();
    let sid = Uuid::new_v4();
    let mut vad = VadSegmenter::new(sid, Speaker::Me, &cfg, Some("en".into()));

    let room_noise = |ms: usize| -> Vec<f32> {
        let n = (16_000 * ms) / 1000;
        (0..n).map(|i| (i as f32 * 0.13).sin() * 0.0025).collect()
    };
    let voice = |ms: usize, amp: f32| -> Vec<f32> {
        let n = (16_000 * ms) / 1000;
        (0..n).map(|i| (i as f32 * 0.09).sin() * amp).collect()
    };

    let mut total_emitted = Vec::new();
    // 2s room noise -> 3s louder phrase -> 1.5s pause -> 4s quieter phrase -> 1.5s pause -> 4s quieter phrase -> 1.5s pause -> 120ms trailing word ("Then.") -> immediate stop
    for chunk in [
        room_noise(2000),
        voice(3000, 0.08),
        room_noise(1500),
        voice(4000, 0.015),
        room_noise(1500),
        voice(4000, 0.014),
        room_noise(1500),
        voice(120, 0.015),
    ] {
        let (segs, _, _) = vad.push_samples(&chunk);
        total_emitted.extend(segs);
    }
    if let Some(tail) = vad.flush() {
        total_emitted.push(tail);
    }

    assert_eq!(
        total_emitted.len(),
        4,
        "expected all 3 utterances plus short trailing word flushed on stop, got {}",
        total_emitted.len()
    );
    assert!(total_emitted.last().unwrap().start_ms >= 16_000);
}

#[tokio::test]
async fn full_api_lifecycle_fts_search_and_export_formats() {
    let engine = test_engine(None);
    let app = build_router(engine.clone());

    // 1. Health check
    let resp = app
        .clone()
        .oneshot(Request::get("/api/v1/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // 2. Start recording session
    let start_body = serde_json::json!({
        "title": "Q4 Architecture Review",
        "tags": ["engineering", "review"],
        "capture_mic": false,
        "capture_system": false
    });
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/v1/recording/start")
                .header("content-type", "application/json")
                .body(Body::from(start_body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let started: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let session_id = started["session"]["id"].as_str().unwrap().to_string();

    // 3. Add dual-channel segments (Me + Remote) and upload a WAV clip
    let seg_me = serde_json::json!({
        "speaker": "me",
        "text": "Let's deploy the updated release daemon by Friday.",
        "start_ms": 1000,
        "end_ms": 4200
    });
    let resp = app
        .clone()
        .oneshot(
            Request::post(format!("/api/v1/sessions/{session_id}/segments"))
                .header("content-type", "application/json")
                .body(Body::from(seg_me.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);

    let seg_remote = serde_json::json!({
        "speaker": "remote",
        "text": "Sounds great, make sure the Kubernetes budget stays under two thousand dollars.",
        "start_ms": 5000,
        "end_ms": 9500
    });
    let resp = app
        .clone()
        .oneshot(
            Request::post(format!("/api/v1/sessions/{session_id}/segments"))
                .header("content-type", "application/json")
                .body(Body::from(seg_remote.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);

    // Transcribe raw WAV clip into the same session using mock STT
    let wav_bytes = synth_sine_wav(500, 440.0);
    let resp = app
        .clone()
        .oneshot(
            Request::post(format!(
                "/api/v1/sessions/{session_id}/transcribe?speaker=remote"
            ))
            .header("content-type", "audio/wav")
            .body(Body::from(wav_bytes))
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);

    // 4. Verify FTS5 search with speaker filtering
    let resp = app
        .clone()
        .oneshot(
            Request::get("/api/v1/search?q=Kubernetes+budget&speaker=remote")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let search_json: serde_json::Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(search_json["count"], 1);
    assert_eq!(search_json["hits"][0]["segment"]["speaker"], "remote");

    // 5. Verify recent transcript window endpoint
    let resp = app
        .clone()
        .oneshot(
            Request::get("/api/v1/context/recent?minutes=10&format=text")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let recent_txt = String::from_utf8(
        resp.into_body().collect().await.unwrap().to_bytes().to_vec(),
    )
    .unwrap();
    assert!(recent_txt.contains("Me: Let's deploy the updated release daemon"));
    assert!(recent_txt.contains("Remote: Sounds great, make sure the Kubernetes budget"));

    // 6. Export Markdown and SRT transcripts
    let resp = app
        .clone()
        .oneshot(
            Request::get(format!("/api/v1/sessions/{session_id}/transcript?format=markdown"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let md = String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert!(md.contains("# Q4 Architecture Review"));
    assert!(md.contains("**[00:00:01] Me**"));

    let resp = app
        .clone()
        .oneshot(
            Request::get(format!("/api/v1/sessions/{session_id}/transcript?format=srt"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let srt = String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert!(srt.contains("00:00:01,000 --> 00:00:04,200"));

    // 7. Stop recording and verify full transcript is returned
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/v1/recording/stop")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let stopped: serde_json::Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(stopped["session"]["status"], "stopped");
    assert_eq!(stopped["segments"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn bearer_auth_protects_api_routes() {
    let engine = test_engine(Some("super-secret-local-token".into()));
    let app = build_router(engine);

    // Health remains open
    let resp = app
        .clone()
        .oneshot(Request::get("/api/v1/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Protected route without token -> 401
    let resp = app
        .clone()
        .oneshot(Request::get("/api/v1/status").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // Protected route with valid Bearer token -> 200
    let resp = app
        .clone()
        .oneshot(
            Request::get("/api/v1/status")
                .header("Authorization", "Bearer super-secret-local-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn webhook_push_delivers_hmac_signed_events() {
    type CapturedHooks = Arc<Mutex<Vec<(String, String, Vec<u8>)>>>;
    let received: CapturedHooks = Arc::new(Mutex::new(Vec::new()));
    let recv_clone = received.clone();

    let hook_app = Router::new().route(
        "/voxtray-hook",
        post(move |headers: axum::http::HeaderMap, body: axum::body::Bytes| {
            let store = recv_clone.clone();
            async move {
                let ev = headers
                    .get("x-voxtray-event")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                let sig = headers
                    .get("x-voxtray-signature-256")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                store.lock().unwrap().push((ev, sig, body.to_vec()));
                Json(serde_json::json!({ "ok": true }))
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hook_addr = listener.local_addr().unwrap();
    let hook_server = tokio::spawn(async move {
        axum::serve(listener, hook_app).await.unwrap();
    });

    let engine = test_engine(None);
    let app = build_router(engine.clone());

    let secret = "voxtray-hmac-secret";
    let reg_body = serde_json::json!({
        "url": format!("http://{hook_addr}/voxtray-hook"),
        "secret": secret,
        "events": ["segment.created", "session.ended"]
    });
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/v1/webhooks")
                .header("content-type", "application/json")
                .body(Body::from(reg_body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);

    // Start session, add segment, stop session -> should push 2 signed webhooks
    let started = engine
        .start_recording(voxtray::models::StartRecordingRequest {
            title: Some("Webhook Delivery Test".into()),
            capture_mic: Some(false),
            capture_system: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();

    engine
        .append_segment(
            started.session.id,
            Speaker::Me,
            "Remember to email Alice the design deck tomorrow.".into(),
            Some(0),
            Some(2500),
        )
        .unwrap();

    engine.stop_recording().await.unwrap();

    // Wait briefly for async webhook fan-out
    for _ in 0..30 {
        if received.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    let items = received.lock().unwrap();
    assert!(
        items.len() >= 2,
        "expected at least 2 webhook events, got {}",
        items.len()
    );
    for (ev_name, sig_hdr, raw_body) in items.iter() {
        assert!(ev_name == "segment.created" || ev_name == "session.ended");
        let expected_sig = format!("sha256={}", compute_hmac_sha256(secret, raw_body));
        assert_eq!(sig_hdr, &expected_sig, "HMAC-SHA256 signature mismatch");
    }

    // Verify delivery audit records in SQLite
    let deliveries = engine.storage.list_webhook_deliveries(10).unwrap();
    assert!(deliveries.len() >= 2);
    assert!(deliveries.iter().all(|d| d.success));

    hook_server.abort();
}

#[tokio::test]
async fn live_websocket_and_sse_streams_receive_realtime_segments() {
    use futures_util::{SinkExt, StreamExt};

    let engine = test_engine(None);
    let app = build_router(engine.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    // Connect WebSocket client
    let ws_url = format!("ws://{addr}/api/v1/stream/ws");
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .expect("ws connect");

    // Expect initial `connected` snapshot message
    let first = ws.next().await.unwrap().unwrap().into_text().unwrap();
    let first_json: serde_json::Value = serde_json::from_str(&first).unwrap();
    assert_eq!(first_json["event"], "connected");

    // Send ping command over WS
    ws.send(tokio_tungstenite::tungstenite::Message::Text(
        r#"{"cmd":"ping"}"#.into(),
    ))
    .await
    .unwrap();
    let pong = ws.next().await.unwrap().unwrap().into_text().unwrap();
    assert!(pong.contains("pong"));

    // Connect SSE client concurrently
    let sse_url = format!("http://{addr}/api/v1/stream/sse");
    let sse_resp = reqwest::Client::new()
        .get(&sse_url)
        .send()
        .await
        .expect("sse connect");
    assert_eq!(sse_resp.status(), reqwest::StatusCode::OK);
    let mut sse_stream = sse_resp.bytes_stream();

    // Emit live session + segment
    let started = engine
        .start_recording(voxtray::models::StartRecordingRequest {
            title: Some("Live Stream Test".into()),
            capture_mic: Some(false),
            capture_system: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();

    engine
        .append_segment(
            started.session.id,
            Speaker::Remote,
            "Please share the updated roadmap before Friday.".into(),
            Some(0),
            Some(2000),
        )
        .unwrap();

    // Verify WebSocket received both session.started and segment.created
    let mut ws_got_segment = false;
    for _ in 0..4 {
        if let Ok(Some(Ok(msg))) =
            tokio::time::timeout(std::time::Duration::from_secs(2), ws.next()).await
        {
            let txt = msg.into_text().unwrap_or_default();
            if txt.contains("segment.created") && txt.contains("updated roadmap") {
                ws_got_segment = true;
                break;
            }
        }
    }
    assert!(ws_got_segment, "WebSocket client did not receive live segment");

    // Verify SSE stream received the live segment event too
    let mut sse_buf = String::new();
    for _ in 0..5 {
        if let Ok(Some(Ok(chunk))) =
            tokio::time::timeout(std::time::Duration::from_secs(2), sse_stream.next()).await
        {
            sse_buf.push_str(&String::from_utf8_lossy(&chunk));
            if sse_buf.contains("segment.created") && sse_buf.contains("updated roadmap") {
                break;
            }
        }
    }
    assert!(
        sse_buf.contains("segment.created") && sse_buf.contains("updated roadmap"),
        "SSE stream did not receive live segment: {sse_buf}"
    );

    // Verify runtime local TinyASR config update via PATCH /api/v1/config/stt
    let resp = reqwest::Client::new()
        .patch(format!("http://{addr}/api/v1/config/stt"))
        .json(&serde_json::json!({
            "language": "hi",
            "hotwords": ["VoxTray", "Kubernetes"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["stt"]["language"], "hi");
    assert_eq!(body["stt"]["tinyasr"]["model_pack"], "hi-mr-ur");

    engine.stop_recording().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn mcp_http_tools_resources_prompts_work_end_to_end() {
    let engine = test_engine(None);
    let app = build_router(engine.clone());

    let post_mcp = |payload: serde_json::Value| {
        let router = app.clone();
        async move {
            let resp = router
                .oneshot(
                    Request::post("/mcp")
                        .header("content-type", "application/json")
                        .body(Body::from(payload.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = resp.status();
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            (status, bytes)
        }
    };

    // 1. Initialize handshake
    let (status, bytes) = post_mcp(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "test-client", "version": "1.0" } }
    }))
    .await;
    assert_eq!(status, StatusCode::OK);
    let init: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(init["result"]["serverInfo"]["name"], "voxtray");

    // 2. Notification returns 202 Accepted with empty body
    let (status, _) = post_mcp(serde_json::json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    }))
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    // 3. List tools
    let (status, bytes) = post_mcp(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list"
    }))
    .await;
    assert_eq!(status, StatusCode::OK);
    let tools: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let tool_names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(tool_names.contains(&"voxtray_start_recording"));
    assert!(tool_names.contains(&"voxtray_get_recent_context"));
    assert!(tool_names.contains(&"voxtray_search_transcripts"));
    assert!(tool_names.contains(&"voxtray_manage_webhooks"));

    // 4. Call voxtray_start_recording via MCP
    let (status, bytes) = post_mcp(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "voxtray_start_recording",
            "arguments": {
                "title": "MCP Standup",
                "capture_mic": false,
                "capture_system": false
            }
        }
    }))
    .await;
    assert_eq!(status, StatusCode::OK);
    let started_resp: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let started_text = started_resp["result"]["content"][0]["text"].as_str().unwrap();
    let started_json: serde_json::Value = serde_json::from_str(started_text).unwrap();
    let sid = Uuid::parse_str(started_json["session"]["id"].as_str().unwrap()).unwrap();

    // Inject utterances from both sides
    engine
        .append_segment(sid, Speaker::Me, "Let's ship the MCP server today.".into(), Some(0), Some(1500))
        .unwrap();
    engine
        .append_segment(sid, Speaker::Remote, "Agreed, clients can query recent transcripts directly.".into(), Some(2000), Some(4500))
        .unwrap();

    // 5. Call voxtray_search_transcripts via MCP
    let (_, bytes) = post_mcp(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": {
            "name": "voxtray_search_transcripts",
            "arguments": { "query": "recent transcripts", "speaker": "remote" }
        }
    }))
    .await;
    let search_resp: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let search_text = search_resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(search_text.contains("clients can query recent transcripts directly"));

    // 6. Read MCP Resource `voxtray://sessions/current`
    let (_, bytes) = post_mcp(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "resources/read",
        "params": { "uri": "voxtray://sessions/current" }
    }))
    .await;
    let res_resp: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let res_text = res_resp["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(res_text.contains("Me: Let's ship the MCP server today."));
    assert!(res_text.contains("Remote: Agreed, clients can query recent transcripts directly."));

    // 7. Get MCP Prompt `recent_recap`
    let (_, bytes) = post_mcp(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 6,
        "method": "prompts/get",
        "params": { "name": "recent_recap", "arguments": { "minutes": 10 } }
    }))
    .await;
    let prompt_resp: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let prompt_text = prompt_resp["result"]["messages"][0]["content"]["text"].as_str().unwrap();
    assert!(prompt_text.contains("MCP Standup"));

    // 8. Stop recording via MCP
    let (_, bytes) = post_mcp(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "tools/call",
        "params": { "name": "voxtray_stop_recording", "arguments": {} }
    }))
    .await;
    let stop_resp: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let stop_text = stop_resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(stop_text.contains("\"status\": \"stopped\""));
}

#[tokio::test]
async fn viewer_html_and_audio_range_streaming_work() {
    let token = "viewer-secret-token".to_string();
    let engine = test_engine(Some(token.clone()));
    let app = build_router(engine.clone());

    // 1. Root `/` and `/ui` serve the embedded offline HTML viewer without requiring auth header
    for path in ["/", "/ui"] {
        let resp = app
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let ct = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(ct.contains("text/html"));
        let body = String::from_utf8(
            resp.into_body().collect().await.unwrap().to_bytes().to_vec(),
        )
        .unwrap();
        assert!(body.contains("VoxTray"));
        assert!(body.contains("/api/v1/sessions"));
    }

    // 2. Root `/` with `Accept: application/json` returns the JSON API index
    let resp = app
        .clone()
        .oneshot(
            Request::get("/")
                .header("accept", "application/json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let idx: serde_json::Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(idx["name"], "VoxTray");

    // 3. Create a session with real primary + companion `_remote.wav` files on disk
    let tmp_dir = std::env::temp_dir().join(format!("voxtray-audio-test-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let sid = Uuid::new_v4();
    let primary_wav_path = tmp_dir.join(format!("{sid}.wav"));
    let remote_wav_path = tmp_dir.join(format!("{sid}_remote.wav"));
    let primary_bytes = synth_sine_wav(500, 440.0);
    let remote_bytes = synth_sine_wav(400, 660.0);
    std::fs::write(&primary_wav_path, &primary_bytes).unwrap();
    std::fs::write(&remote_wav_path, &remote_bytes).unwrap();

    let session = voxtray::models::Session {
        id: sid,
        title: "Dual-Channel Audio Playback Test".into(),
        source: "test".into(),
        status: voxtray::models::SessionStatus::Stopped,
        provider: "mock".into(),
        started_at: chrono::Utc::now(),
        ended_at: Some(chrono::Utc::now()),
        audio_path: Some(primary_wav_path.to_string_lossy().to_string()),
        tags: vec!["playback".into()],
        metadata: Default::default(),
        segment_count: 0,
    };
    engine.storage.create_session(&session).unwrap();

    // 4. GET /api/v1/sessions/{id} reports both primary & remote audio available
    let resp = app
        .clone()
        .oneshot(
            Request::get(format!("/api/v1/sessions/{sid}"))
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let detail: serde_json::Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(detail["audio_available"]["primary"], true);
    assert_eq!(detail["audio_available"]["remote"], true);

    // 5. Audio endpoint rejects unauthenticated request
    let resp = app
        .clone()
        .oneshot(
            Request::get(format!("/api/v1/sessions/{sid}/audio"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // 6. Full WAV stream (200 OK) via ?token=... (how <audio src> authenticates)
    let resp = app
        .clone()
        .oneshot(
            Request::get(format!("/api/v1/sessions/{sid}/audio?token={token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers().get("content-type").unwrap(), "audio/wav");
    assert_eq!(resp.headers().get("accept-ranges").unwrap(), "bytes");
    let got_full = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(got_full.as_ref(), primary_bytes.as_slice());

    // 7. Partial Range request (206 Partial Content) for seeking
    let resp = app
        .clone()
        .oneshot(
            Request::get(format!("/api/v1/sessions/{sid}/audio?token={token}"))
                .header("range", "bytes=0-43")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        resp.headers().get("content-range").unwrap(),
        &format!("bytes 0-43/{}", primary_bytes.len())
    );
    let got_hdr = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(got_hdr.as_ref(), &primary_bytes[0..44]);

    // 8. Companion remote channel & download header
    let resp = app
        .clone()
        .oneshot(
            Request::get(format!(
                "/api/v1/sessions/{sid}/audio?channel=remote&download=true&token={token}"
            ))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let cd = resp
        .headers()
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(cd.contains("attachment") && cd.contains("_remote.wav"));
    let got_remote = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(got_remote.as_ref(), remote_bytes.as_slice());

    // 9. Out-of-bounds range returns 416
    let resp = app
        .clone()
        .oneshot(
            Request::get(format!("/api/v1/sessions/{sid}/audio?token={token}"))
                .header("range", "bytes=99999999-")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::RANGE_NOT_SATISFIABLE);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

