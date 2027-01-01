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
        language: String,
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
/// handles Axum APIs, MCP, dual-channel audio capture, local TinyASR, and webhooks in the background.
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

    // Subscribe to EventBus so API/MCP-triggered state changes update the tray icon & menu!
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
                    let lang = ev_engine
                        .config_snapshot()
                        .stt
                        .language
                        .unwrap_or_else(|| "en".into());
                    let _ = ev_proxy.send_event(TrayUserEvent::StateChanged {
                        recording: st.recording,
                        paused: st.paused,
                        language: lang,
                    });
                }
            }
        }
    });

    let initial_lang = engine
        .config_snapshot()
        .stt
        .language
        .unwrap_or_else(|| "en".into());

    // Build tray menu items
    let status_item = MenuItem::new(
        format!("VoxTray — Idle (100% Local · {initial_lang})"),
        false,
        None,
    );
    let viewer_url = format!(
        "http://{}/",
        bind_addr
            .replace("0.0.0.0:", "127.0.0.1:")
            .replace("[::]:", "127.0.0.1:")
    );
    let open_viewer_item = MenuItem::new("Open Transcripts & Viewer", true, None);
    let toggle_rec_item = MenuItem::new("Start Recording", true, None);
    let pause_item = MenuItem::new("Pause Recording", false, None);

    // Quick on-device TinyASR language selector
    let lang_en = MenuItem::new("English (en)", true, None);
    let lang_hi = MenuItem::new("Hindi (hi)", true, None);
    let lang_te = MenuItem::new("Telugu (te)", true, None);
    let lang_ta = MenuItem::new("Tamil (ta)", true, None);
    let lang_kn = MenuItem::new("Kannada (kn)", true, None);
    let lang_es = MenuItem::new("Spanish (es)", true, None);
    let lang_fr = MenuItem::new("French (fr)", true, None);
    let lang_de = MenuItem::new("German (de)", true, None);
    let language_submenu = Submenu::with_items(
        "Language (On-Device TinyASR)",
        true,
        &[
            &lang_en, &lang_hi, &lang_te, &lang_ta, &lang_kn, &lang_es, &lang_fr, &lang_de,
        ],
    )
    .context("failed to build language submenu")?;

    let api_info_item = MenuItem::new(format!("Local Viewer/MCP: {viewer_url}"), false, None);
    let quit_item = MenuItem::new("Quit VoxTray", true, None);

    let menu = Menu::new();
    menu.append_items(&[
        &status_item,
        &PredefinedMenuItem::separator(),
        &open_viewer_item,
        &toggle_rec_item,
        &pause_item,
        &PredefinedMenuItem::separator(),
        &language_submenu,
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
        .with_tooltip("VoxTray — Idle (100% Local)")
        .with_icon(idle_icon.clone())
        .build()
        .context("failed to create OS system tray icon")?;

    info!("System tray icon initialized (tray-only mode)");

    let open_viewer_id = open_viewer_item.id().clone();
    let toggle_id = toggle_rec_item.id().clone();
    let pause_id = pause_item.id().clone();
    let lang_map = [
        (lang_en.id().clone(), "en"),
        (lang_hi.id().clone(), "hi"),
        (lang_te.id().clone(), "te"),
        (lang_ta.id().clone(), "ta"),
        (lang_kn.id().clone(), "kn"),
        (lang_es.id().clone(), "es"),
        (lang_fr.id().clone(), "fr"),
        (lang_de.id().clone(), "de"),
    ];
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
                    language,
                } => {
                    is_recording = recording;
                    is_paused = paused;
                    let (icon, tooltip, status_label, toggle_label, pause_label, pause_enabled) =
                        if recording && paused {
                            (
                                paused_icon.clone(),
                                format!("VoxTray — Paused (Local · {language})"),
                                format!("VoxTray — Paused (100% Local · {language})"),
                                "Stop Recording",
                                "Resume Recording",
                                true,
                            )
                        } else if recording {
                            (
                                rec_icon.clone(),
                                format!("VoxTray — Recording (Local · {language})"),
                                format!("VoxTray — Recording (100% Local · {language})"),
                                "Stop Recording",
                                "Pause Recording",
                                true,
                            )
                        } else {
                            (
                                idle_icon.clone(),
                                format!("VoxTray — Idle (Local · {language})"),
                                format!("VoxTray — Idle (100% Local · {language})"),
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
                    if id == open_viewer_id {
                        if let Err(e) = open_in_browser(&viewer_url) {
                            warn!(url = %viewer_url, error = %e, "failed to open local viewer in browser");
                        }
                    } else if id == toggle_id {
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
                    } else if let Some((_, lang_code)) = lang_map.iter().find(|(mid, _)| *mid == id)
                    {
                        if let Err(e) =
                            engine.configure_stt(Some((*lang_code).to_string()), None, None, None)
                        {
                            warn!(language = lang_code, error = %e, "failed to switch language");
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

/// Open the local VoxTray viewer URL in the user's default browser without extra crate bloat.
#[cfg(feature = "tray")]
fn open_in_browser(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(url).spawn()?;
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open").arg(url).spawn()?;
    }
    Ok(())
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
                let alpha = ((14.2 - dist).clamp(0.0, 1.0) * 255.0) as u8;
                let mut r = bg_r;
                let mut g = bg_g;
                let mut b = bg_b;

                let is_glyph = match state {
                    IconState::Recording => dist <= 5.5,
                    IconState::Paused => {
                        let in_y = dy.abs() <= 6.0;
                        let left_bar = (-5.5..=-2.0).contains(&dx);
                        let right_bar = (2.0..=5.5).contains(&dx);
                        in_y && (left_bar || right_bar)
                    }
                    IconState::Idle => {
                        let capsule = dx.abs() <= 3.0 && (-7.0..=1.5).contains(&dy);
                        let stand = dx.abs() <= 1.2 && (2.5..=7.5).contains(&dy);
                        let base = dx.abs() <= 4.5 && (6.5..=8.0).contains(&dy);
                        let arc = (dist - 5.5).abs() <= 1.2 && (0.0..=4.5).contains(&dy);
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
