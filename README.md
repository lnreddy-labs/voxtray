# VoxTray

> **100% Local. Nothing Leaves Your Device.**

**Cross-platform, pure-Rust, tray-only dual-channel meeting & voice transcription daemon** powered exclusively by on-device **Telegram TinyASR** (Apache 2.0, ~32–38 MB INT4 language packs), with a **native MCP (Model Context Protocol) server** (`stdio` + Streamable HTTP `/mcp`) and local REST, WebSocket, SSE, and HMAC-signed Webhook APIs — built for proactive AI assistants like **Jarvis**.

- **100% Local, Zero Cloud STT** — No OpenAI, Deepgram, or cloud speech APIs. No API keys, no audio uploads, no subscription fees. After a one-time ~34 MB offline language pack download, VoxTray works completely air-gapped.
- **Tray-Only Native Rust Binary** — Zero main windows, zero macOS Dock icon (`ActivationPolicy::Accessory`), procedurally rendered status icons (Idle / Recording / Paused), quick on-device language switcher in the tray menu, and `--headless` daemon mode.
- **Native Rust MCP Server (Zero Python)** — Connect Jarvis directly via **`voxtray mcp`** (stdio) or **`http://127.0.0.1:4829/mcp`** (Streamable HTTP JSON-RPC 2.0) with 14 tools, 5 live resources, and 2 built-in prompts.
- **Dual-Channel Speaker Separation** — Captures your **microphone (`me`)** and **system/meeting loopback audio (`remote`)** simultaneously through independent adaptive VAD segmenters so both sides of calls and recordings are cleanly labeled.
- **Ultra-Light On-Device ASR (`tinyasr`)** — Pure Rust + CPU SIMD kernels (NEON/AVX2/AVX-512), built-in Silero VAD, hotword context biasing (`Jarvis`, teammate names), and 75 languages including English, Hindi, Telugu, Tamil, Kannada, Malayalam, Bengali, and more.
- **Local SQLite + FTS5 Archive** — Every meeting and utterance is persisted locally in SQLite with BM25 full-text search, speaker filtering, and `json` / `text` / `markdown` / `srt` transcript exports.

---

## Quick Start

### 1. Build (Pure Rust — No CMake or C++ Required)

**Prerequisites by OS:**
- **Windows 10/11**: Rust toolchain (`>= 1.85`). System loopback works **out of the box** via WASAPI.
- **macOS**: Rust toolchain (`>= 1.85`). For system audio loopback, install [BlackHole 2ch](https://existential.audio/blackhole/) (`brew install blackhole-2ch`) and route output through a **Multi-Output Device** in *Audio MIDI Setup*.
- **Linux**: Rust toolchain (`>= 1.85`) + `libasound2-dev` + `libgtk-3-dev` + `libayatana-appindicator3-dev` + `libxdo-dev` (and `pulseaudio-utils` / `pipewire-pulse` for automatic `@DEFAULT_MONITOR@` capture).

```bash
cargo build --release
```

### 2. One-Time Offline Language Pack Download (~32 MB + 1.9 MB Silero VAD)

```bash
# English (+ Spanish, Italian, Portuguese) — ~32 MiB
./target/release/voxtray model download en

# Other packs (short aliases work automatically):
#   voxtray model download hi   -> hi-mr-ur (Hindi, Marathi, Urdu)
#   voxtray model download te   -> ta-te-kn-ml (Tamil, Telugu, Kannada, Malayalam)
#   voxtray model list          -> list all supported offline packs
```

Once downloaded, **zero internet access is required** to record, transcribe, search, or serve MCP/API requests.

### 3. Run the Tray App

```bash
# Tray-only mode + localhost API & MCP server on http://127.0.0.1:4829
./target/release/voxtray

# Auto-start recording on launch (optional language override)
./target/release/voxtray run --auto-record --language en

# Headless daemon mode (no GUI/tray required)
./target/release/voxtray run --headless

# List detected microphones & system loopback devices
./target/release/voxtray devices

# Generate a starter config.toml
./target/release/voxtray config init
```

---

## Connecting Jarvis via MCP (Model Context Protocol)

VoxTray speaks **native MCP JSON-RPC 2.0** directly from the single Rust binary.

### Option A: Stdio MCP (`voxtray mcp`) — Recommended for MCP Hosts

```json
{
  "mcpServers": {
    "voxtray": {
      "command": "/path/to/voxtray",
      "args": ["mcp"]
    }
  }
}
```

By default, `voxtray mcp` bridges seamlessly to your running VoxTray tray daemon (`http://127.0.0.1:4829/mcp`), so Jarvis controls the live tray recording session in real time. Pass `["mcp", "--standalone"]` to query/transcribe directly against the local SQLite database without the tray daemon running.

### Option B: Streamable HTTP MCP (`POST /mcp`)

```json
{
  "mcpServers": {
    "voxtray": {
      "url": "http://127.0.0.1:4829/mcp"
    }
  }
}
```

If `VOXTRAY_API_KEY` (or `server.auth_token`) is configured, include `Authorization: Bearer <token>`.

### Exposed MCP Tools
| Tool | Description |
|---|---|
| `voxtray_status` | Live recording state, active devices, local TinyASR status, archive counts |
| `voxtray_list_devices` | List microphones and system loopback devices |
| `voxtray_start_recording` | Start 100% local dual-channel recording (`title`, `tags`, `capture_mic`, `capture_system`, `language`, `save_audio`) |
| `voxtray_stop_recording` | Stop recording, flush VAD buffers, fire `session.ended` webhooks, return full transcript |
| `voxtray_pause_recording` | Pause active capture |
| `voxtray_resume_recording` | Resume paused capture |
| `voxtray_get_current_transcript` | Get live dual-channel transcript of the active recording (`text`, `markdown`, `srt`, `json`) |
| `voxtray_list_sessions` | List past/active sessions (filter by `status`, `tag`, `limit`) |
| `voxtray_get_transcript` | Fetch full transcript of any session UUID (`text`, `markdown`, `srt`, `json`) |
| `voxtray_search_transcripts` | SQLite FTS5 + BM25 full-text search across all transcripts (`query`, `speaker`, `session_id`, `limit`) |
| `voxtray_get_recent_context` | Prompt-ready transcript of everything spoken over the last `N` minutes (default `15`) |
| `voxtray_transcribe_wav_file` | Transcribe any local `.wav` file on-device into the searchable archive |
| `voxtray_manage_webhooks` | List, create, delete, or test local HMAC-signed push webhooks (`list`, `create`, `delete`, `test`) |
| `voxtray_configure_stt` | Hot-update local TinyASR `language`, `model_pack`, `hotwords`, and `beam` at runtime |

### Exposed MCP Resources & Prompts
- **Resources**: `voxtray://status`, `voxtray://sessions/current`, `voxtray://context/recent`, `voxtray://sessions`, `voxtray://sessions/{session_id}`
- **Prompts**: `summarize_meeting` (`session_id` optional), `proactive_checkin` (`minutes` optional, default `15`)

---

## Local REST, WebSocket, SSE & Webhook API (`http://127.0.0.1:4829`)

- **MCP**: `POST /mcp`
- **Recording**: `POST /api/v1/recording/{start,stop,pause,resume,toggle}`
- **Sessions & Transcripts**: `GET /api/v1/sessions`, `GET /api/v1/sessions/current`, `GET /api/v1/sessions/{id}/transcript?format=json|text|markdown|srt`, `POST /api/v1/transcribe` (multipart WAV)
- **Jarvis Memory & Search**: `GET /api/v1/search?q=...&speaker=me|remote`, `GET /api/v1/context/recent?minutes=15&format=json|text`
- **Real-time Streaming**: `ws://127.0.0.1:4829/api/v1/stream/ws`, `http://127.0.0.1:4829/api/v1/stream/sse`
- **Local Proactive Webhooks**: `GET/POST /api/v1/webhooks`, `DELETE /api/v1/webhooks/{id}`, `POST /api/v1/webhooks/{id}/test`, `GET /api/v1/webhooks/deliveries` (signed with `X-VoxTray-Signature-256: sha256=<hmac>`)
- **Local Config & Offline Packs**: `GET /api/v1/config`, `PATCH /api/v1/config/stt`, `GET /api/v1/models`, `POST /api/v1/models/download`
