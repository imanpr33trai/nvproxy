# Security

This document describes the security model: client authentication, NVIDIA
credential isolation, header filtering, logging and redaction, binding
restrictions, and known limitations.

## Client authentication

- Protected endpoints require `Authorization: Bearer <proxy-key>`.
- The comparison is **constant-time** to avoid timing side channels.
- Invalid or missing credentials return `401` with a generic message that does
  not reveal the configured key.
- Public endpoints (`/health`, `/ready`, `/metrics`) are exempt.
- Authentication can be disabled, but **only** for loopback binds (see below).

## Binding restrictions

The proxy **refuses** to bind a non-loopback address (`0.0.0.0`, a LAN IP, etc.)
without authentication, unless `server.allow_insecure_bind = true` is set
explicitly. This prevents accidentally exposing an unauthenticated proxy to the
network.

Loopback addresses considered safe: `127.0.0.1`, `::1`, `localhost`.

## NVIDIA credential isolation

- The NVIDIA API key is read from the environment (the variable named by
  `provider.nvidia.api_key_env`, default `NVIDIA_API_KEY`). Exporting
  `NVIDIA_API_KEY` in your shell (or placing it in a `.env` file in the working
  directory) is picked up automatically — no config file edit required. The
  environment takes precedence over a key stored in the JSON config.
- It is **never**:
  - hardcoded,
  - committed to the repository,
  - printed in logs or `--print-config`,
  - returned in any response,
  - included in tracing spans,
  - exposed through `/metrics`, `/health`, or `/ready`.
- Only the key **source** (e.g. `environment (NVIDIA_API_KEY)` or `json config`)
  is logged — never the value — so an environment override is visible without
  leaking the secret. Check it with `nvproxy --print-config | grep api_key_source`.
- The client's **local proxy key is never forwarded** to NVIDIA. The incoming
  `Authorization` header is stripped and replaced with a fresh upstream
  `Authorization: Bearer <nvidia-key>`.

## Header filtering

### Incoming request headers

Before forwarding to NVIDIA, the proxy strips:

- `Authorization` (the client's local credential),
- `Host`, `Connection`, `Transfer-Encoding`, `Keep-Alive`,
- `Proxy-Authorize`, `Proxy-Authenticate`, `TE`, `Trailer`, `Upgrade`,
- `Content-Length` (recomputed),
- `X-Request-Id`, `X-Forwarded-For`, `X-Forwarded-Host`, `X-Forwarded-Proto`,
- any header containing `authorization`, `api-key`, or `api_key`.

All other headers are forwarded. The required upstream headers
(`Authorization`, `Content-Type`, `Accept`) are applied last so they always win.

### Upstream response headers

Before returning to the client, the proxy strips hop-by-hop headers
(`Connection`, `Transfer-Encoding`, `Keep-Alive`, `TE`, `Trailer`, `Upgrade`),
`Server`, `X-Powered-By`, and any credential-like header
(`Authorization`, `api-key`, `api_key`).

## Logging and redaction

- Request logs include the request ID, method, route, status, duration, and
  streaming flag — never prompt/completion contents, authorization headers, or
  API keys.
- Error messages are sanitized: upstream error bodies are trimmed and dropped if
  they look like they contain credentials.
- `--print-config` shows whether keys are configured but never their values.

## Error response redaction

Error responses never include:

- stack traces,
- API keys,
- request headers,
- private upstream information.

Upstream error bodies are surfaced only when short and credential-free.

## Known security limitations

- **TLS**: the proxy uses `rustls` with webpki roots for upstream TLS. It does
  not perform certificate pinning.
- **No rate limiting** beyond the concurrency semaphore. A determined client can
  still consume all permits.
- **No request signing or audit log** of who used which model.
- **Retry duplicate-generation risk**: if retries are enabled and a request
  reaches NVIDIA but the response is lost, a retry may generate a second
  completion. Retries are disabled by default for this reason.
- **Local trust model**: the proxy assumes the local network is trusted. It is
  designed for localhost use; exposing it requires authentication and ideally a
  reverse proxy with TLS.