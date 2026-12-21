# CLI Reference

Complete reference for the `nvproxy` command-line interface.

## Global options

| Option | Description |
|---|---|
| `-c, --config <PATH>` | Path to a TOML configuration file (server settings). |
| `--json-config <PATH>` | Path to the persistent JSON configuration file. |
| `--print-config` | Print the resolved configuration (without secrets) and exit. |
| `-h, --help` | Print help. |
| `-V, --version` | Print version. |

With **no subcommand**, `nvproxy` starts the server.

## Command overview

```text
nvproxy init
nvproxy config {show,path,validate,set-proxy-key}
nvproxy provider {list,add,set-key,set-url,remove,enable,disable}
nvproxy model {list,add,set,remove,default,enable,disable,sync,map-anthropic}
nvproxy claude configure
nvproxy antigravity configure
nvproxy codex configure
```

## `nvproxy init`

Interactive first-time setup.

Flow:

1. Detects whether a configuration already exists.
2. Asks for the provider name and base URL.
3. Collects the upstream API key using **hidden input** (never echoed).
4. Asks for a default model id and a friendly alias (an Anthropic-facing model
   id is derived automatically for Claude Code discovery).
5. Asks for the **local proxy API key** that agents present to nvproxy. Leave it
   blank to generate a secure random key.
6. Validates and persists the configuration.
7. Prints a safe summary (secrets redacted) and the agent connection settings.

```bash
nvproxy init
```

After `init`, start the server with `nvproxy` and point your agents at it using
the proxy API key generated (or chosen) during init.

## `nvproxy config`

### `config show`

Print the current configuration with API keys redacted.

```bash
nvproxy config show
```

### `config path`

Print the configuration file path.

```bash
nvproxy config path
# ~/.config/nvproxy/config.json
```

### `config validate`

Validate the configuration file (schema version + referential integrity).

```bash
nvproxy config validate
```

### `config set-proxy-key`

Set the local proxy API key that agents must present to authenticate to nvproxy.
This is the key you use as your agent's API key / auth token (not the NVIDIA
key). Entered via a hidden prompt, or from stdin with `--key-stdin`.

```bash
nvproxy config set-proxy-key
echo "my-key" | nvproxy config set-proxy-key --key-stdin
```

`nvproxy init` sets this automatically (generating a secure random key if you
leave the prompt blank), so you normally do not need this command unless you want
to change the key later.

## `nvproxy provider`

### `provider list`

List configured providers (keys shown as `(set)`/`(unset)`).

```bash
nvproxy provider list
```

### `provider add <NAME> <BASE_URL>`

Add a provider.

```bash
nvproxy provider add nvidia https://integrate.api.nvidia.com/v1
nvproxy provider add myprov https://example.com/v1 --display-name "My Provider"
```

Adding a duplicate name is rejected.

### `provider set-key <NAME>`

Set a provider's API key via a hidden prompt.

```bash
nvproxy provider set-key nvidia
```

Read from stdin instead (for scripting; avoid leaking into shell history):

```bash
echo "$NVIDIA_API_KEY" | nvproxy provider set-key nvidia --key-stdin
```

### `provider set-url <NAME> <URL>`

Update a provider's base URL.

```bash
nvproxy provider set-url nvidia https://integrate.api.nvidia.com/v1
```

### `provider remove <NAME>`

Remove a provider. **Refuses** if any model references it (lists the dependent
models); remove or reassign those first.

```bash
nvproxy provider remove nvidia
```

### `provider enable <NAME>` / `provider disable <NAME>`

Enable or disable a provider. Disabled providers are not used for new requests.

```bash
nvproxy provider disable nvidia
nvproxy provider enable nvidia
```

## `nvproxy model`

### `model list`

List configured models.

```bash
nvproxy model list
# coding  provider=nvidia  model_id=meta/llama-3.1-70b-instruct  enabled=true  default=true
```

### `model add <ALIAS> --provider <P> --model-id <ID>`

Add a model alias.

```bash
nvproxy model add coding --provider nvidia --model-id meta/llama-3.1-70b-instruct --description "Coding model"
```

Validation:

- alias must not be empty;
- `--model-id` must not be empty;
- `--provider` must exist;
- duplicate aliases are rejected (use `model set` to update).

### `model set <ALIAS>`

Update an existing model.

```bash
nvproxy model set coding --model-id meta/llama-3.1-405b-instruct
nvproxy model set coding --provider otherprov --description "new desc"
```

### `model remove <ALIAS>`

Remove a model. Clears the default if it was the default.

```bash
nvproxy model remove coding
```

### `model default <ALIAS>`

Set the default model. The model must exist and be enabled.

```bash
nvproxy model default coding
```

### `model enable <ALIAS>` / `model disable <ALIAS>`

Enable or disable a model. Disabling the default clears the default.

```bash
nvproxy model disable fast
nvproxy model enable fast
```

### `model sync`

Refresh the discovered NVIDIA model catalogue and report changes. Shows how
many models were discovered, how many are new, how many configured models are
no longer present upstream, and how many mappings exist. Configured mappings
are never created or removed automatically.

```bash
nvproxy model sync
```

```text
NVIDIA model catalogue refresh: succeeded
  discovered models:        42
  new model ids:            3
  configured models no longer present upstream: 0
  configured mappings:      2
```

### `model map-anthropic`

Interactively map a discovered NVIDIA model to an Anthropic model slot
(Opus/Sonnet/Haiku/custom), persisting an `anthropic_model_id` so Claude Code
can discover it. The resulting id contains `claude`/`anthropic` so it passes
Claude Code's gateway discovery filter.

```bash
# Interactive:
nvproxy model map-anthropic

# Non-interactive (scriptable):
nvproxy model map-anthropic --non-interactive \
  --nvidia-model qwen/qwen4-35b-a3b --slot sonnet

# Preview without writing:
nvproxy model map-anthropic --non-interactive \
  --nvidia-model qwen/qwen4-35b-a3b --slot sonnet --dry-run
```

## `nvproxy claude`

### `claude configure`

Point Claude Code at the local nvproxy gateway by merging the gateway settings
into Claude Code's `settings.json`. The existing file is read strictly,
unrelated settings are preserved, a timestamped backup is created before
modifying, and the write is atomic with owner-only permissions.

```bash
nvproxy claude configure --base-url http://127.0.0.1:3000 \
  --override-model claude-sonnet-5-5 --to-alias nvproxy-claude-sonnet
```

Options:

- `--base-url <URL>` — gateway root (no `/v1`; a trailing `/v1` is stripped).
  Defaults to the configured server host/port.
- `--override-model <CLAUDE_ID> --to-alias <ALIAS>` — pin a Claude model slot
  to an nvproxy Anthropic alias via `modelOverrides`.
- `--write-auth-token` — write the local proxy key to `env.ANTHROPIC_AUTH_TOKEN`
  (requires explicit confirmation; warns that the file holds a plaintext
  credential). Never logged.
- `--settings-path <PATH>` — explicit settings file (default: resolved Claude
  config dir, honoring `CLAUDE_CONFIG_DIR`).
- `--dry-run` — preview the changes without writing.

The written settings merge `env.ANTHROPIC_BASE_URL`,
`env.CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY=1`, optional
`env.ANTHROPIC_AUTH_TOKEN`, and `modelOverrides`. Malformed existing JSON is
never overwritten.

Verify afterwards with `claude --debug`, then `/status` and `/model` inside
Claude Code.

## `nvproxy antigravity`

### `antigravity configure`

Point the Antigravity CLI (`agy`) at the local nvproxy Gemini gateway by merging
the gateway settings into `~/.gemini/antigravity-cli/settings.json`. The existing
file is read strictly, unrelated settings **and existing custom models** are
preserved, a timestamped backup is created before modifying, and the write is
atomic with owner-only permissions.

```bash
nvproxy antigravity configure --model qwen/qwen4-35b-a3b
```

Options:

- `--model <MODEL_ID>` — register an NVIDIA model id as an Antigravity custom
  model (repeatable). The id is the **plain** upstream model nvproxy resolves.
  When omitted, nvproxy offers your configured + discovered models (requires a
  reachable provider). Each is registered under a generated `nvproxy-<slug>` key
  selectable via `agy --model <key>` or `/model`.
- `--base-url <URL>` — gateway root (no `/v1beta`). Defaults to the configured
  server host/port.
- `--settings-path <PATH>` — explicit settings file (default:
  `~/.gemini/antigravity-cli/settings.json`).
- `--dry-run` — preview the changes without writing.

The written settings merge `modelProvider: "gemini"` and
`customModelsConfig.customModels`. Credentials are **not** written — the user
supplies `GEMINI_API_KEY` (the local proxy key) and `GOOGLE_GEMINI_BASE_URL` as
environment variables.

> Antigravity CLI expects the `modelName` to be the plain upstream id, not a
> `gemini-api://<base>/models/<id>` URI (which it passes through verbatim and
> 404s). The endpoint host comes from `GOOGLE_GEMINI_BASE_URL`.

Verify afterwards with `agy models` (the registered models appear under their
`NVProxy <model-id>` label), then select one with `/model`. See
`docs/ANTIGRAVITY_SETUP.md`.

## `nvproxy codex`

### `codex configure`

Points the OpenAI Codex CLI at the local nvproxy Responses gateway by safely
writing `~/.codex/config.toml` (or `$CODEX_HOME/config.toml`).

```text
nvproxy codex configure [--base-url URL] [--model MODEL_ID]
                        [--provider-id nvproxy] [--env-key NVPROXY_API_KEY]
                        [--config-path PATH] [--dry-run]
```

- `--base-url` — gateway base URL including `/v1` (Codex appends only
  `/responses`). Defaults to the configured server address.
- `--model` — the model slug Codex selects (an nvproxy alias or NVIDIA model
  id). Defaults to the configured default model.
- `--provider-id` — provider table id (default `nvproxy`).
- `--env-key` — environment variable holding the local proxy key (default
  `NVPROXY_API_KEY`). The key itself is never written to the file.
- `--config-path` — explicit config.toml path.
- `--dry-run` — preview without writing.

The command merges a `[model_providers.<id>]` table with
`wire_api = "responses"`, the `base_url`, and `env_key`, and sets the top-level
`model` / `model_provider` selection keys. It backs up the existing file,
preserves unrelated settings and other providers, writes atomically with
owner-only permissions, and refuses to overwrite malformed TOML.

Set the proxy key environment variable afterwards (never the NVIDIA key):

```bash
export NVPROXY_API_KEY="<your-nvproxy-proxy-key>"
codex exec "say hello in one word"
```

See `docs/CODEX_COMPATIBILITY.md`.

## Exit codes

- `0` — success.
- `1` — error (message printed to stderr).
- Non-zero from clap — invalid arguments.

## Security notes

- API keys are never accepted as positional arguments that would leak into
  shell history or process listings; use hidden input or `--key-stdin`.
- Keys are never printed, logged, or included in `config show` / `provider list`
  output.
- See `docs/SECURITY.md` and `docs/JSON_CONFIGURATION.md`.