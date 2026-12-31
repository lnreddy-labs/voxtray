use crate::engine::AppEngine;
use crate::models::{
    format_timestamp_hms, format_transcript, Speaker, StartRecordingRequest, TranscriptFormat,
    WebhookConfig,
};
use crate::storage::{ListSessionsFilter, SearchQuery};
use anyhow::{anyhow, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use uuid::Uuid;

pub const MCP_PROTOCOL_VERSION: &str = "2025-03-26";

#[derive(Debug, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: Option<String>,
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Option<Value>,
}

#[derive(Debug, Serialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

#[derive(Debug, Serialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl JsonRpcResponse {
    fn ok(id: Option<Value>, result: Value) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: Some(result),
            error: None,
        }
    }

    fn err(id: Option<Value>, code: i64, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
                data: None,
            }),
        }
    }
}

/// Handle a single MCP JSON-RPC 2.0 request against an in-process `AppEngine`.
/// Returns `Ok(None)` for JSON-RPC notifications (requests without `id` or `notifications/*`).
pub async fn handle_mcp_request(
    engine: &Arc<AppEngine>,
    req: JsonRpcRequest,
) -> Option<JsonRpcResponse> {
    let is_notification = req.id.is_none() || req.method.starts_with("notifications/");
    if is_notification {
        return None;
    }

    let id = req.id.clone();
    let params = req.params.unwrap_or(Value::Null);

    let resp = match req.method.as_str() {
        "initialize" => {
            let client_version = params
                .get("protocolVersion")
                .and_then(|v| v.as_str())
                .unwrap_or(MCP_PROTOCOL_VERSION);
            JsonRpcResponse::ok(
                id,
                json!({
                    "protocolVersion": client_version,
                    "capabilities": {
                        "tools": { "listChanged": false },
                        "resources": { "subscribe": false, "listChanged": false },
                        "prompts": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": "voxtray",
                        "version": env!("CARGO_PKG_VERSION")
                    },
                    "instructions": "VoxTray is a 100% local dual-channel audio recorder and transcription daemon. It captures microphone ('me') and system loopback audio ('remote'), transcribes on-device with TinyASR, stores transcripts in SQLite FTS5, and provides recording control, full transcript retrieval, recent audio window lookup, full-text search, and webhook management."
                }),
            )
        }
        "ping" => JsonRpcResponse::ok(id, json!({})),
        "tools/list" => JsonRpcResponse::ok(id, json!({ "tools": tool_definitions() })),
        "tools/call" => match call_tool(engine, &params).await {
            Ok(tool_result) => JsonRpcResponse::ok(id, tool_result),
            Err(e) => JsonRpcResponse::ok(
                id,
                json!({
                    "content": [{ "type": "text", "text": format!("Error: {e}") }],
                    "isError": true
                }),
            ),
        },
        "resources/list" => JsonRpcResponse::ok(
            id,
            json!({
                "resources": [
                    {
                        "uri": "voxtray://status",
                        "name": "VoxTray Status",
                        "description": "Current recording status, active audio devices, and active STT configuration.",
                        "mimeType": "application/json"
                    },
                    {
                        "uri": "voxtray://sessions/current",
                        "name": "Active Session Live Transcript",
                        "description": "Live dual-channel transcript (Me vs Remote) of the currently active recording.",
                        "mimeType": "text/plain"
                    },
                    {
                        "uri": "voxtray://context/recent",
                        "name": "Recent Transcript Window (Last 15 Minutes)",
                        "description": "Formatted transcript of everything spoken across the last 15 minutes.",
                        "mimeType": "text/plain"
                    },
                    {
                        "uri": "voxtray://sessions",
                        "name": "Recent Sessions List",
                        "description": "JSON list of the 25 most recent recording sessions.",
                        "mimeType": "application/json"
                    }
                ]
            }),
        ),
        "resources/templates/list" => JsonRpcResponse::ok(
            id,
            json!({
                "resourceTemplates": [
                    {
                        "uriTemplate": "voxtray://sessions/{session_id}",
                        "name": "Session Full Transcript",
                        "description": "Read the full dual-channel transcript of a specific session UUID.",
                        "mimeType": "text/plain"
                    }
                ]
            }),
        ),
        "resources/read" => match read_resource(engine, &params).await {
            Ok(val) => JsonRpcResponse::ok(id, val),
            Err(e) => JsonRpcResponse::err(id, -32602, e.to_string()),
        },
        "prompts/list" => JsonRpcResponse::ok(
            id,
            json!({
                "prompts": [
                    {
                        "name": "summarize_meeting",
                        "description": "Summarize a recorded transcript with key decisions, action items, and speakers.",
                        "arguments": [
                            {
                                "name": "session_id",
                                "description": "Optional session UUID (defaults to active or most recent session).",
                                "required": false
                            }
                        ]
                    },
                    {
                        "name": "recent_recap",
                        "description": "Review the most recent spoken transcript window to highlight key topics, commitments, and follow-ups.",
                        "arguments": [
                            {
                                "name": "minutes",
                                "description": "Lookback window in minutes (default: 15).",
                                "required": false
                            }
                        ]
                    }
                ]
            }),
        ),
        "prompts/get" => match get_prompt(engine, &params).await {
            Ok(val) => JsonRpcResponse::ok(id, val),
            Err(e) => JsonRpcResponse::err(id, -32602, e.to_string()),
        },
        other => JsonRpcResponse::err(id, -32601, format!("method not found: {other}")),
    };

    Some(resp)
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "voxtray_status",
            "description": "Get VoxTray live recording state, active session, active mic & system loopback devices, STT settings, and archive stats.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "voxtray_list_devices",
            "description": "List available microphone inputs and system audio loopback devices on this machine.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "voxtray_start_recording",
            "description": "Start a 100% local dual-channel recording session capturing both local microphone ('me') and system/meeting loopback audio ('remote').",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Optional meeting or recording title." },
                    "source": { "type": "string", "description": "Source label, e.g. 'meeting', 'recording', 'interview'." },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "capture_mic": { "type": "boolean", "description": "Capture local microphone ('me'). Default true." },
                    "capture_system": { "type": "boolean", "description": "Capture system loopback audio ('remote'). Default true." },
                    "language": { "type": "string", "description": "Target language code for TinyASR, e.g. 'en', 'hi', 'te', 'ta', 'es'." },
                    "save_audio": { "type": "boolean", "description": "Also archive 16kHz WAV file on disk." }
                }
            }
        },
        {
            "name": "voxtray_stop_recording",
            "description": "Stop the active recording session, flush trailing speech buffers, fire session.ended webhooks, and return the complete transcript.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "voxtray_pause_recording",
            "description": "Pause audio capture on the currently active recording session.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "voxtray_resume_recording",
            "description": "Resume audio capture on a paused recording session.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "voxtray_get_current_transcript",
            "description": "Fetch the live dual-channel transcript of the currently active recording session so far.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "format": { "type": "string", "enum": ["text", "markdown", "srt", "json"], "default": "text" }
                }
            }
        },
        {
            "name": "voxtray_list_sessions",
            "description": "List recorded meetings and voice sessions stored in VoxTray's local SQLite archive.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "status": { "type": "string", "enum": ["recording", "paused", "stopped"] },
                    "tag": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "default": 20 }
                }
            }
        },
        {
            "name": "voxtray_get_transcript",
            "description": "Retrieve the complete transcript of any recorded session by its UUID in text, markdown, srt, or structured json format.",
            "inputSchema": {
                "type": "object",
                "required": ["session_id"],
                "properties": {
                    "session_id": { "type": "string", "description": "UUID of the session." },
                    "format": { "type": "string", "enum": ["text", "markdown", "srt", "json"], "default": "text" }
                }
            }
        },
        {
            "name": "voxtray_search_transcripts",
            "description": "Full-text search (SQLite FTS5 + BM25) across all historical and active meeting transcripts.",
            "inputSchema": {
                "type": "object",
                "required": ["query"],
                "properties": {
                    "query": { "type": "string", "description": "Keywords or quoted phrase to search." },
                    "speaker": { "type": "string", "enum": ["me", "remote", "mixed"], "description": "Optional speaker filter." },
                    "session_id": { "type": "string", "description": "Optional session UUID to scope the search." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100, "default": 20 }
                }
            }
        },
        {
            "name": "voxtray_get_recent_context",
            "description": "Get everything spoken by both sides ('Me' and 'Remote') over the last N minutes as a clean prompt-ready transcript block for proactive AI awareness.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "minutes": { "type": "integer", "minimum": 1, "maximum": 1440, "default": 15 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500, "default": 150 }
                }
            }
        },
        {
            "name": "voxtray_transcribe_wav_file",
            "description": "Transcribe an existing local WAV file 100% on-device using TinyASR and store the result in VoxTray's searchable SQLite archive.",
            "inputSchema": {
                "type": "object",
                "required": ["file_path"],
                "properties": {
                    "file_path": { "type": "string", "description": "Absolute or relative path to a .wav file." },
                    "session_id": { "type": "string", "description": "Optional existing session UUID to append into." },
                    "title": { "type": "string" },
                    "speaker": { "type": "string", "enum": ["me", "remote", "mixed"], "default": "mixed" },
                    "language": { "type": "string" }
                }
            }
        },
        {
            "name": "voxtray_manage_webhooks",
            "description": "List, register, delete, or test local proactive HMAC-signed webhooks pushed when utterances arrive or meetings end.",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": { "type": "string", "enum": ["list", "create", "delete", "test"] },
                    "webhook_id": { "type": "string", "description": "Required for 'delete' and 'test'." },
                    "url": { "type": "string", "description": "Target local HTTP URL (required for 'create')." },
                    "secret": { "type": "string", "description": "Optional HMAC-SHA256 signing secret." },
                    "events": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Events to subscribe to, e.g. ['session.started', 'segment.created', 'session.ended'] or ['*']."
                    }
                }
            }
        },
        {
            "name": "voxtray_configure_stt",
            "description": "Hot-update on-device TinyASR settings at runtime: active language, language pack, beam width, and context-biasing hotwords.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "language": { "type": "string", "description": "Target language code, e.g. 'en', 'hi', 'te', 'ta', 'es', 'fr', 'de'." },
                    "model_pack": { "type": "string", "description": "Optional TinyASR pack name or alias (auto-resolved from language if omitted)." },
                    "hotwords": { "type": "array", "items": { "type": "string" }, "description": "Custom names/jargon to bias during decoding." },
                    "beam": { "type": "integer", "minimum": 1, "maximum": 8, "description": "Beam width (default 4; 1 = fastest greedy)." }
                }
            }
        }
    ])
}

async fn call_tool(engine: &Arc<AppEngine>, params: &Value) -> Result<Value> {
    let name = params
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("missing tool `name`"))?;
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let text_out = match name {
        "voxtray_status" => serde_json::to_string_pretty(&engine.status().await?)?,
        "voxtray_list_devices" => serde_json::to_string_pretty(&engine.list_devices())?,
        "voxtray_start_recording" => {
            let req: StartRecordingRequest = serde_json::from_value(args)?;
            let started = engine.start_recording(req).await?;
            serde_json::to_string_pretty(&started)?
        }
        "voxtray_stop_recording" => match engine.stop_recording().await? {
            Some(stopped) => serde_json::to_string_pretty(&stopped)?,
            None => json!({ "stopped": false, "message": "No active recording session." })
                .to_string(),
        },
        "voxtray_pause_recording" => {
            let session = engine.pause_recording().await?;
            serde_json::to_string_pretty(&session)?
        }
        "voxtray_resume_recording" => {
            let session = engine.resume_recording().await?;
            serde_json::to_string_pretty(&session)?
        }
        "voxtray_get_current_transcript" => {
            let fmt = TranscriptFormat::from_query(args.get("format").and_then(|v| v.as_str()));
            match engine.current_session().await? {
                Some(data) => format_transcript(&data.session, &data.segments, fmt),
                None => "No active recording session.".into(),
            }
        }
        "voxtray_list_sessions" => {
            let filter = ListSessionsFilter {
                status: args.get("status").and_then(|v| v.as_str()).map(String::from),
                tag: args.get("tag").and_then(|v| v.as_str()).map(String::from),
                since: None,
                until: None,
                limit: args
                    .get("limit")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(20) as usize,
                offset: 0,
            };
            let sessions = engine.storage.list_sessions(&filter)?;
            serde_json::to_string_pretty(&sessions)?
        }
        "voxtray_get_transcript" => {
            let sid_str = args
                .get("session_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("missing required argument `session_id`"))?;
            let sid = Uuid::parse_str(sid_str)?;
            let fmt = TranscriptFormat::from_query(args.get("format").and_then(|v| v.as_str()));
            let data = engine
                .get_session_with_transcript(sid)?
                .ok_or_else(|| anyhow!("session {sid} not found"))?;
            format_transcript(&data.session, &data.segments, fmt)
        }
        "voxtray_search_transcripts" => {
            let q = args
                .get("query")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("missing required argument `query`"))?;
            let speaker = args
                .get("speaker")
                .and_then(|v| v.as_str())
                .map(Speaker::from_str_loose);
            let session_id = match args.get("session_id").and_then(|v| v.as_str()) {
                Some(s) => Some(Uuid::parse_str(s)?),
                None => None,
            };
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .unwrap_or(20) as usize;
            let hits = engine.storage.search_segments(&SearchQuery {
                query: q.to_string(),
                speaker,
                session_id,
                limit,
            })?;
            serde_json::to_string_pretty(&hits)?
        }
        "voxtray_get_recent_context" => {
            let minutes = args.get("minutes").and_then(|v| v.as_i64()).unwrap_or(15);
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(150) as usize;
            let rows = engine.storage.get_recent_segments(minutes, limit)?;
            if rows.is_empty() {
                format!("No spoken transcript segments recorded in the last {minutes} minutes.")
            } else {
                rows.iter()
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
                    .join("\n")
            }
        }
        "voxtray_transcribe_wav_file" => {
            let file_path = args
                .get("file_path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("missing required argument `file_path`"))?;
            let bytes = tokio::fs::read(file_path).await?;
            let session_id = match args.get("session_id").and_then(|v| v.as_str()) {
                Some(s) => Some(Uuid::parse_str(s)?),
                None => None,
            };
            let title = args.get("title").and_then(|v| v.as_str()).map(String::from);
            let speaker = args
                .get("speaker")
                .and_then(|v| v.as_str())
                .map(Speaker::from_str_loose)
                .unwrap_or(Speaker::Mixed);
            let provider = args.get("provider").and_then(|v| v.as_str());
            let language = args
                .get("language")
                .and_then(|v| v.as_str())
                .map(String::from);
            let (session, segment) = engine
                .transcribe_wav_into_session(session_id, title, speaker, &bytes, provider, language)
                .await?;
            serde_json::to_string_pretty(&json!({ "session": session, "segment": segment }))?
        }
        "voxtray_manage_webhooks" => {
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("missing required argument `action`"))?;
            match action {
                "list" => serde_json::to_string_pretty(&engine.storage.list_webhooks(false)?)?,
                "create" => {
                    let url = args
                        .get("url")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| anyhow!("missing `url` for webhook create"))?
                        .trim()
                        .to_string();
                    if !url.starts_with("http://") && !url.starts_with("https://") {
                        return Err(anyhow!("webhook url must start with http:// or https://"));
                    }
                    let secret = args.get("secret").and_then(|v| v.as_str()).map(String::from);
                    let events = args
                        .get("events")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|i| i.as_str().map(String::from))
                                .collect::<Vec<_>>()
                        })
                        .filter(|v| !v.is_empty())
                        .unwrap_or_else(|| {
                            vec![
                                "session.started".into(),
                                "segment.created".into(),
                                "session.ended".into(),
                            ]
                        });
                    let has_secret = secret.as_deref().is_some_and(|s| !s.is_empty());
                    let mut wh = WebhookConfig {
                        id: Uuid::new_v4(),
                        url,
                        secret,
                        has_secret,
                        events,
                        enabled: true,
                        created_at: Utc::now(),
                    };
                    engine.storage.upsert_webhook(&wh)?;
                    wh.secret = None;
                    serde_json::to_string_pretty(&wh)?
                }
                "delete" => {
                    let wid = Uuid::parse_str(
                        args.get("webhook_id")
                            .and_then(|v| v.as_str())
                            .ok_or_else(|| anyhow!("missing `webhook_id`"))?,
                    )?;
                    let deleted = engine.storage.delete_webhook(wid)?;
                    json!({ "deleted": deleted, "webhook_id": wid }).to_string()
                }
                "test" => {
                    let wid = Uuid::parse_str(
                        args.get("webhook_id")
                            .and_then(|v| v.as_str())
                            .ok_or_else(|| anyhow!("missing `webhook_id`"))?,
                    )?;
                    let wh = engine
                        .storage
                        .get_webhook(wid, true)?
                        .ok_or_else(|| anyhow!("webhook {wid} not found"))?;
                    let delivery = engine.webhooks.send_test(&wh).await;
                    serde_json::to_string_pretty(&delivery)?
                }
                other => return Err(anyhow!("unknown webhook action '{other}'")),
            }
        }
        "voxtray_configure_stt" => {
            let language = args
                .get("language")
                .and_then(|v| v.as_str())
                .map(String::from);
            let model_pack = args
                .get("model_pack")
                .and_then(|v| v.as_str())
                .map(String::from);
            let hotwords = args.get("hotwords").and_then(|v| v.as_array()).map(|arr| {
                arr.iter()
                    .filter_map(|i| i.as_str().map(String::from))
                    .collect::<Vec<_>>()
            });
            let beam = args
                .get("beam")
                .and_then(|v| v.as_u64())
                .map(|b| b as usize);
            let stt = engine.configure_stt(language, model_pack, hotwords, beam)?;
            serde_json::to_string_pretty(&stt)?
        }
        other => return Err(anyhow!("unknown MCP tool '{other}'")),
    };

    Ok(json!({
        "content": [
            {
                "type": "text",
                "text": text_out
            }
        ]
    }))
}

async fn read_resource(engine: &Arc<AppEngine>, params: &Value) -> Result<Value> {
    let uri = params
        .get("uri")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("missing resource `uri`"))?;

    let (mime_type, text) = match uri {
        "voxtray://status" => (
            "application/json",
            serde_json::to_string_pretty(&engine.status().await?)?,
        ),
        "voxtray://sessions/current" => {
            let txt = match engine.current_session().await? {
                Some(data) => format_transcript(&data.session, &data.segments, TranscriptFormat::Text),
                None => "No active recording session.".into(),
            };
            ("text/plain", txt)
        }
        "voxtray://context/recent" => {
            let rows = engine.storage.get_recent_segments(15, 200)?;
            let txt = if rows.is_empty() {
                "No spoken segments in the last 15 minutes.".into()
            } else {
                rows.iter()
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
                    .join("\n")
            };
            ("text/plain", txt)
        }
        "voxtray://sessions" => {
            let list = engine.storage.list_sessions(&ListSessionsFilter {
                limit: 25,
                ..Default::default()
            })?;
            ("application/json", serde_json::to_string_pretty(&list)?)
        }
        other if other.starts_with("voxtray://sessions/") => {
            let raw_id = other.trim_start_matches("voxtray://sessions/");
            let sid = Uuid::parse_str(raw_id)?;
            let data = engine
                .get_session_with_transcript(sid)?
                .ok_or_else(|| anyhow!("session {sid} not found"))?;
            (
                "text/plain",
                format_transcript(&data.session, &data.segments, TranscriptFormat::Text),
            )
        }
        _ => return Err(anyhow!("unknown resource URI: {uri}")),
    };

    Ok(json!({
        "contents": [
            {
                "uri": uri,
                "mimeType": mime_type,
                "text": text
            }
        ]
    }))
}

async fn get_prompt(engine: &Arc<AppEngine>, params: &Value) -> Result<Value> {
    let name = params
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("missing prompt `name`"))?;
    let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));

    match name {
        "summarize_meeting" => {
            let data = if let Some(sid_str) = args.get("session_id").and_then(|v| v.as_str()) {
                let sid = Uuid::parse_str(sid_str)?;
                engine.get_session_with_transcript(sid)?
            } else if let Some(curr) = engine.current_session().await? {
                Some(curr)
            } else {
                let latest = engine.storage.list_sessions(&ListSessionsFilter {
                    limit: 1,
                    ..Default::default()
                })?;
                if let Some(s) = latest.first() {
                    engine.get_session_with_transcript(s.id)?
                } else {
                    None
                }
            };

            let transcript = match data {
                Some(d) => format_transcript(&d.session, &d.segments, TranscriptFormat::Markdown),
                None => "(No recorded sessions found.)".into(),
            };

            Ok(json!({
                "description": "Summarize this meeting transcript with decisions and action items.",
                "messages": [
                    {
                        "role": "user",
                        "content": {
                            "type": "text",
                            "text": format!(
                                "Please summarize the following meeting transcript. Distinguish between commitments made by Me vs Remote participants, list key decisions, and extract concrete action items with owners.\n\n{transcript}"
                            )
                        }
                    }
                ]
            }))
        }
        "recent_recap" | "proactive_checkin" => {
            let minutes = args
                .get("minutes")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<i64>().ok())
                .or_else(|| args.get("minutes").and_then(|v| v.as_i64()))
                .unwrap_or(15);
            let rows = engine.storage.get_recent_segments(minutes, 200)?;
            let context = if rows.is_empty() {
                format!("(No speech recorded in the last {minutes} minutes.)")
            } else {
                rows.iter()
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
                    .join("\n")
            };

            Ok(json!({
                "description": "Recap of the most recent spoken transcript window.",
                "messages": [
                    {
                        "role": "user",
                        "content": {
                            "type": "text",
                            "text": format!(
                                "Review the last {minutes} minutes of spoken transcript below. Summarize key topics, commitments, open questions, and follow-up items.\n\n{context}"
                            )
                        }
                    }
                ]
            }))
        }
        other => Err(anyhow!("unknown prompt '{other}'")),
    }
}

/// Run an MCP server over stdio (`stdin`/`stdout` JSON-RPC 2.0) directly against an in-process `AppEngine`.
pub async fn run_stdio_standalone(engine: Arc<AppEngine>) -> Result<()> {
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut lines = BufReader::new(stdin).lines();

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<JsonRpcRequest>(trimmed) {
            Ok(req) => handle_mcp_request(&engine, req).await,
            Err(e) => Some(JsonRpcResponse::err(
                None,
                -32700,
                format!("parse error: {e}"),
            )),
        };

        if let Some(r) = resp {
            let out = serde_json::to_string(&r)?;
            stdout.write_all(out.as_bytes()).await?;
            stdout.write_all(b"\n").await?;
            stdout.flush().await?;
        }
    }
    Ok(())
}

/// Run an MCP server over stdio (`stdin`/`stdout` JSON-RPC 2.0) that proxies seamlessly to
/// the running VoxTray tray daemon's `POST /mcp` endpoint.
pub async fn run_stdio_bridge(base_url: String, api_key: Option<String>) -> Result<()> {
    let mcp_url = format!("{}/mcp", base_url.trim_end_matches('/'));
    let client = reqwest::Client::new();
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut lines = BufReader::new(stdin).lines();

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let parsed: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = JsonRpcResponse::err(None, -32700, format!("parse error: {e}"));
                let out = serde_json::to_string(&err_resp)?;
                stdout.write_all(out.as_bytes()).await?;
                stdout.write_all(b"\n").await?;
                stdout.flush().await?;
                continue;
            }
        };

        let id = parsed.get("id").cloned();
        let is_notification = id.is_none()
            || parsed
                .get("method")
                .and_then(|v| v.as_str())
                .is_some_and(|m| m.starts_with("notifications/"));

        let mut req = client
            .post(&mcp_url)
            .header("Content-Type", "application/json")
            .body(trimmed.to_string());
        if let Some(tok) = api_key.as_deref().filter(|t| !t.is_empty()) {
            req = req.bearer_auth(tok);
        }

        match req.send().await {
            Ok(resp) => {
                if is_notification || resp.status() == reqwest::StatusCode::ACCEPTED {
                    continue;
                }
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                if status.is_success() && !body.trim().is_empty() {
                    stdout.write_all(body.trim().as_bytes()).await?;
                    stdout.write_all(b"\n").await?;
                    stdout.flush().await?;
                } else {
                    let err_resp = JsonRpcResponse::err(
                        id,
                        -32000,
                        format!("VoxTray daemon returned HTTP {status}: {body}"),
                    );
                    let out = serde_json::to_string(&err_resp)?;
                    stdout.write_all(out.as_bytes()).await?;
                    stdout.write_all(b"\n").await?;
                    stdout.flush().await?;
                }
            }
            Err(e) => {
                if !is_notification {
                    let err_resp = JsonRpcResponse::err(
                        id,
                        -32000,
                        format!(
                            "failed to reach running VoxTray daemon at {mcp_url}: {e}. Start VoxTray tray app first or pass `--standalone`."
                        ),
                    );
                    let out = serde_json::to_string(&err_resp)?;
                    stdout.write_all(out.as_bytes()).await?;
                    stdout.write_all(b"\n").await?;
                    stdout.flush().await?;
                }
            }
        }
    }
    Ok(())
}
