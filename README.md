# VoxTray

**100% Local. Nothing Leaves Your Device.**

[![Website & Downloads](https://img.shields.io/badge/Website-lnreddy--labs.github.io%2Fvoxtray-2563eb?style=flat-square)](https://lnreddy-labs.github.io/voxtray/)
[![Releases](https://img.shields.io/github/v/release/lnreddy-labs/voxtray?style=flat-square&label=Release)](https://github.com/lnreddy-labs/voxtray/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-10b981?style=flat-square)](LICENSE)
[![Pure Rust](https://img.shields.io/badge/Rust-100%25%20Local%20TinyASR-f97316?style=flat-square)](https://github.com/dkaraush/tinyasr)

**VoxTray** is a lightweight, cross-platform **tray-only dual-channel audio recorder and real-time speech-to-text daemon** written in **pure Rust**. It captures both sides of any conversation or audio stream simultaneously — your **microphone (`Me`)** and **system/desktop loopback audio (`Remote`)** — transcribes everything **100% on-device** using [Telegram TinyASR](https://github.com/dkaraush/tinyasr) (Apache-2.0), archives every transcript in local **SQLite FTS5**, and exposes **REST, WebSocket, SSE, HMAC Webhook, and native MCP APIs** so any local tool, script, or client can control recordings and query transcripts programmatically.

> **Website & Prebuilt Downloads:** [https://lnreddy-labs.github.io/voxtray/](https://lnreddy-labs.github.io/voxtray/)

![VoxTray Built-In Local Viewer](docs/assets/viewer-preview.png)

---

## Core Capabilities

- **100% Local & Air-Gap Ready**: Zero cloud speech APIs, zero API keys, zero audio uploads, zero subscriptions. After a one-time ~32–38 MB offline language pack download, VoxTray operates completely offline.
- **Dual-Channel Audio Capture (`Me` + `Remote`)**: Records your local **microphone** and **system loopback audio** through two independent 16 kHz streaming pipelines so both sides of meetings, calls, interviews, or local recordings are cleanly separated, timestamped, and optionally archived to dedicated WAV tracks.
- **Tray-Only Native Binary + Built-in Local Viewer**: Runs quietly in the OS menu bar / system tray with zero persistent app windows and no macOS Dock icon (`ActivationPolicy::Accessory`). Click **Open Transcripts & Viewer** in the tray menu anytime (or visit `http://127.0.0.1:4829/`) to open the 100% offline embedded viewer for live streaming transcripts, instant FTS5 search, synced WAV playback (with Mic/Remote channel switching and click-to-seek timestamps), exports, and drag-and-drop offline WAV transcription.
- **Pure-Rust On-Device TinyASR Engine**: Powered by Apache-2.0 INT4 Zipformer/Zapformer packs (~32–38 MB each) with CPU SIMD kernels (NEON, AVX2, AVX-512), built-in **Silero VAD**, word punctuation, optional **hotword context biasing**, and 75 supported languages — no GPU, no CMake, and no C++ toolchain required.
- **Local SQLite + FTS5 Transcript Archive**: Every session and utterance is persisted locally with BM25 full-text search, speaker filtering (`me` / `remote`), recent time-window lookups, and exports in **JSON**, **Plain Text**, **Markdown**, and **SRT subtitles**.
- **Programmable Local APIs + Native MCP**:
  - **REST API** (`http://127.0.0.1:4829/api/v1/*`) for recording control, session CRUD, Range-seekable WAV audio streaming, WAV file transcription, search, and exports.
  - **WebSocket & SSE** (`/api/v1/stream/ws`, `/api/v1/stream/sse`) for live utterance and audio-level streaming.
  - **HMAC-SHA256 Webhooks** with retries and SQLite delivery audit logs.
  - **Native MCP Server** (`voxtray mcp` stdio & `POST /mcp` Streamable HTTP) exposing 14 tools, 5 resources, and 2 prompts.

---

## Architecture

```
 ┌────────────────────────┐       ┌───────────────────────────────┐
 │  Microphone ("Me")     │       │ System Loopback ("Remote")    │
 │  cpal (Win/macOS/Linux)│       │ WASAPI / parec / BlackHole    │
 └───────────┬────────────┘       └──────────────┬────────────────┘
             │ 16kHz Mono Stream                 │ 16kHz Mono Stream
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
  │ Local Viewer  │   │ REST + WS/SSE + │   │  Native MCP   │
  │ + WAV Player  │   │  HMAC Webhooks  │   │ stdio & /mcp  │
  └───────────────┘   └─────────────────┘   └───────────────┘
```

---

## Installation

### Option 1: Prebuilt Binaries (Recommended)

Download the latest native binary for **Windows (x64)**, **macOS (Apple Silicon / Intel)**, or **Linux (x64)** from the [VoxTray Downloads page](https://lnreddy-labs.github.io/voxtray/) or [GitHub Releases](https://github.com/lnreddy-labs/voxtray/releases/latest).

### Option 2: Build from Source (Pure Rust)

**Requirements:**
- **Windows 10/11**: Rust `>= 1.85`. System loopback capture works **out of the box** via WASAPI.
- **macOS**: Rust `>= 1.85`. For system loopback capture, install [BlackHole 2ch](https://existential.audio/blackhole/) (`brew install blackhole-2ch`) and select a **Multi-Output Device** in *Audio MIDI Setup*.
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

# Short language aliases resolve automatically:
voxtray model download hi     # hi-mr-ur (Hindi, Marathi, Urdu)
voxtray model download te     # ta-te-kn-ml (Tamil, Telugu, Kannada, Malayalam)
voxtray model download fr     # fr-de (French, German)
voxtray model list            # View all supported offline packs & install status
```

Once downloaded, **no internet connection is required** for recording, transcription, search, or API usage.

### 2. Launch VoxTray

```bash
# Start in system tray + local server & viewer on http://127.0.0.1:4829
voxtray

# Auto-start recording on launch with a specific language
voxtray run --auto-record --language en

# Run headless without a system tray (servers, SSH, or systemd)
voxtray run --headless

# List detected microphones & system loopback devices
voxtray devices

# Generate a starter config.toml
voxtray config init
```

### 3. System Tray Controls & Local Viewer
Click / right-click the VoxTray tray icon:
- **Status Indicator**: Slate mic (**Idle**), Crimson dot (**Recording**), Amber bars (**Paused**) — automatically synced with API/MCP state changes.
- **Open Transcripts & Viewer**: Opens the embedded 100% offline viewer (`http://127.0.0.1:4829/`) in your browser for live streaming transcripts, FTS5 search with highlighted snippets, synced WAV audio playback (`Mic` / `Loopback` track switcher + click-to-seek timestamps), inline rename/tags, exports, and offline WAV file upload.
- **Start / Stop Recording** & **Pause / Resume Recording**
- **Language (On-Device TinyASR)** submenu — switch active language (`en`, `hi`, `te`, `ta`, `kn`, `es`, `fr`, `de`) at runtime.
- **Quit VoxTray** — cleanly flushes any trailing speech buffers before exiting.

---

## Local Viewer & HTTP, WebSocket, SSE & Webhook API (`http://127.0.0.1:4829`)

| Category | Endpoints |
|---|---|
| **Embedded Local Viewer** | `GET /` (or `GET /ui`) — 100% offline recordings & transcripts UI (`Accept: application/json` returns API index) |
| **Health & Devices** | `GET /api/v1/health`, `GET /api/v1/status`, `GET /api/v1/devices` |
| **Recording Control** | `POST /api/v1/recording/{start,stop,pause,resume,toggle}` |
| **Sessions, Audio & Exports** | `GET /api/v1/sessions`, `GET /api/v1/sessions/current`, `GET/PATCH/DELETE /api/v1/sessions/{id}`, `GET /api/v1/sessions/{id}/transcript?format=json\|text\|markdown\|srt`, `GET /api/v1/sessions/{id}/audio?channel=primary\|remote` (HTTP `Range` seekable WAV) |
| **WAV File Transcription** | `POST /api/v1/sessions/{id}/transcribe` (raw WAV), `POST /api/v1/transcribe` (multipart WAV) |
| **Search & Recent Window** | `GET /api/v1/search?q=...&speaker=me\|remote`, `GET /api/v1/context/recent?minutes=15&format=json\|text` |
| **Real-Time Streams** | `ws://127.0.0.1:4829/api/v1/stream/ws`, `http://127.0.0.1:4829/api/v1/stream/sse` |
| **Push Webhooks** | `GET/POST /api/v1/webhooks`, `DELETE /api/v1/webhooks/{id}`, `POST /api/v1/webhooks/{id}/test`, `GET /api/v1/webhooks/deliveries` |
| **Config & Offline Packs** | `GET /api/v1/config`, `PATCH /api/v1/config/stt`, `GET /api/v1/models`, `POST /api/v1/models/download` |
| **MCP** | `POST /mcp` (Streamable HTTP JSON-RPC 2.0) |

> If `VOXTRAY_API_KEY` (or `server.auth_token` in `config.toml`) is set, include `Authorization: Bearer <token>` (or `?token=<token>` for WebSocket/SSE/audio playback; the local viewer prompts once and stores the token in `sessionStorage`). Webhooks include `X-VoxTray-Event` and optional `X-VoxTray-Signature-256: sha256=<hmac-hex>`.

---

## Native MCP Interface (Stdio & Streamable HTTP)

VoxTray embeds a native **Model Context Protocol (JSON-RPC 2.0)** server directly in the binary.

### Stdio Transport (`voxtray mcp`)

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

- **Default bridge mode (`["mcp"]`)**: connects to the running VoxTray tray daemon (`http://127.0.0.1:4829/mcp`).
- **Standalone mode (`["mcp", "--standalone"]`)**: opens local SQLite storage & TinyASR directly without the tray daemon running.

### Streamable HTTP Transport (`POST /mcp`)

```json
{
  "mcpServers": {
    "voxtray": {
      "url": "http://127.0.0.1:4829/mcp"
    }
  }
}
```

### Exposed MCP Tools (14)

| Tool | Purpose |
|---|---|
| `voxtray_status` | Live recording state, active devices, local TinyASR settings, archive stats |
| `voxtray_list_devices` | List detected microphones and system loopback devices |
| `voxtray_start_recording` | Start dual-channel recording (`title`, `tags`, `capture_mic`, `capture_system`, `language`, `save_audio`) |
| `voxtray_stop_recording` | Stop recording, flush VAD buffers, emit `session.ended` webhooks, return full transcript |
| `voxtray_pause_recording` | Pause active capture |
| `voxtray_resume_recording` | Resume paused capture |
| `voxtray_get_current_transcript` | Live dual-channel transcript of the active session (`text`, `markdown`, `srt`, `json`) |
| `voxtray_list_sessions` | List past/active sessions (filter by `status`, `tag`, `limit`) |
| `voxtray_get_transcript` | Full transcript for any session UUID (`text`, `markdown`, `srt`, `json`) |
| `voxtray_search_transcripts` | SQLite FTS5 + BM25 search across all transcripts (`query`, `speaker`, `session_id`, `limit`) |
| `voxtray_get_recent_context` | Formatted transcript of everything spoken in the last `N` minutes (default `15`) |
| `voxtray_transcribe_wav_file` | Transcribe any local `.wav` file on-device into the searchable archive |
| `voxtray_manage_webhooks` | List, register, delete, or test HMAC-signed push webhooks |
| `voxtray_configure_stt` | Hot-update local TinyASR `language`, `model_pack`, `hotwords`, and `beam` live |

**Resources**: `voxtray://status`, `voxtray://sessions/current`, `voxtray://context/recent`, `voxtray://sessions`, `voxtray://sessions/{session_id}`  
**Prompts**: `summarize_meeting` (`session_id` optional), `recent_recap` (`minutes` optional, default `15`)

---

## Configuration

Copy [`config.example.toml`](config.example.toml) or run `voxtray config init`:
- **Linux**: `~/.config/voxtray/config.toml`
- **macOS**: `~/Library/Application Support/io.voxtray.voxtray/config.toml`
- **Windows**: `%APPDATA%\voxtray\voxtray\config\config.toml`

Environment variable overrides: `VOXTRAY_HOST`, `VOXTRAY_PORT`, `VOXTRAY_API_KEY`, `VOXTRAY_DATA_DIR`, `VOXTRAY_LANGUAGE`, `VOXTRAY_TINYASR_PACK`, `VOXTRAY_TINYASR_HOTWORDS`.

---

## Companion Tools

VoxTray is part of a family of 100% local, pure-Rust tray-only daemons that run side-by-side on loopback:

| Daemon | Default Address | Capability |
|---|---|---|
| **VoxTray** | `http://127.0.0.1:4829` | Dual-channel audio capture (`Me` + `Remote`) & offline TinyASR transcription |
| **[FrameTray](https://lnreddy-labs.github.io/frametray/)** ([repo](https://github.com/lnreddy-labs/frametray)) | `http://127.0.0.1:4830` | Screen capture, FFmpeg recording/DVR, keyframe deduplication, contact sheets & MJPEG streaming |
| **[DeskTray](https://lnreddy-labs.github.io/desktray/)** ([repo](https://github.com/lnreddy-labs/desktray)) | `http://127.0.0.1:4831` | Windows UI Automation (`UIA3`) & raw Chrome DevTools Protocol (`CDP`) desktop actuation |

---

## Privacy & Credits

- **License**: Released under the [MIT License](LICENSE).
- **On-Device ASR**: Powered by [Telegram TinyASR](https://github.com/dkaraush/tinyasr) (Apache-2.0) and [Silero VAD](https://github.com/snakers4/silero-vad) (MIT).
- **Privacy**: VoxTray binds to `127.0.0.1` by default and never uploads audio or transcripts to any third-party cloud service.
