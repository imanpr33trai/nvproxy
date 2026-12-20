# Antigravity CLI Setup

This guide configures the **Antigravity CLI** (`agy`) to use the local nvproxy
gateway as its Gemini-compatible endpoint.

> **Scope:** this targets the Antigravity **CLI** (`agy`). The Antigravity
> **desktop application** does not currently support a custom Gemini endpoint
> URL — `GOOGLE_GEMINI_BASE_URL` does **not** redirect the desktop app. Do not
> configure the desktop app expecting it to talk to nvproxy.

## How Antigravity connects

Antigravity CLI reads two things:

1. **`~/.gemini/antigravity-cli/settings.json`** — must set
   `"modelProvider": "gemini"` to use the Gemini API-key mode.
2. **Environment variables** — the credential and endpoint:
   - `GEMINI_API_KEY` — the **local nvproxy proxy key** (NOT the NVIDIA key).
   - `GOOGLE_GEMINI_BASE_URL` — the nvproxy server root (no `/v1beta`).

nvproxy then injects the real NVIDIA credential on egress. The NVIDIA key never
leaves the proxy.

## Setup

### 1. Configure the settings file

```bash
nvproxy antigravity configure --model qwen/qwen4-35b-a3b
```

This sets `"modelProvider": "gemini"` in
`~/.gemini/antigravity-cli/settings.json` **and registers the NVIDIA model(s)**
under `customModelsConfig.customModels` so `agy` can select them. It:

- Reads and strictly parses the existing file (malformed JSON is never
  overwritten).
- Preserves all unrelated settings **and any existing custom models** (only the
  supplied keys are added/updated).
- Creates a timestamped backup before modifying.
- Writes atomically with owner-only permissions.
- Never writes credentials into the settings file.
- Shows a preview and asks for confirmation before writing.

Pass `--model MODEL_ID` one or more times to register specific NVIDIA models.
When omitted, nvproxy offers your configured + discovered models (requires a
reachable provider). Each model is registered under a generated key
(`nvproxy-<slug>`) that you select with `agy --model <key>` or `/model`.

Use `--dry-run` to preview, or `--settings-path <PATH>` for a non-default
location, or `--base-url <URL>` to override the endpoint.

> **Important — plain model ids only.** Antigravity CLI (v1.6.1) expects the
> `modelName` to be the **plain upstream id** nvproxy resolves (e.g.
> `qwen/qwen4-35b-a3b`). Do **not** wrap it in a `gemini-api://<base>/models/<id>`
> URI — Antigravity passes such a scheme through verbatim as the model id and
> the request 404s. The endpoint host comes from `GOOGLE_GEMINI_BASE_URL`, not
> from the model name.

### 2. Set the environment variables

`GEMINI_API_KEY` must be the **local nvproxy proxy key**. If you have not set
one:

```bash
nvproxy config set-proxy-key
```

Then export the environment variables.

**Bash/Zsh:**

```bash
export GEMINI_API_KEY="<your-nvproxy-proxy-key>"
export GOOGLE_GEMINI_BASE_URL="http://127.0.0.1:3000"
```

**PowerShell:**

```powershell
$env:GEMINI_API_KEY = "<your-nvproxy-proxy-key>"
$env:GOOGLE_GEMINI_BASE_URL = "http://127.0.0.1:3000"
```

`GOOGLE_GEMINI_BASE_URL` must point at the nvproxy **server root** (no
`/v1beta`); the CLI appends the Gemini path itself. Avoid double-appending
`/v1beta`.

### 3. Start nvproxy

```bash
nvproxy
```

### 4. Verify

```bash
# Model listing through the gateway:
curl -sS http://127.0.0.1:3000/v1beta/models \
  -H "x-goog-api-key: $GEMINI_API_KEY"
```

Then run Antigravity:

```bash
agy
```

Select the registered model with `/model` (or start a one-off with
`agy --model nvproxy-<slug>`). The registered models are the NVIDIA-backed
models you passed to `nvproxy antigravity configure --model ...`; they appear in
`agy models` under their `NVProxy <model-id>` label.

You can confirm the registration landed:

```bash
agy models | grep -i nvproxy
```

## Security notes

- `GEMINI_API_KEY` here is the **local proxy key**, not the NVIDIA key. nvproxy
  swaps in the real NVIDIA credential on egress.
- The NVIDIA key is never written to the Antigravity settings file, never sent
  to the client, and never logged.
- The settings file contains no credentials (only `modelProvider`).
- `nvproxy antigravity configure` never modifies shell profiles automatically;
  it prints the export commands for you to run.

## Troubleshooting

- **`agy` says the model/provider is wrong:** confirm
  `settings.json` contains `"modelProvider": "gemini"`.
- **401 from nvproxy:** `GEMINI_API_KEY` does not match the configured proxy
  key. Re-run `nvproxy config set-proxy-key` or check your export.
- **404 / wrong path:** `GOOGLE_GEMINI_BASE_URL` should be the server root
  (e.g. `http://127.0.0.1:3000`), not `.../v1beta`.
- **404 "page not found" for a model:** the model is not registered. Run
  `nvproxy antigravity configure --model <MODEL_ID>` (Antigravity only knows its
  built-in Gemini names plus models registered under
  `customModelsConfig.customModels`). Also ensure the `modelName` is the plain
  upstream id, not a `gemini-api://` URI.
- **Desktop app not working:** expected — the desktop app does not support a
  custom Gemini endpoint. Use the CLI (`agy`).
