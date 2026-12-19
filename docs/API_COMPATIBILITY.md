# API Compatibility

This document describes the supported inbound protocols, endpoints, fields,
tool-call support, streaming behavior, and known limitations.

## Compatibility matrix

| Inbound protocol | Endpoint | Status | Streaming | Non-streaming | Tool calls |
|---|---|---|---|---|---|
| OpenAI Chat Completions | `POST /v1/chat/completions` | **Implemented** | Yes | Yes | Yes |
| OpenAI Responses | `POST /v1/responses` | Not implemented | — | — | — |
| Anthropic Messages | `POST /v1/messages` | Not implemented | — | — | — |

> **Scope rule**: only the OpenAI Chat Completions adapter is registered. The
> Responses and Anthropic adapters are explicit stubs that return an error
> rather than pretending to support a protocol. They will be implemented after
> real agent protocol inspection (see Phase 6 of the plan).

## Endpoints

| Method | Endpoint | Auth | Purpose |
|---|---|---|---|
| GET | `/health` | No | Liveness. |
| GET | `/ready` | No | Readiness and configuration validation. |
| GET | `/v1/models` | Yes | Configured model aliases and default. |
| POST | `/v1/chat/completions` | Yes | OpenAI-compatible chat proxy. |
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

- **OpenAI Responses** (`/v1/responses`) is not implemented. Requests to it are
  not routed (the route is not registered).
- **Anthropic Messages** (`/v1/messages`) is not implemented.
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

Agents that speak a different protocol (Responses, Anthropic Messages) require
the corresponding adapter, which is not yet implemented. Changing the base URL
alone does not make a different protocol compatible.