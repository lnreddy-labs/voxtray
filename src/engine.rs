use crate::audio::resample::{decode_wav_to_16k_mono, TARGET_SAMPLE_RATE};
use crate::audio::{list_audio_devices, ActiveCapture, CaptureOptions};
use crate::config::AppConfig;
use crate::events::{EventBus, WebhookDispatcher};
use crate::models::{
    format_transcript, AudioDeviceInfo, AudioSegment, Session, SessionStatus,
    SessionWithTranscript, Speaker, StartRecordingRequest, StreamEvent, TranscriptFormat,
    TranscriptSegment, WebhookConfig,
};
use crate::storage::Storage;
use crate::stt::{build_transcriber, Transcriber};
use anyhow::{anyhow, Result};
use chrono::Utc;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use tokio::sync::{mpsc, Mutex};
use tracing::{error, info, warn};
use uuid::Uuid;

struct ActiveRecording {
    session: Session,
    capture: ActiveCapture,
    utterance_tx: Option<mpsc::UnboundedSender<(Speaker, crate::stt::LiveUtterance)>>,
    segment_tx: Option<mpsc::UnboundedSender<AudioSegment>>,
    utterance_worker: tokio::task::JoinHandle<()>,
    segment_worker: tokio::task::JoinHandle<()>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DaemonStatus {
    pub recording: bool,
    pub paused: bool,
    pub current_session: Option<Session>,
    pub active_mic_device: Option<String>,
    pub active_system_device: Option<String>,
    pub capture_warnings: Vec<String>,
    pub active_provider: String,
    pub live_subscribers: usize,
    pub total_sessions: usize,
    pub total_segments: usize,
    pub active_webhooks: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct StartRecordingResponse {
    pub session: Session,
    pub mic_device: Option<String>,
    pub system_device: Option<String>,
    pub warnings: Vec<String>,
}

/// Central runtime engine coordinating audio capture, STT workers, SQLite storage,
/// live streaming events, and webhook delivery.
pub struct AppEngine {
    config: RwLock<AppConfig>,
    pub storage: Storage,
    pub events: EventBus,
    pub webhooks: Arc<WebhookDispatcher>,
    transcriber: RwLock<Arc<dyn Transcriber>>,
    active: Mutex<Option<ActiveRecording>>,
    _webhook_task: tokio::task::JoinHandle<()>,
}

impl AppEngine {
    pub fn new(config: AppConfig, storage: Storage) -> Result<Arc<Self>> {
        // Seed any static webhooks defined in TOML config (deduplicated by URL).
        if !config.webhooks.is_empty() {
            let existing = storage.list_webhooks(false).unwrap_or_default();
            for swh in &config.webhooks {
                if !existing.iter().any(|w| w.url == swh.url) {
                    let wh = WebhookConfig {
                        id: Uuid::new_v4(),
                        url: swh.url.clone(),
                        secret: swh.secret.clone(),
                        has_secret: swh.secret.as_deref().is_some_and(|s| !s.is_empty()),
                        events: swh.events.clone(),
                        enabled: true,
                        created_at: Utc::now(),
                    };
                    let _ = storage.upsert_webhook(&wh);
                }
            }
        }

        let transcriber = match build_transcriber(&config.stt.provider, &config) {
            Ok(t) => t,
            Err(e) => {
                warn!(
                    provider = %config.stt.provider,
                    error = %e,
                    "configured STT provider unavailable at startup; falling back to tinyasr"
                );
                build_transcriber("tinyasr", &config)?
            }
        };

        let events = EventBus::new(512);
        let webhooks = Arc::new(WebhookDispatcher::new(storage.clone()));
        let webhook_task = webhooks.spawn_listener(&events);

        Ok(Arc::new(Self {
            config: RwLock::new(config),
            storage,
            events,
            webhooks,
            transcriber: RwLock::new(transcriber),
            active: Mutex::new(None),
            _webhook_task: webhook_task,
        }))
    }

    pub fn config_snapshot(&self) -> AppConfig {
        self.config.read().expect("config lock poisoned").clone()
    }

    pub fn active_provider_name(&self) -> String {
        self.transcriber
            .read()
            .expect("transcriber lock poisoned")
            .name()
            .to_string()
    }

    /// Hot-update local TinyASR language, language pack, beam width, and context-biasing hotwords
    /// without restarting the tray daemon.
    pub fn configure_stt(
        &self,
        language: Option<String>,
        model_pack: Option<String>,
        hotwords: Option<Vec<String>>,
        beam: Option<usize>,
    ) -> Result<serde_json::Value> {
        let updated_cfg = {
            let mut cfg_guard = self.config.write().expect("config lock poisoned");
            if let Some(lang) = language {
                let clean = lang.trim().to_string();
                if !clean.is_empty() {
                    if model_pack.is_none() {
                        cfg_guard.stt.tinyasr.model_pack =
                            crate::stt::tinyasr::resolve_pack_alias(&clean);
                    }
                    cfg_guard.stt.language = Some(clean);
                }
            }
            if let Some(pack) = model_pack {
                let clean = pack.trim().to_string();
                if !clean.is_empty() {
                    cfg_guard.stt.tinyasr.model_pack =
                        crate::stt::tinyasr::resolve_pack_alias(&clean);
                }
            }
            if let Some(words) = hotwords {
                cfg_guard.stt.tinyasr.hotwords = words;
            }
            if let Some(b) = beam {
                cfg_guard.stt.tinyasr.beam = b.clamp(1, 8);
            }
            cfg_guard.clone()
        };

        let active_name = self.active_provider_name();
        let next = build_transcriber(&active_name, &updated_cfg)?;
        {
            let mut guard = self.transcriber.write().expect("transcriber lock poisoned");
            *guard = next;
        }
        let summary = format!(
            "{}:{}",
            updated_cfg.stt.tinyasr.model_pack,
            updated_cfg.stt.language.as_deref().unwrap_or("en")
        );
        self.events.publish(StreamEvent::ProviderChanged {
            provider: summary,
            timestamp: Utc::now(),
        });
        info!(
            pack = %updated_cfg.stt.tinyasr.model_pack,
            lang = ?updated_cfg.stt.language,
            "Updated local TinyASR configuration"
        );
        Ok(updated_cfg.redacted()["stt"].clone())
    }

    pub fn list_devices(&self) -> Vec<AudioDeviceInfo> {
        list_audio_devices()
    }

    pub async fn status(&self) -> Result<DaemonStatus> {
        let (total_sessions, total_segments, active_webhooks) = self.storage.stats()?;
        let active_guard = self.active.lock().await;
        let (recording, paused, current_session, mic_dev, sys_dev, warnings) =
            if let Some(act) = active_guard.as_ref() {
                let fresh = self
                    .storage
                    .get_session(act.session.id)?
                    .unwrap_or_else(|| act.session.clone());
                (
                    true,
                    act.capture.is_paused(),
                    Some(fresh),
                    act.capture.mic_device_name.clone(),
                    act.capture.system_device_name.clone(),
                    act.capture.warnings.clone(),
                )
            } else {
                (false, false, None, None, None, Vec::new())
            };

        Ok(DaemonStatus {
            recording,
            paused,
            current_session,
            active_mic_device: mic_dev,
            active_system_device: sys_dev,
            capture_warnings: warnings,
            active_provider: self.active_provider_name(),
            live_subscribers: self.events.subscriber_count(),
            total_sessions,
            total_segments,
            active_webhooks,
        })
    }

    pub async fn current_session(&self) -> Result<Option<SessionWithTranscript>> {
        let sid = {
            let guard = self.active.lock().await;
            guard.as_ref().map(|a| a.session.id)
        };
        match sid {
            Some(id) => self.get_session_with_transcript(id),
            None => Ok(None),
        }
    }

    pub fn get_session_with_transcript(&self, id: Uuid) -> Result<Option<SessionWithTranscript>> {
        let Some(session) = self.storage.get_session(id)? else {
            return Ok(None);
        };
        let segments = self.storage.get_segments(id)?;
        let full_text = format_transcript(&session, &segments, TranscriptFormat::Text);
        Ok(Some(SessionWithTranscript {
            session,
            segments,
            full_text,
        }))
    }

    /// Start a new dual-channel recording & transcription session.
    pub async fn start_recording(
        &self,
        req: StartRecordingRequest,
    ) -> Result<StartRecordingResponse> {
        let mut active_guard = self.active.lock().await;
        if let Some(existing) = active_guard.as_ref() {
            return Err(anyhow!(
                "already recording session {} ('{}'); stop it before starting a new one",
                existing.session.id,
                existing.session.title
            ));
        }

        let cfg = self.config_snapshot();
        let transcriber = if let Some(override_provider) = req.provider.as_deref() {
            build_transcriber(override_provider, &cfg)?
        } else {
            self.transcriber
                .read()
                .expect("transcriber lock poisoned")
                .clone()
        };

        let now = Utc::now();
        let session_id = Uuid::new_v4();
        let title = req
            .title
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| format!("Session {}", now.format("%Y-%m-%d %H:%M")));
        let save_audio = req.save_audio.unwrap_or(cfg.storage.save_audio_default);
        let save_wav_path = if save_audio {
            Some(cfg.recordings_dir().join(format!("{session_id}.wav")))
        } else {
            None
        };

        let session = Session {
            id: session_id,
            title,
            source: req.source.unwrap_or_else(|| "meeting".into()),
            status: SessionStatus::Recording,
            provider: transcriber.name().to_string(),
            started_at: now,
            ended_at: None,
            audio_path: save_wav_path.as_ref().map(|p| p.display().to_string()),
            tags: req.tags.unwrap_or_default(),
            metadata: req.metadata.unwrap_or_default(),
            segment_count: 0,
        };
        self.storage.create_session(&session)?;

        let (utterance_tx, mut utterance_rx) =
            mpsc::unbounded_channel::<(Speaker, crate::stt::LiveUtterance)>();
        let (segment_tx, mut segment_rx) = mpsc::unbounded_channel::<AudioSegment>();

        let capture = ActiveCapture::start(
            CaptureOptions {
                session_id,
                capture_mic: req.capture_mic.unwrap_or(cfg.audio.capture_mic_default),
                capture_system: req
                    .capture_system
                    .unwrap_or(cfg.audio.capture_system_default),
                mic_device: req.mic_device.or_else(|| cfg.audio.mic_device.clone()),
                system_device: req
                    .system_device
                    .or_else(|| cfg.audio.system_device.clone()),
                language_hint: req.language.or_else(|| cfg.stt.language.clone()),
                audio_cfg: cfg.audio.clone(),
                save_wav_path,
            },
            transcriber.clone(),
            utterance_tx.clone(),
            segment_tx.clone(),
            self.events.sender(),
        )?;

        let storage_live = self.storage.clone();
        let events_live = self.events.clone();
        let utterance_worker = tokio::spawn(async move {
            while let Some((speaker, utt)) = utterance_rx.recv().await {
                let text = utt.text.trim().to_string();
                if text.is_empty() {
                    continue;
                }
                let seq = storage_live.next_segment_seq(session_id).unwrap_or(1);
                let seg = TranscriptSegment {
                    id: Uuid::new_v4(),
                    session_id,
                    seq,
                    speaker,
                    text,
                    start_ms: utt.start_ms,
                    end_ms: utt.end_ms,
                    confidence: utt.confidence,
                    language: utt.language,
                    provider: utt.provider,
                    created_at: Utc::now(),
                };
                if let Err(e) = storage_live.insert_segment(&seg) {
                    error!(error = %e, "failed to save live transcript segment");
                    continue;
                }
                events_live.publish(StreamEvent::SegmentCreated { segment: seg });
            }
        });

        let storage = self.storage.clone();
        let events = self.events.clone();
        let segment_worker = tokio::spawn(async move {
            while let Some(audio_seg) = segment_rx.recv().await {
                match transcriber.transcribe(&audio_seg).await {
                    Ok(res) => {
                        let text = res.text.trim().to_string();
                        if text.is_empty() {
                            continue;
                        }
                        let seq = storage.next_segment_seq(audio_seg.session_id).unwrap_or(1);
                        let seg = TranscriptSegment {
                            id: Uuid::new_v4(),
                            session_id: audio_seg.session_id,
                            seq,
                            speaker: audio_seg.speaker,
                            text,
                            start_ms: audio_seg.start_ms,
                            end_ms: audio_seg.end_ms,
                            confidence: res.confidence,
                            language: res.language,
                            provider: res.provider,
                            created_at: Utc::now(),
                        };
                        if let Err(e) = storage.insert_segment(&seg) {
                            error!(error = %e, "failed to save transcript segment");
                            continue;
                        }
                        events.publish(StreamEvent::SegmentCreated { segment: seg });
                    }
                    Err(e) => {
                        warn!(
                            session_id = %audio_seg.session_id,
                            speaker = %audio_seg.speaker,
                            error = %e,
                            "STT transcription failed for segment"
                        );
                    }
                }
            }
        });

        let response = StartRecordingResponse {
            session: session.clone(),
            mic_device: capture.mic_device_name.clone(),
            system_device: capture.system_device_name.clone(),
            warnings: capture.warnings.clone(),
        };

        *active_guard = Some(ActiveRecording {
            session: session.clone(),
            capture,
            utterance_tx: Some(utterance_tx),
            segment_tx: Some(segment_tx),
            utterance_worker,
            segment_worker,
        });

        self.events.publish(StreamEvent::SessionStarted { session });
        info!(session_id = %response.session.id, title = %response.session.title, "Recording started");
        Ok(response)
    }

    /// Stop active recording, flush trailing speech buffers, finalize transcript, and emit `session.ended`.
    pub async fn stop_recording(&self) -> Result<Option<SessionWithTranscript>> {
        let active = {
            let mut guard = self.active.lock().await;
            guard.take()
        };

        let Some(mut act) = active else {
            return Ok(None);
        };

        let session_id = act.session.id;
        // 1. Stop audio streams, finalize WAV writers, and flush live TinyASR Sessions / VAD buffers.
        act.capture.stop().await;
        // 2. Drop both senders so both workers drain 100% of remaining flushed segments before returning.
        drop(act.utterance_tx.take());
        drop(act.segment_tx.take());
        let _ = act.utterance_worker.await;
        let _ = act.segment_worker.await;

        let ended_at = Utc::now();
        self.storage
            .update_session_status(session_id, SessionStatus::Stopped, Some(ended_at))?;

        let full = self
            .get_session_with_transcript(session_id)?
            .ok_or_else(|| anyhow!("session disappeared while stopping"))?;

        self.events.publish(StreamEvent::SessionEnded {
            session: full.session.clone(),
            full_text: full.full_text.clone(),
            segment_count: full.segments.len(),
        });
        info!(
            session_id = %session_id,
            segments = full.segments.len(),
            "Recording stopped and finalized"
        );
        Ok(Some(full))
    }

    pub async fn pause_recording(&self) -> Result<Session> {
        let mut guard = self.active.lock().await;
        let act = guard
            .as_mut()
            .ok_or_else(|| anyhow!("no active recording session to pause"))?;
        act.capture.set_paused(true);
        act.session.status = SessionStatus::Paused;
        self.storage
            .update_session_status(act.session.id, SessionStatus::Paused, None)?;
        self.events.publish(StreamEvent::SessionPaused {
            session_id: act.session.id,
            timestamp: Utc::now(),
        });
        Ok(self
            .storage
            .get_session(act.session.id)?
            .unwrap_or_else(|| act.session.clone()))
    }

    pub async fn resume_recording(&self) -> Result<Session> {
        let mut guard = self.active.lock().await;
        let act = guard
            .as_mut()
            .ok_or_else(|| anyhow!("no active recording session to resume"))?;
        act.capture.set_paused(false);
        act.session.status = SessionStatus::Recording;
        self.storage
            .update_session_status(act.session.id, SessionStatus::Recording, None)?;
        self.events.publish(StreamEvent::SessionResumed {
            session_id: act.session.id,
            timestamp: Utc::now(),
        });
        Ok(self
            .storage
            .get_session(act.session.id)?
            .unwrap_or_else(|| act.session.clone()))
    }

    pub async fn toggle_recording(&self) -> Result<serde_json::Value> {
        let is_active = self.active.lock().await.is_some();
        if is_active {
            let stopped = self.stop_recording().await?;
            Ok(serde_json::json!({ "action": "stopped", "result": stopped }))
        } else {
            let started = self.start_recording(StartRecordingRequest::default()).await?;
            Ok(serde_json::json!({ "action": "started", "result": started }))
        }
    }

    /// Transcribe an uploaded WAV file/clip directly into an existing (or newly created) session.
    /// Ideal for transcribing offline recordings, voice memos, or external audio clips.
    pub async fn transcribe_wav_into_session(
        &self,
        session_id: Option<Uuid>,
        title: Option<String>,
        speaker: Speaker,
        wav_bytes: &[u8],
        provider_override: Option<&str>,
        language_hint: Option<String>,
    ) -> Result<(Session, TranscriptSegment)> {
        let samples = decode_wav_to_16k_mono(wav_bytes)?;
        if samples.is_empty() {
            return Err(anyhow!("WAV audio payload contains zero samples"));
        }

        let cfg = self.config_snapshot();
        let transcriber = if let Some(p) = provider_override {
            build_transcriber(p, &cfg)?
        } else {
            self.transcriber
                .read()
                .expect("transcriber lock poisoned")
                .clone()
        };

        let session = if let Some(sid) = session_id {
            self.storage
                .get_session(sid)?
                .ok_or_else(|| anyhow!("session {sid} not found"))?
        } else {
            let now = Utc::now();
            let s = Session {
                id: Uuid::new_v4(),
                title: title.unwrap_or_else(|| format!("Upload {}", now.format("%Y-%m-%d %H:%M"))),
                source: "api_upload".into(),
                status: SessionStatus::Stopped,
                provider: transcriber.name().to_string(),
                started_at: now,
                ended_at: Some(now),
                audio_path: None,
                tags: vec!["upload".into()],
                metadata: HashMap::new(),
                segment_count: 0,
            };
            self.storage.create_session(&s)?;
            s
        };

        let duration_ms = ((samples.len() as u64 * 1000) / TARGET_SAMPLE_RATE as u64) as i64;
        let existing_segments = self.storage.get_segments(session.id)?;
        let start_ms = existing_segments.last().map(|s| s.end_ms).unwrap_or(0);
        let audio_seg = AudioSegment {
            session_id: session.id,
            speaker,
            start_ms,
            end_ms: start_ms + duration_ms.max(100),
            sample_rate: TARGET_SAMPLE_RATE,
            samples,
            language_hint: language_hint.or_else(|| cfg.stt.language.clone()),
        };

        let res = transcriber.transcribe(&audio_seg).await?;
        let seq = self.storage.next_segment_seq(session.id)?;
        let segment = TranscriptSegment {
            id: Uuid::new_v4(),
            session_id: session.id,
            seq,
            speaker,
            text: res.text.trim().to_string(),
            start_ms: audio_seg.start_ms,
            end_ms: audio_seg.end_ms,
            confidence: res.confidence,
            language: res.language,
            provider: res.provider,
            created_at: Utc::now(),
        };

        self.storage.insert_segment(&segment)?;
        self.events.publish(StreamEvent::SegmentCreated {
            segment: segment.clone(),
        });

        let fresh_session = self
            .storage
            .get_session(session.id)?
            .unwrap_or(session);
        Ok((fresh_session, segment))
    }

    /// Manually insert a transcript segment (useful for external diarizers, notes, or tests).
    pub fn append_segment(
        &self,
        session_id: Uuid,
        speaker: Speaker,
        text: String,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
    ) -> Result<TranscriptSegment> {
        if self.storage.get_session(session_id)?.is_none() {
            return Err(anyhow!("session {session_id} not found"));
        }
        let existing = self.storage.get_segments(session_id)?;
        let base_ms = existing.last().map(|s| s.end_ms).unwrap_or(0);
        let s_ms = start_ms.unwrap_or(base_ms);
        let e_ms = end_ms.unwrap_or(s_ms + 1000);
        let seq = self.storage.next_segment_seq(session_id)?;
        let seg = TranscriptSegment {
            id: Uuid::new_v4(),
            session_id,
            seq,
            speaker,
            text: text.trim().to_string(),
            start_ms: s_ms,
            end_ms: e_ms,
            confidence: Some(1.0),
            language: None,
            provider: "manual".into(),
            created_at: Utc::now(),
        };
        self.storage.insert_segment(&seg)?;
        self.events.publish(StreamEvent::SegmentCreated {
            segment: seg.clone(),
        });
        Ok(seg)
    }
}
