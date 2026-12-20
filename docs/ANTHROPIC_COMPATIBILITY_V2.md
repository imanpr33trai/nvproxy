# Anthropic Compatibility V2

This document describes nvproxy's Anthropic Messages API adapter as overhauled in
the `feat/anthropic-compatibility-v2` work: the reference-inspired translation
architecture, reasoning/thinking support, the streaming state machine, tool-call
handling, and the compatibility policy.

It supersedes the reasoning section of `ANTHROPIC_COMPATIBILITY.md` for the V2
behavior. See `ANTHROPIC_V2_AUDIT.md` for the reproduced problems and upstream
response shapes, and `ANTHROPIC_V2_FINAL_REPORT.md` for test and verification
results.

## 1. Translation architecture

The adapter is layered so each concern is independently testable, mirroring the
sound ideas in the reference project `anthropic-proxy-rs` (studied for design,
implemented independently):

- **Layer 0 — protocol types.** Anthropic request/message/content-block/response
  and OpenAI Chat Completions request/response/chunk shapes, represented as
  `serde_json::Value` with explicit helper functions. Unknown fields are
  preserved, never rejected.
- **Layer 1 — pure translation functions** (`src/adapters/anthropic/convert.rs`):
  `anthropic_request_to_openai`, `openai_response_to_anthropic_with_mode`,
  `extract_reasoning`, `map_stop_reason`, tool/tool-result/image converters. No
  HTTP, no global state, no logging side effects.
- **Layer 2A — request/response pipeline** (`src/routes/messages.rs`): resolves
  the model alias, applies the reasoning exposure policy, converts, and calls the
  shared NVIDIA client.
- **Layer 2B — streaming state machine** (`src/adapters/anthropic/stream.rs`):
  the `BlockState`-driven incremental SSE translator.
- **Layer 3 — HTTP integration:** the existing route, `GuardedStream`,
  `RequestGuard`, concurrency permit, and metrics lifecycle (unchanged).

The OpenAI Chat Completions path is untouched and serves as the regression
baseline.

## 2. Reasoning → thinking support

NVIDIA reasoning models (e.g. `thinkingmachines/inkling-2-mini`) return
`reasoning_content` (and sometimes `reasoning`) deltas that have no signed
equivalent in Anthropic's protocol. V2 translates them instead of discarding
them.

### 2.1 Field selection policy

`extract_reasoning` prefers `reasoning_content` when present and non-empty, else
falls back to `reasoning`. The two are **never concatenated** — doing so would
duplicate information without evidence the provider intends both to be exposed.

### 2.2 Exposure policy (`reasoning_mode`)

Configured globally via `[anthropic] reasoning_mode` and optionally per model via
`models.<alias>.anthropic.thinking_mode`:

| Mode | Behavior |
|---|---|
| `thinking_blocks` (default) | Reasoning is emitted as Anthropic `thinking` content blocks. Claude Code tolerates unsigned thinking blocks (it does not verify signatures). |
| `text_fallback` | Reasoning is emitted as ordinary `text` blocks (for clients that reject thinking blocks). |
| `omit_with_warning` | Reasoning is deliberately dropped; only the fact that it was present is recorded (never its content). |

The default is `thinking_blocks` because the client path (Claude Code) has been
verified to accept unsigned provider-derived thinking blocks.

### 2.3 Block ordering

Reasoning is emitted as a **leading** block, before answer text and tool-use
blocks, preserving upstream ordering:

- Non-streaming: `content: [thinking?, text?, tool_use*]`.
- Streaming: a `thinking` content block opens first, closes when text or a tool
  call begins, then the text/tool blocks proceed.

### 2.4 Reasoning-only completions

When a model exhausts its token budget during reasoning (observed live with a
tight `max_tokens`), the response is **not** an empty content array. The
reasoning is preserved as a thinking block with `stop_reason: max_tokens`. The
proxy never auto-adjusts `max_tokens`.

### 2.5 Signature limitations

NVIDIA `reasoning_content` is **not** a signed Anthropic thinking block. nvproxy
never fabricates a `signature` field, never claims extended-thinking parity, and
treats historical signed/redacted thinking blocks conservatively.

## 3. Streaming state machine

`AnthropicStreamTranslator` is driven by an explicit `BlockState`:

```rust
enum BlockState {
    Idle,
    Thinking { index: usize },
    Text { index: usize },
    ToolUse { index: usize, tool_index: usize, id: String, name: String },
}
```

Mandatory invariants (enforced and unit-tested):

1. A content block cannot be stopped twice.
2. An unopened block cannot be stopped.
3. A new block closes the previous block first.
4. Block indexes are monotonically increasing per message.
5. Text deltas go to text blocks; reasoning deltas to thinking blocks; tool
   argument deltas to the correct tool-use block.
6. A terminal message event cannot be emitted twice.
7. No content deltas follow `message_stop`.
8. State transitions are deterministic.

The SSE parser handles multiple events per transport chunk, events split across
chunks, LF and CRLF endings, multiple `data:` lines, comments, `[DONE]`,
malformed JSON, and abrupt termination. It never buffers the whole response —
only the partial event line and minimal per-tool metadata (bounded by a 1 MiB
event cap).

### Event sequence

```
message_start
  (content_block_start | content_block_delta* | content_block_stop)*
message_delta
message_stop
```

`ping` events are emitted for usage-only/keep-alive chunks to keep the downstream
connection alive (Claude Code aborts a stream after its idle timeout).

## 4. Tool-call handling

- Tool definitions, tool choice, tool_use blocks, and tool_result blocks convert
  in both directions (unchanged from V1, verified).
- Streaming tool calls track each OpenAI tool index independently, preserve
  stable ids, and forward partial argument JSON as `input_json_delta`.
- Parallel tool calls get distinct content blocks.
- A tool block is closed before a text/thinking block opens, and vice versa.
- Tool ids are never rewritten after a block opens; a unique id is generated only
  when genuinely missing.
- `is_error` on tool results is preserved in the result content.

nvproxy does **not** execute tools — Claude Code executes its own local tools;
the proxy only translates protocol representations.

## 5. Finish reasons and usage

| OpenAI | Anthropic |
|---|---|
| `stop` | `end_turn` |
| `tool_calls` / `function_call` | `tool_use` |
| `length` | `max_tokens` |
| `content_filter` | `refusal` |
| unknown | `end_turn` (never invented) |

Usage maps `prompt_tokens → input_tokens`, `completion_tokens → output_tokens`.
The final usage-only chunk (empty `choices`) is captured in both streaming and
non-streaming paths. Cache-read/cache-creation tokens are reported only when the
upstream provides semantically compatible values; they are never fabricated.

## 6. Per-model reasoning routing (optional)

The JSON registry supports optional per-model Anthropic routing:

```json
{
  "models": {
    "coding": {
      "provider": "nvidia",
      "model_id": "nvidia-coding-model",
      "anthropic_model_id": "nvproxy-anthropic-coding",
      "anthropic": {
        "enabled": true,
        "reasoning_enabled": true,
        "thinking_mode": "thinking_blocks",
        "reasoning_model": "nvidia-reasoning-model",
        "completion_model": "nvidia-coding-model"
      }
    }
  }
}
```

- `reasoning_model` / `completion_model` must reference configured, enabled
  models (validated at load time).
- Routing is explicit configuration only — nvproxy never infers reasoning
  capability from a model name.
- All fields are optional; existing configurations remain valid (backward
  compatible, schema_version unchanged).

The system distinguishes four independent concepts: (1) the client requested
thinking, (2) the provider model supports reasoning, (3) the provider response
contains reasoning fields, (4) the output policy permits reasoning blocks. For
NVIDIA models that emit reasoning automatically, the returned field is captured
and translated independently of the incoming thinking configuration, subject to
the exposure policy.

## 7. Compatibility matrix

| Feature | Policy |
|---|---|
| Text | Full support |
| Images | Supported where NVIDIA accepts the format |
| Tool calls | Full supported conversion |
| Tool results | Supported (`is_error` preserved) |
| Reasoning content | Configurable thinking translation (V2) |
| Signed thinking signatures | **Not synthesized** |
| Prompt caching | Not guaranteed (no NVIDIA equivalent) |
| Context management | Not guaranteed |
| Exact token counting | Not available without a tokenizer (`/v1/messages/count_tokens` returns not-found; Claude Code falls back to estimation) |
| Server-side tool safety review | Not provided |

## 8. Error handling

Anthropic-compatible errors with correct HTTP status and type
(`invalid_request_error`, `authentication_error`, `permission_error`,
`not_found_error`, `request_too_large`, `rate_limit_error`, `api_error`,
`overloaded_error`, `timeout_error`). Upstream errors are sanitized — no stack
traces, no credentials, no prompt/completion content in default logs. Reasoning
presence is logged as a boolean flag only.

## 9. Known limitations

- NVIDIA reasoning is surfaced as unsigned thinking blocks; it is not true
  Claude extended thinking and carries no signature.
- Prompt-cache savings, context management, exact token counts, and server-side
  safety review are not provided by the NVIDIA Chat Completions upstream.
- `max_tokens` is never adjusted to compensate for reasoning budget use.
- Reasoning exposure is governed by `reasoning_mode`; a client that cannot render
  thinking blocks should use `text_fallback`.
