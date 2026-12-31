use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub server: ServerConfig,
    pub storage: StorageConfig,
    pub audio: AudioConfig,
    pub stt: SttConfig,
    pub webhooks: Vec<StaticWebhookConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    /// Optional Bearer token required on all `/api/v1/*` and `/mcp` requests (except `/api/v1/health`).
    /// Can also be set via `VOXTRAY_API_KEY`.
    pub auth_token: Option<String>,
    pub allow_cors_origins: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageConfig {
    pub data_dir: PathBuf,
    pub db_path: Option<PathBuf>,
    pub recordings_dir: Option<PathBuf>,
    pub models_dir: Option<PathBuf>,
    /// Whether to persist raw 16kHz WAV audio files alongside transcripts.
    pub save_audio_default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    pub capture_mic_default: bool,
    pub capture_system_default: bool,
    pub mic_device: Option<String>,
    pub system_device: Option<String>,
    /// Minimum RMS speech threshold (0.0..1.0). Adapted dynamically above noise floor.
    pub vad_rms_threshold: f32,
    /// Milliseconds of trailing silence before finalizing an utterance chunk.
    pub vad_silence_ms: u64,
    /// Minimum speech duration in ms to emit a segment (filters clicks/pops).
    pub vad_min_speech_ms: u64,
    /// Maximum single utterance chunk duration in ms before force-flushing.
    pub vad_max_chunk_ms: u64,
    /// Pre-roll audio kept before speech onset in ms so leading syllables aren't clipped.
    pub vad_pre_roll_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SttConfig {
    /// Active provider: "tinyasr" (offline default) | "openai" | "deepgram" | "gemini" | "mock"
    pub provider: String,
    /// Target language code for TinyASR / cloud hints (e.g. "en", "hi", "te", "ta", "es").
    pub language: Option<String>,
    pub tinyasr: TinyAsrConfig,
    pub openai: OpenAiSttConfig,
    pub deepgram: DeepgramSttConfig,
    pub gemini: GeminiSttConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TinyAsrConfig {
    /// TinyASR language pack name or alias (e.g. "en-es-it-pt", "hi-mr-ur", "ta-te-kn-ml").
    pub model_pack: String,
    /// Explicit path to an uncompressed `.tzf` model file.
    /// Defaults to `<models_dir>/tinyasr/<model_pack>.tzf`.
    pub model_path: Option<PathBuf>,
    /// Explicit path to `silero_vad.onnx`. Defaults to `<models_dir>/tinyasr/silero_vad.onnx`.
    pub vad_path: Option<PathBuf>,
    /// Optional path to `tinypar.tpar` paragraph segmentation model.
    pub para_path: Option<PathBuf>,
    /// CPU threads for TinyASR SIMD inference (results are identical across thread counts).
    pub threads: usize,
    /// Beam width for full-context second-pass decoding (default: 4; 1 = fastest greedy).
    pub beam: usize,
    /// Optional hotword/context biasing phrases (e.g. ["Jarvis", "VoxTray", teammate names]).
    pub hotwords: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenAiSttConfig {
    pub api_key: Option<String>,
    pub base_url: String,
    pub model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DeepgramSttConfig {
    pub api_key: Option<String>,
    pub base_url: String,
    pub model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GeminiSttConfig {
    pub api_key: Option<String>,
    pub base_url: String,
    pub model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StaticWebhookConfig {
    pub url: String,
    pub secret: Option<String>,
    #[serde(default = "default_webhook_events")]
    pub events: Vec<String>,
}

fn default_webhook_events() -> Vec<String> {
    vec![
        "session.started".into(),
        "segment.created".into(),
        "session.ended".into(),
    ]
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            server: ServerConfig::default(),
            storage: StorageConfig::default(),
            audio: AudioConfig::default(),
            stt: SttConfig::default(),
            webhooks: Vec::new(),
        }
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: 4829,
            auth_token: None,
            allow_cors_origins: vec!["*".into()],
        }
    }
}

impl Default for StorageConfig {
    fn default() -> Self {
        let data_dir = ProjectDirs::from("ai", "jarvis", "voxtray")
            .map(|d| d.data_local_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".voxtray"));
        Self {
            data_dir,
            db_path: None,
            recordings_dir: None,
            models_dir: None,
            save_audio_default: false,
        }
    }
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            capture_mic_default: true,
            capture_system_default: true,
            mic_device: None,
            system_device: None,
            vad_rms_threshold: 0.012,
            vad_silence_ms: 850,
            vad_min_speech_ms: 350,
            vad_max_chunk_ms: 25_000,
            vad_pre_roll_ms: 300,
        }
    }
}

impl Default for SttConfig {
    fn default() -> Self {
        Self {
            provider: "tinyasr".into(),
            language: Some("en".into()),
            tinyasr: TinyAsrConfig::default(),
            openai: OpenAiSttConfig::default(),
            deepgram: DeepgramSttConfig::default(),
            gemini: GeminiSttConfig::default(),
        }
    }
}

impl Default for TinyAsrConfig {
    fn default() -> Self {
        Self {
            model_pack: "en-es-it-pt".into(),
            model_path: None,
            vad_path: None,
            para_path: None,
            threads: 4,
            beam: 4,
            hotwords: vec!["Jarvis".into()],
        }
    }
}

impl Default for OpenAiSttConfig {
    fn default() -> Self {
        Self {
            api_key: None,
            base_url: "https://api.openai.com/v1".into(),
            model: "whisper-1".into(),
        }
    }
}

impl Default for DeepgramSttConfig {
    fn default() -> Self {
        Self {
            api_key: None,
            base_url: "https://api.deepgram.com/v1".into(),
            model: "nova-2".into(),
        }
    }
}

impl Default for GeminiSttConfig {
    fn default() -> Self {
        Self {
            api_key: None,
            base_url: "https://generativelanguage.googleapis.com/v1beta".into(),
            model: "gemini-2.5-flash".into(),
        }
    }
}

impl AppConfig {
    pub fn default_config_path() -> PathBuf {
        ProjectDirs::from("ai", "jarvis", "voxtray")
            .map(|d| d.config_dir().join("config.toml"))
            .unwrap_or_else(|| PathBuf::from("voxtray.toml"))
    }

    pub fn db_path(&self) -> PathBuf {
        self.storage
            .db_path
            .clone()
            .unwrap_or_else(|| self.storage.data_dir.join("voxtray.db"))
    }

    pub fn recordings_dir(&self) -> PathBuf {
        self.storage
            .recordings_dir
            .clone()
            .unwrap_or_else(|| self.storage.data_dir.join("recordings"))
    }

    pub fn models_dir(&self) -> PathBuf {
        self.storage
            .models_dir
            .clone()
            .unwrap_or_else(|| self.storage.data_dir.join("models"))
    }

    pub fn tinyasr_dir(&self) -> PathBuf {
        self.models_dir().join("tinyasr")
    }

    pub fn tinyasr_model_path(&self) -> PathBuf {
        self.stt.tinyasr.model_path.clone().unwrap_or_else(|| {
            let canonical = crate::stt::tinyasr::resolve_pack_alias(&self.stt.tinyasr.model_pack);
            self.tinyasr_dir().join(format!("{canonical}.tzf"))
        })
    }

    pub fn tinyasr_vad_path(&self) -> PathBuf {
        self.stt
            .tinyasr
            .vad_path
            .clone()
            .unwrap_or_else(|| self.tinyasr_dir().join("silero_vad.onnx"))
    }

    pub fn tinyasr_para_path(&self) -> PathBuf {
        self.stt
            .tinyasr
            .para_path
            .clone()
            .unwrap_or_else(|| self.tinyasr_dir().join("tinypar.tpar"))
    }

    /// Load configuration from TOML file (if present) and overlay environment variables.
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let mut cfg = if let Some(p) = path {
            if p.exists() {
                let raw = std::fs::read_to_string(p)
                    .with_context(|| format!("failed to read config file {}", p.display()))?;
                toml::from_str(&raw)
                    .with_context(|| format!("failed to parse TOML config {}", p.display()))?
            } else {
                Self::default()
            }
        } else {
            let default_path = Self::default_config_path();
            if default_path.exists() {
                let raw = std::fs::read_to_string(&default_path).with_context(|| {
                    format!("failed to read config file {}", default_path.display())
                })?;
                toml::from_str(&raw).with_context(|| {
                    format!("failed to parse TOML config {}", default_path.display())
                })?
            } else {
                Self::default()
            }
        };

        cfg.apply_env_overrides();
        Ok(cfg)
    }

    pub fn apply_env_overrides(&mut self) {
        if let Ok(v) = std::env::var("VOXTRAY_HOST") {
            if !v.is_empty() {
                self.server.host = v;
            }
        }
        if let Ok(v) = std::env::var("VOXTRAY_PORT") {
            if let Ok(port) = v.parse::<u16>() {
                self.server.port = port;
            }
        }
        if let Ok(v) = std::env::var("VOXTRAY_API_KEY") {
            if !v.is_empty() {
                self.server.auth_token = Some(v);
            }
        }
        if let Ok(v) = std::env::var("VOXTRAY_DATA_DIR") {
            if !v.is_empty() {
                self.storage.data_dir = PathBuf::from(v);
            }
        }
        if let Ok(v) = std::env::var("VOXTRAY_STT_PROVIDER") {
            if !v.is_empty() {
                self.stt.provider = v;
            }
        }
        if let Ok(v) = std::env::var("VOXTRAY_LANGUAGE") {
            if !v.is_empty() {
                self.stt.language = Some(v);
            }
        }
        if let Ok(v) = std::env::var("VOXTRAY_TINYASR_PACK") {
            if !v.is_empty() {
                self.stt.tinyasr.model_pack = v;
            }
        }
        if let Ok(v) = std::env::var("VOXTRAY_TINYASR_HOTWORDS") {
            let list: Vec<String> = v
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if !list.is_empty() {
                self.stt.tinyasr.hotwords = list;
            }
        }
        if let Ok(v) = std::env::var("OPENAI_API_KEY") {
            if !v.is_empty() && self.stt.openai.api_key.is_none() {
                self.stt.openai.api_key = Some(v);
            }
        }
        if let Ok(v) = std::env::var("DEEPGRAM_API_KEY") {
            if !v.is_empty() && self.stt.deepgram.api_key.is_none() {
                self.stt.deepgram.api_key = Some(v);
            }
        }
        if let Ok(v) = std::env::var("GEMINI_API_KEY") {
            if !v.is_empty() && self.stt.gemini.api_key.is_none() {
                self.stt.gemini.api_key = Some(v);
            }
        }
    }

    /// Return a sanitized JSON view of config with API keys / secrets redacted.
    pub fn redacted(&self) -> serde_json::Value {
        serde_json::json!({
            "server": {
                "host": self.server.host,
                "port": self.server.port,
                "auth_enabled": self.server.auth_token.is_some(),
                "allow_cors_origins": self.server.allow_cors_origins,
            },
            "storage": {
                "data_dir": self.storage.data_dir,
                "db_path": self.db_path(),
                "recordings_dir": self.recordings_dir(),
                "models_dir": self.models_dir(),
                "save_audio_default": self.storage.save_audio_default,
            },
            "audio": self.audio,
            "stt": {
                "provider": self.stt.provider,
                "language": self.stt.language,
                "tinyasr": {
                    "model_pack": self.stt.tinyasr.model_pack,
                    "model_path": self.tinyasr_model_path(),
                    "model_installed": self.tinyasr_model_path().exists(),
                    "vad_path": self.tinyasr_vad_path(),
                    "vad_installed": self.tinyasr_vad_path().exists(),
                    "threads": self.stt.tinyasr.threads,
                    "beam": self.stt.tinyasr.beam,
                    "hotwords": self.stt.tinyasr.hotwords,
                },
                "openai": {
                    "configured": self.stt.openai.api_key.is_some(),
                    "base_url": self.stt.openai.base_url,
                    "model": self.stt.openai.model,
                },
                "deepgram": {
                    "configured": self.stt.deepgram.api_key.is_some(),
                    "base_url": self.stt.deepgram.base_url,
                    "model": self.stt.deepgram.model,
                },
                "gemini": {
                    "configured": self.stt.gemini.api_key.is_some(),
                    "base_url": self.stt.gemini.base_url,
                    "model": self.stt.gemini.model,
                },
            }
        })
    }
}
