pub mod loopback;
pub mod resample;
pub mod vad;

use crate::audio::loopback::{build_cpal_input_stream, start_system_loopback, LoopbackHandle};
use crate::audio::resample::TARGET_SAMPLE_RATE;
use crate::audio::vad::VadSegmenter;
use crate::config::AudioConfig;
use crate::models::{AudioDeviceInfo, AudioSegment, Speaker, StreamEvent};
use anyhow::{anyhow, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::Stream;
use hound::{SampleFormat, WavSpec, WavWriter};
use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc};
use tracing::{info, warn};
use uuid::Uuid;

/// Discover available microphone inputs and system loopback sources on the current OS.
pub fn list_audio_devices() -> Vec<AudioDeviceInfo> {
    let mut devices = Vec::new();
    let host = cpal::default_host();
    let backend = format!("{:?}", host.id());

    let default_in = host
        .default_input_device()
        .and_then(|d| d.name().ok());
    let default_out = host
        .default_output_device()
        .and_then(|d| d.name().ok());

    if let Ok(inputs) = host.input_devices() {
        for dev in inputs {
            let name = dev.name().unwrap_or_else(|_| "Unknown Input".into());
            let cfg = dev.default_input_config().ok();
            let lower = name.to_lowercase();
            let is_loopback = lower.contains("monitor")
                || lower.contains("loopback")
                || lower.contains("blackhole")
                || lower.contains("soundflower");

            devices.push(AudioDeviceInfo {
                is_default: default_in.as_deref() == Some(name.as_str()),
                kind: if is_loopback {
                    "system_loopback".into()
                } else {
                    "microphone".into()
                },
                sample_rate: cfg.as_ref().map(|c| c.sample_rate().0),
                channels: cfg.as_ref().map(|c| c.channels()),
                backend: backend.clone(),
                name,
            });
        }
    }

    if let Ok(outputs) = host.output_devices() {
        for dev in outputs {
            let name = dev.name().unwrap_or_else(|_| "Unknown Output".into());
            let cfg = dev.default_output_config().ok();
            let kind = if cfg!(target_os = "windows") {
                "system_loopback"
            } else {
                "output"
            };
            devices.push(AudioDeviceInfo {
                is_default: default_out.as_deref() == Some(name.as_str()),
                kind: kind.into(),
                sample_rate: cfg.as_ref().map(|c| c.sample_rate().0),
                channels: cfg.as_ref().map(|c| c.channels()),
                backend: backend.clone(),
                name,
            });
        }
    }

    #[cfg(target_os = "linux")]
    {
        if std::process::Command::new("parec")
            .arg("--version")
            .output()
            .is_ok()
        {
            devices.push(AudioDeviceInfo {
                name: "@DEFAULT_MONITOR@".into(),
                kind: "system_loopback".into(),
                is_default: true,
                sample_rate: Some(TARGET_SAMPLE_RATE),
                channels: Some(1),
                backend: "PulseAudio/PipeWire (parec)".into(),
            });
        }
    }

    devices
}

/// Runtime options for an active dual-channel capture session.
pub struct CaptureOptions {
    pub session_id: Uuid,
    pub capture_mic: bool,
    pub capture_system: bool,
    pub mic_device: Option<String>,
    pub system_device: Option<String>,
    pub language_hint: Option<String>,
    pub audio_cfg: AudioConfig,
    pub save_wav_path: Option<PathBuf>,
}

/// Handle controlling live dual-channel audio capture for the active recording session.
pub struct ActiveCapture {
    pub mic_device_name: Option<String>,
    pub system_device_name: Option<String>,
    pub warnings: Vec<String>,
    paused: Arc<AtomicBool>,
    // Keep OS capture streams alive on a dedicated thread (cpal::Stream is !Send on some OSes)
    stop_tx: Option<std::sync::mpsc::Sender<()>>,
    capture_thread: Option<std::thread::JoinHandle<()>>,
    vad_tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl ActiveCapture {
    pub fn start(
        opts: CaptureOptions,
        segment_tx: mpsc::UnboundedSender<AudioSegment>,
        event_tx: broadcast::Sender<StreamEvent>,
    ) -> Result<Self> {
        let paused = Arc::new(AtomicBool::new(false));
        let (mic_tx, mic_rx) = mpsc::unbounded_channel::<Vec<f32>>();
        let (sys_tx, sys_rx) = mpsc::unbounded_channel::<Vec<f32>>();

        let (init_tx, init_rx) =
            std::sync::mpsc::channel::<(Option<String>, Option<String>, Vec<String>)>();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();

        let capture_mic = opts.capture_mic;
        let capture_system = opts.capture_system;
        let mic_pref = opts.mic_device.clone();
        let sys_pref = opts.system_device.clone();
        let paused_thread = paused.clone();

        // Start OS audio streams on a dedicated OS thread because `cpal::Stream` is !Send on macOS/Linux.
        let capture_thread = std::thread::spawn(move || {
            let mut warnings = Vec::new();
            let mut mic_name = None;
            let mut sys_name = None;
            let mut _mic_stream: Option<Stream> = None;
            let mut _sys_handle: Option<LoopbackHandle> = None;

            if capture_mic {
                match start_microphone(mic_pref.as_deref(), paused_thread.clone(), mic_tx) {
                    Ok((stream, name)) => {
                        mic_name = Some(name);
                        _mic_stream = Some(stream);
                    }
                    Err(e) => {
                        let msg = format!("microphone capture unavailable: {e}");
                        warn!("{msg}");
                        warnings.push(msg);
                    }
                }
            }

            if capture_system {
                match start_system_loopback(sys_pref.as_deref(), paused_thread.clone(), sys_tx) {
                    Ok((handle, name)) => {
                        sys_name = Some(name);
                        _sys_handle = Some(handle);
                    }
                    Err(e) => {
                        let msg = format!("system audio loopback unavailable: {e}");
                        warn!("{msg}");
                        warnings.push(msg);
                    }
                }
            }

            let _ = init_tx.send((mic_name, sys_name, warnings));
            // Block until stop signal arrives, then drop streams cleanly.
            let _ = stop_rx.recv();
            drop(_mic_stream);
            drop(_sys_handle);
        });

        let (mic_device_name, system_device_name, warnings) = init_rx
            .recv_timeout(Duration::from_secs(5))
            .context("timed out initializing audio capture streams")?;

        // Optional raw WAV archive writer (mono interleaved 16kHz per active channel if enabled)
        let wav_writer: Option<Arc<Mutex<WavWriter<BufWriter<File>>>>> =
            if let Some(wav_path) = opts.save_wav_path {
                if let Some(parent) = wav_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let spec = WavSpec {
                    channels: 1,
                    sample_rate: TARGET_SAMPLE_RATE,
                    bits_per_sample: 16,
                    sample_format: SampleFormat::Int,
                };
                match WavWriter::create(&wav_path, spec) {
                    Ok(w) => {
                        info!(path = %wav_path.display(), "Recording raw WAV archive");
                        Some(Arc::new(Mutex::new(w)))
                    }
                    Err(e) => {
                        warn!(error = %e, "failed to create WAV archive file");
                        None
                    }
                }
            } else {
                None
            };

        let mut vad_tasks = Vec::new();

        if mic_device_name.is_some() {
            vad_tasks.push(spawn_vad_worker(
                opts.session_id,
                Speaker::Me,
                opts.audio_cfg.clone(),
                opts.language_hint.clone(),
                mic_rx,
                segment_tx.clone(),
                event_tx.clone(),
                wav_writer.clone(),
            ));
        }

        if system_device_name.is_some() {
            vad_tasks.push(spawn_vad_worker(
                opts.session_id,
                Speaker::Remote,
                opts.audio_cfg.clone(),
                opts.language_hint.clone(),
                sys_rx,
                segment_tx,
                event_tx,
                wav_writer,
            ));
        }

        Ok(Self {
            mic_device_name,
            system_device_name,
            warnings,
            paused,
            stop_tx: Some(stop_tx),
            capture_thread: Some(capture_thread),
            vad_tasks,
        })
    }

    pub fn set_paused(&self, is_paused: bool) {
        self.paused.store(is_paused, Ordering::SeqCst);
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    /// Stop hardware streams and flush remaining VAD buffers so final utterances get transcribed.
    pub async fn stop(mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.capture_thread.take() {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = handle.join();
            })
            .await;
        }
        for task in self.vad_tasks.drain(..) {
            let _ = task.await;
        }
    }
}

fn start_microphone(
    preferred_device: Option<&str>,
    paused: Arc<AtomicBool>,
    tx: mpsc::UnboundedSender<Vec<f32>>,
) -> Result<(Stream, String)> {
    let host = cpal::default_host();
    let device = if let Some(name) = preferred_device {
        host.input_devices()?
            .find(|d| {
                d.name()
                    .map(|n| n.to_lowercase().contains(&name.to_lowercase()))
                    .unwrap_or(false)
            })
            .ok_or_else(|| anyhow!("microphone device '{}' not found", name))?
    } else {
        host.default_input_device()
            .ok_or_else(|| anyhow!("no default microphone device available"))?
    };

    let dev_name = device.name().unwrap_or_else(|_| "Default Microphone".into());
    let supported = device
        .default_input_config()
        .context("failed to query default microphone input config")?;
    let stream = build_cpal_input_stream(&device, supported, paused, tx)?;
    stream.play().context("failed to start microphone stream")?;
    info!(device = %dev_name, "Started microphone capture");
    Ok((stream, dev_name))
}

#[allow(clippy::too_many_arguments)]
fn spawn_vad_worker(
    session_id: Uuid,
    speaker: Speaker,
    audio_cfg: AudioConfig,
    language_hint: Option<String>,
    mut rx: mpsc::UnboundedReceiver<Vec<f32>>,
    segment_tx: mpsc::UnboundedSender<AudioSegment>,
    event_tx: broadcast::Sender<StreamEvent>,
    wav_writer: Option<Arc<Mutex<WavWriter<BufWriter<File>>>>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut vad = VadSegmenter::new(session_id, speaker, &audio_cfg, language_hint);
        let mut last_level_emit = Instant::now();

        while let Some(samples) = rx.recv().await {
            if let Some(writer) = &wav_writer {
                if let Ok(mut w) = writer.lock() {
                    for &s in &samples {
                        let _ = w.write_sample((s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16);
                    }
                }
            }

            let (segments, rms, speaking) = vad.push_samples(&samples);
            for seg in segments {
                let _ = segment_tx.send(seg);
            }

            if last_level_emit.elapsed() >= Duration::from_millis(250) {
                last_level_emit = Instant::now();
                let _ = event_tx.send(StreamEvent::AudioLevel {
                    session_id,
                    speaker,
                    rms,
                    speaking,
                });
            }
        }

        // Stream closed — flush any trailing speech utterance.
        if let Some(final_seg) = vad.flush() {
            let _ = segment_tx.send(final_seg);
        }
    })
}
