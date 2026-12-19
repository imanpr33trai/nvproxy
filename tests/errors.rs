//! Integration tests for error handling across upstream statuses.

mod common;

use common::{spawn_mock_provider, spawn_proxy, test_state};

async fn post_chat(base: &str) -> reqwest::Response {
    let client = reqwest::Client::new();
    client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "nvidia/mock-model",
            "messages": [{"role": "user", "content": "hi"}],
        }))
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn upstream_400_is_propagated() {
    let mock = spawn_mock_provider(common::MockConfig {
        error_status: Some(400),
        ..Default::default()
    })
    .await;
    let state = test_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;
    let resp = post_chat(&base).await;
    assert_eq!(resp.status(), 400);
}

#[tokio::test]
async fn upstream_401_is_propagated() {
    let mock = spawn_mock_provider(common::MockConfig {
        error_status: Some(401),
        ..Default::default()
    })
    .await;
    let state = test_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;
    let resp = post_chat(&base).await;
    assert_eq!(resp.status(), 401);
}

#[tokio::test]
async fn upstream_403_is_propagated() {
    let mock = spawn_mock_provider(common::MockConfig {
        error_status: Some(403),
        ..Default::default()
    })
    .await;
    let state = test_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;
    let resp = post_chat(&base).await;
    assert_eq!(resp.status(), 403);
}

#[tokio::test]
async fn upstream_429_is_propagated() {
    let mock = spawn_mock_provider(common::MockConfig {
        error_status: Some(429),
        ..Default::default()
    })
    .await;
    let state = test_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;
    let resp = post_chat(&base).await;
    assert_eq!(resp.status(), 429);
}

#[tokio::test]
async fn upstream_500_is_propagated() {
    let mock = spawn_mock_provider(common::MockConfig {
        error_status: Some(500),
        ..Default::default()
    })
    .await;
    let state = test_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;
    let resp = post_chat(&base).await;
    assert_eq!(resp.status(), 500);
}

#[tokio::test]
async fn error_response_does_not_leak_secrets() {
    // Even if the upstream echoes something, our error response must not leak.
    let mock = spawn_mock_provider(common::MockConfig {
        error_status: Some(401),
        error_body: Some(r#"{"error":{"message":"invalid api_key=sk-***"}}"#.to_string()),
        ..Default::default()
    })
    .await;
    let state = test_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;
    let resp = post_chat(&base).await;
    let body = resp.text().await.unwrap();
    assert!(!body.contains("sk-***"));
    assert!(!body.contains("test-nvidia-key"));
}

#[tokio::test]
async fn missing_provider_key_returns_503() {
    let mut cfg = nvproxy::config::Config::default();
    cfg.auth.enabled = false;
    cfg.provider.nvidia.base_url = "http://127.0.0.1:1/v1".to_string();
    cfg.provider.nvidia.api_key = None;
    cfg.provider.nvidia.configured = false;
    let state = nvproxy::state::AppState::new(cfg).unwrap();
    let (base, _handle) = spawn_proxy(state).await;
    let resp = post_chat(&base).await;
    assert_eq!(resp.status(), 503);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "provider_not_configured");
}
