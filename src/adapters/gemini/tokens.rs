//! Gemini `countTokens` support.
//!
//! Google's real Gemini API supports `POST /v1beta/models/{model}:countTokens`,
//! but NVProxy forwards to NVIDIA models, not Gemini models. NVProxy does **not**
//! call Google's countTokens endpoint (that would count a Gemini tokenizer, not
//! the NVIDIA model's). Instead it reuses the existing NVProxy token estimator
//! and returns the Gemini-compatible response shape, clearly marked as an
//! estimate via the `x-nvproxy-token-count-mode: estimated` header.
//!
//! The estimator processes `contents`, `systemInstruction`, text parts, and
//! function declarations. Multimodal inputs (images, audio, video, files) are
//! approximated and flagged.

use serde_json::{Value, json};

use crate::errors::Error;

/// Estimate the total token count of a Gemini `countTokens` request.
///
/// Returns `(total_tokens, has_uncountable_content)`. The total is a
/// clearly-labeled estimate, never an exact count.
pub fn estimate_gemini_tokens(body: &Value) -> (u32, bool) {
    let mut total: u64 = 0;
    let mut has_uncountable = false;

    // System instruction.
    if let Some(system) = body.get("systemInstruction") {
        total += estimate_system(system);
    }

    // Contents.
    if let Some(contents) = body.get("contents").and_then(|v| v.as_array()) {
        for content in contents {
            total += 4; // per-message framing overhead
            if let Some(parts) = content.get("parts").and_then(|v| v.as_array()) {
                for part in parts {
                    let (n, unc) = estimate_part(part);
                    total += n as u64;
                    if unc {
                        has_uncountable = true;
                    }
                }
            }
        }
    }

    // Function declarations.
    if let Some(tools) = body.get("tools").and_then(|v| v.as_array()) {
        for tool in tools {
            if let Some(decls) = tool.get("functionDeclarations").and_then(|v| v.as_array()) {
                for decl in decls {
                    total += 20; // schema overhead
                    if let Some(name) = decl.get("name").and_then(|v| v.as_str()) {
                        total += estimate_text(name) as u64;
                    }
                    if let Some(desc) = decl.get("description").and_then(|v| v.as_str()) {
                        total += estimate_text(desc) as u64;
                    }
                    if let Some(params) =
                        decl.get("parameters").or(decl.get("parametersJsonSchema"))
                    {
                        if let Ok(s) = serde_json::to_string(params) {
                            total += estimate_text(&s) as u64;
                        }
                    }
                }
            }
        }
    }

    (total as u32, has_uncountable)
}

fn estimate_system(system: &Value) -> u64 {
    if let Some(s) = system.as_str() {
        return estimate_text(s) as u64;
    }
    let mut total = 0;
    if let Some(parts) = system.get("parts").and_then(|v| v.as_array()) {
        for part in parts {
            if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
                total += estimate_text(t) as u64;
            }
        }
    }
    total
}

/// Estimate one Gemini part. Returns (tokens, has_uncountable).
fn estimate_part(part: &Value) -> (u32, bool) {
    if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
        return (estimate_text(t), false);
    }
    if part.get("inlineData").is_some() || part.get("fileData").is_some() {
        // Media cannot be tokenized without the model's vision tokenizer.
        return (256, true);
    }
    if let Some(fc) = part.get("functionCall") {
        let mut n = 8;
        if let Some(name) = fc.get("name").and_then(|v| v.as_str()) {
            n += estimate_text(name);
        }
        if let Some(args) = fc.get("args") {
            if let Ok(s) = serde_json::to_string(args) {
                n += estimate_text(&s);
            }
        }
        return (n, false);
    }
    if let Some(fr) = part.get("functionResponse") {
        let mut n = 8;
        if let Some(resp) = fr.get("response") {
            if let Ok(s) = serde_json::to_string(resp) {
                n += estimate_text(&s);
            }
        }
        return (n, false);
    }
    (0, true)
}

/// Estimate the token count of a text string (shared heuristic with the
/// Anthropic estimator: ~4 chars/token plus a per-word term).
fn estimate_text(text: &str) -> u32 {
    if text.is_empty() {
        return 0;
    }
    let chars = text.chars().count() as u64;
    let words = text.split_whitespace().count() as u64;
    let tokens = chars.div_ceil(4) + words / 4;
    tokens.max(1) as u32
}

/// Build the Gemini `countTokens` response body.
pub fn count_tokens_response(total_tokens: u32) -> Value {
    json!({ "totalTokens": total_tokens })
}

/// Convenience: estimate and build the response, returning the estimate flag.
pub fn count_tokens(body: &Value) -> Result<(Value, bool), Error> {
    let (total, has_uncountable) = estimate_gemini_tokens(body);
    Ok((count_tokens_response(total), has_uncountable))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn simple_text_counts() {
        let body = json!({
            "contents": [ { "role": "user", "parts": [ { "text": "Explain Rust ownership." } ] } ]
        });
        let (total, unc) = estimate_gemini_tokens(&body);
        assert!(total > 0);
        assert!(!unc);
    }

    #[test]
    fn system_instruction_counted() {
        let with = estimate_gemini_tokens(&json!({
            "systemInstruction": "You are helpful.",
            "contents": [ { "parts": [ { "text": "hi" } ] } ]
        }))
        .0;
        let without = estimate_gemini_tokens(&json!({
            "contents": [ { "parts": [ { "text": "hi" } ] } ]
        }))
        .0;
        assert!(with > without);
    }

    #[test]
    fn function_declarations_counted() {
        let with = estimate_gemini_tokens(&json!({
            "contents": [ { "parts": [ { "text": "hi" } ] } ],
            "tools": [ { "functionDeclarations": [ { "name": "read", "description": "Read a file", "parameters": { "type": "OBJECT" } } ] } ]
        })).0;
        let without = estimate_gemini_tokens(&json!({
            "contents": [ { "parts": [ { "text": "hi" } ] } ]
        }))
        .0;
        assert!(with > without);
    }

    #[test]
    fn image_flagged_uncountable() {
        let body = json!({
            "contents": [ { "parts": [ { "inlineData": { "mimeType": "image/png", "data": "x" } } ] } ]
        });
        let (_, unc) = estimate_gemini_tokens(&body);
        assert!(unc);
    }

    #[test]
    fn response_shape() {
        let body = json!({ "contents": [ { "parts": [ { "text": "hi" } ] } ] });
        let (resp, _) = count_tokens(&body).unwrap();
        assert!(resp["totalTokens"].as_u64().unwrap() > 0);
    }
}
