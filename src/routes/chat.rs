//! `POST /v1/chat/completions` handler.
//!
//! This is the core proxy path: authenticate (via middleware), enforce the
//! body-size limit, acquire a concurrency permit, normalize the request via the
//! OpenAI adapter, and forward to NVIDIA — streaming when requested.

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures::StreamExt;
use serde_json::Value;

use crate::adapters::openai::OpenAiChatAdapter;
use crate::adapters::traits::ProtocolAdapter;
use crate::errors::Error;
use crate::middleware::request_id::RequestId;
use crate::providers::nvidia::NvidiaClient;
use crate::proxy::concurrency::RequestGuard;
use crate::state::AppState;

/// Maximum body size is enforced by the [`crate::app`] body-limit layer; this
/// handler trusts that limit and parses the JSON body.
pub async fn chat_completions(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let request_id = RequestId::new_from_headers(&headers);

    // Enforce the body-size limit (defense in depth; the layer also enforces).
    if body.len() > state.config.server.max_request_body_bytes {
        state
            .metrics
            .rejected_requests
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return error_response(Error::PayloadTooLarge {
            limit: state.config.server.max_request_body_bytes,
        });
    }

    // Acquire a concurrency permit (bounded, with overload timeout). The permit
    // must be held for the lifetime of the response — including a streaming
    // response — so it is moved into the stream pipeline rather than dropped
    // when this function returns.
    let Some(permit) = state.acquire_permit().await else {
        state
            .metrics
            .rejected_requests
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return error_response(Error::Overloaded);
    };

    // Parse the JSON body without restricting extension fields.
    let incoming: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return error_response(Error::InvalidJson(e.to_string()));
        }
    };

    // Normalize via the OpenAI adapter (resolves model, validates, preserves fields).
    // Under strict mode, also accept model ids validated against the dynamic
    // catalogue (so a discovered NVIDIA model works without a per-model alias),
    // while still rejecting arbitrary unknown ids. The adapter is synchronous,
    // so the catalogue check is done here and the accepted id is passed in.
    let adapter = if state.config.models.strict {
        let requested = incoming
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let is_configured = state.config.models.aliases.contains_key(&requested)
            || state.config.models.default_model.as_deref() == Some(requested.as_str());
        let allowed = if is_configured || requested.is_empty() {
            Vec::new()
        } else if state
            .catalog
            .is_known_model(&state.config, &requested)
            .await
        {
            vec![requested]
        } else {
            return error_response(Error::UnknownModel(requested));
        };
        OpenAiChatAdapter::with_strict_allowed(state.config.clone(), allowed)
    } else {
        OpenAiChatAdapter::new(state.config.clone())
    };
    let normalized = match adapter.normalize(incoming) {
        Ok(n) => n,
        Err(e) => return error_response(e),
    };

    // Track active request and outcome.
    let mut guard = RequestGuard::new(state.metrics.clone());
    if normalized.stream {
        state
            .metrics
            .streaming_requests
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    // Build the NVIDIA client and dispatch.
    let client = match NvidiaClient::new(&state.http_client, &state.config) {
        Ok(c) => c,
        Err(e) => {
            guard.failure();
            return error_response(e);
        }
    };

    if normalized.stream {
        handle_stream(
            client,
            normalized,
            guard,
            request_id,
            permit,
            &headers,
            state.metrics.clone(),
        )
        .await
    } else {
        handle_non_stream(
            client,
            normalized,
            guard,
            request_id,
            permit,
            &headers,
            state.metrics.clone(),
        )
        .await
    }
}

/// Handle a non-streaming request: forward and return the JSON response.
#[allow(clippy::too_many_arguments)]
async fn handle_non_stream(
    client: NvidiaClient<'_>,
    normalized: crate::adapters::traits::NormalizedRequest,
    mut guard: RequestGuard,
    request_id: RequestId,
    _permit: tokio::sync::OwnedSemaphorePermit,
    headers: &HeaderMap,
    client_metrics: std::sync::Arc<crate::state::Metrics>,
) -> Response {
    // Run the upstream call with bounded retries (disabled by default). Retries
    // apply only to non-streaming requests; a streaming response is never
    // retried once it has started.
    let retry_config = client.config().retry.clone();
    let body = normalized.body.clone();
    let result = crate::proxy::retry::with_retries(&retry_config, |_attempt| {
        let client = &client;
        let body = body.clone();
        async move { client.chat_completion(body, headers).await }
    })
    .await;

    match result {
        Ok((value, upstream_headers)) => {
            // Record actual token usage from the upstream usage field (if any).
            if let Some(usage) = crate::providers::nvidia::response::extract_usage(&value) {
                client_metrics.record_usage(
                    usage.input,
                    usage.output,
                    usage.reasoning,
                    usage.cached_input,
                );
            }
            // Record success and return the upstream response with sanitized headers.
            let mut response = (StatusCode::OK, Json(value)).into_response();
            // Forward sanitized upstream headers (excluding hop-by-hop and
            // credential headers, which sanitize_response_headers already removed).
            for (name, val) in upstream_headers.iter() {
                response.headers_mut().insert(name.clone(), val.clone());
            }
            add_request_id(&mut response, &request_id);
            guard.success();
            response
        }
        Err(e) => {
            if matches!(e, Error::Upstream { .. }) {
                // Count upstream errors.
            }
            let resp = error_response(e);
            guard.failure();
            resp
        }
    }
}

/// Handle a streaming request: forward SSE chunks incrementally.
///
/// CRITICAL: we never buffer the whole response. We use Reqwest's
/// `bytes_stream()` and pipe it through Axum's streaming body. The concurrency
/// permit is held for the lifetime of the stream (the `_permit` in the caller
/// is moved into this function's scope and dropped only when the stream ends).
#[allow(clippy::too_many_arguments)]
async fn handle_stream(
    client: NvidiaClient<'_>,
    normalized: crate::adapters::traits::NormalizedRequest,
    mut guard: RequestGuard,
    request_id: RequestId,
    permit: tokio::sync::OwnedSemaphorePermit,
    headers: &HeaderMap,
    client_metrics: std::sync::Arc<crate::state::Metrics>,
) -> Response {
    // Start the upstream streaming request.
    let response = match client
        .chat_completion_stream(normalized.body, headers)
        .await
    {
        Ok(r) => r,
        Err(e) => {
            guard.failure();
            return error_response(e);
        }
    };

    // Extract the byte stream. This is the key streaming primitive: chunks
    // flow as they arrive, applying backpressure, never buffered whole.
    let stream = response.bytes_stream();

    // Map the stream items, converting errors into a terminal SSE error event.
    let mapped = stream.map(|item| match item {
        Ok(bytes) => Ok(bytes),
        Err(e) => Err(axum::Error::new(Error::StreamInterrupted(e.to_string()))),
    });

    // Build the streaming response. The guard is held until the body is fully
    // consumed or the client disconnects (drop), which cancels the upstream.
    let mut builder = axum::response::Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream")
        .header("cache-control", "no-cache")
        .header("connection", "keep-alive");

    // Attach the request ID.
    if let Ok(val) = request_id.0.parse::<axum::http::HeaderValue>() {
        builder = builder.header("x-request-id", val);
    }

    // Wrap the stream in a struct that owns the guard and the concurrency
    // permit, so both are dropped exactly when the stream completes or is
    // cancelled by a client disconnect. This keeps the permit alive for the
    // full lifetime of the stream (requirement 7.18).
    let guarded_stream = GuardedStream {
        inner: mapped,
        guard,
        _permit: permit,
        metrics: Some(client_metrics),
    };

    match builder.body(Body::from_stream(guarded_stream)) {
        Ok(resp) => resp,
        Err(_) => {
            // Builder error is unexpected; return a 500.
            error_response(Error::Internal)
        }
    }
}

/// A stream wrapper that owns the [`RequestGuard`] and the concurrency permit
/// so both are dropped exactly when the stream completes or is cancelled.
///
/// The guard's outcome is recorded here: `Poll::Ready(None)` (stream finished)
/// marks success, and a `Ready(Some(Err(_)))` item marks failure. If the stream
/// is dropped without completing (client disconnect), the guard records a
/// cancellation.
struct GuardedStream<S> {
    inner: S,
    guard: RequestGuard,
    _permit: tokio::sync::OwnedSemaphorePermit,
    metrics: Option<std::sync::Arc<crate::state::Metrics>>,
}

impl<S> futures::Stream for GuardedStream<S>
where
    S: futures::Stream<Item = Result<Bytes, axum::Error>> + Unpin + Send,
{
    type Item = Result<Bytes, axum::Error>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        let result = std::pin::Pin::new(&mut self.inner).poll_next(cx);

        // Capture usage from any chunk that carries a `usage` object (the final
        // usage chunk in OpenAI streaming). Best-effort; never blocks forwarding.
        if let Some(metrics) = &self.metrics {
            if let std::task::Poll::Ready(Some(Ok(bytes))) = &result {
                capture_stream_usage(metrics, bytes);
            }
        }

        match &result {
            // Stream finished normally: record success.
            std::task::Poll::Ready(None) => self.guard.success(),
            // Stream produced an error: record failure.
            std::task::Poll::Ready(Some(Err(_))) => self.guard.failure(),
            _ => {}
        }
        result
    }
}

/// Scan an SSE chunk for a `usage` object and record it.
///
/// Streaming usage arrives in a final `data:` line (often with empty choices).
/// This is best-effort and never fails the stream: malformed chunks are ignored.
pub(crate) fn capture_stream_usage(metrics: &crate::state::Metrics, bytes: &Bytes) {
    let text = String::from_utf8_lossy(bytes);
    for line in text.lines() {
        let Some(data) = line.strip_prefix("data:").map(|s| s.trim()) else {
            continue;
        };
        if data == "[DONE]" || data.is_empty() {
            continue;
        }
        if let Ok(chunk) = serde_json::from_str::<serde_json::Value>(data) {
            if let Some(usage) = crate::providers::nvidia::response::extract_stream_usage(&chunk) {
                if usage.is_some() {
                    metrics.record_usage(
                        usage.input,
                        usage.output,
                        usage.reasoning,
                        usage.cached_input,
                    );
                    // Usage arrives once per stream; stop scanning.
                    return;
                }
            }
        }
    }
}

/// Build an error response in OpenAI-compatible format.
fn error_response(err: Error) -> Response {
    let status = err.status();
    let body = Json(err.to_openai_error());
    (status, body).into_response()
}

/// Add a request ID header to a response.
fn add_request_id(response: &mut Response, request_id: &RequestId) {
    if let Ok(val) = request_id.0.parse::<axum::http::HeaderValue>() {
        response.headers_mut().insert("x-request-id", val);
    }
}

impl RequestId {
    /// Construct a RequestId from incoming headers or generate a new one.
    pub fn new_from_headers(headers: &HeaderMap) -> Self {
        let id = headers
            .get("x-request-id")
            .and_then(|v| v.to_str().ok())
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .map(|s| s.to_string())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        RequestId(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_id_from_headers() {
        let mut headers = HeaderMap::new();
        headers.insert("x-request-id", "abc".parse().unwrap());
        let id = RequestId::new_from_headers(&headers);
        assert_eq!(id.0, "abc");
    }

    #[test]
    fn request_id_generated_when_missing() {
        let headers = HeaderMap::new();
        let id = RequestId::new_from_headers(&headers);
        assert_eq!(id.0.len(), 36);
    }

    #[test]
    fn error_response_shape() {
        let resp = error_response(Error::BadRequest("test".into()));
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }
}
