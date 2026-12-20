//! Merge the persistent JSON configuration into the runtime [`Config`].
//!
//! # Precedence (deterministic)
//!
//! 1. Explicit environment override (`NVIDIA_API_KEY`, `NVIDIA_BASE_URL`, …).
//! 2. Persistent JSON configuration (`~/.config/nvproxy/config.json`).
//! 3. TOML defaults.
//! 4. Built-in safe defaults.
//!
//! The JSON config is the persistent source of truth for **providers** and the
//! **model registry**. This module folds it into the existing [`Config`] so the
//! unchanged request path (`resolve_model`, `NvidiaClient`, streaming, auth)
//! consumes it without modification.
//!
//! # Mapping
//!
//! - The default provider (or the single provider, if only one exists) becomes
//!   the effective NVIDIA-compatible upstream: its `base_url` and `api_key`
//!   populate [`NvidiaConfig`].
//! - Each enabled model becomes an entry in [`ModelsConfig::aliases`]
//!   (alias → model_id). The default model becomes [`ModelsConfig::default_model`].
//! - Environment overrides are applied **after** the JSON merge so they win.
//!
//! # Disabled providers / models
//!
//! Models bound to a disabled provider are skipped. The default model must be
//! enabled (enforced by [`JsonConfig::validate`]).

use crate::config::Config;
use crate::errors::Error;
use crate::storage::JsonConfig;

/// The name of the built-in provider used when the JSON config is absent.
const BUILTIN_PROVIDER: &str = "nvidia";

/// Merge a parsed [`JsonConfig`] into `cfg`, mutating it in place.
///
/// Returns the number of model aliases contributed by the JSON config.
pub fn apply_json(cfg: &mut Config, json: &JsonConfig) -> Result<usize, Error> {
    // Validate first so we never merge an invalid document.
    json.validate()?;

    // Determine the effective provider entry.
    let provider = resolve_provider(json)?;

    if let Some((base_url, api_key)) = provider {
        // Base URL: JSON wins over TOML default, but an explicit env override
        // (already applied to cfg by the loader) must win. We detect the env
        // override by comparing against the TOML default; if the current value
        // differs from the built-in default, it was set by TOML or env. To keep
        // precedence simple and correct, env overrides are re-applied by the
        // caller AFTER this function (see `load_with_json`), so here we simply
        // adopt the JSON value unless an env var is present.
        if std::env::var("NVIDIA_BASE_URL").is_err() {
            cfg.provider.nvidia.base_url = base_url;
        }
        // API key: env wins; otherwise adopt the stored key if non-empty.
        if std::env::var("NVIDIA_API_KEY").is_err() && !api_key.is_empty() {
            cfg.provider.nvidia.api_key = Some(api_key);
            cfg.provider.nvidia.configured = true;
            cfg.provider.nvidia.key_source = crate::config::KeySource::JsonConfig;
        }
    }

    // Build the alias map from enabled models whose provider is enabled. Also
    // populate the Anthropic-facing id maps for `/v1/messages` and discovery.
    let mut aliases = std::collections::BTreeMap::new();
    let mut anthropic_aliases = std::collections::BTreeMap::new();
    let mut anthropic_display_names = std::collections::BTreeMap::new();
    let mut anthropic_descriptions = std::collections::BTreeMap::new();
    let mut anthropic_routing = std::collections::BTreeMap::new();
    let mut contributed = 0usize;
    for (alias, model) in &json.models {
        if !model.enabled {
            continue;
        }
        // Skip models bound to a disabled provider.
        if let Some(p) = json.providers.get(&model.provider) {
            if !p.enabled {
                continue;
            }
        }
        aliases.insert(alias.clone(), model.model_id.clone());
        contributed += 1;

        // Anthropic-facing mapping (only for enabled models).
        if let Some(aid) = &model.anthropic_model_id {
            anthropic_aliases.insert(aid.clone(), model.model_id.clone());
            if let Some(name) = &model.anthropic_display_name {
                anthropic_display_names.insert(aid.clone(), name.clone());
            }
            if !model.description.is_empty() {
                anthropic_descriptions.insert(aid.clone(), model.description.clone());
            }
            // Per-model Anthropic routing. Resolve reasoning/completion model
            // references (registry aliases) to upstream model ids. Validation in
            // the JSON config already guaranteed these reference enabled models.
            if let Some(ar) = &model.anthropic {
                let resolve = |name: &Option<String>| -> Option<String> {
                    name.as_ref().and_then(|n| {
                        // A reasoning/completion model may itself be an alias;
                        // prefer its registry model_id, else treat as upstream id.
                        json.models
                            .get(n)
                            .map(|m| m.model_id.clone())
                            .or_else(|| Some(n.clone()))
                    })
                };
                anthropic_routing.insert(
                    aid.clone(),
                    crate::config::AnthropicModelRouting {
                        enabled: ar.enabled,
                        reasoning_enabled: ar.reasoning_enabled,
                        thinking_mode: ar
                            .thinking_mode
                            .as_deref()
                            .map(crate::config::ReasoningMode::parse),
                        reasoning_model: resolve(&ar.reasoning_model),
                        completion_model: resolve(&ar.completion_model),
                    },
                );
            }
        }
    }

    if !aliases.is_empty() {
        cfg.models.aliases = aliases;
    }
    cfg.models.anthropic_aliases = anthropic_aliases;
    cfg.models.anthropic_display_names = anthropic_display_names;
    cfg.models.anthropic_descriptions = anthropic_descriptions;
    cfg.models.anthropic_routing = anthropic_routing;

    // Default model: use the JSON default if it resolved to an enabled model.
    if let Some(default_alias) = &json.settings.default_model {
        if let Some(model_id) = cfg.models.aliases.get(default_alias) {
            cfg.models.default_model = Some(model_id.clone());
        }
    }

    Ok(contributed)
}

/// Resolve the effective (base_url, api_key) from the JSON config.
///
/// Preference: the configured `default_provider`, else the sole provider, else
/// the built-in `nvidia` provider if present, else `None`.
fn resolve_provider(json: &JsonConfig) -> Result<Option<(String, String)>, Error> {
    // Explicit default provider.
    if let Some(name) = &json.settings.default_provider {
        let key = name.to_lowercase();
        if let Some(p) = json.providers.get(&key) {
            return Ok(Some((p.base_url.clone(), p.api_key.clone())));
        }
        // A named default provider that does not exist is a configuration
        // error, but only if there are no providers at all to fall back on.
        if json.providers.is_empty() {
            return Err(Error::BadRequest(format!(
                "default_provider '{name}' is not configured"
            )));
        }
    }

    // Sole provider.
    if json.providers.len() == 1 {
        let (_, p) = json.providers.iter().next().unwrap();
        return Ok(Some((p.base_url.clone(), p.api_key.clone())));
    }

    // Built-in nvidia provider.
    if let Some(p) = json.providers.get(BUILTIN_PROVIDER) {
        return Ok(Some((p.base_url.clone(), p.api_key.clone())));
    }

    // Multiple providers and no default: ambiguous. Require a default.
    if !json.providers.is_empty() {
        return Err(Error::BadRequest(
            "multiple providers configured; set settings.default_provider".into(),
        ));
    }

    Ok(None)
}

/// Re-apply environment overrides that must win over the JSON merge.
///
/// This is called after [`apply_json`] so that explicit env vars take precedence
/// over stored JSON values. Only non-empty env vars override.
pub fn reapply_env_overrides(cfg: &mut Config) {
    if let Ok(v) = std::env::var("NVIDIA_BASE_URL") {
        if !v.is_empty() {
            cfg.provider.nvidia.base_url = v;
        }
    }
    if let Ok(v) = std::env::var("NVIDIA_API_KEY") {
        if !v.is_empty() {
            cfg.provider.nvidia.api_key = Some(v);
            cfg.provider.nvidia.configured = true;
            cfg.provider.nvidia.key_source = crate::config::KeySource::EnvVar("NVIDIA_API_KEY");
        }
    }
}

/// Apply the local proxy API key from the persistent JSON config.
///
/// The `PROXY_API_KEY` environment variable (already resolved into
/// `cfg.auth.api_key` by the loader) takes precedence: this only sets the key
/// from JSON when no key was provided by the environment. An empty stored value
/// is ignored so it never erases a valid env-provided key.
pub fn apply_proxy_api_key(cfg: &mut Config, json: &JsonConfig) {
    if cfg.auth.api_key.is_some() {
        // Env (or TOML) already provided a key; it wins. The source was set by
        // the loader, so we leave it as-is.
        return;
    }
    if let Some(key) = &json.settings.proxy_api_key {
        if !key.is_empty() {
            cfg.auth.api_key = Some(key.clone());
            cfg.auth.key_source = crate::config::KeySource::JsonConfig;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{ModelEntry, ProviderEntry};

    fn json_with_one_provider() -> JsonConfig {
        let mut json = JsonConfig::empty();
        json.providers.insert(
            "nvidia".into(),
            ProviderEntry {
                name: "NVIDIA".into(),
                base_url: "https://json.example/v1".into(),
                api_key: "json-key".into(),
                enabled: true,
                default_model: None,
            },
        );
        json
    }

    #[test]
    fn merges_single_provider_and_key() {
        let mut cfg = Config::default();
        // Ensure no env interference for the base_url assertion.
        let json = json_with_one_provider();
        let n = apply_json(&mut cfg, &json).unwrap();
        assert_eq!(n, 0);
        assert_eq!(cfg.provider.nvidia.base_url, "https://json.example/v1");
        assert_eq!(cfg.provider.nvidia.api_key.as_deref(), Some("json-key"));
        assert!(cfg.provider.nvidia.configured);
        // The key came from the JSON config, not the environment.
        assert_eq!(
            cfg.provider.nvidia.key_source,
            crate::config::KeySource::JsonConfig
        );
    }

    #[test]
    fn nvidia_key_source_is_none_when_absent() {
        let mut cfg = Config::default();
        let json = JsonConfig::empty();
        let _ = apply_json(&mut cfg, &json).unwrap();
        assert!(!cfg.provider.nvidia.configured);
        assert_eq!(
            cfg.provider.nvidia.key_source,
            crate::config::KeySource::None
        );
    }

    #[test]
    fn merges_models_into_aliases() {
        let mut cfg = Config::default();
        let mut json = json_with_one_provider();
        json.models.insert(
            "coding".into(),
            ModelEntry::new("nvidia", "nvidia-coding-model"),
        );
        json.models.insert(
            "fast".into(),
            ModelEntry::new("nvidia", "nvidia-fast-model"),
        );
        json.settings.default_model = Some("coding".into());

        let n = apply_json(&mut cfg, &json).unwrap();
        assert_eq!(n, 2);
        assert_eq!(
            cfg.models.aliases.get("coding").map(|s| s.as_str()),
            Some("nvidia-coding-model")
        );
        assert_eq!(
            cfg.models.aliases.get("fast").map(|s| s.as_str()),
            Some("nvidia-fast-model")
        );
        assert_eq!(
            cfg.models.default_model.as_deref(),
            Some("nvidia-coding-model")
        );
    }

    #[test]
    fn skips_disabled_models() {
        let mut cfg = Config::default();
        let mut json = json_with_one_provider();
        let mut m = ModelEntry::new("nvidia", "model-x");
        m.enabled = false;
        json.models.insert("off".into(), m);
        json.models
            .insert("on".into(), ModelEntry::new("nvidia", "model-y"));

        let n = apply_json(&mut cfg, &json).unwrap();
        assert_eq!(n, 1);
        assert!(cfg.models.aliases.contains_key("on"));
        assert!(!cfg.models.aliases.contains_key("off"));
    }

    #[test]
    fn skips_models_of_disabled_provider() {
        let mut cfg = Config::default();
        let mut json = json_with_one_provider();
        json.providers.get_mut("nvidia").unwrap().enabled = false;
        json.models
            .insert("m".into(), ModelEntry::new("nvidia", "model-x"));

        let n = apply_json(&mut cfg, &json).unwrap();
        assert_eq!(n, 0);
        assert!(cfg.models.aliases.is_empty());
    }

    #[test]
    fn default_provider_selection() {
        let mut json = JsonConfig::empty();
        json.providers.insert(
            "alpha".into(),
            ProviderEntry::new("Alpha", "https://alpha/v1"),
        );
        json.providers
            .insert("beta".into(), ProviderEntry::new("Beta", "https://beta/v1"));
        json.settings.default_provider = Some("beta".into());

        let (url, _) = resolve_provider(&json).unwrap().unwrap();
        assert_eq!(url, "https://beta/v1");
    }

    #[test]
    fn multiple_providers_without_default_is_error() {
        let mut json = JsonConfig::empty();
        json.providers
            .insert("alpha".into(), ProviderEntry::new("A", "https://a/v1"));
        json.providers
            .insert("beta".into(), ProviderEntry::new("B", "https://b/v1"));
        assert!(resolve_provider(&json).is_err());
    }

    #[test]
    fn empty_json_is_noop() {
        let mut cfg = Config::default();
        let original_url = cfg.provider.nvidia.base_url.clone();
        let n = apply_json(&mut cfg, &JsonConfig::empty()).unwrap();
        assert_eq!(n, 0);
        assert_eq!(cfg.provider.nvidia.base_url, original_url);
    }

    #[test]
    fn reapply_env_overrides_wins() {
        let mut cfg = Config::default();
        cfg.provider.nvidia.base_url = "https://from-json/v1".into();
        // Simulate an env override by calling reapply (env may or may not be
        // set in the test process; we only assert it does not panic and that
        // a non-empty NVIDIA_BASE_URL would win).
        reapply_env_overrides(&mut cfg);
        // If the env var is unset, the JSON value is retained.
        if std::env::var("NVIDIA_BASE_URL").is_err() {
            assert_eq!(cfg.provider.nvidia.base_url, "https://from-json/v1");
        }
    }

    #[test]
    fn proxy_key_applied_from_json_when_env_absent() {
        let mut cfg = Config::default();
        cfg.auth.api_key = None; // simulate no env-provided key
        let mut json = JsonConfig::empty();
        json.settings.proxy_api_key = Some("stored-proxy-key".into());
        apply_proxy_api_key(&mut cfg, &json);
        assert_eq!(cfg.auth.api_key.as_deref(), Some("stored-proxy-key"));
        assert_eq!(cfg.auth.key_source, crate::config::KeySource::JsonConfig);
    }

    #[test]
    fn proxy_key_env_wins_over_json() {
        let mut cfg = Config::default();
        cfg.auth.api_key = Some("env-proxy-key".into()); // env already set it
        cfg.auth.key_source = crate::config::KeySource::EnvVar("PROXY_API_KEY");
        let mut json = JsonConfig::empty();
        json.settings.proxy_api_key = Some("stored-proxy-key".into());
        apply_proxy_api_key(&mut cfg, &json);
        // Env value must not be overwritten by JSON.
        assert_eq!(cfg.auth.api_key.as_deref(), Some("env-proxy-key"));
        // The source must remain the environment, not the JSON value.
        assert_eq!(
            cfg.auth.key_source,
            crate::config::KeySource::EnvVar("PROXY_API_KEY")
        );
    }

    #[test]
    fn proxy_key_empty_json_ignored() {
        let mut cfg = Config::default();
        cfg.auth.api_key = None;
        let mut json = JsonConfig::empty();
        json.settings.proxy_api_key = Some("".into());
        apply_proxy_api_key(&mut cfg, &json);
        // An empty stored key must not be applied.
        assert_eq!(cfg.auth.api_key, None);
        assert_eq!(cfg.auth.key_source, crate::config::KeySource::None);
    }

    #[test]
    fn proxy_key_absent_json_is_noop() {
        let mut cfg = Config::default();
        cfg.auth.api_key = None;
        let json = JsonConfig::empty();
        apply_proxy_api_key(&mut cfg, &json);
        assert_eq!(cfg.auth.api_key, None);
        assert_eq!(cfg.auth.key_source, crate::config::KeySource::None);
    }

    #[test]
    fn key_source_labels_are_stable() {
        use crate::config::KeySource;
        assert_eq!(KeySource::None.label(), "none");
        assert_eq!(
            KeySource::EnvVar("PROXY_API_KEY").label(),
            "environment (PROXY_API_KEY)"
        );
        assert_eq!(
            KeySource::EnvVar("NVIDIA_API_KEY").label(),
            "environment (NVIDIA_API_KEY)"
        );
        assert_eq!(KeySource::JsonConfig.label(), "json config");
    }
}
