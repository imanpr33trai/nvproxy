# Anthropic / Claude Code Adapter — Implementation Status

Records the actual completed work and executed tests for the Anthropic Messages
API compatibility layer. Updated based on actual results, not plans.

## Phase CC-1 — Endpoint implementation

- **Status**: complete
- **Implemented**: `POST /v1/messages` (streaming + non-streaming),
  `GET /v1/models` Anthropic discovery (via `anthropic-version` header),
  `GET/HEAD /api/hello`, `POST /v1/messages/count_tokens` (well-formed
  not-found). Existing body-size limit and concurrency controls reused.
- **Files**: `src/routes/messages.rs`, `src/routes/models.rs`, `src/app.rs`.
- **Tests**: `tests/anthropic.rs` (endpoint, discovery, hello, count_tokens).
- **Known limitations**: count_tokens intentionally unavailable.

## Phase CC-2 — Authentication compatibility

- **Status**: complete
- **Implemented**: `Authorization: Bearer` and `x-api-key` accepted; both
  present must agree; constant-time comparison; proxy key never forwarded;
  Anthropic-format auth errors on Anthropic routes.
- **Files**: `src/middleware/auth.rs`.
- **Tests**: bearer, x-api-key, invalid, conflicting, key-not-forwarded.

## Phase CC-3 — Internal representation

- **Status**: complete
- **Implemented**: conversion operates directly on `serde_json::Value` with a
  focused set of helpers; no excessive intermediate structures.
- **Files**: `src/adapters/anthropic/convert.rs`.

## Phase CC-4 — Request conversion

- **Status**: complete
- **Implemented**: model resolution, system prompts, text messages, images,
  tool definitions, tool choice, tool results, assistant tool calls, stop
  sequences, sampling params, structured output.
- **Files**: `src/adapters/anthropic/convert.rs`.
- **Tests**: 21 unit tests in convert.rs.

## Phase CC-5 — Response conversion

- **Status**: complete
- **Implemented**: OpenAI response → Anthropic Message; stop-reason and usage
  mapping; Anthropic error conversion (`to_anthropic_error`).
- **Files**: `src/adapters/anthropic/convert.rs`, `src/errors.rs`.
- **Tests**: response conversion unit tests; error format integration tests.

## Phase CC-6 — SSE streaming

- **Status**: complete
- **Implemented**: incremental Anthropic SSE translator; full event sequence;
  tool-call streaming with `input_json_delta`; lifecycle integration (permit +
  guard held for stream lifetime, released on completion/error/cancellation);
  error events instead of fabricated success.
- **Bug found and fixed during live smoke testing**: the `stream` flag was not
  forwarded to the upstream, so streaming requests received a non-streaming
  response. Fixed by setting `stream: true` on the outbound body in the route.
  Verified with a live release-binary smoke test.
- **Files**: `src/adapters/anthropic/stream.rs`, `src/routes/messages.rs`.
- **Tests**: 13 streaming unit tests; streaming integration tests.

## Phase CC-7 — Thinking and advanced features

- **Status**: complete (compatibility policy implemented)
- **Implemented**: thinking/cache_control/top_k/context_management/safeguards/
  deferred-tools handled per the documented compatibility policy (accepted and
  safely ignored or explicitly rejected; nothing fabricated).
- **Files**: `src/adapters/anthropic/convert.rs`,
  `docs/ANTHROPIC_COMPATIBILITY.md`.

## Phase CC-8 — Error conversion

- **Status**: complete
- **Implemented**: centralized Anthropic error conversion with status mapping;
  sanitized messages; no secret leakage.
- **Files**: `src/errors.rs`, `src/routes/messages.rs`, `src/middleware/auth.rs`.

## Phase CC-9 — Model configuration integration

- **Status**: complete
- **Implemented**: backward-compatible `anthropic_model_id` /
  `anthropic_display_name` schema fields; duplicate-id validation; CLI flags;
  runtime merge populates Anthropic alias maps.
- **Files**: `src/storage/json_config.rs`, `src/config/mod.rs`,
  `src/config/merge.rs`, `src/cli.rs`, `config/config.example.json`.
- **Tests**: schema validation, CLI add/duplicate tests.

## Phase CC-10 — Model discovery

- **Status**: complete
- **Implemented**: Anthropic discovery listing (only configured Anthropic ids,
  deterministic, limited, no secrets, no live call); OpenAI listing preserved.
- **Files**: `src/routes/models.rs`.
- **Tests**: discovery format + limit tests.

## Phase CC-11 — Testing

- **Status**: complete
- **Implemented**: 62 new tests (232 total). Request/response/streaming
  conversion, Claude Code fixtures, regression.
- **Tests executed**: full suite — 232 passed, 0 failed.

## Phase CC-12 — Real Claude Code integration

- **Status**: partially complete
- **Implemented**: Claude Code v2.1.353 installed and tested against nvproxy.
  Basic conversation round-trip verified (exit 0, correct response).
- **Not verified**: full agentic tool-execution loop against a live/tool-emitting
  upstream; streaming under real Claude Code with a generating upstream;
  multi-turn session continuity.
- **Documented in**: `docs/CLAUDE_CODE_IMPLEMENTATION_REPORT.md` §6.

## Phase CC-13 — Documentation

- **Status**: complete
- **Implemented**: `docs/ANTHROPIC_COMPATIBILITY.md`; README updated (quick
  start, Claude Code config, endpoints, docs index); `docs/API_COMPATIBILITY.md`
  matrix; `docs/JSON_CONFIGURATION.md` schema; `config/config.example.json`.

## Phase CC-14 — Architecture and memory audit

- **Status**: complete
- **Implemented**: single shared client/semaphore/guard/metrics; bounded
  translator state; no unbounded channels/tasks; cancellation on disconnect.

## Phase CC-15 — Final verification

- **Status**: complete
- **Verification**:
  - `cargo fmt --check` — pass
  - `cargo check --all-targets --all-features` — pass
  - `cargo clippy --all-targets --all-features -- -D warnings` — pass
  - `cargo test --all-targets` — 232 passed, 0 failed
  - `cargo build --release` — pass
  - Live release-binary smoke test (text + tool streaming) — pass
  - Real Claude Code v2.1.353 connectivity — pass

## Summary of outstanding work

- Full Claude Code agentic tool loop against a live/tool-emitting upstream.
- Optional tokenizer-backed `count_tokens`.
- Optional OS keyring credential backend.