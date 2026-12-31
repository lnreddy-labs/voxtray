pub mod deepgram;
pub mod gemini;
pub mod mock;
pub mod openai;
pub mod tinyasr;

use crate::config::AppConfig;
use crate::models::AudioSegment;
use anyhow::{anyhow, Result};
use async_trait::async_trait;
use std::sync::Arc;

/// Output of a speech-to-text transcription call for a single audio segment.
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

/// Build the requested STT provider from configuration.
pub fn build_transcriber(provider_name: &str, cfg: &AppConfig) -> Result<Arc<dyn Transcriber>> {
    match provider_name.trim().to_ascii_lowercase().as_str() {
        "tinyasr" | "local" | "offline" => {
            Ok(Arc::new(tinyasr::TinyAsrTranscriber::new(cfg)))
        }
        "openai" => {
            let api_key = cfg
                .stt
                .openai
                .api_key
                .clone()
                .ok_or_else(|| anyhow!("OpenAI STT requires `OPENAI_API_KEY` or `stt.openai.api_key`"))?;
            Ok(Arc::new(openai::OpenAiTranscriber::new(
                api_key,
                cfg.stt.openai.base_url.clone(),
                cfg.stt.openai.model.clone(),
            )))
        }
        "deepgram" => {
            let api_key = cfg
                .stt
                .deepgram
                .api_key
                .clone()
                .ok_or_else(|| anyhow!("Deepgram STT requires `DEEPGRAM_API_KEY` or `stt.deepgram.api_key`"))?;
            Ok(Arc::new(deepgram::DeepgramTranscriber::new(
                api_key,
                cfg.stt.deepgram.base_url.clone(),
                cfg.stt.deepgram.model.clone(),
            )))
        }
        "gemini" => {
            let api_key = cfg
                .stt
                .gemini
                .api_key
                .clone()
                .ok_or_else(|| anyhow!("Gemini STT requires `GEMINI_API_KEY` or `stt.gemini.api_key`"))?;
            Ok(Arc::new(gemini::GeminiTranscriber::new(
                api_key,
                cfg.stt.gemini.base_url.clone(),
                cfg.stt.gemini.model.clone(),
            )))
        }
        "mock" => Ok(Arc::new(mock::MockTranscriber::default())),
        other => Err(anyhow!(
            "unknown STT provider '{other}'. Supported: tinyasr, openai, deepgram, gemini, mock"
        )),
    }
}
