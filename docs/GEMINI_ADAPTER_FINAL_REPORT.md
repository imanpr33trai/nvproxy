# Gemini GenerateContent Adapter & Antigravity CLI — Final Report

Branch: `feat/gemini-antigravity-adapter`
HEAD: `e7394a9ab3037b99fc1bb7678513b0b9aa9d3662`
Base: `feat/dynamic-model-catalog-token-counting` @ `765666b`

## 1. Architecture changes

nvproxy became a **multi-protocol gateway**: OpenAI Chat Completions, Anthropic
Messages, and now Google Gemini GenerateContent — all sharing one server, one
NVIDIA client, one model catalogue, one auth/concurrency/metrics system, and one
streaming lifecycle. The Gemini adapter adds **no second inference pipeline**
and **no second NVIDIA client**.

Request flow:

```
Gemini client / Antigravity CLI
        |  x-goog-api-key (local proxy key)
        v
   nvproxy auth middleware  (x-goog-api-key / ?key= / Bearer / x-api-key)
        |
        v
   routes/gemini.rs  (catch-all model:action dispatch)
        |
        v
   adapters/gemini/request.rs  -> OpenAI Chat Completions body
        |
        v
   shared NVIDIA client  (injects NVIDIA credential on egress)
        |
        v
   adapters/gemini/response.rs / stream.rs  -> Gemini response / SSE
```

## 2. New files

- `src/adapters/gemini/mod.rs` — module root.
- `src/adapters/gemini/request.rs` — `gemini_request_to_openai` + schema normalization.
- `src/adapters/gemini/response.rs` — `openai_response_to_gemini` + finish-reason/usage mapping.
- `src/adapters/gemini/stream.rs` — `GeminiStreamTranslator` (incremental SSE).
- `src/adapters/gemini/models.rs` — Gemini model-list/get-model serializers.
- `src/adapters/gemini/tokens.rs` — `countTokens` estimator.
- `src/routes/gemini.rs` — route handlers + `GeminiStream` wrapper.
- `src/storage/antigravity_settings.rs` — safe Antigravity settings.json merge.
- `tests/gemini.rs` — 17 integration tests.
- `docs/GEMINI_COMPATIBILITY.md`, `docs/ANTIGRAVITY_SETUP.md`,
  `docs/GEMINI_ADAPTER_FINAL_REPORT.md`.

## 3. Modified files

- `src/adapters/mod.rs`, `src/routes/mod.rs`, `src/routes/metrics.rs`,
  `src/app.rs` — module/route/metrics registration.
- `src/errors.rs` — `gemini_error_status` + `to_gemini_error`.
- `src/middleware/auth.rs` — `x-goog-api-key` + `?key=` query auth, Gemini error format.
- `src/state.rs` — Gemini protocol counters on `Metrics`.
- `src/storage/claude_settings.rs` — `backup_file`/`write_settings_atomic` made `pub(crate)` for reuse.
- `src/storage/mod.rs`, `src/cli.rs` — Antigravity command.
- `README.md`, `docs/API_COMPATIBILITY.md` — Gemini endpoints/links.

## 4. Gemini API endpoints implemented

| Method | Endpoint | Notes |
|---|---|---|
| GET | `/v1beta/models` | Discovered + configured models, Gemini format, pagination. |
| GET | `/v1beta/models/{model}` | Get-model metadata. |
| POST | `/v1beta/models/{model}:generateContent` | Non-streaming. |
| POST | `/v1beta/models/{model}:streamGenerateContent` | Streaming (`?alt=sse`). |
| POST | `/v1beta/models/{model}:countTokens` | Labeled estimate. |

Axum allows one path parameter per segment, so the `:{action}` suffix is handled
by a catch-all route (`/v1beta/models/{*rest}`) that splits `model:action` in
the handler.

## 5. Gemini model discovery results

Live (release binary, mock NVIDIA): `GET /v1beta/models` returned
`models/deepseek-ai-deepseek-r1` and `models/qwen-qwen4-35b-a3b` from the shared
catalogue (TTL cache, single-flight). Configured aliases and the default model
are included and deduplicated. No capabilities/pricing invented.

## 6. Request & response translation coverage

**Request** (`gemini_request_to_openai`): systemInstruction (string/parts),
user/model roles, text parts, functionCall (id preserved / synthetic fallback),
functionResponse (id-correlated, no fabricated ids), functionDeclarations
(recursive Gemini Schema → JSON Schema normalization), toolConfig
(AUTO/ANY/NONE + single allowed name), generationConfig (temperature/topP/
maxOutputTokens/stopSequences/candidateCount/seed/penalties), responseMimeType/
responseSchema → response_format, inlineData images → data URLs. Unsupported
parts (audio/video/documents/server-side tools) are rejected, not dropped.

**Response** (`openai_response_to_gemini`): text → parts, tool_calls →
functionCall (malformed args rejected), finish reasons (stop/tool_calls→STOP,
length→MAX_TOKENS, content_filter→SAFETY, unknown→OTHER), usage metadata
(prompt/candidates/total, thoughtsTokenCount + cachedContentTokenCount only when
reported, never double-counted).

## 7. Streaming implementation

`GeminiStreamTranslator` is stateful and incremental. It reassembles SSE events
across arbitrary chunk boundaries (LF/CRLF), handles multiple events per chunk,
`[DONE]`, comments, malformed JSON, and abrupt termination. Tool calls are
buffered **per OpenAI tool-call index**; a completed `functionCall` is emitted
only after the argument JSON is complete and valid. The final chunk carries the
finish reason + usage. `[DONE]` is never forwarded. On upstream error a
Gemini-format error chunk is emitted (no fabricated success). Permits/guard are
held for the stream lifetime and released on completion/error/disconnect.

## 8. Tool-call & multi-turn tool results

Function calls translate both directions with id preservation. Multi-turn
conversations (user → assistant tool_call → user tool_result → assistant
continuation) are covered by unit tests (`multi_turn_tool_conversation`) and the
streaming tool test. Live streaming tool-call verified: buffered across chunks,
emitted as a single completed `functionCall` with valid JSON args.

## 9. Token-counting behavior & accuracy

`countTokens` returns a **clearly-labeled estimate** with
`x-nvproxy-token-count-mode: estimated` (+ `x-nvproxy-token-count-approximate:
true` for multimodal). nvproxy does **not** call Google's countTokens (that
would count a Gemini tokenizer, not the NVIDIA model's). It reuses the existing
NVProxy estimator. **Not exact** — documented as a limitation.

## 10. Actual usage metrics

Gemini requests record into the shared counters (once per request, no double
counting): `gemini_requests`, `gemini_streaming_requests`,
`gemini_failed_requests`, `gemini_tool_call_requests`, plus shared
`input_tokens`/`output_tokens`/`reasoning_tokens`/`cached_input_tokens`. Bounded
labels only (no high-cardinality model ids/user input/credentials). Verified
live: `gemini_requests: 1`, `input_tokens: 7`, `output_tokens: 3`.

## 11. Antigravity CLI configuration

`nvproxy antigravity configure` sets `"modelProvider": "gemini"` in
`~/.gemini/antigravity-cli/settings.json` (strict parse, preserve unrelated
settings, timestamped backup, atomic write, owner-only perms, confirmation).
It prints the required env vars:

```bash
export GEMINI_API_KEY="<local-nvproxy-proxy-key>"   # NOT the NVIDIA key
export GOOGLE_GEMINI_BASE_URL="http://127.0.0.1:3000"  # server root, no /v1beta
```

Credentials are never written to settings.json; shell profiles are never modified
automatically.

## 12. Desktop Antigravity limitations

The Antigravity **desktop** application does not support a custom Gemini
endpoint URL; `GOOGLE_GEMINI_BASE_URL` does not redirect it. Only the CLI (`agy`)
is configurable. This is documented prominently in `ANTIGRAVITY_SETUP.md` and
the README. No claim is made about the desktop app.

## 13. Supported & unsupported features

**Supported:** text generation, streaming, model discovery, get-model, function
calling, function responses, system instructions, image input (inlineData),
JSON/structured output, tool config (AUTO/ANY/NONE), token counting (estimate).

**Unsupported (rejected/documented, not silently dropped):** audio/video/document
input, native thought signatures (not fabricated), NVIDIA reasoning as Gemini
thoughts (observed only), server-side tools (googleSearch/codeExecution/etc.),
safety settings, cached content.

## 14. Unit & integration test results

- **Adapter unit tests:** 48 (request 19, response 9, stream 12, models 3,
  tokens 5).
- **Integration tests:** 17 (`tests/gemini.rs`) — discovery, get-model,
  generateContent, alias resolution, system instruction, tools, streaming,
  streaming tool calls, countTokens (+image flag), auth (x-goog-api-key, ?key=,
  wrong key), upstream error format, unsupported action, cross-protocol model
  resolution.
- **Full suite:** **367 passed, 0 failed** (245 lib + 122 integration). All
  prior OpenAI/Anthropic/discovery/CLI tests remain green — no regressions.

## 15. Live NVIDIA test results

**Not run against the real NVIDIA API this session** — the NVIDIA API key is an
ephemeral harness secret that substitutes only when supplied in a turn; none was
provided. All live-style tests used a **mock NVIDIA provider** (deterministic).
The discovery/generation/streaming code paths are identical to the mock-verified
paths; only the upstream host differs. This must be re-run with a real key before
production reliance. Clearly separated from mock tests below.

## 16. Live Antigravity CLI results

**Not run** — the Antigravity CLI (`agy`) is not installed in this environment.
The `nvproxy antigravity configure` command is verified (help output, settings
merge unit tests, path resolution). A real `agy` session must confirm the model
picker shows discovered models and that tool execution works end-to-end. Not
claimed as verified.

## 17. Memory/performance impact

The Gemini adapter reuses the shared streaming pipeline (bounded buffers, no
whole-response buffering). `GeminiStreamTranslator` buffers only the partial SSE
line plus minimal per-tool-call metadata. No new background tasks, no second
client, no second catalogue. The idle footprint is unchanged from the
multi-protocol baseline; streaming memory does not grow with response length.

## 18. Known limitations

- Token counting is an estimate, not exact (no NVIDIA tokenizer).
- Audio/video/document inputs unsupported (rejected, not dropped).
- Native Gemini thought signatures not fabricated; NVIDIA reasoning not surfaced
  as Gemini thoughts.
- Server-side tools, safety settings, cached content unsupported.
- Antigravity desktop app not configurable (CLI only).
- Live NVIDIA + real Antigravity CLI verification pending (credentials/install).

## 19. Verification categories (clearly separated)

| Category | Status |
|---|---|
| Unit tests | ✅ 48 adapter + full lib suite pass |
| Mock NVIDIA integration tests | ✅ 17 pass |
| Live NVIDIA tests | ⚠️ Not run (no key this session) |
| Real Antigravity CLI tests | ⚠️ Not run (agy not installed) |
| Release binary mock smoke test | ✅ discovery, generateContent, streaming, tool-call streaming, countTokens, auth, metrics |
| fmt / clippy / check / build | ✅ all clean |

## 20. Verification gates

```
cargo fmt --check          ✅ clean
cargo check --all-targets  ✅ clean
cargo clippy --all-targets -- -D warnings  ✅ clean
cargo test --all-targets   ✅ 367 passed, 0 failed
cargo build --release      ✅ succeeds
```

## 21. Branch & commit

- Branch: `feat/gemini-antigravity-adapter`
- HEAD: `e7394a9ab3037b99fc1bb7678513b0b9aa9d3662`
- **Not merged or pushed** (per instructions: no merge/push without explicit
  authorization).
