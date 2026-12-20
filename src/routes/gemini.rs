//! Google Gemini GenerateContent API route handlers (`/v1beta/...`).
//!
//! Translates Gemini requests into the existing NVIDIA Chat Completions
//! pipeline and back. Reuses the shared NVIDIA client, model catalogue,
//! concurrency permit, request guard, metrics, and streaming lifecycle — it
//! does not introduce a second inference pipeline or NVIDIA client.
//!
//! # Authentication
//!
//! Gemini clients authenticate with `x-goog-api-key: <key>` (or the legacy
//! `?key=` query parameter). NVProxy interprets either as the **local proxy
//! credential**, never the NVIDIA credential. The `key` query parameter is
//! treated as a secret: it is never logged, never included in request IDs or
//! error messages, and never persisted.

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures::Stream;
use serde_json::{Value, json};

use crate::adapters::gemini::models::{
    GeminiModelEntry, NVIDIA_BACKED_DESCRIPTION, display_name_from_id, gemini_model_name,
    model_list_response, model_response, strip_models_prefix,
};
use crate::adapters::gemini::request::gemini_request_to_openai;
use crate::adapters::gemini::response::openai_response_to_gemini;
use crate::adapters::gemini::stream::GeminiStreamTranslator;
use crate::adapters::gemini::tokens;
use crate::errors::Error;
use crate::middleware::request_id::RequestId;
use crate::providers::nvidia::NvidiaClient;
use crate::proxy::concurrency::RequestGuard;
use crate::state::AppState;

/// Query parameters for the model listing.
#[derive(Debug, Default, serde::Deserialize)]
pub struct GeminiModelsQuery {
    #[serde(default)]
    pub page_size: Option<usize>,
    #[serde(default)]
    pub page_token: Option<String>,
}

/// `GET /v1beta/models` — Gemini model listing.
///
/// Combines configured aliases and discovered NVIDIA models into Gemini's
/// `models` array. Uses the shared catalogue (TTL cache, single-flight).
pub async fn list_models(
    State(state): State<AppState>,
    Query(query): Query<GeminiModelsQuery>,
) -> Response {
    let entries = build_gemini_model_entries(&state).await;

    // Deduplicate by gemini name, preserving order.
    let mut seen = std::collections::BTreeSet::new();
    let mut models = Vec::new();
    for entry in entries {
        if seen.insert(entry.name.clone()) {
            models.push(entry);
        }
    }

    // Pagination (Gemini uses pageSize/pageToken). We page by sorted index.
    models.sort_by(|a, b| a.name.cmp(&b.name));
    let start = query
        .page_token
        .as_deref()
        .and_then(|t| t.parse::<usize>().ok())
        .unwrap_or(0);
    let page_size = query.page_size.unwrap_or(models.len()).max(1);
    let page: Vec<_> = models.into_iter().skip(start).take(page_size).collect();

    gemini_json(StatusCode::OK, model_list_response(page))
}

/// `GET /v1beta/models/{model}` — Gemini get-model.
///
/// `rest` is the wildcard path segment (the model name, without the
/// `/v1beta/models/` prefix).
pub async fn get_model(State(state): State<AppState>, Path(rest): Path<String>) -> Response {
    let name = strip_models_prefix(&rest);
    let resolved = match resolve_gemini_model(&state, name).await {
        Ok(r) => r,
        Err(e) => return gemini_error_response(e),
    };
    let entry = GeminiModelEntry {
        name: gemini_model_name(&resolved.nvidia_id),
        nvidia_id: resolved.nvidia_id.clone(),
        display_name: resolved
            .display_name
            .unwrap_or_else(|| display_name_from_id(&resolved.nvidia_id)),
        description: resolved
            .description
            .unwrap_or_else(|| NVIDIA_BACKED_DESCRIPTION.to_string()),
    };
    gemini_json(StatusCode::OK, model_response(&entry))
}

/// Dispatch `POST /v1beta/models/{model}:{action}` to the right handler.
///
/// Gemini encodes the action as a `:{action}` suffix on the model segment
/// (e.g. `models/qwen:generateContent`). Axum cannot mix a path parameter and a
/// literal in one segment, so the whole segment arrives via the wildcard and is
/// split here into `model` and `action`.
pub async fn gemini_model_action(
    state: State<AppState>,
    Path(rest): Path<String>,
    Query(_query): Query<GenerateQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // Split `{model}:{action}` on the last colon (model ids may contain `/` but
    // not `:`; the action is always after the final colon).
    let (model, action) = match rest.rsplit_once(':') {
        Some((m, a)) => (m.to_string(), a.to_string()),
        None => {
            return gemini_error_response(Error::BadRequest(format!(
                "expected a model action such as ':generateContent', got '{rest}'"
            )));
        }
    };

    match action.as_str() {
        "generateContent" => {
            generate_content_inner(state.0, model, headers, body, false, false).await
        }
        "streamGenerateContent" => {
            generate_content_inner(state.0, model, headers, body, true, true).await
        }
        "countTokens" => count_tokens_inner(state.0, body).await,
        other => gemini_error_response(Error::BadRequest(format!(
            "unsupported Gemini model action ':{}'",
            other
        ))),
    }
}

/// A resolved Gemini model: the upstream NVIDIA id plus optional metadata.
struct ResolvedGeminiModel {
    nvidia_id: String,
    display_name: Option<String>,
    description: Option<String>,
}

/// Resolve a Gemini model name to the upstream NVIDIA model id.
///
/// Resolution order:
/// 1. Configured alias map (`models.aliases`).
/// 2. The default model.
/// 3. A discovered catalogue model (exact id, or the Gemini slug reversed).
/// 4. Passthrough (unless strict), matching the OpenAI behavior.
async fn resolve_gemini_model(state: &AppState, name: &str) -> Result<ResolvedGeminiModel, Error> {
    let name = name.trim();
    if name.is_empty() {
        return state
            .config
            .models
            .default_model
            .clone()
            .map(|m| ResolvedGeminiModel {
                nvidia_id: m,
                display_name: None,
                description: None,
            })
            .ok_or_else(|| Error::BadRequest("model is required".into()));
    }

    // Configured alias.
    if let Some(target) = state.config.models.aliases.get(name) {
        return Ok(ResolvedGeminiModel {
            nvidia_id: target.clone(),
            display_name: None,
            description: None,
        });
    }

    // Discovered catalogue (exact id or Gemini-slug match).
    if state.config.models.discovery_enabled {
        let snap = state.catalog.get().await;
        if let Some(model) = snap.models.get(name) {
            return Ok(ResolvedGeminiModel {
                nvidia_id: model.id.clone(),
                display_name: None,
                description: None,
            });
        }
        // Try reversing the Gemini slug: `models/qwen-qwen4` → `qwen/qwen4`.
        // The slug replaces `/` with `-`; reverse by matching catalogue ids
        // whose slugified form equals the name.
        let slug = name.replace('-', "/");
        // Exact slugified match against discovered ids.
        for (id, model) in &snap.models {
            if id.replace('/', "-") == name {
                return Ok(ResolvedGeminiModel {
                    nvidia_id: model.id.clone(),
                    display_name: None,
                    description: None,
                });
            }
        }
        let _ = slug;
    }

    // Default model fallback.
    if let Some(default) = &state.config.models.default_model {
        // Only use the default when the requested name is empty-ish; otherwise
        // it is an unknown model.
        if state.config.models.aliases.is_empty() && !state.config.models.discovery_enabled {
            return Ok(ResolvedGeminiModel {
                nvidia_id: default.clone(),
                display_name: None,
                description: None,
            });
        }
    }

    if state.config.models.strict {
        return Err(Error::UnknownModel(name.to_string()));
    }
    Ok(ResolvedGeminiModel {
        nvidia_id: name.to_string(),
        display_name: None,
        description: None,
    })
}

/// Build the Gemini model entries from configured aliases + discovered models.
async fn build_gemini_model_entries(state: &AppState) -> Vec<GeminiModelEntry> {
    let config = &state.config;
    let mut entries = Vec::new();
    let mut seen_ids = std::collections::BTreeSet::new();

    // Configured aliases (alias name → upstream id).
    for (alias, target) in &config.models.aliases {
        if !seen_ids.insert(target.clone()) {
            continue;
        }
        entries.push(GeminiModelEntry {
            name: gemini_model_name(target),
            nvidia_id: target.clone(),
            display_name: display_name_from_id(target),
            description: NVIDIA_BACKED_DESCRIPTION.to_string(),
        });
        let _ = alias;
    }

    // Default model.
    if let Some(default) = &config.models.default_model {
        if seen_ids.insert(default.clone()) {
            entries.push(GeminiModelEntry {
                name: gemini_model_name(default),
                nvidia_id: default.clone(),
                display_name: display_name_from_id(default),
                description: NVIDIA_BACKED_DESCRIPTION.to_string(),
            });
        }
    }

    // Discovered models.
    if config.models.discovery_enabled {
        let snap = state.catalog.get().await;
        for id in snap.models.keys() {
            if !seen_ids.insert(id.clone()) {
                continue;
            }
            entries.push(GeminiModelEntry {
                name: gemini_model_name(id),
                nvidia_id: id.clone(),
                display_name: display_name_from_id(id),
                description: NVIDIA_BACKED_DESCRIPTION.to_string(),
            });
        }
    }

    entries
}

/// Query parameters for generation (the `alt=sse` streaming switch).
#[derive(Debug, Default, serde::Deserialize)]
pub struct GenerateQuery {
    #[serde(default)]
    pub alt: Option<String>,
    /// The legacy Gemini `?key=` query parameter. Treated as a secret and
    /// consumed by the auth middleware; never logged or persisted.
    #[serde(default)]
    pub key: Option<String>,
}

/// Shared generation handler.
#[allow(clippy::too_many_arguments)]
async fn generate_content_inner(
    state: AppState,
    model: String,
    headers: HeaderMap,
    body: Bytes,
    stream: bool,
    _is_stream_route: bool,
) -> Response {
    let request_id = RequestId::new_from_headers(&headers);

    // Body-size limit.
    if body.len() > state.config.server.max_request_body_bytes {
        state
            .metrics
            .rejected_requests
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return gemini_error_response(Error::PayloadTooLarge {
            limit: state.config.server.max_request_body_bytes,
        });
    }

    // Concurrency permit held for the response lifetime.
    let Some(permit) = state.acquire_permit().await else {
        state
            .metrics
            .rejected_requests
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return gemini_error_response(Error::Overloaded);
    };

    // Parse the Gemini request.
    let incoming: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return gemini_error_response(Error::InvalidJson(e.to_string())),
    };

    // Resolve the model.
    let name = strip_models_prefix(&model);
    let resolved = match resolve_gemini_model(&state, name).await {
        Ok(r) => r,
        Err(e) => return gemini_error_response(e),
    };
    let upstream_model = resolved.nvidia_id;
    // The client-visible model is the Gemini name the client used.
    let client_model = gemini_model_name(&upstream_model);

    // Convert to OpenAI Chat Completions.
    let mut openai_body = match gemini_request_to_openai(&upstream_model, incoming) {
        Ok(b) => b,
        Err(e) => return gemini_error_response(e),
    };
    if stream {
        openai_body["stream"] = json!(true);
        // Ask NVIDIA to include a final usage chunk in the stream so Gemini
        // clients receive `usageMetadata`. Without this, NVIDIA omits usage.
        openai_body["stream_options"] = json!({ "include_usage": true });
    }

    let mut guard = RequestGuard::new(state.metrics.clone());
    if stream {
        state
            .metrics
            .streaming_requests
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        state
            .metrics
            .gemini_streaming_requests
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    state
        .metrics
        .gemini_requests
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    let client = match NvidiaClient::new(&state.http_client, &state.config) {
        Ok(c) => c,
        Err(e) => {
            guard.failure();
            return gemini_error_response(e);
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

/// Handle a non-streaming generation request.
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
            match openai_response_to_gemini(&value, &client_model) {
                Ok(gemini_resp) => {
                    // Record actual token usage and tool-call activity from the
                    // upstream response (shared counters; recorded once).
                    record_gemini_usage(&metrics, &value, &gemini_resp);
                    let mut response = gemini_json(StatusCode::OK, gemini_resp);
                    add_request_id(&mut response, &request_id);
                    guard.success();
                    response
                }
                Err(e) => {
                    guard.failure();
                    metrics
                        .gemini_failed_requests
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    gemini_error_response(e)
                }
            }
        }
        Err(e) => {
            guard.failure();
            metrics
                .gemini_failed_requests
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            gemini_error_response(e)
        }
    }
}

/// Record token usage and tool-call activity for a Gemini response.
///
/// Usage is recorded exactly once per request (here, at the adapter boundary),
/// accounting for the shared OpenAI/Anthropic/Gemini counters without
/// double-counting. Reasoning tokens are a breakdown of output, never added to
/// output.
fn record_gemini_usage(
    metrics: &std::sync::Arc<crate::state::Metrics>,
    value: &Value,
    gemini_resp: &Value,
) {
    if let Some(usage) = crate::providers::nvidia::response::extract_usage(value) {
        metrics.record_usage(
            usage.input,
            usage.output,
            usage.reasoning,
            usage.cached_input,
        );
    }
    // Count a tool-call request when the Gemini response contains a functionCall.
    let has_tool_call = gemini_resp
        .get("candidates")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|c| c.get("content"))
        .and_then(|content| content.get("parts"))
        .and_then(|v| v.as_array())
        .map(|parts| parts.iter().any(|p| p.get("functionCall").is_some()))
        .unwrap_or(false);
    if has_tool_call {
        metrics
            .gemini_tool_call_requests
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Handle a streaming generation request.
#[allow(clippy::too_many_arguments)]
async fn handle_stream(
    client: NvidiaClient<'_>,
    openai_body: Value,
    client_model: String,
    guard: RequestGuard,
    request_id: RequestId,
    permit: tokio::sync::OwnedSemaphorePermit,
    headers: &HeaderMap,
) -> Response {
    let response = match client.chat_completion_stream(openai_body, headers).await {
        Ok(r) => r,
        Err(e) => {
            let mut guard = guard;
            guard.failure();
            return gemini_error_response(e);
        }
    };

    let translator = GeminiStreamTranslator::new(client_model);
    let stream = GeminiStream::new(response.bytes_stream(), translator, guard, permit);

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
        Err(_) => gemini_error_response(Error::Internal),
    }
}

/// A stream that translates upstream OpenAI SSE bytes into Gemini SSE frames and
/// finalizes the translator when the upstream ends. Owns the guard and permit so
/// both are released exactly when the stream completes or is cancelled.
struct GeminiStream {
    inner: std::pin::Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    translator: GeminiStreamTranslator,
    guard: Option<RequestGuard>,
    _permit: Option<tokio::sync::OwnedSemaphorePermit>,
    pending: Vec<u8>,
    done: bool,
}

impl GeminiStream {
    fn new(
        inner: impl Stream<Item = Result<Bytes, reqwest::Error>> + Send + Unpin + 'static,
        translator: GeminiStreamTranslator,
        guard: RequestGuard,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> Self {
        Self {
            inner: Box::pin(inner),
            translator,
            guard: Some(guard),
            _permit: Some(permit),
            pending: Vec::new(),
            done: false,
        }
    }
}

impl Stream for GeminiStream {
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

impl GeminiStream {
    fn finalize(
        &mut self,
        errored: bool,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<Bytes, axum::Error>>> {
        use std::task::Poll;
        self.done = true;

        let frames = self.translator.finish(errored).unwrap_or_default();
        let payload = frames.concat();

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

/// `POST /v1beta/models/{model}:countTokens` — Gemini token counting.
///
/// Returns a clearly-labeled estimate (NVIDIA has no preflight tokenizer for
/// these models). Marked with `x-nvproxy-token-count-mode: estimated`.
async fn count_tokens_inner(state: AppState, body: Bytes) -> Response {
    if body.len() > state.config.server.max_request_body_bytes {
        state
            .metrics
            .rejected_requests
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return gemini_error_response(Error::PayloadTooLarge {
            limit: state.config.server.max_request_body_bytes,
        });
    }

    let incoming: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return gemini_error_response(Error::InvalidJson(e.to_string())),
    };

    let (resp, has_uncountable) = match tokens::count_tokens(&incoming) {
        Ok(r) => r,
        Err(e) => return gemini_error_response(e),
    };

    let mut response = gemini_json(StatusCode::OK, resp);
    response.headers_mut().insert(
        "x-nvproxy-token-count-mode",
        axum::http::HeaderValue::from_static("estimated"),
    );
    if has_uncountable {
        response.headers_mut().insert(
            "x-nvproxy-token-count-approximate",
            axum::http::HeaderValue::from_static("true"),
        );
    }
    response
}

/// Build a Gemini JSON response.
fn gemini_json(status: StatusCode, value: Value) -> Response {
    (status, axum::Json(value)).into_response()
}

/// Build a Gemini-compatible error response.
fn gemini_error_response(err: Error) -> Response {
    let status = err.status();
    let body = err.to_gemini_error();
    (status, axum::Json(body)).into_response()
}

/// Add a request ID header.
fn add_request_id(response: &mut Response, request_id: &RequestId) {
    if let Ok(val) = request_id.0.parse::<axum::http::HeaderValue>() {
        response.headers_mut().insert("x-request-id", val);
    }
}
