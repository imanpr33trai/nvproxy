//! `POST /v1/messages` handler (Anthropic Messages API).
//!
//! Translates Anthropic Messages requests into NVIDIA Chat Completions requests
//! using the existing shared NVIDIA client, and translates the responses (and
//! SSE streams) back into the Anthropic protocol. Reuses the existing
//! concurrency permit, request guard, metrics, and streaming lifecycle — it
//! does not introduce a second pipeline.

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures::Stream;
use serde_json::Value;

use crate::adapters::anthropic::convert::{
    anthropic_request_to_openai, openai_response_to_anthropic_with_mode,
};
use crate::adapters::anthropic::stream::AnthropicStreamTranslator;
use crate::errors::Error;
use crate::middleware::request_id::RequestId;
use crate::providers::nvidia::NvidiaClient;
use crate::proxy::concurrency::RequestGuard;
use crate::state::AppState;

/// `POST /v1/messages` — Anthropic Messages API entry point.
pub async fn messages(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let request_id = RequestId::new_from_headers(&headers);

    // Enforce the body-size limit (defense in depth).
    if body.len() > state.config.server.max_request_body_bytes {
        state
            .metrics
            .rejected_requests
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return anthropic_error_response(Error::PayloadTooLarge {
            limit: state.config.server.max_request_body_bytes,
        });
    }

    // Acquire a concurrency permit held for the response lifetime.
    let Some(permit) = state.acquire_permit().await else {
        state
            .metrics
            .rejected_requests
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return anthropic_error_response(Error::Overloaded);
    };

    // Parse the Anthropic request body.
    let incoming: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return anthropic_error_response(Error::InvalidJson(e.to_string())),
    };

    // Determine streaming intent and resolve the model.
    let stream = incoming
        .get("stream")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let model_field = incoming
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let upstream_model = match resolve_anthropic_model(&state, &model_field) {
        Ok(m) => m,
        Err(e) => return anthropic_error_response(e),
    };

    // The client-visible model is the Anthropic-facing id the client used (or
    // the configured default's anthropic id). We echo the requested model so the
    // client sees its own identifier.
    let client_model = if model_field.is_empty() {
        upstream_model.clone()
    } else {
        model_field.clone()
    };

    // Resolve the effective reasoning exposure policy: a per-model override
    // (keyed by the Anthropic-facing id) wins over the global config.
    let reasoning_mode = state
        .config
        .models
        .anthropic_routing
        .get(&client_model)
        .and_then(|r| r.thinking_mode)
        .unwrap_or(state.config.anthropic.reasoning_mode);

    // Convert the Anthropic request to an OpenAI Chat Completions request.
    let mut openai_body = match anthropic_request_to_openai(&upstream_model, incoming) {
        Ok(b) => b,
        Err(e) => return anthropic_error_response(e),
    };

    // The Anthropic `stream` flag is not forwarded by the converter (the route
    // owns the streaming decision). Set it on the outbound body so the upstream
    // returns SSE when the client requested streaming.
    if stream {
        openai_body["stream"] = serde_json::Value::Bool(true);
    }

    // Track active request and outcome.
    let mut guard = RequestGuard::new(state.metrics.clone());
    if stream {
        state
            .metrics
            .streaming_requests
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    let client = match NvidiaClient::new(&state.http_client, &state.config) {
        Ok(c) => c,
        Err(e) => {
            guard.failure();
            return anthropic_error_response(e);
        }
    };

    if stream {
        handle_stream(
            client,
            openai_body,
            client_model,
            reasoning_mode,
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
            openai_body,
            client_model,
            reasoning_mode,
            guard,
            request_id,
            permit,
            &headers,
            state.metrics.clone(),
        )
        .await
    }
}

/// Resolve an Anthropic model id (or friendly alias) to the upstream model id.
///
/// Resolution order:
/// 1. Anthropic-facing alias (`models.anthropic_aliases`).
/// 2. Existing OpenAI alias / model mapping (`models.aliases`).
/// 3. Passthrough (unless strict), matching the OpenAI behavior.
fn resolve_anthropic_model(state: &AppState, model: &str) -> Result<String, Error> {
    let model = model.trim();
    if model.is_empty() {
        return state
            .config
            .models
            .default_model
            .clone()
            .ok_or_else(|| Error::BadRequest("model is required".into()));
    }
    // Anthropic-facing alias first.
    if let Some(target) = state.config.models.anthropic_aliases.get(model) {
        return Ok(target.clone());
    }
    // Fall back to the standard alias map / passthrough.
    if let Some(target) = state.config.models.aliases.get(model) {
        return Ok(target.clone());
    }
    if state.config.models.strict {
        return Err(Error::UnknownModel(model.to_string()));
    }
    Ok(model.to_string())
}

/// Handle a non-streaming Anthropic request.
#[allow(clippy::too_many_arguments)]
async fn handle_non_stream(
    client: NvidiaClient<'_>,
    openai_body: Value,
    client_model: String,
    reasoning_mode: crate::config::ReasoningMode,
    mut guard: RequestGuard,
    request_id: RequestId,
    _permit: tokio::sync::OwnedSemaphorePermit,
    headers: &HeaderMap,
    client_metrics: std::sync::Arc<crate::state::Metrics>,
) -> Response {
    let retry_config = client.config().retry.clone();
    let body = openai_body.clone();
    let result = crate::proxy::retry::with_retries(&retry_config, |_attempt| {
        let client = &client;
        let body = body.clone();
        async move { client.chat_completion(body, headers).await }
    })
    .await;

    match result {
        Ok((value, _upstream_headers)) => {
            // Record actual token usage from the upstream usage field (if any).
            if let Some(usage) = crate::providers::nvidia::response::extract_usage(&value) {
                client_metrics.record_usage(
                    usage.input,
                    usage.output,
                    usage.reasoning,
                    usage.cached_input,
                );
            }
            // Record (without logging content) whether the upstream returned
            // reasoning, for safe observability.
            if let Some(choice) = value
                .get("choices")
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
            {
                if let Some(message) = choice.get("message") {
                    if crate::adapters::anthropic::convert::extract_reasoning(message).is_some() {
                        tracing::debug!(
                            reasoning_present = true,
                            "anthropic upstream reasoning present"
                        );
                    }
                }
            }
            // Convert the OpenAI response to an Anthropic Message.
            match openai_response_to_anthropic_with_mode(&value, &client_model, reasoning_mode) {
                Ok(anthropic_msg) => {
                    let mut response = (StatusCode::OK, axum::Json(anthropic_msg)).into_response();
                    add_request_id(&mut response, &request_id);
                    add_anthropic_headers(&mut response);
                    guard.success();
                    response
                }
                Err(e) => {
                    guard.failure();
                    anthropic_error_response(e)
                }
            }
        }
        Err(e) => {
            guard.failure();
            anthropic_error_response(e)
        }
    }
}

/// Handle a streaming Anthropic request.
///
/// Translates the upstream OpenAI SSE stream into Anthropic SSE events using
/// [`AnthropicStreamTranslator`], wrapped so the concurrency permit and request
/// guard live for the full stream lifetime.
#[allow(clippy::too_many_arguments)]
async fn handle_stream(
    client: NvidiaClient<'_>,
    openai_body: Value,
    client_model: String,
    reasoning_mode: crate::config::ReasoningMode,
    guard: RequestGuard,
    request_id: RequestId,
    permit: tokio::sync::OwnedSemaphorePermit,
    headers: &HeaderMap,
    client_metrics: std::sync::Arc<crate::state::Metrics>,
) -> Response {
    // Start the upstream streaming request.
    let response = match client.chat_completion_stream(openai_body, headers).await {
        Ok(r) => r,
        Err(e) => {
            // The guard is moved into the error path here; record failure.
            let mut guard = guard;
            guard.failure();
            return anthropic_error_response(e);
        }
    };

    // Generate a unique Anthropic message id for this stream.
    let message_id = format!("msg_nvproxy_{}", request_id.0.replace('-', ""));
    let translator = AnthropicStreamTranslator::new(message_id, client_model, reasoning_mode);

    // Build the finalizing stream that owns the translator, guard, and permit.
    let stream = AnthropicStream::new(
        response.bytes_stream(),
        translator,
        guard,
        permit,
        client_metrics,
    );

    let mut builder = axum::response::Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream")
        .header("cache-control", "no-cache")
        .header("connection", "keep-alive");

    if let Ok(val) = request_id.0.parse::<axum::http::HeaderValue>() {
        builder = builder.header("x-request-id", val);
    }

    match builder.body(Body::from_stream(stream)) {
        Ok(resp) => resp,
        Err(_) => anthropic_error_response(Error::Internal),
    }
}

/// A stream that translates upstream OpenAI SSE bytes into Anthropic SSE frames
/// and finalizes the translator when the upstream ends.
///
/// Owns the translator, the [`RequestGuard`], and the concurrency permit so all
/// three are released exactly when the stream completes or is cancelled by a
/// client disconnect. On normal completion it appends the terminal Anthropic
/// frames (`message_delta` + `message_stop`); on upstream error it appends an
/// Anthropic `error` event instead of fabricating success.
struct AnthropicStream {
    inner: std::pin::Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    translator: AnthropicStreamTranslator,
    guard: Option<RequestGuard>,
    _permit: Option<tokio::sync::OwnedSemaphorePermit>,
    /// Metrics for capturing upstream token usage from SSE chunks.
    metrics: Option<std::sync::Arc<crate::state::Metrics>>,
    /// Buffer of translated frames not yet emitted.
    pending: Vec<u8>,
    done: bool,
}

impl AnthropicStream {
    fn new(
        inner: impl Stream<Item = Result<Bytes, reqwest::Error>> + Send + Unpin + 'static,
        translator: AnthropicStreamTranslator,
        guard: RequestGuard,
        permit: tokio::sync::OwnedSemaphorePermit,
        metrics: std::sync::Arc<crate::state::Metrics>,
    ) -> Self {
        Self {
            inner: Box::pin(inner),
            translator,
            guard: Some(guard),
            _permit: Some(permit),
            metrics: Some(metrics),
            pending: Vec::new(),
            done: false,
        }
    }
}

impl Stream for AnthropicStream {
    type Item = Result<Bytes, axum::Error>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        use std::task::Poll;

        // Drain any pending translated frames first.
        if !self.pending.is_empty() {
            let chunk = std::mem::take(&mut self.pending);
            return Poll::Ready(Some(Ok(Bytes::from(chunk))));
        }
        if self.done {
            return Poll::Ready(None);
        }

        match self.inner.as_mut().poll_next(cx) {
            Poll::Ready(Some(Ok(bytes))) => {
                // Capture upstream token usage from the raw OpenAI chunk before
                // translation (best-effort; never blocks forwarding).
                if let Some(metrics) = &self.metrics {
                    crate::routes::chat::capture_stream_usage(metrics, &bytes);
                }
                let chunk = String::from_utf8_lossy(&bytes);
                match self.translator.push(&chunk) {
                    Ok(frames) => {
                        let payload = frames.concat();
                        if payload.is_empty() {
                            // No complete event yet; poll again.
                            self.poll_next(cx)
                        } else {
                            self.pending.extend_from_slice(payload.as_bytes());
                            let chunk = std::mem::take(&mut self.pending);
                            Poll::Ready(Some(Ok(Bytes::from(chunk))))
                        }
                    }
                    Err(_) => {
                        // Malformed upstream: treat as a stream error.
                        self.finalize(true, cx)
                    }
                }
            }
            Poll::Ready(Some(Err(_))) => self.finalize(true, cx),
            Poll::Ready(None) => self.finalize(false, cx),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl AnthropicStream {
    /// Finalize the translator and emit terminal frames; release guard/permit.
    fn finalize(
        &mut self,
        errored: bool,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<Bytes, axum::Error>>> {
        use std::task::Poll;
        self.done = true;

        let frames = self.translator.finish(errored).unwrap_or_default();
        let payload = frames.concat();

        // Record the outcome and release the permit/guard.
        if let Some(mut guard) = self.guard.take() {
            if errored {
                guard.failure();
            } else {
                guard.success();
            }
        }
        self._permit.take();

        if payload.is_empty() {
            Poll::Ready(None)
        } else {
            Poll::Ready(Some(Ok(Bytes::from(payload))))
        }
    }
}

/// `POST /v1/messages/count_tokens` — token counting.
///
/// NVIDIA Chat Completions provides no generic preflight token-count operation,
/// so this endpoint returns a **clearly-labeled estimate** rather than an exact
/// count. The response carries `x-nvproxy-token-count-mode: estimated` so
/// clients never mistake it for an exact tokenizer result.
///
/// The estimate walks `system`, `messages`, and `tools`. Multimodal content
/// that cannot be tokenized without the model's vision tokenizer is reported
/// via the `x-nvproxy-token-count-approximate` header.
pub async fn count_tokens(State(state): State<AppState>, body: Bytes) -> Response {
    // Enforce the body-size limit.
    if body.len() > state.config.server.max_request_body_bytes {
        state
            .metrics
            .rejected_requests
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return anthropic_error_response(Error::PayloadTooLarge {
            limit: state.config.server.max_request_body_bytes,
        });
    }

    let incoming: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return anthropic_error_response(Error::InvalidJson(e.to_string())),
    };

    // The model field is part of the Anthropic contract but is not needed to
    // estimate the count.
    let _model = incoming.get("model").and_then(|v| v.as_str()).unwrap_or("");

    let estimate =
        crate::providers::nvidia::tokenizer::estimate_anthropic_request_tokens(&incoming);

    let mut response = (
        StatusCode::OK,
        axum::Json(serde_json::json!({ "input_tokens": estimate.input_tokens })),
    )
        .into_response();

    // Mark the result as an estimate; never claim exactness.
    response.headers_mut().insert(
        "x-nvproxy-token-count-mode",
        axum::http::HeaderValue::from_static(estimate.mode.as_str()),
    );
    if estimate.has_uncountable_content {
        response.headers_mut().insert(
            "x-nvproxy-token-count-approximate",
            axum::http::HeaderValue::from_static("true"),
        );
    }
    add_anthropic_headers(&mut response);

    response
}

/// `GET|HEAD /api/hello` — lightweight connection-warming endpoint.
///
/// Returns a successful response without performing any upstream request or
/// allocating significant resources. Used by Claude Code to verify connectivity.
pub async fn hello() -> Response {
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        r#"{"status":"ok","service":"nvproxy"}"#,
    )
        .into_response()
}

/// Build an Anthropic-format error response.
fn anthropic_error_response(err: Error) -> Response {
    let status = err.status();
    let body = axum::Json(err.to_anthropic_error());
    (status, body).into_response()
}

/// Add Anthropic-specific response headers.
fn add_anthropic_headers(response: &mut Response) {
    response.headers_mut().insert(
        "anthropic-version",
        axum::http::HeaderValue::from_static("2023-06-01"),
    );
}

/// Add a request ID header to a response.
fn add_request_id(response: &mut Response, request_id: &RequestId) {
    if let Ok(val) = request_id.0.parse::<axum::http::HeaderValue>() {
        response.headers_mut().insert("x-request-id", val);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resolve_anthropic_model_passthrough() {
        // Without a configured state we can't easily call resolve_anthropic_model
        // (it needs AppState), but we verify the conversion helpers are wired.
        let body = json!({
            "model": "claude-test",
            "max_tokens": 10,
            "messages": [{"role": "user", "content": "hi"}]
        });
        let out = anthropic_request_to_openai("nvidia-model", body).unwrap();
        assert_eq!(out["model"], "nvidia-model");
    }
}
