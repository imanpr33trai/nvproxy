//! Versioned persistent JSON configuration schema.
//!
//! This is the persistent source of truth for **providers** (base URL + API
//! key) and the **model registry** (alias → provider + model id + parameters).
//!
//! # Schema
//!
//! ```json
//! {
//!   "schema_version": 1,
//!   "settings": { "default_provider": "nvidia", "default_model": "coding" },
//!   "providers": {
//!     "nvidia": {
//!       "name": "NVIDIA",
//!       "base_url": "https://integrate.api.nvidia.com/v1",
//!       "api_key": "",
//!       "enabled": true,
//!       "default_model": "nvidia-model-name"
//!     }
//!   },
//!   "models": {
//!     "coding": {
//!       "provider": "nvidia",
//!       "model_id": "nvidia-model-name",
//!       "description": "Coding model",
//!       "enabled": true,
//!       "parameters": { "temperature": 0.2, "top_p": 0.9 }
//!     }
//!   }
//! }
//! ```
//!
//! # Versioning
//!
//! - `schema_version` is required and must equal [`CURRENT_SCHEMA_VERSION`].
//! - An **unsupported newer** version is a hard compatibility error; the file
//!   is never overwritten.
//! - Unknown fields are ignored on read (forward-compatible).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::errors::Error;

/// The schema version this build understands and writes.
pub const CURRENT_SCHEMA_VERSION: u32 = 1;

/// Top-level persistent configuration.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct JsonConfig {
    /// Schema version. Required on read; written as [`CURRENT_SCHEMA_VERSION`].
    pub schema_version: u32,
    #[serde(default)]
    pub settings: Settings,
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderEntry>,
    #[serde(default)]
    pub models: BTreeMap<String, ModelEntry>,
}

/// Global settings.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Settings {
    /// Preferred provider name (informational; resolution uses model.provider).
    #[serde(default)]
    pub default_provider: Option<String>,
    /// Default model alias used when a request omits `model`.
    #[serde(default)]
    pub default_model: Option<String>,
    /// Reserved for future use (auto-start). Not acted upon in this MVP.
    #[serde(default)]
    pub auto_start: bool,
    /// The local proxy API key that agents must present. Stored in plaintext
    /// locally (same documented MVP choice as provider keys); never logged,
    /// echoed, or returned over HTTP. An empty/absent value means "not set".
    /// The `PROXY_API_KEY` environment variable overrides this when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_api_key: Option<String>,
}

/// A provider entry: base URL, credential, and enablement.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderEntry {
    /// Human-readable display name.
    #[serde(default)]
    pub name: String,
    /// Upstream base URL (e.g. `https://integrate.api.nvidia.com/v1`).
    pub base_url: String,
    /// API key. Stored in plaintext locally (documented MVP choice); never
    /// logged, echoed, or returned over HTTP. An empty string means "not set".
    #[serde(default)]
    pub api_key: String,
    /// Whether the provider is enabled for new requests.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Provider-specific default model id (informational).
    #[serde(default)]
    pub default_model: Option<String>,
}

impl ProviderEntry {
    /// A new, enabled provider with no key set.
    pub fn new(name: impl Into<String>, base_url: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            base_url: base_url.into(),
            api_key: String::new(),
            enabled: true,
            default_model: None,
        }
    }

    /// Whether a non-empty API key is stored.
    pub fn has_key(&self) -> bool {
        !self.api_key.is_empty()
    }
}

fn default_true() -> bool {
    true
}

/// A model registry entry: an alias bound to a provider and model id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelEntry {
    /// The provider this model routes to (must exist in `providers`).
    pub provider: String,
    /// The upstream model id sent to the provider.
    pub model_id: String,
    /// Optional human-readable description.
    #[serde(default)]
    pub description: String,
    /// Whether the model is enabled for new requests.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Optional default sampling parameters (temperature, top_p, ...).
    #[serde(default)]
    pub parameters: BTreeMap<String, serde_json::Value>,
    /// Optional Anthropic-facing model id (for Claude Code model discovery and
    /// `/v1/messages` requests). Backward-compatible optional field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anthropic_model_id: Option<String>,
    /// Optional Anthropic-facing display name (for model discovery listings).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anthropic_display_name: Option<String>,
    /// Optional Anthropic-specific routing and behavior overrides.
    /// Backward-compatible optional field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anthropic: Option<AnthropicRouting>,
}

/// Per-model Anthropic routing / behavior overrides.
///
/// All fields are optional; an absent `anthropic` object means "use the global
/// defaults". Reasoning routing is explicit configuration only — nvproxy never
/// infers reasoning capability from a model name.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AnthropicRouting {
    /// Whether this model is exposed for Anthropic requests at all.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Whether reasoning is expected/enabled for this model. Informational:
    /// the exposure policy (`reasoning_mode`) still governs what is surfaced.
    #[serde(default)]
    pub reasoning_enabled: bool,
    /// Override the global reasoning exposure mode for this model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_mode: Option<String>,
    /// Optional distinct upstream model id used when reasoning is requested.
    /// Must reference a configured model; validated at load time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_model: Option<String>,
    /// Optional distinct upstream model id used for ordinary completion when a
    /// separate reasoning model is configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_model: Option<String>,
}

impl ModelEntry {
    /// A new, enabled model entry.
    pub fn new(provider: impl Into<String>, model_id: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            model_id: model_id.into(),
            description: String::new(),
            enabled: true,
            parameters: BTreeMap::new(),
            anthropic_model_id: None,
            anthropic_display_name: None,
            anthropic: None,
        }
    }
}

impl JsonConfig {
    /// Create an empty configuration at the current schema version.
    pub fn empty() -> Self {
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            ..Default::default()
        }
    }

    /// Parse and validate a JSON document.
    ///
    /// Enforces the schema version and referential integrity (every model's
    /// provider must exist; the default model, if set, must exist and be
    /// enabled).
    pub fn parse(text: &str) -> Result<Self, Error> {
        let cfg: JsonConfig = serde_json::from_str(text)
            .map_err(|e| Error::BadRequest(format!("invalid JSON configuration: {e}")))?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Serialize to pretty-printed JSON.
    pub fn to_json(&self) -> Result<String, Error> {
        serde_json::to_string_pretty(self).map_err(|_| Error::Internal)
    }

    /// Validate schema version and referential integrity.
    pub fn validate(&self) -> Result<(), Error> {
        if self.schema_version != CURRENT_SCHEMA_VERSION {
            if self.schema_version > CURRENT_SCHEMA_VERSION {
                return Err(Error::BadRequest(format!(
                    "configuration schema version {} is newer than this build supports \
                     (max {CURRENT_SCHEMA_VERSION}); refusing to read or overwrite it",
                    self.schema_version
                )));
            }
            return Err(Error::BadRequest(format!(
                "unsupported configuration schema version {} (expected {CURRENT_SCHEMA_VERSION})",
                self.schema_version
            )));
        }

        // Every model must reference an existing provider. Anthropic-facing ids
        // must be unique across models so discovery and resolution are unambiguous.
        let mut seen_anthropic_ids: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::new();
        for (alias, model) in &self.models {
            if alias.trim().is_empty() {
                return Err(Error::BadRequest("model alias must not be empty".into()));
            }
            if model.model_id.trim().is_empty() {
                return Err(Error::BadRequest(format!(
                    "model '{alias}' has an empty model_id"
                )));
            }
            if !self.providers.contains_key(&model.provider) {
                return Err(Error::BadRequest(format!(
                    "model '{alias}' references unknown provider '{}'",
                    model.provider
                )));
            }
            if let Some(aid) = &model.anthropic_model_id {
                if aid.trim().is_empty() {
                    return Err(Error::BadRequest(format!(
                        "model '{alias}' has an empty anthropic_model_id"
                    )));
                }
                if !seen_anthropic_ids.insert(aid.clone()) {
                    return Err(Error::BadRequest(format!(
                        "duplicate anthropic_model_id '{aid}' (must be unique)"
                    )));
                }
            }
            // Reasoning routing must reference configured, enabled models.
            if let Some(ar) = &model.anthropic {
                if let Some(rm) = &ar.reasoning_model {
                    if rm.trim().is_empty() {
                        return Err(Error::BadRequest(format!(
                            "model '{alias}' has an empty anthropic.reasoning_model"
                        )));
                    }
                    match self.models.get(rm) {
                        None => {
                            return Err(Error::BadRequest(format!(
                                "model '{alias}' anthropic.reasoning_model '{rm}' does not match any configured model"
                            )));
                        }
                        Some(target) if !target.enabled => {
                            return Err(Error::BadRequest(format!(
                                "model '{alias}' anthropic.reasoning_model '{rm}' is disabled"
                            )));
                        }
                        Some(_) => {}
                    }
                }
                if let Some(cm) = &ar.completion_model {
                    if cm.trim().is_empty() {
                        return Err(Error::BadRequest(format!(
                            "model '{alias}' has an empty anthropic.completion_model"
                        )));
                    }
                    match self.models.get(cm) {
                        None => {
                            return Err(Error::BadRequest(format!(
                                "model '{alias}' anthropic.completion_model '{cm}' does not match any configured model"
                            )));
                        }
                        Some(target) if !target.enabled => {
                            return Err(Error::BadRequest(format!(
                                "model '{alias}' anthropic.completion_model '{cm}' is disabled"
                            )));
                        }
                        Some(_) => {}
                    }
                }
            }
        }

        // The default model, if set, must exist and be enabled.
        if let Some(default) = &self.settings.default_model {
            match self.models.get(default) {
                None => {
                    return Err(Error::BadRequest(format!(
                        "default_model '{default}' does not match any configured model"
                    )));
                }
                Some(m) if !m.enabled => {
                    return Err(Error::BadRequest(format!(
                        "default_model '{default}' is disabled"
                    )));
                }
                Some(_) => {}
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> JsonConfig {
        let mut cfg = JsonConfig::empty();
        cfg.providers.insert(
            "nvidia".into(),
            ProviderEntry {
                name: "NVIDIA".into(),
                base_url: "https://integrate.api.nvidia.com/v1".into(),
                api_key: "nvx".into(),
                enabled: true,
                default_model: None,
            },
        );
        let mut coding = ModelEntry::new("nvidia", "nvidia-model");
        coding.description = "Coding".into();
        cfg.models.insert("coding".into(), coding);
        cfg.settings.default_model = Some("coding".into());
        cfg
    }

    #[test]
    fn round_trip() {
        let cfg = sample();
        let json = cfg.to_json().unwrap();
        let parsed = JsonConfig::parse(&json).unwrap();
        assert_eq!(parsed.schema_version, CURRENT_SCHEMA_VERSION);
        assert_eq!(parsed.providers.len(), 1);
        assert_eq!(parsed.models.len(), 1);
        assert_eq!(parsed.settings.default_model.as_deref(), Some("coding"));
    }

    #[test]
    fn validates_referential_integrity() {
        let mut cfg = sample();
        cfg.models.get_mut("coding").unwrap().provider = "missing".into();
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn rejects_newer_schema_version() {
        let json = format!(
            r#"{{"schema_version": {}, "providers": {{}}, "models": {{}}}}"#,
            CURRENT_SCHEMA_VERSION + 1
        );
        let err = JsonConfig::parse(&json).unwrap_err();
        assert!(err.to_string().contains("newer"));
    }

    #[test]
    fn rejects_older_schema_version() {
        let json = r#"{"schema_version": 0, "providers": {}, "models": {}}"#;
        assert!(JsonConfig::parse(json).is_err());
    }

    #[test]
    fn rejects_empty_model_id() {
        let mut cfg = sample();
        cfg.models.get_mut("coding").unwrap().model_id = "  ".into();
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn rejects_default_model_not_found() {
        let mut cfg = sample();
        cfg.settings.default_model = Some("nonexistent".into());
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn rejects_default_model_disabled() {
        let mut cfg = sample();
        cfg.models.get_mut("coding").unwrap().enabled = false;
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn ignores_unknown_fields() {
        let json = r#"{
            "schema_version": 1,
            "future_field": {"x": 1},
            "providers": {},
            "models": {}
        }"#;
        assert!(JsonConfig::parse(json).is_ok());
    }

    #[test]
    fn empty_config_is_valid() {
        let cfg = JsonConfig::empty();
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn has_key_detection() {
        let mut p = ProviderEntry::new("n", "u");
        assert!(!p.has_key());
        p.api_key = "secret".into();
        assert!(p.has_key());
    }

    #[test]
    fn anthropic_routing_with_valid_reasoning_model_is_valid() {
        let mut cfg = sample();
        let mut m = ModelEntry::new("nvidia", "nvidia/model");
        m.anthropic = Some(AnthropicRouting {
            enabled: true,
            reasoning_enabled: true,
            thinking_mode: Some("thinking_blocks".into()),
            reasoning_model: Some("reasoner".into()),
            completion_model: None,
        });
        cfg.models.insert("main".into(), m);
        cfg.models.insert(
            "reasoner".into(),
            ModelEntry::new("nvidia", "nvidia/reasoner"),
        );
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn anthropic_routing_unknown_reasoning_model_rejected() {
        let mut cfg = sample();
        let mut m = ModelEntry::new("nvidia", "nvidia/model");
        m.anthropic = Some(AnthropicRouting {
            enabled: true,
            reasoning_enabled: true,
            thinking_mode: None,
            reasoning_model: Some("does-not-exist".into()),
            completion_model: None,
        });
        cfg.models.insert("main".into(), m);
        let err = cfg.validate().unwrap_err();
        assert!(
            err.to_string()
                .contains("does not match any configured model")
        );
    }

    #[test]
    fn anthropic_routing_disabled_reasoning_model_rejected() {
        let mut cfg = sample();
        let mut reasoner = ModelEntry::new("nvidia", "nvidia/reasoner");
        reasoner.enabled = false;
        cfg.models.insert("reasoner".into(), reasoner);
        let mut m = ModelEntry::new("nvidia", "nvidia/model");
        m.anthropic = Some(AnthropicRouting {
            enabled: true,
            reasoning_enabled: true,
            thinking_mode: None,
            reasoning_model: Some("reasoner".into()),
            completion_model: None,
        });
        cfg.models.insert("main".into(), m);
        let err = cfg.validate().unwrap_err();
        assert!(err.to_string().contains("is disabled"));
    }

    #[test]
    fn anthropic_routing_serializes_omitting_none() {
        let mut m = ModelEntry::new("nvidia", "nvidia/model");
        m.anthropic = Some(AnthropicRouting {
            enabled: true,
            reasoning_enabled: false,
            thinking_mode: Some("text_fallback".into()),
            reasoning_model: None,
            completion_model: None,
        });
        let json = serde_json::to_value(&m).unwrap();
        // None fields are omitted.
        assert!(json["anthropic"]["reasoning_model"].is_null());
        assert_eq!(json["anthropic"]["thinking_mode"], "text_fallback");
    }
}
