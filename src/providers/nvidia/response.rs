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

#[cfg(test)]
mod tests {
    use super::*;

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
