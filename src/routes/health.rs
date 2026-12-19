//! Health and readiness endpoints.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::state::AppState;

/// `GET /health` — liveness. Returns immediately without upstream requests.
pub async fn health() -> Json<Value> {
    Json(json!({
        "status": "ok",
        "service": "nvproxy",
    }))
}

/// `GET /ready` — readiness and configuration validation.
///
/// Reports whether the proxy has valid runtime configuration and can accept
/// requests. Does NOT require NVIDIA connectivity.
pub async fn ready(State(state): State<AppState>) -> Response {
    let config = &state.config;

    let mut checks = serde_json::Map::new();
    let mut ready = true;

    // Auth configuration check.
    if config.auth.enabled {
        let ok = config.proxy_api_key().is_some();
        checks.insert("auth".into(), json!({"ok": ok}));
        if !ok {
            ready = false;
        }
    } else {
        checks.insert("auth".into(), json!({"ok": true, "enabled": false}));
    }

    // Provider configuration check (key present, not necessarily reachable).
    let provider_ok = config.nvidia_api_key().is_some();
    checks.insert(
        "provider".into(),
        json!({
            "ok": provider_ok,
            "configured": provider_ok,
            "base_url": config.provider.nvidia.base_url,
        }),
    );
    if !provider_ok {
        ready = false;
    }

    // Model configuration check.
    let models_ok = config.models.default_model.is_some() || !config.models.aliases.is_empty();
    checks.insert(
        "models".into(),
        json!({
            "ok": models_ok,
            "default": config.models.default_model,
            "alias_count": config.models.aliases.len(),
        }),
    );

    let status = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };

    (
        status,
        Json(json!({
            "status": if ready { "ready" } else { "not_ready" },
            "service": "nvproxy",
            "checks": checks,
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn health_returns_ok() {
        let v = health().await.0;
        assert_eq!(v["status"], "ok");
        assert_eq!(v["service"], "nvproxy");
    }
}
