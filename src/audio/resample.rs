use anyhow::{Context, Result};
use hound::{SampleFormat, WavReader, WavSpec, WavWriter};
use std::io::Cursor;

pub const TARGET_SAMPLE_RATE: u32 = 16_000;

/// Downmix interleaved multi-channel PCM samples into mono f32.
pub fn downmix_to_mono(interleaved: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return interleaved.to_vec();
    }
    let frames = interleaved.len() / channels;
    let mut mono = Vec::with_capacity(frames);
    let inv = 1.0 / (channels as f32);
    for frame in interleaved.chunks_exact(channels) {
        let sum: f32 = frame.iter().copied().sum();
        mono.push(sum * inv);
    }
    mono
}

/// Resample mono f32 audio from `src_rate` to `dst_rate` with lightweight anti-aliasing
/// averaging when downsampling (e.g., 48kHz / 44.1kHz -> 16kHz).
pub fn resample_mono(samples: &[f32], src_rate: u32, dst_rate: u32) -> Vec<f32> {
    if samples.is_empty() || src_rate == 0 || dst_rate == 0 {
        return Vec::new();
    }
    if src_rate == dst_rate {
        return samples.to_vec();
    }

    let ratio = src_rate as f64 / dst_rate as f64;
    let out_len = ((samples.len() as f64) / ratio).round().max(1.0) as usize;
    let mut out = Vec::with_capacity(out_len);

    if ratio > 1.0 {
        // Downsampling: average samples inside each window to suppress high-frequency aliasing.
        for i in 0..out_len {
            let start = (i as f64 * ratio).floor() as usize;
            let end = (((i + 1) as f64) * ratio).ceil() as usize;
            let end = end.min(samples.len()).max(start + 1);
            let slice = &samples[start.min(samples.len() - 1)..end];
            let avg = slice.iter().copied().sum::<f32>() / (slice.len() as f32);
            out.push(avg);
        }
    } else {
        // Upsampling: linear interpolation.
        let last_idx = samples.len() - 1;
        for i in 0..out_len {
            let pos = i as f64 * ratio;
            let idx = (pos.floor() as usize).min(last_idx);
            let next = (idx + 1).min(last_idx);
            let frac = (pos - idx as f64) as f32;
            out.push(samples[idx] * (1.0 - frac) + samples[next] * frac);
        }
    }
    out
}

/// Compute root-mean-square amplitude in [0.0, 1.0].
pub fn compute_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    (sum_sq / samples.len() as f64).sqrt() as f32
}

/// Encode 16kHz mono f32 samples into 16-bit PCM WAV bytes.
pub fn encode_wav_16k_mono(samples: &[f32]) -> Result<Vec<u8>> {
    let spec = WavSpec {
        channels: 1,
        sample_rate: TARGET_SAMPLE_RATE,
        bits_per_sample: 16,
        sample_format: SampleFormat::Int,
    };
    let mut cursor = Cursor::new(Vec::with_capacity(samples.len() * 2 + 44));
    {
        let mut writer = WavWriter::new(&mut cursor, spec).context("failed to init WAV writer")?;
        for &s in samples {
            let clamped = s.clamp(-1.0, 1.0);
            let sample_i16 = (clamped * i16::MAX as f32) as i16;
            writer.write_sample(sample_i16)?;
        }
        writer.finalize()?;
    }
    Ok(cursor.into_inner())
}

/// Decode WAV bytes of any channel count / sample rate / PCM format into 16kHz mono f32.
pub fn decode_wav_to_16k_mono(bytes: &[u8]) -> Result<Vec<f32>> {
    let mut reader = WavReader::new(Cursor::new(bytes)).context("invalid WAV audio payload")?;
    let spec = reader.spec();
    let channels = spec.channels.max(1) as usize;

    let interleaved: Vec<f32> = match (spec.sample_format, spec.bits_per_sample) {
        (SampleFormat::Float, _) => reader
            .samples::<f32>()
            .collect::<std::result::Result<Vec<_>, _>>()
            .context("failed reading float WAV samples")?,
        (SampleFormat::Int, bits) => {
            let max_val = (1i64 << (bits.saturating_sub(1).max(1))) as f32;
            reader
                .samples::<i32>()
                .map(|r| r.map(|v| (v as f32) / max_val))
                .collect::<std::result::Result<Vec<_>, _>>()
                .context("failed reading integer WAV samples")?
        }
    };

    let mono = downmix_to_mono(&interleaved, channels);
    Ok(resample_mono(&mono, spec.sample_rate, TARGET_SAMPLE_RATE))
}
