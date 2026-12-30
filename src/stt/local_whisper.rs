use crate::audio::resample::encode_wav_16k_mono;
use crate::config::AppConfig;
use crate::models::AudioSegment;
use crate::stt::{Transcriber, TranscriptionResult};
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use reqwest::multipart::{Form, Part};
use std::path::PathBuf;
#[cfg(feature = "local-whisper")]
use std::sync::{Arc, Mutex};

/// Offline local Whisper transcription provider.
///
/// Supports two modes seamlessly:
/// 1. **Embedded native `whisper.cpp`** (via `whisper-rs`, default build feature) using a local GGML model.
/// 2. **Local Whisper HTTP server** (e.g., `faster-whisper-server`, `speaches`, or `whisper-server`)
///    when `stt.local_whisper.server_url` / `VOXTRAY_WHISPER_SERVER_URL` is configured.
pub struct LocalWhisperTranscriber {
    model_name: String,
    #[allow(dead_code)]
    model_path: PathBuf,
    server_url: Option<String>,
    #[allow(dead_code)]
    threads: i32,
    http: reqwest::Client,
    #[cfg(feature = "local-whisper")]
    ctx_cache: Arc<Mutex<Option<Arc<whisper_rs::WhisperContext>>>>,
}

impl LocalWhisperTranscriber {
    pub fn new(cfg: &AppConfig) -> Self {
        Self {
            model_name: cfg.stt.local_whisper.model_name.clone(),
            model_path: cfg.whisper_model_path(),
            server_url: cfg.stt.local_whisper.server_url.clone(),
            threads: cfg.stt.local_whisper.threads.max(1),
            http: reqwest::Client::new(),
            #[cfg(feature = "local-whisper")]
            ctx_cache: Arc::new(Mutex::new(None)),
        }
    }

    async fn transcribe_via_local_server(
        &self,
        server_url: &str,
        audio: &AudioSegment,
    ) -> Result<TranscriptionResult> {
        let wav = encode_wav_16k_mono(&audio.samples)?;
        let url = format!("{}/audio/transcriptions", server_url.trim_end_matches('/'));
        let file_part = Part::bytes(wav)
            .file_name("segment.wav")
            .mime_str("audio/wav")?;

        let mut form = Form::new()
            .part("file", file_part)
            .text("model", self.model_name.clone())
            .text("response_format", "verbose_json");

        if let Some(lang) = &audio.language_hint {
            form = form.text("language", lang.clone());
        }

        let resp = self
            .http
            .post(&url)
            .multipart(form)
            .send()
            .await
            .with_context(|| format!("failed to call local Whisper server at {url}"))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!("local Whisper server returned {status}: {body}"));
        }

        let json: serde_json::Value = resp.json().await?;
        let text = json
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let language = json
            .get("language")
            .and_then(|v| v.as_str())
            .map(String::from);

        Ok(TranscriptionResult {
            text,
            confidence: None,
            language,
            provider: "local_whisper".into(),
        })
    }
}

#[async_trait]
impl Transcriber for LocalWhisperTranscriber {
    fn name(&self) -> &str {
        "local_whisper"
    }

    async fn transcribe(&self, audio: &AudioSegment) -> Result<TranscriptionResult> {
        // If user configured a local faster-whisper / whisper-server endpoint, delegate to it.
        if let Some(server_url) = &self.server_url {
            return self.transcribe_via_local_server(server_url, audio).await;
        }

        #[cfg(feature = "local-whisper")]
        {
            if !self.model_path.exists() {
                return Err(anyhow!(
                    "local Whisper model '{}' not found at {}. Run `voxtray model download {}` or POST /api/v1/models/download first, or switch provider to openai/deepgram/gemini.",
                    self.model_name,
                    self.model_path.display(),
                    self.model_name
                ));
            }

            let cache = self.ctx_cache.clone();
            let model_path = self.model_path.clone();
            let samples = audio.samples.clone();
            let language = audio.language_hint.clone();
            let threads = self.threads;

            let (text, detected_lang) = tokio::task::spawn_blocking(move || -> Result<(String, Option<String>)> {
                let ctx = {
                    let mut guard = cache.lock().expect("whisper context mutex poisoned");
                    if let Some(existing) = guard.as_ref() {
                        existing.clone()
                    } else {
                        whisper_rs::install_whisper_tracing_trampoline();
                        let path_str = model_path
                            .to_str()
                            .ok_or_else(|| anyhow!("non-UTF8 whisper model path"))?;
                        let loaded = Arc::new(
                            whisper_rs::WhisperContext::new_with_params(
                                path_str,
                                whisper_rs::WhisperContextParameters::default(),
                            )
                            .map_err(|e| anyhow!("failed to load Whisper GGML model: {e}"))?,
                        );
                        *guard = Some(loaded.clone());
                        loaded
                    }
                };

                let mut state = ctx
                    .create_state()
                    .map_err(|e| anyhow!("failed to create whisper state: {e}"))?;
                let mut params = whisper_rs::FullParams::new(
                    whisper_rs::SamplingStrategy::Greedy { best_of: 1 },
                );
                params.set_n_threads(threads);
                params.set_print_special(false);
                params.set_print_progress(false);
                params.set_print_realtime(false);
                params.set_print_timestamps(false);
                params.set_suppress_blank(true);
                params.set_no_context(true);
                if let Some(lang) = language.as_deref() {
                    if !lang.is_empty() && lang != "auto" {
                        params.set_language(Some(lang));
                    }
                }

                state
                    .full(params, &samples)
                    .map_err(|e| anyhow!("whisper inference failed: {e}"))?;

                let num_segments = state
                    .full_n_segments()
                    .map_err(|e| anyhow!("failed to query whisper segment count: {e}"))?;
                let mut out = String::new();
                for i in 0..num_segments {
                    if let Ok(seg_text) = state.full_get_segment_text(i) {
                        out.push_str(&seg_text);
                    }
                }
                Ok((out.trim().to_string(), language))
            })
            .await
            .context("whisper worker task panicked")??;

            return Ok(TranscriptionResult {
                text,
                confidence: None,
                language: detected_lang,
                provider: "local_whisper".into(),
            });
        }

        #[cfg(not(feature = "local-whisper"))]
        {
            Err(anyhow!(
                "built without embedded `local-whisper` feature and `stt.local_whisper.server_url` is unset. Rebuild with `--features local-whisper`, point `VOXTRAY_WHISPER_SERVER_URL` to a local faster-whisper-server, or switch provider to openai/deepgram/gemini."
            ))
        }
    }
}
