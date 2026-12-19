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
nvproxy config {show,path,validate}
nvproxy provider {list,add,set-key,set-url,remove,enable,disable}
nvproxy model {list,add,set,remove,default,enable,disable}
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