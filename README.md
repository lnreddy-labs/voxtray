# VoxTray

**Cross-platform, 100% pure-Rust tray-only dual-channel audio transcription daemon** powered by **Telegram's TinyASR** (Apache 2.0, ~32–38 MB offline INT4 packs, zero C++/CMake dependencies) with a native **MCP (Model Context Protocol) server** (both `stdio` and Streamable HTTP `/mcp`) plus REST, WebSocket, SSE, and HMAC-signed Webhook APIs — designed for proactive AI assistants like **Jarvis**.

- **Tray-only native binary** — Zero main windows, zero macOS Dock icon (`ActivationPolicy::Accessory`), programmatic status icons (Idle / Recording / Paused), and graceful `--headless` daemon mode.
- **Native Rust MCP server (no Python required)** — Connect Jarvis directly via **`voxtray mcp`** (stdio) or **`http://127.0.0.1:4829/mcp`** (Streamable HTTP JSON-RPC 2.0) with 14 tools, 5 live resources, and 2 built-in prompts.
- **Dual-channel speaker separation** — Simultaneously captures your **microphone (`me`)** and **system/desktop loopback audio (`remote`)** through independent adaptive VAD segmenters so both sides of meetings, calls, and recordings are accurately labeled.
- **Ultra-lightweight pure-Rust offline STT (`tinyasr`) + optional Cloud fallbacks** — Embeds Telegram's Apache-2.0 **TinyASR** (`dkaraush/tinyasr`) with Silero VAD, CPU SIMD kernels, hotword context biasing, and ~32–38 MB language packs across 75 languages (including English, Hindi, Telugu, Tamil, Kannada, Malayalam, Bengali, and more), plus hot-swappable **OpenAI**, **Deepgram**, and **Google Gemini** cloud providers.
- **Persistent SQLite + FTS5 archive** — Every session and utterance is indexed in SQLite FTS5 with BM25 full-text search, speaker filtering, and `json` / `text` / `markdown` / `srt` transcript exports.

---

## Quick Start

### 1. Build (Pure Rust — No CMake or C++ Required!)

**Prerequisites by OS:**
- **Windows 10/11**: Rust toolchain (`>= 1.85`). System loopback works **out of the box** via WASAPI.
- **macOS**: Rust toolchain (`>= 1.85`). For system audio loopback, install [BlackHole 2ch](https://existential.audio/blackhole/) (`brew install blackhole-2ch`) and route audio through a **Multi-Output Device** in *Audio MIDI Setup*.
- **Linux**: Rust toolchain (`>= 1.85`) + `libasound2-dev` + `libgtk-3-dev` + `libayatana-appindicator3-dev` + `libxdo-dev` (and `pulseaudio-utils` / `pipewire-pulse` for automatic `@DEFAULT_MONITOR@` capture).

```bash
cargo build --release
```

### 2. Download a TinyASR Offline Language Pack (~32 MB + 1.9 MB Silero VAD)

```bash
# English (+ Spanish, Italian, Portuguese) — ~32 MiB
./target/release/voxtray model download en

# Other packs (short aliases work automatically):
#   voxtray model download hi   -> hi-mr-ur (Hindi, Marathi, Urdu)
#   voxtray model download te   -> ta-te-kn-ml (Tamil, Telugu, Kannada, Malayalam)
#   voxtray model list          -> list all supported packs
```

### 3. Run the Tray App

```bash
# Tray-only mode + API & MCP server on http://127.0.0.1:4829
./target/release/voxtray

# Auto-start recording on launch
./target/release/voxtray run --auto-record

# Headless daemon mode (no GUI/tray required)
./target/release/voxtray run --headless

# List detected microphones & system loopback devices
./target/release/voxtray devices

# Generate a starter config.toml
./target/release/voxtray config init
```

---

## Connecting Jarvis via MCP (Model Context Protocol)

VoxTray speaks **native MCP JSON-RPC 2.0** directly from the single Rust binary — zero Python or Node.js wrappers needed.

### Option A: Stdio MCP (`voxtray mcp`) — Recommended for MCP Hosts

Add VoxTray to your Jarvis / MCP host config (`mcp_config.json`, Claude Desktop, Cursor, etc.):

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

By default, `voxtray mcp` bridges seamlessly to your running VoxTray tray daemon (`http://127.0.0.1:4829/mcp`), so Jarvis controls the live tray recording session in real time. Pass `["mcp", "--standalone"]` if you want stdio MCP to query the SQLite archive directly without the tray daemon running.

### Option B: Streamable HTTP MCP (`POST /mcp`)

If your Jarvis host supports HTTP MCP servers, point it straight at the running tray daemon:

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
| `voxtray_status` | Live recording state, active devices, STT provider, archive counts |
| `voxtray_list_devices` | List microphones and system loopback devices |
| `voxtray_start_recording` | Start dual-channel recording (`title`, `tags`, `capture_mic`, `capture_system`, `provider`, `language`, `save_audio`) |
| `voxtray_stop_recording` | Stop recording, flush VAD buffers, fire `session.ended` webhooks, return full transcript |
| `voxtray_pause_recording` | Pause active capture |
| `voxtray_resume_recording` | Resume paused capture |
| `voxtray_get_current_transcript` | Get live dual-channel transcript of the active recording (`text`, `markdown`, `srt`, `json`) |
| `voxtray_list_sessions` | List past/active sessions (filter by `status`, `tag`, `limit`) |
| `voxtray_get_transcript` | Fetch full transcript of any session UUID (`text`, `markdown`, `srt`, `json`) |
| `voxtray_search_transcripts` | SQLite FTS5 + BM25 full-text search across all transcripts (`query`, `speaker`, `session_id`, `limit`) |
| `voxtray_get_recent_context` | Prompt-ready transcript of everything spoken over the last `N` minutes (default `15`) |
| `voxtray_transcribe_wav_file` | Transcribe any local `.wav` file into the searchable archive |
| `voxtray_manage_webhooks` | List, create, delete, or test HMAC-signed push webhooks (`list`, `create`, `delete`, `test`) |
| `voxtray_set_provider` | Hot-swap active STT provider (`tinyasr`, `openai`, `deepgram`, `gemini`) |

### Exposed MCP Resources & Prompts
- **Resources**:
  - `voxtray://status` — Live JSON status
  - `voxtray://sessions/current` — Live transcript of active meeting
  - `voxtray://context/recent` — Last 15 minutes of dual-channel conversation
  - `voxtray://sessions` — Recent 25 sessions list
  - `voxtray://sessions/{session_id}` — Full transcript of a specific session
- **Prompts**:
  - `summarize_meeting` (`session_id` optional) — Meeting summary with Me vs Remote commitments & action items
  - `proactive_checkin` (`minutes` optional, default `15`) — Proactive Jarvis review of recent spoken context

---

## REST, WebSocket, SSE & Webhook API (`http://127.0.0.1:4829`)

- **MCP**: `POST /mcp`
- **Recording**: `POST /api/v1/recording/{start,stop,pause,resume,toggle}`
- **Sessions & Transcripts**: `GET /api/v1/sessions`, `GET /api/v1/sessions/current`, `GET /api/v1/sessions/{id}/transcript?format=json|text|markdown|srt`, `POST /api/v1/transcribe` (multipart WAV)
- **Memory & Search**: `GET /api/v1/search?q=...&speaker=me|remote`, `GET /api/v1/context/recent?minutes=15&format=json|text`
- **Real-time Streaming**: `ws://127.0.0.1:4829/api/v1/stream/ws`, `http://127.0.0.1:4829/api/v1/stream/sse`
- **Proactive Webhooks**: `GET/POST /api/v1/webhooks`, `DELETE /api/v1/webhooks/{id}`, `POST /api/v1/webhooks/{id}/test`, `GET /api/v1/webhooks/deliveries` (signed with `X-VoxTray-Signature-256: sha256=<hmac>`)
- **Providers & Models**: `GET /api/v1/config`, `PATCH /api/v1/config/provider`, `GET /api/v1/models`, `POST /api/v1/models/download`
