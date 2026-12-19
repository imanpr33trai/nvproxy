//! Model listing endpoint.

use axum::Json;
use axum::extract::State;
use serde_json::{Value, json};

use crate::state::AppState;

/// `GET /v1/models` — return the configured model information.
///
/// Distinguishes configured aliases from actual provider model identifiers.
/// Does NOT expose NVIDIA API credentials.
pub async fn models(State(state): State<AppState>) -> Json<Value> {
    let config = &state.config;

    let mut data = Vec::new();

    // The default model, if configured.
    if let Some(default) = &config.models.default_model {
        data.push(json!({
            "id": default,
            "object": "model",
            "owned_by": "nvidia",
            "type": "default",
        }));
    }

    // Configured aliases.
    for (alias, target) in &config.models.aliases {
        data.push(json!({
            "id": alias,
            "object": "model",
            "owned_by": "nvidia",
            "type": "alias",
            "upstream_model": target,
        }));
    }

    Json(json!({
        "object": "list",
        "data": data,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::state::AppState;

    #[tokio::test]
    async fn lists_default_and_aliases() {
        let mut cfg = Config::default();
        cfg.auth.enabled = false;
        cfg.models.default_model = Some("nvidia/default".into());
        cfg.models
            .aliases
            .insert("fast".into(), "nvidia/fast".into());
        let state = AppState::new(cfg).unwrap();
        let v = models(State(state)).await.0;
        assert_eq!(v["object"], "list");
        let data = v["data"].as_array().unwrap();
        assert_eq!(data.len(), 2);
    }

    #[tokio::test]
    async fn does_not_leak_secrets() {
        let mut cfg = Config::default();
        cfg.auth.enabled = false;
        cfg.provider.nvidia.api_key = Some("super-secret".into());
        let state = AppState::new(cfg).unwrap();
        let v = models(State(state)).await.0;
        let s = v.to_string();
        assert!(!s.contains("super-secret"));
    }
}
