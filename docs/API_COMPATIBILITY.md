# API Compatibility

This document describes the supported inbound protocols, endpoints, fields,
tool-call support, streaming behavior, and known limitations.

## Compatibility matrix

| Protocol | Endpoint | Status | Streaming | Non-streaming | Tool calls |
|---|---|---|---|---|---|
| OpenAI Chat Completions | `POST /v1/chat/completions` | **Existing** | Yes | Yes | Yes |
| Anthropic Messages | `POST /v1/messages` | **Implemented (V2)** | Yes | Yes | Yes |
| Anthropic reasoning → thinking | `POST /v1/messages` | **Implemented (V2)** | Yes | Yes | — |
| Anthropic model discovery | `GET /v1/models` | **New compatibility** | — | — | — |
| Dynamic NVIDIA model discovery | `GET /v1/models` | **Implemented** | — | — | — |
| Anthropic token counting | `POST /v1/messages/count_tokens` | **Implemented (estimate)** | — | — | — |
| Gemini GenerateContent | `POST /v1beta/models/{model}:generateContent` | **Implemented** | — | Yes | Yes |
| Gemini streaming | `POST /v1beta/models/{model}:streamGenerateContent` | **Implemented** | Yes | — | Yes |
| Gemini model discovery | `GET /v1beta/models` | **Implemented** | — | — | — |
| Gemini token counting | `POST /v1beta/models/{model}:countTokens` | **Implemented (estimate)** | — | — | — |
| Claude Code connection warming | `GET/HEAD /api/hello` | **New** | — | — | — |
| OpenAI Responses (Codex CLI) | `POST /v1/responses` | **Implemented** | Yes | Yes | Yes |

> **Scope rule**: the OpenAI Chat Completions, Anthropic Messages, Gemini
> GenerateContent, and OpenAI Responses adapters are all registered and share
> one server, NVIDIA client, config, auth, concurrency, and metrics system. The
> OpenAI Responses adapter was previously an explicit stub that returned an
> error rather than pretending to support the protocol; it is now a full
> implementation. See [docs/CODEX_COMPATIBILITY.md](CODEX_COMPATIBILITY.md) for
> the Responses feature set and limitations, and
> [docs/GEMINI_COMPATIBILITY.md](GEMINI_COMPATIBILITY.md) for the Gemini feature
> set and limitations.

The Anthropic Messages adapter translates between the Anthropic protocol and
NVIDIA Chat Completions in both directions, including streaming SSE, tool calls,
and reasoning→thinking translation (V2). See
[docs/ANTHROPIC_COMPATIBILITY_V2.md](ANTHROPIC_COMPATIBILITY_V2.md) for the
reasoning/streaming-state-machine details and
[docs/ANTHROPIC_COMPATIBILITY.md](ANTHROPIC_COMPATIBILITY.md) for the baseline
feature set, translation tables, and limitations.

## Endpoints

| Method | Endpoint | Auth | Purpose |
|---|---|---|---|
| GET | `/health` | No | Liveness. |
| GET | `/ready` | No | Readiness and configuration validation. |
| GET | `/v1/models` | Yes | Model listing (OpenAI or Anthropic format). |
| POST | `/v1/chat/completions` | Yes | OpenAI-compatible chat proxy. |
| POST | `/v1/messages` | Yes | Anthropic Messages API (Claude Code). |
| POST | `/v1/messages/count_tokens` | Yes | Anthropic token counting (labeled estimate). |
| GET | `/v1beta/models` | Yes | Gemini model listing. |
| GET | `/v1beta/models/{model}` | Yes | Gemini get-model. |
| POST | `/v1beta/models/{model}:generateContent` | Yes | Gemini generation. |
| POST | `/v1beta/models/{model}:streamGenerateContent` | Yes | Gemini streaming. |
| POST | `/v1beta/models/{model}:countTokens` | Yes | Gemini token counting (labeled estimate). |
| POST | `/v1/responses` | Yes | OpenAI Responses API (Codex CLI). |
| GET/HEAD | `/api/hello` | No | Claude Code connection warming. |
| GET | `/metrics` | No | Operational metrics. |

## OpenAI Chat Completions

### Supported request fields

The proxy preserves unknown compatible JSON fields wherever possible instead of
destructively rebuilding the request. The following fields are explicitly
understood:

- `model` — resolved through alias mapping.
- `messages` — required; system/developer/user/assistant roles, text and
  multimodal content.
- `temperature`, `top_p`, `max_tokens`, `max_completion_tokens`, `stream`,
  `stop`, `frequency_penalty`, `presence_penalty`, `seed`, `logprobs`,
  `top_logprobs`, `response_format`, `tools`, `tool_choice`,
  `parallel_tool_calls`, `stream_options`.

Any other field is forwarded verbatim to NVIDIA.

### Validation

The proxy rejects these incompatible combinations before forwarding:

- Missing or empty `messages`.
- `tool_choice` requiring a tool when `tools` is absent (except `"none"`/`"auto"`).
- Unsupported `response_format.type` (only `text`, `json_object`, `json_schema`).
- Both `max_tokens` and `max_completion_tokens` set simultaneously.
- A model that is not a known alias when `models.strict = true`.

### Tool calls

Tool definitions, tool calls, tool results, and tool selection are forwarded
unchanged. Streaming tool-call deltas are preserved byte-for-byte.

### Streaming

- Requested with `"stream": true`.
- The response is forwarded as `text/event-stream`.
- SSE framing is preserved exactly; chunks are forwarded as they arrive.
- `[DONE]` is passed through.
- Usage chunks and finish reasons are preserved.
- Client disconnects cancel the upstream request.

### Response

Non-streaming responses are returned as JSON with the upstream body preserved
and sanitized headers. Streaming responses are `text/event-stream`.

### Errors

Errors are returned in OpenAI-compatible form:

```json
{
  "error": {
    "message": "Upstream provider returned HTTP 429: rate limit exceeded",
    "type": "upstream_error",
    "code": "rate_limit_exceeded"
  }
}
```

Error `type` and `code` values are stable and documented in `src/errors.rs`.

## Known limitations

- **OpenAI Responses** (`/v1/responses`) is implemented, including streaming and
  tool calls, and is validated against the Codex CLI (see
  [docs/CODEX_COMPATIBILITY.md](CODEX_COMPATIBILITY.md)). nvproxy is stateless:
  stored responses and `previous_response_id` continuation are **not** supported
  (the full conversation input is replayed each turn), and OpenAI-hosted tools
  and encrypted reasoning content are not provided.
- **Anthropic Messages** (`/v1/messages`) is implemented, including streaming and
  tool calls. Reasoning models are translated to Anthropic `thinking` blocks
  (configurable via `reasoning_mode`); signed thinking signatures, prompt-cache
  savings, context management, exact token counts, and server-side safety review
  are **not** provided by the NVIDIA upstream. See
  [docs/ANTHROPIC_COMPATIBILITY_V2.md](ANTHROPIC_COMPATIBILITY_V2.md).
- **Multimodal content** is forwarded as-is; whether NVIDIA supports a given
  input depends on the model.
- **Logprobs** are forwarded but NVIDIA support depends on the model.
- The proxy does not perform content filtering or moderation.
- Retries are disabled by default; enabling them for generation requests carries
  a duplicate-generation risk (see `docs/SECURITY.md` and the retry module).

## Agent compatibility

An OpenAI-compatible agent works by pointing its base URL at the proxy and using
the proxy key:

```env
OPENAI_BASE_URL=http://127.0.0.1:3000/v1
OPENAI_API_KEY=local-de…-key
```

Agents that speak a different protocol use the corresponding nvproxy adapter:
OpenAI Chat Completions and OpenAI Responses (`/v1/responses`, Codex CLI) on the
OpenAI side, Anthropic Messages on `/v1/messages`, and Gemini GenerateContent on
`/v1beta/...`. Each protocol has its own endpoint and configuration command
(`nvproxy codex configure`, `nvproxy claude configure`, `nvproxy antigravity
configure`); changing the base URL alone does not make a different protocol
compatible.