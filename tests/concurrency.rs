//! Integration tests for concurrency limits and overload handling.

mod common;

use common::{spawn_mock_provider, spawn_proxy};
use futures::StreamExt;

#[tokio::test]
async fn concurrency_limit_is_enforced() {
    // Mock that delays every response so requests pile up.
    let mock = spawn_mock_provider(common::MockConfig {
        delay_ms: Some(300),
        ..Default::default()
    })
    .await;

    let mut cfg = nvproxy::config::Config::default();
    cfg.auth.enabled = false;
    cfg.provider.nvidia.base_url = mock.base_url.clone();
    cfg.provider.nvidia.api_key = Some("test-nvidia-key".to_string());
    cfg.provider.nvidia.configured = true;
    cfg.models.default_model = Some("nvidia/mock-model".to_string());
    cfg.server.max_concurrent_requests = 2;
    cfg.server.overload_timeout_ms = 50; // short timeout to trigger overload
    let state = nvproxy::state::AppState::new(cfg).unwrap();
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let body = serde_json::json!({
        "model": "nvidia/mock-model",
        "messages": [{"role": "user", "content": "hi"}],
    });

    // Fire 4 concurrent requests; only 2 should be accepted, the rest overloaded.
    let mut handles = Vec::new();
    for _ in 0..4 {
        let client = client.clone();
        let base = base.clone();
        let body = body.clone();
        handles.push(tokio::spawn(async move {
            client
                .post(format!("{base}/v1/chat/completions"))
                .json(&body)
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        }));
    }

    let mut statuses = Vec::new();
    for h in handles {
        statuses.push(h.await.unwrap());
    }

    // At least one should be overloaded (503) since we exceeded the limit.
    let overloaded = statuses.iter().filter(|&&s| s == 503).count();
    assert!(
        overloaded >= 1,
        "expected at least one overload, got {statuses:?}"
    );
    // And at least one should succeed.
    let ok = statuses.iter().filter(|&&s| s == 200).count();
    assert!(ok >= 1, "expected at least one success, got {statuses:?}");
}

#[tokio::test]
async fn permits_are_released_after_stream() {
    // Verify that concurrency permits are released after a streaming response
    // completes, so subsequent requests are not blocked.
    let mock = spawn_mock_provider(common::MockConfig {
        stream: true,
        ..Default::default()
    })
    .await;

    let mut cfg = nvproxy::config::Config::default();
    cfg.auth.enabled = false;
    cfg.provider.nvidia.base_url = mock.base_url.clone();
    cfg.provider.nvidia.api_key = Some("test-nvidia-key".to_string());
    cfg.provider.nvidia.configured = true;
    cfg.models.default_model = Some("nvidia/mock-model".to_string());
    cfg.server.max_concurrent_requests = 1; // only one at a time
    cfg.server.overload_timeout_ms = 2000;
    let state = nvproxy::state::AppState::new(cfg).unwrap();
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let body = serde_json::json!({
        "model": "nvidia/mock-model",
        "messages": [{"role": "user", "content": "hi"}],
        "stream": true,
    });

    // First streaming request: drain it fully.
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let _ = chunk.unwrap();
    }

    // Second request should now succeed (permit was released).
    let resp2 = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp2.status(), 200);
}
