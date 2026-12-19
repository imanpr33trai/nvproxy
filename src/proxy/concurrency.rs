//! Concurrency helpers.
//!
//! The concurrency limit itself is enforced by the [`crate::state::AppState`]
//! semaphore. This module provides small helpers for permit lifecycle
//! management and overload accounting.

use std::sync::Arc;

use crate::state::Metrics;

/// The outcome of a request, recorded exactly once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The request completed successfully.
    Success,
    /// The request failed (error response or upstream error).
    Failure,
    /// The request was cancelled (e.g. client disconnect mid-stream).
    Cancelled,
}

/// A guard that records an active request and, on drop, records the outcome
/// (success/failure/cancellation) and latency.
///
/// The outcome is recorded exactly once, in `Drop`, unless an explicit
/// [`RequestGuard::set_outcome`] was called beforehand. This makes the guard
/// safe to hold across an async streaming body: the outcome is finalized when
/// the guard is dropped, which happens exactly when the stream completes or is
/// cancelled.
pub struct RequestGuard {
    metrics: Arc<Metrics>,
    start: std::time::Instant,
    outcome: Option<Outcome>,
}

impl RequestGuard {
    pub fn new(metrics: Arc<Metrics>) -> Self {
        metrics
            .active_requests
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self {
            metrics,
            start: std::time::Instant::now(),
            outcome: None,
        }
    }

    /// Record the outcome. Recorded exactly once (the first call wins).
    pub fn set_outcome(&mut self, outcome: Outcome) {
        if self.outcome.is_none() {
            self.outcome = Some(outcome);
        }
    }

    /// Mark this request as completed successfully.
    pub fn success(&mut self) {
        self.set_outcome(Outcome::Success);
    }

    /// Mark this request as failed.
    pub fn failure(&mut self) {
        self.set_outcome(Outcome::Failure);
    }
}

impl Drop for RequestGuard {
    fn drop(&mut self) {
        let duration_ms = self.start.elapsed().as_millis() as u64;
        self.metrics
            .active_requests
            .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        match self.outcome.take() {
            Some(Outcome::Success) => self.metrics.record_request(duration_ms, true),
            Some(Outcome::Failure) => self.metrics.record_request(duration_ms, false),
            // Explicit cancellation or no outcome recorded (client disconnect).
            Some(Outcome::Cancelled) | None => {
                self.metrics
                    .cancelled_requests
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Metrics;

    #[test]
    fn guard_tracks_active_and_completion() {
        let metrics = Arc::new(Metrics::default());
        let mut guard = RequestGuard::new(metrics.clone());
        assert_eq!(
            metrics
                .active_requests
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
        guard.success();
        // Outcome is recorded on drop.
        drop(guard);
        assert_eq!(
            metrics
                .active_requests
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        assert_eq!(
            metrics
                .total_requests
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
        assert_eq!(
            metrics
                .successful_requests
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
    }

    #[test]
    fn guard_failure_counts_as_failed() {
        let metrics = Arc::new(Metrics::default());
        let mut guard = RequestGuard::new(metrics.clone());
        guard.failure();
        drop(guard);
        assert_eq!(
            metrics
                .total_requests
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
        assert_eq!(
            metrics
                .failed_requests
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
        assert_eq!(
            metrics
                .cancelled_requests
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
    }

    #[test]
    fn dropped_guard_counts_as_cancelled() {
        let metrics = Arc::new(Metrics::default());
        {
            let guard = RequestGuard::new(metrics.clone());
            // Drop without calling success/failure.
            drop(guard);
        }
        assert_eq!(
            metrics
                .cancelled_requests
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
        assert_eq!(
            metrics
                .active_requests
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
    }
}
