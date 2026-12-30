use crate::audio::resample::encode_wav_16k_mono;
use crate::models::AudioSegment;
use crate::stt::{Transcriber, TranscriptionResult};
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;

/// Deepgram Nova-2 / Nova-3 REST transcription provider.
pub struct DeepgramTranscriber {
    api_key: String,
    base_url: String,
    model: String,
    client: reqwest::Client,
}

impl DeepgramTranscriber {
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
impl Transcriber for DeepgramTranscriber {
    fn name(&self) -> &str {
        "deepgram"
    }

    async fn transcribe(&self, audio: &AudioSegment) -> Result<TranscriptionResult> {
        let wav = encode_wav_16k_mono(&audio.samples)?;
        let mut url = format!(
            "{}/listen?model={}&smart_format=true&punctuate=true",
            self.base_url.trim_end_matches('/'),
            self.model
        );
        if let Some(lang) = &audio.language_hint {
            if !lang.is_empty() && lang != "auto" {
                url.push_str(&format!("&language={lang}"));
            } else {
                url.push_str("&detect_language=true");
            }
        } else {
            url.push_str("&detect_language=true");
        }

        let resp = self
            .client
            .post(&url)
            .header("Authorization", format!("Token {}", self.api_key))
            .header("Content-Type", "audio/wav")
            .body(wav)
            .send()
            .await
            .with_context(|| format!("failed to call Deepgram API at {url}"))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!("Deepgram STT error ({status}): {body}"));
        }

        let json: serde_json::Value = resp.json().await?;
        let alt = &json["results"]["channels"][0]["alternatives"][0];
        let text = alt["transcript"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_string();
        let confidence = alt["confidence"].as_f64().map(|v| v as f32);
        let language = json["results"]["channels"][0]["detected_language"]
            .as_str()
            .map(String::from)
            .or_else(|| audio.language_hint.clone());

        Ok(TranscriptionResult {
            text,
            confidence,
            language,
            provider: "deepgram".into(),
        })
    }
}
