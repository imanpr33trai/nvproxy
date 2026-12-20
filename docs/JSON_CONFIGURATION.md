# JSON Configuration

`nvproxy` stores provider credentials and the model registry in a persistent
JSON file. This is the **persistent source of truth** for providers and models;
the TOML file and environment variables continue to control server/runtime
settings.

## File location

The configuration file lives in the platform-specific config directory:

| Platform | Location |
|---|---|
| Linux / macOS | `$XDG_CONFIG_HOME/nvproxy/config.json` (default `~/.config/nvproxy/config.json`) |
| Windows | `%APPDATA%\nvproxy\config.json` |

The location is resolved with the `dirs` crate — no home directory is hardcoded.
Print it with:

```bash
nvproxy config path
```

Override the location with `--json-config PATH` on any command.

## Schema

```json
{
  "schema_version": 1,
  "settings": {
    "default_provider": "nvidia",
    "default_model": "coding",
    "auto_start": false,
    "proxy_api_key": ""
  },
  "providers": {
    "nvidia": {
      "name": "NVIDIA",
      "base_url": "https://integrate.api.nvidia.com/v1",
      "api_key": "",
      "enabled": true,
      "default_model": "nvidia-model-name"
    }
  },
  "models": {
    "coding": {
      "provider": "nvidia",
      "model_id": "nvidia-model-name",
      "anthropic_model_id": "nvproxy-anthropic-coding",
      "anthropic_display_name": "NVProxy Coding (NVIDIA)",
      "description": "Coding model",
      "enabled": true,
      "parameters": { "temperature": 0.2, "top_p": 0.9 },
      "anthropic": {
        "enabled": true,
        "reasoning_enabled": true,
        "thinking_mode": "thinking_blocks",
        "reasoning_model": "nvidia-reasoning-model",
        "completion_model": "nvidia-model-name"
      }
    }
  }
}
```

A redacted, validated sample is at `config/config.example.json`.

### Fields

- `schema_version` (required): must equal the version this build supports
  (currently `1`).
- `settings.default_provider`: preferred provider when several exist.
- `settings.default_model`: model alias used when a request omits `model`.
- `settings.proxy_api_key`: the local proxy API key that agents present to
  authenticate to nvproxy. Set by `nvproxy init` or `nvproxy config
  set-proxy-key`. The `PROXY_API_KEY` environment variable overrides this when
  present and non-empty.
- `providers.<name>.base_url`: upstream base URL.
- `providers.<name>.api_key`: the credential (plaintext locally; see Security).
- `providers.<name>.enabled`: whether the provider may serve new requests.
- `models.<alias>.provider`: the provider this alias routes to (must exist).
- `models.<alias>.model_id`: the upstream model id.
- `models.<alias>.anthropic_model_id`: optional Anthropic-facing model id used
  by Claude Code (`/v1/messages` and model discovery). Must be unique across
  models. Claude Code retains only ids containing `claude` or `anthropic`.
- `models.<alias>.anthropic_display_name`: optional display name for the
  Anthropic model-discovery listing.
- `models.<alias>.enabled`: whether the alias may serve new requests.
- `models.<alias>.parameters`: optional default sampling parameters.
- `models.<alias>.anthropic`: optional per-model Anthropic routing/behavior
  overrides (all sub-fields optional):
  - `enabled`: whether this model is exposed for Anthropic requests.
  - `reasoning_enabled`: whether reasoning is expected for this model
    (informational; the exposure policy still governs what is surfaced).
  - `thinking_mode`: per-model override of the global `reasoning_mode`
    (`thinking_blocks`, `text_fallback`, `omit_with_warning`).
  - `reasoning_model`: optional distinct upstream model id used when reasoning is
    requested. Must reference a configured, enabled model (validated at load).
  - `completion_model`: optional distinct upstream model id for ordinary
    completion. Must reference a configured, enabled model.

Reasoning routing is explicit configuration only — nvproxy never infers reasoning
capability from a model name. The global default lives in the TOML
`[anthropic] reasoning_mode` (default `thinking_blocks`).

The `anthropic_model_id`, `anthropic_display_name`, and `anthropic` fields are
backward-compatible optional additions; existing configurations without them
continue to work unchanged.

These mappings are easiest to create with `nvproxy model map-anthropic`, which
maps a discovered NVIDIA model to a Claude slot and writes these fields. See
[MODEL_DISCOVERY_AND_TOKENS.md](MODEL_DISCOVERY_AND_TOKENS.md) for dynamic
NVIDIA model discovery and the mapping workflow.

Unknown fields are ignored on read (forward-compatible).

## Precedence

Deterministic, highest wins:

1. **Explicit environment override** (`NVIDIA_API_KEY`, `PROXY_API_KEY`,
   `NVIDIA_BASE_URL`).
2. **Persistent JSON configuration** (this file).
3. **TOML defaults**.
4. **Built-in safe defaults**.

An **empty** environment variable never erases a stored secret: environment
overrides apply only when the variable is present and non-empty.

The proxy key (`settings.proxy_api_key`) and the NVIDIA provider key
(`providers.<name>.api_key`) are each resolved from the environment first, then
from this file. To see which source is actually in effect (the value is never
logged), run:

```bash
nvproxy --print-config | grep api_key_source
#   nvidia_api_key_source: environment (NVIDIA_API_KEY)   # or: json config
#   proxy_api_key_source: json config                     # or: environment (PROXY_API_KEY)
```

## How the runtime uses it

At startup the proxy:

1. Loads TOML + environment overrides.
2. Loads and validates the JSON config.
3. Merges JSON providers/models into the runtime config:
   - the effective provider's `base_url` and `api_key` become the upstream
     provider settings;
   - each enabled model becomes a model alias (alias → model_id);
   - the default model becomes the request default.
4. Re-applies environment overrides so they win over JSON.

The existing request path (model resolution, provider client, streaming, auth,
retry, metrics) is unchanged; it consumes the merged configuration.

**Changes on disk require a restart.** There is no file watcher in this MVP.

## Schema versioning and migration

- An **unsupported newer** `schema_version` is a hard compatibility error; the
  file is **never overwritten**.
- When a migration is introduced later, the original file is backed up, the
  migrated output is validated, and the replacement is atomic.

## File reliability

Writes are atomic and safe:

- The document is validated before writing.
- It is written to a temporary file in the same directory, flushed and synced,
  then renamed over the target.
- The previous file is preserved if the new write fails.
- Parent directories are created when necessary.
- No partial writes or duplicate config files are left behind.

## Security

- The real `config.json` is **never committed** (`.gitignore` excludes it; the
  example schema is tracked).
- On Unix, the file is created with mode `0600` (owner read/write only).
- API keys are collected via **hidden input** (`nvproxy init`,
  `nvproxy provider set-key`) or stdin (`--key-stdin`); they are never echoed,
  logged, placed in command-line arguments, or returned over HTTP.
- `nvproxy config show` and `provider list` redact key values (show `(set)` /
  `(unset)`).

> **Important**: local plaintext JSON storage is an explicitly documented MVP
> choice. Restricting file permissions is **not** encryption. Credential storage
> is isolated behind a small abstraction (`src/storage/store.rs`) so an OS
> keyring backend can be introduced later without touching callers.

## Managing configuration

See `docs/CLI_REFERENCE.md` for the full command list. Quick examples:

```bash
nvproxy init                                  # interactive setup
nvproxy provider add nvidia https://integrate.api.nvidia.com/v1
nvproxy provider set-key nvidia               # hidden prompt
nvproxy model add coding --provider nvidia --model-id meta/llama-3.1-70b-instruct
nvproxy model default coding
nvproxy config show                           # secrets redacted
nvproxy config validate
```