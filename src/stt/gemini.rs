use crate::audio::resample::encode_wav_16k_mono;
use crate::models::AudioSegment;
use crate::stt::{Transcriber, TranscriptionResult};
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use base64::Engine;

/// Google Gemini multimodal audio transcription provider.
pub struct GeminiTranscriber {
    api_key: String,
    base_url: String,
    model: String,
    client: reqwest::Client,
}

impl GeminiTranscriber {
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
impl Transcriber for GeminiTranscriber {
    fn name(&self) -> &str {
        "gemini"
    }

    async fn transcribe(&self, audio: &AudioSegment) -> Result<TranscriptionResult> {
        let wav = encode_wav_16k_mono(&audio.samples)?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(wav);

        let url = format!(
            "{}/models/{}:generateContent?key={}",
            self.base_url.trim_end_matches('/'),
            self.model,
            self.api_key
        );

        let lang_note = audio
            .language_hint
            .as_deref()
            .filter(|l| !l.is_empty() && *l != "auto")
            .map(|l| format!(" Expected language: {l}."))
            .unwrap_or_default();

        let prompt = format!(
            "Transcribe this audio clip verbatim. Output ONLY the spoken transcript text with proper punctuation and no commentary, timestamps, or labels. If there is only silence or noise, output an empty string.{lang_note}"
        );

        let body = serde_json::json!({
            "contents": [{
                "parts": [
                    { "text": prompt },
                    {
                        "inline_data": {
                            "mime_type": "audio/wav",
                            "data": encoded
                        }
                    }
                ]
            }],
            "generationConfig": {
                "temperature": 0.0
            }
        });

        let resp = self
            .client
            .post(&url)
            .json(&body)
            .send()
            .await
            .context("failed to call Gemini transcription API")?;

        if !resp.status().is_success() {
            let status = resp.status();
            let err_body = resp.text().await.unwrap_or_default();
            return Err(anyhow!("Gemini STT error ({status}): {err_body}"));
        }

        let json: serde_json::Value = resp.json().await?;
        let text = json["candidates"][0]["content"]["parts"][0]["text"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_string();

        Ok(TranscriptionResult {
            text,
            confidence: None,
            language: audio.language_hint.clone(),
            provider: "gemini".into(),
        })
    }
}
