//! Integration tests for the health and readiness endpoints.

mod common;

use common::{spawn_proxy, test_state};

#[tokio::test]
async fn health_returns_ok_without_upstream() {
    let state = test_state("http://127.0.0.1:1/v1"); // unreachable upstream
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client.get(format!("{base}/health")).send().await.unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["status"], "ok");
    assert_eq!(body["service"], "nvproxy");
}

#[tokio::test]
async fn ready_reports_ready_when_configured() {
    let state = test_state("http://127.0.0.1:1/v1");
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client.get(format!("{base}/ready")).send().await.unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["status"], "ready");
}

#[tokio::test]
async fn ready_reports_not_ready_without_provider_key() {
    // Build a state with no NVIDIA key.
    let mut cfg = nvproxy::config::Config::default();
    cfg.auth.enabled = false;
    cfg.provider.nvidia.api_key = None;
    cfg.provider.nvidia.configured = false;
    let state = nvproxy::state::AppState::new(cfg).unwrap();
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client.get(format!("{base}/ready")).send().await.unwrap();
    assert_eq!(resp.status(), 503);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["status"], "not_ready");
}
