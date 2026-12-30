use crate::audio::resample::encode_wav_16k_mono;
use crate::models::AudioSegment;
use crate::stt::{Transcriber, TranscriptionResult};
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use reqwest::multipart::{Form, Part};

/// OpenAI Whisper / GPT-4o-Transcribe provider (also compatible with Groq & OpenAI-compatible STT APIs).
pub struct OpenAiTranscriber {
    api_key: String,
    base_url: String,
    model: String,
    client: reqwest::Client,
}

impl OpenAiTranscriber {
    pub fn new(api_key: String, base_url: String, model: String) -> Self {
        Self {
            api_key,
            base_url,
            model,
            client: reqwest::Client::new(),
        }
    }
}

#[async_trait]
impl Transcriber for OpenAiTranscriber {
    fn name(&self) -> &str {
        "openai"
    }

    async fn transcribe(&self, audio: &AudioSegment) -> Result<TranscriptionResult> {
        let wav = encode_wav_16k_mono(&audio.samples)?;
        let url = format!("{}/audio/transcriptions", self.base_url.trim_end_matches('/'));
        let file_part = Part::bytes(wav)
            .file_name("segment.wav")
            .mime_str("audio/wav")?;

        let mut form = Form::new()
            .part("file", file_part)
            .text("model", self.model.clone())
            .text("response_format", "verbose_json");

        if let Some(lang) = &audio.language_hint {
            if !lang.is_empty() && lang != "auto" {
                form = form.text("language", lang.clone());
            }
        }

        let resp = self
            .client
            .post(&url)
            .bearer_auth(&self.api_key)
            .multipart(form)
            .send()
            .await
            .with_context(|| format!("failed to call OpenAI transcription API at {url}"))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!("OpenAI STT error ({status}): {body}"));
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
            provider: "openai".into(),
        })
    }
}
