# OpenAI Responses API & Codex Compatibility — Research Report

**Status:** Research only. No adapter implemented, no application code modified.
**Baseline audited:** `imanpr33trai/nvproxy` `main` @ `0d98f92` (released `v0.1.4`).
**Codex CLI studied:** `codex-cli 0.177.4` (installed locally), source tag `rust-v0.177.4`.
**Date:** 2026-12-20

Every recommendation is tagged with its evidence level:

- **[DOC]** confirmed by official OpenAI/Codex documentation
- **[SRC]** confirmed by Codex 0.177.4 source
- **[OBS]** observed in an actual captured Codex request (this research)
- **[INF]** inferred from the existing NVProxy architecture
- **[UNVERIFIED]** not yet verified; needs a live test before implementation

---

## 1. Executive summary

Adding native OpenAI Responses API compatibility to nvproxy is **feasible and well-supported by the existing architecture**, and would let the Codex CLI drive NVIDIA-backed models through the gateway.

The core facts that make this tractable:

1. **Codex streams by default and replays the whole conversation.** The captured request ( [`§3`](#3-codex-clientversion-findings) ) shows `stream: true`, `store: false`, no `previous_response_id`, and the full `input` array re-sent every turn. nvproxy therefore needs a **stateless** `/v1/responses` handler — no conversation store, no `previous_response_id` resolution. This matches the gateway-compatibility doc: "A stateless HTTP Responses path can use replayed input without requiring that continuation mechanism." **[DOC][SRC][OBS]**

2. **The Responses request is a superset of Chat Completions.** `input` items (developer/user/assistant messages, `function_call`, `function_call_output`, `reasoning`) map cleanly onto Chat Completions `messages` + `tools` + `tool_calls`. The existing NVIDIA Chat Completions client (`chat_completion` / `chat_completion_stream`) can be reused unchanged. **[SRC][INF]**

3. **Codex reconstructs tool calls from `response.output_item.done`, not from argument deltas.** The Codex SSE parser treats `response.function_call_arguments.delta/done` as ignorable and parses the complete `ResponseItem` from `output_item.done`. This means nvproxy's Responses stream translator must emit a **complete** function-call item in `output_item.done`; incremental `function_call_arguments.delta` events are nice-to-have but not required for Codex to function. This significantly simplifies the streaming translator versus the Anthropic/Gemini ones. **[SRC]**

4. **The main hard requirement is the streaming event envelope.** Codex requires a correct SSE sequence ending in `response.completed` carrying `response.id` and a `usage` object whose `input_tokens`/`output_tokens`/`total_tokens` are present (`codex-api/src/sse/responses.rs:109`). A model catalog is **not** a hard blocker — unknown slugs route via synthetic fallback metadata (§10) — but serving a Codex-format catalog later yields accurate context-window/reasoning-level display. The standard OpenAI `/v1/models` list is *not* a substitute for that catalog format. **[DOC][SRC]**

**Go/no-go: GO** for a phased implementation (§16). The model catalog is an **optimization for correct metadata, not a launch blocker** — Codex 0.177.4 routes any slug via synthetic fallback metadata, so a minimal `/v1/responses` bridge works immediately; serve a catalog later for accurate context-window/reasoning-level display (§10). The one genuine open risk is whether NVIDIA's `reasoning_content` can be faithfully represented as Codex `reasoning` items / `encrypted_content` — it cannot be made exact, and the report is explicit that fabricated encrypted reasoning must never be emitted (§9).

---

## 2. Official API findings (OpenAI Responses API)

Sources: `developers.openai.com/api/reference/resources/responses/methods/create`,
`.../streaming-events`, `.../guides/migrate-to-responses`,
`.../guides/streaming-responses`. **[DOC]**

### 2.1 Request schema (authoritative fields)

From `openai-python` `response_create_params.py` (generated from the OpenAPI spec):

| Field | Type | Notes |
|---|---|---|
| `model` | string | required |
| `input` | string \| array of input items | text, image, file, function_call, function_call_output, reasoning, etc. |
| `instructions` | string | system/developer message; **not carried over** with `previous_response_id` |
| `stream` | bool | SSE when true |
| `tools` | array | built-in, MCP, and function tools |
| `tool_choice` | string \| object | `auto`/`none`/`required`/named |
| `parallel_tool_calls` | bool | |
| `reasoning` | object | `{ effort, summary }` for reasoning models |
| `text` | object | `{ format: { type: text\|json_schema, ... }, verbosity }` |
| `max_output_tokens` | int | |
| `temperature`, `top_p`, `top_logprobs` | numeric | sampling |
| `store` | bool | default true; server-side retention |
| `include` | array | e.g. `reasoning.encrypted_content` |
| `previous_response_id` | string | server-side continuation (mutually exclusive with `conversation`) |
| `truncation` | `auto`\|`disabled` | |
| `metadata`, `service_tier`, `prompt_cache_key`, `prompt_cache_options`, `safety_identifier`, `user` | various | mostly OpenAI-platform concerns |
| `background`, `conversation`, `context_management`, `moderation`, `access_programs` | various | newer/enterprise features |

### 2.2 Input item types

`input` is an array of items. The ones relevant to a Chat-Completions bridge:

- `message` — `{ role: developer|system|user|assistant, content: [ { type: input_text\|input_image\|input_file, ... } ] }`
- `function_call` — `{ type, call_id, name, arguments (JSON string), status }`
- `function_call_output` — `{ type, call_id, output }`
- `reasoning` — `{ type, id, summary: [...], content: [...], encrypted_content }` (opaque; see §9)
- `item_reference` / `output message` replay of prior responses.

### 2.3 Response object (non-streaming)

`{ id, object: "response", created_at, status, model, output: [items], usage, error, incomplete_details, previous_response_id }`.

- `status`: `completed` | `failed` | `in_progress` | `cancelled` | `queued` | `incomplete`.
- `output` items mirror input item types (`message`, `function_call`, `reasoning`).
- `usage`: `{ input_tokens, output_tokens, total_tokens, input_tokens_details: { cached_tokens }, output_tokens_details: { reasoning_tokens } }`. **[DOC]**
- `incomplete_details.reason`: `max_output_tokens` | `content_filter` | ... **[DOC]**

### 2.4 Streaming events (authoritative list)

Emitted as SSE (`event: <type>` + `data: <json>`). Full set from the streaming-events reference: **[DOC]**

Lifecycle: `response.created`, `response.in_progress`, `response.completed`, `response.incomplete`, `response.failed`, `error`.
Item/content lifecycle: `response.output_item.added`, `response.output_item.done`, `response.content_part.added`, `response.content_part.done`.
Text: `response.output_text.delta`, `response.output_text.done`.
Function args: `response.function_call_arguments.delta`, `response.function_call_arguments.done`.
Custom tool: `response.custom_tool_call_input.delta`, `response.custom_tool_call_input.done`.
Reasoning: `response.reasoning_text.delta`, `response.reasoning_summary_text.delta`, `response.reasoning_summary_text.done`, `response.reasoning_summary_part.added/done`.

Most events carry `sequence_number`, `output_index`, `content_index`, `item_id`, and (for deltas) `delta`. Terminal events (`response.completed`/`incomplete`/`failed`) carry the full `response` object including `usage`.

---

## 3. Codex client/version findings

Studied from source `rust-v0.177.4` **and** an actual captured request ( [`§3.4`](#34-actual-captured-request) ).

### 3.1 Request construction (`codex-api/src/common.rs:408` `ResponsesApiRequest`) **[SRC]**

Always serialized (in order): `model`, `stream`, `input: Vec<ResponseItem>`, `tools`, `tool_choice`, `parallel_tool_calls`, `reasoning`, `store`, `include`. Conditional (skipped if none): `service_tier`, `stream_options`, `prompt_cache_key`, `prompt_cache_options`, `text`, `client_metadata`, `access_programs`, `request_country`.

There is **no `previous_response_id` and no `instructions` field in the HTTP `ResponsesApiRequest`** — those exist only on the WebSocket request (`ResponseCreateWsRequest`). Codex's HTTP path always replays the full `input`. **[SRC]**

### 3.2 Request assembly (`core/src/client.rs:1402-1420`) **[SRC]**

```rust
let request = ResponsesApiRequest {
    model: model_info.slug.clone(),
    input,
    tools,
    tool_choice: "auto".to_string(),
    parallel_tool_calls: prompt.parallel_tool_calls && !model_info.use_responses_lite,
    reasoning: Some(reasoning),
    store: false,
    stream: true,
    stream_options,
    include,
    ...
};
```

Codex hard-codes `store: false` and `stream: true`, and `tool_choice: "auto"`. **[SRC]**

### 3.3 SSE consumption (`codex-api/src/sse/responses.rs`) **[SRC]**

`process_responses_event` matches on `event.kind`:

| Event | Codex behavior |
|---|---|
| `response.output_text.delta` | → `ResponseEvent::OutputTextDelta(delta)` (streamed text) |
| `response.output_item.added` | parse `ResponseItem` → `OutputItemAdded` |
| `response.output_item.done` | parse `ResponseItem` → `OutputItemDone` — **this is how function calls are captured** |
| `response.created` | → `Created { response_id }` |
| `response.completed` / `response.incomplete` | parse usage; `incomplete`+`content_filter` → error |
| `response.failed` | → API error |
| `error` | → API error |
| `response.reasoning_summary_text.delta/done`, `response.reasoning_text.delta` | reasoning summary/content deltas |
| `response.function_call_arguments.delta/done`, `response.content_part.added/done`, `response.output_text.done`, `response.in_progress`, `response.metadata` | **explicitly ignored** (`trace!("unhandled")`) |

**Critical:** function calls are reconstructed from the complete `ResponseItem` in `response.output_item.done`. Codex does **not** require `response.function_call_arguments.delta` to build a tool call. A gateway that emits only `output_item.added` + `output_item.done` (with a complete `function_call` item) plus text deltas and `response.completed` is sufficient for Codex. **[SRC]**

### 3.4 Actual captured request **[OBS]**

Captured by pointing `codex exec` (0.177.4) at a local recording endpoint with a custom `wire_api = "responses"` provider. Request to `POST /v1/responses`:

```
headers:
  accept: text/event-stream
  content-type: application/json
  authorization: Bearer <REDACTED>
  user-agent: codex_exec/0.177.4 (...)

body keys: model, stream, input, tools, tool_choice, parallel_tool_calls,
           reasoning, store, include, prompt_cache_key, client_metadata

model: "test-model"
stream: true
store: false
tool_choice: "auto"
parallel_tool_calls: true
reasoning: { "summary": "auto" }
include: ["reasoning.encrypted_content"]

input: 4 items — [developer(message,input_text), developer(message,2×input_text),
                  user(message,input_text), user(message,input_text)]
tools: 7 — function exec_command, function write_stdin, namespace message_user,
           function view_image, function list_agent_models,
           namespace multi_agent_v1, namespace goals
```

Confirmed **[OBS]**: streaming on, full input replay (no `previous_response_id`), `Authorization: Bearer`, function tools in the `tools` array, `reasoning.encrypted_content` requested via `include`.

Note: the captured run had no tool calls in `input` (fresh conversation). A multi-turn tool conversation would add `function_call` (assistant) and `function_call_output` (user/developer) items to `input` — shape confirmed from source [`§3.5`](#35-responseitem-taxonomy-protocolsrcmodelsgsrs1147) **[SRC]**, not observed live. **[UNVERIFIED for the live tool round-trip]**

### 3.5 ResponseItem taxonomy (`protocol/src/models.rs:1147`) **[SRC]**

Relevant variants and their wire fields:

- `Message { role, content: Vec<ContentItem>, id?, phase?, encrypted_content? }`
- `Reasoning { id?, summary, content?, encrypted_content? }`
- `FunctionCall { name, arguments: String, call_id: String, id?, status?, encrypted_content? }` — **`arguments` is a JSON string, `call_id` is required.**
- `FunctionCallOutput { call_id?, name?, output: FunctionCallOutputPayload, id? }` — `output` is a plain string or structured content items.
- `CustomToolCall`, `LocalShellCall`, `ToolSearchCall`, `AgentMessage`, etc. (Codex-internal; nvproxy does not need to emit these).

### 3.6 Authentication & base URL **[DOC][SRC]**

> **Note (0.177.4):** `wire_api = "chat"` has been **removed** — the `WireApi` enum has a single `Responses` variant and `"chat"` is a hard deserialization error ("no longer supported"). A Codex gateway **must** speak Responses. `base_url` must already include the `/v1` prefix; Codex appends only `/responses` (`codex-api/src/lib.rs:22` `RESPONSES_PATH = "/responses"`).

- Auth: `Authorization: Bearer <token>` from the provider's `env_key` env var (confirmed **[OBS]**). Codex also supports `env_http_headers` for custom headers and gateway OAuth; the simple API-key path uses `env_key` → Bearer.
- Base URL: Codex sets `api.path = "/responses"` (`codex-api/src/endpoint/responses.rs:82`). With `base_url = "https://gw.example.com/v1"`, the request goes to `POST https://gw.example.com/v1/responses`. **Codex does NOT append `/v1` for you** — the base URL must already include the API path. **[DOC][SRC]**
- Provider config (`model-provider-info/src/lib.rs:153` `ModelProviderInfo`): `base_url`, `env_key`, `wire_api` (`WireApi::Responses`), `requires_openai_auth`, `http_headers`, `env_http_headers`, `query_params`, `model_catalog_url`, `request_max_retries`, `stream_max_retries`, `stream_idle_timeout_ms`, `supports_websockets`, etc.

### 3.7 Required endpoints **[DOC]**

The gateway-compatibility doc requires `POST /v1/responses`. Health and model-list endpoints are "optional operational aids." Codex does **not** require any endpoint beyond `/v1/responses` for the HTTP responses path, **but** custom model aliases require a catalog (§10). **[DOC]**

---

## 4. Existing NVProxy architecture audit

Confirmed in the `v0.1.4` tree (no assumptions). **[INF]**

| Concern | Location | Reuse for Responses |
|---|---|---|
| Router + middleware stack | `src/app.rs` (`build_router`) | Add `/v1/responses` route alongside existing ones |
| Chat route (template) | `src/routes/chat.rs` | Mirror `chat_completions` / `handle_non_stream` / `handle_stream` / `GuardedStream` |
| Gemini route (closest template) | `src/routes/gemini.rs` | Mirror `handle_stream` + `GeminiStream` wrapper + `resolve_gemini_model` |
| NVIDIA client | `src/providers/nvidia/client.rs` | **Reuse unchanged**: `chat_completion(body, headers)`, `chat_completion_stream(body, headers)`, `post_chat_request` (injects NVIDIA credential) |
| Adapter trait | `src/adapters/traits.rs` | `ProtocolAdapter::normalize` (sync, no network) — Responses normalizer fits |
| Existing placeholder | `src/adapters/openai/responses.rs` | Replace the "not implemented" stub |
| Stream translators | `src/adapters/anthropic/stream.rs`, `src/adapters/gemini/stream.rs` | Pattern: stateful `push(chunk) -> Vec<String>` + `finish(errored)`; mirror for Responses |
| Model catalog | `src/providers/nvidia/catalog.rs` | `ModelCatalog::get()` snapshot, `is_known_model` — reuse for alias/discovered resolution |
| Model resolution | `src/routes/gemini.rs:155` `resolve_gemini_model` | Template: alias → discovered (with slug reverse) → default → strict reject |
| Auth middleware | `src/middleware/auth.rs` | Already accepts Bearer + `x-api-key`; Codex sends Bearer — works as-is |
| Errors | `src/errors.rs` | Add Responses-format error mapping |
| Metrics | `src/state.rs` (`Metrics`) | Add a `protocol="responses"` counter set; reuse token counters |
| CLI config commands | `src/cli.rs`, `src/storage/` | Template for a future `codex configure` (§11) |

Key architectural constraints already satisfied by the codebase: one shared Reqwest client, one NVIDIA provider pipeline, bounded concurrency via semaphore + `GuardedStream` (permit held for stream lifetime), `RequestGuard` for metrics/cancellation, body-size limit middleware, and a TTL-cached single-flight model catalog. A Responses adapter slots in **without** a second client or catalog.

---

## 5. Request mapping matrix (Responses → Chat Completions)

Conversion target: the existing NVIDIA Chat Completions body. Each field classified. **[SRC][DOC][INF]**

### 5.1 Top-level

| Responses field | Chat Completions target | Classification |
|---|---|---|
| `model` | `model` (after alias/discovery resolution) | Direct (resolve first) |
| `input` | `messages` | Translate (see 5.2) |
| `instructions` | leading `system`/`developer` message | Translate. **Note:** Codex 0.177.4 does *not* send an `instructions` field — it puts base instructions as the **first `input` item** with `role: "developer"` (`core/src/client.rs:1315`). nvproxy should still accept a top-level `instructions` for spec-compliance and other clients. |
| `tools` | `tools` (function subset) | Translate (see 5.4); reject/ignore hosted tools |
| `tool_choice` | `tool_choice` | Translate (`auto`/`none`/`required`/named map directly) |
| `parallel_tool_calls` | `parallel_tool_calls` | Direct |
| `max_output_tokens` | `max_tokens` | Direct |
| `temperature` | `temperature` | Direct |
| `top_p` | `top_p` | Direct |
| `stream` | `stream` | Direct |
| `reasoning.effort` | provider reasoning param **only if NVIDIA supports it** | Translate-if-supported, else documented-ignore |
| `reasoning.summary` | no direct equivalent | Ignore (safe; reasoning summaries are OpenAI-specific) |
| `text.format` (json_schema) | `response_format` | Translate-if-supported (see 5.5) |
| `text.verbosity` | no direct equivalent | Ignore (safe) |
| `store` | — | Ignore (nvproxy is stateless; safe — Codex sends `store:false`) |
| `include` | — | Ignore except `reasoning.encrypted_content` (see §9) |
| `previous_response_id` | — | **Error if present** on HTTP path (nvproxy stateless) — Codex doesn't send it, but a client might |
| `metadata`, `service_tier`, `prompt_cache_key`, `prompt_cache_options`, `safety_identifier`, `user`, `truncation`, `background`, `conversation`, `context_management`, `moderation`, `access_programs` | — | Ignore (OpenAI-platform concerns; safe to drop) |

### 5.2 `input` → `messages`

| Input item | Chat Completions message |
|---|---|
| `message{role:developer/system}` | `{role:"system"/"developer", content}` |
| `message{role:user}` | `{role:"user", content}` |
| `message{role:assistant}` | `{role:"assistant", content}` |
| `function_call{name,arguments,call_id}` | assistant message with `tool_calls:[{id:call_id,type:"function",function:{name,arguments}}]` |
| `function_call_output{call_id,output}` | `{role:"tool", tool_call_id:call_id, content:output}` |
| `reasoning` | **drop on request** (see §9); never fabricate |
| content part `input_text` | text content |
| content part `input_image` (`image_url`/`file_id`) | OpenAI `image_url` content (data URL or passthrough URL) |
| content part `input_file`/audio/video | **unsupported** → explicit error or documented drop |

Ordering of `input` items is preserved into `messages` order. Multiple content parts concatenate per message.

### 5.3 `tools` (function subset)

Responses function tool: `{ type:"function", name, description, parameters, strict? }`.
Chat Completions tool: `{ type:"function", function:{ name, description, parameters } }`.
Direct wrap. `strict` honored only if NVIDIA accepts an equivalent (else documented-ignore).

### 5.4 Classification summary

- **Directly mappable:** model (post-resolution), tool_choice, parallel_tool_calls, max_output_tokens, temperature, top_p, stream, function tools.
- **Mappable with translation:** input→messages, instructions→system message, function_call/output→tool_calls/tool messages, input_image→image_url.
- **Ignored (demonstrably safe):** store, include, metadata, service_tier, prompt_cache_*, safety_identifier, user, truncation, reasoning.summary, text.verbosity, background, conversation, context_management, moderation, access_programs.
- **Unsupported → explicit error:** `previous_response_id` (on stateless HTTP path), `input_file`/audio/video content, hosted tools (web_search/file_search/computer_use/code_interpreter) when Codex expects them server-executed (see §12).
- **Translate-if-provider-supports:** `reasoning.effort`, `text.format` (json_schema → response_format).

---

## 6. Response mapping matrix (Chat Completions → Responses)

### 6.1 Non-streaming response object **[DOC][INF]**

```json
{
  "id": "resp_<generated>",
  "object": "response",
  "created_at": <unix seconds>,
  "status": "completed",
  "model": "<client-visible alias>",
  "output": [ <output items> ],
  "usage": {
    "input_tokens": <prompt_tokens>,
    "output_tokens": <completion_tokens>,
    "total_tokens": <total_tokens>,
    "input_tokens_details": { "cached_tokens": <cached or 0> },
    "output_tokens_details": { "reasoning_tokens": <reasoning or 0> }
  },
  "error": null,
  "incomplete_details": null
}
```

- `id`: generate a stable `resp_...` id (Codex uses it for telemetry; it does not require server-side retrievability because `store:false`).
- `status`: `completed`, or `incomplete` with `incomplete_details.reason = "max_output_tokens"` when the upstream finish reason is `length`; `failed` on upstream error.
- `model`: return the **client-visible** alias (not the internal NVIDIA id) to avoid leaking provider config.

### 6.2 Output items **[SRC][DOC]**

| Chat Completions | Responses output item |
|---|---|
| assistant text | `message{ role:"assistant", content:[{type:"output_text", text}] }` |
| assistant `tool_calls[i]` | `function_call{ call_id, name, arguments (JSON string), status:"completed" }` |
| refusal | `message` with refusal text (or `refusal` content part) |
| reasoning (NVIDIA `reasoning_content`) | **only as a documented thinking/summary representation** — see §9; never as `encrypted_content` |

Function-call `arguments` must be a **valid JSON string** (Codex parses it; source comment: "returns the function call arguments as a string that contains JSON"). Never emit malformed/partial JSON as a completed call.

### 6.3 Usage mapping **[DOC]**

`prompt_tokens → input_tokens`, `completion_tokens → output_tokens`, `total_tokens → total_tokens`. `prompt_tokens_details.cached_tokens → input_tokens_details.cached_tokens` (only when present). `completion_tokens_details.reasoning_tokens → output_tokens_details.reasoning_tokens` (only when present). **Never invent counts**; preserve exact-vs-estimate distinction (reuse nvproxy's existing usage extraction in `src/providers/nvidia/response.rs`).

**Codex's terminal-event parsing is strict** (`codex-api/src/sse/responses.rs:109-163`): on `response.completed` it requires `response.id` (a parse failure aborts the stream with `ApiError::Stream`) and, when `usage` is present, requires `input_tokens`, `output_tokens`, and `total_tokens` as integers. `input_tokens_details.cached_tokens`, `input_tokens_details.cache_write_tokens` (default 0), and `output_tokens_details.reasoning_tokens` are read when present. **Implication:** if nvproxy emits a `usage` object, it must include those three integer fields (and `response.id`); emitting a partial/missing-`id` terminal event breaks Codex. Either emit a complete usage block or omit `usage` entirely — never a partial one. **[SRC]**

---

## 7. Streaming event mapping (Chat Completions SSE → Responses SSE)

Codex consumes ( [`§3.3`](#33-sse-consumption-codex-apissrespoessrs) ): text deltas, `output_item.added/done`, `response.created`, and the terminal `response.completed/incomplete/failed`. The minimal **correct** sequence nvproxy must emit: **[SRC][DOC]**

```
event: response.created            data: {type, response:{id, status:"in_progress", model, output:[]}}
event: response.in_progress        data: {type, response:{id, status:"in_progress"}}
  (per text block)
event: response.output_item.added  data: {type, output_index, item:{id, type:"message", role:"assistant", content:[]}}
event: response.content_part.added data: {type, item_id, output_index, content_index:0, part:{type:"output_text", text:""}}
event: response.output_text.delta  data: {type, item_id, output_index, content_index:0, delta:"..."}   (repeat)
event: response.output_text.done   data: {type, item_id, output_index, content_index:0, text:"full"}
event: response.content_part.done  data: {type, item_id, output_index, content_index:0, part:{type:"output_text", text:"full"}}
event: response.output_item.done   data: {type, output_index, item:{id, type:"message", role:"assistant", content:[{type:"output_text", text:"full"}]}}
  (per tool call — emit a COMPLETE function_call item)
event: response.output_item.added  data: {type, output_index, item:{id, type:"function_call", call_id, name, arguments:""}}
event: response.function_call_arguments.delta  data: {type, item_id, delta:"{\"...\""}   (optional but recommended)
event: response.function_call_arguments.done   data: {type, item_id, arguments:"{...full...}"}
event: response.output_item.done   data: {type, output_index, item:{id, type:"function_call", call_id, name, arguments:"{...full...}", status:"completed"}}
event: response.completed          data: {type, response:{id, status:"completed", model, output:[...all items...], usage:{...}}}
```

### 7.1 Indexing & IDs

- `output_index`: increments per top-level output item (message, then each function_call).
- `content_index`: 0 for the single text content part of a message.
- `item_id`: stable per item (`msg_...`, `fc_...`); generated once, reused across that item's events.
- `sequence_number`: optional in the spec and **ignored by Codex's parser** — nvproxy may omit it for the MVP (documented), or emit a monotonic counter for spec-compliance.

### 7.2 Terminal & error semantics

- Exactly one terminal event: `response.completed` (success, with usage), `response.incomplete` (`reason: max_output_tokens`), or `response.failed`/`error` (upstream failure). **[DOC]**
- After streaming has begun, an upstream error must be surfaced as `response.failed`/`error`, **not** a fake `response.completed`. nvproxy already distinguishes pre-commit (JSON error) vs post-commit (stream error) — reuse that.
- Never forward OpenAI `[DONE]` literally; translate it into the terminal Responses event.

### 7.3 Reuse assessment

The Anthropic and Gemini translators are **event-synthesizing** state machines (they build protocol-specific blocks). The Responses translator is conceptually similar but simpler because Codex only needs complete items in `output_item.done`. Recommended: a **new** `ResponsesStreamTranslator` mirroring the Gemini one's structure (`push(chunk) -> Vec<String>` + `finish(errored)`), reusing the shared SSE framing/buffering primitives (the `SseBuffer`/event-terminator helpers) but **not** sharing block-state logic, to avoid coupling protocol-specific state. The `GuardedStream`/`RequestGuard`/permit lifecycle is reused verbatim from the Gemini route. **[INF]**

---

## 8. Tool execution and continuation

The full Codex loop must work: Codex receives a `function_call`, executes its **local** tool, submits `function_call_output`, and receives a final answer. **[DOC]**

### 8.1 Request side (Codex → nvproxy)

- Tool calls arrive as `function_call` items in `input` (assistant role) on follow-up turns; results arrive as `function_call_output` items. Correlation is by **`call_id`** (required on `function_call`, optional-but-present on `function_call_output`). **[SRC]**
- nvproxy maps these to Chat Completions `tool_calls` (assistant) and `tool` messages (keyed by `tool_call_id = call_id`). NVIDIA preserves `tool_call_id`, so correlation survives the round trip. **[INF]**

### 8.2 Response side (nvproxy → Codex)

- nvproxy emits each tool call as a complete `function_call` output item with a stable `call_id`. Codex executes locally and replays the `function_call_output` next turn. **[SRC]**
- Parallel tool calls: emit multiple `function_call` items with distinct `call_id`s and increasing `output_index`. Codex supports parallel calls (`parallel_tool_calls:true` observed). **[OBS][SRC]**

### 8.3 Continuation model

nvproxy is **stateless**: every turn replays the full `input`. No `previous_response_id` storage is needed. This is explicitly endorsed by the gateway-compatibility doc for the HTTP path. **[DOC]** The `call_id` correlation is carried entirely in the replayed `input`, so nvproxy never needs server-side session state. **[INF]**

**Verification status:** the single-call shape is source-confirmed; the **live multi-turn tool round-trip through nvproxy is NOT yet tested** and must be proven in the implementation phase (§15). **[UNVERIFIED]**

---

## 9. Reasoning compatibility

This is the most sensitive area. The rules: **[DOC][SRC]**

- Codex sends `include: ["reasoning.encrypted_content"]` and `reasoning: {summary:"auto"}` (observed **[OBS]**), and replays `reasoning` items with `encrypted_content` on later turns (source-confirmed **[SRC]**).
- `encrypted_content` is an **OpenAI-encrypted, model-specific blob**. NVIDIA's `reasoning_content` is plain text and is **not** interchangeable.

**Hard rules for nvproxy:**

1. **Never fabricate `encrypted_content`.** Emitting a fake/empty encrypted blob would break Codex's reasoning replay and misrepresent provenance.
2. **Never expose private chain-of-thought** as if it were a signed OpenAI reasoning item.
3. NVIDIA `reasoning_content` may be surfaced **only** as a user-visible reasoning **summary** (a `reasoning` item with `summary`, or — per the existing Anthropic/Gemini precedent — a clearly-labeled thinking representation), and only when the configured policy permits. This mirrors nvproxy's existing `thinking_blocks` / `text_fallback` / `omit_with_warning` policy for Anthropic/Gemini.
4. On **request**, strip/ignore inbound `reasoning` items and `encrypted_content` when building the Chat Completions request (NVIDIA has no field for OpenAI encrypted reasoning). Dropping reasoning context is safe for correctness (it only affects reasoning continuity), and must be documented as a limitation.
5. `reasoning.effort` maps to a provider reasoning parameter **only if** the configured NVIDIA model supports it; otherwise documented-ignore (never silently honored).

**Compatibility verdict:** exact reasoning parity is **not achievable** through NVIDIA. nvproxy can offer (a) no reasoning items, or (b) best-effort reasoning summaries from `reasoning_content`. It cannot offer OpenAI-style encrypted reasoning replay. This must be stated plainly in the compatibility matrix and never oversold. **[DOC][SRC][INF]**

---

## 10. Model catalog requirements

**The standard OpenAI `/v1/models` response is NOT sufficient for Codex custom aliases** *when you want accurate metadata*. **[DOC]**

**Important nuance (0.177.4 source):** Codex does **not hard-require** a catalog to function. An unknown model slug still works — Codex synthesizes fallback `ModelInfo` (context window 272k, `supported_in_api: true`, local fallback instructions) and logs `warn!("Unknown model {slug} is used…")` (`codex-rs/models-manager/src/manager.rs:1362`, `model_info.rs:104`). So a minimal nvproxy integration can route *any* slug to an NVIDIA model **without** serving a catalog; the catalog is an **optimization for correct metadata** (context window, reasoning levels, picker display), not a launch blocker. For a **custom provider**, Codex makes **no `/v1/models` call at all** unless `model_catalog_url` is set or a gateway catalog is served at `{base_url}/models` (`model-provider/src/models_endpoint.rs:355`, `manager.rs:1055`). **[SRC]**

From the gateway docs: "A response that only lists model IDs is insufficient for custom aliases." Codex needs rich per-model metadata *for accurate client behavior*. Three options:

### Option A — recognized built-in slug
Use a model name Codex already recognizes (from `codex-rs/models-manager/models.json` for the matching `rust-v<version>` tag). Codex has bundled metadata. **Downside:** NVIDIA models are not OpenAI slugs; this only works if you alias an NVIDIA model *under* a recognized OpenAI name, which misrepresents the model. **Not recommended** except for quick experiments.

### Option B — remote catalog endpoint (`model_catalog_url`)
nvproxy serves a Codex-compatible catalog at a URL; Codex fetches it. The catalog schema is the `ModelInfo` struct (`protocol/src/openai_models.rs:425`). **[SRC]** Required fields (no `serde(default)`):

```
slug, display_name, supported_reasoning_levels[], shell_type, visibility,
supported_in_api, priority, support_verbosity, truncation_policy,
experimental_supported_tools[]
```

Useful optional fields: `description`, `default_reasoning_level`, `context_window`, `max_context_window`, `supported_in_api`, `upgrade: null` (for org aliases without migration), `supports_parallel_tool_calls` (via presets), `input_modalities`.

The catalog URL must use the **same scheme/host/port as `base_url`** when sending the gateway token. **[DOC]**

### Option C — local catalog file (`model_catalog_json`)
nvproxy (or the `codex configure` command) writes a local `models.json` with the entries above and points `model_catalog_json` at its absolute path. Simplest for initial integration; no extra endpoint. **[DOC][SRC]**

### Recommendation

**Start with Option C (local catalog) for the initial integration**, generated from nvproxy's existing model registry/aliases, then optionally add Option B (a `GET /codex/models.json` or similar served by nvproxy) once the mapping is proven. Do **not** rely on `/v1/models` alone. The catalog generation should reuse the existing `ModelCatalog` snapshot + configured aliases so the catalog stays in sync without a restart. **[INF][DOC]**

A minimal catalog entry nvproxy could emit:

```json
{
  "slug": "qwen/qwen4-35b-a3b",
  "display_name": "Qwen 4 35B A3B (NVIDIA)",
  "description": "NVIDIA-backed model served through nvproxy",
  "supported_reasoning_levels": [],
  "default_reasoning_level": null,
  "shell_type": "shell_command",
  "visibility": "list",
  "supported_in_api": true,
  "priority": 100,
  "support_verbosity": false,
  "truncation_policy": { "mode": "tokens", "limit": 10000 },
  "experimental_supported_tools": [],
  "context_window": 131072,
  "upgrade": null
}
```

`slug` must equal the `model` value Codex sends, which nvproxy then resolves to the real NVIDIA id via the existing alias/discovery resolver. **[INF]**

---

## 11. Authentication and security

- **Client → nvproxy:** Codex sends `Authorization: Bearer <local proxy key>` (from `env_key`). nvproxy's existing auth middleware already accepts Bearer — **no auth changes needed**. The local proxy key is the credential; the NVIDIA key stays server-side. **[OBS][INF]**
- **nvproxy → NVIDIA:** existing `post_chat_request` injects the NVIDIA credential and strips the client's. Reused unchanged. **[INF]**
- **Secret hygiene:** never log the Bearer token, the `prompt_cache_key`, `client_metadata` (contains installation/turn ids), or the NVIDIA key. Never echo credentials in errors. Reuse existing redaction.
- **Catalog URL auth:** if serving a remote catalog, it must share scheme/host/port with `base_url` so the token applies; otherwise Codex may fetch it unauthenticated. Document this. **[DOC]**
- **Hosted tools:** never advertise web_search/file_search/computer_use/code_interpreter as available — NVIDIA does not provide them through Chat Completions. Reject or document (§12). **[DOC]**

---

## 12. Unsupported features and known limitations

| Feature | Status | Handling |
|---|---|---|
| Text generation | Supported | Full |
| Streaming | Supported | Full (event envelope above) |
| Function calling + results | Supported | Full (call_id correlation) |
| Parallel tool calls | Supported | Full |
| Structured output (`text.format` json_schema) | Partial | Map to `response_format` only if NVIDIA model supports; else documented-ignore |
| `reasoning.effort` | Partial | Provider param only if supported; else ignore |
| Reasoning summaries | Partial | Best-effort from `reasoning_content`; policy-gated |
| **Encrypted reasoning replay** (`encrypted_content`) | **Not supported** | Never fabricate; document |
| Image input | Partial | `input_image` data URL / passthrough URL → OpenAI image_url, where NVIDIA supports |
| File / audio / video input | **Not supported** | Explicit error or documented drop |
| `previous_response_id` / `conversation` / `store` | **Not supported** (stateless) | Error on `previous_response_id`; ignore `store`/`conversation` |
| Hosted tools (web_search, file_search, computer_use, code_interpreter) | **Not supported** | Reject with a clear error; never advertise |
| MCP tools | **Not supported** | Codex executes MCP locally; nvproxy only bridges function tools |
| `service_tier`, `metadata`, `prompt_cache_*`, `background`, `moderation`, `truncation` | Ignored | Safe to drop (OpenAI-platform concerns) |
| WebSocket / incremental transport | **Not supported** | HTTP SSE only (Codex HTTP path suffices) |

---

## 13. Recommended architecture

A dedicated adapter module mirroring the Gemini adapter (the closest existing template), integrated into the existing routes/providers/state. **[INF]**

```
src/adapters/responses/
├── mod.rs          // re-exports
├── types.rs        // Responses request/response/input-item structs (serde)
├── request.rs      // responses_request_to_chat(...) — pure conversion (§5)
├── response.rs     // chat_response_to_responses(...) — pure conversion (§6)
├── stream.rs       // ResponsesStreamTranslator: push(chunk)->Vec<String> + finish(errored) (§7)
├── models.rs       // Codex catalog entry generation from ModelCatalog + aliases (§10)
└── errors.rs       // Responses-format error mapping (§11)
```

Route handlers in `src/routes/responses.rs` (new), mirroring `src/routes/gemini.rs`:

- `POST /v1/responses` → `responses_handler`
  - authenticate (existing middleware), enforce body limit, acquire concurrency permit
  - `resolve_model` (alias → discovered → default → strict reject), reusing the Gemini resolver pattern
  - convert request (§5) → `NvidiaClient::chat_completion` / `chat_completion_stream`
  - non-stream: convert response (§6) → JSON
  - stream: pipe `response.bytes_stream()` through `ResponsesStreamTranslator` inside a `GuardedStream`-equivalent that owns the `RequestGuard` + permit (reuse the Gemini `Stream` wrapper verbatim)

**Boundaries:**
- Conversion functions are pure (no network, no global state) — unit-testable.
- The adapter reuses the **single** NVIDIA client and the **single** `ModelCatalog`; no second client/pipeline.
- Tool-call correlation flows entirely through `call_id` in the replayed `input` (stateless).
- Usage accounting reuses the existing NVIDIA usage extraction + `Metrics` (add a `protocol="responses"` label, bounded cardinality).
- Cancellation: the stream wrapper drops the guard/permit on client disconnect, recording cancellation — identical to Gemini/Anthropic.

**State:** stateless request handling (no conversation store). The only per-stream state is the translator's block/item/index counters and bounded partial-argument buffers.

---

## 14. Proposed API routes

| Method | Path | Purpose |
|---|---|---|
| `POST` | `/v1/responses` | Generate (streaming and non-streaming) |
| `GET` | `/v1/models` | Existing — optionally extend, but **not** a Codex catalog substitute |
| `GET` | `/codex/models.json` *(optional, later)* | Serve a Codex-compatible catalog (Option B, §10) |

No `/v1/responses/{id}` retrieval endpoint is needed (`store:false`, stateless).

---

## 15. Test and live-validation plan

### Protocol
- Non-streaming generation → valid `response` object, `status: completed`, usage present.
- Streaming → correct event order, terminal `response.completed` exactly once, usage in terminal event.
- Error/incomplete → `response.failed` / `response.incomplete{max_output_tokens}`; no fake success after stream start.

### Tool execution
- One function call → complete `function_call` item with valid `call_id` + JSON-string `arguments`.
- Multiple/parallel calls → distinct `call_id`s, ordered `output_index`.
- Tool result replay → `function_call_output` in `input` maps to a `tool` message with correct `tool_call_id`.
- Multi-round → model continues after tool result and returns a final answer.

### Conversation
- Multi-turn with replayed `input` (no `previous_response_id`).
- Assistant `function_call` history + user `function_call_output` ordering preserved.
- `reasoning` items stripped on request without breaking the conversation.

### Reliability
- Client disconnect mid-stream → guard/permit released, cancellation recorded.
- Upstream timeout / NVIDIA 429 / 400 / 5xx → mapped to Responses errors with correct status.
- Invalid local key → 401 (existing middleware). Unknown model → `UnknownModel`. Malformed request → 400. Large bounded input → body limit. Concurrent requests → no stream-state corruption.

### Regressions
- Existing OpenAI, Anthropic, Gemini endpoints, Antigravity config, model discovery, token usage/metrics all remain green.

### Real Codex validation (required before claiming compatibility)
Using the **installed `codex` 0.177.4** and a real NVIDIA-backed model in a disposable project dir:
1. `nvproxy codex configure` (future) or manual `config.toml` with `wire_api="responses"`, `base_url=http://127.0.0.1:<port>/v1`, `env_key`, and a catalog.
2. Basic streaming prompt → final answer.
3. A local file tool task (e.g. "create file X, read it back, report contents") → Codex emits `function_call`, nvproxy bridges it, Codex executes locally, replays `function_call_output`, nvproxy returns the final answer. **This is the success criterion.**
4. Multi-turn follow-up.
5. Error cases (bad key, unknown model).

A successful `curl` to `/v1/responses` is **not** sufficient; a model merely returning a `function_call` JSON is **not** sufficient. The live tool round-trip must pass. **[UNVERIFIED today]**

---

## 16. Phased implementation roadmap

1. **Phase R1 — Routing skeleton + model resolution.** Add the `/v1/responses` route and reuse the existing alias/discovery resolver so any configured slug routes to an NVIDIA model. Because Codex synthesizes fallback metadata for unknown slugs (§10), this alone lets Codex connect and generate — no catalog required to start. Verify Codex connects and completes a basic prompt. (Serving a Codex-format catalog — Option C local file, then Option B remote — is deferred to R7 as a metadata optimization.)
2. **Phase R2 — Request conversion.** `responses_request_to_chat` (§5) with unit tests; non-streaming generation end-to-end against a mock NVIDIA.
3. **Phase R3 — Streaming.** `ResponsesStreamTranslator` (§7) + stream wrapper; verify event order, terminal usage, disconnect cancellation.
4. **Phase R4 — Tool calling.** function_call/output mapping + correlation (§8); mock-NVIDIA multi-round tests.
5. **Phase R5 — `nvproxy codex configure`.** Safe `~/.codex/config.toml` merge (backup, atomic write, preserve unrelated keys, dry-run) mirroring the existing `claude`/`antigravity` configure commands (§11 of the task; not implemented here).
6. **Phase R6 — Live validation.** Real Codex 0.177.4 + real NVIDIA, including the tool round-trip (§15). Only then claim Codex compatibility.
7. **Phase R7 — Optional remote catalog** (`/codex/models.json`, Option B) and structured-output/reasoning-effort support where the provider allows.

Each phase keeps the existing adapters untouched and reuses the shared client/catalog/metrics.

---

## 17. Open questions and risks

1. **Reasoning replay fidelity** (high): OpenAI `encrypted_content` cannot be reproduced from NVIDIA. Decide product behavior — omit reasoning items entirely vs emit best-effort summaries. Must not fabricate. **[Open]**
2. **Model catalog ergonomics** (medium): which catalog option ships first, and how to keep `slug` ↔ NVIDIA-id resolution stable across catalog refreshes. Reuse the existing catalog; avoid a second source of truth. **[Open]**
3. **Structured output support** (medium): whether target NVIDIA models honor `response_format` json_schema; needs a live capability check. **[UNVERIFIED]**
4. **`reasoning.effort` passthrough** (low-medium): only forward if the NVIDIA model supports it; needs per-model knowledge. **[UNVERIFIED]**
5. **Codex version drift** (medium): findings are pinned to 0.177.4 / `rust-v0.177.4`. Newer Codex may change event consumption or catalog schema; re-verify against the installed version's matching tag before/while implementing. **[Open]**
6. **`client_metadata` / telemetry fields** (low): Codex sends `client_metadata` (turn/window ids). Decide whether to echo, ignore, or use for tracing — without logging secrets. **[Open]**
7. **Hosted-tool rejection UX** (low): exact error shape Codex surfaces best when a hosted tool is requested but unavailable. **[Open]**

---

## 18. Source references

**OpenAI Responses API (official docs)**
- Create: https://developers.openai.com/api/reference/resources/responses/methods/create
- Streaming events: https://developers.openai.com/api/reference/resources/responses/streaming-events
- Migrate to Responses: https://developers.openai.com/api/docs/guides/migrate-to-responses
- Streaming guide: https://developers.openai.com/api/docs/guides/streaming-responses
- Function calling: https://developers.openai.com/api/docs/guides/function-calling
- Request params (generated): https://github.com/openai/openai-python/blob/main/src/openai/types/responses/response_create_params.py

**Codex CLI (official docs + source, tag `rust-v0.177.4`)**
- Connect to a gateway: https://learn.chatgpt.com/docs/enterprise/connect-to-a-gateway
- Gateway compatibility: https://learn.chatgpt.com/docs/enterprise/gateway-compatibility
- Config reference / sample: https://developers.openai.com/codex/config-reference , https://developers.openai.com/codex/config-sample
- Source repo: https://github.com/openai/codex
  - `codex-rs/codex-api/src/common.rs` (`ResponsesApiRequest`)
  - `codex-rs/codex-api/src/sse/responses.rs` (SSE event consumption)
  - `codex-rs/codex-api/src/endpoint/responses.rs` (`/responses` path)
  - `codex-rs/core/src/client.rs` (request assembly: `store:false`, `stream:true`)
  - `codex-rs/protocol/src/models.rs` (`ResponseItem` taxonomy)
  - `codex-rs/protocol/src/openai_models.rs` (`ModelInfo` catalog schema)
  - `codex-rs/model-provider-info/src/lib.rs` (`ModelProviderInfo`)
  - `codex-rs/models-manager/models.json` (built-in catalog)

**NVProxy (this repo, `v0.1.4`)**
- `src/app.rs`, `src/routes/chat.rs`, `src/routes/gemini.rs`, `src/routes/messages.rs`
- `src/adapters/traits.rs`, `src/adapters/openai/responses.rs` (placeholder), `src/adapters/gemini/stream.rs`
- `src/providers/nvidia/client.rs`, `src/providers/nvidia/catalog.rs`, `src/providers/nvidia/response.rs`
- `src/state.rs` (Metrics), `src/errors.rs`, `src/middleware/auth.rs`, `src/cli.rs`, `src/storage/`

---

## Go/No-Go recommendation

**GO.** Implement in the phased order of §16, starting with the model catalog (the first hard dependency) and the stateless `/v1/responses` request path, then streaming, then tool calling, then `codex configure`, and finally **live Codex 0.177.4 validation including a real tool round-trip** before claiming compatibility.

Constraints to carry into implementation:
- Reuse the single NVIDIA client, single model catalog, auth, concurrency, metrics, and `GuardedStream` lifecycle — no second pipeline.
- Stay stateless (no `previous_response_id`/`store`); carry tool correlation via `call_id` in replayed input.
- Never fabricate `encrypted_content` or token counts; surface NVIDIA `reasoning_content` only as policy-gated summaries.
- Solve the model catalog first (local file → optional remote endpoint); `/v1/models` alone is insufficient for Codex custom aliases.
- Do not claim Codex compatibility until the live tool-execution loop passes with the real CLI.
