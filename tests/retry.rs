//! Integration tests for retry behavior (non-streaming path).

mod common;

use common::{spawn_mock_provider, spawn_proxy};

fn state_with_retry(
    base_url: &str,
    enabled: bool,
    max_attempts: usize,
) -> nvproxy::state::AppState {
    let mut cfg = nvproxy::config::Config::default();
    cfg.auth.enabled = false;
    cfg.provider.nvidia.base_url = base_url.to_string();
    cfg.provider.nvidia.api_key = Some("test-nvidia-key".to_string());
    cfg.provider.nvidia.configured = true;
    cfg.models.default_model = Some("nvidia/mock-model".to_string());
    cfg.retry.enabled = enabled;
    cfg.retry.max_attempts = max_attempts;
    cfg.retry.retry_503 = true;
    // Keep backoff short for tests.
    cfg.retry.max_elapsed_ms = 5000;
    nvproxy::state::AppState::new(cfg).unwrap()
}

#[tokio::test]
async fn retry_succeeds_after_transient_failure() {
    // Mock fails the first 2 requests with 503, then succeeds.
    let mock = spawn_mock_provider(common::MockConfig {
        fail_first_n: Some(2),
        ..Default::default()
    })
    .await;
    let state = state_with_retry(&mock.base_url, true, 3);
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

    // After retrying, the request should succeed.
    assert_eq!(resp.status(), 200);
    // The mock should have received 3 requests (2 failures + 1 success).
    assert_eq!(mock.request_count(), 3);
}

#[tokio::test]
async fn no_retry_when_disabled() {
    // Mock fails the first request with 503. Retries disabled -> should fail.
    let mock = spawn_mock_provider(common::MockConfig {
        fail_first_n: Some(1),
        ..Default::default()
    })
    .await;
    let state = state_with_retry(&mock.base_url, false, 3);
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

    // With retries disabled, the 503 is returned directly.
    assert_eq!(resp.status(), 503);
    // Only one request should have been made.
    assert_eq!(mock.request_count(), 1);
}

#[tokio::test]
async fn retry_gives_up_after_max_attempts() {
    // Mock always fails with 503. Retries enabled but max_attempts=2.
    let mock = spawn_mock_provider(common::MockConfig {
        error_status: Some(503),
        ..Default::default()
    })
    .await;
    let state = state_with_retry(&mock.base_url, true, 2);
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

    // Should eventually fail with 503.
    assert_eq!(resp.status(), 503);
    // Exactly max_attempts (2) requests should have been made.
    assert_eq!(mock.request_count(), 2);
}
