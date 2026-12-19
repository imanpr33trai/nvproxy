//! Integration tests for local API authentication.

mod common;

use common::{spawn_mock_provider, spawn_proxy, test_state_with_auth};

#[tokio::test]
async fn valid_credentials_are_accepted() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = test_state_with_auth(&mock.base_url, "local-dev-key");
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .header("authorization", "Bearer local-dev-key")
        .json(&serde_json::json!({
            "model": "nvidia/mock-model",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn invalid_credentials_are_rejected() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = test_state_with_auth(&mock.base_url, "local-dev-key");
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .header("authorization", "Bearer wrong-key")
        .json(&serde_json::json!({
            "model": "nvidia/mock-model",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["type"], "authentication_error");
}

#[tokio::test]
async fn missing_credentials_are_rejected() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = test_state_with_auth(&mock.base_url, "local-dev-key");
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "nvidia/mock-model",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
}

#[tokio::test]
async fn proxy_key_is_not_forwarded_to_upstream() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = test_state_with_auth(&mock.base_url, "local-dev-key");
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .header("authorization", "Bearer local-dev-key")
        .json(&serde_json::json!({
            "model": "nvidia/mock-model",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    // The upstream must have received the NVIDIA key, not the proxy key.
    let headers = mock
        .last_request_headers()
        .expect("mock received a request");
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert_eq!(auth, "Bearer test-nvidia-key");
    assert!(!auth.contains("local-dev-key"));
}

#[tokio::test]
async fn health_and_metrics_do_not_require_auth() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = test_state_with_auth(&mock.base_url, "local-dev-key");
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    // Public endpoints work without credentials.
    assert_eq!(
        client
            .get(format!("{base}/health"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .get(format!("{base}/metrics"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
}
