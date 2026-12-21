//! OpenAI Responses API route handlers (`POST /v1/responses`).
//!
//! Translates Responses requests into the existing NVIDIA Chat Completions
//! pipeline and back, enabling the OpenAI Codex CLI to drive NVIDIA-backed
//! models through nvproxy. Reuses the shared NVIDIA client, model catalogue,
//! concurrency permit, request guard, metrics, and streaming lifecycle — it
//! does not introduce a second inference pipeline or NVIDIA client.
//!
//! # Authentication
//!
//! Responses clients (Codex) authenticate with `Authorization: Bearer <key>`,
//! which nvproxy's existing auth middleware already accepts. The key is the
//! **local proxy credential**; the NVIDIA credential is injected upstream and
//! never exposed to the client.
//!
//! # Statelessness
//!
//! nvproxy is stateless: it replays the full `input` on every turn and does not
//! implement `previous_response_id` / stored responses (Codex sends neither).
//! A request carrying `previous_response_id` is rejected explicitly.

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures::Stream;
use serde_json::{Value, json};

use crate::adapters::responses::{
    ResponsesRequest, ResponsesStreamTranslator, chat_response_to_responses,
    errors::responses_error_response, request::responses_request_to_chat,
};
use crate::errors::Error;
use crate::middleware::request_id::RequestId;
use crate::providers::nvidia::client::NvidiaClient;
use crate::proxy::concurrency::RequestGuard;
use crate::state::AppState;

/// `POST /v1/responses` — OpenAI Responses generation (streaming and non-streaming).
pub async fn responses(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let request_id = RequestId::new_from_headers(&headers);

    // Body-size limit (defense in depth; the layer also enforces).
    if body.len() > state.config.server.max_request_body_bytes {
        state
            .metrics
            .rejected_requests
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return responses_error_response(Error::PayloadTooLarge {
            limit: state.config.server.max_request_body_bytes,
        });
    }

    // Concurrency permit held for the response lifetime (including streaming).
    let Some(permit) = state.acquire_permit().await else {
        state
            .metrics
            .rejected_requests
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return responses_error_response(Error::Overloaded);
    };

    // Parse the Responses request body.
    let incoming: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return responses_error_response(Error::InvalidJson(e.to_string())),
    };

    // Parse + validate into the typed subset (rejects previous_response_id and
    // unsupported input items; skips non-function/hosted tools).
    let parsed = match ResponsesRequest::parse(&incoming) {
        Ok(p) => p,
        Err(e) => return responses_error_response(e),
    };
    if parsed.skipped_tools > 0 {
        // Observability only: never log tool names or request content.
        tracing::debug!(
            skipped_tools = parsed.skipped_tools,
            "responses request: skipped non-function tools"
        );
    }

    // Resolve the model (alias → default → discovered → passthrough/strict).
    let upstream_model = match resolve_responses_model(&state, &parsed.model).await {
        Ok(m) => m,
        Err(e) => return responses_error_response(e),
    };
    // The client-visible model is the slug the client used.
    let client_model = parsed.model.clone();

    // Convert to Chat Completions.
    let mut openai_body = match responses_request_to_chat(&upstream_model, &parsed) {
        Ok(b) => b,
        Err(e) => return responses_error_response(e),
    };
    let stream = parsed.stream;
    if stream {
        openai_body["stream"] = json!(true);
        // Ask NVIDIA for a final usage chunk so the terminal Responses event can
        // carry complete integer usage (Codex requires it).
        openai_body["stream_options"] = json!({ "include_usage": true });
    }

    let mut guard = RequestGuard::new(state.metrics.clone());
    state
        .metrics
        .responses_requests
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if stream {
        state
            .metrics
            .streaming_requests
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        state
            .metrics
            .responses_streaming_requests
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    let client = match NvidiaClient::new(&state.http_client, &state.config) {
        Ok(c) => c,
        Err(e) => {
            guard.failure();
            return responses_error_response(e);
        }
    };

    if stream {
        handle_stream(
            client,
            openai_body,
            client_model,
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
            guard,
            request_id,
            permit,
            &headers,
            state.metrics.clone(),
        )
        .await
    }
}

/// Resolve a Responses model slug to the upstream NVIDIA model id.
///
/// Resolution order mirrors the other adapters: configured alias, then the
/// default model, then a discovered catalogue model, then passthrough (unless
/// strict mode rejects unknown ids).
async fn resolve_responses_model(state: &AppState, name: &str) -> Result<String, Error> {
    let name = name.trim();

    if name.is_empty() {
        return state
            .config
            .models
            .default_model
            .clone()
            .ok_or_else(|| Error::BadRequest("model is required".into()));
    }

    // Configured alias.
    if let Some(target) = state.config.models.aliases.get(name) {
        return Ok(target.clone());
    }

    // Default model when no explicit slug was requested beyond the default.
    if state.config.models.default_model.as_deref() == Some(name) {
        return Ok(name.to_string());
    }

    // Discovered catalogue (exact id).
    if state.config.models.discovery_enabled
        && state.catalog.is_known_model(&state.config, name).await
    {
        return Ok(name.to_string());
    }

    // Strict mode rejects unknown ids; otherwise pass through.
    if state.config.models.strict {
        return Err(Error::UnknownModel(name.to_string()));
    }
    Ok(name.to_string())
}

/// Handle a non-streaming Responses request.
#[allow(clippy::too_many_arguments)]
async fn handle_non_stream(
    client: NvidiaClient<'_>,
    openai_body: Value,
    client_model: String,
    mut guard: RequestGuard,
    request_id: RequestId,
    _permit: tokio::sync::OwnedSemaphorePermit,
    headers: &HeaderMap,
    metrics: std::sync::Arc<crate::state::Metrics>,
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
            let response_id = generate_response_id(&request_id);
            match chat_response_to_responses(&value, &client_model, &response_id) {
                Ok(resp) => {
                    record_responses_usage(&metrics, &value, &resp);
                    let mut response = (StatusCode::OK, axum::Json(resp)).into_response();
                    add_request_id(&mut response, &request_id);
                    guard.success();
                    response
                }
                Err(e) => {
                    guard.failure();
                    metrics
                        .responses_failed_requests
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    responses_error_response(e)
                }
            }
        }
        Err(e) => {
            guard.failure();
            metrics
                .responses_failed_requests
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            responses_error_response(e)
        }
    }
}

/// Record token usage and tool-call activity for a Responses response.
///
/// Usage is recorded exactly once (here, at the adapter boundary), sharing the
/// OpenAI/Anthropic/Gemini token counters without double-counting. Reasoning
/// tokens are a breakdown of output, never added to output.
fn record_responses_usage(
    metrics: &std::sync::Arc<crate::state::Metrics>,
    value: &Value,
    resp: &Value,
) {
    if let Some(usage) = crate::providers::nvidia::response::extract_usage(value) {
        metrics.record_usage(
            usage.input,
            usage.output,
            usage.reasoning,
            usage.cached_input,
        );
    }
    let has_tool_call = resp
        .get("output")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .any(|i| i.get("type").and_then(|t| t.as_str()) == Some("function_call"))
        })
        .unwrap_or(false);
    if has_tool_call {
        metrics
            .responses_tool_call_requests
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Handle a streaming Responses request.
#[allow(clippy::too_many_arguments)]
async fn handle_stream(
    client: NvidiaClient<'_>,
    openai_body: Value,
    client_model: String,
    guard: RequestGuard,
    request_id: RequestId,
    permit: tokio::sync::OwnedSemaphorePermit,
    headers: &HeaderMap,
    metrics: std::sync::Arc<crate::state::Metrics>,
) -> Response {
    let response_id = generate_response_id(&request_id);

    let response = match client.chat_completion_stream(openai_body, headers).await {
        Ok(r) => r,
        Err(e) => {
            let mut guard = guard;
            guard.failure();
            return responses_error_response(e);
        }
    };

    let translator = ResponsesStreamTranslator::new(client_model, response_id);
    let stream = ResponsesStream::new(response.bytes_stream(), translator, guard, permit, metrics);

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
        Err(_) => responses_error_response(Error::Internal),
    }
}

/// A stream that translates upstream OpenAI SSE bytes into Responses SSE frames
/// and finalizes the translator when the upstream ends. Owns the guard and
/// permit so both are released exactly when the stream completes or is
/// cancelled.
struct ResponsesStream {
    inner: std::pin::Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    translator: ResponsesStreamTranslator,
    guard: Option<RequestGuard>,
    _permit: Option<tokio::sync::OwnedSemaphorePermit>,
    pending: Vec<u8>,
    done: bool,
    /// Captured streaming usage, recorded exactly once at completion.
    usage: Option<crate::providers::nvidia::response::TokenUsage>,
    /// Shared metrics for recording captured usage.
    metrics: Option<std::sync::Arc<crate::state::Metrics>>,
}

impl ResponsesStream {
    fn new(
        inner: impl Stream<Item = Result<Bytes, reqwest::Error>> + Send + Unpin + 'static,
        translator: ResponsesStreamTranslator,
        guard: RequestGuard,
        permit: tokio::sync::OwnedSemaphorePermit,
        metrics: std::sync::Arc<crate::state::Metrics>,
    ) -> Self {
        Self {
            inner: Box::pin(inner),
            translator,
            guard: Some(guard),
            _permit: Some(permit),
            pending: Vec::new(),
            done: false,
            usage: None,
            metrics: Some(metrics),
        }
    }
}

impl Stream for ResponsesStream {
    type Item = Result<Bytes, axum::Error>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        use std::task::Poll;

        if !self.pending.is_empty() {
            let chunk = std::mem::take(&mut self.pending);
            return Poll::Ready(Some(Ok(Bytes::from(chunk))));
        }
        if self.done {
            return Poll::Ready(None);
        }

        match self.inner.as_mut().poll_next(cx) {
            Poll::Ready(Some(Ok(bytes))) => {
                // Capture usage from any chunk that carries a usage object
                // (the final usage chunk). Best-effort; never blocks forwarding.
                if self.usage.is_none() {
                    let text = String::from_utf8_lossy(&bytes);
                    for line in text.lines() {
                        let Some(data) = line.strip_prefix("data:").map(|s| s.trim()) else {
                            continue;
                        };
                        if data == "[DONE]" || data.is_empty() {
                            continue;
                        }
                        if let Ok(chunk) = serde_json::from_str::<Value>(data) {
                            if let Some(u) =
                                crate::providers::nvidia::response::extract_stream_usage(&chunk)
                            {
                                if u.is_some() {
                                    self.usage = Some(u);
                                    break;
                                }
                            }
                        }
                    }
                }

                let chunk = String::from_utf8_lossy(&bytes);
                match self.translator.push(&chunk) {
                    Ok(frames) => {
                        let payload = frames.concat();
                        if payload.is_empty() {
                            self.poll_next(cx)
                        } else {
                            self.pending.extend_from_slice(payload.as_bytes());
                            let chunk = std::mem::take(&mut self.pending);
                            Poll::Ready(Some(Ok(Bytes::from(chunk))))
                        }
                    }
                    Err(_) => self.finalize(true, cx),
                }
            }
            Poll::Ready(Some(Err(_))) => self.finalize(true, cx),
            Poll::Ready(None) => self.finalize(false, cx),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl ResponsesStream {
    fn finalize(
        &mut self,
        errored: bool,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<Bytes, axum::Error>>> {
        use std::task::Poll;
        self.done = true;

        let frames = self.translator.finish(errored).unwrap_or_default();
        let payload = frames.concat();

        // Record usage and tool-call activity exactly once, at stream completion.
        if let Some(metrics) = self.metrics.as_ref() {
            if let Some(u) = self.usage {
                metrics.record_usage(u.input, u.output, u.reasoning, u.cached_input);
            }
            if self.translator.has_emitted_tool_calls() {
                metrics
                    .responses_tool_call_requests
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
        self.usage = None;
        self.metrics = None;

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

/// Generate a stable Responses response id from the request id.
fn generate_response_id(request_id: &RequestId) -> String {
    // Use a short deterministic suffix from the request id; Codex only needs a
    // stable id for the stream (store:false means it is never retrieved).
    let suffix = &request_id.0;
    let hash = suffix
        .bytes()
        .fold(0u64, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u64));
    format!("resp_{:016x}", hash)
}

/// Add a request ID header to a response.
fn add_request_id(response: &mut Response, request_id: &RequestId) {
    if let Ok(val) = request_id.0.parse::<axum::http::HeaderValue>() {
        response.headers_mut().insert("x-request-id", val);
    }
}
