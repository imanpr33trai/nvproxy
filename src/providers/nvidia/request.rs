//! Request normalization: model resolution and field-preserving conversion
//! into an NVIDIA Chat Completions request.

use serde_json::{Map, Value};

use crate::config::Config;
use crate::errors::Error;

/// The fields we explicitly understand and may transform. Any other field in
/// the incoming request is preserved verbatim.
const KNOWN_FIELDS: &[&str] = &[
    "model",
    "messages",
    "temperature",
    "top_p",
    "max_tokens",
    "max_completion_tokens",
    "stream",
    "stop",
    "frequency_penalty",
    "presence_penalty",
    "seed",
    "logprobs",
    "top_logprobs",
    "response_format",
    "tools",
    "tool_choice",
    "parallel_tool_calls",
    "stream_options",
];

/// Resolve the upstream model id for a requested model name.
///
/// - If the name matches a configured alias, the alias target is used.
/// - Otherwise the name is passed through unchanged, unless strict mapping is
///   enabled (in which case an error is returned) or a default is configured
///   and the name is empty.
pub fn resolve_model(config: &Config, model: &str) -> Result<String, Error> {
    resolve_model_with_allowed(config, model, &[])
}

/// Resolve the upstream model id, additionally accepting a set of pre-validated
/// model ids (e.g. discovered NVIDIA models accepted under strict mode).
///
/// Behaves identically to [`resolve_model`], except that in strict mode an id
/// present in `allowed` is passed through instead of rejected.
pub fn resolve_model_with_allowed(
    config: &Config,
    model: &str,
    allowed: &[String],
) -> Result<String, Error> {
    let model = model.trim();
    if model.is_empty() {
        // Empty model: use the default if configured.
        return config
            .models
            .default_model
            .clone()
            .ok_or_else(|| Error::BadRequest("model is required".into()));
    }
    if let Some(target) = config.models.aliases.get(model) {
        return Ok(target.clone());
    }
    if config.models.strict {
        if allowed.iter().any(|a| a == model) {
            return Ok(model.to_string());
        }
        return Err(Error::UnknownModel(model.to_string()));
    }
    Ok(model.to_string())
}

/// The specification used to build an outbound NVIDIA chat request.
#[derive(Debug, Clone)]
pub struct ChatRequestSpec {
    /// The already-resolved upstream model id.
    pub model: String,
    /// The original incoming request value (preserved for unknown fields).
    pub incoming: Value,
}

/// Build the outbound NVIDIA chat-completions request body from an incoming
/// OpenAI-compatible request, preserving unknown fields.
///
/// The `incoming` value is a `serde_json::Value` (the parsed request body).
/// We mutate only the fields we need to transform (notably `model`) and keep
/// everything else intact.
pub fn build_chat_request(spec: ChatRequestSpec) -> Result<Value, Error> {
    let mut body = match spec.incoming {
        Value::Object(map) => map,
        other => {
            return Err(Error::BadRequest(format!(
                "expected a JSON object request body, got {}",
                value_kind(&other)
            )));
        }
    };

    // Validate `messages` is present and is an array.
    let messages = body.get("messages").cloned();
    match &messages {
        Some(Value::Array(arr)) if arr.is_empty() => {
            return Err(Error::BadRequest("messages must not be empty".into()));
        }
        Some(Value::Array(_)) | Some(Value::Null) => {}
        Some(_) => {
            return Err(Error::BadRequest(
                "messages must be an array of message objects".into(),
            ));
        }
        None => {
            return Err(Error::BadRequest("messages is required".into()));
        }
    }

    // Set the resolved model.
    body.insert("model".to_string(), Value::String(spec.model));

    // Validate incompatible combinations that NVIDIA would reject.
    validate_combinations(&body)?;

    Ok(Value::Object(body))
}

/// Validate request field combinations that are known to be incompatible.
fn validate_combinations(body: &Map<String, Value>) -> Result<(), Error> {
    // `tools` and `tool_choice` interplay: tool_choice "none" with tools is fine;
    // tool_choice requiring a tool while tools is absent is invalid.
    if let Some(tc) = body.get("tool_choice") {
        if body.get("tools").is_none() {
            // tool_choice without tools is invalid unless it's "none"/"auto".
            match tc {
                Value::String(s) if s == "none" || s == "auto" => {}
                _ => {
                    return Err(Error::BadRequest(
                        "tool_choice requires tools to be present".into(),
                    ));
                }
            }
        }
    }

    // response_format json_schema requires json_schema type; we pass through but
    // guard against an obviously malformed response_format.
    if let Some(Value::Object(m)) = body.get("response_format") {
        if let Some(t) = m.get("type").and_then(|v| v.as_str()) {
            if t != "text" && t != "json_object" && t != "json_schema" {
                return Err(Error::BadRequest(format!(
                    "unsupported response_format type '{t}'"
                )));
            }
        }
    }

    // max_tokens and max_completion_tokens are mutually exclusive in practice.
    if body.contains_key("max_tokens") && body.contains_key("max_completion_tokens") {
        return Err(Error::BadRequest(
            "max_tokens and max_completion_tokens are mutually exclusive".into(),
        ));
    }

    Ok(())
}

/// Return a human-readable description of a JSON value's kind (for errors).
fn value_kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

/// List the known fields (for documentation / compatibility matrix).
pub fn known_fields() -> &'static [&'static str] {
    KNOWN_FIELDS
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn cfg_with_aliases() -> Config {
        let mut cfg = Config::default();
        cfg.models.default_model = Some("nvidia/default".into());
        cfg.models
            .aliases
            .insert("fast".into(), "nvidia/fast-model".into());
        cfg
    }

    #[test]
    fn alias_resolution() {
        let cfg = cfg_with_aliases();
        assert_eq!(resolve_model(&cfg, "fast").unwrap(), "nvidia/fast-model");
    }

    #[test]
    fn passthrough_when_no_alias() {
        let cfg = cfg_with_aliases();
        assert_eq!(
            resolve_model(&cfg, "meta/llama-3.1-70b").unwrap(),
            "meta/llama-3.1-70b"
        );
    }

    #[test]
    fn empty_model_uses_default() {
        let cfg = cfg_with_aliases();
        assert_eq!(resolve_model(&cfg, "").unwrap(), "nvidia/default");
    }

    #[test]
    fn strict_mode_rejects_unknown() {
        let mut cfg = cfg_with_aliases();
        cfg.models.strict = true;
        assert!(matches!(
            resolve_model(&cfg, "unknown/model"),
            Err(Error::UnknownModel(_))
        ));
    }

    #[test]
    fn build_request_preserves_unknown_fields() {
        let cfg = cfg_with_aliases();
        let incoming = serde_json::json!({
            "model": "fast",
            "messages": [{"role": "user", "content": "hi"}],
            "temperature": 0.7,
            "some_extension_field": {"nested": true},
        });
        let spec = ChatRequestSpec {
            model: resolve_model(&cfg, "fast").unwrap(),
            incoming,
        };
        let out = build_chat_request(spec).unwrap();
        assert_eq!(out["model"], "nvidia/fast-model");
        assert_eq!(out["temperature"], 0.7);
        assert_eq!(out["some_extension_field"]["nested"], true);
        assert!(out["messages"].is_array());
    }

    #[test]
    fn build_request_rejects_missing_messages() {
        let incoming = serde_json::json!({"model": "fast"});
        let spec = ChatRequestSpec {
            model: "nvidia/fast-model".into(),
            incoming,
        };
        assert!(build_chat_request(spec).is_err());
    }

    #[test]
    fn build_request_rejects_empty_messages() {
        let incoming = serde_json::json!({
            "model": "fast",
            "messages": [],
        });
        let spec = ChatRequestSpec {
            model: "nvidia/fast-model".into(),
            incoming,
        };
        assert!(build_chat_request(spec).is_err());
    }

    #[test]
    fn mutually_exclusive_max_tokens_rejected() {
        let incoming = serde_json::json!({
            "model": "fast",
            "messages": [{"role": "user", "content": "hi"}],
            "max_tokens": 100,
            "max_completion_tokens": 200,
        });
        let spec = ChatRequestSpec {
            model: "nvidia/fast-model".into(),
            incoming,
        };
        assert!(build_chat_request(spec).is_err());
    }

    #[test]
    fn tool_choice_without_tools_rejected() {
        let incoming = serde_json::json!({
            "model": "fast",
            "messages": [{"role": "user", "content": "hi"}],
            "tool_choice": "required",
        });
        let spec = ChatRequestSpec {
            model: "nvidia/fast-model".into(),
            incoming,
        };
        assert!(build_chat_request(spec).is_err());
    }

    #[test]
    fn tool_choice_none_without_tools_ok() {
        let incoming = serde_json::json!({
            "model": "fast",
            "messages": [{"role": "user", "content": "hi"}],
            "tool_choice": "none",
        });
        let spec = ChatRequestSpec {
            model: "nvidia/fast-model".into(),
            incoming,
        };
        assert!(build_chat_request(spec).is_ok());
    }
}
