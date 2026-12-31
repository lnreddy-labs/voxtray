use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use uuid::Uuid;

/// Identifies which side of the conversation produced an audio segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Speaker {
    /// Local user's microphone input.
    Me,
    /// Remote participants / desktop / system loopback audio.
    Remote,
    /// Mixed or uploaded audio where channels are not separated.
    Mixed,
}

impl Speaker {
    pub fn as_str(&self) -> &'static str {
        match self {
            Speaker::Me => "me",
            Speaker::Remote => "remote",
            Speaker::Mixed => "mixed",
        }
    }

    pub fn display_label(&self) -> &'static str {
        match self {
            Speaker::Me => "Me",
            Speaker::Remote => "Remote",
            Speaker::Mixed => "Audio",
        }
    }

    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "me" | "mic" | "microphone" | "local" | "user" => Speaker::Me,
            "remote" | "system" | "loopback" | "other" | "desktop" => Speaker::Remote,
            _ => Speaker::Mixed,
        }
    }
}

impl std::fmt::Display for Speaker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Lifecycle state of a recording session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Recording,
    Paused,
    Stopped,
}

impl SessionStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            SessionStatus::Recording => "recording",
            SessionStatus::Paused => "paused",
            SessionStatus::Stopped => "stopped",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "recording" => SessionStatus::Recording,
            "paused" => SessionStatus::Paused,
            _ => SessionStatus::Stopped,
        }
    }
}

/// A recording / meeting transcription session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: Uuid,
    pub title: String,
    pub source: String,
    pub status: SessionStatus,
    pub provider: String,
    pub started_at: DateTime<Utc>,
    pub ended_at: Option<DateTime<Utc>>,
    pub audio_path: Option<String>,
    pub tags: Vec<String>,
    pub metadata: HashMap<String, serde_json::Value>,
    pub segment_count: usize,
}

/// A single transcribed utterance belonging to a session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscriptSegment {
    pub id: Uuid,
    pub session_id: Uuid,
    pub seq: i64,
    pub speaker: Speaker,
    pub text: String,
    /// Offset in milliseconds from session start.
    pub start_ms: i64,
    /// End offset in milliseconds from session start.
    pub end_ms: i64,
    pub confidence: Option<f32>,
    pub language: Option<String>,
    pub provider: String,
    pub created_at: DateTime<Utc>,
}

/// Session combined with all of its ordered transcript segments.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionWithTranscript {
    pub session: Session,
    pub segments: Vec<TranscriptSegment>,
    pub full_text: String,
}

/// Supported export formats for full transcripts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TranscriptFormat {
    Json,
    Text,
    Markdown,
    Srt,
}

impl TranscriptFormat {
    pub fn from_query(s: Option<&str>) -> Self {
        match s.map(|v| v.to_ascii_lowercase()).as_deref() {
            Some("text") | Some("txt") => TranscriptFormat::Text,
            Some("markdown") | Some("md") => TranscriptFormat::Markdown,
            Some("srt") => TranscriptFormat::Srt,
            _ => TranscriptFormat::Json,
        }
    }
}

/// Full-text search hit returned by SQLite FTS5.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub segment: TranscriptSegment,
    pub session_title: String,
    pub session_started_at: DateTime<Utc>,
    pub snippet: String,
    pub score: f64,
}

/// Registered webhook destination for pushing real-time transcription events to local tools.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookConfig {
    pub id: Uuid,
    pub url: String,
    /// Optional HMAC-SHA256 signing secret (redacted in list responses).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    pub has_secret: bool,
    /// Subscribed event types, e.g. ["segment.created", "session.started", "session.ended"], or ["*"].
    pub events: Vec<String>,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
}

/// Audit log record of a webhook delivery attempt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookDelivery {
    pub id: Uuid,
    pub webhook_id: Uuid,
    pub event_type: String,
    pub status_code: Option<u16>,
    pub success: bool,
    pub attempts: u32,
    pub error: Option<String>,
    pub delivered_at: DateTime<Utc>,
}

/// Real-time event emitted over WebSocket, SSE, and Webhooks.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", content = "data")]
pub enum StreamEvent {
    #[serde(rename = "session.started")]
    SessionStarted {
        session: Session,
    },
    #[serde(rename = "session.paused")]
    SessionPaused {
        session_id: Uuid,
        timestamp: DateTime<Utc>,
    },
    #[serde(rename = "session.resumed")]
    SessionResumed {
        session_id: Uuid,
        timestamp: DateTime<Utc>,
    },
    #[serde(rename = "session.ended")]
    SessionEnded {
        session: Session,
        full_text: String,
        segment_count: usize,
    },
    #[serde(rename = "segment.created")]
    SegmentCreated {
        segment: TranscriptSegment,
    },
    #[serde(rename = "provider.changed")]
    ProviderChanged {
        provider: String,
        timestamp: DateTime<Utc>,
    },
    #[serde(rename = "audio.level")]
    AudioLevel {
        session_id: Uuid,
        speaker: Speaker,
        rms: f32,
        speaking: bool,
    },
}

impl StreamEvent {
    pub fn event_name(&self) -> &'static str {
        match self {
            StreamEvent::SessionStarted { .. } => "session.started",
            StreamEvent::SessionPaused { .. } => "session.paused",
            StreamEvent::SessionResumed { .. } => "session.resumed",
            StreamEvent::SessionEnded { .. } => "session.ended",
            StreamEvent::SegmentCreated { .. } => "segment.created",
            StreamEvent::ProviderChanged { .. } => "provider.changed",
            StreamEvent::AudioLevel { .. } => "audio.level",
        }
    }

    pub fn session_id(&self) -> Option<Uuid> {
        match self {
            StreamEvent::SessionStarted { session } => Some(session.id),
            StreamEvent::SessionPaused { session_id, .. } => Some(*session_id),
            StreamEvent::SessionResumed { session_id, .. } => Some(*session_id),
            StreamEvent::SessionEnded { session, .. } => Some(session.id),
            StreamEvent::SegmentCreated { segment } => Some(segment.session_id),
            StreamEvent::ProviderChanged { .. } => None,
            StreamEvent::AudioLevel { session_id, .. } => Some(*session_id),
        }
    }
}

/// Information about a detected audio input or system loopback device.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioDeviceInfo {
    pub name: String,
    pub kind: String, // "microphone" | "system_loopback" | "output"
    pub is_default: bool,
    pub sample_rate: Option<u32>,
    pub channels: Option<u16>,
    pub backend: String,
}

/// Raw 16kHz mono f32 audio chunk emitted by VAD for transcription.
#[derive(Debug, Clone)]
pub struct AudioSegment {
    pub session_id: Uuid,
    pub speaker: Speaker,
    pub start_ms: i64,
    pub end_ms: i64,
    pub sample_rate: u32,
    pub samples: Vec<f32>,
    pub language_hint: Option<String>,
}

/// Options when starting a recording session.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StartRecordingRequest {
    pub title: Option<String>,
    pub source: Option<String>,
    pub tags: Option<Vec<String>>,
    pub metadata: Option<HashMap<String, serde_json::Value>>,
    pub capture_mic: Option<bool>,
    pub capture_system: Option<bool>,
    pub mic_device: Option<String>,
    pub system_device: Option<String>,
    pub provider: Option<String>,
    pub language: Option<String>,
    pub save_audio: Option<bool>,
}

/// Format milliseconds as `HH:MM:SS`.
pub fn format_timestamp_hms(ms: i64) -> String {
    let total_secs = (ms.max(0)) / 1000;
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}")
}

/// Format milliseconds as SRT timestamp `HH:MM:SS,mmm`.
pub fn format_timestamp_srt(ms: i64) -> String {
    let clamped = ms.max(0);
    let total_secs = clamped / 1000;
    let millis = clamped % 1000;
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02},{millis:03}")
}

/// Render segments into clean plain text, markdown, or SRT subtitles.
pub fn format_transcript(
    session: &Session,
    segments: &[TranscriptSegment],
    format: TranscriptFormat,
) -> String {
    match format {
        TranscriptFormat::Text => segments
            .iter()
            .map(|s| {
                format!(
                    "[{}] {}: {}",
                    format_timestamp_hms(s.start_ms),
                    s.speaker.display_label(),
                    s.text.trim()
                )
            })
            .collect::<Vec<_>>()
            .join("\n"),
        TranscriptFormat::Markdown => {
            let mut out = format!(
                "# {}\n\n- **Session ID**: `{}`\n- **Started**: {}\n- **Provider**: `{}`\n",
                session.title,
                session.id,
                session.started_at.to_rfc3339(),
                session.provider
            );
            if !session.tags.is_empty() {
                out.push_str(&format!("- **Tags**: {}\n", session.tags.join(", ")));
            }
            out.push_str("\n---\n\n");
            for s in segments {
                out.push_str(&format!(
                    "**[{}] {}**: {}\n\n",
                    format_timestamp_hms(s.start_ms),
                    s.speaker.display_label(),
                    s.text.trim()
                ));
            }
            out
        }
        TranscriptFormat::Srt => segments
            .iter()
            .enumerate()
            .map(|(idx, s)| {
                format!(
                    "{}\n{} --> {}\n{}: {}\n",
                    idx + 1,
                    format_timestamp_srt(s.start_ms),
                    format_timestamp_srt(s.end_ms.max(s.start_ms + 500)),
                    s.speaker.display_label(),
                    s.text.trim()
                )
            })
            .collect::<Vec<_>>()
            .join("\n"),
        TranscriptFormat::Json => {
            serde_json::to_string_pretty(&SessionWithTranscript {
                session: session.clone(),
                segments: segments.to_vec(),
                full_text: format_transcript(session, segments, TranscriptFormat::Text),
            })
            .unwrap_or_default()
        }
    }
}
