use crate::config::AppConfig;
use crate::models::AudioSegment;
use crate::stt::{Transcriber, TranscriptionResult};
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use flate2::read::GzDecoder;
use std::io::Read;
use std::path::{Path, PathBuf};
#[cfg(feature = "tinyasr")]
use std::sync::{Arc, Mutex};

/// Pinned Apache-2.0 commit of `dkaraush/tinyasr` used as fallback mirror for model packs.
const TINYASR_GH_REV: &str = "c2e03f26442ab2e4b9e14c3919a85eede2f86d84";

/// Popular Telegram TinyASR INT4 language packs (~30–38 MiB each, Apache-2.0).
pub const KNOWN_TINYASR_PACKS: &[(&str, &str)] = &[
    ("en-es-it-pt", "English, Spanish, Italian, Portuguese (~32 MiB)"),
    ("hi-mr-ur", "Hindi, Marathi, Urdu (~32 MiB)"),
    ("ta-te-kn-ml", "Tamil, Telugu, Kannada, Malayalam (~39 MiB)"),
    ("gu-bn-pa-si-or-as", "Gujarati, Bengali, Punjabi, Sinhala, Odia, Assamese (~38 MiB)"),
    ("fr-de", "French, German (~32 MiB)"),
    ("en-ru-uk", "English, Russian, Ukrainian (~33 MiB)"),
    ("ja", "Japanese (~39 MiB)"),
    ("ko", "Korean (~38 MiB)"),
    ("zh", "Chinese Mandarin (~37 MiB)"),
    ("yue", "Cantonese (~40 MiB)"),
    ("ar", "Arabic (~31 MiB)"),
    ("vi", "Vietnamese (~37 MiB)"),
    ("tr-az", "Turkish, Azerbaijani (~31 MiB)"),
    ("id-ms", "Indonesian, Malay (~31 MiB)"),
    ("nl-sv-no-da-is-af", "Dutch, Swedish, Norwegian, Danish, Icelandic, Afrikaans (~38 MiB)"),
    ("pl-cs-sk", "Polish, Czech, Slovak (~32 MiB)"),
    ("he", "Hebrew (~38 MiB)"),
    ("th-lo", "Thai, Lao (~37 MiB)"),
    ("fa", "Persian (~36 MiB)"),
    ("el", "Greek (~36 MiB)"),
];

/// Map convenient short language codes (like `en`, `hi`, `te`, `ta`, `de`) to their
/// canonical Telegram TinyASR `.tzf` pack name.
pub fn resolve_pack_alias(input: &str) -> String {
    let clean = input
        .trim()
        .trim_end_matches(".tzf.gz")
        .trim_end_matches(".tzf")
        .to_ascii_lowercase();
    match clean.as_str() {
        "en" | "es" | "it" | "pt" => "en-es-it-pt".into(),
        "hi" | "mr" | "ur" => "hi-mr-ur".into(),
        "ta" | "te" | "kn" | "ml" => "ta-te-kn-ml".into(),
        "gu" | "pa" | "si" | "or" | "as" => "gu-bn-pa-si-or-as".into(),
        "fr" | "de" => "fr-de".into(),
        "ru" | "uk" => "en-ru-uk".into(),
        "tr" | "az" => "tr-az".into(),
        "id" | "ms" => "id-ms".into(),
        "nl" | "sv" | "no" | "da" | "is" | "af" => "nl-sv-no-da-is-af".into(),
        "pl" | "cs" | "sk" => "pl-cs-sk".into(),
        "th" | "lo" => "th-lo".into(),
        _ => clean,
    }
}

/// Download and gunzip a TinyASR language pack (`.tzf.gz`) plus `silero_vad.onnx.gz`
/// into `<models_dir>/tinyasr/`.
pub async fn download_tinyasr_pack(pack_or_alias: &str, tinyasr_dir: &Path) -> Result<(PathBuf, PathBuf)> {
    let canonical = resolve_pack_alias(pack_or_alias);
    if canonical.is_empty()
        || canonical.contains("..")
        || canonical.contains('/')
        || canonical.contains('\\')
    {
        return Err(anyhow!("invalid TinyASR model pack name: '{pack_or_alias}'"));
    }

    tokio::fs::create_dir_all(tinyasr_dir)
        .await
        .with_context(|| format!("failed to create TinyASR models directory {}", tinyasr_dir.display()))?;

    let vad_dest = tinyasr_dir.join("silero_vad.onnx");
    if !vad_dest.exists() {
        download_and_gunzip("silero_vad.onnx.gz", &vad_dest).await?;
    }

    let model_dest = tinyasr_dir.join(format!("{canonical}.tzf"));
    if !model_dest.exists() {
        let gz_name = format!("{canonical}.tzf.gz");
        download_and_gunzip(&gz_name, &model_dest).await?;
    }

    Ok((model_dest, vad_dest))
}

async fn download_and_gunzip(gz_filename: &str, dest: &Path) -> Result<()> {
    let urls = [
        format!(
            "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/{gz_filename}"
        ),
        format!(
            "https://raw.githubusercontent.com/dkaraush/tinyasr/{TINYASR_GH_REV}/models/{gz_filename}"
        ),
    ];

    let client = reqwest::Client::builder()
        .user_agent("voxtray/0.1")
        .build()?;

    let mut last_err = None;
    let mut gz_bytes = None;
    for url in &urls {
        match client.get(url).send().await {
            Ok(resp) if resp.status().is_success() => {
                match resp.bytes().await {
                    Ok(b) => {
                        gz_bytes = Some(b);
                        break;
                    }
                    Err(e) => last_err = Some(anyhow!("failed reading body from {url}: {e}")),
                }
            }
            Ok(resp) => {
                last_err = Some(anyhow!("HTTP {} downloading {url}", resp.status()));
            }
            Err(e) => {
                last_err = Some(anyhow!("network error downloading {url}: {e}"));
            }
        }
    }

    let compressed = gz_bytes.ok_or_else(|| {
        last_err.unwrap_or_else(|| anyhow!("failed to download {gz_filename}"))
    })?;

    let tmp_path = dest.with_extension("part");
    let tmp_clone = tmp_path.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let mut decoder = GzDecoder::new(&compressed[..]);
        let mut out = Vec::new();
        decoder
            .read_to_end(&mut out)
            .context("failed to gunzip TinyASR model artifact")?;
        std::fs::write(&tmp_clone, &out)
            .with_context(|| format!("failed to write {}", tmp_clone.display()))?;
        Ok(())
    })
    .await
    .context("gunzip worker panicked")??;

    tokio::fs::rename(&tmp_path, dest).await?;
    Ok(())
}

/// Pure-Rust offline speech-to-text provider backed by Telegram's TinyASR (`dkaraush/tinyasr`).
pub struct TinyAsrTranscriber {
    model_pack: String,
    #[allow(dead_code)]
    model_path: PathBuf,
    #[allow(dead_code)]
    vad_path: PathBuf,
    #[allow(dead_code)]
    para_path: PathBuf,
    #[allow(dead_code)]
    default_language: String,
    #[allow(dead_code)]
    threads: usize,
    #[allow(dead_code)]
    beam: usize,
    #[allow(dead_code)]
    hotwords: Vec<String>,
    #[cfg(feature = "tinyasr")]
    models_cache: Arc<Mutex<Option<Arc<tinyasr::Models>>>>,
}

impl TinyAsrTranscriber {
    pub fn new(cfg: &AppConfig) -> Self {
        Self {
            model_pack: cfg.stt.tinyasr.model_pack.clone(),
            model_path: cfg.tinyasr_model_path(),
            vad_path: cfg.tinyasr_vad_path(),
            para_path: cfg.tinyasr_para_path(),
            default_language: cfg
                .stt
                .language
                .clone()
                .filter(|l| !l.trim().is_empty() && l != "auto")
                .unwrap_or_else(|| "en".into()),
            threads: cfg.stt.tinyasr.threads.max(1),
            beam: cfg.stt.tinyasr.beam.max(1),
            hotwords: cfg.stt.tinyasr.hotwords.clone(),
            #[cfg(feature = "tinyasr")]
            models_cache: Arc::new(Mutex::new(None)),
        }
    }
}

#[async_trait]
impl Transcriber for TinyAsrTranscriber {
    fn name(&self) -> &str {
        "tinyasr"
    }

    #[allow(unused_variables)]
    async fn transcribe(&self, audio: &AudioSegment) -> Result<TranscriptionResult> {
        #[cfg(feature = "tinyasr")]
        {
            if !self.model_path.exists() || !self.vad_path.exists() {
                return Err(anyhow!(
                    "TinyASR pack '{}' (or silero_vad.onnx) not found at {}. Run `voxtray model download {}` or POST /api/v1/models/download first, or switch provider to openai/deepgram/gemini.",
                    self.model_pack,
                    self.model_path.display(),
                    self.model_pack
                ));
            }

            let cache = self.models_cache.clone();
            let model_path = self.model_path.clone();
            let vad_path = self.vad_path.clone();
            let para_path = self.para_path.clone();
            let threads = self.threads;
            let beam = self.beam;
            let hotwords = self.hotwords.clone();
            let requested_lang = audio
                .language_hint
                .clone()
                .filter(|l| !l.trim().is_empty() && l != "auto")
                .unwrap_or_else(|| self.default_language.clone());
            let samples = audio.samples.clone();

            let (text, used_lang) =
                tokio::task::spawn_blocking(move || -> Result<(String, String)> {
                    let models = {
                        let mut guard = cache.lock().expect("tinyasr models mutex poisoned");
                        if let Some(existing) = guard.as_ref() {
                            existing.clone()
                        } else {
                            let mut loaded = tinyasr::Models::load_file(&model_path, &vad_path)
                                .map_err(|e| anyhow!("failed to load TinyASR model pack: {e}"))?;
                            loaded.set_threads(threads);
                            if para_path.exists() {
                                let _ = loaded.set_para_file(Some(para_path.as_path()));
                            }
                            let arc = Arc::new(loaded);
                            *guard = Some(arc.clone());
                            arc
                        }
                    };

                    // Pick the requested language if present in this pack; else fall back to the pack's primary language.
                    let supported = models.langs();
                    let lang = if supported
                        .iter()
                        .any(|c| c.eq_ignore_ascii_case(&requested_lang))
                    {
                        requested_lang
                    } else if let Some(prefix_match) = supported.iter().find(|c| {
                        c.split(['-', '_'])
                            .next()
                            .is_some_and(|b| b.eq_ignore_ascii_case(&requested_lang))
                    }) {
                        (*prefix_match).to_string()
                    } else {
                        supported
                            .first()
                            .copied()
                            .unwrap_or("en")
                            .to_string()
                    };

                    let mut tx = tinyasr::Transcription::new(&models, &lang, beam)
                        .map_err(|e| anyhow!("failed to start TinyASR transcription: {e}"))?;

                    if !hotwords.is_empty() {
                        let refs: Vec<&str> = hotwords.iter().map(|s| s.as_str()).collect();
                        tx.set_context_phrases(&refs, tinyasr::DEFAULT_CONTEXT_SCORE);
                    }

                    // Pad slightly with trailing silence (0.4s) so Silero VAD + end-of-turn cleanly closes short utterances.
                    tx.push(&samples);
                    tx.push(&vec![0.0f32; 6_400]);
                    tx.finish();

                    let mut out = String::new();
                    for piece in tx {
                        for w in piece {
                            let tok = w.text.as_str();
                            if tok.is_empty() {
                                continue;
                            }
                            if !out.is_empty() && !w.join && !out.ends_with('\n') {
                                out.push(' ');
                            }
                            out.push_str(tok);
                        }
                    }

                    Ok((out.trim().to_string(), lang))
                })
                .await
                .context("tinyasr worker task panicked")??;

            return Ok(TranscriptionResult {
                text,
                confidence: None,
                language: Some(used_lang),
                provider: "tinyasr".into(),
            });
        }

        #[cfg(not(feature = "tinyasr"))]
        {
            Err(anyhow!(
                "built without embedded `tinyasr` feature (pack '{}'). Rebuild with default features (`--features tinyasr`) or switch provider to openai/deepgram/gemini.",
                self.model_pack
            ))
        }
    }
}
