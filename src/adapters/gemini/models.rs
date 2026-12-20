//! Gemini model-list and get-model serializers over the shared catalogue.
//!
//! Gemini model names use the form `models/{id}`. NVProxy must keep these
//! **reversible** to the configured NVIDIA model id: the listing exposes a
//! Gemini-safe name (slashes replaced), and resolution maps it back. The
//! mapping is maintained by the route's resolver, which prefers exact NVIDIA
//! ids and falls back to the Gemini name transform.
//!
//! No capabilities, context limits, or pricing are invented — only fields
//! grounded in the catalogue / configuration are emitted.

use serde_json::{Value, json};

/// The Gemini-safe model name for an NVIDIA model id: `models/{slug}` where the
/// slug replaces `/` with `-`. This is reversible by the resolver (which maps
/// it back via the configured alias/discovered set).
pub fn gemini_model_name(nvidia_id: &str) -> String {
    format!("models/{}", nvidia_id.replace('/', "-"))
}

/// Extract the NVIDIA model id from a Gemini model name (`models/{slug}` or a
/// bare id). Does not attempt to reverse the slug (that requires the catalogue);
/// it only strips the `models/` prefix.
pub fn strip_models_prefix(name: &str) -> &str {
    name.strip_prefix("models/").unwrap_or(name)
}

/// Build a Gemini model-list response from the discovered/configured models.
///
/// `models` is the ordered set of (gemini_name, nvidia_id, display_name,
/// description) entries. Duplicates by gemini_name are removed by the caller.
pub fn model_list_response(models: Vec<GeminiModelEntry>) -> Value {
    let models: Vec<Value> = models
        .into_iter()
        .map(|m| {
            json!({
                "name": m.name,
                "baseModelId": m.nvidia_id,
                "displayName": m.display_name,
                "description": m.description,
                "supportedGenerationMethods": ["generateContent", "streamGenerateContent", "countTokens"],
            })
        })
        .collect();
    json!({ "models": models })
}

/// A single model entry for the Gemini listing.
#[derive(Debug, Clone)]
pub struct GeminiModelEntry {
    /// The Gemini-facing name (`models/{slug}`).
    pub name: String,
    /// The underlying NVIDIA model id (informational; not secret).
    pub nvidia_id: String,
    /// A human-readable display name.
    pub display_name: String,
    /// A description identifying it as NVIDIA-backed.
    pub description: String,
}

/// Build a single-model Gemini response (GET /v1beta/models/{model}).
pub fn model_response(entry: &GeminiModelEntry) -> Value {
    json!({
        "name": entry.name,
        "baseModelId": entry.nvidia_id,
        "displayName": entry.display_name,
        "description": entry.description,
        "supportedGenerationMethods": ["generateContent", "streamGenerateContent", "countTokens"],
    })
}

/// Derive a display name from an NVIDIA model id (last path segment, title-ish).
pub fn display_name_from_id(nvidia_id: &str) -> String {
    let last = nvidia_id.rsplit('/').next().unwrap_or(nvidia_id);
    // Replace separators with spaces and title-case words.
    last.replace(['-', '_', '.'], " ")
        .split_whitespace()
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(first) => first.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Standard description for NVIDIA-backed models.
pub const NVIDIA_BACKED_DESCRIPTION: &str = "NVIDIA-backed model served through NVProxy";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_model_name_reversible_form() {
        assert_eq!(
            gemini_model_name("qwen/qwen4-35b-a3b"),
            "models/qwen-qwen4-35b-a3b"
        );
        assert_eq!(
            strip_models_prefix("models/qwen-qwen4-35b-a3b"),
            "qwen-qwen4-35b-a3b"
        );
    }

    #[test]
    fn model_list_shape() {
        let out = model_list_response(vec![GeminiModelEntry {
            name: "models/test".into(),
            nvidia_id: "test/model".into(),
            display_name: "Test".into(),
            description: NVIDIA_BACKED_DESCRIPTION.into(),
        }]);
        assert!(out["models"].is_array());
        let m = &out["models"][0];
        assert_eq!(m["name"], "models/test");
        assert_eq!(m["baseModelId"], "test/model");
        assert!(
            m["supportedGenerationMethods"]
                .as_array()
                .unwrap()
                .contains(&json!("generateContent"))
        );
    }

    #[test]
    fn display_name_derivation() {
        assert_eq!(display_name_from_id("qwen/qwen4-35b-a3b"), "Qwen4 35b A3b");
        assert_eq!(display_name_from_id("nvidia/llama-3.1"), "Llama 3 1");
    }
}
