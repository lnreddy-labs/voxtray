#[cfg(feature = "tray")]
use crate::engine::AppEngine;
#[cfg(feature = "tray")]
use crate::models::{StartRecordingRequest, StreamEvent};
#[cfg(feature = "tray")]
use anyhow::{Context, Result};
#[cfg(feature = "tray")]
use std::sync::Arc;

#[cfg(feature = "tray")]
#[derive(Debug, Clone)]
enum TrayUserEvent {
    StateChanged {
        recording: bool,
        paused: bool,
        provider: String,
    },
    MenuClicked(tray_icon::menu::MenuId),
}

#[cfg(feature = "tray")]
#[derive(Clone, Copy)]
enum IconState {
    Idle,
    Recording,
    Paused,
}

/// Run the cross-platform tray-only UI on the main OS thread while the Tokio runtime
/// handles Axum APIs, audio capture, STT, and webhooks in the background.
#[cfg(feature = "tray")]
pub fn run_tray_loop(
    engine: Arc<AppEngine>,
    runtime: tokio::runtime::Handle,
    bind_addr: String,
) -> Result<()> {
    use tao::event::Event;
    use tao::event_loop::{ControlFlow, EventLoopBuilder};
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
    use tray_icon::TrayIconBuilder;
    use tracing::{info, warn};

    #[cfg(target_os = "macos")]
    use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};

    #[allow(unused_mut)]
    let mut event_loop = EventLoopBuilder::<TrayUserEvent>::with_user_event().build();

    // True tray-only behavior on macOS: hide the app from the Dock and Cmd+Tab switcher.
    #[cfg(target_os = "macos")]
    event_loop.set_activation_policy(ActivationPolicy::Accessory);

    let proxy = event_loop.create_proxy();

    // Forward tray menu clicks into the tao event loop.
    let menu_proxy = proxy.clone();
    MenuEvent::set_event_handler(Some(move |ev: MenuEvent| {
        let _ = menu_proxy.send_event(TrayUserEvent::MenuClicked(ev.id));
    }));

    // Subscribe to EventBus so API-triggered start/stop/pause/provider changes update the tray icon & menu!
    let ev_proxy = proxy.clone();
    let ev_engine = engine.clone();
    runtime.spawn(async move {
        let mut rx = ev_engine.events.subscribe();
        while let Ok(ev) = rx.recv().await {
            if matches!(
                ev,
                StreamEvent::SessionStarted { .. }
                    | StreamEvent::SessionEnded { .. }
                    | StreamEvent::SessionPaused { .. }
                    | StreamEvent::SessionResumed { .. }
                    | StreamEvent::ProviderChanged { .. }
            ) {
                if let Ok(st) = ev_engine.status().await {
                    let _ = ev_proxy.send_event(TrayUserEvent::StateChanged {
                        recording: st.recording,
                        paused: st.paused,
                        provider: st.active_provider,
                    });
                }
            }
        }
    });

    // Build tray menu items
    let status_item = MenuItem::new(
        format!("VoxTray — Idle ({})", engine.active_provider_name()),
        false,
        None,
    );
    let toggle_rec_item = MenuItem::new("Start Recording", true, None);
    let pause_item = MenuItem::new("Pause Recording", false, None);

    let prov_local = MenuItem::new("Local Whisper (Offline)", true, None);
    let prov_openai = MenuItem::new("OpenAI Whisper", true, None);
    let prov_deepgram = MenuItem::new("Deepgram Nova", true, None);
    let prov_gemini = MenuItem::new("Google Gemini", true, None);
    let provider_submenu = Submenu::with_items(
        "STT Provider",
        true,
        &[&prov_local, &prov_openai, &prov_deepgram, &prov_gemini],
    )
    .context("failed to build provider submenu")?;

    let api_info_item = MenuItem::new(format!("API: http://{bind_addr}"), false, None);
    let quit_item = MenuItem::new("Quit VoxTray", true, None);

    let menu = Menu::new();
    menu.append_items(&[
        &status_item,
        &PredefinedMenuItem::separator(),
        &toggle_rec_item,
        &pause_item,
        &PredefinedMenuItem::separator(),
        &provider_submenu,
        &api_info_item,
        &PredefinedMenuItem::separator(),
        &quit_item,
    ])
    .context("failed to populate tray menu")?;

    let idle_icon = build_status_icon(IconState::Idle)?;
    let rec_icon = build_status_icon(IconState::Recording)?;
    let paused_icon = build_status_icon(IconState::Paused)?;

    let tray_icon = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("VoxTray — Idle (Click for controls)")
        .with_icon(idle_icon.clone())
        .build()
        .context("failed to create OS system tray icon")?;

    info!("System tray icon initialized (tray-only mode)");

    let toggle_id = toggle_rec_item.id().clone();
    let pause_id = pause_item.id().clone();
    let prov_local_id = prov_local.id().clone();
    let prov_openai_id = prov_openai.id().clone();
    let prov_deepgram_id = prov_deepgram.id().clone();
    let prov_gemini_id = prov_gemini.id().clone();
    let quit_id = quit_item.id().clone();

    let mut is_recording = false;
    let mut is_paused = false;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        if let Event::UserEvent(user_ev) = event {
            match user_ev {
                TrayUserEvent::StateChanged {
                    recording,
                    paused,
                    provider,
                } => {
                    is_recording = recording;
                    is_paused = paused;
                    let (icon, tooltip, status_label, toggle_label, pause_label, pause_enabled) =
                        if recording && paused {
                            (
                                paused_icon.clone(),
                                format!("VoxTray — Paused ({provider})"),
                                format!("VoxTray — Paused ({provider})"),
                                "Stop Recording",
                                "Resume Recording",
                                true,
                            )
                        } else if recording {
                            (
                                rec_icon.clone(),
                                format!("VoxTray — Recording ({provider})"),
                                format!("VoxTray — Recording ({provider})"),
                                "Stop Recording",
                                "Pause Recording",
                                true,
                            )
                        } else {
                            (
                                idle_icon.clone(),
                                format!("VoxTray — Idle ({provider})"),
                                format!("VoxTray — Idle ({provider})"),
                                "Start Recording",
                                "Pause Recording",
                                false,
                            )
                        };

                    let _ = tray_icon.set_icon(Some(icon));
                    let _ = tray_icon.set_tooltip(Some(tooltip));
                    status_item.set_text(status_label);
                    toggle_rec_item.set_text(toggle_label);
                    pause_item.set_text(pause_label);
                    pause_item.set_enabled(pause_enabled);
                }
                TrayUserEvent::MenuClicked(id) => {
                    if id == toggle_id {
                        let eng = engine.clone();
                        if is_recording {
                            runtime.spawn(async move {
                                if let Err(e) = eng.stop_recording().await {
                                    warn!(error = %e, "tray stop_recording failed");
                                }
                            });
                        } else {
                            runtime.spawn(async move {
                                if let Err(e) = eng
                                    .start_recording(StartRecordingRequest {
                                        source: Some("tray".into()),
                                        ..Default::default()
                                    })
                                    .await
                                {
                                    warn!(error = %e, "tray start_recording failed");
                                }
                            });
                        }
                    } else if id == pause_id {
                        let eng = engine.clone();
                        if is_paused {
                            runtime.spawn(async move {
                                let _ = eng.resume_recording().await;
                            });
                        } else {
                            runtime.spawn(async move {
                                let _ = eng.pause_recording().await;
                            });
                        }
                    } else if id == prov_local_id {
                        if let Err(e) = engine.set_provider("local_whisper") {
                            warn!(error = %e, "failed to switch to local_whisper");
                        }
                    } else if id == prov_openai_id {
                        if let Err(e) = engine.set_provider("openai") {
                            warn!(error = %e, "failed to switch to openai");
                        }
                    } else if id == prov_deepgram_id {
                        if let Err(e) = engine.set_provider("deepgram") {
                            warn!(error = %e, "failed to switch to deepgram");
                        }
                    } else if id == prov_gemini_id {
                        if let Err(e) = engine.set_provider("gemini") {
                            warn!(error = %e, "failed to switch to gemini");
                        }
                    } else if id == quit_id {
                        let eng = engine.clone();
                        runtime.block_on(async move {
                            let _ = eng.stop_recording().await;
                        });
                        *control_flow = ControlFlow::Exit;
                    }
                }
            }
        }
    });
}

/// Procedurally render a crisp 32x32 RGBA tray icon for each recording state so the
/// binary has zero external image file dependencies.
#[cfg(feature = "tray")]
fn build_status_icon(state: IconState) -> Result<tray_icon::Icon> {
    const SIZE: usize = 32;
    let mut rgba = vec![0u8; SIZE * SIZE * 4];
    let center = (SIZE as f32 - 1.0) / 2.0;

    let (bg_r, bg_g, bg_b) = match state {
        IconState::Idle => (51u8, 65u8, 85u8),       // Slate
        IconState::Recording => (220u8, 38u8, 38u8), // Crimson red
        IconState::Paused => (217u8, 119u8, 6u8),    // Warm amber
    };

    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let idx = (y * SIZE + x) * 4;

            if dist <= 14.2 {
                // Smooth outer circle edge
                let alpha = ((14.2 - dist).clamp(0.0, 1.0) * 255.0) as u8;
                let mut r = bg_r;
                let mut g = bg_g;
                let mut b = bg_b;

                // Inner white glyph depending on state
                let is_glyph = match state {
                    IconState::Recording => dist <= 5.5, // Solid white recording dot
                    IconState::Paused => {
                        let in_y = dy.abs() <= 6.0;
                        let left_bar = (-5.5..=-2.0).contains(&dx);
                        let right_bar = (2.0..=5.5).contains(&dx);
                        in_y && (left_bar || right_bar)
                    }
                    IconState::Idle => {
                        // Simple stylized waveform / mic capsule
                        let capsule = dx.abs() <= 3.0 && (-7.0..=1.5).contains(&dy);
                        let stand = dx.abs() <= 1.2 && (2.5..=7.5).contains(&dy);
                        let base = dx.abs() <= 4.5 && (6.5..=8.0).contains(&dy);
                        let arc = (dist - 5.5).abs() <= 1.2 && dy >= 0.0 && dy <= 4.5;
                        capsule || stand || base || arc
                    }
                };

                if is_glyph {
                    r = 255;
                    g = 255;
                    b = 255;
                }

                rgba[idx] = r;
                rgba[idx + 1] = g;
                rgba[idx + 2] = b;
                rgba[idx + 3] = alpha;
            }
        }
    }

    tray_icon::Icon::from_rgba(rgba, SIZE as u32, SIZE as u32)
        .context("failed to build RGBA tray icon")
}

/// Detect whether a graphical desktop session is available for spawning the tray icon.
pub fn has_desktop_display() -> bool {
    #[cfg(target_os = "linux")]
    {
        std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some()
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}
