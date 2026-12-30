pub mod deepgram;
pub mod gemini;
pub mod local_whisper;
pub mod mock;
pub mod openai;

use crate::config::AppConfig;
use crate::models::AudioSegment;
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use futures_util::StreamExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::AsyncWriteExt;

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
        "local_whisper" | "whisper" | "local" => {
            Ok(Arc::new(local_whisper::LocalWhisperTranscriber::new(cfg)))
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
            "unknown STT provider '{other}'. Supported: local_whisper, openai, deepgram, gemini, mock"
        )),
    }
}

/// Known Whisper GGML models hosted on HuggingFace (`ggerganov/whisper.cpp`).
pub const KNOWN_WHISPER_MODELS: &[&str] = &[
    "tiny",
    "tiny.en",
    "base",
    "base.en",
    "small",
    "small.en",
    "medium",
    "medium.en",
    "large-v3-turbo",
    "large-v3",
];

/// Download a Whisper GGML `.bin` model into `models_dir` for 100% offline transcription.
pub async fn download_whisper_model(model_name: &str, models_dir: &Path) -> Result<PathBuf> {
    let clean = model_name.trim();
    if clean.is_empty() || clean.contains("..") || clean.contains('/') || clean.contains('\\') {
        return Err(anyhow!("invalid Whisper model name: '{clean}'"));
    }

    tokio::fs::create_dir_all(models_dir)
        .await
        .with_context(|| format!("failed to create models directory {}", models_dir.display()))?;

    let filename = format!("ggml-{clean}.bin");
    let dest = models_dir.join(&filename);
    if dest.exists() {
        return Ok(dest);
    }

    let url = format!(
        "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{filename}"
    );
    let client = reqwest::Client::builder()
        .user_agent("voxtray/0.1")
        .build()?;
    let resp = client
        .get(&url)
        .send()
        .await
        .with_context(|| format!("failed to download model from {url}"))?;
    if !resp.status().is_success() {
        return Err(anyhow!(
            "HuggingFace returned HTTP {} while downloading {url}",
            resp.status()
        ));
    }

    let tmp = models_dir.join(format!("{filename}.part"));
    let mut file = tokio::fs::File::create(&tmp).await?;
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let bytes = chunk?;
        file.write_all(&bytes).await?;
    }
    file.flush().await?;
    drop(file);

    tokio::fs::rename(&tmp, &dest).await?;
    Ok(dest)
}
