//! Metrics endpoint.

use axum::Json;
use axum::extract::State;
use serde_json::{Value, json};

use crate::state::AppState;

/// `GET /metrics` — lightweight operational metrics in a documented, stable
/// JSON format. Uses atomic counters; no heavyweight monitoring stack.
pub async fn metrics(State(state): State<AppState>) -> Json<Value> {
    let snap = state.metrics.snapshot();
    Json(json!({
        "service": "nvproxy",
        "total_requests": snap.total_requests,
        "successful_requests": snap.successful_requests,
        "failed_requests": snap.failed_requests,
        "active_requests": snap.active_requests,
        "rejected_requests": snap.rejected_requests,
        "upstream_errors": snap.upstream_errors,
        "streaming_requests": snap.streaming_requests,
        "cancelled_requests": snap.cancelled_requests,
        "retry_count": snap.retry_count,
        "avg_latency_ms": snap.avg_latency_ms,
        // Actual token usage from upstream responses (not estimates).
        "input_tokens": snap.input_tokens,
        "output_tokens": snap.output_tokens,
        "reasoning_tokens": snap.reasoning_tokens,
        "cached_input_tokens": snap.cached_input_tokens,
        // Gemini-protocol counters (bounded; no high-cardinality labels).
        "gemini_requests": snap.gemini_requests,
        "gemini_streaming_requests": snap.gemini_streaming_requests,
        "gemini_failed_requests": snap.gemini_failed_requests,
        "gemini_tool_call_requests": snap.gemini_tool_call_requests,
        // Responses-protocol counters (bounded; no high-cardinality labels).
        "responses_requests": snap.responses_requests,
        "responses_streaming_requests": snap.responses_streaming_requests,
        "responses_failed_requests": snap.responses_failed_requests,
        "responses_tool_call_requests": snap.responses_tool_call_requests,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::state::AppState;

    #[tokio::test]
    async fn metrics_shape() {
        let mut cfg = Config::default();
        cfg.auth.enabled = false;
        let state = AppState::new(cfg).unwrap();
        state.metrics.record_request(10, true);
        let v = metrics(State(state)).await.0;
        assert_eq!(v["service"], "nvproxy");
        assert_eq!(v["total_requests"], 1);
        assert_eq!(v["successful_requests"], 1);
    }
}
