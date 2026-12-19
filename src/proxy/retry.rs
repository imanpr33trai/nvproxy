//! Retry policy: bounded retries with exponential backoff and jitter.
//!
//! Retries are disabled by default. When enabled, only idempotent-ish
//! connection-level failures and specific retryable status codes are retried.
//! Retries NEVER occur after a response stream has started.

use std::future::Future;
use std::time::Duration;

use crate::config::RetryConfig;

/// Decide whether a failed attempt should be retried.
///
/// - `attempt` is the 1-based attempt number that just failed.
/// - `status` is the upstream HTTP status, if any.
/// - `is_connect_error` indicates a connection/transport failure (no response).
/// - `elapsed` is the total time spent so far.
pub fn should_retry(
    config: &RetryConfig,
    attempt: usize,
    status: Option<u16>,
    is_connect_error: bool,
    elapsed: Duration,
) -> bool {
    if !config.enabled {
        return false;
    }
    if attempt >= config.max_attempts {
        return false;
    }
    if elapsed > Duration::from_millis(config.max_elapsed_ms) {
        return false;
    }
    if is_connect_error {
        // Do NOT blindly retry ambiguous connection failures that may have
        // reached NVIDIA. We only retry connect errors (no response received),
        // which are safe to retry.
        return true;
    }
    match status {
        Some(429) => config.retry_429,
        Some(502) => config.retry_502,
        Some(503) => config.retry_503,
        Some(504) => config.retry_504,
        // Never retry authentication or validation errors.
        _ => false,
    }
}

/// Compute the backoff delay for a given attempt using exponential backoff
/// with full jitter. Returns a duration in the range [0, base * 2^(attempt-1)].
pub fn backoff_delay(attempt: usize) -> Duration {
    // Base delay of 250ms, exponential cap at 8s.
    let base_ms = 250u64;
    let exp = 2u64.saturating_pow(attempt.saturating_sub(1) as u32);
    let capped = base_ms.saturating_mul(exp).min(8000);
    // Full jitter: uniform in [0, capped].
    let jitter = rand_u64(capped);
    Duration::from_millis(jitter)
}

/// A tiny deterministic-ish jitter helper using the system clock. This avoids
/// pulling in a full RNG crate for a single use.
fn rand_u64(max: u64) -> u64 {
    if max == 0 {
        return 0;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    // Mix in the attempt via the caller? Keep simple: use nanos mod max.
    nanos % max
}

/// Parse a `Retry-After` header value (seconds or HTTP-date) into a duration.
/// Returns `None` if the header is missing or unparseable.
pub fn parse_retry_after(value: &str) -> Option<Duration> {
    let trimmed = value.trim();
    // Try seconds first.
    if let Ok(secs) = trimmed.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    // HTTP-date parsing is beyond scope for a lightweight proxy; ignore.
    None
}

/// Extract the upstream HTTP status from an error, if it is an upstream error.
fn error_status(err: &crate::errors::Error) -> Option<u16> {
    match err {
        crate::errors::Error::Upstream { status, .. } => Some(*status),
        _ => None,
    }
}

/// Whether an error represents a connection/transport failure (no response).
fn is_connect_error(err: &crate::errors::Error) -> bool {
    matches!(
        err,
        crate::errors::Error::UpstreamConnect(_) | crate::errors::Error::UpstreamTimeout
    )
}

/// Run `op` with bounded retries according to `config`.
///
/// `op` is called with the 1-based attempt number. On error, the retry policy
/// decides whether to retry; if so, it sleeps for the backoff delay and tries
/// again. Returns the first successful result, or the last error if retries are
/// exhausted or not applicable.
///
/// This is used for non-streaming requests only. Streaming requests must NOT be
/// retried once the response stream has started.
pub async fn with_retries<F, Fut, T>(
    config: &RetryConfig,
    mut op: F,
) -> Result<T, crate::errors::Error>
where
    F: FnMut(usize) -> Fut,
    Fut: Future<Output = Result<T, crate::errors::Error>>,
{
    let start = std::time::Instant::now();
    let mut attempt = 1usize;
    loop {
        match op(attempt).await {
            Ok(value) => return Ok(value),
            Err(err) => {
                let elapsed = start.elapsed();
                if should_retry(
                    config,
                    attempt,
                    error_status(&err),
                    is_connect_error(&err),
                    elapsed,
                ) {
                    let delay = backoff_delay(attempt);
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                } else {
                    return Err(err);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> RetryConfig {
        RetryConfig {
            enabled: true,
            max_attempts: 3,
            retry_429: true,
            retry_502: true,
            retry_503: true,
            retry_504: true,
            max_elapsed_ms: 30_000,
        }
    }

    #[test]
    fn disabled_by_default() {
        let c = RetryConfig::default();
        assert!(!should_retry(&c, 1, Some(503), false, Duration::ZERO));
    }

    #[test]
    fn retries_configured_status() {
        let c = cfg();
        assert!(should_retry(&c, 1, Some(503), false, Duration::ZERO));
        assert!(should_retry(&c, 1, Some(429), false, Duration::ZERO));
    }

    #[test]
    fn does_not_retry_auth_errors() {
        let c = cfg();
        assert!(!should_retry(&c, 1, Some(401), false, Duration::ZERO));
        assert!(!should_retry(&c, 1, Some(400), false, Duration::ZERO));
    }

    #[test]
    fn respects_max_attempts() {
        let c = cfg();
        assert!(!should_retry(&c, 3, Some(503), false, Duration::ZERO));
    }

    #[test]
    fn retries_connect_errors() {
        let c = cfg();
        assert!(should_retry(&c, 1, None, true, Duration::ZERO));
    }

    #[test]
    fn respects_max_elapsed() {
        let c = cfg();
        assert!(!should_retry(
            &c,
            1,
            Some(503),
            false,
            Duration::from_millis(60_000)
        ));
    }

    #[test]
    fn backoff_is_bounded() {
        for attempt in 1..=5 {
            let d = backoff_delay(attempt);
            assert!(d <= Duration::from_secs(8));
        }
    }

    #[test]
    fn parse_retry_after_seconds() {
        assert_eq!(parse_retry_after("30"), Some(Duration::from_secs(30)));
        assert_eq!(parse_retry_after("not-a-number"), None);
    }

    #[tokio::test]
    async fn with_retries_succeeds_without_retry() {
        let c = cfg();
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls2 = calls.clone();
        let result = with_retries(&c, move |_attempt| {
            let calls = calls2.clone();
            async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok::<_, crate::errors::Error>(42)
            }
        })
        .await;
        assert_eq!(result.unwrap(), 42);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn with_retries_retries_then_succeeds() {
        let c = cfg();
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls2 = calls.clone();
        let result = with_retries(&c, move |_attempt| {
            let calls = calls2.clone();
            async move {
                let n = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if n < 2 {
                    // Fail with a retryable status twice.
                    Err(crate::errors::Error::Upstream {
                        status: 503,
                        body: String::new(),
                    })
                } else {
                    Ok::<_, crate::errors::Error>(7)
                }
            }
        })
        .await;
        assert_eq!(result.unwrap(), 7);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn with_retries_gives_up_after_max_attempts() {
        let c = cfg();
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls2 = calls.clone();
        let result = with_retries(&c, move |_attempt| {
            let calls = calls2.clone();
            async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err::<(), crate::errors::Error>(crate::errors::Error::Upstream {
                    status: 503,
                    body: String::new(),
                })
            }
        })
        .await;
        assert!(result.is_err());
        // max_attempts = 3, so exactly 3 attempts.
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn with_retries_does_not_retry_non_retryable() {
        let c = cfg();
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls2 = calls.clone();
        let result = with_retries(&c, move |_attempt| {
            let calls = calls2.clone();
            async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                // 401 is not retryable.
                Err::<(), crate::errors::Error>(crate::errors::Error::Upstream {
                    status: 401,
                    body: String::new(),
                })
            }
        })
        .await;
        assert!(result.is_err());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn with_retries_disabled_does_not_retry() {
        let c = RetryConfig::default(); // disabled
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls2 = calls.clone();
        let result = with_retries(&c, move |_attempt| {
            let calls = calls2.clone();
            async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err::<(), crate::errors::Error>(crate::errors::Error::Upstream {
                    status: 503,
                    body: String::new(),
                })
            }
        })
        .await;
        assert!(result.is_err());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
