//! Response parsing for NVIDIA chat completions.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::errors::Error;

/// A parsed (minimal) chat completion response. We keep the raw JSON around
/// for pass-through while exposing the fields we need for metrics/logging.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ChatCompletion {
    pub id: Option<String>,
    pub model: Option<String>,
    pub choices: Vec<Choice>,
    pub usage: Option<Usage>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Choice {
    pub index: Option<u32>,
    pub message: Option<Message>,
    pub finish_reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Message {
    pub role: Option<String>,
    pub content: Option<Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Usage {
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
}

/// Parse a non-streaming upstream response into a [`ChatCompletion`].
/// The raw value is returned alongside for pass-through fidelity.
pub fn parse_chat_response(value: Value) -> Result<(ChatCompletion, Value), Error> {
    let completion: ChatCompletion = serde_json::from_value(value.clone())
        .map_err(|e| Error::MalformedUpstream(e.to_string()))?;
    Ok((completion, value))
}

/// Extracted token usage from an upstream response or stream chunk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenUsage {
    /// Prompt/input tokens.
    pub input: u64,
    /// Completion/output tokens.
    pub output: u64,
    /// Reasoning tokens (a breakdown of output when reported separately).
    pub reasoning: u64,
    /// Cached input tokens (prompt cache reads).
    pub cached_input: u64,
}

impl TokenUsage {
    /// Whether any usage field was present (a usage object existed).
    pub fn is_some(&self) -> bool {
        self.input > 0 || self.output > 0 || self.reasoning > 0 || self.cached_input > 0
    }
}

/// Extract token usage from a non-streaming OpenAI-compatible response.
///
/// Reads the top-level `usage` object. Returns `None` when no usage is present
/// (so callers can distinguish "no usage reported" from "zero usage").
///
/// Reasoning tokens are read from `completion_tokens_details.reasoning_tokens`
/// when present; they are a breakdown of `completion_tokens`, not additional.
pub fn extract_usage(value: &Value) -> Option<TokenUsage> {
    let usage = value.get("usage")?;
    if !usage.is_object() {
        return None;
    }
    let input = usage
        .get("prompt_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let output = usage
        .get("completion_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cached_input = usage
        .get("prompt_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let reasoning = usage
        .get("completion_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    Some(TokenUsage {
        input,
        output,
        reasoning,
        cached_input,
    })
}

/// Extract token usage from a streaming SSE chunk's `usage` field.
///
/// Streaming usage typically arrives in a final chunk with empty `choices`
/// (when `stream_options.include_usage` is set). This reads the same `usage`
/// shape as [`extract_usage`]. Returns `None` when the chunk carries no usage.
pub fn extract_stream_usage(chunk: &Value) -> Option<TokenUsage> {
    extract_usage(chunk)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn extract_usage_non_streaming() {
        let v = json!({
            "usage": {
                "prompt_tokens": 30,
                "completion_tokens": 12,
                "total_tokens": 42,
                "prompt_tokens_details": { "cached_tokens": 8 },
                "completion_tokens_details": { "reasoning_tokens": 5 }
            }
        });
        let u = extract_usage(&v).unwrap();
        assert_eq!(u.input, 30);
        assert_eq!(u.output, 12);
        assert_eq!(u.cached_input, 8);
        assert_eq!(u.reasoning, 5);
        assert!(u.is_some());
    }

    #[test]
    fn extract_usage_missing_returns_none() {
        let v = json!({ "choices": [] });
        assert!(extract_usage(&v).is_none());
    }

    #[test]
    fn extract_usage_zero_usage_object() {
        let v = json!({ "usage": { "prompt_tokens": 0, "completion_tokens": 0 } });
        let u = extract_usage(&v).unwrap();
        assert!(!u.is_some()); // all zero => not "some"
    }

    #[test]
    fn extract_stream_usage_final_chunk() {
        // A usage-only chunk with empty choices.
        let v = json!({
            "choices": [],
            "usage": { "prompt_tokens": 10, "completion_tokens": 20 }
        });
        let u = extract_stream_usage(&v).unwrap();
        assert_eq!(u.input, 10);
        assert_eq!(u.output, 20);
    }

    #[test]
    fn parses_minimal_completion() {
        let v = serde_json::json!({
            "id": "chatcmpl-1",
            "model": "nvidia/fast-model",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "hello"},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
        });
        let (c, raw) = parse_chat_response(v).unwrap();
        assert_eq!(c.id.as_deref(), Some("chatcmpl-1"));
        assert_eq!(c.choices.len(), 1);
        assert_eq!(c.choices[0].finish_reason.as_deref(), Some("stop"));
        assert_eq!(c.usage.as_ref().unwrap().total_tokens, Some(15));
        assert!(raw.is_object());
    }

    #[test]
    fn rejects_malformed() {
        let v = serde_json::json!({"not": "a completion"});
        assert!(parse_chat_response(v).is_err());
    }
}
