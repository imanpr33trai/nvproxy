# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.0] - 2026-12-21

This release adds native **OpenAI Responses API** compatibility, so the
OpenAI **Codex CLI** can use NVIDIA-backed models through nvproxy as a fourth
inbound protocol — sharing the same NVIDIA client, model catalogue,
authentication, concurrency control, metrics, and streaming lifecycle as the
existing OpenAI, Anthropic, and Gemini adapters.

### Added

- **Native OpenAI Responses adapter** — `POST /v1/responses` (non-streaming and
  SSE streaming), translating between the Responses protocol and NVIDIA Chat
  Completions. Full request/response translation: instructions, developer/user/
  assistant messages, text and image content, function declarations, function
  calls, function-call outputs, tool choice, parallel tool calls, generation
  parameters, JSON/structured output, finish reasons, and usage.
- **Codex CLI compatibility** — validated end-to-end against Codex CLI 0.177.4
  with a real NVIDIA model (`qwen/qwen4-35b-a3b`): basic generation, streaming,
  real function-call translation, local tool execution, tool-result replay, and
  multi-turn continuation with actual file side-effects.
- **Responses SSE streaming** — incremental translation of NVIDIA OpenAI-style
  SSE into the Responses event lifecycle (`response.created`,
  `response.in_progress`, `response.output_item.added`,
  `response.output_text.delta`, `response.output_text.done`,
  `response.function_call_arguments.delta/done`, `response.output_item.done`,
  `response.completed`/`response.incomplete`/`response.failed`). Tool calls are
  reconstructed from complete `response.output_item.done` items; the terminal
  event carries a valid response id and, when the upstream reported usage, a
  complete integer usage block (whole-or-nothing, never fabricated).
- **Function-call and tool-result correlation** — `call_id` is preserved across
  streaming and multi-turn replay; parallel tool calls are buffered per tool
  index; malformed completed arguments are skipped rather than presented as a
  valid call.
- **Responses usage and metrics** — input/output/reasoning/cached token usage is
  captured exactly once per request (streaming and non-streaming) and exposed on
  `GET /metrics` (`responses_requests`, `responses_streaming_requests`,
  `responses_failed_requests`, `responses_tool_call_requests`).
- **CLI: Codex configuration** — `nvproxy codex configure` safely merges the
  nvproxy gateway into Codex's `config.toml` (`wire_api = "responses"`,
  `base_url` with the `/v1` prefix, `env_key` indirection). It never writes an
  API key into the config, backs up before modifying, writes atomically,
  preserves unrelated settings and providers, refuses malformed TOML, and
  supports `--dry-run`.

### Fixed

- **Codex built-in tool compatibility** — Codex's standard toolset mixes
  `function` tools with built-in `namespace` tools (message/multi-agent). The
  adapter now **skips** non-function tools instead of rejecting them, so Codex
  requests succeed; skipped tools are never advertised as available.
- **Streaming tool-call metric accounting** — the `responses_tool_call_requests`
  counter is now recorded for streaming responses (previously only non-streaming).

### Known limitations

- nvproxy is **stateless** for Responses: stored responses and
  `previous_response_id` continuation are not supported (the full conversation
  input is replayed each turn, which is what Codex does).
- OpenAI-hosted tools (`web_search`, `file_search`, etc.) and encrypted reasoning
  content are not provided; reasoning items are dropped on request and never
  fabricated. NVIDIA `reasoning_content` is reported as a token breakdown, not
  exposed as a Responses reasoning transcript.
- A custom Codex model catalog is **deferred**: Codex synthesizes fallback
  metadata for unknown slugs, which is sufficient for the tested integration.
  Populating a richer catalog would require NVIDIA capability metadata the
  provider does not expose, so none is fabricated.

## [0.1.4] - 2026-12-20

This release turns nvproxy into a true multi-protocol NVIDIA gateway. In
addition to the existing OpenAI Chat Completions and Anthropic Messages APIs, it
now speaks Google's native **Gemini GenerateContent** protocol, so Gemini
API-compatible clients and the **Antigravity CLI** can use the same
NVIDIA-backed model catalogue through their own native protocols.

### Added

- **Native Gemini GenerateContent adapter** — a third inbound protocol alongside
  OpenAI and Anthropic, sharing the same NVIDIA client, model catalogue,
  authentication, concurrency, metrics, and streaming lifecycle.
  - `GET /v1beta/models` — model discovery in Gemini format.
  - `GET /v1beta/models/{model}` — get an individual model.
  - `POST /v1beta/models/{model}:generateContent` — non-streaming generation.
  - `POST /v1beta/models/{model}:streamGenerateContent?alt=sse` — streaming
    generation, translating NVIDIA OpenAI-style SSE into Gemini SSE.
  - `POST /v1beta/models/{model}:countTokens` — token counting (estimate, see
    below).
  - Full request/response translation: system instructions, text/multimodal
    parts, function declarations, function calls, function responses, tool
    configuration, generation configuration, JSON/structured output, finish
    reasons, and usage metadata.
- **Dynamic NVIDIA model discovery** — nvproxy now fetches the live model list
  from the configured NVIDIA provider and serves it through all three protocols,
  with a TTL cache and single-flight refresh (concurrent requests trigger only
  one upstream fetch). Failed refreshes serve the last good catalogue.
  - `GET /v1/models` (OpenAI) now combines discovered models with configured
    aliases.
  - Strict model mode accepts valid discovered NVIDIA model IDs without a
    per-model alias.
- **Token counting** — `POST /v1/messages/count_tokens` and Gemini
  `:countTokens` return a clearly-labeled **estimate** (`x-nvproxy-token-count-mode:
  estimated`). NVIDIA exposes no preflight tokenizer, so counts are never
  presented as exact.
- **Actual token usage tracking** — input/output/reasoning/cached token usage is
  captured from real inference responses (streaming and non-streaming, both
  OpenAI and Anthropic paths) and exposed on `GET /metrics`
  (`nvproxy_input_tokens_total`, `nvproxy_output_tokens_total`,
  `nvproxy_reasoning_tokens_total`, `nvproxy_cached_input_tokens_total`).
  Reasoning tokens are reported as a breakdown and are not double-counted.
- **CLI: dynamic catalogue sync** — `nvproxy model sync` shows discovered vs.
  configured models and whether a refresh succeeded.
- **CLI: Anthropic model mapping** — `nvproxy model map-anthropic` interactively
  maps an NVIDIA model to a Claude Code model slot (Opus/Sonnet/Haiku/custom).
- **CLI: Claude Code settings management** — `nvproxy claude configure` safely
  merges gateway settings into Claude Code's `settings.json` (backup, atomic
  write, preserves unrelated settings).
- **CLI: Antigravity configuration** — `nvproxy antigravity configure` points the
  Antigravity CLI (`agy`) at the local Gemini gateway and registers NVIDIA models
  as Antigravity custom models.
- **Gemini authentication** — Gemini clients authenticate with `x-goog-api-key`
  (or the legacy `?key=` query parameter), mapped to the local proxy key; the
  NVIDIA credential is injected on egress and never exposed.

### Fixed

- **Gemini streaming** — request `stream_options.include_usage` so usage
  metadata reaches Gemini clients, and suppress empty candidate frames so
  reasoning-only deltas no longer emit empty chunks.
- **Antigravity model registration** — `antigravity configure` now registers the
  NVIDIA models under `customModelsConfig.customModels` using the **plain**
  upstream model id. Antigravity v1.6.1 does not honor the documented
  `gemini-api://<base>/models/<id>` scheme (it passes the URI through verbatim
  and 404s); the endpoint host comes from `GOOGLE_GEMINI_BASE_URL`.

### Documentation

- `docs/GEMINI_COMPATIBILITY.md`, `docs/ANTIGRAVITY_SETUP.md`,
  `docs/ANTIGRAVITY_VALIDATION_REPORT.md`, `docs/MODEL_DISCOVERY_AND_TOKENS.md`,
  and updates to `README.md`, `docs/CLI_REFERENCE.md`,
  `docs/API_COMPATIBILITY.md`, `docs/CONFIGURATION.md`.

### Validation

- Real Antigravity CLI v1.6.1 validated end-to-end against live NVIDIA through
  nvproxy: model discovery, text generation, streaming, and a multi-turn
  tool-execution workflow.
- Full test suite: 370 passing.

## [0.1.3] - 2026-12-20

- Anthropic compatibility V2: reasoning/thinking-block translation, streaming
  state machine, tool-call reliability, and per-model Anthropic routing.

## [0.1.2] - 2026-12-19

- Persistent JSON configuration, CLI provider/model management, runtime
  integration, GitHub Actions CI and release automation.

## [0.1.1] - 2026-12-19

- Cross-platform release pipeline (Linux x86_64/ARM64, Windows x86_64/ARM64).

## [0.1.0] - 2026-12-19

- Initial release: lightweight NVIDIA AI gateway with OpenAI Chat Completions,
  streaming, concurrency limits, authentication, and metrics.

[Unreleased]: https://github.com/imanpr33trai/nvproxy/compare/v0.1.4...HEAD
[0.1.4]: https://github.com/imanpr33trai/nvproxy/compare/v0.1.3...v0.1.4
[0.1.3]: https://github.com/imanpr33trai/nvproxy/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/imanpr33trai/nvproxy/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/imanpr33trai/nvproxy/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/imanpr33trai/nvproxy/releases/tag/v0.1.0
