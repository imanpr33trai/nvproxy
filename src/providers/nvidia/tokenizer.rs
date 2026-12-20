//! Token estimation for Anthropic `count_tokens` requests.
//!
//! # Why an estimate, not an exact count
//!
//! The configured NVIDIA endpoint (`integrate.api.nvidia.com/v1`) exposes an
//! OpenAI-compatible API (chat completions, models, embeddings) but **no
//! documented preflight token-count or tokenizer endpoint**. NVIDIA models use
//! model-specific tokenizers (e.g. BPE) whose vocabulary files are not served
//! by the API, so an exact count would require shipping each model's tokenizer
//! assets — contrary to nvproxy's low-memory, dependency-light goal.
//!
//! This module therefore provides a **clearly-labeled approximation**:
//!
//! - Text is estimated with a character/word heuristic calibrated to be a
//!   conservative upper bound for typical BPE tokenizers (~4 chars/token, with
//!   a word-boundary term). It is never presented as exact.
//! - Structured overhead (message framing, tool schemas, image placeholders)
//!   is added as a fixed per-item estimate.
//! - Multimodal content that cannot be represented as text is flagged so the
//!   caller can report the limitation instead of pretending to count it.
//!
//! The result is returned with an `x-nvproxy-token-count-mode: estimated`
//! header by the route, so clients can distinguish it from an exact count.
//!
//! # Accuracy
//!
//! The estimate is intended for context-budget sanity checks (e.g. Claude
//! Code's approximate usage display), not billing. Exact counting requires the
//! model's tokenizer or a provider endpoint, neither of which is available here.

use serde_json::Value;

/// Fixed per-message framing overhead (role, separators) in tokens.
const MESSAGE_OVERHEAD: u32 = 4;
/// Fixed overhead for a tool definition schema, in tokens (approximate).
const TOOL_OVERHEAD: u32 = 20;
/// Fixed overhead for an image content block, in tokens (placeholder).
const IMAGE_BLOCK_OVERHEAD: u32 = 256;
/// Fixed overhead for a tool_result block, in tokens.
const TOOL_RESULT_OVERHEAD: u32 = 8;

/// The mode of a token count result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CountMode {
    /// A clearly-labeled approximation (no exact tokenizer available).
    Estimated,
}

impl CountMode {
    /// The header value reported for this mode.
    pub fn as_str(&self) -> &'static str {
        match self {
            CountMode::Estimated => "estimated",
        }
    }
}

/// The result of estimating the input token count of an Anthropic request.
#[derive(Debug, Clone)]
pub struct TokenEstimate {
    /// The estimated input token count.
    pub input_tokens: u32,
    /// The mode (always [`CountMode::Estimated`] here).
    pub mode: CountMode,
    /// Whether the request contained content that cannot be counted accurately
    /// (e.g. images, documents). When true, the count is a lower bound for
    /// those parts and the limitation should be surfaced.
    pub has_uncountable_content: bool,
}

/// Estimate the input token count of an Anthropic Messages request body.
///
/// Walks `system`, `messages`, and `tools`, summing a text heuristic plus
/// structured overhead. Never performs network I/O.
pub fn estimate_anthropic_request_tokens(body: &Value) -> TokenEstimate {
    let mut total: u64 = 0;
    let mut has_uncountable = false;

    // System prompt (string or array of blocks).
    if let Some(system) = body.get("system") {
        total += estimate_content_value(system, &mut has_uncountable) as u64;
    }

    // Messages.
    if let Some(messages) = body.get("messages").and_then(|v| v.as_array()) {
        for msg in messages {
            total += MESSAGE_OVERHEAD as u64;
            if let Some(role) = msg.get("role").and_then(|v| v.as_str()) {
                // Role names are short; count them conservatively.
                total += estimate_text_tokens(role) as u64;
            }
            if let Some(content) = msg.get("content") {
                total += estimate_content_value(content, &mut has_uncountable) as u64;
            }
        }
    }

    // Tool definitions (schemas). Each tool contributes its name/description
    // text plus a fixed schema overhead.
    if let Some(tools) = body.get("tools").and_then(|v| v.as_array()) {
        for tool in tools {
            total += TOOL_OVERHEAD as u64;
            if let Some(name) = tool.get("name").and_then(|v| v.as_str()) {
                total += estimate_text_tokens(name) as u64;
            }
            if let Some(desc) = tool.get("description").and_then(|v| v.as_str()) {
                total += estimate_text_tokens(desc) as u64;
            }
            // The input_schema is JSON; estimate from its serialized length.
            if let Some(schema) = tool.get("input_schema") {
                if let Ok(s) = serde_json::to_string(schema) {
                    total += estimate_text_tokens(&s) as u64;
                }
            }
        }
    }

    TokenEstimate {
        input_tokens: total as u32,
        mode: CountMode::Estimated,
        has_uncountable_content: has_uncountable,
    }
}

/// Estimate the token count of an arbitrary content value (string or block
/// array), accumulating uncountable-content flags.
fn estimate_content_value(value: &Value, has_uncountable: &mut bool) -> u32 {
    match value {
        Value::String(s) => estimate_text_tokens(s),
        Value::Array(blocks) => {
            let mut sum = 0;
            for block in blocks {
                sum += estimate_block(block, has_uncountable);
            }
            sum
        }
        other => {
            // Other shapes (objects) are serialized and estimated.
            if let Ok(s) = serde_json::to_string(other) {
                estimate_text_tokens(&s)
            } else {
                0
            }
        }
    }
}

/// Estimate a single content block.
fn estimate_block(block: &Value, has_uncountable: &mut bool) -> u32 {
    let block_type = block.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match block_type {
        "text" => block
            .get("text")
            .and_then(|v| v.as_str())
            .map(estimate_text_tokens)
            .unwrap_or(0),
        "image" => {
            // Images cannot be tokenized without the model's vision tokenizer;
            // flag and add a placeholder overhead.
            *has_uncountable = true;
            IMAGE_BLOCK_OVERHEAD
        }
        "tool_use" => {
            // tool_use carries a name + JSON input.
            let mut sum = 8;
            if let Some(name) = block.get("name").and_then(|v| v.as_str()) {
                sum += estimate_text_tokens(name);
            }
            if let Some(input) = block.get("input") {
                if let Ok(s) = serde_json::to_string(input) {
                    sum += estimate_text_tokens(&s);
                }
            }
            sum
        }
        "tool_result" => {
            *has_uncountable = true; // tool results may carry images/documents
            let mut sum = TOOL_RESULT_OVERHEAD;
            if let Some(content) = block.get("content") {
                sum += estimate_content_value(content, has_uncountable);
            }
            sum
        }
        "thinking" | "redacted_thinking" => block
            .get("thinking")
            .and_then(|v| v.as_str())
            .map(estimate_text_tokens)
            .unwrap_or(0),
        _ => {
            // Unknown block: estimate from its serialized form.
            *has_uncountable = true;
            if let Ok(s) = serde_json::to_string(block) {
                estimate_text_tokens(&s)
            } else {
                0
            }
        }
    }
}

/// Estimate the token count of a text string.
///
/// Heuristic: ~4 characters per token plus a small per-word term, rounded up.
/// This is a conservative approximation for BPE-style tokenizers, not exact.
fn estimate_text_tokens(text: &str) -> u32 {
    if text.is_empty() {
        return 0;
    }
    let chars = text.chars().count() as u64;
    let words = text.split_whitespace().count() as u64;
    // Base: 4 chars/token. Plus a per-word term to account for tokens that
    // don't split cleanly on whitespace. Round up.
    let tokens = (chars.div_ceil(4)) + (words / 4);
    tokens.max(1) as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn empty_request_is_small() {
        let body = json!({ "model": "x", "messages": [] });
        let est = estimate_anthropic_request_tokens(&body);
        assert_eq!(est.mode, CountMode::Estimated);
        assert!(!est.has_uncountable_content);
        // Only the model is not counted; messages empty => ~0.
        assert!(est.input_tokens < 10);
    }

    #[test]
    fn simple_user_message_counts_text() {
        let body = json!({
            "model": "x",
            "messages": [
                { "role": "user", "content": "Explain Rust ownership in two sentences." }
            ]
        });
        let est = estimate_anthropic_request_tokens(&body);
        // 44 chars / 4 = 11, + words/4 (~2) => ~13, plus message overhead 4.
        assert!(est.input_tokens >= 10);
        assert!(est.input_tokens <= 40);
        assert!(!est.has_uncountable_content);
    }

    #[test]
    fn system_prompt_is_counted() {
        let with = estimate_anthropic_request_tokens(&json!({
            "system": "You are a coding assistant.",
            "messages": [{ "role": "user", "content": "hi" }]
        }));
        let without = estimate_anthropic_request_tokens(&json!({
            "messages": [{ "role": "user", "content": "hi" }]
        }));
        assert!(with.input_tokens > without.input_tokens);
    }

    #[test]
    fn multiple_messages_accumulate() {
        let one = estimate_anthropic_request_tokens(&json!({
            "messages": [{ "role": "user", "content": "hello there" }]
        }));
        let two = estimate_anthropic_request_tokens(&json!({
            "messages": [
                { "role": "user", "content": "hello there" },
                { "role": "assistant", "content": "hi" },
                { "role": "user", "content": "how are you" }
            ]
        }));
        assert!(two.input_tokens > one.input_tokens);
    }

    #[test]
    fn tools_add_overhead() {
        let without = estimate_anthropic_request_tokens(&json!({
            "messages": [{ "role": "user", "content": "hi" }]
        }));
        let with = estimate_anthropic_request_tokens(&json!({
            "messages": [{ "role": "user", "content": "hi" }],
            "tools": [
                { "name": "Read", "description": "Read a file",
                  "input_schema": { "type": "object", "properties": { "path": { "type": "string" } } } }
            ]
        }));
        assert!(with.input_tokens > without.input_tokens);
    }

    #[test]
    fn image_content_is_flagged_uncountable() {
        let body = json!({
            "messages": [
                { "role": "user", "content": [
                    { "type": "text", "text": "what is this" },
                    { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "abc" } }
                ] }
            ]
        });
        let est = estimate_anthropic_request_tokens(&body);
        assert!(est.has_uncountable_content);
    }

    #[test]
    fn tool_result_is_counted() {
        let body = json!({
            "messages": [
                { "role": "user", "content": [
                    { "type": "tool_result", "tool_use_id": "t1", "content": "file contents here" }
                ] }
            ]
        });
        let est = estimate_anthropic_request_tokens(&body);
        assert!(est.input_tokens > 0);
    }

    #[test]
    fn text_heuristic_grows_with_length() {
        let short = estimate_text_tokens("hi");
        let long = estimate_text_tokens("hi ".repeat(100).as_str());
        assert!(long > short);
    }
}
