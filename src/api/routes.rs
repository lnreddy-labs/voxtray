use crate::api::SharedEngine;
use crate::models::{
    format_timestamp_hms, format_transcript, Speaker, StartRecordingRequest, TranscriptFormat,
    WebhookConfig,
};
use crate::storage::{ListSessionsFilter, SearchQuery};
use crate::stt::tinyasr::{download_tinyasr_pack, resolve_pack_alias, KNOWN_TINYASR_PACKS};
use axum::body::{Body, Bytes};
use axum::extract::{Multipart, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path as FsPath, PathBuf};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use uuid::Uuid;

const VIEWER_HTML: &str = include_str!("../ui/index.html");

type ApiResult<T> = Result<T, (StatusCode, Json<serde_json::Value>)>;

fn err_resp(status: StatusCode, msg: impl Into<String>) -> (StatusCode, Json<serde_json::Value>) {
    (status, Json(serde_json::json!({ "error": msg.into() })))
}

fn companion_remote_audio_path(primary: &FsPath) -> PathBuf {
    let stem = primary
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("session");
    primary.with_file_name(format!("{stem}_remote.wav"))
}

fn audio_availability(audio_path: Option<&str>) -> serde_json::Value {
    let Some(raw) = audio_path.filter(|p| !p.trim().is_empty()) else {
        return serde_json::json!({ "primary": false, "remote": false });
    };
    let primary_path = FsPath::new(raw);
    let primary = primary_path.is_file();
    let remote = companion_remote_audio_path(primary_path).is_file();
    serde_json::json!({
        "primary": primary,
        "remote": remote
    })
}

fn enrich_session_payload(data: &crate::models::SessionWithTranscript) -> serde_json::Value {
    let mut val = serde_json::to_value(data).unwrap_or_default();
    if let Some(obj) = val.as_object_mut() {
        obj.insert(
            "audio_available".into(),
            audio_availability(data.session.audio_path.as_deref()),
        );
    }
    val
}

/// Serve the embedded 100% offline local web viewer (`GET /ui`).
pub async fn viewer_ui() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        VIEWER_HTML,
    )
        .into_response()
}

/// Root route (`GET /`): serves the embedded local viewer in browsers, or JSON API index when
/// `Accept: application/json` is explicitly requested without `text/html`.
pub async fn root_handler(headers: HeaderMap) -> Response {
    let accept = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if accept.contains("application/json") && !accept.contains("text/html") {
        api_index().await.into_response()
    } else {
        viewer_ui().await
    }
}

pub async fn api_index() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "name": "VoxTray",
        "version": env!("CARGO_PKG_VERSION"),
        "mode": "100% local (on-device TinyASR — nothing leaves your device)",
        "description": "100% local tray-only dual-channel audio recorder and live speech-to-text daemon with embedded local viewer and REST, WebSocket, SSE, Webhook, and MCP APIs",
        "endpoints": {
            "viewer": "GET / (or GET /ui)",
            "health": "GET /api/v1/health",
            "status": "GET /api/v1/status",
            "devices": "GET /api/v1/devices",
            "recording": [
                "POST /api/v1/recording/start",
                "POST /api/v1/recording/stop",
                "POST /api/v1/recording/pause",
                "POST /api/v1/recording/resume",
                "POST /api/v1/recording/toggle"
            ],
            "sessions": [
                "GET /api/v1/sessions",
                "GET /api/v1/sessions/current",
                "GET /api/v1/sessions/{id}",
                "PATCH /api/v1/sessions/{id}",
                "DELETE /api/v1/sessions/{id}",
                "GET /api/v1/sessions/{id}/transcript?format=json|text|markdown|srt",
                "GET /api/v1/sessions/{id}/audio?channel=primary|remote",
                "POST /api/v1/sessions/{id}/segments",
                "POST /api/v1/sessions/{id}/transcribe",
                "POST /api/v1/transcribe"
            ],
            "search_and_recent": [
                "GET /api/v1/search?q=...&speaker=me|remote&session_id=...&limit=25",
                "GET /api/v1/context/recent?minutes=15&format=json|text"
            ],
            "streaming": [
                "GET /api/v1/stream/ws?session_id=...&include_levels=false",
                "GET /api/v1/stream/sse?session_id=...&include_levels=false"
            ],
            "webhooks": [
                "GET /api/v1/webhooks",
                "POST /api/v1/webhooks",
                "DELETE /api/v1/webhooks/{id}",
                "POST /api/v1/webhooks/{id}/test",
                "GET /api/v1/webhooks/deliveries"
            ],
            "config_and_models": [
                "GET /api/v1/config",
                "PATCH /api/v1/config/stt",
                "GET /api/v1/models",
                "POST /api/v1/models/download"
            ],
            "mcp": {
                "http": "POST /mcp (JSON-RPC 2.0 Model Context Protocol)",
                "stdio": "voxtray mcp"
            }
        }
    }))
}

pub async fn health(State(engine): State<SharedEngine>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "ok": true,
        "service": "voxtray",
        "version": env!("CARGO_PKG_VERSION"),
        "provider": engine.active_provider_name(),
        "timestamp": Utc::now().to_rfc3339(),
    }))
}

pub async fn status(State(engine): State<SharedEngine>) -> ApiResult<Json<serde_json::Value>> {
    let st = engine
        .status()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::to_value(st).unwrap_or_default()))
}

pub async fn devices(State(engine): State<SharedEngine>) -> Json<serde_json::Value> {
    let list = engine.list_devices();
    Json(serde_json::json!({ "devices": list }))
}

// ---- Recording control ----

pub async fn start_recording(
    State(engine): State<SharedEngine>,
    body: Option<Json<StartRecordingRequest>>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    let req = body.map(|b| b.0).unwrap_or_default();
    match engine.start_recording(req).await {
        Ok(resp) => Ok((
            StatusCode::CREATED,
            Json(serde_json::to_value(resp).unwrap_or_default()),
        )),
        Err(e) => {
            let msg = e.to_string();
            let code = if msg.contains("already recording") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            Err(err_resp(code, msg))
        }
    }
}

pub async fn stop_recording(
    State(engine): State<SharedEngine>,
) -> ApiResult<Json<serde_json::Value>> {
    let stopped = engine
        .stop_recording()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    match stopped {
        Some(full) => Ok(Json(enrich_session_payload(&full))),
        None => Err(err_resp(
            StatusCode::NOT_FOUND,
            "no active recording session",
        )),
    }
}

pub async fn pause_recording(
    State(engine): State<SharedEngine>,
) -> ApiResult<Json<serde_json::Value>> {
    let session = engine
        .pause_recording()
        .await
        .map_err(|e| err_resp(StatusCode::CONFLICT, e.to_string()))?;
    Ok(Json(serde_json::json!({ "session": session })))
}

pub async fn resume_recording(
    State(engine): State<SharedEngine>,
) -> ApiResult<Json<serde_json::Value>> {
    let session = engine
        .resume_recording()
        .await
        .map_err(|e| err_resp(StatusCode::CONFLICT, e.to_string()))?;
    Ok(Json(serde_json::json!({ "session": session })))
}

pub async fn toggle_recording(
    State(engine): State<SharedEngine>,
) -> ApiResult<Json<serde_json::Value>> {
    let res = engine
        .toggle_recording()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(res))
}

// ---- Sessions & Transcripts ----

#[derive(Debug, Deserialize)]
pub struct ListSessionsQuery {
    pub status: Option<String>,
    pub tag: Option<String>,
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

pub async fn list_sessions(
    State(engine): State<SharedEngine>,
    Query(q): Query<ListSessionsQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let filter = ListSessionsFilter {
        status: q.status,
        tag: q.tag,
        since: q.since,
        until: q.until,
        limit: q.limit.unwrap_or(50),
        offset: q.offset.unwrap_or(0),
    };
    let sessions = engine
        .storage
        .list_sessions(&filter)
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({
        "count": sessions.len(),
        "sessions": sessions
    })))
}

pub async fn current_session(
    State(engine): State<SharedEngine>,
) -> ApiResult<Json<serde_json::Value>> {
    let active = engine
        .current_session()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    match active {
        Some(full) => Ok(Json(enrich_session_payload(&full))),
        None => Ok(Json(serde_json::json!({ "recording": false, "session": null }))),
    }
}

pub async fn get_session(
    State(engine): State<SharedEngine>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    let full = engine
        .get_session_with_transcript(id)
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    match full {
        Some(data) => Ok(Json(enrich_session_payload(&data))),
        None => Err(err_resp(StatusCode::NOT_FOUND, format!("session {id} not found"))),
    }
}

#[derive(Debug, Deserialize)]
pub struct UpdateSessionRequest {
    pub title: Option<String>,
    pub tags: Option<Vec<String>>,
    pub metadata: Option<HashMap<String, serde_json::Value>>,
}

pub async fn update_session(
    State(engine): State<SharedEngine>,
    Path(id): Path<Uuid>,
    Json(body): Json<UpdateSessionRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    let updated = engine
        .storage
        .update_session_metadata(id, body.title, body.tags, body.metadata)
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    match updated {
        Some(session) => Ok(Json(serde_json::json!({ "session": session }))),
        None => Err(err_resp(StatusCode::NOT_FOUND, format!("session {id} not found"))),
    }
}

pub async fn delete_session(
    State(engine): State<SharedEngine>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    let deleted = engine
        .storage
        .delete_session(id)
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if deleted {
        Ok(Json(serde_json::json!({ "deleted": true, "id": id })))
    } else {
        Err(err_resp(StatusCode::NOT_FOUND, format!("session {id} not found")))
    }
}

#[derive(Debug, Deserialize)]
pub struct TranscriptFormatQuery {
    pub format: Option<String>,
}

pub async fn get_session_transcript(
    State(engine): State<SharedEngine>,
    Path(id): Path<Uuid>,
    Query(q): Query<TranscriptFormatQuery>,
) -> ApiResult<Response> {
    let Some(data) = engine
        .get_session_with_transcript(id)
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    else {
        return Err(err_resp(
            StatusCode::NOT_FOUND,
            format!("session {id} not found"),
        ));
    };

    let fmt = TranscriptFormat::from_query(q.format.as_deref());
    match fmt {
        TranscriptFormat::Json => Ok(Json(data).into_response()),
        TranscriptFormat::Text => {
            let body = format_transcript(&data.session, &data.segments, TranscriptFormat::Text);
            Ok(([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], body).into_response())
        }
        TranscriptFormat::Markdown => {
            let body = format_transcript(&data.session, &data.segments, TranscriptFormat::Markdown);
            Ok(([(header::CONTENT_TYPE, "text/markdown; charset=utf-8")], body).into_response())
        }
        TranscriptFormat::Srt => {
            let body = format_transcript(&data.session, &data.segments, TranscriptFormat::Srt);
            Ok(([(header::CONTENT_TYPE, "application/x-subrip; charset=utf-8")], body)
                .into_response())
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct AudioQuery {
    /// "primary" (default, mic or sole channel) or "remote" (companion `_remote.wav` loopback track).
    pub channel: Option<String>,
    /// Set to true to return a `Content-Disposition: attachment` header for downloading.
    pub download: Option<bool>,
}

/// Parse a single HTTP `Range: bytes=...` header into an inclusive `(start, end)` byte range.
fn parse_byte_range(range_header: &str, total_len: u64) -> Option<(u64, u64)> {
    if total_len == 0 {
        return None;
    }
    let spec = range_header.trim().strip_prefix("bytes=")?;
    // Only support single-range requests (standard for browser <audio> seeking).
    let first = spec.split(',').next()?.trim();
    let (start_s, end_s) = first.split_once('-')?;

    if start_s.is_empty() {
        let suffix: u64 = end_s.trim().parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total_len.saturating_sub(suffix);
        return Some((start, total_len - 1));
    }

    let start: u64 = start_s.trim().parse().ok()?;
    if start >= total_len {
        return None;
    }
    let end = if end_s.trim().is_empty() {
        total_len - 1
    } else {
        let parsed_end: u64 = end_s.trim().parse().ok()?;
        if parsed_end < start {
            return None;
        }
        parsed_end.min(total_len - 1)
    };
    Some((start, end))
}

/// Stream a session's saved WAV recording with full HTTP Range (`206 Partial Content`) support
/// so browsers can seek directly to any transcript timestamp.
pub async fn get_session_audio(
    State(engine): State<SharedEngine>,
    Path(id): Path<Uuid>,
    Query(q): Query<AudioQuery>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let Some(session) = engine
        .storage
        .get_session(id)
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    else {
        return Err(err_resp(
            StatusCode::NOT_FOUND,
            format!("session {id} not found"),
        ));
    };

    let Some(raw_path) = session.audio_path.as_deref().filter(|p| !p.trim().is_empty()) else {
        return Err(err_resp(
            StatusCode::NOT_FOUND,
            "session has no saved audio file (enable save_audio when starting a recording)",
        ));
    };

    let primary_path = FsPath::new(raw_path);
    let is_remote = q
        .channel
        .as_deref()
        .is_some_and(|c| c.eq_ignore_ascii_case("remote") || c.eq_ignore_ascii_case("system"));
    let target_path = if is_remote {
        companion_remote_audio_path(primary_path)
    } else {
        primary_path.to_path_buf()
    };

    if !target_path.is_file() {
        return Err(err_resp(
            StatusCode::NOT_FOUND,
            if is_remote {
                "remote audio channel file not found for this session"
            } else {
                "saved audio file not found on disk"
            },
        ));
    }

    let mut file = tokio::fs::File::open(&target_path)
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, format!("failed opening audio: {e}")))?;
    let total_len = file
        .metadata()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, format!("failed reading audio metadata: {e}")))?
        .len();

    let (status, start, end) = if let Some(range_val) = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
    {
        match parse_byte_range(range_val, total_len) {
            Some((s, e)) => (StatusCode::PARTIAL_CONTENT, s, e),
            None => {
                let mut resp = Response::new(Body::empty());
                *resp.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
                if let Ok(v) = HeaderValue::from_str(&format!("bytes */{total_len}")) {
                    resp.headers_mut().insert(header::CONTENT_RANGE, v);
                }
                return Ok(resp);
            }
        }
    } else if total_len == 0 {
        (StatusCode::OK, 0, 0)
    } else {
        (StatusCode::OK, 0, total_len - 1)
    };

    let content_len = if total_len == 0 { 0 } else { end - start + 1 };
    if start > 0 {
        file.seek(std::io::SeekFrom::Start(start))
            .await
            .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, format!("failed seeking audio: {e}")))?;
    }

    let stream = futures_util::stream::try_unfold(
        (file, content_len),
        |(mut f, remaining)| async move {
            if remaining == 0 {
                return Ok::<_, std::io::Error>(None);
            }
            let chunk_size = remaining.min(64 * 1024) as usize;
            let mut buf = vec![0u8; chunk_size];
            let n = f.read(&mut buf).await?;
            if n == 0 {
                return Ok(None);
            }
            buf.truncate(n);
            Ok(Some((Bytes::from(buf), (f, remaining - n as u64))))
        },
    );

    let mut resp = Response::new(Body::from_stream(stream));
    *resp.status_mut() = status;
    let resp_headers = resp.headers_mut();
    resp_headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/wav"));
    resp_headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    resp_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(v) = HeaderValue::from_str(&content_len.to_string()) {
        resp_headers.insert(header::CONTENT_LENGTH, v);
    }
    if status == StatusCode::PARTIAL_CONTENT {
        if let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{end}/{total_len}")) {
            resp_headers.insert(header::CONTENT_RANGE, v);
        }
    }
    if q.download.unwrap_or(false) {
        let suffix = if is_remote { "_remote" } else { "" };
        let fname = format!("voxtray-{id}{suffix}.wav");
        if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{fname}\"")) {
            resp_headers.insert(header::CONTENT_DISPOSITION, v);
        }
    }
    Ok(resp)
}

#[derive(Debug, Deserialize)]
pub struct AppendSegmentRequest {
    pub speaker: Option<String>,
    pub text: String,
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
}

pub async fn append_segment(
    State(engine): State<SharedEngine>,
    Path(id): Path<Uuid>,
    Json(body): Json<AppendSegmentRequest>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    if body.text.trim().is_empty() {
        return Err(err_resp(StatusCode::BAD_REQUEST, "text cannot be empty"));
    }
    let speaker = body
        .speaker
        .as_deref()
        .map(Speaker::from_str_loose)
        .unwrap_or(Speaker::Mixed);
    let seg = engine
        .append_segment(id, speaker, body.text, body.start_ms, body.end_ms)
        .map_err(|e| {
            let msg = e.to_string();
            let code = if msg.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            err_resp(code, msg)
        })?;
    Ok((StatusCode::CREATED, Json(serde_json::json!({ "segment": seg }))))
}

#[derive(Debug, Deserialize)]
pub struct TranscribeQuery {
    pub speaker: Option<String>,
    pub title: Option<String>,
    pub provider: Option<String>,
    pub language: Option<String>,
}

/// Upload raw WAV bytes (`Content-Type: audio/wav` / `application/octet-stream`) to transcribe into an existing session.
pub async fn transcribe_into_session(
    State(engine): State<SharedEngine>,
    Path(id): Path<Uuid>,
    Query(q): Query<TranscribeQuery>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    let speaker = q
        .speaker
        .as_deref()
        .map(Speaker::from_str_loose)
        .unwrap_or(Speaker::Mixed);
    let (session, segment) = engine
        .transcribe_wav_into_session(
            Some(id),
            None,
            speaker,
            &body,
            q.provider.as_deref(),
            q.language,
        )
        .await
        .map_err(|e| {
            let msg = e.to_string();
            let code = if msg.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            err_resp(code, msg)
        })?;

    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "session": session,
            "segment": segment,
        })),
    ))
}

/// One-shot multipart WAV file transcription (`file` field + optional `title`, `speaker`, `provider`, `language`).
pub async fn transcribe_one_shot(
    State(engine): State<SharedEngine>,
    Query(q): Query<TranscribeQuery>,
    mut multipart: Multipart,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    let mut audio_bytes: Option<Vec<u8>> = None;
    let mut title = q.title;
    let mut speaker_str = q.speaker;
    let mut provider = q.provider;
    let mut language = q.language;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| err_resp(StatusCode::BAD_REQUEST, format!("multipart error: {e}")))?
    {
        let name = field.name().unwrap_or_default().to_string();
        match name.as_str() {
            "file" | "audio" => {
                if title.is_none() {
                    if let Some(fname) = field.file_name() {
                        title = Some(fname.to_string());
                    }
                }
                let bytes = field.bytes().await.map_err(|e| {
                    err_resp(StatusCode::BAD_REQUEST, format!("failed reading file: {e}"))
                })?;
                audio_bytes = Some(bytes.to_vec());
            }
            "title" => title = field.text().await.ok(),
            "speaker" => speaker_str = field.text().await.ok(),
            "provider" => provider = field.text().await.ok(),
            "language" => language = field.text().await.ok(),
            _ => {}
        }
    }

    let wav = audio_bytes.ok_or_else(|| {
        err_resp(
            StatusCode::BAD_REQUEST,
            "missing `file` field containing WAV audio",
        )
    })?;
    let speaker = speaker_str
        .as_deref()
        .map(Speaker::from_str_loose)
        .unwrap_or(Speaker::Mixed);

    let (session, segment) = engine
        .transcribe_wav_into_session(None, title, speaker, &wav, provider.as_deref(), language)
        .await
        .map_err(|e| err_resp(StatusCode::BAD_REQUEST, e.to_string()))?;

    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "session": session,
            "segment": segment,
            "text": segment.text,
        })),
    ))
}

// ---- Search & Recent Transcript Window ----

#[derive(Debug, Deserialize)]
pub struct SearchParams {
    pub q: String,
    pub speaker: Option<String>,
    pub session_id: Option<Uuid>,
    pub limit: Option<usize>,
}

pub async fn search_transcripts(
    State(engine): State<SharedEngine>,
    Query(p): Query<SearchParams>,
) -> ApiResult<Json<serde_json::Value>> {
    let query = SearchQuery {
        query: p.q.clone(),
        speaker: p.speaker.as_deref().map(Speaker::from_str_loose),
        session_id: p.session_id,
        limit: p.limit.unwrap_or(25),
    };
    let hits = engine
        .storage
        .search_segments(&query)
        .map_err(|e| err_resp(StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(serde_json::json!({
        "query": p.q,
        "count": hits.len(),
        "hits": hits
    })))
}

#[derive(Debug, Deserialize)]
pub struct RecentContextParams {
    pub minutes: Option<i64>,
    pub limit: Option<usize>,
    pub format: Option<String>,
}

/// Returns recent spoken transcript segments across the last `minutes` minutes (default 15).
pub async fn recent_context(
    State(engine): State<SharedEngine>,
    Query(p): Query<RecentContextParams>,
) -> ApiResult<Response> {
    let minutes = p.minutes.unwrap_or(15).clamp(1, 1440);
    let limit = p.limit.unwrap_or(200);
    let rows = engine
        .storage
        .get_recent_segments(minutes, limit)
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let formatted = rows
        .iter()
        .map(|(title, seg)| {
            format!(
                "[{} | {}] {}: {}",
                title,
                format_timestamp_hms(seg.start_ms),
                seg.speaker.display_label(),
                seg.text.trim()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    if p.format.as_deref() == Some("text") {
        return Ok(([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], formatted)
            .into_response());
    }

    let items: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|(title, seg)| {
            serde_json::json!({
                "session_title": title,
                "segment": seg
            })
        })
        .collect();

    Ok(Json(serde_json::json!({
        "window_minutes": minutes,
        "count": items.len(),
        "context_text": formatted,
        "items": items
    }))
    .into_response())
}

// ---- Webhooks ----

#[derive(Debug, Deserialize)]
pub struct CreateWebhookRequest {
    pub url: String,
    pub secret: Option<String>,
    pub events: Option<Vec<String>>,
    pub enabled: Option<bool>,
}

pub async fn list_webhooks(
    State(engine): State<SharedEngine>,
) -> ApiResult<Json<serde_json::Value>> {
    let list = engine
        .storage
        .list_webhooks(false)
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({ "webhooks": list })))
}

pub async fn create_webhook(
    State(engine): State<SharedEngine>,
    Json(body): Json<CreateWebhookRequest>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    let url = body.url.trim().to_string();
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "webhook url must start with http:// or https://",
        ));
    }

    let events = body.events.unwrap_or_else(|| {
        vec![
            "session.started".into(),
            "segment.created".into(),
            "session.ended".into(),
        ]
    });
    let has_secret = body.secret.as_deref().is_some_and(|s| !s.is_empty());
    let wh = WebhookConfig {
        id: Uuid::new_v4(),
        url,
        secret: body.secret,
        has_secret,
        events,
        enabled: body.enabled.unwrap_or(true),
        created_at: Utc::now(),
    };
    engine
        .storage
        .upsert_webhook(&wh)
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let mut redacted = wh;
    redacted.secret = None;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "webhook": redacted })),
    ))
}

pub async fn delete_webhook(
    State(engine): State<SharedEngine>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    let deleted = engine
        .storage
        .delete_webhook(id)
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if deleted {
        Ok(Json(serde_json::json!({ "deleted": true, "id": id })))
    } else {
        Err(err_resp(StatusCode::NOT_FOUND, format!("webhook {id} not found")))
    }
}

pub async fn test_webhook(
    State(engine): State<SharedEngine>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    let wh = engine
        .storage
        .get_webhook(id, true)
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| err_resp(StatusCode::NOT_FOUND, format!("webhook {id} not found")))?;

    let delivery = engine.webhooks.send_test(&wh).await;
    Ok(Json(serde_json::json!({ "delivery": delivery })))
}

#[derive(Debug, Deserialize)]
pub struct DeliveriesQuery {
    pub limit: Option<usize>,
}

pub async fn list_webhook_deliveries(
    State(engine): State<SharedEngine>,
    Query(q): Query<DeliveriesQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let deliveries = engine
        .storage
        .list_webhook_deliveries(q.limit.unwrap_or(50))
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({ "deliveries": deliveries })))
}

// ---- Config, Providers, Models ----

pub async fn get_config(State(engine): State<SharedEngine>) -> Json<serde_json::Value> {
    Json(engine.config_snapshot().redacted())
}

#[derive(Debug, Deserialize)]
pub struct ConfigureSttRequest {
    pub language: Option<String>,
    pub model_pack: Option<String>,
    pub hotwords: Option<Vec<String>>,
    pub beam: Option<usize>,
}

pub async fn configure_stt(
    State(engine): State<SharedEngine>,
    Json(body): Json<ConfigureSttRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    let stt = engine
        .configure_stt(body.language, body.model_pack, body.hotwords, body.beam)
        .map_err(|e| err_resp(StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(serde_json::json!({ "stt": stt })))
}

pub async fn list_models(State(engine): State<SharedEngine>) -> Json<serde_json::Value> {
    let cfg = engine.config_snapshot();
    let dir = cfg.tinyasr_dir();
    let active_pack = resolve_pack_alias(&cfg.stt.tinyasr.model_pack);
    let vad_path = cfg.tinyasr_vad_path();
    let models: Vec<serde_json::Value> = KNOWN_TINYASR_PACKS
        .iter()
        .map(|(name, desc)| {
            let path = dir.join(format!("{name}.tzf"));
            let installed = path.exists();
            let size_bytes = std::fs::metadata(&path).map(|m| m.len()).ok();
            serde_json::json!({
                "name": name,
                "description": desc,
                "installed": installed,
                "path": path,
                "size_bytes": size_bytes,
                "active": active_pack == *name,
            })
        })
        .collect();
    Json(serde_json::json!({
        "engine": "tinyasr",
        "models_dir": dir,
        "vad_installed": vad_path.exists(),
        "vad_path": vad_path,
        "models": models
    }))
}

#[derive(Debug, Deserialize)]
pub struct DownloadModelRequest {
    pub model: String,
}

pub async fn download_model(
    State(engine): State<SharedEngine>,
    Json(body): Json<DownloadModelRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    let dir = engine.config_snapshot().tinyasr_dir();
    let (model_path, vad_path) = download_tinyasr_pack(&body.model, &dir)
        .await
        .map_err(|e| err_resp(StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(serde_json::json!({
        "model": resolve_pack_alias(&body.model),
        "path": model_path,
        "vad_path": vad_path,
        "installed": true
    })))
}

// ---- Native Streamable HTTP MCP (JSON-RPC 2.0) ----

pub async fn mcp_http_handler(
    State(engine): State<SharedEngine>,
    Json(req): Json<crate::mcp::JsonRpcRequest>,
) -> Response {
    match crate::mcp::handle_mcp_request(&engine, req).await {
        Some(resp) => (StatusCode::OK, Json(resp)).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}
