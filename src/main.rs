use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::net::SocketAddr;
use std::path::PathBuf;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;
use voxtray::api::build_router;
use voxtray::audio::list_audio_devices;
use voxtray::config::AppConfig;
use voxtray::engine::AppEngine;
use voxtray::models::StartRecordingRequest;
use voxtray::storage::Storage;
use voxtray::stt::tinyasr::{download_tinyasr_pack, resolve_pack_alias, KNOWN_TINYASR_PACKS};

#[derive(Parser, Debug)]
#[command(
    name = "voxtray",
    version,
    about = "100% local cross-platform tray-only dual-channel audio recorder & speech-to-text daemon with REST, WebSocket, SSE, Webhook, and MCP APIs"
)]
struct Cli {
    /// Path to TOML configuration file.
    #[arg(short, long, global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Run the VoxTray daemon (system tray + local HTTP/WS/SSE/MCP server). This is the default command.
    Run {
        /// Run without a system tray icon (headless daemon / server mode).
        #[arg(long)]
        headless: bool,
        /// Override HTTP bind host (default: 127.0.0.1).
        #[arg(long)]
        host: Option<String>,
        /// Override HTTP bind port (default: 4829).
        #[arg(long)]
        port: Option<u16>,
        /// Override target language code (e.g. en, hi, te, ta, es, fr, de).
        #[arg(long)]
        language: Option<String>,
        /// Override TinyASR model pack (e.g. en-es-it-pt, hi-mr-ur, ta-te-kn-ml).
        #[arg(long)]
        pack: Option<String>,
        /// Immediately begin dual-channel recording on startup.
        #[arg(long)]
        auto_record: bool,
    },
    /// Run as an MCP (Model Context Protocol) server over stdio for any MCP-compatible client.
    /// By default proxies to the running VoxTray tray daemon's `/mcp` endpoint; pass `--standalone`
    /// to open the SQLite archive directly without the tray daemon.
    Mcp {
        /// Running VoxTray daemon URL (default: http://<host>:<port> from config or VOXTRAY_URL).
        #[arg(long, env = "VOXTRAY_URL")]
        url: Option<String>,
        /// Optional Bearer token (defaults to config/VOXTRAY_API_KEY).
        #[arg(long, env = "VOXTRAY_API_KEY")]
        api_key: Option<String>,
        /// Run directly against local SQLite storage without connecting to a running tray daemon.
        #[arg(long)]
        standalone: bool,
    },
    /// List detected microphone and system loopback audio devices.
    Devices,
    /// Manage local offline Telegram TinyASR language packs (~30–38 MiB each, Apache-2.0).
    Model {
        #[command(subcommand)]
        action: ModelAction,
    },
    /// Print or initialize a sample TOML configuration file.
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
}

#[derive(Subcommand, Debug)]
enum ModelAction {
    /// List known & locally installed TinyASR language packs.
    List,
    /// Download a TinyASR language pack + Silero VAD (e.g. `en`, `hi`, `te`, `en-es-it-pt`, `hi-mr-ur`, `ta-te-kn-ml`).
    Download {
        #[arg(default_value = "en")]
        name: String,
    },
}

#[derive(Subcommand, Debug)]
enum ConfigAction {
    /// Print the active resolved configuration (redacted).
    Show,
    /// Write a default `config.toml` to the standard config path (or `--out`).
    Init {
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    // Always log to stderr so `voxtray mcp` stdio JSON-RPC on stdout is never polluted.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("voxtray=info,tower_http=info")),
        )
        .init();

    let mut cfg = AppConfig::load(cli.config.as_deref())?;

    match cli.command.unwrap_or(Commands::Run {
        headless: false,
        host: None,
        port: None,
        language: None,
        pack: None,
        auto_record: false,
    }) {
        Commands::Mcp {
            url,
            api_key,
            standalone,
        } => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            rt.block_on(async move {
                if standalone {
                    let storage = Storage::open(&cfg.db_path())?;
                    let engine = AppEngine::new(cfg, storage)?;
                    voxtray::mcp::run_stdio_standalone(engine).await
                } else {
                    let target = url.unwrap_or_else(|| {
                        format!("http://{}:{}", cfg.server.host, cfg.server.port)
                    });
                    let token = api_key.or(cfg.server.auth_token);
                    voxtray::mcp::run_stdio_bridge(target, token).await
                }
            })
        }
        Commands::Devices => {
            let devices = list_audio_devices();
            println!("{}", serde_json::to_string_pretty(&devices)?);
            Ok(())
        }
        Commands::Model { action } => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            rt.block_on(async move {
                let dir = cfg.tinyasr_dir();
                match action {
                    ModelAction::List => {
                        let vad_path = cfg.tinyasr_vad_path();
                        println!("TinyASR models directory: {}", dir.display());
                        println!(
                            "Silero VAD: [{}] {}",
                            if vad_path.exists() { "installed" } else { "not downloaded" },
                            vad_path.display()
                        );
                        println!();
                        for (name, desc) in KNOWN_TINYASR_PACKS {
                            let path = dir.join(format!("{name}.tzf"));
                            let status = if path.exists() { "installed" } else { "available" };
                            println!("  {name:<20} [{status:<9}] {desc}");
                        }
                        Ok(())
                    }
                    ModelAction::Download { name } => {
                        let canonical = resolve_pack_alias(&name);
                        println!(
                            "Downloading TinyASR pack '{canonical}' + Silero VAD into {}...",
                            dir.display()
                        );
                        let (model_path, vad_path) = download_tinyasr_pack(&name, &dir).await?;
                        println!("Pack ready: {}", model_path.display());
                        println!("VAD ready:  {}", vad_path.display());
                        Ok(())
                    }
                }
            })
        }
        Commands::Config { action } => match action {
            ConfigAction::Show => {
                println!("{}", serde_json::to_string_pretty(&cfg.redacted())?);
                Ok(())
            }
            ConfigAction::Init { out } => {
                let dest = out.unwrap_or_else(AppConfig::default_config_path);
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let content = toml::to_string_pretty(&AppConfig::default())?;
                std::fs::write(&dest, content)?;
                println!("Wrote default configuration to {}", dest.display());
                Ok(())
            }
        },
        Commands::Run {
            headless,
            host,
            port,
            language,
            pack,
            auto_record,
        } => {
            if let Some(h) = host {
                cfg.server.host = h;
            }
            if let Some(p) = port {
                cfg.server.port = p;
            }
            if let Some(lang) = language {
                if pack.is_none() {
                    cfg.stt.tinyasr.model_pack = resolve_pack_alias(&lang);
                }
                cfg.stt.language = Some(lang);
            }
            if let Some(pk) = pack {
                cfg.stt.tinyasr.model_pack = resolve_pack_alias(&pk);
            }
            run_daemon(cfg, headless, auto_record)
        }
    }
}

fn run_daemon(cfg: AppConfig, headless: bool, auto_record: bool) -> Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to start Tokio runtime")?;

    let bind_addr = format!("{}:{}", cfg.server.host, cfg.server.port);
    let socket_addr: SocketAddr = bind_addr
        .parse()
        .with_context(|| format!("invalid bind address '{bind_addr}'"))?;

    let storage = Storage::open(&cfg.db_path())?;
    let engine = rt.block_on(async { AppEngine::new(cfg.clone(), storage) })?;

    if auto_record {
        let eng = engine.clone();
        rt.spawn(async move {
            if let Err(e) = eng
                .start_recording(StartRecordingRequest {
                    source: Some("auto_record".into()),
                    ..Default::default()
                })
                .await
            {
                warn!(error = %e, "auto-record failed on startup");
            }
        });
    }

    let router = build_router(engine.clone());
    let server_handle = rt.spawn(async move {
        let listener = match tokio::net::TcpListener::bind(socket_addr).await {
            Ok(l) => l,
            Err(e) => {
                tracing::error!(addr = %socket_addr, error = %e, "failed to bind HTTP API server");
                return;
            }
        };
        info!(
            url = %format!("http://{socket_addr}"),
            ws = %format!("ws://{socket_addr}/api/v1/stream/ws"),
            sse = %format!("http://{socket_addr}/api/v1/stream/sse"),
            "VoxTray API server listening"
        );
        if let Err(e) = axum::serve(listener, router).await {
            tracing::error!(error = %e, "Axum server exited with error");
        }
    });

    let use_tray = !headless && cfg!(feature = "tray") && voxtray::tray::has_desktop_display();

    if use_tray {
        #[cfg(feature = "tray")]
        {
            if let Err(e) = voxtray::tray::run_tray_loop(engine.clone(), rt.handle().clone(), bind_addr) {
                warn!(error = %e, "system tray initialization failed; continuing in headless daemon mode");
            } else {
                server_handle.abort();
                return Ok(());
            }
        }
    } else if !headless {
        info!("No graphical display detected (or tray feature disabled); running in headless daemon mode");
    }

    // Headless daemon wait loop with graceful Ctrl+C shutdown (flushes active recording!).
    rt.block_on(async move {
        let _ = tokio::signal::ctrl_c().await;
        info!("Shutting down VoxTray...");
        let _ = engine.stop_recording().await;
        server_handle.abort();
    });

    Ok(())
}
