# Anthropic / Claude Code Compatibility

`nvproxy` exposes an Anthropic Messages API surface so Claude Code (and other
Anthropic-protocol clients) can use NVIDIA-backed models through the local
proxy. Claude Code speaks Anthropic; NVIDIA speaks OpenAI Chat Completions;
`nvproxy` translates between them.

This document describes what is supported, what is translated, and the known
limitations of the Anthropic-facing compatibility layer.

## Endpoints

| Method | Endpoint | Status | Notes |
|---|---|---|---|
| POST | `/v1/messages` | **Implemented** | Anthropic Messages API (streaming + non-streaming) |
| GET | `/v1/models` | **Implemented** | Anthropic model discovery via `anthropic-version` header |
| GET/HEAD | `/api/hello` | **Implemented** | Connection-warming; no upstream call |
| POST | `/v1/messages/count_tokens` | **Unavailable** | Returns a well-formed Anthropic not-found error |

The existing OpenAI endpoints (`/v1/chat/completions`, OpenAI `/v1/models`) are
unchanged. Both protocol surfaces share one server, one NVIDIA client, one
config system, one auth system, one concurrency manager, and one metrics system.

## Authentication

Claude Code gateway credentials are supported:

- `ANTHROPIC_AUTH_TOKEN` → sent as `Authorization: Bearer <key>`.
- `ANTHROPIC_API_KEY` → sent as `x-api-key: <key>`.

Both header forms are accepted. If both are present they must agree; conflicting
credentials are rejected. Comparison is constant-time. The local proxy key is
never forwarded to NVIDIA; the upstream request uses the stored NVIDIA provider
credential.

## Request conversion (Anthropic → OpenAI)

| Anthropic field | OpenAI equivalent | Notes |
|---|---|---|
| `model` | `model` | Resolved via Anthropic alias → upstream model id |
| `max_tokens` | `max_tokens` | Required |
| `messages` | `messages` | See content-block mapping below |
| `system` (string or blocks) | leading `system` message | Order preserved; blocks joined |
| `temperature`, `top_p` | same | Passed through |
| `stop_sequences` | `stop` | Array semantics preserved |
| `tools` | `tools` (function) | `input_schema` → `parameters` |
| `tool_choice` | `tool_choice` | `any`→`required`, `tool`→named function |
| `disable_parallel_tool_use` | `parallel_tool_calls: false` | Honored |
| `output_config.format` (json_schema/json_object) | `response_format` | Validated |
| `stream` | `stream` | Set by the route on the outbound body |

### Content blocks

| Anthropic block | OpenAI representation |
|---|---|
| `text` | text content / string |
| `image` (base64) | `image_url` with `data:` URL |
| `image` (url) | `image_url` (not fetched by the proxy) |
| `tool_use` | assistant `tool_calls` entry |
| `tool_result` | `tool` message with `tool_call_id` |
| `tool_result` with `is_error` | text prefixed `[tool error]` (no OpenAI error flag) |
| `thinking` / `redacted_thinking` | accepted and ignored on the outbound request |

Content-block order is preserved. Tool-use IDs are preserved across turns.

## Response conversion (OpenAI → Anthropic)

A non-streaming NVIDIA Chat Completions response becomes an Anthropic `Message`:

- `id` → `msg_nvproxy_<sanitized-upstream-id>`.
- `model` → the client-visible Anthropic model id.
- text content → `text` content block.
- `tool_calls` → `tool_use` content blocks (arguments parsed to JSON; invalid
  JSON falls back to `{}` rather than emitting malformed input).
- `usage.prompt_tokens` → `usage.input_tokens`;
  `usage.completion_tokens` → `usage.output_tokens`.

### Stop-reason mapping

| OpenAI `finish_reason` | Anthropic `stop_reason` |
|---|---|
| `stop` | `end_turn` |
| `length` | `max_tokens` |
| `tool_calls` / `function_call` | `tool_use` |
| `content_filter` | `refusal` |
| unknown | `end_turn` |

`stop_sequence` is returned as `null` unless a real stop sequence is known (the
proxy does not invent values).

## Streaming (SSE) translation

When `stream: true`, the proxy translates the upstream OpenAI SSE stream into
the Anthropic event sequence:

```text
message_start
  content_block_start (text)
  content_block_delta (text_delta)*
  content_block_stop
  [content_block_start (tool_use)
   content_block_delta (input_json_delta)*
   content_block_stop]*
message_delta (stop_reason, usage.output_tokens)
message_stop
```

Properties:

- The translator is incremental and bounded: it buffers only the partial SSE
  line needed to reassemble an event plus minimal per-tool-call metadata. It
  never buffers the whole response.
- Transport chunk boundaries are handled: multiple events per chunk, events
  split across chunks, LF and CRLF endings, comments, `[DONE]`, and malformed
  JSON (skipped, not fatal).
- Tool-call arguments are streamed as `input_json_delta` partial JSON. Parallel
  tool calls get distinct content-block indexes.
- The concurrency permit and request guard are held for the full stream
  lifetime and released on completion, upstream error, or client disconnect.
- On upstream failure the proxy emits an Anthropic `error` event rather than
  fabricating a successful terminal sequence.
- `ping` events are emitted for chunks that carry no content (keep-alive).

## Model discovery

Claude Code discovers models via `GET /v1/models?limit=1000` when
`CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY=1` is set. The proxy returns an
Anthropic-compatible listing when the request carries an `anthropic-version`
header:

```json
{
  "data": [
    {
      "id": "nvproxy-anthropic-coding",
      "display_name": "NVProxy Coding (NVIDIA)",
      "description": "Coding model"
    }
  ]
}
```

- Only models with a configured `anthropic_model_id` are listed, so NVIDIA
  models are never misidentified as Claude models.
- Claude Code retains only ids containing `claude` or `anthropic`
  (case-insensitive); configured Anthropic-facing ids should follow that.
- Output is deterministic (sorted by id), respects `limit`, contains no secrets,
  and requires no live NVIDIA request.

Without the `anthropic-version` header, `/v1/models` returns the existing
OpenAI-compatible listing.

## Token counting

`POST /v1/messages/count_tokens` is intentionally unavailable: NVIDIA Chat
Completions exposes no generic preflight token-count operation. The endpoint
returns a well-formed Anthropic `not_found_error` rather than a fabricated count.
Claude Code falls back to its local approximate context-usage calculation. The
adapter architecture is ready for a future tokenizer-specific implementation.

## Compatibility policy for advanced features

NVIDIA Chat Completions cannot reproduce every Anthropic capability. The proxy
follows an explicit policy rather than pretending parity:

- **Thinking** (`thinking: {type, budget_tokens}`): accepted and safely ignored
  on the outbound request. Thinking/redacted_thinking blocks in history are
  accepted and ignored. No thinking signatures are fabricated. Set
  `CLAUDE_CODE_DISABLE_ADAPTIVE_THINKING=1` if the client requires it.
- **Prompt caching** (`cache_control`): recognized; the text and content are
  preserved but the caching metadata is dropped (no OpenAI equivalent). The
  message block is never discarded. No cache-savings are promised.
- **`top_k`**: not forwarded (NVIDIA Chat Completions does not document a
  generic `top_k`).
- **Structured output** (`output_config.format`): translated to `response_format`
  where compatible; schemas are validated.
- **`context_management`**: recognized; no provider-side equivalent is invented.
  Claude Code's local compaction is unaffected.
- **`safeguards` / `safeguard_results`**: recognized; no Claude-specific
  server-side safety classification is fabricated.
- **Deferred tools / tool references**: ordinary client-defined tools are fully
  supported; untranslatable tool references return explicit errors rather than
  being silently dropped.

## Error translation

Errors are returned in Anthropic format:

```json
{
  "type": "error",
  "error": { "type": "rate_limit_error", "message": "..." }
}
```

HTTP status mapping:

| HTTP | Anthropic error type |
|---|---|
| 400 | `invalid_request_error` |
| 401 | `authentication_error` |
| 403 | `permission_error` |
| 404 | `not_found_error` |
| 413 | `request_too_large` |
| 429 | `rate_limit_error` |
| 503 | `overloaded_error` |
| 504 | `timeout_error` |
| 500/502/other | `api_error` |

Error messages are sanitized: NVIDIA API keys, stack traces, and internal
details are never exposed. Authentication failures on Anthropic routes are
returned in Anthropic format.

## Known limitations

- **Thinking parity is not provided.** NVIDIA models do not emit Anthropic
  thinking blocks; the proxy does not fabricate them.
- **Prompt caching is not provided.** No cache-savings are realized.
- **Token counting is unavailable.**
- **Multimodal input** depends on the upstream model; base64 images are
  translated to `image_url` data URLs, but NVIDIA support varies by model.
- **Document content blocks** are rejected with a clear error (no upstream
  equivalent).
- Only the **NVIDIA** provider implements the Anthropic bridge. Other configured
  providers are not claimed compatible.
- **Real Claude Code integration** has not been executed in this environment;
  compatibility is verified against protocol fixtures and a mock upstream. See
  `docs/CLAUDE_CODE_IMPLEMENTATION_REPORT.md`.

## Claude Code configuration

```bash
export ANTHROPIC_BASE_URL="http://127.0.0.1:3000"   # server root, no /v1
export ANTHROPIC_AUTH_TOKEN="local-proxy-key"        # the PROXY key, not NVIDIA
unset ANTHROPIC_API_KEY
export CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY=1
claude
```

Select a configured Anthropic-facing model with `/model` inside Claude Code.