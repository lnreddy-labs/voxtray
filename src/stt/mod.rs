pub mod mock;
pub mod tinyasr;

use crate::config::AppConfig;
use crate::models::AudioSegment;
use anyhow::{anyhow, Result};
use async_trait::async_trait;
use std::sync::Arc;
use tokio::sync::mpsc;

/// Output of an on-device speech-to-text transcription call for a single audio segment.
#[derive(Debug, Clone)]
pub struct TranscriptionResult {
    pub text: String,
    pub confidence: Option<f32>,
    pub language: Option<String>,
    pub provider: String,
}

/// Finalized utterance emitted in real time by a native streaming recognizer (e.g. TinyASR Session).
#[derive(Debug, Clone)]
pub struct LiveUtterance {
    pub text: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub confidence: Option<f32>,
    pub language: Option<String>,
    pub provider: String,
}

#[async_trait]
pub trait Transcriber: Send + Sync {
    fn name(&self) -> &str;
    async fn transcribe(&self, audio: &AudioSegment) -> Result<TranscriptionResult>;

    /// Whether this backend provides a native continuous PCM streaming recognizer
    /// (with built-in neural VAD + end-of-turn + guaranteed stop flush).
    fn supports_live_stream(&self) -> bool {
        false
    }

    /// Blocking live recognition loop meant to run on a dedicated `spawn_blocking` thread.
    /// Reads continuous 16 kHz mono f32 PCM chunks from `pcm_rx` until closed, emits finalized
    /// utterances into `out_tx`, and flushes all buffered audio before returning.
    fn run_live_stream(
        &self,
        _language_hint: Option<String>,
        _pcm_rx: mpsc::UnboundedReceiver<Vec<f32>>,
        _out_tx: mpsc::UnboundedSender<LiveUtterance>,
    ) -> Result<()> {
        Ok(())
    }
}

/// Build the local on-device STT backend (`tinyasr` by default; `mock` for automated tests).
pub fn build_transcriber(provider_name: &str, cfg: &AppConfig) -> Result<Arc<dyn Transcriber>> {
    match provider_name.trim().to_ascii_lowercase().as_str() {
        "tinyasr" | "local" | "offline" | "" => {
            Ok(Arc::new(tinyasr::TinyAsrTranscriber::new(cfg)))
        }
        "mock" => Ok(Arc::new(mock::MockTranscriber)),
        other => Err(anyhow!(
            "unsupported STT backend '{other}'. VoxTray runs 100% locally using `tinyasr` (or `mock` for tests)."
        )),
    }
}
