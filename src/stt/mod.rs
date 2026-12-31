pub mod mock;
pub mod tinyasr;

use crate::config::AppConfig;
use crate::models::AudioSegment;
use anyhow::{anyhow, Result};
use async_trait::async_trait;
use std::sync::Arc;

/// Output of an on-device speech-to-text transcription call for a single audio segment.
#[derive(Debug, Clone)]
pub struct TranscriptionResult {
    pub text: String,
    pub confidence: Option<f32>,
    pub language: Option<String>,
    pub provider: String,
}

#[async_trait]
pub trait Transcriber: Send + Sync {
    fn name(&self) -> &str;
    async fn transcribe(&self, audio: &AudioSegment) -> Result<TranscriptionResult>;
}

/// Build the local on-device STT backend (`tinyasr` by default; `mock` for automated tests).
pub fn build_transcriber(provider_name: &str, cfg: &AppConfig) -> Result<Arc<dyn Transcriber>> {
    match provider_name.trim().to_ascii_lowercase().as_str() {
        "tinyasr" | "local" | "offline" | "" => {
            Ok(Arc::new(tinyasr::TinyAsrTranscriber::new(cfg)))
        }
        "mock" => Ok(Arc::new(mock::MockTranscriber::default())),
        other => Err(anyhow!(
            "unsupported STT backend '{other}'. VoxTray runs 100% locally using `tinyasr` (or `mock` for tests)."
        )),
    }
}
