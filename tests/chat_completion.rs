//! Integration tests for the OpenAI Chat Completions endpoint.

mod common;

use common::{spawn_mock_provider, spawn_proxy, test_state};

#[tokio::test]
async fn normal_chat_completion_succeeds() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = test_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "nvidia/mock-model",
            "messages": [{"role": "user", "content": "hello"}],
            "temperature": 0.7,
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["choices"][0]["message"]["content"], "Hello from mock");
    assert_eq!(body["usage"]["total_tokens"], 15);
}

#[tokio::test]
async fn model_alias_is_mapped() {
    let mock = spawn_mock_provider(Default::default()).await;
    // Configure an alias.
    let mut cfg = nvproxy::config::Config::default();
    cfg.auth.enabled = false;
    cfg.provider.nvidia.base_url = mock.base_url.clone();
    cfg.provider.nvidia.api_key = Some("test-nvidia-key".to_string());
    cfg.provider.nvidia.configured = true;
    cfg.models
        .aliases
        .insert("fast".to_string(), "nvidia/mock-model".to_string());
    let state = nvproxy::state::AppState::new(cfg).unwrap();
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "fast",
            "messages": [{"role": "user", "content": "hi"}],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    // The upstream must have received the resolved model id.
    let bodies = mock.request_bodies();
    assert_eq!(bodies.len(), 1);
    assert_eq!(bodies[0]["model"], "nvidia/mock-model");
}

#[tokio::test]
async fn extension_fields_are_preserved() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = test_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "nvidia/mock-model",
            "messages": [{"role": "user", "content": "hi"}],
            "custom_extension": {"foo": "bar"},
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let bodies = mock.request_bodies();
    assert_eq!(bodies[0]["custom_extension"]["foo"], "bar");
}

#[tokio::test]
async fn tool_calls_are_forwarded() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = test_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "nvidia/mock-model",
            "messages": [{"role": "user", "content": "what's the weather?"}],
            "tools": [{
                "type": "function",
                "function": {
                    "name": "get_weather",
                    "description": "Get weather",
                    "parameters": {"type": "object", "properties": {"location": {"type": "string"}}}
                }
            }],
            "tool_choice": "auto",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let bodies = mock.request_bodies();
    assert!(bodies[0]["tools"].is_array());
    assert_eq!(bodies[0]["tool_choice"], "auto");
}

#[tokio::test]
async fn invalid_json_returns_400() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = test_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .header("content-type", "application/json")
        .body("{not valid json")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["type"], "invalid_request_error");
}

#[tokio::test]
async fn missing_messages_returns_400() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = test_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({"model": "nvidia/mock-model"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
}

#[tokio::test]
async fn upstream_error_is_propagated() {
    let mock = spawn_mock_provider(common::MockConfig {
        error_status: Some(429),
        error_body: Some(r#"{"error":{"message":"rate limited"}}"#.to_string()),
        ..Default::default()
    })
    .await;
    let state = test_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "nvidia/mock-model",
            "messages": [{"role": "user", "content": "hi"}],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 429);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["type"], "upstream_error");
}

#[tokio::test]
async fn malformed_upstream_response_is_handled() {
    let mock = spawn_mock_provider(common::MockConfig {
        malformed: true,
        ..Default::default()
    })
    .await;
    let state = test_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "nvidia/mock-model",
            "messages": [{"role": "user", "content": "hi"}],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 502);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["type"], "upstream_error");
}

// ---------------------------------------------------------------------------
// Token usage tracking (actual upstream usage -> metrics)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn non_streaming_usage_is_recorded_in_metrics() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = test_state(&mock.base_url);
    // Keep a clone to read metrics after the request (shares Arc<Metrics>).
    let metrics = state.metrics.clone();
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "nvidia/mock-model",
            "messages": [{"role": "user", "content": "hi"}],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let snap = metrics.snapshot();
    // The mock reports prompt_tokens=10, completion_tokens=5.
    assert_eq!(snap.input_tokens, 10);
    assert_eq!(snap.output_tokens, 5);
}

#[tokio::test]
async fn streaming_usage_is_recorded_in_metrics() {
    // The mock streams only when its config enables streaming.
    let mock = spawn_mock_provider(common::MockConfig {
        stream: true,
        ..Default::default()
    })
    .await;
    let state = test_state(&mock.base_url);
    let metrics = state.metrics.clone();
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "nvidia/mock-model",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": true,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    // Drain the stream so the usage chunk is processed.
    let bytes = resp.bytes().await.unwrap();
    assert!(!bytes.is_empty());

    let snap = metrics.snapshot();
    // The mock's usage chunk reports prompt_tokens=10, completion_tokens=5.
    assert_eq!(snap.input_tokens, 10);
    assert_eq!(snap.output_tokens, 5);
}

#[tokio::test]
async fn usage_not_double_counted_between_adapters() {
    // A single OpenAI request must record usage exactly once (not twice via a
    // shared provider layer).
    let mock = spawn_mock_provider(Default::default()).await;
    let state = test_state(&mock.base_url);
    let metrics = state.metrics.clone();
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "nvidia/mock-model",
            "messages": [{"role": "user", "content": "hi"}],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let snap = metrics.snapshot();
    // Exactly 10 input / 5 output — not doubled.
    assert_eq!(snap.input_tokens, 10);
    assert_eq!(snap.output_tokens, 5);
}

// ---------------------------------------------------------------------------
// Dynamic model discovery + strict mode
// ---------------------------------------------------------------------------

#[tokio::test]
async fn openai_model_listing_includes_discovered_models() {
    let mock = spawn_mock_provider(Default::default()).await;
    let mut cfg = nvproxy::config::Config::default();
    cfg.auth.enabled = false;
    cfg.provider.nvidia.base_url = mock.base_url.clone();
    cfg.provider.nvidia.api_key = Some("test-nvidia-key".to_string());
    cfg.provider.nvidia.configured = true;
    cfg.models.discovery_enabled = true;
    cfg.models.discovery_ttl_secs = 60;
    cfg.models.discovery_timeout_ms = 2000;
    // A configured alias that should also appear.
    cfg.models
        .aliases
        .insert("fast".to_string(), "nvidia/mock-model".to_string());
    let state = nvproxy::state::AppState::new(cfg).unwrap();
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .get(format!("{base}/v1/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let data = body["data"].as_array().unwrap();
    let ids: Vec<&str> = data.iter().filter_map(|m| m["id"].as_str()).collect();

    // Configured alias present.
    assert!(ids.contains(&"fast"));
    // Discovered models present.
    assert!(ids.contains(&"nvidia/mock-model"));
    assert!(ids.contains(&"discovered/extra-model"));
}

#[tokio::test]
async fn strict_mode_accepts_discovered_model() {
    let mock = spawn_mock_provider(Default::default()).await;
    let mut cfg = nvproxy::config::Config::default();
    cfg.auth.enabled = false;
    cfg.provider.nvidia.base_url = mock.base_url.clone();
    cfg.provider.nvidia.api_key = Some("test-nvidia-key".to_string());
    cfg.provider.nvidia.configured = true;
    cfg.models.strict = true;
    cfg.models.discovery_enabled = true;
    cfg.models.discovery_ttl_secs = 60;
    cfg.models.discovery_timeout_ms = 2000;
    let state = nvproxy::state::AppState::new(cfg).unwrap();
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    // A discovered model id (not an alias) must be accepted under strict mode.
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "discovered/extra-model",
            "messages": [{"role": "user", "content": "hi"}],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn strict_mode_rejects_unknown_model() {
    let mock = spawn_mock_provider(Default::default()).await;
    let mut cfg = nvproxy::config::Config::default();
    cfg.auth.enabled = false;
    cfg.provider.nvidia.base_url = mock.base_url.clone();
    cfg.provider.nvidia.api_key = Some("test-nvidia-key".to_string());
    cfg.provider.nvidia.configured = true;
    cfg.models.strict = true;
    cfg.models.discovery_enabled = true;
    cfg.models.discovery_ttl_secs = 60;
    cfg.models.discovery_timeout_ms = 2000;
    let state = nvproxy::state::AppState::new(cfg).unwrap();
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    // An arbitrary unknown model id must be rejected even with discovery on.
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "totally/unknown-model",
            "messages": [{"role": "user", "content": "hi"}],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "model_not_found");
}
