# Anthropic Compatibility V2 — Final Report

Branch: `feat/anthropic-compatibility-v2`
Date: 2026-12-20
Model under test: `thinkingmachines/inkling-2-mini` (live NVIDIA, reasoning model)

## 1. Initial findings

The existing Anthropic adapter had basic protocol conversion, streaming, and
tool-call support, but real NVIDIA model behavior exposed compatibility gaps
(see `ANTHROPIC_V2_AUDIT.md`):

- **Reasoning was silently discarded.** Neither the non-streaming conversion nor
  the streaming translator read `reasoning_content` / `reasoning`. Verified live:
  a reasoning model's response produced **0 thinking blocks** on `/v1/messages`.
- **Reasoning-only completions returned an empty content array** when the token
  budget was exhausted during reasoning.
- **No explicit block state machine** in the stream translator.
- **No configuration** for reasoning exposure or per-model reasoning routing.
- The usage-only final chunk handling had no dedicated test coverage.

Observed upstream shape (live, `inkling-2-mini`): reasoning arrives as
`delta.reasoning_content` string fragments, answer text as `delta.content`, and a
separate usage-only chunk with `choices: []` precedes `[DONE]`.

## 2. Reference architecture analysis

Studied `m0n0x41d/anthropic-proxy-rs` (MIT) for design inspiration only; no code
copied. Adopted ideas:

- Layered translation: pure functions → pipeline → streaming state machine,
  separate from HTTP.
- An explicit `BlockState` enum (`Idle | Thinking | Text | ToolUse`) with
  close-before-open and monotonic-index invariants.
- Reasoning (`reasoning` and `reasoning_content`) → Anthropic thinking deltas
  with an independent lifecycle.
- Model-specific reasoning routing as explicit configuration.

nvproxy's existing foundation (shared Reqwest client, `GuardedStream`,
`RequestGuard`, bounded concurrency, persistent JSON registry) was retained.

## 3. Architecture adopted

```
src/adapters/anthropic/
├── convert.rs   Layer 1: pure translation (request/response/reasoning/tools)
├── stream.rs    Layer 2B: BlockState-driven streaming state machine
├── messages.rs  (stale placeholder, unchanged)
└── mod.rs
src/routes/messages.rs   Layer 2A: pipeline (model resolve + policy + convert)
src/config/              [anthropic] reasoning_mode + per-model routing
src/storage/json_config.rs  models.<alias>.anthropic routing schema
```

The OpenAI Chat Completions path is untouched (regression baseline).

## 4. Files changed

| File | Change |
|---|---|
| `src/config/mod.rs` | `AnthropicConfig`, `ReasoningMode`, `AnthropicModelRouting`, `Config.anthropic`, `ModelsConfig.anthropic_routing` |
| `src/config/loader.rs` | `[anthropic] reasoning_mode` TOML parsing |
| `src/config/merge.rs` | Populate `anthropic_routing`, resolve reasoning/completion model refs |
| `src/storage/json_config.rs` | `AnthropicRouting` schema + validation (reasoning/completion model refs) |
| `src/adapters/anthropic/convert.rs` | `extract_reasoning`, `openai_response_to_anthropic_with_mode`, reasoning→thinking blocks |
| `src/adapters/anthropic/stream.rs` | Rewritten: `BlockState` machine, reasoning/thinking lifecycle, usage-only capture |
| `src/routes/messages.rs` | Reasoning-mode resolution + plumbing to both handlers |
| `tests/common/mod.rs` | Mock reasoning streaming responses |
| `tests/anthropic.rs` | Reasoning integration tests |
| Docs + `config/config.example.json` | V2 compatibility, schema, example |

## 5. Reasoning support

- **Field selection:** prefer `reasoning_content`, fall back to `reasoning`;
  never concatenate (avoids duplication without evidence).
- **Non-streaming:** reasoning emitted as a leading `thinking` block before text
  and tool_use blocks.
- **Streaming:** reasoning deltas open/continue a `thinking` content block,
  closed when text or a tool call begins.
- **Reasoning-only:** preserved as a thinking block with `stop_reason:
  max_tokens`; never an empty array; `max_tokens` never auto-adjusted.
- **No fabricated signatures.** NVIDIA reasoning is not a signed Claude thinking
  block.

## 6. Thinking block lifecycle (state machine)

`BlockState { Idle, Thinking, Text, ToolUse }` enforces: no double-stop, no
stopping unopened blocks, close-before-open, monotonic indexes, correct delta
routing (text→text, reasoning→thinking, tool args→correct tool block), terminal
events once, no deltas after `message_stop`, deterministic transitions. All
invariants are unit-tested.

## 7. Model-specific routing

Optional per-model `anthropic` block in the JSON registry: `enabled`,
`reasoning_enabled`, `thinking_mode` (per-model override), `reasoning_model`,
`completion_model`. Reasoning/completion model references are validated to point
at configured, enabled models. Routing is explicit config only — no model-name
heuristics. Backward compatible (schema_version unchanged).

## 8. Tool-call improvements

Verified unchanged + hardened: distinct blocks for parallel tools, stable ids,
partial argument JSON as `input_json_delta`, tool block closed before text/thinking
and vice versa, `is_error` preserved. The proxy never executes tools.

## 9. Multi-turn conversation handling

Tool_result round-trip and multi-turn tool conversations were already covered and
re-verified by the existing integration suite (no regression).

## 10. Streaming improvements

- Explicit state machine (above).
- Usage-only final chunk captured (input + output tokens) in both paths.
- `ping` events for keep-alive/usage-only chunks (Claude Code idle-timeout safety).
- SSE parser: multiple events/chunk, split events, LF/CRLF, multiple `data:`
  lines, comments, `[DONE]`, malformed JSON, abrupt termination.
- Bounded buffers (1 MiB event cap); never buffers the whole response.

## 11. Usage mapping

`prompt_tokens → input_tokens`, `completion_tokens → output_tokens`. Missing
usage defaults to 0. Cache tokens reported only when semantically compatible;
never fabricated.

## 12. Finish reason mapping

`stop→end_turn`, `tool_calls/function_call→tool_use`, `length→max_tokens`,
`content_filter→refusal`, unknown→`end_turn` (never invented).

## 13. Error handling

Anthropic-compatible errors with correct status/type; sanitized (no stack traces,
credentials, or prompt/completion content). Reasoning presence logged as a boolean
only.

## 14. Configuration changes

- TOML: `[anthropic] reasoning_mode = "thinking_blocks" | "text_fallback" |
  "omit_with_warning"` (default `thinking_blocks`).
- JSON: `models.<alias>.anthropic { enabled, reasoning_enabled, thinking_mode,
  reasoning_model, completion_model }` (all optional).

## 15. Test totals

**258 tests pass, 0 fail** (clean environment):
- 165 lib unit tests (incl. 16 stream state-machine, 29 convert incl. reasoning).
- 93 integration tests (incl. 26 Anthropic, 3 new reasoning integration).
- Baseline preserved: the prior 232-test suite remains green; OpenAI adapter
  unchanged.

Note: the suite is sensitive to `NVIDIA_API_KEY`/`PROXY_API_KEY` being set in the
shell (the env-wins merge is intentional); run with a clean env or these are
expected. This is pre-existing behavior, not introduced by V2.

## 16. Regression results

- OpenAI non-streaming, streaming, tool calls, usage, errors, aliases, auth: all
  green (unchanged code path).
- Anthropic baseline (text, tools, discovery, errors, auth): all green.
- No OpenAI output changed by the reasoning work (verified by the OpenAI suite).

## 17. Live NVIDIA test results (`thinkingmachines/inkling-2-mini`)

| Scenario | Result |
|---|---|
| Streaming reasoning + text | ✅ thinking block (33 deltas) → text block (6 deltas), correct order |
| Streaming reasoning-only (tight budget) | ✅ thinking preserved, `stop_reason: max_tokens`, message_stop |
| Non-streaming reasoning | ✅ `[thinking, text("391")]`, `end_turn` |
| Tool call (non-streaming) | ✅ `[thinking, tool_use(get_weather {city:Tokyo})]`, `tool_use` |
| Tool call (streaming) | ✅ (verified in prior session + unit/integration) |

Classification: proxy transformation correct; the earlier "empty completion" was
upstream token-budget behavior (reasoning consuming the budget), now surfaced as
a thinking block instead of being discarded.

## 18. Real Claude Code agentic test results

Claude Code **v2.1.353** tested against nvproxy → live NVIDIA:

- **Basic conversation:** ✅ returned the expected response.
- **Tool execution (Read):** ✅ Claude Code used its own Read tool through the
  proxy to read `src/main.rs` and correctly reported its contents.
- **Multi-tool workflow:** ✅ Claude Code read two files and summarized them
  correctly (package name + println output).

Notes:
- Claude Code prints an informational `unrecognized_model` warning for gateway
  aliases and assumes a 1M context window; this is expected gateway behavior and
  does not block requests.
- A specific Anthropic-facing id (`nvproxy-anthropic-coding`) was rejected
  client-side by Claude Code v2.1.353 with "may not exist or you may not have
  access" **before any request reached the proxy** (verified with a request
  logger). This is a Claude Code client-side model-availability gate, not a
  proxy defect. Using an alias that resolves to the upstream model (e.g.
  `qwen/qwen4-35b-a3b`) works end-to-end. Model discovery (`/v1/models` with the
  `anthropic-version` header) correctly returns the Anthropic-facing listing.

## 19. Memory and performance

- One shared Reqwest client, one bounded concurrency manager, GuardedStream, and
  cancellation handling retained.
- Streaming state grows only with protocol metadata: current `BlockState`, block
  index, per-tool metadata, and a bounded partial-event buffer (1 MiB cap). It
  does **not** grow with response length.
- No full-response buffering; no unbounded channels or spawned tasks.

## 20. Known limitations

- NVIDIA reasoning is surfaced as **unsigned** thinking blocks; not true Claude
  extended thinking, no signature.
- Prompt-cache savings, context management, exact token counts, and server-side
  safety review are not provided by the NVIDIA Chat Completions upstream.
- `max_tokens` is never adjusted to compensate for reasoning budget use.
- Some Claude Code versions gate certain gateway model ids client-side; use an
  alias that resolves to the upstream model, or configure capabilities via
  Claude Code's `modelOverrides`.

## 21. Remaining work

- Optionally add a tokenizer-backed `/v1/messages/count_tokens` implementation.
- Optionally surface `reasoning` presence in `/metrics` (bounded label).
- CI matrix already covers Linux + Windows; no new platform dependency added.

## 22. Verification gates (run after the last source edit)

```
cargo fmt --check                                      ✅ clean
cargo check --all-targets --all-features               ✅ clean
cargo clippy --all-targets --all-features -- -D warnings  ✅ clean
cargo test --all-targets                               ✅ 258 passed, 0 failed
cargo build --release                                  ✅ builds
```

## Verification-level legend

- **Unit-tested:** reasoning conversion, state machine, finish/usage mapping,
  routing validation.
- **Mock integration-tested:** full HTTP flow for reasoning streaming and
  reasoning-only via the in-process mock NVIDIA provider.
- **Live NVIDIA-tested:** reasoning+text, reasoning-only, non-streaming reasoning,
  tool call against `thinkingmachines/inkling-2-mini`.
- **Real Claude Code-tested:** basic conversation, Read-tool execution,
  multi-tool workflow (v2.1.353).
- **Not verified:** signed-thinking parity (not provided by NVIDIA); exact token
  counting (no tokenizer).
