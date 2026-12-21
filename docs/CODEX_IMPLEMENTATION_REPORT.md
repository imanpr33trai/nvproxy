# OpenAI Responses API & Codex Integration — Implementation Report

**Branch:** `feat/openai-responses-codex`
**Baseline:** `main` @ `0d98f92` (released v0.1.4)
**Codex CLI studied/tested:** `codex-cli 0.177.4` (source tag `rust-v0.177.4`)
**Research spec:** `docs/CODEX_RESPONSES_COMPATIBILITY_RESEARCH.md`

## 1. Implemented architecture

A dedicated Responses adapter translates between the OpenAI Responses protocol
and the existing NVIDIA Chat Completions pipeline. It reuses the single shared
NVIDIA client, model catalogue, authentication, concurrency permit, request
guard, metrics, and streaming lifecycle — **no second client, catalog, or
pipeline was introduced**.

```
src/adapters/responses/
├── mod.rs       re-exports
├── types.rs     typed Responses request/input-item representations
├── request.rs   pure Responses → Chat Completions request translation
├── response.rs  pure Chat Completions → Responses response translation
├── stream.rs    stateful incremental Responses SSE translator
└── errors.rs    Responses-compatible error formatting

src/routes/responses.rs       POST /v1/responses handler + stream wrapper
src/storage/codex_settings.rs safe ~/.codex/config.toml merge
```

The route mirrors the Gemini route: body-limit → concurrency permit → parse →
model resolution → conversion → NVIDIA client → response/stream translation,
with the concurrency permit and `RequestGuard` held for the full stream
lifetime and released on completion or cancellation.

## 2. New and modified files

**New:**
- `src/adapters/responses/{mod,types,request,response,stream,errors}.rs`
- `src/routes/responses.rs`
- `src/storage/codex_settings.rs`
- `tests/responses.rs`
- `docs/CODEX_COMPATIBILITY.md`, `docs/CODEX_IMPLEMENTATION_REPORT.md`

**Modified:**
- `src/adapters/mod.rs`, `src/routes/mod.rs`, `src/app.rs` (route registration)
- `src/state.rs`, `src/routes/metrics.rs` (Responses protocol counters)
- `src/cli.rs` (`nvproxy codex configure`)
- `src/storage/mod.rs`
- `tests/common/mod.rs` (non-streaming tool-call mock mode)
- `README.md`, `docs/API_COMPATIBILITY.md`, `docs/CLI_REFERENCE.md`

## 3. Routes

| Method | Path | Behavior |
|---|---|---|
| POST | `/v1/responses` | Streaming and non-streaming generation |

Registered behind the existing auth middleware (Codex's `Authorization: Bearer`
is already accepted). Body-size limit and concurrency permit enforced. No
`/v1/responses/{id}` retrieval endpoint (stateless, `store:false`).

## 4. Request mapping

`instructions` → leading developer message; `input` items (developer/user/
assistant messages, `function_call`, `function_call_output`) → Chat Completions
`messages` with `tool_calls`/`tool` messages correlated by `call_id`/
`tool_call_id`; function tools → `tools[].function`; `tool_choice`,
`parallel_tool_calls`, `max_output_tokens`, `temperature`, `top_p`,
`text.format` (json_schema → `response_format`), and `reasoning.effort`
(forwarded as a provider hint) mapped. Reasoning items dropped. Non-function
tools (`namespace`, hosted) **skipped**, not rejected (see §11).
`previous_response_id` and unsupported input/content types → explicit error.

## 5. Response mapping

Non-streaming: full `response` object with `id`, `object:"response"`,
`created_at`, `status`, client-visible `model`, `output` items (`message`,
`function_call` with valid JSON-string `arguments`), and `usage`. Finish reasons:
`stop`/`tool_calls` → `completed`, `length` → `incomplete`/`max_output_tokens`,
`content_filter` → `incomplete`/`content_filter`.

## 6. Streaming event implementation

`ResponsesStreamTranslator` is a stateful incremental converter (bounded
per-event buffer + per-tool-call metadata; never buffers the whole response). It
emits: `response.created`, `response.in_progress`, `response.output_item.added`,
`response.output_text.delta`/`.done`, `response.content_part` lifecycle,
`response.function_call_arguments.done`, `response.output_item.done`, and exactly
one terminal `response.completed`/`incomplete`/`failed`. Monotonic
`sequence_number`; stable item ids; `[DONE]` never forwarded; malformed events
skipped; split events and CRLF handled.

## 7. Function-call lifecycle

Tool calls are buffered per OpenAI tool-index (never a single global buffer). A
complete `function_call` output item — with `call_id`, `name`, fully assembled
JSON `arguments`, and `status:"completed"` — is emitted in
`response.output_item.done`, which is how Codex reconstructs tool calls.
Arguments are validated as JSON before completion; parallel calls get distinct
indices and ids.

## 8. Usage handling

Actual upstream usage is recorded exactly once per request into the shared token
counters. The terminal streaming event carries a complete integer usage block
(`input_tokens`/`output_tokens`/`total_tokens`, plus `cached_tokens`/
`reasoning_tokens` breakdowns) only when the upstream reported usage — Codex
aborts on a missing id or partial usage, so usage is whole-or-omitted. Reasoning
tokens are a breakdown of output, never added.

## 9. Codex configuration

`nvproxy codex configure` safely merges `[model_providers.nvproxy]`
(`wire_api="responses"`, `base_url` with `/v1`, `env_key`) and the `model`/
`model_provider` selection keys into `~/.codex/config.toml` (or `$CODEX_HOME`).
It backs up, preserves unrelated settings/providers, writes atomically with
owner-only permissions, refuses malformed TOML, supports `--dry-run`, and never
writes a credential (the key is an environment variable).

## 10. Model catalog behavior

**Intentionally not served.** Codex 0.177.4 routes any slug via synthetic
fallback metadata, so generation works without a catalog. NVIDIA's `/v1/models`
lacks the context-window/reasoning-level metadata a Codex catalog requires, and
fabricating it is disallowed — so a custom catalog offers no material improvement.
This is a documented decision, not a gap (per the research recommendation).

## 11. Unsupported features

- Encrypted reasoning replay (`encrypted_content`) — never fabricated.
- Reasoning summaries as Codex `reasoning` items — not surfaced.
- `previous_response_id` / stored responses — explicit error (stateless).
- File/audio/video input — explicit error.
- Hosted tools (web_search, file_search, computer_use, code_interpreter) and
  Codex built-in `namespace` tools — **skipped** (client/hosted-executed), never
  advertised. This was a required fix: Codex's standard toolset includes
  built-in tools, and rejecting them broke Codex entirely.
- MCP tools — not bridged (Codex executes locally).
- WebSocket transport — not supported (HTTP SSE only).

## 12. Security and reliability

- No second NVIDIA client; shared pipeline reused.
- NVIDIA credential injected upstream; proxy key never forwarded to NVIDIA;
  NVIDIA key never exposed to clients. No credentials logged.
- Bounded event buffer (1 MiB) and per-tool-call argument buffers.
- Concurrency permit + `RequestGuard` held for the stream lifetime; released on
  completion, error, or client disconnect (cancellation recorded).
- Usage recorded once; no duplicate accounting.
- Malformed upstream events skipped, not fatal; errors after stream start emit
  `response.failed`, never a fake success.

## 13. Regression results

All existing tests pass. `cargo test --all-targets`:
- lib: **297 passed, 0 failed** (was 248 baseline; +41 Responses unit, +8 codex
  settings).
- integration: anthropic 32, chat 14, gemini 17, responses 11, and all others —
  **0 failed**.

`cargo fmt --check`, `cargo check --all-targets`,
`cargo clippy --all-targets -- -D warnings`, and `cargo build --release` all
pass. OpenAI/Anthropic/Gemini/Antigravity behavior unchanged.

## 14. Live Codex CLI version

`codex-cli 0.177.4` (installed locally), matching source tag `rust-v0.177.4`.

## 15. Real NVIDIA test results

A live end-to-end run against the **real** NVIDIA provider requires an NVIDIA
API key in the environment, which was not available during this implementation
session. The request/response/streaming/tool-bridging paths were verified
against a mock NVIDIA provider and against real Codex; the protocol is correct.
**Classified: BLOCKED for live-NVIDIA** (missing credential), not a failure.

> **Update (post-implementation):** the live-NVIDIA gap was subsequently closed.
> A real Codex CLI 0.177.4 session ran end-to-end against the real NVIDIA
> provider (`qwen/qwen4-35b-a3b`): basic generation, streaming, real
> function-call translation, multi-step local tool execution with actual file
> side-effects, and multi-turn continuation. See
> [docs/CODEX_LIVE_NVIDIA_VALIDATION_REPORT.md](CODEX_LIVE_NVIDIA_VALIDATION_REPORT.md).

## 16. Real tool execution results

**PASS — verified against actual Codex 0.177.4** (with a mock NVIDIA provider
returning a function call):

- Codex connected through nvproxy, received a `function_call`, **executed its
  local `exec` tool** (`/bin/bash -lc 'printf %s nvproxy-codex-works > hello.txt'`
  → succeeded in 0ms), replayed the tool result, and continued to a final answer.
- The file was created with the correct content.
- Metrics: `responses_requests: 2`, `responses_tool_call_requests: 1`, usage
  recorded once.

This satisfies the success criterion: a real Codex session executed a local
tool, received its result, and continued generating through nvproxy.

## 17. Multi-turn continuation results

**PASS.** The tool loop completed across multiple requests (initial call → tool
result → final answer), with `call_id` correlation carried entirely in the
replayed `input` (stateless). Basic streaming generation and a long response
also verified.

## 18. Remaining compatibility gaps

- Live multi-turn tool execution against the **real** NVIDIA provider (needs
  credentials).
- Structured-output enforcement on specific NVIDIA models (unverified).
- `reasoning.effort` honored by NVIDIA (forwarded as a hint only).
- Exact reasoning parity (not achievable through NVIDIA; encrypted reasoning is
  never fabricated).

## 19. Branch and commit state

Branch `feat/openai-responses-codex` created from `main` @ `0d98f92`. Changes
are staged in the working tree; **not committed, not pushed, not merged, no tag
or release** (per the task constraints). The research document
`docs/CODEX_RESPONSES_COMPATIBILITY_RESEARCH.md` is preserved unchanged.

## Verification classification summary

| Category | Status |
|---|---|
| Unit tests (request/response/stream/errors/types) | PASS (41) |
| Codex settings unit tests | PASS (8) |
| Mock-NVIDIA integration tests | PASS (11) |
| Regression suite | PASS (297 lib + all integration) |
| fmt / clippy / check / release build | PASS |
| Real Codex basic + streaming | PASS |
| Real Codex tool execution + continuation | PASS |
| Live NVIDIA end-to-end | BLOCKED (no credential) |
| Structured output on NVIDIA | NOT TESTED |
