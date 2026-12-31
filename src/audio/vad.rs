use crate::audio::resample::{compute_rms, TARGET_SAMPLE_RATE};
use crate::config::AudioConfig;
use crate::models::{AudioSegment, Speaker};
use std::collections::VecDeque;
use uuid::Uuid;

/// 20ms frame size at 16kHz = 320 samples.
const FRAME_MS: u64 = 20;
const FRAME_SAMPLES: usize = (TARGET_SAMPLE_RATE as usize * FRAME_MS as usize) / 1000;

/// Adaptive energy-based Voice Activity Detector and utterance chunker.
///
/// Used as a fallback when the active STT backend does not provide native neural VAD streaming.
/// Each audio channel (`Me` microphone and `Remote` system loopback) runs its own independent
/// `VadSegmenter` so overlapping speech from both sides of a meeting is attributed cleanly.
pub struct VadSegmenter {
    session_id: Uuid,
    speaker: Speaker,
    language_hint: Option<String>,
    base_threshold: f32,
    silence_frames_limit: usize,
    min_speech_frames: usize,
    max_chunk_frames: usize,
    pre_roll_samples: usize,

    noise_floor: f32,
    pending_in: Vec<f32>,
    pre_roll: VecDeque<f32>,
    active_samples: Vec<f32>,
    in_speech: bool,
    speech_frames: usize,
    trailing_silence_frames: usize,
    segment_start_ms: i64,
    total_frames_processed: u64,
}

impl VadSegmenter {
    pub fn new(
        session_id: Uuid,
        speaker: Speaker,
        cfg: &AudioConfig,
        language_hint: Option<String>,
    ) -> Self {
        let silence_frames_limit = ((cfg.vad_silence_ms / FRAME_MS).max(5)) as usize;
        let min_speech_frames = ((cfg.vad_min_speech_ms / FRAME_MS).max(3)) as usize;
        let max_chunk_frames = ((cfg.vad_max_chunk_ms / FRAME_MS).max(50)) as usize;
        let pre_roll_samples =
            ((cfg.vad_pre_roll_ms as usize * TARGET_SAMPLE_RATE as usize) / 1000).max(FRAME_SAMPLES);

        Self {
            session_id,
            speaker,
            language_hint,
            base_threshold: cfg.vad_rms_threshold.max(0.002),
            silence_frames_limit,
            min_speech_frames,
            max_chunk_frames,
            pre_roll_samples,
            noise_floor: cfg.vad_rms_threshold * 0.4,
            pending_in: Vec::with_capacity(FRAME_SAMPLES * 4),
            pre_roll: VecDeque::with_capacity(pre_roll_samples + FRAME_SAMPLES),
            active_samples: Vec::new(),
            in_speech: false,
            speech_frames: 0,
            trailing_silence_frames: 0,
            segment_start_ms: 0,
            total_frames_processed: 0,
        }
    }

    /// Feed 16kHz mono f32 samples and return any completed utterance segments plus
    /// the latest frame `(rms, is_speaking)` for live UI/API metering.
    pub fn push_samples(&mut self, samples: &[f32]) -> (Vec<AudioSegment>, f32, bool) {
        self.pending_in.extend_from_slice(samples);
        let mut emitted = Vec::new();
        let mut last_rms = 0.0f32;
        let mut last_speaking = self.in_speech;

        while self.pending_in.len() >= FRAME_SAMPLES {
            let frame: Vec<f32> = self.pending_in.drain(..FRAME_SAMPLES).collect();
            let rms = compute_rms(&frame);
            last_rms = rms;

            let dynamic_threshold = self.base_threshold.max(self.noise_floor * 1.8);
            let frame_is_speech = rms >= dynamic_threshold;
            let current_ms = (self.total_frames_processed * FRAME_MS) as i64;
            self.total_frames_processed += 1;

            if !self.in_speech {
                if frame_is_speech {
                    self.in_speech = true;
                    self.speech_frames = 1;
                    self.trailing_silence_frames = 0;
                    let pre_ms = ((self.pre_roll.len() as u64 * 1000) / TARGET_SAMPLE_RATE as u64) as i64;
                    self.segment_start_ms = (current_ms - pre_ms).max(0);
                    self.active_samples.clear();
                    self.active_samples.extend(self.pre_roll.iter().copied());
                    self.active_samples.extend_from_slice(&frame);
                    self.pre_roll.clear();
                } else {
                    // Only adapt the ambient noise floor on confirmed non-speech frames so
                    // speech onset never ratchets the threshold above quiet laptop microphones.
                    self.noise_floor =
                        (self.noise_floor * 0.96 + rms * 0.04).min(self.base_threshold * 1.5);
                    self.pre_roll.extend(frame.iter().copied());
                    while self.pre_roll.len() > self.pre_roll_samples {
                        self.pre_roll.pop_front();
                    }
                }
            } else {
                self.active_samples.extend_from_slice(&frame);
                if frame_is_speech {
                    self.speech_frames += 1;
                    self.trailing_silence_frames = 0;
                } else {
                    self.trailing_silence_frames += 1;
                }

                let active_frames = self.active_samples.len() / FRAME_SAMPLES;
                let reached_silence = self.trailing_silence_frames >= self.silence_frames_limit;
                let reached_max = active_frames >= self.max_chunk_frames;

                if reached_silence || reached_max {
                    if let Some(seg) = self.finalize_active(current_ms, self.min_speech_frames) {
                        emitted.push(seg);
                    }
                }
            }
            last_speaking = self.in_speech;
        }

        (emitted, last_rms, last_speaking)
    }

    /// Force-flush any buffered speech when stopping a session so even short final words aren't lost.
    pub fn flush(&mut self) -> Option<AudioSegment> {
        if !self.in_speech {
            return None;
        }
        let current_ms = (self.total_frames_processed * FRAME_MS) as i64;
        // Accept short trailing words (down to 60ms = 3 frames) on explicit session stop.
        self.finalize_active(current_ms, 3)
    }

    fn finalize_active(&mut self, end_ms: i64, min_frames: usize) -> Option<AudioSegment> {
        self.in_speech = false;
        let speech_frames = self.speech_frames;
        self.speech_frames = 0;
        self.trailing_silence_frames = 0;

        let samples = std::mem::take(&mut self.active_samples);
        if speech_frames < min_frames || samples.is_empty() {
            return None;
        }

        Some(AudioSegment {
            session_id: self.session_id,
            speaker: self.speaker,
            start_ms: self.segment_start_ms,
            end_ms: end_ms.max(self.segment_start_ms + FRAME_MS as i64),
            sample_rate: TARGET_SAMPLE_RATE,
            samples,
            language_hint: self.language_hint.clone(),
        })
    }
}
