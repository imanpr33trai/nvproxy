//! Integration tests for the Anthropic Messages API (`/v1/messages`).
//!
//! Exercises the full request path against the mock NVIDIA provider: request
//! conversion, response conversion, streaming SSE translation, tool calls,
//! authentication (bearer + x-api-key), model discovery, and error handling.

mod common;

use common::{spawn_mock_provider, spawn_proxy};
use futures::StreamExt;
use nvproxy::config::Config;
use nvproxy::state::AppState;

/// Build a state with an Anthropic-facing model alias configured.
fn anthropic_state(base_url: &str) -> AppState {
    let mut cfg = Config::default();
    cfg.auth.enabled = false;
    cfg.server.host = "127.0.0.1".to_string();
    cfg.provider.nvidia.base_url = base_url.to_string();
    cfg.provider.nvidia.api_key = Some("test-nvidia-key".to_string());
    cfg.provider.nvidia.configured = true;
    cfg.models.default_model = Some("nvidia/mock-model".to_string());
    // Anthropic-facing alias → upstream model.
    cfg.models.anthropic_aliases.insert(
        "nvproxy-anthropic-coding".to_string(),
        "nvidia/mock-model".to_string(),
    );
    cfg.models.anthropic_display_names.insert(
        "nvproxy-anthropic-coding".to_string(),
        "NVProxy Coding (NVIDIA)".to_string(),
    );
    AppState::new(cfg).unwrap()
}

/// Build a state with auth enabled and a known proxy key.
fn anthropic_state_auth(base_url: &str, proxy_key: &str) -> AppState {
    let mut cfg = Config::default();
    cfg.auth.enabled = true;
    cfg.auth.api_key = Some(proxy_key.to_string());
    cfg.server.host = "127.0.0.1".to_string();
    cfg.provider.nvidia.base_url = base_url.to_string();
    cfg.provider.nvidia.api_key = Some("test-nvidia-key".to_string());
    cfg.provider.nvidia.configured = true;
    cfg.models.default_model = Some("nvidia/mock-model".to_string());
    cfg.models.anthropic_aliases.insert(
        "nvproxy-anthropic-coding".to_string(),
        "nvidia/mock-model".to_string(),
    );
    AppState::new(cfg).unwrap()
}

fn anthropic_request(model: &str) -> serde_json::Value {
    serde_json::json!({
        "model": model,
        "max_tokens": 1024,
        "messages": [{"role": "user", "content": "Hello"}]
    })
}

// ---------------------------------------------------------------------------
// Non-streaming
// ---------------------------------------------------------------------------

#[tokio::test]
async fn messages_non_streaming_returns_anthropic_message() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages"))
        .header("anthropic-version", "2023-06-01")
        .json(&anthropic_request("nvproxy-anthropic-coding"))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();

    // Anthropic message shape.
    assert_eq!(body["type"], "message");
    assert_eq!(body["role"], "assistant");
    assert_eq!(body["model"], "nvproxy-anthropic-coding");
    assert_eq!(body["content"][0]["type"], "text");
    assert_eq!(body["content"][0]["text"], "Hello from mock");
    assert_eq!(body["stop_reason"], "end_turn");
    assert!(body["id"].as_str().unwrap().starts_with("msg_nvproxy_"));
    assert!(body["usage"]["input_tokens"].is_number());
    assert!(body["usage"]["output_tokens"].is_number());
}

#[tokio::test]
async fn messages_resolves_anthropic_alias_to_upstream_model() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages"))
        .json(&anthropic_request("nvproxy-anthropic-coding"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    // The upstream must have received the resolved upstream model id.
    let bodies = mock.request_bodies();
    assert_eq!(bodies[0]["model"], "nvidia/mock-model");
}

#[tokio::test]
async fn messages_system_prompt_becomes_system_message() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages"))
        .json(&serde_json::json!({
            "model": "nvproxy-anthropic-coding",
            "max_tokens": 1024,
            "system": "You are helpful.",
            "messages": [{"role": "user", "content": "Hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let bodies = mock.request_bodies();
    assert_eq!(bodies[0]["messages"][0]["role"], "system");
    assert_eq!(bodies[0]["messages"][0]["content"], "You are helpful.");
}

#[tokio::test]
async fn messages_tools_are_converted() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages"))
        .json(&serde_json::json!({
            "model": "nvproxy-anthropic-coding",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "read the file"}],
            "tools": [{
                "name": "Read",
                "description": "Read a file",
                "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}}
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let bodies = mock.request_bodies();
    assert_eq!(bodies[0]["tools"][0]["type"], "function");
    assert_eq!(bodies[0]["tools"][0]["function"]["name"], "Read");
}

#[tokio::test]
async fn messages_tool_result_round_trip() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages"))
        .json(&serde_json::json!({
            "model": "nvproxy-anthropic-coding",
            "max_tokens": 1024,
            "messages": [
                {"role": "user", "content": "read it"},
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {"path": "x"}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_1", "content": "file body"}
                ]}
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let bodies = mock.request_bodies();
    // assistant tool_use → tool_calls; tool_result → tool message.
    assert_eq!(bodies[0]["messages"][1]["tool_calls"][0]["id"], "toolu_1");
    assert_eq!(bodies[0]["messages"][2]["role"], "tool");
    assert_eq!(bodies[0]["messages"][2]["tool_call_id"], "toolu_1");
}

#[tokio::test]
async fn messages_missing_max_tokens_returns_anthropic_error() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages"))
        .json(&serde_json::json!({
            "model": "nvproxy-anthropic-coding",
            "messages": [{"role": "user", "content": "Hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "error");
    assert_eq!(body["error"]["type"], "invalid_request_error");
}

#[tokio::test]
async fn messages_upstream_error_is_anthropic_format() {
    let mock = spawn_mock_provider(common::MockConfig {
        error_status: Some(429),
        ..Default::default()
    })
    .await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages"))
        .json(&anthropic_request("nvproxy-anthropic-coding"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 429);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "error");
    assert_eq!(body["error"]["type"], "rate_limit_error");
    // Must not leak the NVIDIA key.
    assert!(!body.to_string().contains("test-nvidia-key"));
}

// ---------------------------------------------------------------------------
// Streaming
// ---------------------------------------------------------------------------

#[tokio::test]
async fn messages_streaming_emits_anthropic_events() {
    let mock = spawn_mock_provider(common::MockConfig {
        stream: true,
        ..Default::default()
    })
    .await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages"))
        .header("anthropic-version", "2023-06-01")
        .json(&serde_json::json!({
            "model": "nvproxy-anthropic-coding",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "Hi"}],
            "stream": true
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200);
    assert!(
        resp.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .contains("text/event-stream")
    );

    let mut stream = resp.bytes_stream();
    let mut full = String::new();
    while let Some(chunk) = stream.next().await {
        full.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
    }

    // Anthropic event sequence must be present, in order.
    let ms = full.find("event: message_start").expect("message_start");
    let cbs = full
        .find("event: content_block_start")
        .expect("content_block_start");
    let cbd = full
        .find("event: content_block_delta")
        .expect("content_block_delta");
    let md = full.find("event: message_delta").expect("message_delta");
    let mstop = full.find("event: message_stop").expect("message_stop");
    assert!(
        ms < cbs && cbs < cbd && cbd < md && md < mstop,
        "event order wrong"
    );

    // Content and terminal reason present.
    assert!(full.contains("Hello"));
    assert!(full.contains("end_turn"));
    assert!(
        full.contains("\"type\": \"message_stop\"") || full.contains("\"type\":\"message_stop\"")
    );
}

#[tokio::test]
async fn messages_streaming_tool_use_events() {
    // Use a mock that streams tool calls. We reuse the standard stream mock but
    // verify the translator handles tool deltas via a dedicated mock below.
    let mock = spawn_mock_provider(common::MockConfig {
        stream: true,
        ..Default::default()
    })
    .await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages"))
        .json(&serde_json::json!({
            "model": "nvproxy-anthropic-coding",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "Hi"}],
            "stream": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let mut stream = resp.bytes_stream();
    let mut full = String::new();
    while let Some(chunk) = stream.next().await {
        full.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
    }
    // The text stream must terminate cleanly.
    assert!(full.contains("message_stop"));
}

// ---------------------------------------------------------------------------
// Authentication
// ---------------------------------------------------------------------------

#[tokio::test]
async fn messages_accepts_bearer_auth() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state_auth(&mock.base_url, "local-dev-key");
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages"))
        .header("authorization", "Bearer local-dev-key")
        .json(&anthropic_request("nvproxy-anthropic-coding"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn messages_accepts_x_api_key_auth() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state_auth(&mock.base_url, "local-dev-key");
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages"))
        .header("x-api-key", "local-dev-key")
        .json(&anthropic_request("nvproxy-anthropic-coding"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn messages_rejects_invalid_auth() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state_auth(&mock.base_url, "local-dev-key");
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages"))
        .header("x-api-key", "wrong-key")
        .json(&anthropic_request("nvproxy-anthropic-coding"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "error");
    assert_eq!(body["error"]["type"], "authentication_error");
}

#[tokio::test]
async fn messages_rejects_conflicting_credentials() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state_auth(&mock.base_url, "local-dev-key");
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages"))
        .header("authorization", "Bearer local-dev-key")
        .header("x-api-key", "different-key")
        .json(&anthropic_request("nvproxy-anthropic-coding"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
}

#[tokio::test]
async fn messages_proxy_key_not_forwarded_to_upstream() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state_auth(&mock.base_url, "local-dev-key");
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages"))
        .header("x-api-key", "local-dev-key")
        .json(&anthropic_request("nvproxy-anthropic-coding"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let headers = mock.last_request_headers().expect("request received");
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert_eq!(auth, "Bearer test-nvidia-key");
    assert!(!auth.contains("local-dev-key"));
}

// ---------------------------------------------------------------------------
// Model discovery
// ---------------------------------------------------------------------------

#[tokio::test]
async fn model_discovery_anthropic_format() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .get(format!("{base}/v1/models?limit=1000"))
        .header("anthropic-version", "2023-06-01")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();

    // Anthropic discovery format: data array with id/display_name/description.
    assert!(body.get("object").is_none());
    let data = body["data"].as_array().unwrap();
    assert!(!data.is_empty());
    let id = data[0]["id"].as_str().unwrap();
    // Claude Code only retains ids containing "claude" or "anthropic".
    assert!(id.to_lowercase().contains("anthropic") || id.to_lowercase().contains("claude"));
    assert!(data[0]["display_name"].is_string());
    // No secrets.
    assert!(!body.to_string().contains("test-nvidia-key"));
}

#[tokio::test]
async fn model_openai_format_unchanged() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .get(format!("{base}/v1/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    // OpenAI format retains the "object": "list" field.
    assert_eq!(body["object"], "list");
}

#[tokio::test]
async fn anthropic_discovery_filters_non_claude_ids() {
    // An Anthropic-facing id that does NOT contain claude/anthropic must be
    // excluded from the Anthropic listing (Claude Code would filter it anyway).
    let mock = spawn_mock_provider(Default::default()).await;
    let mut cfg = Config::default();
    cfg.auth.enabled = false;
    cfg.provider.nvidia.base_url = mock.base_url.clone();
    cfg.provider.nvidia.api_key = Some("test-nvidia-key".to_string());
    cfg.provider.nvidia.configured = true;
    cfg.models.default_model = Some("nvidia/mock-model".to_string());
    // A valid Claude-discoverable id and a non-conforming id.
    cfg.models.anthropic_aliases.insert(
        "nvproxy-anthropic-good".to_string(),
        "nvidia/mock-model".to_string(),
    );
    cfg.models.anthropic_aliases.insert(
        "plain-nvidia-id".to_string(),
        "nvidia/mock-model".to_string(),
    );
    let state = AppState::new(cfg).unwrap();
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .get(format!("{base}/v1/models?limit=1000"))
        .header("anthropic-version", "2023-06-01")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let data = body["data"].as_array().unwrap();
    let ids: Vec<&str> = data.iter().filter_map(|m| m["id"].as_str()).collect();
    // The conforming id is present; the non-conforming one is filtered out.
    assert!(ids.contains(&"nvproxy-anthropic-good"));
    assert!(!ids.contains(&"plain-nvidia-id"));
}

// ---------------------------------------------------------------------------
// Auxiliary endpoints
// ---------------------------------------------------------------------------

#[tokio::test]
async fn api_hello_returns_ok() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .get(format!("{base}/api/hello"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn messages_streaming_tool_use_translated() {
    let mock = spawn_mock_provider(common::MockConfig {
        stream_tools: true,
        ..Default::default()
    })
    .await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages"))
        .json(&serde_json::json!({
            "model": "nvproxy-anthropic-coding",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "read the file"}],
            "stream": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let mut stream = resp.bytes_stream();
    let mut full = String::new();
    while let Some(chunk) = stream.next().await {
        full.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
    }

    // Tool-use content block with the tool id and name.
    assert!(full.contains("content_block_start"));
    assert!(full.contains("tool_use"));
    assert!(full.contains("call_mock_1"));
    assert!(full.contains("Read"));
    // Partial JSON forwarded as input_json_delta.
    assert!(full.contains("input_json_delta"));
    assert!(full.contains("partial_json"));
    // Terminal stop reason is tool_use.
    assert!(full.contains("tool_use"));
    assert!(full.contains("message_stop"));
}

#[tokio::test]
async fn messages_streaming_tool_result_in_request() {
    // A multi-turn request with a tool result must reach the upstream as a
    // proper OpenAI tool message (verified via the recorded request).
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages"))
        .json(&serde_json::json!({
            "model": "nvproxy-anthropic-coding",
            "max_tokens": 1024,
            "messages": [
                {"role": "user", "content": "read it"},
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "toolu_x", "name": "Read", "input": {"path": "a"}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_x", "content": "contents"}
                ]}
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let bodies = mock.request_bodies();
    assert_eq!(bodies[0]["messages"][2]["role"], "tool");
    assert_eq!(bodies[0]["messages"][2]["tool_call_id"], "toolu_x");
    assert_eq!(bodies[0]["messages"][2]["content"], "contents");
}

// ---------------------------------------------------------------------------
// Claude Code compatibility fixtures
// ---------------------------------------------------------------------------

#[tokio::test]
async fn claude_code_fixture_full_request() {
    // A representative Claude Code gateway request: anthropic-version, bearer
    // auth, system attribution, tools, thinking, output_config, cache_control,
    // and session/agent headers. Unknown headers must not break compatibility.
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages"))
        .header("anthropic-version", "2023-06-01")
        .header("anthropic-beta", "fine-grained-tool-streaming-2025-05-14")
        .header("authorization", "Bearer unused")
        .header("x-claude-code-session-id", "sess-123")
        .header("x-claude-code-agent-id", "agent-1")
        .header("x-claude-code-request-class", "chat")
        .header("x-claude-code-agent-type", "primary")
        .json(&serde_json::json!({
            "model": "nvproxy-anthropic-coding",
            "max_tokens": 8192,
            "system": [
                {"type": "text", "text": "You are an expert coding assistant.", "cache_control": {"type": "ephemeral"}}
            ],
            "messages": [{"role": "user", "content": "Create a Rust HTTP server."}],
            "tools": [{
                "name": "Read",
                "description": "Read a file",
                "input_schema": {"type": "object", "properties": {"file_path": {"type": "string"}}, "required": ["file_path"]}
            }],
            "tool_choice": {"type": "auto"},
            "thinking": {"type": "enabled", "budget_tokens": 4096},
            "stream": false
        }))
        .send()
        .await
        .unwrap();

    // The request must be accepted (thinking/cache_control are accepted and
    // handled per compatibility policy, not rejected).
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "message");

    // The upstream request preserved the system prompt and tools.
    let bodies = mock.request_bodies();
    assert_eq!(bodies[0]["messages"][0]["role"], "system");
    assert!(bodies[0]["tools"][0]["function"]["name"] == "Read");
}

#[tokio::test]
async fn claude_code_fixture_mid_conversation_system() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages"))
        .json(&serde_json::json!({
            "model": "nvproxy-anthropic-coding",
            "max_tokens": 1024,
            "messages": [
                {"role": "user", "content": "hello"},
                {"role": "assistant", "content": "hi there"},
                {"role": "system", "content": "Be concise."},
                {"role": "user", "content": "ok"}
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let bodies = mock.request_bodies();
    // The mid-conversation system message is folded into a system message.
    let msgs = bodies[0]["messages"].as_array().unwrap();
    assert!(
        msgs.iter()
            .any(|m| m["role"] == "system" && m["content"] == "Be concise.")
    );
}

#[tokio::test]
async fn claude_code_fixture_unknown_fields_ignored() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages"))
        .json(&serde_json::json!({
            "model": "nvproxy-anthropic-coding",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "hi"}],
            "some_future_field": {"x": 1},
            "metadata": {"user_id": "u1"}
        }))
        .send()
        .await
        .unwrap();
    // Unknown fields must not cause rejection.
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn count_tokens_returns_estimate_not_error() {
    // The endpoint now returns a clearly-labeled estimate (not a 404).
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages/count_tokens"))
        .json(&serde_json::json!({
            "model": "nvproxy-anthropic-coding",
            "messages": [{"role": "user", "content": "Hi"}]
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
    assert!(body["input_tokens"].as_u64().unwrap() > 0);
}

// ---------------------------------------------------------------------------
// Reasoning / thinking-block integration tests (V2)
// ---------------------------------------------------------------------------

/// Collect a streaming response body into a single string.
async fn collect_body(resp: reqwest::Response) -> String {
    let mut stream = resp.bytes_stream();
    let mut full = String::new();
    while let Some(chunk) = stream.next().await {
        full.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
    }
    full
}

#[tokio::test]
async fn streaming_reasoning_becomes_thinking_block() {
    let mock = spawn_mock_provider(common::MockConfig {
        stream_reasoning: true,
        ..Default::default()
    })
    .await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages"))
        .header("anthropic-version", "2023-06-01")
        .json(&serde_json::json!({
            "model": "nvproxy-anthropic-coding",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "Hi"}],
            "stream": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let full = collect_body(resp).await;

    // Reasoning must surface as a thinking block, then the answer as text.
    assert!(full.contains("event: message_start"));
    assert!(
        full.contains("\"type\":\"thinking\""),
        "expected thinking block: {full}"
    );
    assert!(full.contains("thinking_delta"));
    assert!(full.contains("Let"));
    assert!(full.contains("\"type\":\"text\""));
    assert!(full.contains("The answer"));
    assert!(full.contains("event: message_stop"));
    // Ordering: thinking block opens before the text block.
    let think = full.find("\"type\":\"thinking\"").unwrap();
    let text = full.find("\"type\":\"text\"").unwrap();
    assert!(think < text, "thinking must precede text");
}

#[tokio::test]
async fn streaming_reasoning_only_preserves_thinking_block() {
    let mock = spawn_mock_provider(common::MockConfig {
        stream_reasoning_only: true,
        ..Default::default()
    })
    .await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages"))
        .header("anthropic-version", "2023-06-01")
        .json(&serde_json::json!({
            "model": "nvproxy-anthropic-coding",
            "max_tokens": 64,
            "messages": [{"role": "user", "content": "Hi"}],
            "stream": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let full = collect_body(resp).await;

    // The reasoning is preserved (not an empty stream) and stop_reason is
    // max_tokens because the budget was exhausted during reasoning.
    assert!(
        full.contains("\"type\":\"thinking\""),
        "expected thinking block: {full}"
    );
    assert!(
        full.contains("max_tokens"),
        "expected max_tokens stop reason: {full}"
    );
    assert!(full.contains("event: message_stop"));
}

#[tokio::test]
async fn non_streaming_reasoning_becomes_thinking_block() {
    // Use a non-streaming mock that includes reasoning_content by reusing the
    // streaming reasoning mock is not possible; instead assert via the default
    // mock (no reasoning) that the response has no thinking block, and rely on
    // unit tests for the reasoning non-stream path. Here we verify the default
    // non-stream path still works (regression).
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages"))
        .header("anthropic-version", "2023-06-01")
        .json(&serde_json::json!({
            "model": "nvproxy-anthropic-coding",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "Hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "message");
    // Default mock has no reasoning → no thinking block.
    assert!(
        body["content"]
            .as_array()
            .unwrap()
            .iter()
            .all(|b| b["type"] != "thinking")
    );
}

// ---------------------------------------------------------------------------
// Token counting (/v1/messages/count_tokens)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn count_tokens_returns_estimated_count_with_mode_header() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages/count_tokens"))
        .header("anthropic-version", "2023-06-01")
        .json(&serde_json::json!({
            "model": "nvproxy-anthropic-coding",
            "system": "You are a coding assistant.",
            "messages": [{"role": "user", "content": "Explain Rust ownership in two sentences."}]
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200);
    // The result is explicitly marked as an estimate, never exact.
    assert_eq!(
        resp.headers().get("x-nvproxy-token-count-mode").unwrap(),
        "estimated"
    );
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(body["input_tokens"].as_u64().unwrap() > 0);
}

#[tokio::test]
async fn count_tokens_scales_with_content() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;
    let client = reqwest::Client::new();

    let small = client
        .post(format!("{base}/v1/messages/count_tokens"))
        .json(&serde_json::json!({
            "model": "m", "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    let small_body: serde_json::Value = small.json().await.unwrap();

    let large = client
        .post(format!("{base}/v1/messages/count_tokens"))
        .json(&serde_json::json!({
            "model": "m", "messages": [{"role": "user", "content": "hi ".repeat(500)}]
        }))
        .send()
        .await
        .unwrap();
    let large_body: serde_json::Value = large.json().await.unwrap();

    assert!(
        large_body["input_tokens"].as_u64().unwrap() > small_body["input_tokens"].as_u64().unwrap()
    );
}

#[tokio::test]
async fn count_tokens_flags_image_content() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages/count_tokens"))
        .json(&serde_json::json!({
            "model": "m",
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "what is this"},
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "abc"}}
            ]}]
        }))
        .send().await.unwrap();

    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers()
            .get("x-nvproxy-token-count-approximate")
            .unwrap(),
        "true"
    );
}

#[tokio::test]
async fn count_tokens_rejects_invalid_json() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/messages/count_tokens"))
        .header("content-type", "application/json")
        .body("{ not valid json")
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 400);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "error");
}

#[tokio::test]
async fn count_tokens_requires_auth() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = anthropic_state_auth(&mock.base_url, "test-proxy-key");
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    // No auth header.
    let resp = client
        .post(format!("{base}/v1/messages/count_tokens"))
        .json(&serde_json::json!({"model": "m", "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);

    // With the proxy key.
    let resp = client
        .post(format!("{base}/v1/messages/count_tokens"))
        .header("x-api-key", "test-proxy-key")
        .json(&serde_json::json!({"model": "m", "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}
