use crate::models::AudioSegment;
use crate::stt::{Transcriber, TranscriptionResult};
use anyhow::Result;
use async_trait::async_trait;

/// Deterministic offline mock transcriber for automated testing and Jarvis integration dry-runs.
#[derive(Default)]
pub struct MockTranscriber;

#[async_trait]
impl Transcriber for MockTranscriber {
    fn name(&self) -> &str {
        "mock"
    }

    async fn transcribe(&self, audio: &AudioSegment) -> Result<TranscriptionResult> {
        let duration_ms = (audio.end_ms - audio.start_ms).max(100);
        let text = format!(
            "[mock {} transcript: {}ms, {} samples]",
            audio.speaker.display_label(),
            duration_ms,
            audio.samples.len()
        );
        Ok(TranscriptionResult {
            text,
            confidence: Some(0.99),
            language: audio.language_hint.clone().or_else(|| Some("en".into())),
            provider: "mock".into(),
        })
    }
}
