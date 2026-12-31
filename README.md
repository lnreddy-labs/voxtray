# VoxTray

**100% Local. Nothing Leaves Your Device.**

[![Website & Downloads](https://img.shields.io/badge/Website-lnreddy--labs.github.io%2Fvoxtray-2563eb?style=flat-square)](https://lnreddy-labs.github.io/voxtray/)
[![Releases](https://img.shields.io/github/v/release/lnreddy-labs/voxtray?style=flat-square&label=Release)](https://github.com/lnreddy-labs/voxtray/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-10b981?style=flat-square)](LICENSE)
[![Pure Rust](https://img.shields.io/badge/Rust-100%25%20Local%20TinyASR-f97316?style=flat-square)](https://github.com/dkaraush/tinyasr)

**VoxTray** is a lightweight, cross-platform **tray-only** meeting & voice transcription daemon built in **pure Rust**. It listens to **both sides** of your meetings, calls, and voice recordings simultaneously — separating your **microphone (`Me`)** from **system/desktop loopback audio (`Remote`)** — transcribes everything **100% on-device** using **Telegram's Apache-2.0 TinyASR**, stores searchable history in local **SQLite FTS5**, and exposes a **native MCP (Model Context Protocol) server** alongside REST, WebSocket, SSE, and HMAC-signed Webhook APIs so proactive AI assistants like **Jarvis** can tap into your live and historical spoken context.

> **Showcase & Prebuilt Downloads:** [https://lnreddy-labs.github.io/voxtray/](https://lnreddy-labs.github.io/voxtray/)

---

## Why VoxTray?

- **100% Local & Private — Zero Cloud STT**: No cloud speech APIs, no API keys, no audio uploads, no monthly transcription bills. After a one-time ~32–38 MB offline language pack download, VoxTray works completely air-gapped.
- **True Dual-Channel Speaker Separation**: Captures your local **microphone (`me`)** and **system loopback audio (`remote`)** independently through separate 16 kHz adaptive VAD pipelines — so you never lose track of who said what on Zoom, Google Meet, Teams, Discord, or podcasts.
- **Tray-Only Native Binary (Zero Bloat)**: Runs silently in your OS menu bar / notification tray with zero main windows and no macOS Dock icon (`ActivationPolicy::Accessory`). Programmatic status icons show **Idle**, **Recording**, and **Paused** at a glance, with a built-in on-device language switcher and `--headless` daemon mode.
- **Pure-Rust On-Device TinyASR Engine**: Powered by [Telegram TinyASR](https://github.com/dkaraush/tinyasr) (Apache-2.0) with hand-tuned CPU SIMD kernels (NEON, AVX2, AVX-512), built-in **Silero VAD**, word timestamps, punctuation, **hotword context biasing** (boost `"Jarvis"`, teammate names, or technical terms), and 75 languages (~32–38 MB per pack, ~60×–150× realtime on CPU — no GPU, no CMake, no C++ compiler).
- **Native Rust MCP Server (Stdio + Streamable HTTP)**: Plugs straight into Jarvis, Claude Desktop, Cursor, or any MCP host via `voxtray mcp` (stdio) or `POST http://127.0.0.1:4829/mcp` — zero Python or Node.js wrappers required.
- **Built for Proactive AI Assistants**: Dedicated `GET /api/v1/context/recent?minutes=15` endpoint, instant SQLite **FTS5 + BM25** full-text search across all past meetings, real-time **WebSocket** & **SSE** streams, and **HMAC-SHA256 signed push webhooks** with retry and delivery logs.

---

## Architecture

```
 ┌────────────────────────┐       ┌───────────────────────────────┐
 │  Microphone ("Me")     │       │ System Loopback ("Remote")    │
 │  cpal (Win/macOS/Linux)│       │ WASAPI / parec / BlackHole    │
 └───────────┬────────────┘       └──────────────┬────────────────┘
             │ 16kHz Mono + Adaptive VAD         │ 16kHz Mono + Adaptive VAD
             └─────────────────┬─────────────────┘
                               ▼
                 ┌───────────────────────────┐
                 │  Telegram TinyASR (INT4)  │  100% On-Device CPU SIMD
                 │  Silero VAD + Hotwords    │  ~34 MB pack · Apache-2.0
                 └─────────────┬─────────────┘
                               ▼
                 ┌───────────────────────────┐
                 │  SQLite + FTS5 Archive    │  Local disk, BM25 search
                 │  + Broadcast Event Bus    │  JSON / Text / MD / SRT
                 └──────┬──────┬──────┬──────┘
                        │      │      │
          ┌─────────────┘      │      └─────────────┐
          ▼                    ▼                    ▼
  ┌───────────────┐   ┌─────────────────┐   ┌───────────────┐
  │ Native MCP    │   │ REST + WS + SSE │   │ HMAC Webhooks │
  │ stdio & /mcp  │   │ 127.0.0.1:4829  │   │ Push to Jarvis│
  └───────────────┘   └─────────────────┘   └───────────────┘
```

---

## Installation

### Option 1: Download Prebuilt Binary (Recommended)

Grab the latest binary for **Windows (x64)**, **macOS (Apple Silicon / Intel)**, or **Linux (x64)** from the [VoxTray Showcase & Downloads page](https://lnreddy-labs.github.io/voxtray/) or [GitHub Releases](https://github.com/lnreddy-labs/voxtray/releases/latest).

### Option 2: Build from Source (Pure Rust — No CMake/C++ Required)

**Requirements:**
- **Windows 10/11**: Rust `>= 1.85`. System loopback capture works **out of the box** via WASAPI.
- **macOS**: Rust `>= 1.85`. For system audio loopback, install [BlackHole 2ch](https://existential.audio/blackhole/) (`brew install blackhole-2ch`) and select a **Multi-Output Device** in *Audio MIDI Setup*.
- **Linux**: Rust `>= 1.85` + `libasound2-dev libgtk-3-dev libayatana-appindicator3-dev libxdo-dev` (plus `pulseaudio-utils` or `pipewire-pulse` for automatic `@DEFAULT_MONITOR@` loopback).

```bash
git clone https://github.com/lnreddy-labs/voxtray.git
cd voxtray
cargo build --release
```

---

## Quick Start

### 1. Download an Offline Language Pack (One-Time, ~32–38 MB)

```bash
# English (+ Spanish, Italian, Portuguese) + Silero VAD
voxtray model download en

# Short aliases resolve automatically:
voxtray model download hi     # hi-mr-ur (Hindi, Marathi, Urdu)
voxtray model download te     # ta-te-kn-ml (Tamil, Telugu, Kannada, Malayalam)
voxtray model download fr     # fr-de (French, German)
voxtray model list            # View all supported packs & install status
```

Once downloaded, **no internet connection is needed** for recording, transcription, search, or MCP/API usage.

### 2. Launch the Tray App

```bash
# Start in system tray + local API & MCP on http://127.0.0.1:4829
voxtray

# Auto-start recording on launch with a specific language
voxtray run --auto-record --language en

# Run headless (no GUI/tray — great for servers or systemd)
voxtray run --headless

# Inspect detected microphones & loopback devices
voxtray devices

# Generate a starter config.toml
voxtray config init
```

### 3. System Tray Controls
Right-click (or click on macOS/Linux) the VoxTray icon in your system tray:
- **Status Indicator**: Slate mic (**Idle**), Crimson dot (**Recording**), Amber bars (**Paused**) — automatically synced even when Jarvis starts/stops recordings via MCP or REST.
- **Start / Stop Recording** & **Pause / Resume Recording**
- **Language (On-Device TinyASR)** submenu — switch active language (`en`, `hi`, `te`, `ta`, `kn`, `es`, `fr`, `de`) live without restarting.
- **Quit VoxTray** — cleanly flushes any trailing speech buffers before exiting.

---

## Connecting Jarvis (or Any AI Assistant) via MCP

VoxTray embeds a spec-compliant **MCP (Model Context Protocol, JSON-RPC 2.0)** server directly inside the binary.

### Stdio MCP (`voxtray mcp`) — Recommended

Add to your MCP host config (Jarvis, Claude Desktop, Cursor, Antigravity, etc.):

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

- **Default bridge mode (`["mcp"]`)**: forwards calls directly to your running VoxTray tray daemon (`http://127.0.0.1:4829/mcp`) so Jarvis controls live recordings in real time.
- **Standalone mode (`["mcp", "--standalone"]`)**: opens your local SQLite archive & TinyASR directly without needing the tray app running.

### Streamable HTTP MCP (`POST /mcp`)

```json
{
  "mcpServers": {
    "voxtray": {
      "url": "http://127.0.0.1:4829/mcp"
    }
  }
}
```

> If `VOXTRAY_API_KEY` (or `server.auth_token` in `config.toml`) is set, pass `Authorization: Bearer <token>` (or `?token=<token>` on WebSocket/SSE).

### MCP Tools (14)

| Tool | Purpose |
|---|---|
| `voxtray_status` | Live recording state, active devices, local TinyASR status, archive stats |
| `voxtray_list_devices` | List detected microphones and system loopback devices |
| `voxtray_start_recording` | Start dual-channel recording (`title`, `tags`, `capture_mic`, `capture_system`, `language`, `save_audio`) |
| `voxtray_stop_recording` | Stop recording, flush VAD buffers, emit `session.ended` webhooks, return full transcript |
| `voxtray_pause_recording` | Pause active capture |
| `voxtray_resume_recording` | Resume paused capture |
| `voxtray_get_current_transcript` | Live dual-channel transcript of the active session (`text`, `markdown`, `srt`, `json`) |
| `voxtray_list_sessions` | List past/active sessions (filter by `status`, `tag`, `limit`) |
| `voxtray_get_transcript` | Full transcript for any session UUID (`text`, `markdown`, `srt`, `json`) |
| `voxtray_search_transcripts` | SQLite FTS5 + BM25 search across all transcripts (`query`, `speaker`, `session_id`, `limit`) |
| `voxtray_get_recent_context` | Prompt-ready transcript of everything spoken in the last `N` minutes (default `15`) |
| `voxtray_transcribe_wav_file` | Transcribe any local `.wav` file on-device into the searchable archive |
| `voxtray_manage_webhooks` | List, register, delete, or test HMAC-signed push webhooks |
| `voxtray_configure_stt` | Hot-update local TinyASR `language`, `model_pack`, `hotwords`, and `beam` live |

### MCP Resources & Prompts
- **Resources**: `voxtray://status`, `voxtray://sessions/current`, `voxtray://context/recent`, `voxtray://sessions`, `voxtray://sessions/{session_id}`
- **Prompts**: `summarize_meeting` (`session_id` optional), `proactive_checkin` (`minutes` optional, default `15`)

---

## Local HTTP, WebSocket, SSE & Webhook API (`http://127.0.0.1:4829`)

| Category | Endpoints |
|---|---|
| **MCP** | `POST /mcp` |
| **Health & Devices** | `GET /api/v1/health`, `GET /api/v1/status`, `GET /api/v1/devices` |
| **Recording Control** | `POST /api/v1/recording/{start,stop,pause,resume,toggle}` |
| **Sessions & Exports** | `GET /api/v1/sessions`, `GET /api/v1/sessions/current`, `GET/PATCH/DELETE /api/v1/sessions/{id}`, `GET /api/v1/sessions/{id}/transcript?format=json\|text\|markdown\|srt` |
| **Audio Upload** | `POST /api/v1/sessions/{id}/transcribe` (raw WAV), `POST /api/v1/transcribe` (multipart WAV) |
| **Jarvis Memory** | `GET /api/v1/search?q=...&speaker=me\|remote`, `GET /api/v1/context/recent?minutes=15&format=json\|text` |
| **Real-Time Streams** | `ws://127.0.0.1:4829/api/v1/stream/ws`, `http://127.0.0.1:4829/api/v1/stream/sse` |
| **Push Webhooks** | `GET/POST /api/v1/webhooks`, `DELETE /api/v1/webhooks/{id}`, `POST /api/v1/webhooks/{id}/test`, `GET /api/v1/webhooks/deliveries` |
| **Config & Packs** | `GET /api/v1/config`, `PATCH /api/v1/config/stt`, `GET /api/v1/models`, `POST /api/v1/models/download` |

Webhook requests include `X-VoxTray-Event` and, when a secret is configured, `X-VoxTray-Signature-256: sha256=<hmac-hex>` with automatic retries and SQLite delivery audit logs.

---

## Configuration

Copy [`config.example.toml`](config.example.toml) or run `voxtray config init`:
- **Linux**: `~/.config/voxtray/config.toml`
- **macOS**: `~/Library/Application Support/ai.jarvis.voxtray/config.toml`
- **Windows**: `%APPDATA%\jarvis\voxtray\config\config.toml`

Key environment variables: `VOXTRAY_HOST`, `VOXTRAY_PORT`, `VOXTRAY_API_KEY`, `VOXTRAY_DATA_DIR`, `VOXTRAY_LANGUAGE`, `VOXTRAY_TINYASR_PACK`, `VOXTRAY_TINYASR_HOTWORDS`.

---

## Privacy & Credits

- **License**: VoxTray is released under the [MIT License](LICENSE).
- **On-Device ASR**: Powered by [Telegram TinyASR](https://github.com/dkaraush/tinyasr) (Apache-2.0) and [Silero VAD](https://github.com/snakers4/silero-vad) (MIT).
- **Privacy Guarantee**: VoxTray binds to `127.0.0.1` by default and never uploads audio or transcripts to any third-party cloud service.
