//! OpenAI Chat Completions adapter.
//!
//! This is the primary (P0) protocol. Incoming OpenAI Chat Completions requests
//! are normalized into the internal representation and forwarded to NVIDIA with
//! minimal transformation (preserving unknown fields).

use serde_json::Value;

use super::super::traits::{NormalizedRequest, ProtocolAdapter};
use crate::config::Config;
use crate::errors::Error;
use crate::providers::nvidia::request::{
    ChatRequestSpec, build_chat_request, resolve_model_with_allowed,
};

/// The OpenAI Chat Completions protocol adapter.
pub struct OpenAiChatAdapter {
    config: std::sync::Arc<Config>,
    /// Model ids additionally accepted under strict mode (e.g. discovered
    /// NVIDIA models validated against the catalogue by the route). Empty by
    /// default, preserving the original alias-only strict behavior.
    strict_allowed: std::sync::Arc<Vec<String>>,
}

impl OpenAiChatAdapter {
    pub fn new(config: std::sync::Arc<Config>) -> Self {
        Self {
            config,
            strict_allowed: std::sync::Arc::new(Vec::new()),
        }
    }

    /// Build an adapter that also accepts the given model ids under strict mode.
    pub fn with_strict_allowed(
        config: std::sync::Arc<Config>,
        strict_allowed: Vec<String>,
    ) -> Self {
        Self {
            config,
            strict_allowed: std::sync::Arc::new(strict_allowed),
        }
    }
}

impl ProtocolAdapter for OpenAiChatAdapter {
    fn protocol(&self) -> &'static str {
        "openai"
    }

    fn normalize(&self, body: Value) -> Result<NormalizedRequest, Error> {
        // Determine streaming intent from the request.
        let stream = body
            .get("stream")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        // Extract and resolve the model.
        let model_field = body
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let model = resolve_model_with_allowed(&self.config, &model_field, &self.strict_allowed)?;

        // Build the outbound request, preserving unknown fields.
        let spec = ChatRequestSpec {
            model: model.clone(),
            incoming: body,
        };
        let outbound = build_chat_request(spec)?;

        Ok(NormalizedRequest {
            model,
            stream,
            body: outbound,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn adapter() -> OpenAiChatAdapter {
        let mut cfg = Config::default();
        cfg.models.default_model = Some("nvidia/default".into());
        cfg.models
            .aliases
            .insert("fast".into(), "nvidia/fast-model".into());
        OpenAiChatAdapter::new(std::sync::Arc::new(cfg))
    }

    #[test]
    fn normalizes_basic_request() {
        let a = adapter();
        let body = serde_json::json!({
            "model": "fast",
            "messages": [{"role": "user", "content": "hi"}],
            "temperature": 0.5,
        });
        let out = a.normalize(body).unwrap();
        assert_eq!(out.model, "nvidia/fast-model");
        assert!(!out.stream);
        assert_eq!(out.body["model"], "nvidia/fast-model");
        assert_eq!(out.body["temperature"], 0.5);
    }

    #[test]
    fn detects_streaming() {
        let a = adapter();
        let body = serde_json::json!({
            "model": "fast",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": true,
        });
        let out = a.normalize(body).unwrap();
        assert!(out.stream);
    }

    #[test]
    fn preserves_extension_fields() {
        let a = adapter();
        let body = serde_json::json!({
            "model": "fast",
            "messages": [{"role": "user", "content": "hi"}],
            "custom_field": {"a": 1},
        });
        let out = a.normalize(body).unwrap();
        assert_eq!(out.body["custom_field"]["a"], 1);
    }
}
