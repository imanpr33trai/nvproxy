# OpenAI Responses API & Codex CLI Compatibility

nvproxy exposes a native OpenAI **Responses API** endpoint so the OpenAI Codex
CLI (and other Responses clients) can drive NVIDIA-backed models through the
gateway. This is an additional protocol adapter alongside the existing OpenAI
Chat Completions, Anthropic Messages, and Gemini GenerateContent APIs — all four
share one NVIDIA provider client, model catalogue, authentication, concurrency
control, metrics, and streaming lifecycle.

- **Endpoint:** `POST /v1/responses`
- **Tested client:** Codex CLI `0.177.4` (source tag `rust-v0.177.4`)
- **nvproxy version:** v0.1.4+ (this adapter)

## Quick start

```bash
# 1. Configure Codex to point at nvproxy (writes ~/.codex/config.toml safely).
nvproxy codex configure --model "qwen/qwen4-35b-a3b"

# 2. Set the LOCAL nvproxy proxy key (never the NVIDIA key) in your shell.
export NVPROXY_API_KEY="<your nvproxy proxy key>"

# 3. Run Codex.
codex exec "say hello in one word"
```

`nvproxy codex configure` writes a `[model_providers.nvproxy]` table with
`wire_api = "responses"`, a `base_url` that includes `/v1` (Codex appends only
`/responses`), and an `env_key` naming the proxy-key environment variable. It
backs up the existing file, merges safely (preserving unrelated settings and
other providers), writes atomically, and never stores a credential in the file.

## How it works

```
Codex CLI  --POST /v1/responses-->  nvproxy  --Chat Completions-->  NVIDIA
   ^                                   |                                |
   |                                   v                                v
   +---- Responses SSE events <--- translator <---- OpenAI SSE <--------+
```

The adapter is **stateless**: Codex replays the full conversation in `input` on
every turn and sends `store: false`, so nvproxy needs no conversation store and
does not implement `previous_response_id`. Tool-call correlation is carried
entirely by `call_id` in the replayed input.

### Request translation (Responses → Chat Completions)

| Responses | Chat Completions |
|---|---|
| `instructions` | leading `developer` message |
| `input` message items (developer/user/assistant) | `messages` with matching roles |
| `function_call` items | assistant message `tool_calls` |
| `function_call_output` items | `tool` messages keyed by `tool_call_id` |
| `function` tools | `tools[].function` |
| `tool_choice` (`auto`/`none`/`required`/named) | `tool_choice` |
| `max_output_tokens`, `temperature`, `top_p` | `max_tokens`, `temperature`, `top_p` |
| `text.format` (json_schema) | `response_format` |
| `reasoning` items | dropped (never fabricated) |
| non-function tools (`namespace`, hosted) | skipped (client/hosted-executed) |

### Response translation (Chat Completions → Responses)

The non-streaming response is a full `response` object with `id`, `object`,
`created_at`, `status`, `model` (the client-visible alias), `output` items
(`message` / `function_call`), and `usage`. Function-call `arguments` are a
valid JSON string. Finish reasons map: `stop`/`tool_calls` → `completed`,
`length` → `incomplete` (`max_output_tokens`), `content_filter` → `incomplete`
(`content_filter`).

### Streaming

The streaming translator emits the Responses SSE event sequence Codex consumes:

```
response.created → response.in_progress
  → response.output_item.added (message)
  → response.output_text.delta … → response.output_text.done
  → response.output_item.done (message)
  → [per tool call] response.output_item.added (function_call)
    → response.function_call_arguments.done → response.output_item.done
  → response.completed | response.incomplete | response.failed
```

Codex reconstructs tool calls from the complete `function_call` item in
`response.output_item.done`; argument deltas are emitted for spec compliance.
The terminal `response.completed` carries `response.id` and a complete integer
usage block when the upstream reported usage (Codex aborts on a missing id or
partial usage). The literal `[DONE]` is never forwarded.

## Authentication

- **Codex → nvproxy:** `Authorization: Bearer <local proxy key>` (from the
  provider's `env_key`). nvproxy's existing auth middleware accepts this.
- **nvproxy → NVIDIA:** the NVIDIA credential is injected upstream; the client's
  proxy key is never forwarded to NVIDIA, and the NVIDIA key is never exposed to
  the client.

## Usage & metrics

Actual token usage from upstream responses is recorded once per request into the
shared counters (`input_tokens`, `output_tokens`, `reasoning_tokens`,
`cached_input_tokens`). Responses-protocol counters (`responses_requests`,
`responses_streaming_requests`, `responses_failed_requests`,
`responses_tool_call_requests`) are exposed on `GET /metrics`. Reasoning tokens
are a breakdown of output, never added on top.

## Model catalog

Codex `0.177.4` does **not** require a model catalog: an unknown model slug is
routed via synthetic fallback metadata (a warning is logged, but generation
works). nvproxy resolves any configured alias or discovered NVIDIA id, so Codex
works without a catalog.

A custom Codex catalog (`model_catalog_json` / `model_catalog_url`) would only
improve *display* metadata (context window, reasoning levels). NVIDIA's
`/v1/models` response does not include those fields, and inventing them is not
allowed, so nvproxy deliberately does **not** serve a Codex catalog — the
fallback behavior is sufficient and keeps the implementation simpler. This is a
documented, intentional decision, not a gap.

## Unsupported features & limitations

| Feature | Status |
|---|---|
| Text generation (streaming + non-streaming) | Supported |
| Function calling + results, parallel calls | Supported |
| Multi-turn tool round-trip | Supported (verified with real Codex) |
| Structured output (`text.format` json_schema) | Mapped to `response_format` where the model supports it |
| `reasoning.effort` | Forwarded as a provider hint only; never claimed as honored |
| Reasoning summaries | Not surfaced as Codex `reasoning` items |
| **Encrypted reasoning replay** (`encrypted_content`) | **Not supported** — never fabricated |
| Image input (`input_image` data URL) | Mapped to OpenAI `image_url` where supported |
| File / audio / video input | **Not supported** — explicit error |
| `previous_response_id` / stored responses | **Not supported** (stateless) — explicit error |
| Hosted tools (web_search, file_search, computer_use, code_interpreter) | Skipped — never advertised |
| MCP tools | Not bridged (Codex executes MCP locally) |
| WebSocket / incremental transport | Not supported (HTTP SSE only) |

### Reasoning compatibility

OpenAI `encrypted_content` is an OpenAI-encrypted, model-specific blob. NVIDIA's
`reasoning_content` is plain text and is **not** interchangeable. nvproxy never
fabricates `encrypted_content` and never exposes raw internal chain-of-thought as
a signed reasoning item. Inbound `reasoning` items are dropped on request
(affects reasoning continuity only, not correctness). Exact reasoning parity is
not achievable through NVIDIA.

## Verified vs unverified

- **Verified (mock NVIDIA):** routing, auth, non-streaming + streaming shape,
  tool-call bridging, error handling, metrics — 11 integration tests + 41 unit
  tests.
- **Verified (real Codex 0.177.4, mock NVIDIA):** basic generation, streaming,
  and a full multi-turn **tool-execution** loop (Codex ran a local `exec` tool,
  received the result, and continued).
- **Verified (real Codex 0.177.4 + real NVIDIA):** a full live end-to-end run
  against `qwen/qwen4-35b-a3b` — basic generation (`17 × 23 = 391`,
  `12 × 12 = 144`), streaming with complete integer usage, real NVIDIA-generated
  function-call translation, a multi-step local tool-execution task with actual
  file side-effects, multi-turn continuation with tool-result replay, and
  error handling (invalid key → 401, unknown model → 404). No leaked permits or
  stuck tasks. See
  [docs/CODEX_LIVE_NVIDIA_VALIDATION_REPORT.md](CODEX_LIVE_NVIDIA_VALIDATION_REPORT.md).
- **Not tested live:** provider 429/timeout paths were not deliberately induced
  against the real provider (to avoid overloading it); these remain covered by
  the mock integration tests. Structured-output enforcement on specific NVIDIA
  models is also not individually verified.

## Troubleshooting

- **"Model metadata not found … fallback metadata"** — benign; Codex synthesizes
  fallback metadata for unknown slugs. Generation works.
- **"hosted/built-in tool type … not supported"** — should not occur; nvproxy
  skips non-function tools. If seen, the request contained an unexpected shape.
- **401** — the `env_key` environment variable is unset or wrong. It must hold
  the *local nvproxy proxy key*.
- **Stream closes before completion** — usually an upstream error or a base URL
  mismatch. Ensure `base_url` includes `/v1` (Codex appends only `/responses`).
- **`wire_api = "chat"`** — invalid in Codex 0.177.x; only `responses` works.
