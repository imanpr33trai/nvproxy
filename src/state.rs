//! Shared application state.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::config::Config;

/// Lightweight operational metrics using atomic counters.
#[derive(Debug, Default)]
pub struct Metrics {
    pub total_requests: AtomicU64,
    pub successful_requests: AtomicU64,
    pub failed_requests: AtomicU64,
    pub active_requests: AtomicUsize,
    pub rejected_requests: AtomicU64,
    pub upstream_errors: AtomicU64,
    pub streaming_requests: AtomicU64,
    pub cancelled_requests: AtomicU64,
    pub retry_count: AtomicU64,
    /// Sum of request durations in milliseconds (for average computation).
    pub total_latency_ms: AtomicU64,
    /// Count of completed requests contributing to latency (for average).
    pub latency_samples: AtomicU64,
    /// Total input (prompt) tokens reported by upstream usage.
    pub input_tokens: AtomicU64,
    /// Total output (completion) tokens reported by upstream usage.
    pub output_tokens: AtomicU64,
    /// Total reasoning tokens reported by upstream usage (a breakdown of
    /// output, not additional output).
    pub reasoning_tokens: AtomicU64,
    /// Total cached input tokens reported by upstream usage.
    pub cached_input_tokens: AtomicU64,
    /// Total Gemini-protocol requests.
    pub gemini_requests: AtomicU64,
    /// Total Gemini-protocol streaming requests.
    pub gemini_streaming_requests: AtomicU64,
    /// Total Gemini-protocol requests that failed.
    pub gemini_failed_requests: AtomicU64,
    /// Total Gemini-protocol tool-call requests (response contained tool calls).
    pub gemini_tool_call_requests: AtomicU64,
    /// Total Responses-protocol requests.
    pub responses_requests: AtomicU64,
    /// Total Responses-protocol streaming requests.
    pub responses_streaming_requests: AtomicU64,
    /// Total Responses-protocol requests that failed.
    pub responses_failed_requests: AtomicU64,
    /// Total Responses-protocol tool-call requests (response contained tool calls).
    pub responses_tool_call_requests: AtomicU64,
}

impl Metrics {
    pub fn snapshot(&self) -> MetricsSnapshot {
        MetricsSnapshot {
            total_requests: self.total_requests.load(Ordering::Relaxed),
            successful_requests: self.successful_requests.load(Ordering::Relaxed),
            failed_requests: self.failed_requests.load(Ordering::Relaxed),
            active_requests: self.active_requests.load(Ordering::Relaxed),
            rejected_requests: self.rejected_requests.load(Ordering::Relaxed),
            upstream_errors: self.upstream_errors.load(Ordering::Relaxed),
            streaming_requests: self.streaming_requests.load(Ordering::Relaxed),
            cancelled_requests: self.cancelled_requests.load(Ordering::Relaxed),
            retry_count: self.retry_count.load(Ordering::Relaxed),
            avg_latency_ms: {
                let samples = self.latency_samples.load(Ordering::Relaxed);
                self.total_latency_ms.load(Ordering::Relaxed) / samples.max(1)
            },
            input_tokens: self.input_tokens.load(Ordering::Relaxed),
            output_tokens: self.output_tokens.load(Ordering::Relaxed),
            reasoning_tokens: self.reasoning_tokens.load(Ordering::Relaxed),
            cached_input_tokens: self.cached_input_tokens.load(Ordering::Relaxed),
            gemini_requests: self.gemini_requests.load(Ordering::Relaxed),
            gemini_streaming_requests: self.gemini_streaming_requests.load(Ordering::Relaxed),
            gemini_failed_requests: self.gemini_failed_requests.load(Ordering::Relaxed),
            gemini_tool_call_requests: self.gemini_tool_call_requests.load(Ordering::Relaxed),
            responses_requests: self.responses_requests.load(Ordering::Relaxed),
            responses_streaming_requests: self.responses_streaming_requests.load(Ordering::Relaxed),
            responses_failed_requests: self.responses_failed_requests.load(Ordering::Relaxed),
            responses_tool_call_requests: self.responses_tool_call_requests.load(Ordering::Relaxed),
        }
    }

    /// Record actual token usage from an upstream response's usage field.
    ///
    /// `reasoning` is stored as a breakdown of output (NVIDIA may already
    /// include it in `completion_tokens`), so it is never added to output.
    pub fn record_usage(&self, input: u64, output: u64, reasoning: u64, cached_input: u64) {
        self.input_tokens.fetch_add(input, Ordering::Relaxed);
        self.output_tokens.fetch_add(output, Ordering::Relaxed);
        self.reasoning_tokens
            .fetch_add(reasoning, Ordering::Relaxed);
        self.cached_input_tokens
            .fetch_add(cached_input, Ordering::Relaxed);
    }

    pub fn record_request(&self, duration_ms: u64, success: bool) {
        self.total_requests.fetch_add(1, Ordering::Relaxed);
        if success {
            self.successful_requests.fetch_add(1, Ordering::Relaxed);
        } else {
            self.failed_requests.fetch_add(1, Ordering::Relaxed);
        }
        self.total_latency_ms
            .fetch_add(duration_ms, Ordering::Relaxed);
        self.latency_samples.fetch_add(1, Ordering::Relaxed);
    }
}

/// A point-in-time snapshot of metrics.
#[derive(Debug, Clone, Copy)]
pub struct MetricsSnapshot {
    pub total_requests: u64,
    pub successful_requests: u64,
    pub failed_requests: u64,
    pub active_requests: usize,
    pub rejected_requests: u64,
    pub upstream_errors: u64,
    pub streaming_requests: u64,
    pub cancelled_requests: u64,
    pub retry_count: u64,
    pub avg_latency_ms: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub cached_input_tokens: u64,
    pub gemini_requests: u64,
    pub gemini_streaming_requests: u64,
    pub gemini_failed_requests: u64,
    pub gemini_tool_call_requests: u64,
    pub responses_requests: u64,
    pub responses_streaming_requests: u64,
    pub responses_failed_requests: u64,
    pub responses_tool_call_requests: u64,
}

/// Shared state available to all request handlers.
#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub http_client: reqwest::Client,
    pub semaphore: Arc<Semaphore>,
    pub metrics: Arc<Metrics>,
    /// Dynamic NVIDIA model catalogue (cached, TTL-refreshed). Always present;
    /// performs no I/O unless discovery is enabled and a listing is requested.
    pub catalog: crate::providers::nvidia::catalog::ModelCatalog,
}

impl AppState {
    /// Build the shared state from a validated configuration.
    pub fn new(config: Config) -> Result<Self, crate::errors::Error> {
        let client = build_http_client(&config)?;
        let semaphore = Arc::new(Semaphore::new(config.server.max_concurrent_requests));
        let catalog = crate::providers::nvidia::catalog::ModelCatalog::from_config(&config);
        Ok(Self {
            config: Arc::new(config),
            http_client: client,
            semaphore,
            metrics: Arc::new(Metrics::default()),
            catalog,
        })
    }

    /// Acquire a concurrency permit, waiting up to the configured overload timeout.
    /// Returns `None` if the timeout elapsed (caller should return 503).
    pub async fn acquire_permit(&self) -> Option<OwnedSemaphorePermit> {
        let timeout = std::time::Duration::from_millis(self.config.server.overload_timeout_ms);
        match tokio::time::timeout(timeout, self.semaphore.clone().acquire_owned()).await {
            Ok(Ok(permit)) => Some(permit),
            _ => None,
        }
    }
}

/// Build a shared, pooled Reqwest client.
fn build_http_client(config: &Config) -> Result<reqwest::Client, crate::errors::Error> {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::USER_AGENT,
        reqwest::header::HeaderValue::from_static("nvproxy/0.1"),
    );

    let builder = reqwest::Client::builder()
        .pool_idle_timeout(Some(std::time::Duration::from_secs(90)))
        .pool_max_idle_per_host(4)
        .tcp_nodelay(true)
        .connect_timeout(std::time::Duration::from_millis(
            config.provider.nvidia.connect_timeout_ms,
        ))
        .timeout(std::time::Duration::from_millis(
            config.server.request_timeout_ms,
        ))
        .default_headers(headers)
        .use_rustls_tls();

    builder.build().map_err(|_| crate::errors::Error::Internal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_record_and_snapshot() {
        let m = Metrics::default();
        m.record_request(100, true);
        m.record_request(200, false);
        let snap = m.snapshot();
        assert_eq!(snap.total_requests, 2);
        assert_eq!(snap.successful_requests, 1);
        assert_eq!(snap.failed_requests, 1);
        assert_eq!(snap.avg_latency_ms, 150);
    }

    #[test]
    fn state_builds_with_loopback_no_auth() {
        let mut cfg = Config::default();
        cfg.auth.enabled = false;
        let state = AppState::new(cfg).unwrap();
        assert_eq!(state.config.server.port, 3000);
    }
}
