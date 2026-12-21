## nvproxy 0.2.0 — OpenAI Responses API & Codex CLI support

nvproxy now speaks **four** inbound protocols, all sharing one NVIDIA client,
model catalogue, authentication, concurrency control, metrics, and streaming
lifecycle:

- **OpenAI Chat Completions** — `POST /v1/chat/completions`
- **OpenAI Responses** — `POST /v1/responses` (OpenAI Codex CLI)
- **Anthropic Messages** — `POST /v1/messages` (Claude Code)
- **Gemini GenerateContent** — `POST /v1beta/models/{model}:generateContent` and
  `:streamGenerateContent` (Gemini API clients and the Antigravity CLI)

### What's new in 0.2.0

**Native OpenAI Responses adapter**
- `POST /v1/responses` with non-streaming and SSE streaming.
- Full translation: instructions, developer/user/assistant messages, text and
  image content, function declarations, function calls, function-call outputs,
  tool choice, parallel tool calls, generation parameters, JSON output, finish
  reasons, and usage.
- Responses SSE streaming translated from NVIDIA OpenAI-style SSE, with a strict
  terminal event carrying a valid response id and complete integer usage when the
  upstream reported it.

**Codex CLI compatibility**
- Validated end-to-end against Codex CLI 0.177.4 with a real NVIDIA model:
  basic generation, streaming, real function-call translation, local tool
  execution, tool-result replay, and multi-turn continuation with actual
  file side-effects.
- Codex's built-in (non-function) tools are skipped rather than rejected, so
  standard Codex requests succeed.

**New command: `nvproxy codex configure`**
- Safely merges the nvproxy gateway into Codex's `config.toml`
  (`wire_api = "responses"`, `base_url` with the `/v1` prefix, `env_key`
  indirection).
- Never writes an API key into the config; backs up before modifying, writes
  atomically, preserves unrelated settings and providers, refuses malformed TOML,
  and supports `--dry-run`.

### Configure Codex

```toml
model_provider = "nvproxy"

[model_providers.nvproxy]
name = "NVProxy"
base_url = "http://127.0.0.1:3000/v1"   # must include /v1; Codex appends /responses
wire_api = "responses"
env_key = "NVPROXY_API_KEY"
```

Then set the **local nvproxy proxy key** (not your NVIDIA key) in the
environment:

```bash
export NVPROXY_API_KEY="<your local nvproxy proxy key>"
codex exec "say hello in one word"
```

nvproxy injects the real NVIDIA credential on egress; the NVIDIA key never
reaches Codex.

### Install / download

Download the binary for your platform from the GitHub releases page and verify
it against `SHA256SUMS.txt`:

```bash
sha256sum -c SHA256SUMS.txt
```

Assets: `nvproxy-linux-x86_64`, `nvproxy-linux-aarch64`,
`nvproxy-windows-x86_64.exe`, `nvproxy-windows-aarch64.exe`.

### Compatibility information

- **Stateless Responses**: stored responses and `previous_response_id`
  continuation are not supported; nvproxy replays the full conversation input
  each turn (which is what Codex does).
- **Hosted tools**: OpenAI-hosted tools (`web_search`, `file_search`, ...) and
  encrypted reasoning content are not provided. Reasoning items are dropped on
  request and never fabricated; NVIDIA reasoning is reported as a token
  breakdown only.
- **Model catalog**: a custom Codex model catalog is deferred — Codex
  synthesizes fallback metadata for unknown model slugs, which is sufficient for
  the tested integration. No NVIDIA capabilities are invented.

See [docs/CODEX_COMPATIBILITY.md](CODEX_COMPATIBILITY.md) for the full feature
set and limitations.
