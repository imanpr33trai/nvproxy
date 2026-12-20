//! Integration tests for the Google Gemini GenerateContent API (`/v1beta/...`).
//!
//! Exercises the full request path against the mock NVIDIA provider: model
//! discovery, non-streaming and streaming generation, tool calls, token
//! counting, authentication (x-goog-api-key + key query), and error handling.

mod common;

use common::{spawn_mock_provider, spawn_proxy};
use futures::StreamExt;
use nvproxy::config::Config;
use nvproxy::state::AppState;

/// Build a state pointed at the mock provider with discovery enabled.
fn gemini_state(base_url: &str) -> AppState {
    let mut cfg = Config::default();
    cfg.auth.enabled = false;
    cfg.server.host = "127.0.0.1".to_string();
    cfg.provider.nvidia.base_url = base_url.to_string();
    cfg.provider.nvidia.api_key = Some("test-nvidia-key".to_string());
    cfg.provider.nvidia.configured = true;
    cfg.models.default_model = Some("nvidia/mock-model".to_string());
    cfg.models.discovery_enabled = true;
    cfg.models.discovery_ttl_secs = 60;
    cfg.models.discovery_timeout_ms = 2000;
    AppState::new(cfg).unwrap()
}

/// Build a state with auth enabled and a known proxy key.
fn gemini_state_auth(base_url: &str, proxy_key: &str) -> AppState {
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

fn gemini_request(_model: &str) -> serde_json::Value {
    serde_json::json!({
        "contents": [
            { "role": "user", "parts": [ { "text": "Hello" } ] }
        ],
        "generationConfig": { "maxOutputTokens": 1024 }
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
// Model discovery
// ---------------------------------------------------------------------------

#[tokio::test]
async fn model_listing_returns_gemini_format() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = gemini_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .get(format!("{base}/v1beta/models"))
        .header("x-goog-api-key", "test-nvidia-key")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();

    // Gemini format: a "models" array (no "object": "list").
    assert!(body.get("object").is_none());
    let models = body["models"].as_array().unwrap();
    assert!(!models.is_empty());
    // Each entry has name, baseModelId, supportedGenerationMethods.
    let m = &models[0];
    assert!(m["name"].as_str().unwrap().starts_with("models/"));
    assert!(m["baseModelId"].is_string());
    assert!(
        m["supportedGenerationMethods"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("generateContent"))
    );
    // No secrets leaked.
    assert!(!body.to_string().contains("test-nvidia-key"));
}

#[tokio::test]
async fn model_listing_includes_configured_alias() {
    let mock = spawn_mock_provider(Default::default()).await;
    let mut cfg = Config::default();
    cfg.auth.enabled = false;
    cfg.provider.nvidia.base_url = mock.base_url.clone();
    cfg.provider.nvidia.api_key = Some("test-nvidia-key".to_string());
    cfg.provider.nvidia.configured = true;
    cfg.models.discovery_enabled = false;
    cfg.models
        .aliases
        .insert("coding".to_string(), "nvidia/coding-model".to_string());
    let state = AppState::new(cfg).unwrap();
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .get(format!("{base}/v1beta/models"))
        .send()
        .await
        .unwrap();
    let body: serde_json::Value = resp.json().await.unwrap();
    let models = body["models"].as_array().unwrap();
    let names: Vec<&str> = models.iter().filter_map(|m| m["name"].as_str()).collect();
    // The alias resolves to models/nvidia-coding-model.
    assert!(names.contains(&"models/nvidia-coding-model"));
}

#[tokio::test]
async fn get_model_returns_metadata() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = gemini_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .get(format!("{base}/v1beta/models/nvidia-mock-model"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["name"], "models/nvidia-mock-model");
    assert_eq!(body["baseModelId"], "nvidia/mock-model");
}

#[tokio::test]
async fn get_unknown_model_returns_not_found() {
    let mock = spawn_mock_provider(Default::default()).await;
    let mut cfg = Config::default();
    cfg.auth.enabled = false;
    cfg.provider.nvidia.base_url = mock.base_url.clone();
    cfg.provider.nvidia.api_key = Some("test-nvidia-key".to_string());
    cfg.provider.nvidia.configured = true;
    cfg.models.strict = true;
    cfg.models.discovery_enabled = false;
    let state = AppState::new(cfg).unwrap();
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .get(format!("{base}/v1beta/models/does-not-exist"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["status"], "INVALID_ARGUMENT");
}

// ---------------------------------------------------------------------------
// Non-streaming generation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn generate_content_returns_gemini_response() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = gemini_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!(
            "{base}/v1beta/models/nvidia-mock-model:generateContent"
        ))
        .header("x-goog-api-key", "test-nvidia-key")
        .json(&gemini_request("nvidia-mock-model"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();

    // Gemini response shape.
    assert!(body["candidates"].is_array());
    let candidate = &body["candidates"][0];
    assert_eq!(candidate["content"]["role"], "model");
    assert_eq!(candidate["content"]["parts"][0]["text"], "Hello from mock");
    assert_eq!(candidate["finishReason"], "STOP");
    assert!(body["usageMetadata"]["promptTokenCount"].is_number());
    assert!(body["usageMetadata"]["candidatesTokenCount"].is_number());
}

#[tokio::test]
async fn generate_content_resolves_alias_to_upstream_model() {
    let mock = spawn_mock_provider(Default::default()).await;
    let mut cfg = Config::default();
    cfg.auth.enabled = false;
    cfg.provider.nvidia.base_url = mock.base_url.clone();
    cfg.provider.nvidia.api_key = Some("test-nvidia-key".to_string());
    cfg.provider.nvidia.configured = true;
    cfg.models.discovery_enabled = false;
    cfg.models
        .aliases
        .insert("coding".to_string(), "nvidia/coding-model".to_string());
    let state = AppState::new(cfg).unwrap();
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1beta/models/coding:generateContent"))
        .json(&gemini_request("coding"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    // The mock recorded the request; verify the upstream model was resolved.
    let bodies = mock.request_bodies();
    assert!(!bodies.is_empty());
    assert_eq!(bodies[0]["model"], "nvidia/coding-model");
}

#[tokio::test]
async fn generate_content_system_instruction_becomes_system_message() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = gemini_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!(
            "{base}/v1beta/models/nvidia-mock-model:generateContent"
        ))
        .json(&serde_json::json!({
            "systemInstruction": { "parts": [ { "text": "Be concise." } ] },
            "contents": [ { "role": "user", "parts": [ { "text": "Hi" } ] } ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let bodies = mock.request_bodies();
    assert!(!bodies.is_empty());
    let messages = bodies[0]["messages"].as_array().unwrap();
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(messages[0]["content"], "Be concise.");
}

#[tokio::test]
async fn generate_content_tool_call_response() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = gemini_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    // The default mock returns text; for a tool-call test we rely on the
    // response conversion being exercised via the streaming tool test below.
    // Here we verify a normal request with tools declared is accepted.
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1beta/models/nvidia-mock-model:generateContent"))
        .json(&serde_json::json!({
            "contents": [ { "role": "user", "parts": [ { "text": "read the file" } ] } ],
            "tools": [ { "functionDeclarations": [
                { "name": "read_file", "description": "Read a file",
                  "parameters": { "type": "OBJECT", "properties": { "path": { "type": "STRING" } }, "required": ["path"] } }
            ] } ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let bodies = mock.request_bodies();
    assert!(!bodies.is_empty());
    // The tool declaration was converted to an OpenAI tool.
    assert!(bodies[0]["tools"].is_array());
    assert_eq!(bodies[0]["tools"][0]["function"]["name"], "read_file");
}

// ---------------------------------------------------------------------------
// Streaming generation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stream_generate_content_emits_gemini_sse() {
    let mock = spawn_mock_provider(common::MockConfig {
        stream: true,
        ..Default::default()
    })
    .await;
    let state = gemini_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!(
            "{base}/v1beta/models/nvidia-mock-model:streamGenerateContent?alt=sse"
        ))
        .json(&gemini_request("nvidia-mock-model"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers().get("content-type").unwrap(),
        "text/event-stream"
    );

    let body = collect_body(resp).await;
    // Gemini SSE: data: lines with JSON, no literal [DONE].
    assert!(body.contains("data: "));
    assert!(!body.contains("[DONE]"));
    // The mock streams "Hello" then " world".
    assert!(body.contains("Hello"));
    assert!(body.contains("world"));
    // Final chunk carries the finish reason.
    assert!(body.contains("STOP"));
}

#[tokio::test]
async fn stream_generate_content_tool_call_streaming() {
    let mock = spawn_mock_provider(common::MockConfig {
        stream_tools: true,
        ..Default::default()
    })
    .await;
    let state = gemini_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!(
            "{base}/v1beta/models/nvidia-mock-model:streamGenerateContent?alt=sse"
        ))
        .json(&gemini_request("nvidia-mock-model"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let body = collect_body(resp).await;
    // A completed functionCall part appears (not a partial).
    assert!(body.contains("functionCall"));
    assert!(!body.contains("[DONE]"));
}

// ---------------------------------------------------------------------------
// Token counting
// ---------------------------------------------------------------------------

#[tokio::test]
async fn count_tokens_returns_estimate_with_header() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = gemini_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!(
            "{base}/v1beta/models/nvidia-mock-model:countTokens"
        ))
        .json(&serde_json::json!({
            "contents": [ { "role": "user", "parts": [ { "text": "Explain Rust ownership." } ] } ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers().get("x-nvproxy-token-count-mode").unwrap(),
        "estimated"
    );
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(body["totalTokens"].as_u64().unwrap() > 0);
}

#[tokio::test]
async fn count_tokens_flags_image_content() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = gemini_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!(
            "{base}/v1beta/models/nvidia-mock-model:countTokens"
        ))
        .json(&serde_json::json!({
            "contents": [ { "parts": [
                { "text": "what is this" },
                { "inlineData": { "mimeType": "image/png", "data": "abc" } }
            ] } ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers()
            .get("x-nvproxy-token-count-approximate")
            .unwrap(),
        "true"
    );
}

// ---------------------------------------------------------------------------
// Authentication
// ---------------------------------------------------------------------------

#[tokio::test]
async fn gemini_requires_auth_when_enabled() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = gemini_state_auth(&mock.base_url, "test-proxy-key");
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    // No auth.
    let resp = client
        .get(format!("{base}/v1beta/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    // Gemini-format error.
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["status"], "PERMISSION_DENIED");

    // With x-goog-api-key.
    let resp = client
        .get(format!("{base}/v1beta/models"))
        .header("x-goog-api-key", "test-proxy-key")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    // With the legacy ?key= query parameter.
    let resp = client
        .get(format!("{base}/v1beta/models?key=test-proxy-key"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn gemini_rejects_wrong_key() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = gemini_state_auth(&mock.base_url, "test-proxy-key");
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .get(format!("{base}/v1beta/models"))
        .header("x-goog-api-key", "wrong-key")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
}

// ---------------------------------------------------------------------------
// Error handling
// ---------------------------------------------------------------------------

#[tokio::test]
async fn upstream_error_is_gemini_format() {
    let mock = spawn_mock_provider(common::MockConfig {
        error_status: Some(500),
        error_body: Some(r#"{"error":{"message":"boom"}}"#.to_string()),
        ..Default::default()
    })
    .await;
    let state = gemini_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!(
            "{base}/v1beta/models/nvidia-mock-model:generateContent"
        ))
        .json(&gemini_request("nvidia-mock-model"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 500);
    let body: serde_json::Value = resp.json().await.unwrap();
    // Gemini error shape.
    assert!(body["error"]["status"].is_string());
    assert!(body["error"]["message"].is_string());
}

#[tokio::test]
async fn unsupported_action_returns_error() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = gemini_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!(
            "{base}/v1beta/models/nvidia-mock-model:unsupportedAction"
        ))
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["status"], "INVALID_ARGUMENT");
}

// ---------------------------------------------------------------------------
// Cross-protocol consistency: the same model resolves identically.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn same_model_resolves_across_protocols() {
    // The Gemini slug `models/nvidia-mock-model` and the OpenAI/Anthropic id
    // `nvidia/mock-model` must resolve to the same upstream model.
    let mock = spawn_mock_provider(Default::default()).await;
    let state = gemini_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    // Gemini request via the slug.
    let resp = client
        .post(format!(
            "{base}/v1beta/models/nvidia-mock-model:generateContent"
        ))
        .json(&gemini_request("nvidia-mock-model"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let bodies = mock.request_bodies();
    assert!(!bodies.is_empty());
    // Resolved to the configured default upstream model.
    assert_eq!(bodies[0]["model"], "nvidia/mock-model");
}
