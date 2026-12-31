use crate::audio::resample::{downmix_to_mono, resample_mono, TARGET_SAMPLE_RATE};
use anyhow::{anyhow, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::{info, warn};

/// Active handle for system/loopback audio capture across Windows, macOS, and Linux.
pub enum LoopbackHandle {
    Cpal(Stream),
    #[cfg(target_os = "linux")]
    Subprocess {
        stop_flag: Arc<AtomicBool>,
        child: Option<std::process::Child>,
        join: Option<std::thread::JoinHandle<()>>,
    },
}

impl Drop for LoopbackHandle {
    fn drop(&mut self) {
        match self {
            LoopbackHandle::Cpal(_) => {}
            #[cfg(target_os = "linux")]
            LoopbackHandle::Subprocess {
                stop_flag,
                child,
                join,
            } => {
                stop_flag.store(true, Ordering::SeqCst);
                // Kill child first so a blocking `stdout.read()` on an idle/suspended PipeWire sink unblocks immediately.
                if let Some(mut c) = child.take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
                if let Some(handle) = join.take() {
                    let _ = handle.join();
                }
            }
        }
    }
}

/// Start capturing system/desktop loopback audio ("Remote" side of a meeting) and
/// push 16kHz mono f32 chunks into `tx`.
pub fn start_system_loopback(
    preferred_device: Option<&str>,
    paused: Arc<AtomicBool>,
    tx: mpsc::UnboundedSender<Vec<f32>>,
) -> Result<(LoopbackHandle, String)> {
    #[cfg(target_os = "windows")]
    {
        return start_windows_wasapi_loopback(preferred_device, paused, tx);
    }

    #[cfg(target_os = "linux")]
    {
        // Prefer PulseAudio / PipeWire monitor via `parec` when available because ALSA/cpal
        // rarely exposes PipeWire's virtual monitor sink without manual .asoundrc rules.
        if preferred_device.is_none() || preferred_device == Some("@DEFAULT_MONITOR@") {
            if let Ok(handle) = start_linux_parec_monitor(preferred_device, paused.clone(), tx.clone()) {
                return Ok(handle);
            }
        }
        return start_cpal_monitor_input(preferred_device, paused, tx);
    }

    #[cfg(target_os = "macos")]
    {
        return start_macos_loopback_input(preferred_device, paused, tx);
    }

    #[allow(unreachable_code)]
    Err(anyhow!("unsupported platform for system audio loopback"))
}

/// Windows: WASAPI allows opening an input stream directly on an output render device!
#[cfg(target_os = "windows")]
fn start_windows_wasapi_loopback(
    preferred_device: Option<&str>,
    paused: Arc<AtomicBool>,
    tx: mpsc::UnboundedSender<Vec<f32>>,
) -> Result<(LoopbackHandle, String)> {
    let host = cpal::default_host();
    let device = if let Some(name) = preferred_device {
        host.output_devices()?
            .find(|d| d.name().map(|n| n.to_lowercase().contains(&name.to_lowercase())).unwrap_or(false))
            .ok_or_else(|| anyhow!("Windows loopback output device '{}' not found", name))?
    } else {
        host.default_output_device()
            .ok_or_else(|| anyhow!("no default Windows output device available for WASAPI loopback"))?
    };

    let dev_name = device.name().unwrap_or_else(|_| "Windows Output (WASAPI)".into());
    let supported = device
        .default_output_config()
        .context("failed to query default output config for WASAPI loopback")?;

    let stream = build_cpal_input_stream(&device, supported, paused, tx)?;
    stream.play().context("failed to start WASAPI loopback stream")?;
    info!(device = %dev_name, "Started Windows WASAPI system loopback capture");
    Ok((LoopbackHandle::Cpal(stream), format!("{dev_name} (WASAPI loopback)")))
}

/// Linux: Spawn `parec` (works on both PipeWire-Pulse and PulseAudio) capturing `@DEFAULT_MONITOR@`
/// directly as 16kHz mono f32le PCM.
#[cfg(target_os = "linux")]
fn start_linux_parec_monitor(
    preferred_device: Option<&str>,
    paused: Arc<AtomicBool>,
    tx: mpsc::UnboundedSender<Vec<f32>>,
) -> Result<(LoopbackHandle, String)> {
    use std::io::Read;
    use std::process::{Command, Stdio};

    let source = preferred_device.unwrap_or("@DEFAULT_MONITOR@").to_string();
    let mut child = Command::new("parec")
        .args([
            "--device",
            &source,
            "--format=float32le",
            "--channels=1",
            "--rate=16000",
            "--latency-msec=40",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("failed to spawn `parec` for Linux system monitor capture")?;

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("parec stdout unavailable"))?;

    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_reader = stop_flag.clone();
    let join = std::thread::spawn(move || {
        let mut buf = [0u8; 320 * 4 * 4]; // 80ms of 16kHz f32le
        while !stop_reader.load(Ordering::Relaxed) {
            match stdout.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if paused.load(Ordering::Relaxed) {
                        continue;
                    }
                    let sample_count = n / 4;
                    let mut samples = Vec::with_capacity(sample_count);
                    let (chunks, _) = buf[..sample_count * 4].as_chunks::<4>();
                    for &chunk in chunks {
                        samples.push(f32::from_le_bytes(chunk));
                    }
                    if tx.send(samples).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    info!(source = %source, "Started Linux Pulse/PipeWire system loopback capture via parec");
    Ok((
        LoopbackHandle::Subprocess {
            stop_flag,
            child: Some(child),
            join: Some(join),
        },
        format!("{source} (Pulse/PipeWire monitor)"),
    ))
}

/// Fallback cpal monitor capture on Linux (looks for devices containing "monitor" or "loopback").
#[cfg(target_os = "linux")]
fn start_cpal_monitor_input(
    preferred_device: Option<&str>,
    paused: Arc<AtomicBool>,
    tx: mpsc::UnboundedSender<Vec<f32>>,
) -> Result<(LoopbackHandle, String)> {
    let host = cpal::default_host();
    let device = if let Some(name) = preferred_device {
        host.input_devices()?
            .find(|d| d.name().map(|n| n.to_lowercase().contains(&name.to_lowercase())).unwrap_or(false))
            .ok_or_else(|| anyhow!("Linux loopback device '{}' not found", name))?
    } else {
        host.input_devices()?
            .find(|d| {
                d.name()
                    .map(|n| {
                        let l = n.to_lowercase();
                        l.contains("monitor") || l.contains("loopback")
                    })
                    .unwrap_or(false)
            })
            .ok_or_else(|| {
                anyhow!(
                    "no Linux monitor/loopback audio source found (install pulseaudio-utils / pipewire-pulse for automatic @DEFAULT_MONITOR@ capture)"
                )
            })?
    };

    let dev_name = device.name().unwrap_or_else(|_| "Linux Monitor".into());
    let supported = device
        .default_input_config()
        .context("failed to query Linux monitor input config")?;
    let stream = build_cpal_input_stream(&device, supported, paused, tx)?;
    stream.play().context("failed to start Linux cpal monitor stream")?;
    info!(device = %dev_name, "Started Linux cpal monitor capture");
    Ok((LoopbackHandle::Cpal(stream), dev_name))
}

/// macOS: Auto-detects virtual loopback audio devices (BlackHole, Loopback Audio, Soundflower, etc.)
/// or uses user-configured `system_device`.
#[cfg(target_os = "macos")]
fn start_macos_loopback_input(
    preferred_device: Option<&str>,
    paused: Arc<AtomicBool>,
    tx: mpsc::UnboundedSender<Vec<f32>>,
) -> Result<(LoopbackHandle, String)> {
    let host = cpal::default_host();
    let known_loopbacks = ["blackhole", "loopback", "soundflower", "background music", "virtual"];

    let device = if let Some(name) = preferred_device {
        host.input_devices()?
            .find(|d| d.name().map(|n| n.to_lowercase().contains(&name.to_lowercase())).unwrap_or(false))
            .ok_or_else(|| anyhow!("macOS loopback device '{}' not found", name))?
    } else {
        host.input_devices()?
            .find(|d| {
                d.name()
                    .map(|n| {
                        let l = n.to_lowercase();
                        known_loopbacks.iter().any(|k| l.contains(k))
                    })
                    .unwrap_or(false)
            })
            .ok_or_else(|| {
                anyhow!(
                    "no macOS virtual loopback device found (install BlackHole via `brew install blackhole-2ch` and route output to a Multi-Output Device, or set `audio.system_device`)"
                )
            })?
    };

    let dev_name = device.name().unwrap_or_else(|_| "macOS Loopback".into());
    let supported = device
        .default_input_config()
        .context("failed to query macOS loopback config")?;
    let stream = build_cpal_input_stream(&device, supported, paused, tx)?;
    stream.play().context("failed to start macOS loopback stream")?;
    info!(device = %dev_name, "Started macOS virtual loopback capture");
    Ok((LoopbackHandle::Cpal(stream), dev_name))
}

/// Shared helper to construct a `cpal` input stream that converts any PCM format & sample rate
/// into 16kHz mono f32 chunks.
pub fn build_cpal_input_stream(
    device: &cpal::Device,
    supported: cpal::SupportedStreamConfig,
    paused: Arc<AtomicBool>,
    tx: mpsc::UnboundedSender<Vec<f32>>,
) -> Result<Stream> {
    let channels = supported.channels() as usize;
    let src_rate = supported.sample_rate().0;
    let sample_format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();

    let err_fn = |err| {
        warn!(error = %err, "audio capture stream error");
    };

    let stream = match sample_format {
        SampleFormat::F32 => device.build_input_stream(
            &config,
            move |data: &[f32], _| {
                if paused.load(Ordering::Relaxed) {
                    return;
                }
                let mono = downmix_to_mono(data, channels);
                let resampled = resample_mono(&mono, src_rate, TARGET_SAMPLE_RATE);
                let _ = tx.send(resampled);
            },
            err_fn,
            None,
        )?,
        SampleFormat::I16 => device.build_input_stream(
            &config,
            move |data: &[i16], _| {
                if paused.load(Ordering::Relaxed) {
                    return;
                }
                let f32_buf: Vec<f32> = data.iter().map(|&s| s as f32 / i16::MAX as f32).collect();
                let mono = downmix_to_mono(&f32_buf, channels);
                let resampled = resample_mono(&mono, src_rate, TARGET_SAMPLE_RATE);
                let _ = tx.send(resampled);
            },
            err_fn,
            None,
        )?,
        SampleFormat::U16 => device.build_input_stream(
            &config,
            move |data: &[u16], _| {
                if paused.load(Ordering::Relaxed) {
                    return;
                }
                let f32_buf: Vec<f32> = data
                    .iter()
                    .map(|&s| (s as f32 / u16::MAX as f32) * 2.0 - 1.0)
                    .collect();
                let mono = downmix_to_mono(&f32_buf, channels);
                let resampled = resample_mono(&mono, src_rate, TARGET_SAMPLE_RATE);
                let _ = tx.send(resampled);
            },
            err_fn,
            None,
        )?,
        other => return Err(anyhow!("unsupported cpal sample format: {other:?}")),
    };

    Ok(stream)
}
