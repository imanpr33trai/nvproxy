//! Integration tests verifying the running proxy uses the persistent JSON
//! configuration: alias resolution, provider key injection, base URL selection,
//! streaming preservation, and secret isolation.
//!
//! Uses a mock provider and a temporary JSON config file; no real NVIDIA key.

mod common;

use common::{spawn_mock_provider, spawn_proxy};
use futures::StreamExt;
use nvproxy::config;
use nvproxy::config::Config;
use nvproxy::storage::{JsonConfig, ModelEntry, ProviderEntry};

/// Build a Config by loading TOML defaults (auth disabled) and merging a JSON
/// config, mirroring the server's `load_with_json` precedence.
fn config_from_json(json: &JsonConfig) -> nvproxy::state::AppState {
    // Start from defaults with auth disabled (test convenience).
    let mut cfg = Config::default();
    cfg.auth.enabled = false;
    cfg.server.host = "127.0.0.1".to_string();
    // Merge the JSON config (provider + models).
    config::apply_json(&mut cfg, json).unwrap();
    nvproxy::state::AppState::new(cfg).unwrap()
}

fn sample_json(base_url: &str) -> JsonConfig {
    let mut json = JsonConfig::empty();
    json.providers.insert(
        "nvidia".into(),
        ProviderEntry {
            name: "NVIDIA".into(),
            base_url: base_url.to_string(),
            api_key: "json-stored-key".into(),
            enabled: true,
            default_model: None,
        },
    );
    json.models.insert(
        "coding".into(),
        ModelEntry::new("nvidia", "nvidia/mock-model"),
    );
    json.settings.default_model = Some("coding".into());
    json
}

#[tokio::test]
async fn proxy_resolves_alias_from_json_config() {
    let mock = spawn_mock_provider(Default::default()).await;
    let json = sample_json(&mock.base_url);
    let state = config_from_json(&json);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "coding",
            "messages": [{"role": "user", "content": "hi"}],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    // The alias must have resolved to the upstream model id.
    let bodies = mock.request_bodies();
    assert_eq!(bodies[0]["model"], "nvidia/mock-model");
}

#[tokio::test]
async fn proxy_uses_json_provider_base_url() {
    let mock = spawn_mock_provider(Default::default()).await;
    let json = sample_json(&mock.base_url);
    let state = config_from_json(&json);

    // The merged config must point at the mock, not the built-in default.
    assert_eq!(
        state.config.provider.nvidia.base_url, mock.base_url,
        "JSON base_url should win over the TOML default"
    );
}

#[tokio::test]
async fn proxy_uses_json_provider_key() {
    let mock = spawn_mock_provider(Default::default()).await;
    let json = sample_json(&mock.base_url);
    let state = config_from_json(&json);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "coding",
            "messages": [{"role": "user", "content": "hi"}],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    // The upstream must receive the JSON-stored key, not a default.
    let headers = mock.last_request_headers().expect("request received");
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert_eq!(auth, "Bearer json-stored-key");
}

#[tokio::test]
async fn proxy_default_model_from_json() {
    let mock = spawn_mock_provider(Default::default()).await;
    let json = sample_json(&mock.base_url);
    let state = config_from_json(&json);

    // The default model should be the JSON default's model_id.
    assert_eq!(
        state.config.models.default_model.as_deref(),
        Some("nvidia/mock-model")
    );
}

#[tokio::test]
async fn streaming_still_works_with_json_config() {
    let mock = spawn_mock_provider(common::MockConfig {
        stream: true,
        ..Default::default()
    })
    .await;
    let json = sample_json(&mock.base_url);
    let state = config_from_json(&json);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "coding",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": true,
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
    assert!(full.contains("[DONE]"));
    assert!(full.contains("Hello"));
}

#[tokio::test]
async fn json_key_not_exposed_in_responses() {
    let mock = spawn_mock_provider(Default::default()).await;
    let json = sample_json(&mock.base_url);
    let state = config_from_json(&json);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "coding",
            "messages": [{"role": "user", "content": "hi"}],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body = resp.text().await.unwrap();
    assert!(!body.contains("json-stored-key"));
}

#[tokio::test]
async fn persistence_survives_restart() {
    // Simulate: write JSON config, build state, then rebuild state from the
    // same file (a "restart") and confirm the config is identical.
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.json");

    let mut json = JsonConfig::empty();
    json.providers.insert(
        "nvidia".into(),
        ProviderEntry {
            name: "NVIDIA".into(),
            base_url: "https://restart.example/v1".into(),
            api_key: "restart-key".into(),
            enabled: true,
            default_model: None,
        },
    );
    json.models
        .insert("coding".into(), ModelEntry::new("nvidia", "model-z"));
    json.settings.default_model = Some("coding".into());

    nvproxy::storage::save_to(&file, &json).unwrap();

    // "Restart": load from disk and merge.
    let loaded = nvproxy::storage::load_from(&file).unwrap().unwrap();
    let mut cfg = Config::default();
    cfg.auth.enabled = false;
    config::apply_json(&mut cfg, &loaded).unwrap();

    assert_eq!(cfg.provider.nvidia.base_url, "https://restart.example/v1");
    assert_eq!(cfg.provider.nvidia.api_key.as_deref(), Some("restart-key"));
    assert_eq!(
        cfg.models.aliases.get("coding").map(|s| s.as_str()),
        Some("model-z")
    );
    assert_eq!(cfg.models.default_model.as_deref(), Some("model-z"));
}

#[test]
fn example_config_file_is_valid() {
    // The shipped example must always parse and validate.
    let text = std::fs::read_to_string("config/config.example.json")
        .expect("config/config.example.json should exist");
    let cfg = JsonConfig::parse(&text).expect("example config must be valid");
    assert_eq!(cfg.schema_version, nvproxy::storage::CURRENT_SCHEMA_VERSION);
    assert!(!cfg.providers.is_empty());
    assert!(!cfg.models.is_empty());
}

#[tokio::test]
async fn invalid_model_reference_is_rejected() {
    // A JSON config whose model references a missing provider must fail to
    // merge (referential integrity).
    let mut json = JsonConfig::empty();
    json.providers.insert(
        "nvidia".into(),
        ProviderEntry::new("NVIDIA", "https://x/v1"),
    );
    json.models
        .insert("bad".into(), ModelEntry::new("ghost", "model-x"));

    let mut cfg = Config::default();
    cfg.auth.enabled = false;
    // apply_json validates, so this must error.
    assert!(config::apply_json(&mut cfg, &json).is_err());
}
