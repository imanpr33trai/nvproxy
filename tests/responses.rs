//! Integration tests for the OpenAI Responses API (`POST /v1/responses`).
//!
//! Exercises the full request path against the mock NVIDIA provider:
//! non-streaming and streaming generation, tool calls, model routing,
//! authentication, and error handling.

mod common;

use common::{spawn_mock_provider, spawn_proxy};
use futures::StreamExt;
use nvproxy::config::Config;
use nvproxy::state::AppState;
use serde_json::{Value, json};

/// Build a state pointed at the mock provider.
fn responses_state(base_url: &str) -> AppState {
    let mut cfg = Config::default();
    cfg.auth.enabled = false;
    cfg.server.host = "127.0.0.1".to_string();
    cfg.provider.nvidia.base_url = base_url.to_string();
    cfg.provider.nvidia.api_key = Some("test-nvidia-key".to_string());
    cfg.provider.nvidia.configured = true;
    cfg.models.default_model = Some("nvidia/mock-model".to_string());
    AppState::new(cfg).unwrap()
}

/// Build a state with auth enabled and a known proxy key.
fn responses_state_auth(base_url: &str, proxy_key: &str) -> AppState {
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

/// A basic non-streaming Responses request.
fn responses_request() -> Value {
    json!({
        "model": "nvidia/mock-model",
        "input": [{ "type": "message", "role": "user", "content": "Hello" }],
        "stream": false
    })
}

/// Collect a streaming response body into a single string.
async fn collect_body(resp: reqwest::Response) -> String {
    let mut stream = resp.bytes_stream();
    let mut full = String::new();
    while let Some(chunk) = stream.next().await {
        full.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
    }
    full
}

// ---------------------------------------------------------------------------
// R1 — routing + authentication
// ---------------------------------------------------------------------------

#[tokio::test]
async fn route_exists_non_streaming() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = responses_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .json(&responses_request())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["object"], "response");
    assert_eq!(body["status"], "completed");
}

#[tokio::test]
async fn invalid_json_rejected() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = responses_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .header("content-type", "application/json")
        .body("{not valid json")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let body: Value = resp.json().await.unwrap();
    assert!(body["error"]["message"].is_string());
}

#[tokio::test]
async fn missing_auth_returns_401() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = responses_state_auth(&mock.base_url, "secret-proxy-key");
    let (base, _handle) = spawn_proxy(state).await;

    // No Authorization header.
    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .json(&responses_request())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);

    // Wrong key.
    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .bearer_auth("wrong-key")
        .json(&responses_request())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);

    // Correct Bearer key (Codex's mechanism).
    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .bearer_auth("secret-proxy-key")
        .json(&responses_request())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn unsupported_method_rejected() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = responses_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let resp = reqwest::Client::new()
        .get(format!("{base}/v1/responses"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 405);
}

#[tokio::test]
async fn previous_response_id_rejected() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = responses_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let mut req = responses_request();
    req["previous_response_id"] = json!("resp_abc");
    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .json(&req)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let body: Value = resp.json().await.unwrap();
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("stateless")
    );
}

#[tokio::test]
async fn unknown_model_strict_rejected() {
    let mock = spawn_mock_provider(Default::default()).await;
    let mut cfg = Config::default();
    cfg.auth.enabled = false;
    cfg.server.host = "127.0.0.1".to_string();
    cfg.provider.nvidia.base_url = mock.base_url.clone();
    cfg.provider.nvidia.api_key = Some("test-nvidia-key".to_string());
    cfg.provider.nvidia.configured = true;
    cfg.models.strict = true;
    let state = AppState::new(cfg).unwrap();
    let (base, _handle) = spawn_proxy(state).await;

    let req = json!({
        "model": "totally-unknown-model",
        "input": "hi",
        "stream": false
    });
    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .json(&req)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
}

// ---------------------------------------------------------------------------
// R3 — non-streaming response
// ---------------------------------------------------------------------------

#[tokio::test]
async fn non_streaming_response_shape() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = responses_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .json(&responses_request())
        .send()
        .await
        .unwrap();
    let body: Value = resp.json().await.unwrap();

    assert_eq!(body["object"], "response");
    assert_eq!(body["status"], "completed");
    assert!(body["id"].as_str().unwrap().starts_with("resp_"));
    assert!(body["created_at"].is_number());
    assert_eq!(body["model"], "nvidia/mock-model");
    assert!(body["output"].is_array());
    // Usage is present (the mock reports usage).
    assert!(body["usage"]["input_tokens"].is_number());
    assert!(body["usage"]["output_tokens"].is_number());
    assert!(body["usage"]["total_tokens"].is_number());
}

#[tokio::test]
async fn non_streaming_tool_call() {
    let mock = spawn_mock_provider(common::MockConfig {
        tool_call: true,
        ..Default::default()
    })
    .await;
    let state = responses_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let req = json!({
        "model": "nvidia/mock-model",
        "input": [{ "type": "message", "role": "user", "content": "read the file" }],
        "tools": [{ "type": "function", "name": "Read", "parameters": { "type": "object" } }],
        "stream": false
    });
    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .json(&req)
        .send()
        .await
        .unwrap();
    let body: Value = resp.json().await.unwrap();

    let fc = body["output"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["type"] == "function_call")
        .expect("function_call item");
    assert!(fc["call_id"].as_str().unwrap().starts_with("call_"));
    assert_eq!(fc["name"], "Read");
    // Arguments must be a valid JSON string.
    let args = fc["arguments"].as_str().unwrap();
    assert!(serde_json::from_str::<Value>(args).is_ok());
}

// ---------------------------------------------------------------------------
// R4 — streaming
// ---------------------------------------------------------------------------

#[tokio::test]
async fn streaming_event_lifecycle() {
    let mock = spawn_mock_provider(common::MockConfig {
        stream: true,
        ..Default::default()
    })
    .await;
    let state = responses_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let req = json!({
        "model": "nvidia/mock-model",
        "input": [{ "type": "message", "role": "user", "content": "Hello" }],
        "stream": true
    });
    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .json(&req)
        .send()
        .await
        .unwrap();
    assert!(
        resp.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let full = collect_body(resp).await;

    assert!(full.contains("event: response.created"));
    assert!(full.contains("event: response.in_progress"));
    assert!(full.contains("event: response.output_item.added"));
    assert!(full.contains("event: response.output_text.delta"));
    assert!(full.contains("event: response.output_text.done"));
    assert!(full.contains("event: response.output_item.done"));
    assert!(full.contains("event: response.completed"));
    // Exactly one terminal event.
    assert_eq!(full.matches("event: response.completed").count(), 1);
    // No literal [DONE] leaked.
    assert!(!full.contains("[DONE]"));
    // Terminal usage present (mock reports usage).
    assert!(full.contains("\"input_tokens\""));
    assert!(full.contains("\"output_tokens\""));
    assert!(full.contains("\"total_tokens\""));
}

#[tokio::test]
async fn streaming_tool_call_complete_item() {
    let mock = spawn_mock_provider(common::MockConfig {
        stream_tools: true,
        ..Default::default()
    })
    .await;
    let state = responses_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let req = json!({
        "model": "nvidia/mock-model",
        "input": [{ "type": "message", "role": "user", "content": "read it" }],
        "tools": [{ "type": "function", "name": "Read", "parameters": { "type": "object" } }],
        "stream": true
    });
    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .json(&req)
        .send()
        .await
        .unwrap();
    let full = collect_body(resp).await;

    assert!(full.contains("event: response.output_item.added"));
    assert!(full.contains("event: response.function_call_arguments.done"));
    assert!(full.contains("event: response.output_item.done"));
    assert!(full.contains("event: response.completed"));
    // The completed function_call item is present with a call_id.
    assert!(full.contains("\"call_id\""));
}

// ---------------------------------------------------------------------------
// Regression — other protocols unaffected
// ---------------------------------------------------------------------------

#[tokio::test]
async fn openai_chat_still_works() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = responses_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let req = json!({
        "model": "nvidia/mock-model",
        "messages": [{ "role": "user", "content": "hi" }],
        "stream": false
    });
    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/chat/completions"))
        .json(&req)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["object"], "chat.completion");
}
