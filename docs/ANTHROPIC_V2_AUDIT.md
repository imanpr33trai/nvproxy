# Anthropic Compatibility V2 — Audit

Date: 2026-12-20
Branch: `feat/anthropic-compatibility-v2`
Model under test: `thinkingmachines/inkling-2-mini` (live NVIDIA, reasoning model)

## 1. Scope

Audit of the existing Anthropic adapter against real NVIDIA model behavior, plus a
study of the reference project `m0n0x41d/anthropic-proxy-rs` for architectural
inspiration. This document records the reproduced problems, the observed upstream
response shapes, the reference findings, and the required changes. No code is
changed in this phase.

## 2. Existing behavior (verified against the checkout)

The Anthropic adapter lives in `src/adapters/anthropic/`:

| File | Role | Lines |
|---|---|---|
| `convert.rs` | Request → OpenAI body; OpenAI response → Anthropic message; `map_stop_reason`; error value | 1150 |
| `stream.rs` | Incremental OpenAI-SSE → Anthropic-SSE translator (`AnthropicStreamTranslator`) | 722 |
| `messages.rs` | Stale placeholder (`AnthropicMessagesAdapter`) — NOT the live handler | 27 |
| `mod.rs` | Module exports | 7 |

The **live** `/v1/messages` handler is `src/routes/messages.rs` (not `messages.rs`
in the adapter dir). It:

1. parses the body, enforces the body limit and concurrency permit;
2. resolves the Anthropic model id via `resolve_anthropic_model`
   (anthropic_aliases → aliases → passthrough);
3. converts with `anthropic_request_to_openai`;
4. sets `stream: true` on the outbound body when the client asked for streaming;
5. non-stream → `openai_response_to_anthropic`;
   stream → `AnthropicStreamTranslator` wrapped in `FinalizingStream`/`GuardedStream`.

### Confirmed gaps in the current implementation

1. **Reasoning is silently discarded on the Anthropic path.** Neither
   `openai_response_to_anthropic` (non-stream) nor `AnthropicStreamTranslator`
   (stream) reads `reasoning_content` / `reasoning`. Verified live: a reasoning
   model's response produced **0 thinking blocks** on `/v1/messages`.
2. **Reasoning-only completions return an empty content array.** When the model
   exhausts `max_tokens` during reasoning, the Anthropic response has
   `content: []` (or a single empty text block) and the reasoning is lost.
3. **The stream translator has no explicit block state machine.** It tracks an
   `open_text_block: Option<usize>` and a `BTreeMap<tool_index, ToolCallState>`,
   but there is no `BlockState` enum, no thinking-block lifecycle, and the
   invariants (no double-stop, close-before-open, monotonic index) are only
   implicitly maintained.
4. **Usage-only final chunks** (empty `choices`, only `usage`) are handled for
   `output_tokens` but there is no dedicated test coverage and no `input_tokens`
   capture in the stream path.
5. **No configuration for reasoning exposure.** There is no `reasoning_mode` and
   no per-model reasoning routing in the JSON registry.

## 3. Observed upstream shapes (live, sanitized)

Captured from `thinkingmachines/inkling-2-mini` via the OpenAI passthrough path.
Fixtures are stored under `/tmp/v2test/fx_*.txt` (not committed; no keys inside).

### 3.1 Streaming — reasoning followed by text (`fx_stream_reasoning_text.txt`)

```
data: {"id":"chatcmpl-…","choices":[{"index":0,"delta":{"reasoning_content":"The user asks: What is "}}],…}
data: {"id":"chatcmpl-…","choices":[{"index":0,"delta":{"content":"17"}}],…}
…
data: {"id":"chatcmpl-…","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],…}
data: {"id":"chatcmpl-…","choices":[],"usage":{"prompt_tokens":29,"completion_tokens":113,"total_tokens":142,"prompt_tokens_details":{"cached_tokens":0}},…}
data: [DONE]
```

- Reasoning arrives as `delta.reasoning_content` (string fragments).
- Answer text arrives as `delta.content`.
- The final chunk carries `finish_reason` and a **separate usage-only chunk**
  with `choices: []` (this is why the usage-only path must not be dropped).
- Observed fields: `reasoning_content` (not `reasoning`). Both must be supported.

### 3.2 Streaming — reasoning-only, budget exhausted (`fx_stream_reasoning_only.txt`)

- `max_tokens: 40` → all tokens consumed by `reasoning_content`,
  `finish_reason: "length"`, **zero** `delta.content` chunks.
- The Anthropic translation of this must NOT be an empty content array.

### 3.3 Non-streaming — reasoning + text (`fx_nonstream_reasoning.txt`)

```json
{"choices":[{"message":{"content":"391","reasoning_content":"The user asks: …","refusal":null,"role":"assistant"},"finish_reason":"stop",…}],"usage":{…}}
```

- `message.content` and `message.reasoning_content` are **siblings**.
- The Anthropic response must emit an ordered `[thinking, text]` block array.

### 3.4 Tool calls (from prior live tests)

- OpenAI path: `delta.tool_calls[i]` with `index`, `id`, `function.name`,
  `function.arguments` (partial JSON across chunks); `finish_reason: "tool_calls"`.
- Anthropic path already converts these to `tool_use` / `input_json_delta`.

## 4. Reference architecture findings (`anthropic-proxy-rs`)

Studied for design inspiration only (MIT-licensed; not copied). Relevant ideas:

- **Layered translation**: pure functions (Layer 1) composed by a pipeline
  (Layer 2A) and a streaming state machine (Layer 2B), separate from HTTP (L3).
- **`BlockState` enum** (`Idle | Thinking | Text | ToolUse`) with explicit
  transitions; every opened block is closed before another opens.
- **`emit_reasoning` / `emit_text` / `emit_tool_calls` / `emit_finish` /
  `close_current_block`** as discrete helpers.
- **Reasoning → thinking**: both `reasoning` and `reasoning_content` map to
  Anthropic `thinking` deltas; independent lifecycle from text/tools.
- **Extended-thinking routing**: select a different upstream model for reasoning
  vs. ordinary generation (adapted here as optional per-model config, not name
  heuristics).

nvproxy already has a sound foundation (shared Reqwest client, GuardedStream,
RequestGuard, bounded concurrency, persistent JSON registry). The V2 work keeps
that foundation and refactors the Anthropic translation around an explicit state
machine.

## 5. Required changes

1. **Reasoning support (highest priority).**
   - Non-stream: emit an ordered `[thinking, text]` block array from
     `reasoning_content`/`reasoning` + `content`.
   - Stream: add a `thinking` content-block lifecycle to the translator; both
     `reasoning` and `reasoning_content` become `thinking_delta`.
   - Reasoning-only completions: preserve reasoning as a thinking block with
     `stop_reason: max_tokens` instead of an empty array.
2. **Explicit `BlockState` state machine** in the stream translator with the
   mandatory invariants (no double-stop, close-before-open, monotonic index,
   text→text block, reasoning→thinking block, tool args→correct tool block).
3. **Reasoning exposure policy** (`reasoning_mode`): `thinking_blocks` (default
   when safe), `text_fallback`, `omit_with_warning`. Config-driven, documented.
4. **Per-model reasoning routing** (optional JSON fields): `reasoning_model`,
   `thinking_mode`, `reasoning_enabled`. Explicit config only — no model-name
   heuristics.
5. **Usage-only final chunk** handling + `input_tokens` capture in the stream.
6. **Tool-call hardening**: preserve partial argument fragments, stable ids,
   parallel tool indexes, multi-turn tool_result round-trip.
7. **Tests**: pure conversion units, state-machine transitions, streaming
   fixtures (reasoning / reasoning-only / text / tools), integration via mock
   NVIDIA, and OpenAI regression.

## 6. Compatibility limitations (to document, not fabricate)

- NVIDIA `reasoning_content` is **not** a signed Anthropic thinking block. No
  `signature` field is synthesized.
- Prompt caching, context management, exact token counting, and server-side tool
  safety review are **not** provided by the NVIDIA Chat Completions upstream.
- `max_tokens` is never auto-adjusted to compensate for reasoning budget use.

## 7. Reproduction summary

| Scenario | OpenAI path | Anthropic path (before) |
|---|---|---|
| Reasoning + text (stream) | ✅ reasoning_content passed through | ❌ reasoning dropped, 0 thinking blocks |
| Reasoning-only (stream, tight budget) | ✅ reasoning_content, finish=length | ❌ empty content array |
| Reasoning + text (non-stream) | ✅ both fields present | ❌ reasoning dropped |
| Tool call (stream) | ✅ tool_calls deltas | ✅ tool_use / input_json_delta |
| Usage-only final chunk | ✅ | ⚠️ partial (no dedicated test) |

The Anthropic path is the target of the V2 overhaul. The OpenAI path is preserved
unchanged and used as the regression baseline.
