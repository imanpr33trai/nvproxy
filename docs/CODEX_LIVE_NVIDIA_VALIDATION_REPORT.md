# Live NVIDIA Responses + Codex Validation Report

**Date:** 2026-12-21
**Codex CLI:** `codex-cli 0.177.4` (installed locally)
**nvproxy:** v0.1.4, branch `feat/openai-responses-codex` @ `0d98f92` (Responses adapter)
**NVIDIA model:** `qwen/qwen4-35b-a3b` via `https://integrate.api.nvidia.com/v1`
**Gateway:** nvproxy `POST /v1/responses` on `http://127.0.0.1:3100/v1` (port 3100; 3000 was occupied by an unrelated pre-existing service)

This report closes the verification gap left by
`docs/CODEX_IMPLEMENTATION_REPORT.md` (which classified live-NVIDIA end-to-end as
BLOCKED for lack of a credential). A real NVIDIA API key was supplied for this
run; all live tests below were executed against the **actual** NVIDIA provider
through the **actual** Codex CLI.

## Credential handling

- The NVIDIA key was supplied via the harness secret mechanism and written to a
  600-permission file, then read into the `NVIDIA_API_KEY` environment variable
  at server start. It was **never** printed, echoed, placed in a command-line
  argument, written into this report, or included in request logs.
- The local nvproxy proxy key was likewise passed via an environment variable
  (`NVPROXY_PROXY_KEY`) and never forwarded upstream.
- Post-run audit: `grep` for both the NVIDIA key prefix and the proxy key in the
  server log returned **0 matches** — no credential leakage.

## Test environment

- nvproxy started with auth enabled, `base_url = https://integrate.api.nvidia.com/v1`,
  `api_key_env = NVIDIA_API_KEY`.
- Isolated `CODEX_HOME=/home/remote/.codex_live_nvidia` with a
  `[model_providers.nvproxy]` table: `wire_api = "responses"`,
  `base_url = http://127.0.0.1:3100/v1`, `env_key = NVPROXY_PROXY_KEY`,
  `requires_openai_auth = false`. The user's real `~/.codex` was not touched.

## Results

### 1. Request routing — PASS

- `GET /v1/responses` → `405` (route exists, POST-only).
- `GET /v1/models` with the proxy key returned live NVIDIA models
  (e.g. `bigcode/starcoder2-15b`, `google/gemma-3-12b-it`), confirming the real
  credential reaches NVIDIA.
- Codex sent its requests to `POST /v1/responses`; the correct NVIDIA model id
  (`qwen/qwen4-35b-a3b`) reached the provider (confirmed by the response `model`
  field and correct arithmetic).

### 2. Live basic generation — PASS

Direct `/v1/responses` (non-streaming) and via the real Codex CLI:

| Test | Result | Usage (nvproxy-side) |
|---|---|---|
| 17 × 23 | `391` ✅ | in 39 / out 54 (reasoning 49) / total 93 |
| 12 × 12 | `144` ✅ | total 71 |
| Codex CLI: "17 × 23, explain briefly" | `17 × 23 = 391, ... 340 + 51` ✅ | recorded in metrics |

- HTTP status: `200`, `status: completed`.
- Response IDs: e.g. `resp_777eea1d72251f69`, `resp_e0f58ee421197960`.
- Real integer usage with a reasoning-token breakdown; nothing fabricated.

### 3. Live streaming — PASS

Prompt: "Count from 1 to 5, one number per line." (stream: true)

Event sequence observed (correct order):

```
response.created → response.in_progress → response.output_item.added
→ response.output_text.delta ×5 → response.output_text.done
→ response.output_item.done → response.completed
```

- Incremental delivery confirmed (5 discrete text deltas).
- No duplicated text; output complete: `1\n2\n3\n4\n5`.
- Terminal `response.completed` carried a valid `id` and complete integer usage
  (in 35 / out 32 / reasoning 21 / total 67).
- **No `[DONE]` leakage** (0 occurrences in the captured stream).
- Reasoning tokens were reported as a breakdown only; no private chain-of-thought
  was exposed as text.

### 4. Live function calling & agentic execution — PASS

**Direct tool-call translation** (streaming): a real NVIDIA-generated function
call was translated into a complete Responses `function_call` item:

```
call_id:   chatcmpl-tool-8856f2327b5125f1   (real upstream id, preserved)
name:      shell
arguments: {"cmd": "echo hello"}            (valid JSON)
status:    completed
```

**Agentic file task** (disposable dir `/tmp/codex_live_agentic`, real Codex +
real NVIDIA, 5-step task):

1. Create `hello.txt` = "nvproxy live nvidia works"
2. Read `hello.txt` back
3. Create `task.txt` = "second file created"
4. Read both files
5. Explain the result

Verified by **actual file side-effects** (not just Codex's claims):

```
hello.txt  25 bytes  "nvproxy live nvidia works"
task.txt   19 bytes  "second file created"
```

- nvproxy metrics: `responses_tool_calls: 4` — real NVIDIA function calls were
  bridged, Codex executed its local `exec`/shell tool, replayed the
  `function_call_output`, and continued to a final answer.
- Codex's narrative matched the on-disk contents exactly.

### 5. Multi-turn conversation — PASS

Prompt: compute 19 × 21, remember it, write it to `secret.txt`, read it back.

- Codex computed `19 × 21 = 399`, created `secret.txt` containing `399` via a
  tool call, read it back, and reported `399`. ✅
- Full input replay worked across turns; `responses_requests` incremented cleanly
  (10 → 13) with no duplicate messages or lost tool results.
- `responses_tool_calls: 6`, 0 failed.

### 6. Error handling — PASS

| Case | Result |
|---|---|
| Invalid proxy key | `401` `authentication_error` (clean, no secret) |
| Unknown model | `404` `model_not_found` from upstream (clean, no credential leak) |
| Interrupted stream (client disconnect) | `cancelled: 1`, `active: 0` — permit released, no leak, no crash |
| Credential leakage (log audit) | 0 matches for NVIDIA key or proxy key |

Provider timeout / deliberate overload were **not** induced (per the constraint
to avoid overloading the provider).

### 7. Metrics & resource integrity — PASS

Final metrics after the full run:

```
total_requests: 14, successful: 13
responses_requests: 15, responses_streaming: 8, responses_tool_calls: 6
input_tokens / output_tokens / reasoning_tokens: recorded once per request
active_requests: 0        ← no leaked concurrency permits
cancelled_requests: 1     ← the one intentionally disconnected stream
```

- No double counting (usage recorded once per request at the adapter boundary).
- No stuck streaming tasks; `active_requests` returned to 0.

### 8. Regression gates — PASS

```
cargo fmt --check                          → clean
cargo check --all-targets                  → clean
cargo clippy --all-targets -- -D warnings  → clean
cargo test --all-targets                   → 297 lib + all integration suites, 0 failed
cargo build --release                      → success
```

OpenAI Chat Completions, Anthropic, and Gemini regression suites all green.

## Classification summary

| Category | Status |
|---|---|
| Mock NVIDIA (unit + integration) | PASS (prior phase; unchanged) |
| **Actual NVIDIA API — basic generation** | **PASS** |
| **Actual NVIDIA API — streaming** | **PASS** |
| **Actual NVIDIA API — function-call translation** | **PASS** |
| **Actual Codex CLI — basic + streaming** | **PASS** |
| **Actual Codex CLI — agentic tool execution + continuation** | **PASS** |
| **Actual Codex CLI — multi-turn** | **PASS** |
| Error handling (auth, unknown model, disconnect) | PASS |
| Credential-leak audit | PASS (0 leaks) |
| Permit/task-leak audit | PASS (active=0) |
| Regression suite + build gates | PASS |
| Provider timeout / overload | NOT TESTED (avoided by design) |

## Success criterion

**MET.** A real Codex CLI session completed a multi-turn local coding task
through nvproxy, with the real NVIDIA provider generating responses and function
calls, and Codex executing tools and continuing successfully — verified by
actual file side-effects and nvproxy metrics, not merely by exit codes.

## Limitations

- Tested on port 3100 (3000 was occupied by an unrelated service); the port is
  incidental to adapter correctness.
- A single NVIDIA model (`qwen/qwen4-35b-a3b`) was exercised; other models were
  not individually validated.
- Provider timeout and rate-limit (429) paths were not induced live (per the
  no-overload constraint); they are covered by the mock-based integration tests.
- Codex's internal "tokens used" figure includes its system prompt and differs
  from nvproxy's upstream-usage accounting; both are reported where relevant.
