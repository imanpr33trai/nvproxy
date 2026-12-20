//! Integration tests for model alias mapping.

mod common;

use common::{spawn_mock_provider, spawn_proxy};

fn state_with_aliases(base_url: &str, strict: bool) -> nvproxy::state::AppState {
    let mut cfg = nvproxy::config::Config::default();
    cfg.auth.enabled = false;
    cfg.provider.nvidia.base_url = base_url.to_string();
    cfg.provider.nvidia.api_key = Some("test-nvidia-key".to_string());
    cfg.provider.nvidia.configured = true;
    // Disable dynamic discovery so this test exercises configured-alias listing
    // in isolation (discovery is covered by dedicated tests).
    cfg.models.discovery_enabled = false;
    cfg.models.default_model = Some("nvidia/default-model".to_string());
    cfg.models
        .aliases
        .insert("fast".to_string(), "nvidia/fast-model".to_string());
    cfg.models
        .aliases
        .insert("coding".to_string(), "nvidia/coding-model".to_string());
    cfg.models.strict = strict;
    nvproxy::state::AppState::new(cfg).unwrap()
}

#[tokio::test]
async fn alias_maps_to_upstream_model() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = state_with_aliases(&mock.base_url, false);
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

    let bodies = mock.request_bodies();
    assert_eq!(bodies[0]["model"], "nvidia/fast-model");
}

#[tokio::test]
async fn unknown_model_passes_through_when_not_strict() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = state_with_aliases(&mock.base_url, false);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "some/unknown-model",
            "messages": [{"role": "user", "content": "hi"}],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let bodies = mock.request_bodies();
    assert_eq!(bodies[0]["model"], "some/unknown-model");
}

#[tokio::test]
async fn unknown_model_rejected_when_strict() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = state_with_aliases(&mock.base_url, true);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "some/unknown-model",
            "messages": [{"role": "user", "content": "hi"}],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "model_not_found");
}

#[tokio::test]
async fn models_endpoint_lists_aliases() {
    let mock = spawn_mock_provider(Default::default()).await;
    let state = state_with_aliases(&mock.base_url, false);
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
    // default + 2 aliases
    assert_eq!(data.len(), 3);
    // No secrets leaked.
    let s = body.to_string();
    assert!(!s.contains("test-nvidia-key"));
}
