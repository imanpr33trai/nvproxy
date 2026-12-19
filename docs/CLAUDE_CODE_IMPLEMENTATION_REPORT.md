# Claude Code / Anthropic Adapter Implementation Report

This report documents the Anthropic Messages API compatibility layer added to
`nvproxy`, enabling Claude Code to use NVIDIA-backed models through the local
proxy. It distinguishes implemented, tested, and verified capabilities.

## Summary

`nvproxy` now supports two agent protocols on one server:

- **OpenAI Chat Completions** (`/v1/chat/completions`) — existing, unchanged.
- **Anthropic Messages** (`/v1/messages`) — new, for Claude Code.

Both share one Rust server, one NVIDIA client, one configuration system, one
credential store, one authentication system, one concurrency manager, one
metrics system, and one streaming infrastructure. No second pipeline was
introduced.

## 1. Implemented features

### Endpoints

| Endpoint | Status |
|---|---|
| `POST /v1/messages` | Implemented (streaming + non-streaming) |
| `GET /v1/models` (Anthropic format) | Implemented via `anthropic-version` header |
| `GET/HEAD /api/hello` | Implemented (connection warming, no upstream) |
| `POST /v1/messages/count_tokens` | Intentionally unavailable (well-formed not-found) |

### Request conversion (Anthropic → OpenAI)

Implemented in `src/adapters/anthropic/convert.rs`:

- Model resolution: Anthropic-facing id → friendly alias → existing model map →
  default. Unknown models rejected clearly (strict mode) or passed through.
- System prompts: string and content-block array forms; order preserved;
  mid-conversation system messages folded into system messages.
- Text messages: string and block-array forms; multiple text blocks.
- Images: base64 (`data:` URL) and URL sources; MIME and base64 validated;
  arbitrary URLs not fetched; unsupported formats rejected (not dropped).
- Tool definitions: `input_schema` → `parameters`; names/descriptions/schemas
  preserved (including nested).
- Tool choice: `auto`/`any`/`tool`(named)/`none` mapping;
  `disable_parallel_tool_use` → `parallel_tool_calls: false`.
- Tool results: `tool_use_id` → `tool_call_id`; text and structured content;
  `is_error` retained as a textual marker; ordering preserved.
- Assistant tool calls: `tool_use` blocks → OpenAI `tool_calls` with JSON-encoded
  arguments.
- Stop sequences, temperature, top_p, structured output (`output_config.format`
  → `response_format`).

### Response conversion (OpenAI → Anthropic)

- Anthropic `Message` object with generated `msg_nvproxy_*` id.
- Client-visible model alias echoed.
- Text → `text` blocks; tool calls → `tool_use` blocks (invalid argument JSON
  falls back to `{}`, never malformed).
- Usage: `prompt_tokens`→`input_tokens`, `completion_tokens`→`output_tokens`.
- Stop-reason mapping: `stop`→`end_turn`, `length`→`max_tokens`,
  `tool_calls`→`tool_use`, `content_filter`→`refusal`, unknown→`end_turn`.

### Streaming (SSE) translation

Implemented in `src/adapters/anthropic/stream.rs` and wired in
`src/routes/messages.rs`:

- Full Anthropic event sequence: `message_start` → content blocks
  (`content_block_start`/`content_block_delta`/`content_block_stop`) →
  `message_delta` → `message_stop`, with `ping` keep-alives.
- Incremental, bounded translator: buffers only the partial SSE line plus
  minimal per-tool-call metadata; never buffers the whole response.
- Handles split events, multiple events per chunk, LF/CRLF, comments, `[DONE]`,
  malformed JSON (skipped), and abrupt termination.
- Tool-call streaming: `input_json_delta` partial JSON; parallel tool calls get
  distinct block indexes; missing tool ids get generated valid ids.
- Lifecycle: the concurrency permit and request guard are held for the full
  stream lifetime (owned by `AnthropicStream`) and released on completion,
  upstream error, or client disconnect. On upstream failure an Anthropic `error`
  event is emitted instead of fabricating success.

### Authentication

- `Authorization: Bearer <key>` and `x-api-key: <key>` both accepted.
- Both present → must agree; conflicts rejected.
- Constant-time comparison.
- Local proxy key never forwarded to NVIDIA; upstream uses the stored NVIDIA
  credential.
- Auth failures on Anthropic routes return Anthropic-format errors.

### Model discovery

- Anthropic listing returned when `anthropic-version` header is present.
- Only models with a configured `anthropic_model_id` are listed (NVIDIA models
  are never misidentified as Claude models).
- Deterministic (sorted), respects `limit`, no secrets, no live NVIDIA call.
- OpenAI `/v1/models` behavior unchanged when the header is absent.

### Configuration integration

- Backward-compatible optional fields `anthropic_model_id` and
  `anthropic_display_name` added to the JSON model schema.
- Duplicate Anthropic ids rejected (schema validation + CLI).
- CLI: `model add`/`model set` accept `--anthropic-model-id` and
  `--anthropic-display-name`.
- Existing aliases, model_id behavior, permissions, atomic persistence, and
  secrets all preserved.

## 2. Conversion coverage

| Area | Coverage |
|---|---|
| Simple user message | ✅ |
| System prompt (string + blocks) | ✅ |
| Multiple system blocks | ✅ |
| Assistant history | ✅ |
| Content block arrays | ✅ |
| Tool definitions | ✅ |
| Tool choice (auto/any/tool/none) | ✅ |
| Tool results (+ is_error) | ✅ |
| Parallel tool calls | ✅ |
| Multi-turn tool conversations | ✅ |
| Images (base64/url) | ✅ |
| Model alias resolution | ✅ |
| Streaming text | ✅ |
| Streaming tool calls | ✅ |
| Usage / finish reasons | ✅ |
| Error conversion | ✅ |

## 3. Unsupported Anthropic features (documented policy)

- **Thinking**: accepted and ignored; no signatures fabricated. Use
  `CLAUDE_CODE_DISABLE_ADAPTIVE_THINKING=1` if required.
- **Prompt caching** (`cache_control`): text preserved, cache metadata dropped;
  no cache-savings promised.
- **Token counting**: unavailable (no upstream equivalent).
- **`top_k`**: not forwarded.
- **`context_management`**, **`safeguards`**: recognized, no fabricated
  equivalents.
- **Document content blocks**: rejected with a clear error.
- Only the **NVIDIA** provider implements the bridge.

## 4. Test totals

**232 tests pass, 0 failed** (was 170 before this work; +62 new).

New test coverage:

- **Unit** (`src/adapters/anthropic/convert.rs`): 21 tests — request/response
  conversion, tool calls, tool results, images, base64 validation, stop reasons,
  usage mapping.
- **Unit** (`src/adapters/anthropic/stream.rs`): 13 tests — event sequence,
  split events, multiple events per chunk, CRLF, `[DONE]`, malformed JSON, tool
  streaming, parallel tool calls, error finalization, idempotent finish, usage.
- **Unit** (`src/routes/models.rs`): Anthropic format selection, limit.
- **Integration** (`tests/anthropic.rs`): 23 tests — non-streaming, streaming,
  tool streaming, tool results, auth (bearer/x-api-key/conflict/invalid), model
  discovery, error format, key isolation, Claude Code fixtures, count_tokens,
  api/hello.
- **Integration** (`tests/cli.rs`): 2 new tests — Anthropic model id add and
  duplicate rejection.

### Regression

All pre-existing OpenAI tests remain green: chat_completion (8), streaming (5),
authentication (5), json_runtime (9), compatibility (4), concurrency (2),
errors (7), health (3), model_mapping (4), retry (3). No OpenAI regressions.

## 5. Build and lint results

```
cargo fmt --check                                          → pass
cargo check --all-targets --all-features                   → pass
cargo clippy --all-targets --all-features -- -D warnings   → pass
cargo test --all-targets                                   → 232 passed, 0 failed
cargo build --release                                      → pass
```

## 6. Real Claude Code testing

**Claude Code v2.1.353 is installed and was tested against nvproxy.**

Setup: nvproxy running with a mock NVIDIA upstream and an Anthropic-facing model
`nvproxy-anthropic-coding`; Claude Code configured with:

```bash
export ANTHROPIC_BASE_URL="http://127.0.0.1:4445"   # server root, no /v1
export ANTHROPIC_AUTH_TOKEN="local-proxy-key"
unset ANTHROPIC_API_KEY
export CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY=1
claude --print --model nvproxy-anthropic-coding "..."
```

Result: **Claude Code successfully completed conversations through nvproxy** to
the mock upstream (exit 0, correct response delivered). The proxy performed
authentication, model resolution, request conversion, and response conversion.

Claude Code emitted an informational note that the model id is not a recognized
Claude model and it assumed a 1m context window — this is expected, documented
gateway behavior (the model is NVIDIA-backed, not a genuine Claude model).

### What real-client testing verified

- Anthropic Messages request/response round-trip through the proxy.
- Bearer-token authentication via `ANTHROPIC_AUTH_TOKEN`.
- Model resolution from an Anthropic-facing id.
- The base-URL convention (server root, Claude Code appends `/v1/messages`).

### What was NOT verified with the real client

- Real tool-execution round-trips (Claude Code executing local Read/Bash/Write
  tools and returning results) — the mock upstream does not emit tool calls in
  a way that drives a full Claude Code tool loop. Tool-call *conversion* and
  *streaming* are verified via fixtures and mock tests, but a complete
  Claude-Code-executes-a-tool scenario was not run end-to-end.
- Streaming under real Claude Code with a generating upstream (the mock returns
  instantly).
- Multi-turn session continuity with real Claude Code.

These are documented as partially verified: the protocol translation is tested
against fixtures and mocks, and basic real-client connectivity is confirmed, but
the full agentic tool loop was not exercised against a live model.

## 7. Memory / architecture audit

- One shared Reqwest client (no second pool).
- Existing semaphore, request guard, and metrics reused.
- The streaming translator's state grows only with protocol metadata and bounded
  partial tool-argument buffers; it does not scale with response length.
- No unbounded channels or spawned tasks; no blocking I/O in handlers.
- Upstream work is cancelled when the client disconnects (the stream is dropped).

## 8. Known limitations

- Thinking parity, prompt caching, and token counting are not provided (see §3).
- Only NVIDIA implements the Anthropic bridge.
- The full Claude Code agentic tool loop was not run against a live model
  (see §6).
- Real NVIDIA model behavior (multimodal support, reasoning parameters) depends
  on the specific model.

## 9. Remaining work

- Drive a full Claude Code tool-execution scenario against a tool-emitting
  upstream (or live NVIDIA) to verify the complete agentic loop.
- Optional: a tokenizer-backed `count_tokens` implementation.
- Optional: an OS keyring backend for credential storage.