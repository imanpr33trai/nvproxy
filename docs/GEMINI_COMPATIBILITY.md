# Gemini Compatibility

nvproxy exposes Google's native **Gemini Developer API** (`GenerateContent`) so
Gemini API-compatible clients and the Antigravity CLI (`agy`) can use
NVIDIA-backed models through the local gateway.

Gemini is the third protocol nvproxy speaks, alongside OpenAI Chat Completions
and Anthropic Messages. All three share **one** server, **one** NVIDIA client,
**one** model catalogue, **one** auth/concurrency/metrics system, and **one**
streaming lifecycle. The Gemini adapter adds no second inference pipeline.

## Endpoints

| Method | Endpoint | Purpose |
|---|---|---|
| GET | `/v1beta/models` | Gemini model listing (discovered + configured). |
| GET | `/v1beta/models/{model}` | Gemini get-model metadata. |
| POST | `/v1beta/models/{model}:generateContent` | Non-streaming generation. |
| POST | `/v1beta/models/{model}:streamGenerateContent` | Streaming generation (`?alt=sse`). |
| POST | `/v1beta/models/{model}:countTokens` | Token counting (labeled estimate). |

Gemini encodes the action as a `:{action}` suffix on the model segment. nvproxy
matches these with a catch-all route and parses `model:action` in the handler
(Axum allows only one path parameter per segment).

## Authentication

Gemini clients authenticate with:

- `x-goog-api-key: <key>` — preferred.
- `?key=<key>` query parameter — legacy; treated as a secret.

nvproxy interprets either as the **local proxy credential**, never the NVIDIA
credential. On egress, nvproxy injects the NVIDIA provider credential and never
forwards the client's proxy key to NVIDIA.

The `key` query parameter is never logged, never included in request IDs or
error messages, and never persisted. `x-goog-api-key` is preferred in all
documentation and generated configuration.

The existing `Authorization: Bearer` and `x-api-key` mechanisms continue to
work. If multiple credentials are present they must agree; conflicting
credentials are rejected. Comparison is constant-time.

## Compatibility matrix

| Feature | Gemini protocol | NVProxy status |
|---|---|---|
| Text generation | `generateContent` | ✅ Supported |
| Streaming | `streamGenerateContent` (`?alt=sse`) | ✅ Supported (incremental SSE) |
| Model discovery | `GET /v1beta/models` | ✅ Supported (shared catalogue) |
| Get model | `GET /v1beta/models/{model}` | ✅ Supported |
| Token counting | `countTokens` | ⚠️ Estimate only (no NVIDIA tokenizer) |
| Function calling | `functionCall` / `functionDeclarations` | ✅ Supported |
| Function responses | `functionResponse` | ✅ Supported (id-correlated) |
| System instructions | `systemInstruction` | ✅ Supported (string or parts) |
| Image input | `inlineData` (image/*) | ✅ Supported (data URL) |
| Image input | `fileData` (image URI) | ⚠️ Passed through; not fetched by proxy |
| Audio input | audio parts | ❌ Unsupported (rejected, not dropped) |
| Video input | video parts | ❌ Unsupported (rejected, not dropped) |
| Document input | document parts | ❌ Unsupported (rejected, not dropped) |
| Native thought signatures | `thoughtSignature` | ❌ Not fabricated |
| Reasoning content | NVIDIA `reasoning_content` | ⚠️ Observed only; not emitted as Gemini thoughts |
| JSON output | `responseMimeType` / `responseSchema` | ✅ Supported (`response_format`) |
| Tool config | `toolConfig.functionCallingConfig` | ✅ AUTO/ANY/NONE + single allowed name |
| Server-side tools | googleSearch, codeExecution, etc. | ❌ Unsupported (rejected) |
| Safety settings | `safetySetting` | ❌ Not forwarded (NVIDIA has no equivalent) |
| Cached content | `cachedContent` | ❌ Not supported |

## Request translation

`gemini_request_to_openai` converts a Gemini `GenerateContentRequest` into an
OpenAI Chat Completions request:

- **System instruction**: string or `{parts:[{text}]}` → a leading `system`
  message. Multiple text parts are joined in order.
- **Roles**: `user` → `user`, `model` → `assistant`.
- **Text parts**: → message content (a single text part collapses to a string;
  multiple parts or mixed media use the content-parts array).
- **Function calls**: `functionCall` → assistant `tool_calls`. Gemini IDs are
  preserved; a stable synthetic ID (`call_{name}`) is used when missing.
- **Function responses**: `functionResponse` → `tool` messages. An explicit
  `id` becomes `tool_call_id`; without an id the function name is retained as
  context (no fabricated id). Ambiguous association is avoided.
- **Function declarations**: `tools[].functionDeclarations` → OpenAI `tools`.
  The Gemini `Schema` subset (UPPERCASE types, `properties`, `items`,
  `required`, `enum`, constraints) is recursively normalized to JSON Schema.
- **Tool config**: `AUTO` → `auto`, `ANY` → `required`, `NONE` → `none` (never
  silently turned into `auto`); a single `allowedFunctionNames` entry maps to
  OpenAI's named-function `tool_choice`.
- **Generation config**: `temperature`, `topP`, `maxOutputTokens`,
  `stopSequences`, `candidateCount`, `seed`, `presencePenalty`,
  `frequencyPenalty` map to their OpenAI equivalents.
- **Structured output**: `responseMimeType: application/json` (+ optional
  `responseSchema`) → OpenAI `response_format`.
- **Images**: `inlineData` (image/*) → OpenAI `image_url` data URL. The proxy
  never fetches remote URLs (no SSRF).

Unsupported parts (audio, video, documents, `executableCode`, server-side
`toolCall`) are rejected with a clear error rather than silently dropped.

## Response translation

`openai_response_to_gemini` converts an OpenAI Chat Completions response into a
Gemini `GenerateContentResponse`:

- Text → `candidates[].content.parts[].text`.
- `tool_calls` → `functionCall` parts (IDs, names, and parsed JSON args
  preserved; malformed argument JSON is rejected, never emitted as a completed
  call).
- Finish reasons: `stop`/`tool_calls` → `STOP`, `length` → `MAX_TOKENS`,
  `content_filter` → `SAFETY`, unknown → `OTHER`.
- Usage: `prompt_tokens` → `promptTokenCount`, `completion_tokens` →
  `candidatesTokenCount`, total summed. `reasoning_tokens` →
  `thoughtsTokenCount` (only when reported; never double-counted in the total).
  `cached_tokens` → `cachedContentTokenCount` (only when reported).

## Streaming

`GeminiStreamTranslator` is a stateful, incremental converter. It reassembles
SSE events across arbitrary transport chunk boundaries (LF and CRLF), handles
multiple events per chunk, `[DONE]`, comments, malformed JSON, and abrupt
termination. It buffers only the partial event line plus minimal per-tool-call
metadata — never the whole response.

- Each `data:` line carries a complete Gemini `GenerateContentResponse` chunk.
- Literal `[DONE]` is never forwarded.
- Text deltas → `parts[].text`.
- Tool calls are buffered **per OpenAI tool-call index** (never a single global
  buffer); a completed `functionCall` is emitted only after the argument JSON is
  complete and valid.
- The final chunk carries the finish reason and usage metadata.
- On upstream error, a Gemini-format error chunk is emitted; success is never
  fabricated after a failure.
- Concurrency permits and the request guard are held for the full stream
  lifetime and released on completion, error, or client disconnect.

### Reasoning in streams

NVIDIA reasoning models emit `reasoning_content`. Gemini's `thought` /
`thoughtSignature` fields are a **native Gemini concept**; nvproxy does not
fabricate them. Reasoning is observed for safe observability only and is **not**
emitted as Gemini thought content. This is documented as a limitation, not a
parity claim.

## Token counting

`POST /v1beta/models/{model}:countTokens` returns a **clearly-labeled estimate**:

```json
{ "totalTokens": 123 }
```

with response headers:

- `x-nvproxy-token-count-mode: estimated` — always present.
- `x-nvproxy-token-count-approximate: true` — when the request contains
  multimodal content that cannot be counted accurately.

nvproxy does **not** call Google's `countTokens` endpoint (that would count a
Gemini tokenizer, not the NVIDIA model's). It reuses the existing NVProxy token
estimator. Exact counts require the model's tokenizer or a provider endpoint;
nvproxy never claims exactness.

## Model discovery

`GET /v1beta/models` combines configured aliases and the discovered NVIDIA
catalogue (shared `ModelCatalog`: TTL cache, single-flight refresh,
stale-on-failure). Model names use the Gemini form `models/{slug}` where the
slug replaces `/` with `-`. The resolver maps names back to the configured
NVIDIA model id, so all three protocols resolve the same model to the same
upstream.

Capabilities, context limits, and pricing are **not** invented — only fields
grounded in the catalogue/configuration are emitted.

## Metrics

Gemini requests are recorded with bounded protocol counters (no
high-cardinality labels):

- `gemini_requests`
- `gemini_streaming_requests`
- `gemini_failed_requests`
- `gemini_tool_call_requests`

Token usage (`input_tokens`, `output_tokens`, `reasoning_tokens`,
`cached_input_tokens`) is shared with the OpenAI/Anthropic counters and recorded
once per request. Exposed via `GET /metrics`.

## Limitations

- Token counting is an estimate, not exact.
- Audio, video, and document inputs are unsupported (rejected, not dropped).
- Native Gemini thought signatures are not fabricated.
- NVIDIA reasoning is not surfaced as Gemini thoughts.
- Server-side tools (googleSearch, codeExecution, etc.) are unsupported.
- Safety settings and cached content are not forwarded.
- The Antigravity **desktop** application does not support a custom Gemini
  endpoint; only the CLI (`agy`) does. See [ANTIGRAVITY_SETUP.md](ANTIGRAVITY_SETUP.md).
