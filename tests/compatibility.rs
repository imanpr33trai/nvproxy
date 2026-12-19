//! Integration tests verifying protocol compatibility behaviors:
//! header filtering, request/response fidelity, and body limits.

mod common;

use common::{spawn_mock_provider, spawn_proxy, test_state};

#[tokio::test]
async fn hop_by_hop_headers_are_stripped() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = test_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .header("connection", "keep-alive")
        .header("transfer-encoding", "chunked")
        .header("x-custom", "preserved")
        .json(&serde_json::json!({
            "model": "nvidia/mock-model",
            "messages": [{"role": "user", "content": "hi"}],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    // The upstream should NOT have received the hop-by-hop headers.
    let headers = mock.last_request_headers().expect("request received");
    assert!(headers.get("connection").is_none());
    assert!(headers.get("transfer-encoding").is_none());
    // Custom headers should be preserved.
    assert_eq!(headers.get("x-custom").unwrap(), "preserved");
}

#[tokio::test]
async fn oversized_request_is_rejected() {
    let mock = spawn_mock_provider(Default::default()).await;
    let mut cfg = nvproxy::config::Config::default();
    cfg.auth.enabled = false;
    cfg.provider.nvidia.base_url = mock.base_url.clone();
    cfg.provider.nvidia.api_key = Some("test-nvidia-key".to_string());
    cfg.provider.nvidia.configured = true;
    cfg.models.default_model = Some("nvidia/mock-model".to_string());
    cfg.server.max_request_body_bytes = 100; // tiny limit
    let state = nvproxy::state::AppState::new(cfg).unwrap();
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    // Build a body larger than the limit.
    let big = "x".repeat(500);
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .header("content-type", "application/json")
        .body(format!(
            r#"{{"model":"m","messages":[{{"role":"user","content":"{big}"}}]}}"#
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 413);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "request_too_large");
}

#[tokio::test]
async fn response_headers_do_not_leak_upstream_secrets() {
    let mock = spawn_mock_provider(Default::default()).await;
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
    assert_eq!(resp.status(), 200);

    // The response must not contain an authorization header.
    assert!(resp.headers().get("authorization").is_none());
}

#[tokio::test]
async fn request_id_is_echoed() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = test_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .header("x-request-id", "test-req-123")
        .json(&serde_json::json!({
            "model": "nvidia/mock-model",
            "messages": [{"role": "user", "content": "hi"}],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers().get("x-request-id").unwrap(), "test-req-123");
}
