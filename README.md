# nvproxy

A lightweight, low-memory NVIDIA AI gateway written in Rust.

[![CI](https://github.com/imanpr33trai/nvproxy/actions/workflows/ci.yml/badge.svg)](https://github.com/imanpr33trai/nvproxy/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/imanpr33trai/nvproxy)](https://github.com/imanpr33trai/nvproxy/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
![Rust](https://img.shields.io/badge/rust-1.85%2B-orange.svg)

`nvproxy` is a local HTTP proxy that lets multiple AI coding agents use NVIDIA
models through a single local endpoint. Agents speak their own API protocol
(OpenAI Chat Completions today); `nvproxy` normalizes the request, injects the
NVIDIA credentials, forwards it upstream, and streams the response back — all
without buffering whole generations.

It exists so you do **not** have to teach every agent NVIDIA's API: point any
OpenAI-compatible agent at `http://127.0.0.1:3000/v1` and `nvproxy` handles
authentication, credential isolation, model routing, and streaming. It stays
lightweight because it is a single small binary with one shared HTTP client, no
database, no cache, and no background services — idle resident memory is around
7 MB. Your NVIDIA API key is read from the environment or a local,
owner-only-readable config file and is never forwarded to agents, logged, or
exposed in responses.

```text
OpenCode ───────┐
Codex ──────────┤
Hermes ─────────┤
Custom Agents ──┤
                ▼
        http://127.0.0.1:3000
                │
          NVPROXY SERVER
                │
       Request Authentication
                │
         Protocol Adapter
                │
         Request Normalizer
                │
         NVIDIA API Adapter
                │
         Streaming Forwarder
                │
                ▼
       NVIDIA Chat Completions
                │
                ▼
        Original AI Agent
```

## Features

- **OpenAI Chat Completions** proxy (`POST /v1/chat/completions`), streaming and
  non-streaming.
- **Anthropic Messages API** (`POST /v1/messages`) for Claude Code, including
  reasoning→thinking translation and tool calling.
- **Google Gemini GenerateContent API** (`/v1beta/models/...`) for Gemini
  clients and the Antigravity CLI (`agy`), including streaming and function
  calling.
- **OpenAI Responses API** (`POST /v1/responses`) for the OpenAI Codex CLI,
  including streaming, tool calling, and multi-turn tool execution. Configure
  with `nvproxy codex configure`.
- **Streaming-first**: chunks are forwarded as they arrive via Reqwest's byte
  stream + Axum's streaming body. No full-response buffering.
- **Model alias mapping** with an optional default model and strict mode.
- **Local API authentication** with constant-time comparison; the client's
  credential is never forwarded upstream.
- **NVIDIA credential isolation**: the upstream key is read from the environment
  and never exposed to clients, logs, or metrics.
- **Bounded concurrency** via a Tokio semaphore with an overload timeout.
- **Request body size limits**.
- **Safe header filtering** in both directions.
- **Centralized error handling** with OpenAI-compatible error bodies.
- **Lightweight metrics** at `GET /metrics` using atomic counters.
- **Graceful shutdown** on SIGTERM/SIGINT.
- **Low memory**: single shared HTTP client, no database, no cache, no broker.
- **Persistent JSON configuration**: providers and model aliases stored in
  `~/.config/nvproxy/config.json` (platform-specific), with atomic writes and
  owner-only permissions on Unix.
- **Management CLI**: `nvproxy init`, `provider`/`model`/`config` subcommands
  for interactive setup and ongoing management. Hidden input for API keys.
- **Cross-platform releases**: automated Linux and Windows binaries via GitHub
  Actions, with SHA-256 checksums.

## Prerequisites

- Rust 1.85+ (stable).
- A NVIDIA API key (for real upstream use; not required for tests).

## Quick start

Download a release binary (see [docs/RELEASES.md](docs/RELEASES.md)) or build
from source, then:

```bash
# Interactive setup: provider, API key (hidden input), and a model.
nvproxy init

# Start the proxy.
nvproxy

# Point agents at:
#   http://127.0.0.1:3000/v1
```

Manage configuration at any time:

```bash
nvproxy provider list
nvproxy model list
nvproxy model default coding
nvproxy config show
```

See [docs/CLI_REFERENCE.md](docs/CLI_REFERENCE.md) and
[docs/JSON_CONFIGURATION.md](docs/JSON_CONFIGURATION.md) for details.

## Installation

### Download a release

Pre-built binaries for Linux (x86_64, ARM64) and Windows (x86_64, ARM64) are
attached to GitHub Releases with SHA-256 checksums. See
[`docs/RELEASES.md`](docs/RELEASES.md) and
[`docs/CROSS_PLATFORM.md`](docs/CROSS_PLATFORM.md).

### Build from source

```bash
git clone <this-repo>
cd nvproxy
cargo build --release
```

The binary is at `target/release/nvproxy`.

## Configuration

`nvproxy` has two configuration layers:

1. **Persistent JSON configuration** (`~/.config/nvproxy/config.json`) — the
   source of truth for **providers** (base URL + API key) and the **model
   registry** (aliases). Managed with `nvproxy init`, `nvproxy provider`, and
   `nvproxy model`. See
   [`docs/JSON_CONFIGURATION.md`](docs/JSON_CONFIGURATION.md).
2. **TOML + environment** — server/runtime settings (bind address, concurrency,
   body limits, auth, retry, logging). See
   [`docs/CONFIGURATION.md`](docs/CONFIGURATION.md).

Precedence (highest wins): environment override → JSON config → TOML defaults →
built-in defaults.

Quick start:

```bash
# .env (never commit this)
NVIDIA_API_KEY=***
PROXY_API_KEY=local-dev-key

# config/config.toml
[server]
host = "127.0.0.1"
port = 3000

[provider.nvidia]
base_url = "https://integrate.api.nvidia.com/v1"
api_key_env = "NVIDIA_API_KEY"

[auth]
enabled = true
api_key_env = "PROXY_API_KEY"

[models]
default = "meta/llama-3.1-70b-instruct"

[models.aliases]
fast = "meta/llama-3.1-8b-instruct"
```

Run:

```bash
# Load .env and start with the default config location.
cargo run --release -- --config config/config.toml

# Or print the resolved config (without secrets) and exit:
cargo run --release -- --print-config
```

## Agent configuration examples

### OpenAI-compatible clients

Point an OpenAI-compatible agent at the proxy:

```env
OPENAI_BASE_URL=http://127.0.0.1:3000/v1
OPENAI_API_KEY=local-dev-key
```

### Claude Code (Anthropic Messages API)

Claude Code speaks the Anthropic Messages protocol. Note the **different base URL
convention**: Claude Code appends `/v1/messages` itself, so point it at the
server **root** (no `/v1`):

```bash
export ANTHROPIC_BASE_URL="http://127.0.0.1:3000"
export ANTHROPIC_AUTH_TOKEN="local-dev-key"     # the PROXY key, not the NVIDIA key
unset ANTHROPIC_API_KEY
export CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY=1
claude
```

PowerShell:

```powershell
$env:ANTHROPIC_BASE_URL = "http://127.0.0.1:3000"
$env:ANTHROPIC_AUTH_TOKEN = "local-dev-key"
$env:CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY = "1"
Remove-Item Env:ANTHROPIC_API_KEY -ErrorAction SilentlyContinue
claude
```

Select a configured Anthropic-facing model with `/model` inside Claude Code.

**Dynamic model discovery.** nvproxy fetches the live NVIDIA model list and
serves it through `GET /v1/models`. Map a discovered NVIDIA model to a Claude
model slot (Opus/Sonnet/Haiku/custom) and point Claude Code at it:

```bash
# Refresh the catalogue and see what NVIDIA offers:
nvproxy model sync

# Interactively map a discovered model to a Claude slot:
nvproxy model map-anthropic

# Write the gateway config (base URL, discovery, model override) into
# Claude Code's settings.json (backs up the existing file first):
nvproxy claude configure --base-url http://127.0.0.1:3000 \
  --override-model claude-sonnet-5-5 --to-alias nvproxy-claude-sonnet
```

Claude Code only retains discovered model ids containing `claude` or
`anthropic`; nvproxy's Anthropic listing enforces this so your mappings always
pass its filter. NVIDIA models are never mislabeled as genuine Claude models —
the display name identifies them as NVIDIA-backed.

**Reasoning models are supported.** NVIDIA reasoning models (which return
`reasoning_content`) have their reasoning translated into Anthropic `thinking`
blocks, so Claude Code sees the model's thinking before its answer. Control this
with `[anthropic] reasoning_mode` (`thinking_blocks` default, `text_fallback`,
or `omit_with_warning`) and per-model overrides in the JSON registry.

See [docs/ANTHROPIC_COMPATIBILITY_V2.md](docs/ANTHROPIC_COMPATIBILITY_V2.md) for
the reasoning/thinking translation, streaming state machine, and full feature
set, [docs/CLI_REFERENCE.md](docs/CLI_REFERENCE.md) for the full command set,
and [docs/ANTHROPIC_COMPATIBILITY.md](docs/ANTHROPIC_COMPATIBILITY.md) for
the baseline Messages API behavior.

The exact variable names depend on the agent; the key idea is that the agent's
base URL points at `nvproxy` and its API key is the **proxy** key (not the
NVIDIA key).

### Gemini clients & Antigravity CLI (Gemini GenerateContent API)

Gemini clients speak the native Gemini protocol. Point them at the server root
and authenticate with the **proxy** key:

```bash
export GEMINI_API_KEY="<your-nvproxy-proxy-key>"      # the proxy key, not the NVIDIA key
export GOOGLE_GEMINI_BASE_URL="http://127.0.0.1:3000"  # server root, no /v1beta
```

For the Antigravity CLI (`agy`), also set `"modelProvider": "gemini"` in
`~/.gemini/antigravity-cli/settings.json`:

```bash
nvproxy antigravity configure
```

This writes the settings file safely (backup + atomic write) and prints the
environment variables to export. Note: the Antigravity **desktop** app does not
support a custom Gemini endpoint — only the CLI does.

Generic Gemini API clients can call:

```bash
curl -sS "http://127.0.0.1:3000/v1beta/models/<model>:generateContent" \
  -H "x-goog-api-key: $GEMINI_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"contents":[{"role":"user","parts":[{"text":"What is 17*23?"}]}]}'
```

See [`docs/GEMINI_COMPATIBILITY.md`](docs/GEMINI_COMPATIBILITY.md) and
[`docs/ANTIGRAVITY_SETUP.md`](docs/ANTIGRAVITY_SETUP.md) for details.

### OpenAI Codex CLI (Responses API)

The Codex CLI speaks the OpenAI Responses protocol. Configure it with:

```bash
nvproxy codex configure --model "qwen/qwen4-35b-a3b"
```

This safely writes `~/.codex/config.toml` (backup + atomic write, preserving
unrelated settings) with a `[model_providers.nvproxy]` table using
`wire_api = "responses"` and a `base_url` that includes `/v1` (Codex appends
only `/responses`). Then set the **proxy** key (not the NVIDIA key):

```bash
export NVPROXY_API_KEY="<your-nvproxy-proxy-key>"
codex exec "say hello in one word"
```

Generic Responses clients can call:

```bash
curl -sS "http://127.0.0.1:3000/v1/responses" \
  -H "Authorization: Bearer $NVPROXY_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"model":"qwen/qwen4-35b-a3b","input":"What is 17*23?","stream":false}'
```

See [`docs/CODEX_COMPATIBILITY.md`](docs/CODEX_COMPATIBILITY.md) for details.

## API endpoints

| Method | Endpoint | Purpose |
|---|---|---|
| GET | `/health` | Liveness (no upstream call) |
| GET | `/ready` | Readiness and configuration validation |
| GET | `/v1/models` | Model listing (OpenAI or Anthropic format) |
| POST | `/v1/chat/completions` | OpenAI-compatible chat proxy |
| POST | `/v1/messages` | Anthropic Messages API (Claude Code) |
| POST | `/v1/messages/count_tokens` | Anthropic token counting (labeled estimate) |
| GET | `/v1beta/models` | Gemini model listing |
| GET | `/v1beta/models/{model}` | Gemini get-model |
| POST | `/v1beta/models/{model}:generateContent` | Gemini generation |
| POST | `/v1beta/models/{model}:streamGenerateContent` | Gemini streaming |
| POST | `/v1beta/models/{model}:countTokens` | Gemini token counting (labeled estimate) |
| POST | `/v1/responses` | OpenAI Responses API (Codex CLI) |
| GET/HEAD | `/api/hello` | Claude Code connection warming |
| GET | `/metrics` | Lightweight operational metrics |

See [`docs/API_COMPATIBILITY.md`](docs/API_COMPATIBILITY.md),
[`docs/ANTHROPIC_COMPATIBILITY.md`](docs/ANTHROPIC_COMPATIBILITY.md), and
[`docs/GEMINI_COMPATIBILITY.md`](docs/GEMINI_COMPATIBILITY.md) for supported
fields and limitations.

## Security considerations

- The proxy refuses to bind a non-loopback address without authentication
  unless `server.allow_insecure_bind = true` is set explicitly.
- Client credentials are validated with constant-time comparison and are never
  forwarded upstream.
- The NVIDIA API key is read from the environment and never appears in logs,
  metrics, health, or error responses.
- See [`docs/SECURITY.md`](docs/SECURITY.md) for the full security model.

## Troubleshooting

- **"NVIDIA provider is not configured"**: set `NVIDIA_API_KEY` in the
  environment (or the variable named by `provider.nvidia.api_key_env`). nvproxy
  reads `NVIDIA_API_KEY` automatically from the environment, so exporting it in
  your shell (or a `.env` file) is enough.
- **"authentication is enabled but ... not set"**: set `PROXY_API_KEY` (or the
  variable named by `auth.api_key_env`).
- **401 "Invalid or missing authentication credentials"**: the key your client
  sent does not match the effective proxy key. The `PROXY_API_KEY` environment
  variable **overrides** the key stored in `config.json`, so a stale env var is
  the usual culprit. Check which source is in effect (the value is never
  logged): `nvproxy --print-config | grep proxy_api_key_source`. Make the env
  var and `config.json` agree, or unset the stale one, then restart.
- **503 on chat requests**: the concurrency limit was reached; increase
  `server.max_concurrent_requests` or reduce load.
- **413 on chat requests**: the request body exceeded
  `server.max_request_body_bytes`.

## Downloads

Pre-built binaries are attached to [GitHub Releases](https://github.com/imanpr33trai/nvproxy/releases/latest)
with SHA-256 checksums:

| Platform | Artifact |
|---|---|
| Linux x86_64 | `nvproxy-linux-x86_64` |
| Linux ARM64 | `nvproxy-linux-aarch64` |
| Windows x86_64 | `nvproxy-windows-x86_64.exe` |
| Windows ARM64 | `nvproxy-windows-aarch64.exe` |

**Linux:**

```bash
chmod +x nvproxy-linux-x86_64
./nvproxy-linux-x86_64 --version
```

**Windows (PowerShell):**

```powershell
.\nvproxy-windows-x86_64.exe --version
```

Verify a download against `SHA256SUMS.txt`:

```bash
sha256sum -c SHA256SUMS.txt --ignore-missing
```

See [docs/RELEASES.md](docs/RELEASES.md) and
[docs/CROSS_PLATFORM.md](docs/CROSS_PLATFORM.md) for details.

## Documentation

- [Architecture](docs/ARCHITECTURE.md) — request lifecycle, streaming design.
- [Configuration](docs/CONFIGURATION.md) — TOML and environment options.
- [JSON Configuration](docs/JSON_CONFIGURATION.md) — persistent provider/model storage.
- [CLI Reference](docs/CLI_REFERENCE.md) — all management commands.
- [API Compatibility](docs/API_COMPATIBILITY.md) — supported protocols and fields.
- [Anthropic / Claude Code Compatibility](docs/ANTHROPIC_COMPATIBILITY.md) — Messages API, streaming, tool use.
- [Gemini Compatibility](docs/GEMINI_COMPATIBILITY.md) — GenerateContent API, streaming, tool use.
- [Antigravity CLI Setup](docs/ANTIGRAVITY_SETUP.md) — connecting `agy` to nvproxy.
- [Model Discovery & Tokens](docs/MODEL_DISCOVERY_AND_TOKENS.md) — dynamic NVIDIA discovery, Claude mapping, token counting.
- [Security](docs/SECURITY.md) — authentication and credential isolation.
- [Benchmarks](docs/BENCHMARKS.md) — measured memory and throughput.
- [Releases](docs/RELEASES.md) — versioning and release process.
- [Cross-Platform](docs/CROSS_PLATFORM.md) — platform support and builds.

## License

MIT. See [LICENSE](LICENSE).