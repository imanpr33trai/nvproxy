## nvproxy 0.1.4 — multi-protocol NVIDIA gateway

nvproxy now speaks **three** inbound protocols, all sharing one NVIDIA client,
model catalogue, authentication, concurrency control, metrics, and streaming
lifecycle:

- **OpenAI Chat Completions** — `POST /v1/chat/completions`
- **Anthropic Messages** — `POST /v1/messages` (Claude Code)
- **Gemini GenerateContent** — `POST /v1beta/models/{model}:generateContent` and
  `:streamGenerateContent` (Gemini API clients and the Antigravity CLI)

### What's new in 0.1.4

**Native Gemini adapter**
- `GET /v1beta/models`, `GET /v1beta/models/{model}`,
  `POST ...:generateContent`, `POST ...:streamGenerateContent?alt=sse`,
  `POST ...:countTokens`.
- Full request/response translation: system instructions, text and multimodal
  parts, function declarations/calls/responses, tool configuration, generation
  configuration, JSON output, finish reasons, and usage metadata.
- Gemini SSE streaming translated from NVIDIA OpenAI-style SSE.

**Dynamic NVIDIA model discovery**
- Live model list fetched from the provider and served through all three
  protocols, with a TTL cache and single-flight refresh.
- `GET /v1/models` (OpenAI) now merges discovered models with configured
  aliases; strict mode accepts valid discovered IDs.

**Token counting & usage**
- `count_tokens` / `:countTokens` return a clearly-labeled **estimate**
  (`x-nvproxy-token-count-mode: estimated`) — NVIDIA has no preflight tokenizer,
  so counts are never claimed exact.
- Actual input/output/reasoning/cached token usage is captured from real
  inference and exposed on `GET /metrics`.

**New CLI commands**
- `nvproxy model sync` — discover/sync the NVIDIA catalogue.
- `nvproxy model map-anthropic` — map an NVIDIA model to a Claude Code slot.
- `nvproxy claude configure` — safely merge Claude Code `settings.json`.
- `nvproxy antigravity configure` — point the Antigravity CLI (`agy`) at the
  gateway and register NVIDIA models as custom models.

**Gemini authentication**
- `x-goog-api-key` (or legacy `?key=`) maps to the local proxy key; the NVIDIA
  credential is injected on egress and never exposed.

### Fixes
- Gemini streaming now requests `include_usage` and suppresses empty candidate
  frames.
- `antigravity configure` registers models with the plain upstream model id
  (Antigravity v1.6.1 does not honor the `gemini-api://` scheme).

### Validation
- Real Antigravity CLI v1.6.1 validated end-to-end against live NVIDIA:
  discovery, generation, streaming, and a multi-turn tool-execution workflow.
- Full test suite: **370 passing**.

### Downloads

| Platform | Asset |
|---|---|
| Linux x86_64 | `nvproxy-linux-x86_64` |
| Linux ARM64 | `nvproxy-linux-aarch64` |
| Windows x86_64 | `nvproxy-windows-x86_64.exe` |
| Windows ARM64 | `nvproxy-windows-aarch64.exe` |

Verify with `SHA256SUMS.txt`. ARM64 assets are attached only if their builds
succeeded.

**Full Changelog**: https://github.com/imanpr33trai/nvproxy/blob/main/CHANGELOG.md
