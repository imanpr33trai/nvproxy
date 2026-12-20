# Dynamic Model Catalog & Token Counting — Final Report

Branch: `feat/dynamic-model-catalog-token-counting`
HEAD: `a7ed2724e4e29ec7d63e75d10c44f6864bd1c3cd`
Base: `main` @ `c85acc8` (v0.1.3)

## 1. Implementation summary

Added dynamic NVIDIA model discovery, Claude Code model mapping and
`settings.json` management, and token counting / usage tracking to the existing
nvproxy gateway — without rewriting the proxy, NVIDIA client, adapters, auth,
concurrency, or streaming infrastructure. Everything reuses the shared state,
HTTP client, metrics, and request lifecycle.

## 2. New and modified files

### New
- `src/providers/nvidia/catalog.rs` — cached, single-flight-refreshing model catalogue.
- `src/providers/nvidia/tokenizer.rs` — clearly-labeled token estimator.
- `src/storage/claude_settings.rs` — safe Claude Code `settings.json` merge.
- `docs/MODEL_DISCOVERY_AND_TOKENS.md` — feature documentation.
- `docs/DYNAMIC_DISCOVERY_FINAL_REPORT.md` — this report.

### Modified
- `src/state.rs` — `AppState.catalog`; token counters on `Metrics`.
- `src/config/mod.rs`, `src/config/loader.rs` — `[models.discovery]` config + env overrides.
- `src/config/merge.rs` — unchanged behavior (catalog reads config directly).
- `src/routes/models.rs` — OpenAI listing combines discovered models; Anthropic listing filtered.
- `src/routes/chat.rs` — strict-mode discovered-model acceptance; streaming usage capture.
- `src/routes/messages.rs` — `count_tokens` estimate; usage capture (non-stream + stream).
- `src/routes/metrics.rs` — token usage counters exposed.
- `src/providers/nvidia/response.rs` — `extract_usage` / `extract_stream_usage`.
- `src/adapters/openai/chat.rs` — strict-mode allowed-model set.
- `src/cli.rs` — `model sync`, `model map-anthropic`, `claude configure`; async model commands.
- `src/main.rs` — await async CLI dispatch.
- `src/providers/nvidia/mod.rs`, `src/storage/mod.rs` — module registration.
- Docs: `README.md`, `CLI_REFERENCE.md`, `CONFIGURATION.md`, `API_COMPATIBILITY.md`, `JSON_CONFIGURATION.md`.
- Tests: `tests/anthropic.rs`, `tests/chat_completion.rs`, `tests/model_mapping.rs`, `tests/common/mod.rs`.

## 3. New CLI commands

- `nvproxy model sync` — refresh the catalogue, report new/missing ids; never auto-maps.
- `nvproxy model map-anthropic` — map a discovered NVIDIA model to an Opus/Sonnet/Haiku/custom slot (interactive or `--non-interactive`).
- `nvproxy claude configure` — merge gateway settings into Claude Code `settings.json` (backup + atomic write + permissions).

## 4. NVIDIA model discovery results

- Fetches `GET <base_url>/models` (OpenAI-compatible), built without duplicating `/v1`.
- Cached with a configurable TTL (default 600s); lazy refresh (no background task).
- Single-flight: concurrent requests collapse to one upstream fetch (verified by test).
- Failed refresh retains the last good catalogue (stale), never empties it.
- Dedicated client with redirects disabled (credential never forwarded).
- Verified end-to-end against a mock NVIDIA server in the release binary.

## 5. OpenAI model-listing results

`GET /v1/models` returns default + configured aliases + discovered models,
deduplicated by id, each tagged `default`/`alias`/`discovered`. Verified:
mapped alias `qwen-qwen4-35b-a3b-sonnet`, discovered `deepseek-ai/deepseek-r1`
and `qwen/qwen4-35b-a3b` all present.

## 6. Anthropic model-listing results

`GET /v1/models` with `anthropic-version` returns only configured Anthropic
mappings whose ids contain `claude`/`anthropic` (Claude Code's filter). Raw
NVIDIA ids are never exposed as Claude ids. Verified: only `nvproxy-claude-sonnet`
listed; a non-conforming id is filtered out (test).

## 7. Claude Code settings.json mapping example

```json
{
  "env": {
    "ANTHROPIC_BASE_URL": "http://127.0.0.1:3000",
    "CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY": "1"
  },
  "modelOverrides": {
    "claude-sonnet-5-5": "nvproxy-claude-sonnet"
  }
}
```

Safety: strict parse (malformed JSON never overwritten), preserves unrelated
settings/env/overrides, timestamped backup, atomic write, owner-only perms,
honors `CLAUDE_CONFIG_DIR`. Auth token written only after explicit confirmation
and never logged.

## 8. Token-counting implementation and accuracy mode

`POST /v1/messages/count_tokens` returns a **clearly-labeled estimate** with
`x-nvproxy-token-count-mode: estimated` (and `x-nvproxy-token-count-approximate:
true` for images/uncountable content). NVIDIA's hosted endpoint exposes no
preflight token-count/tokenizer endpoint, so exact counting would require
shipping model tokenizer assets — contrary to the low-memory goal. The estimate
walks system/messages/tools with a conservative heuristic. **Never claims
exactness.**

## 9. Actual token metrics

`GET /metrics` now exposes `input_tokens`, `output_tokens`, `reasoning_tokens`,
`cached_input_tokens` — captured from actual upstream usage (OpenAI + Anthropic,
non-stream + stream), recorded once per request (no double-counting). Reasoning
is stored as an output breakdown, not added to output.

## 10. Test results and verification gates

| Gate | Result |
|---|---|
| `cargo fmt --check` | ✅ clean |
| `cargo check --all-targets` | ✅ clean |
| `cargo clippy --all-targets -- -D warnings` | ✅ clean |
| `cargo test --all-targets` | ✅ **296 passed, 0 failed** |
| `cargo build --release` | ✅ succeeds |

Test breakdown: 191 lib + 105 integration (anthropic 32, chat_completion 14,
model_mapping 17, compatibility 4, json_runtime 2, errors 7, health 3, cli 9,
concurrency 4, retry 3, streaming 5, + others). Baseline was 232; all prior
tests remain green (no regressions).

## 11. Live NVIDIA and Claude Code results

- **Mock-verified (release binary):** discovery, mapping, Anthropic filtering,
  `count_tokens` estimate, chat completion, and usage capture all confirmed
  working in the shipped `target/release/nvproxy`.
- **Real-key live NVIDIA test: NOT RUN this session.** The NVIDIA API key is an
  ephemeral harness secret that substitutes only when supplied in a turn; none
  was provided, so the live `integrate.api.nvidia.com` discovery/count_tokens
  verification could not be executed. The discovery code path is identical to
  the mock-verified path (same `GET /models` shape, same client); only the
  upstream host differs. This must be re-run with a real key before relying on
  it in production.
- **Real Claude Code agentic test: not re-run this session** (the V2 report
  documented prior basic-conversation connectivity). The new mapping/override
  flow is verified against mocks; a real Claude Code session should confirm the
  `/model` picker shows the mapped alias.

## 12. Known limitations

- Token counting is an estimate, not exact (no upstream tokenizer endpoint).
- Image/multimodal token counts are approximations (flagged via header).
- Discovery requires a configured provider API key; without one, listings fall
  back to configured models/aliases only.
- Discovery cache is per-process; multiple instances refresh independently.
- Reasoning routing remains explicit configuration (no model-name heuristics).
- Live NVIDIA + real Claude Code verification pending credentials (see §11).

## 13. Branch and commit

- Branch: `feat/dynamic-model-catalog-token-counting`
- HEAD: `a7ed2724e4e29ec7d63e75d10c44f6864bd1c3cd`
- 7 commits on top of `main` (catalog, mapping CLI, claude settings, tokens,
  tests, docs, fmt).
- Not merged or pushed (per instructions: no merge/push without authorization).
