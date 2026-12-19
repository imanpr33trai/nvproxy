# Implementation Plan

This document records the plan, technical risks, and phase checklist for
`nvproxy`. It was written at the start of implementation (Phase 0) and is
updated as phases complete. See `IMPLEMENTATION_STATUS.md` for current state.

## Repository inspection (Phase 0)

The working directory contained a minimal scaffold:

- `Cargo.toml` — package `nvproxy`, edition 2024, no dependencies.
- `src/main.rs` — `fn main() { println!("Hello, world!"); }`.
- `.gitignore` — `/target`.
- Git repository with no commits.

This is a **new project**, not an existing implementation. There was no
existing code to reuse beyond the package name and edition. The scaffold was
kept (package name, edition, gitignore) and built upon.

## Architecture decisions

These follow the project spec and are fixed unless a technical limitation
forces a documented adjustment:

| Area | Decision |
|---|---|
| Language | Rust, edition 2024 |
| Async runtime | Tokio (multi-thread) |
| HTTP server | Axum 0.8 |
| HTTP client | Reqwest 0.12 (rustls, stream feature) |
| Serialization | Serde + serde_json |
| Configuration | TOML + environment variables |
| Logging | tracing + tracing-subscriber |
| Error handling | thiserror |
| Architecture | Modular monolith |
| Deployment | Single executable |
| Database / cache / broker | None |
| Default port | 3000 |
| Default bind | 127.0.0.1 |
| Upstream | NVIDIA OpenAI Chat Completions |
| Transport | HTTP + SSE |

Dependency versions are pinned through `Cargo.lock`.

## Technical risks

1. **Streaming correctness**: transport chunk boundaries do not align with SSE
   event boundaries. Mitigation: the OpenAI path streams raw bytes (no parsing);
   the `SseBuffer` helper handles reassembly for future adapters and is unit
   tested against split/multi-event cases.

2. **Concurrency permit lifetime**: a permit acquired in the handler is dropped
   when the handler returns, but a streaming response outlives the handler.
   Mitigation: the permit is moved into a `GuardedStream` that owns it for the
   stream's lifetime, released exactly on completion or cancellation.

3. **Credential leakage**: the client's proxy key must never reach NVIDIA, and
   the NVIDIA key must never reach the client or logs. Mitigation: incoming
   `Authorization` is stripped and replaced; response headers are filtered;
   error bodies are sanitized; secrets are never logged.

4. **Non-loopback exposure**: an unauthenticated proxy on a public interface is
   a security hole. Mitigation: startup validation refuses non-loopback binds
   without auth unless explicitly overridden.

5. **Dependency compatibility**: Axum 0.8 / Reqwest 0.12 / Tokio 1.x must be
   mutually compatible. Mitigation: versions chosen from the local registry
   cache and verified by a clean `cargo check` + full test run.

6. **Retry duplicate-generation**: retrying a generation request that reached
   the provider may produce a second completion. Mitigation: retries are
   disabled by default and documented.

## Phase checklist

- [x] **Phase 0** — Repository inspection and planning.
- [x] **Phase 1** — Project foundation (config, state, health, shutdown, server).
- [x] **Phase 2** — Authentication and HTTP infrastructure (auth, request ID,
      body limits, shared client, semaphore, header filtering, errors).
- [x] **Phase 3** — NVIDIA provider adapter (URL construction, auth injection,
      model mapping, request normalization, response handling).
- [x] **Phase 4** — OpenAI Chat Completions (route, models endpoint, validation,
      error responses).
- [x] **Phase 5** — Streaming (incremental forwarding, backpressure, cancellation,
      permit lifetime, SSE framing).
- [ ] **Phase 6** — Advanced agent protocol adapters (Responses, Anthropic).
      *Not started; stubs return explicit errors.*
- [x] **Phase 7** — Reliability (retry logic implemented and tested; disabled by
      default; timeout policy in place).
- [x] **Phase 8** — Metrics and observability (`/metrics`, atomic counters).
- [ ] **Phase 9** — Agent compatibility testing with real clients.
      *Not performed; no real agents available in this environment.*
- [x] **Phase 10** — Performance and low-memory validation (see BENCHMARKS.md).
- [x] **Phase 11** — Final production readiness (fmt, clippy, tests, release
      build, documentation).

## Verification commands

```bash
cargo fmt --check
cargo check --all-targets --all-features
cargo test --all-targets
cargo clippy --all-targets --all-features -- -D warnings
cargo build --release
```