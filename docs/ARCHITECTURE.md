# Architecture

This document explains the request lifecycle, module boundaries, streaming
design, shared state, concurrency management, and cancellation.

## Request lifecycle

A request to `POST /v1/chat/completions` flows through these stages:

```mermaid
flowchart TD
    A[Client request] --> B[request_id middleware]
    B --> C[auth middleware]
    C --> D{public path?}
    D -- yes --> E[handler]
    D -- no --> F{valid bearer?}
    F -- no --> G[401 error]
    F -- yes --> E
    E --> H[body_limit middleware]
    H --> I{body <= limit?}
    I -- no --> J[413 error]
    I -- yes --> K[chat handler]
    K --> L{permit available?}
    L -- no --> M[503 overloaded]
    L -- yes --> N[parse + normalize via adapter]
    N --> O{stream?}
    O -- no --> P[forward non-streaming]
    O -- yes --> Q[forward streaming]
    P --> R[return JSON]
    Q --> S[pipe SSE chunks]
```

1. **Request ID**: every request gets an `X-Request-Id` (from the client or a
   fresh UUID), echoed back in the response.
2. **Authentication**: protected paths require a valid `Authorization: Bearer
   <proxy-key>` header, compared in constant time. Public paths (`/health`,
   `/ready`, `/metrics`) are exempt.
3. **Body limit**: the request body is collected with a hard cap
   (`max_request_body_bytes`); oversized bodies are rejected with 413 before the
   handler runs.
4. **Concurrency**: a Tokio semaphore permit is acquired with a bounded wait
   (`overload_timeout_ms`); if none is available, 503 is returned.
5. **Normalization**: the OpenAI adapter resolves the model alias, validates the
   request, and produces the outbound body while preserving unknown fields.
6. **Forwarding**: the NVIDIA client builds an authenticated request (stripping
   hop-by-hop and credential headers from the incoming request) and dispatches
   it.
7. **Response**: non-streaming responses are returned as JSON with sanitized
   upstream headers; streaming responses are piped chunk-by-chunk.

## Module boundaries

The codebase enforces these boundaries (per the project spec):

- **HTTP routes** (`src/routes/`) contain no provider-specific conversion logic.
  They orchestrate: parse → normalize → dispatch → respond.
- **Protocol adapters** (`src/adapters/`) translate incoming protocols into the
  internal representation. They perform **no network requests**.
- **Provider adapters** (`src/providers/`) talk to NVIDIA. They do **not** depend
  on route handlers.
- **Streaming logic** (`src/providers/nvidia/streaming.rs`) is reusable and
  independent of any specific route.
- **Configuration** (`src/config/`) is centralized: one `Config` struct, loaded
  from TOML + env, validated once at startup.
- **Authentication** (`src/middleware/auth.rs`) is a reusable middleware.
- **Error handling** (`src/errors.rs`) has one error type with a consistent
  OpenAI-compatible representation.
- **Application state** (`src/state.rs`) is shared safely via `Arc`.

## Protocol adapter design

Adapters implement the `ProtocolAdapter` trait (`src/adapters/traits.rs`):

```rust
pub trait ProtocolAdapter: Send + Sync {
    fn protocol(&self) -> &'static str;
    fn normalize(&self, body: Value) -> Result<NormalizedRequest, Error>;
}
```

`NormalizedRequest` carries the resolved upstream model, the streaming flag, and
the outbound body. The OpenAI Chat Completions adapter
(`src/adapters/openai/chat.rs`) is the only fully implemented adapter. The
Responses and Anthropic adapters are explicit stubs that return an error rather
than pretending to support a protocol they cannot handle.

Adding a new protocol means: implement `ProtocolAdapter`, register its route,
and add a test suite. It does not touch the provider or the OpenAI path.

## NVIDIA provider integration

`src/providers/nvidia/`:

- `client.rs`: URL construction (avoiding duplicated `/v1` segments and trailing
  slashes), auth injection, request dispatch, response handling.
- `request.rs`: model alias resolution and field-preserving request building.
  Unknown JSON fields are preserved verbatim; only `model` is transformed.
- `response.rs`: minimal typed parsing of chat completions (the raw JSON is kept
  for pass-through fidelity).
- `streaming.rs`: an SSE event reassembler (`SseBuffer`) for adapters that need
  to transform events. The OpenAI-to-OpenAI path does **not** use it; it streams
  raw bytes.

## Streaming architecture

Streaming is the highest-priority path. The design:

1. The upstream request is sent with `stream: true`.
2. The response status is checked **before** committing to streaming (an error
   status is drained and returned as a normal JSON error).
3. `response.bytes_stream()` yields each transport chunk as it arrives.
4. Chunks are mapped into Axum's streaming body via `Body::from_stream`.
5. The stream is wrapped in a `GuardedStream` that owns both the `RequestGuard`
   (metrics) and the concurrency permit, so both are released exactly when the
   stream completes or is cancelled.

Key properties:

- **No buffering**: the whole response is never collected. `response.bytes()`
  and `response.text()` are never called on the streaming path.
- **Backpressure**: the async `Stream` + `Body::from_stream` pipeline applies
  backpressure naturally; a slow client slows the upstream read.
- **Order preservation**: chunks are forwarded in arrival order.
- **Cancellation**: when a client disconnects, the response body is dropped,
  which drops the `GuardedStream`, which drops the underlying stream and the
  reqwest response — cancelling the upstream request.
- **Permit lifetime**: the concurrency permit lives for the entire stream, not
  just until the handler returns.

The SSE framing is preserved byte-for-byte for the OpenAI path. The `SseBuffer`
helper (used only by future adapters) correctly reassembles events from arbitrary
transport chunks, handling split events, multiple events per chunk, and
`[DONE]`.

## Shared application state

`AppState` (`src/state.rs`) is `Clone` and holds:

- `config: Arc<Config>` — immutable after startup.
- `http_client: reqwest::Client` — one shared, pooled client.
- `semaphore: Arc<Semaphore>` — the concurrency limit.
- `metrics: Arc<Metrics>` — atomic counters.

It is inserted into the router via `.with_state()` and passed to middleware via
`from_fn_with_state`.

## Concurrency management

- A `tokio::sync::Semaphore` with `max_concurrent_requests` permits.
- `acquire_permit()` waits up to `overload_timeout_ms`; on timeout, 503 is
  returned and the request is counted as rejected.
- Permits are held for the full request lifetime, including streaming.
- `RequestGuard` tracks active requests and records outcome (success/failure/
  cancellation) and latency.

## Cancellation

- Client disconnects drop the response body, which drops the stream and the
  upstream connection.
- The `RequestGuard`'s `Drop` impl records a cancellation if the guard is
  dropped without an explicit `success()`/`failure()` call.
- Graceful shutdown uses a `watch` channel triggered by SIGTERM/SIGINT; the
  server stops accepting new connections and drains in-flight requests.