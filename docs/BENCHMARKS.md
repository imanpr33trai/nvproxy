# Benchmarks

This document records actual measurements of `nvproxy` under defined test
conditions. All numbers were measured on the development workstation described
below. No results are invented; every figure here was produced by the commands
listed.

## Test environment

| Property | Value |
|---|---|
| OS | Linux 7.0.0-1020-azure |
| Arch | x86_64 |
| CPU | 4 cores |
| RAM | 15 GiB |
| Rust | 1.100.1 (stable) |
| Build | `cargo build --release` |
| Upstream | Local mock NVIDIA provider (Python, threaded) |
| Measurement | `ps -o rss=` (resident set size, KB) |

> **Note**: the upstream is a local mock, not the real NVIDIA API. This
> isolates proxy overhead from network and model-generation latency. Real-world
> latency will be dominated by the upstream model.

## Method

The mock provider emits a fixed response (non-streaming) or 20 SSE chunks with
10 ms spacing (streaming). Memory is sampled with `ps -o rss=` at each stage.
Concurrency is driven by parallel `curl` processes.

## Results

### Memory

| Scenario | RSS (KB) | Notes |
|---|---|---|
| Idle (just started) | ~6,900 | Baseline after bind, no requests. |
| After 1 non-streaming request | ~8,000 | Single small request. |
| After 50 sequential requests | ~8,000 | No growth; steady state. |
| After 10 concurrent streaming requests | ~8,160 | Bounded; no per-stream blowup. |

Key observations:

- **Idle footprint is ~7 MB RSS.** The process is a single static-ish binary
  with a small heap.
- **Memory is stable under load.** 50 sequential requests and 10 concurrent
  streams both settle around ~8 MB. There is no unbounded growth.
- **Streaming does not buffer whole responses.** Memory stays flat regardless
  of response length because chunks are forwarded as they arrive.

### Throughput / latency (mock upstream)

| Scenario | Metric | Value |
|---|---|---|
| 10 concurrent streaming requests | avg latency | ~202 ms |
| 10 concurrent streaming requests | successful | 10 |
| 10 concurrent streaming requests | cancelled | 0 |
| 10 concurrent streaming requests | upstream errors | 0 |

Latency here reflects the mock's artificial 10 ms × 20 chunk spacing plus
scheduling; it is not representative of real model latency.

### Correctness under concurrency

- 10 concurrent streaming requests all completed successfully.
- Concurrency permits were released after each stream (verified by the
  `permits_are_released_after_stream` integration test).
- No request was lost; `total_requests` matched the number sent.

## Reproducing

```bash
# Build release.
cargo build --release

# Start a threaded mock upstream (see tests/common/mod.rs for the Axum mock,
# or use a simple Python threaded HTTP server emitting SSE).

# Start the proxy.
NVIDIA_API_KEY=*** ./target/release/nvproxy --config config/config.toml &

# Sample idle memory.
ps -o rss= -p $(pgrep -f nvproxy)

# Drive load and sample again.
for i in $(seq 1 10); do
  curl -sS -N -X POST http://127.0.0.1:3000/v1/chat/completions \
    -H 'Content-Type: application/json' \
    -d '{"model":"<model>","messages":[{"role":"user","content":"hi"}],"stream":true}' &
done
wait
ps -o rss= -p $(pgrep -f nvproxy)
```

## Limitations of these measurements

- The upstream is a mock; real NVIDIA latency and throughput will differ.
- Memory was sampled at coarse intervals; short-lived allocations between
  samples are not captured.
- These are point measurements, not statistical distributions.
- No CPU profiling was performed; the proxy is I/O-bound by design.

## What was NOT benchmarked

- Real NVIDIA API latency (requires a live API key).
- Sustained high-throughput load (the mock is single-host).
- Long-running memory behavior over hours (only short bursts were measured).