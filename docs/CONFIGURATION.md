# Configuration

`nvproxy` is configured with a TOML file and environment variables. Environment
variables override TOML values. Secrets are always read from the environment,
never stored in the TOML file.

## Configuration file

By default `nvproxy` looks for `config/config.toml` relative to the working
directory. You can point at a specific file:

```bash
nvproxy --config /path/to/config.toml
```

To see the resolved configuration (without secrets):

```bash
nvproxy --print-config
```

## Full option reference

### `[server]`

| Option | Type | Default | Description |
|---|---|---|---|
| `host` | string | `127.0.0.1` | Bind address. |
| `port` | u16 | `3000` | Bind port. |
| `max_concurrent_requests` | usize | `16` | Maximum in-flight requests (semaphore permits). |
| `max_request_body_bytes` | usize | `10485760` (10 MiB) | Maximum incoming request body size. |
| `overload_timeout_ms` | u64 | `1000` | How long to wait for a concurrency permit before returning 503. |
| `request_timeout_ms` | u64 | `120000` | Total timeout for a non-streaming upstream request. |
| `stream_idle_timeout_ms` | u64 | `300000` | Timeout waiting for a streaming response to begin. |
| `allow_insecure_bind` | bool | `false` | Allow non-loopback bind without authentication. Unsafe. |

### `[provider.nvidia]`

| Option | Type | Default | Description |
|---|---|---|---|
| `base_url` | string | `https://integrate.api.nvidia.com/v1` | NVIDIA API base URL. |
| `chat_completions_url` | string | (none) | Optional explicit chat-completions URL override. |
| `api_key_env` | string | `NVIDIA_API_KEY` | Name of the env var holding the NVIDIA API key. |
| `connect_timeout_ms` | u64 | `10000` | TCP connect timeout to the upstream. |

### `[auth]`

| Option | Type | Default | Description |
|---|---|---|---|
| `enabled` | bool | `true` | Require `Authorization: Bearer <key>` on protected paths. |
| `api_key_env` | string | `PROXY_API_KEY` | Name of the env var holding the proxy API key. |

### `[retry]`

| Option | Type | Default | Description |
|---|---|---|---|
| `enabled` | bool | `false` | Enable retries. Disabled by default. |
| `max_attempts` | usize | `2` | Maximum attempts (including the first). |
| `retry_429` | bool | `true` | Retry on HTTP 429. |
| `retry_502` | bool | `true` | Retry on HTTP 502. |
| `retry_503` | bool | `true` | Retry on HTTP 503. |
| `retry_504` | bool | `true` | Retry on HTTP 504. |
| `max_elapsed_ms` | u64 | `30000` | Total time budget for retries. |

### `[models]`

| Option | Type | Default | Description |
|---|---|---|---|
| `default` | string | (none) | Default upstream model when a request omits `model`. |
| `strict` | bool | `false` | Reject requests whose model is not a known alias/default/discovered model. |
| `aliases` | table | (empty) | Alias → upstream model id mapping. |

### `[models.discovery]`

Dynamic NVIDIA model discovery. When enabled, nvproxy fetches the upstream
`GET /models` list, caches it with a TTL, and includes it in `GET /v1/models`
and strict-mode model validation. The cache is refreshed lazily on access (no
background task); concurrent requests share a single upstream refresh, and a
failed refresh retains the last good catalogue.

| Option | Type | Default | Description |
|---|---|---|---|
| `enabled` | bool | `true` | Fetch and serve the live NVIDIA model list. |
| `ttl_secs` | integer | `600` | How long a cache entry stays fresh, in seconds. |
| `timeout_ms` | integer | `10000` | Timeout for a single upstream fetch, in ms. |

```toml
[models.discovery]
enabled = true
ttl_secs = 600
timeout_ms = 10000
```

The discovery fetch uses a dedicated HTTP client with redirects disabled so the
provider credential is never forwarded across a redirect.

### `[logging]`

| Option | Type | Default | Description |
|---|---|---|---|
| `level` | string | `info` | Tracing log level (`error`, `warn`, `info`, `debug`, `trace`). |
| `format` | string | `pretty` | `pretty` or `json`. |

## Environment variables

nvproxy automatically reads its API keys from the process environment. You do
**not** have to put them in a config file — exporting them in your shell (or a
`.env` file in the working directory, which nvproxy loads on startup) is enough.

| Variable | Overrides | Description |
|---|---|---|
| `NVIDIA_API_KEY` | `provider.nvidia.api_key` | The NVIDIA API key. Read automatically from the environment. |
| `PROXY_API_KEY` | `auth.api_key` | The local proxy API key. Read automatically from the environment. |
| `NVPROXY_HOST` | `server.host` | Bind host. |
| `NVPROXY_PORT` | `server.port` | Bind port. |
| `NVIDIA_BASE_URL` | `provider.nvidia.base_url` | Upstream base URL. |
| `NVIDIA_CHAT_COMPLETIONS_URL` | `provider.nvidia.chat_completions_url` | Explicit chat URL. |
| `NVIDIA_API_KEY_ENV` | `provider.nvidia.api_key_env` | Env var name for the NVIDIA key (default `NVIDIA_API_KEY`). |
| `PROXY_API_KEY_ENV` | `auth.api_key_env` | Env var name for the proxy key (default `PROXY_API_KEY`). |
| `NVPROXY_AUTH_ENABLED` | `auth.enabled` | Enable/disable auth. |
| `NVPROXY_MAX_CONCURRENT_REQUESTS` | `server.max_concurrent_requests` | Concurrency limit. |
| `NVPROXY_MAX_REQUEST_BODY_BYTES` | `server.max_request_body_bytes` | Body limit. |
| `NVPROXY_LOG_LEVEL` | `logging.level` | Log level |
| `NVPROXY_MODEL_DISCOVERY_ENABLED` | `models.discovery.enabled` | Enable/disable dynamic model discovery. |
| `NVPROXY_MODEL_DISCOVERY_TTL_SECS` | `models.discovery.ttl_secs` | Model cache TTL in seconds. |

### Where the keys come from (precedence)

Each key is resolved from the first source that provides a non-empty value:

1. The dedicated environment variable (`NVIDIA_API_KEY`, `PROXY_API_KEY`).
2. The environment variable named by `api_key_env` (if you renamed it).
3. The persistent JSON config (`~/.config/nvproxy/config.json`) — the
   provider `api_key` / `settings.proxy_api_key`.

**The environment wins over the config file.** If you `export NVIDIA_API_KEY=...`
(or have it in a `.env`), that value is used even when the JSON config stores a
different (or empty) key. To see which source is actually in effect, check the
startup log or `nvproxy --print-config`:

```bash
nvproxy --print-config | grep api_key_source
#   nvidia_api_key_source: environment (NVIDIA_API_KEY)
#   proxy_api_key_source: json config
```

The effective **source** is logged; the key **value** never is.

## Validation rules

The configuration is validated at startup. Failures produce clear messages:

- `server.port` must be greater than 0.
- `server.max_concurrent_requests` must be at least 1.
- `server.max_request_body_bytes` must be greater than 0.
- A non-loopback bind without authentication is rejected unless
  `server.allow_insecure_bind = true`.
- If `auth.enabled = true`, the proxy API key env var must be set.
- If `retry.enabled = true`, `retry.max_attempts` must be at least 1.
- Model alias names and targets must not be empty.

## Examples

### Local development (no auth)

```toml
[server]
host = "127.0.0.1"
port = 3000

[auth]
enabled = false

[models]
default = "meta/llama-3.1-70b-instruct"
```

```bash
NVIDIA_API_KEY=*** cargo run --release
```

### Local with auth

```toml
[auth]
enabled = true
api_key_env = "PROXY_API_KEY"
```

```bash
NVIDIA_API_KEY=*** PROXY_API_KEY=local-de…-key cargo run --release
```

### Custom upstream

```toml
[provider.nvidia]
base_url = "https://my-gateway.example.com/v1"
```

## Secrets

Never commit `.env`. Use `.env.example` as a template. The proxy never logs,
prints, or returns secrets. `--print-config` shows whether keys are configured
but never their values.