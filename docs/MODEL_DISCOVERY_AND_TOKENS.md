# Dynamic Model Discovery & Token Counting

This document covers nvproxy's dynamic NVIDIA model discovery, Claude Code
model mapping, `settings.json` management, and token counting / usage tracking.

## Dynamic NVIDIA model discovery

When `[models.discovery] enabled = true` (the default), nvproxy fetches the
upstream model list from the configured NVIDIA provider
(`GET <base_url>/models`, OpenAI-compatible shape) and serves it through
`GET /v1/models`.

### Caching and refresh

- The result is cached in memory with a TTL (`ttl_secs`, default 600).
- Refresh is **lazy** (on access) — there is no background task, keeping the
  footprint bounded.
- Concurrent requests **share a single upstream refresh** (single-flight), so
  many agents cannot trigger duplicate NVIDIA requests.
- A failed refresh **retains the last good catalogue** (marked stale) rather
  than erroring or emptying the list.
- The fetch uses a dedicated HTTP client with **redirects disabled**, so the
  provider credential is never forwarded across a redirect.
- The URL is built from the configured base URL without duplicating `/v1`.

Configure under `[models.discovery]` (see [CONFIGURATION.md](CONFIGURATION.md)):

```toml
[models.discovery]
enabled = true
ttl_secs = 600
timeout_ms = 10000
```

Or via environment: `NVPROXY_MODEL_DISCOVERY_ENABLED`,
`NVPROXY_MODEL_DISCOVERY_TTL_SECS`.

### OpenAI model listing

`GET /v1/models` (no `anthropic-version` header) returns, deduplicated by id:

1. The configured default model.
2. Configured model aliases.
3. Live discovered NVIDIA models (when discovery is enabled).

Configured aliases always win over a discovered model with the same id. Each
entry is marked with a `type` of `default`, `alias`, or `discovered`.

### Strict mode

With `models.strict = true`, a request is accepted if its model is:

- a configured alias or the default model, **or**
- a valid **discovered** NVIDIA model id.

Arbitrary unknown ids are still rejected (`400 model_not_found`). This means a
discovered model works under strict mode without creating a separate alias.

## Claude Code model discovery and mapping

Claude Code's gateway model discovery retains only model ids containing
`claude` or `anthropic` (case-insensitive). nvproxy's Anthropic listing
(`GET /v1/models` with an `anthropic-version` header) enforces this filter and
only exposes models with an explicit `anthropic_model_id` mapping — raw NVIDIA
ids are never presented as Claude models.

### Mapping a model

```bash
# See what NVIDIA offers:
nvproxy model sync

# Map a discovered model to a Claude slot (interactive):
nvproxy model map-anthropic

# Or non-interactively:
nvproxy model map-anthropic --non-interactive \
  --nvidia-model qwen/qwen4-35b-a3b --slot sonnet
```

This persists a model entry with:

- `model_id` — the upstream NVIDIA model (the real target).
- `anthropic_model_id` — the client-facing alias (e.g. `nvproxy-claude-sonnet`).
- `anthropic_display_name` — identifies it as NVIDIA-backed.

The alias resolves to the NVIDIA model in `/v1/messages`. The mapping is stored
in the existing JSON registry (backward-compatible optional fields); existing
mappings are preserved and duplicate `anthropic_model_id`s are rejected.

Mappings are **never** created or removed automatically — `model sync` only
reports changes.

## Claude Code settings.json management

```bash
nvproxy claude configure --base-url http://127.0.0.1:3000 \
  --override-model claude-sonnet-5-5 --to-alias nvproxy-claude-sonnet
```

This merges the gateway settings into Claude Code's `settings.json`:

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

Safety guarantees:

- The existing file is read and parsed **strictly**; malformed JSON is **never**
  overwritten (the error names the path).
- Only the intended `env` and `modelOverrides` entries are merged; unrelated
  settings, environment variables, and model overrides are preserved.
- A timestamped backup is created before modifying an existing file.
- Writes are atomic (temp file + rename) with owner-only permissions on Unix.
- The path honors `CLAUDE_CONFIG_DIR` and an explicit `--settings-path`.
- The auth token (`--write-auth-token`) is written only after explicit
  confirmation and is never logged. The settings file then contains a local
  credential in plaintext — this is warned about.

The auth value written is the **local proxy key**, never the NVIDIA key.

Verify with `claude --debug`, then `/status` and `/model` inside Claude Code.

## Token counting

### `POST /v1/messages/count_tokens`

NVIDIA's hosted endpoint (`integrate.api.nvidia.com/v1`) exposes an
OpenAI-compatible API but **no documented preflight token-count or tokenizer
endpoint**, and NVIDIA models use model-specific tokenizers whose vocabulary
files are not served by the API. An exact count would require shipping each
model's tokenizer assets, contrary to nvproxy's low-memory goal.

This endpoint therefore returns a **clearly-labeled estimate**:

```json
{ "input_tokens": 123 }
```

with response headers:

- `x-nvproxy-token-count-mode: estimated` — always present; the result is never
  an exact count.
- `x-nvproxy-token-count-approximate: true` — present when the request contains
  content that cannot be counted accurately (images, some tool results).

The estimate walks `system`, `messages`, and `tools`, using a conservative
character/word heuristic plus fixed per-item overhead. It is intended for
context-budget sanity checks (e.g. Claude Code's approximate usage display),
not billing. **It is never presented as exact.**

If you need exact counts, use the selected model's tokenizer locally or a
provider endpoint that offers one; nvproxy does not fabricate exactness.

### Actual token usage tracking

Separately, nvproxy records **actual** token usage from upstream inference
responses (not estimates):

- `nvproxy` metrics counters: `input_tokens`, `output_tokens`,
  `reasoning_tokens`, `cached_input_tokens` (exposed via `GET /metrics`).
- Captured from OpenAI and Anthropic, non-streaming and streaming responses.
- Usage is recorded **once per request** (no double-counting between adapters).
- Reasoning tokens are stored as a **breakdown of output** (NVIDIA may already
  include them in `completion_tokens`), never added to output.
- Missing or zero usage is handled explicitly (no fabricated values).

Example `GET /metrics` fragment:

```json
{
  "input_tokens": 1024,
  "output_tokens": 512,
  "reasoning_tokens": 128,
  "cached_input_tokens": 256
}
```

## Limitations

- Token counting is an estimate, not exact (no upstream tokenizer endpoint).
- Image/multimodal token counts are approximations flagged via header.
- Model discovery requires the provider to be configured with an API key; with
  no key, listings fall back to configured models/aliases only.
- Discovery caches per-process; multiple nvproxy instances refresh independently.
