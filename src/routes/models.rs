//! Model listing endpoint.
//!
//! Supports both OpenAI-compatible and Anthropic-compatible listings on the
//! same `GET /v1/models` route. The response format is selected by the
//! incoming request:
//! - An `anthropic-version` header (or an Anthropic-style `limit` query) yields
//!   the Anthropic model-discovery listing.
//! - Otherwise the existing OpenAI listing is returned.
//!
//! Neither format exposes NVIDIA API credentials.

use axum::Json;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use serde_json::{Value, json};

use crate::state::AppState;

/// Query parameters for the models endpoint.
#[derive(Debug, Default, serde::Deserialize)]
pub struct ModelsQuery {
    /// Anthropic-style limit (also accepted by OpenAI clients).
    #[serde(default)]
    pub limit: Option<usize>,
}

/// `GET /v1/models` — return the configured model information.
///
/// Returns an Anthropic-compatible listing when the request identifies itself
/// as Anthropic (via the `anthropic-version` header), otherwise the OpenAI
/// listing. Does NOT expose NVIDIA API credentials.
pub async fn models(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ModelsQuery>,
) -> Json<Value> {
    // Anthropic format selection: an `anthropic-version` header indicates an
    // Anthropic client (Claude Code model discovery).
    let anthropic = headers
        .get("anthropic-version")
        .and_then(|v| v.to_str().ok())
        .is_some();

    if anthropic {
        return Json(anthropic_model_list(&state, query.limit));
    }

    Json(openai_model_list(&state).await)
}

/// The OpenAI-compatible model listing.
///
/// Combines (in this order, deduplicated by id):
/// 1. The configured default model.
/// 2. Configured model aliases.
/// 3. Live discovered NVIDIA models (when discovery is enabled).
///
/// Configured aliases always take precedence over a discovered model with the
/// same id, so an alias is never shadowed by the raw upstream id.
async fn openai_model_list(state: &AppState) -> Value {
    let config = &state.config;
    let mut entries: Vec<Value> = Vec::new();
    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();

    // The default model, if configured.
    if let Some(default) = &config.models.default_model {
        if seen.insert(default.clone()) {
            entries.push(json!({
                "id": default,
                "object": "model",
                "owned_by": "nvidia",
                "type": "default",
            }));
        }
    }

    // Configured aliases.
    for (alias, target) in &config.models.aliases {
        if seen.insert(alias.clone()) {
            entries.push(json!({
                "id": alias,
                "object": "model",
                "owned_by": "nvidia",
                "type": "alias",
                "upstream_model": target,
            }));
        }
    }

    // Live discovered models (best-effort; never fail the listing).
    if config.models.discovery_enabled {
        let snap = state.catalog.get().await;
        for (id, model) in &snap.models {
            // Skip if an alias/default already uses this id.
            if seen.contains(id) {
                continue;
            }
            entries.push(json!({
                "id": id,
                "object": "model",
                "owned_by": model.owned_by.as_deref().unwrap_or("nvidia"),
                "type": "discovered",
            }));
        }
    }

    json!({
        "object": "list",
        "data": entries,
    })
}

/// The Anthropic-compatible model-discovery listing.
///
/// Only models with a configured `anthropic_model_id` are listed (so NVIDIA
/// models are never misidentified as Claude models). Output is deterministic
/// (sorted by id) and respects the optional `limit`.
fn anthropic_model_list(state: &AppState, limit: Option<usize>) -> Value {
    let config = &state.config;
    let mut data: Vec<Value> = config
        .models
        .anthropic_aliases
        .keys()
        // Claude Code's gateway discovery filter retains only ids containing
        // "claude" or "anthropic" (case-insensitive). Exposing an id that would
        // be filtered out is pointless, so skip those here too. Configured
        // mappings are expected to satisfy this; the guard is defensive.
        .filter(|id| {
            id.to_ascii_lowercase().contains("claude")
                || id.to_ascii_lowercase().contains("anthropic")
        })
        .map(|id| {
            let display_name = config
                .models
                .anthropic_display_names
                .get(id)
                .cloned()
                .unwrap_or_else(|| format!("{id} (NVIDIA)"));
            let description = config
                .models
                .anthropic_descriptions
                .get(id)
                .cloned()
                .unwrap_or_else(|| "NVIDIA-backed model served through nvproxy".to_string());
            json!({
                "id": id,
                "display_name": display_name,
                "description": description,
            })
        })
        .collect();

    // Deterministic ordering by id.
    data.sort_by(|a, b| {
        a.get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .cmp(b.get("id").and_then(|v| v.as_str()).unwrap_or(""))
    });

    // Apply the limit safely.
    if let Some(limit) = limit {
        data.truncate(limit);
    }

    json!({
        "data": data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::state::AppState;
    use axum::http::HeaderMap;

    fn no_headers() -> HeaderMap {
        HeaderMap::new()
    }

    fn anthropic_headers() -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("anthropic-version", "2023-06-01".parse().unwrap());
        h
    }

    #[tokio::test]
    async fn lists_default_and_aliases() {
        let mut cfg = Config::default();
        cfg.auth.enabled = false;
        cfg.models.default_model = Some("nvidia/default".into());
        cfg.models
            .aliases
            .insert("fast".into(), "nvidia/fast".into());
        let state = AppState::new(cfg).unwrap();
        let v = models(
            State(state),
            no_headers(),
            Query(ModelsQuery { limit: None }),
        )
        .await
        .0;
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
        let v = models(
            State(state),
            no_headers(),
            Query(ModelsQuery { limit: None }),
        )
        .await
        .0;
        let s = v.to_string();
        assert!(!s.contains("super-secret"));
    }

    #[tokio::test]
    async fn anthropic_format_when_version_header() {
        let mut cfg = Config::default();
        cfg.auth.enabled = false;
        cfg.models
            .anthropic_aliases
            .insert("nvproxy-anthropic-coding".into(), "nvidia/model".into());
        cfg.models.anthropic_display_names.insert(
            "nvproxy-anthropic-coding".into(),
            "NVProxy Coding (NVIDIA)".into(),
        );
        let state = AppState::new(cfg).unwrap();
        let v = models(
            State(state),
            anthropic_headers(),
            Query(ModelsQuery { limit: None }),
        )
        .await
        .0;
        // Anthropic format has no "object" field; it has "data".
        assert!(v.get("object").is_none());
        let data = v["data"].as_array().unwrap();
        assert_eq!(data.len(), 1);
        assert_eq!(data[0]["id"], "nvproxy-anthropic-coding");
        assert_eq!(data[0]["display_name"], "NVProxy Coding (NVIDIA)");
    }

    #[tokio::test]
    async fn anthropic_limit_respected() {
        let mut cfg = Config::default();
        cfg.auth.enabled = false;
        cfg.models
            .anthropic_aliases
            .insert("a-claude".into(), "m1".into());
        cfg.models
            .anthropic_aliases
            .insert("b-claude".into(), "m2".into());
        let state = AppState::new(cfg).unwrap();
        let v = models(
            State(state),
            anthropic_headers(),
            Query(ModelsQuery { limit: Some(1) }),
        )
        .await
        .0;
        let data = v["data"].as_array().unwrap();
        assert_eq!(data.len(), 1);
    }
}
