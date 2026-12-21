//! Shared integration-test helpers: a mock NVIDIA-compatible provider and
//! helpers to build a proxy [`AppState`] pointed at it.

#![allow(dead_code)]

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use nvproxy::config::Config;
use nvproxy::state::AppState;

/// Configuration for the mock NVIDIA provider.
#[derive(Debug, Clone, Default)]
pub struct MockConfig {
    /// If set, the mock returns this HTTP status instead of a normal response.
    pub error_status: Option<u16>,
    /// If set, the mock returns this body on error.
    pub error_body: Option<String>,
    /// If true, respond with a streaming SSE response.
    pub stream: bool,
    /// If true, delay the response by this many milliseconds.
    pub delay_ms: Option<u64>,
    /// If true, interrupt the connection mid-stream (for streaming tests).
    pub interrupt_stream: bool,
    /// If true, return a malformed (non-JSON) response.
    pub malformed: bool,
    /// If set, the mock returns `error_status` for the first N requests, then
    /// succeeds. Used to test retry behavior.
    pub fail_first_n: Option<usize>,
    /// If true, stream a tool-call response (for Anthropic tool streaming tests).
    pub stream_tools: bool,
    /// If true, return a non-streaming tool-call response (for Responses tests).
    pub tool_call: bool,
    /// If true, stream a reasoning response (reasoning_content deltas followed
    /// by text), for Anthropic thinking-block streaming tests.
    pub stream_reasoning: bool,
    /// If true, stream a reasoning-only response that exhausts its token budget
    /// (finish_reason "length" with no answer text).
    pub stream_reasoning_only: bool,
}

/// State shared by the mock provider handlers.
#[derive(Clone)]
pub struct MockState {
    pub config: MockConfig,
    /// Requests received by the mock, for assertions.
    pub requests: Arc<std::sync::Mutex<Vec<Value>>>,
    /// Headers received on the last request.
    pub last_headers: Arc<std::sync::Mutex<Option<HeaderMap>>>,
    /// Total number of chat-completions requests received (for fail_first_n).
    pub request_count: Arc<std::sync::atomic::AtomicUsize>,
}

/// Spawn a mock NVIDIA provider on a random loopback port.
/// Returns the base URL (e.g. `http://127.0.0.1:PORT/v1`) and the join handle.
pub async fn spawn_mock(mock: MockConfig) -> (String, tokio::task::JoinHandle<()>) {
    let state = MockState {
        config: mock,
        requests: Arc::new(std::sync::Mutex::new(Vec::new())),
        last_headers: Arc::new(std::sync::Mutex::new(None)),
        request_count: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    };

    let app = Router::new()
        .route("/v1/chat/completions", post(chat_completions))
        .route("/v1/models", post(models))
        .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    (format!("http://{addr}/v1"), handle)
}

/// A mock provider whose requests are recorded, for assertions.
pub struct MockProvider {
    pub base_url: String,
    pub handle: tokio::task::JoinHandle<()>,
    pub requests: Arc<std::sync::Mutex<Vec<Value>>>,
    pub last_headers: Arc<std::sync::Mutex<Option<HeaderMap>>>,
}

/// Spawn a mock provider and return a handle for assertions.
pub async fn spawn_mock_provider(mock: MockConfig) -> MockProvider {
    let state = MockState {
        config: mock,
        requests: Arc::new(std::sync::Mutex::new(Vec::new())),
        last_headers: Arc::new(std::sync::Mutex::new(None)),
        request_count: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    };
    let requests = state.requests.clone();
    let last_headers = state.last_headers.clone();

    let app = Router::new()
        .route("/v1/chat/completions", post(chat_completions))
        .route("/v1/models", post(models).get(models_list))
        .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    MockProvider {
        base_url: format!("http://{addr}/v1"),
        handle,
        requests,
        last_headers,
    }
}

impl MockProvider {
    /// Number of requests received.
    pub fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    /// The bodies of all received requests.
    pub fn request_bodies(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }

    /// The headers of the last received request.
    pub fn last_request_headers(&self) -> Option<HeaderMap> {
        self.last_headers.lock().unwrap().clone()
    }
}

/// The mock chat-completions handler.
async fn chat_completions(
    State(state): State<MockState>,
    headers: HeaderMap,
    body: String,
) -> Response {
    // Record the request.
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    state.requests.lock().unwrap().push(parsed);
    *state.last_headers.lock().unwrap() = Some(headers);
    let n = state
        .request_count
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);

    // Apply configured behavior.
    if let Some(delay) = state.config.delay_ms {
        tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
    }

    // fail_first_n: return the error status for the first N requests, then succeed.
    let fail_first_n_active = state
        .config
        .fail_first_n
        .map(|limit| n < limit)
        .unwrap_or(false);

    let error_status = if fail_first_n_active {
        // Use a retryable status by default for fail_first_n.
        Some(state.config.error_status.unwrap_or(503))
    } else {
        state.config.error_status
    };

    if let Some(status) = error_status {
        let body = state.config.error_body.clone().unwrap_or_else(|| {
            json!({"error": {"message": "mock error", "type": "mock", "code": "mock"}}).to_string()
        });
        return (
            StatusCode::from_u16(status).unwrap(),
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            body,
        )
            .into_response();
    }

    if state.config.malformed {
        return (
            StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            "this is not valid json {{{",
        )
            .into_response();
    }

    if state.config.stream_tools {
        return tool_streaming_response();
    }

    if state.config.tool_call {
        return tool_call_response();
    }

    if state.config.stream_reasoning {
        return reasoning_streaming_response(false);
    }

    if state.config.stream_reasoning_only {
        return reasoning_streaming_response(true);
    }

    if state.config.stream {
        return streaming_response(state.config.interrupt_stream);
    }

    // Normal JSON response.
    let response = json!({
        "id": "chatcmpl-mock",
        "object": "chat.completion",
        "model": "nvidia/mock-model",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "Hello from mock"},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
    });
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        response.to_string(),
    )
        .into_response()
}

/// Build a non-streaming tool-call response.
fn tool_call_response() -> Response {
    let response = json!({
        "id": "chatcmpl-mock",
        "object": "chat.completion",
        "model": "nvidia/mock-model",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call_mock_1",
                    "type": "function",
                    "function": { "name": "Read", "arguments": "{\"path\":\"src/main.rs\"}" }
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": {"prompt_tokens": 10, "completion_tokens": 8, "total_tokens": 18}
    });
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        response.to_string(),
    )
        .into_response()
}

/// Build a streaming SSE response, optionally interrupting mid-stream.
fn streaming_response(interrupt: bool) -> Response {
    let stream = async_stream::stream! {
        // A few SSE events.
        yield Ok::<_, std::io::Error>(bytes::Bytes::from(
            "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hello\"},\"finish_reason\":null}]}\n\n",
        ));
        yield Ok(bytes::Bytes::from(
            "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\" world\"},\"finish_reason\":null}]}\n\n",
        ));
        // Usage chunk.
        yield Ok(bytes::Bytes::from(
            "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5,\"total_tokens\":15}}\n\n",
        ));
        if interrupt {
            // Abruptly terminate without [DONE].
            return;
        }
        yield Ok(bytes::Bytes::from("data: [DONE]\n\n"));
    };

    Response::builder()
        .status(StatusCode::OK)
        .header(axum::http::header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from_stream(stream))
        .unwrap()
}

/// Build a streaming SSE response that emits a tool call with partial JSON
/// arguments (for Anthropic tool-call streaming tests).
fn tool_streaming_response() -> Response {
    let stream = async_stream::stream! {
        // Role delta → triggers message_start in the translator.
        yield Ok::<_, std::io::Error>(bytes::Bytes::from(
            "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\"},\"finish_reason\":null}]}\n\n",
        ));
        // Tool call start with id + name.
        yield Ok(bytes::Bytes::from(
            "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_mock_1\",\"type\":\"function\",\"function\":{\"name\":\"Read\",\"arguments\":\"\"}}]},\"finish_reason\":null}]}\n\n",
        ));
        // Partial arguments.
        yield Ok(bytes::Bytes::from(
            "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"path\\\":\"}}]},\"finish_reason\":null}]}\n\n",
        ));
        yield Ok(bytes::Bytes::from(
            "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"src/main.rs\\\"}\"}}]},\"finish_reason\":null}]}\n\n",
        ));
        // Finish with tool_calls.
        yield Ok(bytes::Bytes::from(
            "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        ));
        yield Ok(bytes::Bytes::from("data: [DONE]\n\n"));
    };

    Response::builder()
        .status(StatusCode::OK)
        .header(axum::http::header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from_stream(stream))
        .unwrap()
}

/// Build a streaming SSE response with reasoning_content deltas.
///
/// When `reasoning_only` is true, the stream exhausts its token budget during
/// reasoning (finish_reason "length") and emits no answer text — mirroring the
/// observed `thinkingmachines/inkling-2-mini` behavior under a tight budget.
fn reasoning_streaming_response(reasoning_only: bool) -> Response {
    let stream = async_stream::stream! {
        // Role delta → triggers message_start in the translator.
        yield Ok::<_, std::io::Error>(bytes::Bytes::from(
            "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\"},\"finish_reason\":null}]}\n\n",
        ));
        // Reasoning deltas.
        yield Ok(bytes::Bytes::from(
            "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"Let me \"},\"finish_reason\":null}]}\n\n",
        ));
        yield Ok(bytes::Bytes::from(
            "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"think about this.\"},\"finish_reason\":null}]}\n\n",
        ));
        if !reasoning_only {
            // Answer text deltas.
            yield Ok(bytes::Bytes::from(
                "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"The answer\"},\"finish_reason\":null}]}\n\n",
            ));
            yield Ok(bytes::Bytes::from(
                "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\" is 42.\"},\"finish_reason\":null}]}\n\n",
            ));
            // Finish with stop.
            yield Ok(bytes::Bytes::from(
                "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            ));
        } else {
            // Budget exhausted during reasoning.
            yield Ok(bytes::Bytes::from(
                "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"length\"}]}\n\n",
            ));
        }
        // Usage chunk.
        yield Ok(bytes::Bytes::from(
            "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":25,\"total_tokens\":35}}\n\n",
        ));
        yield Ok(bytes::Bytes::from("data: [DONE]\n\n"));
    };

    Response::builder()
        .status(StatusCode::OK)
        .header(axum::http::header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from_stream(stream))
        .unwrap()
}

/// The mock models handler.
async fn models() -> Response {
    let response = json!({
        "object": "list",
        "data": [
            {"id": "nvidia/mock-model", "object": "model", "owned_by": "nvidia"}
        ]
    });
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        response.to_string(),
    )
        .into_response()
}

/// The mock GET /v1/models handler (used by dynamic discovery).
async fn models_list() -> Response {
    let response = json!({
        "object": "list",
        "data": [
            {"id": "nvidia/mock-model", "object": "model", "owned_by": "nvidia"},
            {"id": "discovered/extra-model", "object": "model", "owned_by": "discovered"}
        ]
    });
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        response.to_string(),
    )
        .into_response()
}

/// Build an [`AppState`] configured to point at the given mock base URL, with
/// auth disabled for test simplicity.
pub fn test_state(base_url: &str) -> AppState {
    let mut cfg = Config::default();
    cfg.auth.enabled = false;
    cfg.server.host = "127.0.0.1".to_string();
    cfg.provider.nvidia.base_url = base_url.to_string();
    cfg.provider.nvidia.api_key = Some("test-nvidia-key".to_string());
    cfg.provider.nvidia.configured = true;
    cfg.models.default_model = Some("nvidia/mock-model".to_string());
    AppState::new(cfg).unwrap()
}

/// Build a test [`AppState`] with auth enabled and a known proxy key.
pub fn test_state_with_auth(base_url: &str, proxy_key: &str) -> AppState {
    let mut cfg = Config::default();
    cfg.auth.enabled = true;
    cfg.auth.api_key = Some(proxy_key.to_string());
    cfg.server.host = "127.0.0.1".to_string();
    cfg.provider.nvidia.base_url = base_url.to_string();
    cfg.provider.nvidia.api_key = Some("test-nvidia-key".to_string());
    cfg.provider.nvidia.configured = true;
    cfg.models.default_model = Some("nvidia/mock-model".to_string());
    AppState::new(cfg).unwrap()
}

/// Start the proxy router on a random port and return its base URL.
pub async fn spawn_proxy(state: AppState) -> (String, tokio::task::JoinHandle<()>) {
    use nvproxy::app::build_router;
    let router = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (format!("http://{addr}"), handle)
}
