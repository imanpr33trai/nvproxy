//! OpenAI Chat Completions response → Gemini `GenerateContentResponse` conversion.
//!
//! Pure, testable translation. No HTTP, no network, no global state.

use serde_json::{Value, json};

use crate::errors::Error;

/// Convert an OpenAI Chat Completions response into a Gemini
/// `GenerateContentResponse`.
///
/// `client_model` is the Gemini-facing model name (e.g. `models/qwen-qwen4`)
/// echoed back to the client. Usage is mapped from the upstream `usage` object
/// when present; reasoning tokens are reported as `thoughtsTokenCount` only
/// when the upstream actually reports them (never fabricated, never
/// double-counted in the total).
pub fn openai_response_to_gemini(response: &Value, client_model: &str) -> Result<Value, Error> {
    let choice = response
        .get("choices")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .ok_or_else(|| Error::MalformedUpstream("response has no choices".into()))?;

    let message = choice.get("message").cloned().unwrap_or_else(|| json!({}));
    let finish_reason = choice
        .get("finish_reason")
        .and_then(|v| v.as_str())
        .unwrap_or("stop");

    // Build the model content parts.
    let mut parts: Vec<Value> = Vec::new();

    // Text content (string or content-parts array).
    if let Some(text) = message.get("content").and_then(|v| v.as_str()) {
        if !text.is_empty() {
            parts.push(json!({ "text": text }));
        }
    } else if let Some(arr) = message.get("content").and_then(|v| v.as_array()) {
        for part in arr {
            if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
                parts.push(json!({ "text": t }));
            }
        }
    }

    // Tool calls → functionCall parts.
    if let Some(tool_calls) = message.get("tool_calls").and_then(|v| v.as_array()) {
        for tc in tool_calls {
            parts.push(tool_call_to_function_call(tc)?);
        }
    }

    // Gemini requires at least one part; emit an empty text part if none.
    if parts.is_empty() {
        parts.push(json!({ "text": "" }));
    }

    let candidate = json!({
        "content": {
            "role": "model",
            "parts": parts,
        },
        "finishReason": map_finish_reason(finish_reason),
        "index": 0,
    });

    let mut out = json!({
        "candidates": [candidate],
        "modelVersion": client_model,
    });

    // Usage metadata.
    if let Some(usage) = build_usage(response) {
        out["usageMetadata"] = usage;
    }

    Ok(out)
}

/// Convert one OpenAI `tool_calls` entry to a Gemini `functionCall` part.
fn tool_call_to_function_call(tc: &Value) -> Result<Value, Error> {
    let function = tc
        .get("function")
        .ok_or_else(|| Error::MalformedUpstream("tool_call missing function".into()))?;
    let name = function
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| Error::MalformedUpstream("tool_call missing function name".into()))?;

    // Parse the arguments JSON into an object. Never emit malformed partial
    // JSON as a completed function call.
    let args_str = function
        .get("arguments")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let args: Value = if args_str.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(args_str).map_err(|_| {
            Error::MalformedUpstream("tool_call arguments are not valid JSON".into())
        })?
    };

    let mut fc = json!({ "name": name, "args": args });
    if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
        fc["id"] = json!(id);
    }
    Ok(json!({ "functionCall": fc }))
}

/// Map an OpenAI finish reason to a Gemini finish reason.
///
/// | OpenAI            | Gemini        |
/// |-------------------|---------------|
/// | `stop`            | `STOP`        |
/// | `length`          | `MAX_TOKENS`  |
/// | `tool_calls`      | `STOP`        |
/// | `content_filter`  | `SAFETY`      |
/// | unknown           | `OTHER`       |
///
/// A function call is a natural completion (`STOP`), not an error; Gemini does
/// not have a distinct "tool call" finish reason.
pub fn map_finish_reason(finish_reason: &str) -> &'static str {
    match finish_reason {
        "stop" => "STOP",
        "length" => "MAX_TOKENS",
        "tool_calls" => "STOP",
        "content_filter" => "SAFETY",
        _ => "OTHER",
    }
}

/// Build Gemini `usageMetadata` from an OpenAI `usage` object, if present.
///
/// Reasoning tokens map to `thoughtsTokenCount` only when reported; they are
/// NOT added to `candidatesTokenCount` (the upstream already includes them in
/// `completion_tokens`). Cached input maps to `cachedContentTokenCount`.
fn build_usage(response: &Value) -> Option<Value> {
    let usage = response.get("usage")?;
    if !usage.is_object() {
        return None;
    }
    let prompt = usage
        .get("prompt_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let completion = usage
        .get("completion_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    let mut out = json!({
        "promptTokenCount": prompt,
        "candidatesTokenCount": completion,
        "totalTokenCount": prompt + completion,
    });

    // Thoughts (reasoning) tokens, only when actually reported.
    if let Some(reasoning) = usage
        .get("completion_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(|v| v.as_u64())
    {
        if reasoning > 0 {
            out["thoughtsTokenCount"] = json!(reasoning);
        }
    }

    // Cached input tokens, only when actually reported.
    if let Some(cached) = usage
        .get("prompt_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(|v| v.as_u64())
    {
        if cached > 0 {
            out["cachedContentTokenCount"] = json!(cached);
        }
    }

    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn text_response_converted() {
        let resp = json!({
            "choices": [{ "message": { "role": "assistant", "content": "Hello" }, "finish_reason": "stop" }],
            "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
        });
        let out = openai_response_to_gemini(&resp, "models/test").unwrap();
        assert_eq!(out["candidates"][0]["content"]["role"], "model");
        assert_eq!(out["candidates"][0]["content"]["parts"][0]["text"], "Hello");
        assert_eq!(out["candidates"][0]["finishReason"], "STOP");
        assert_eq!(out["usageMetadata"]["promptTokenCount"], 10);
        assert_eq!(out["usageMetadata"]["candidatesTokenCount"], 5);
        assert_eq!(out["usageMetadata"]["totalTokenCount"], 15);
        assert_eq!(out["modelVersion"], "models/test");
    }

    #[test]
    fn tool_call_response_converted() {
        let resp = json!({
            "choices": [{
                "message": { "role": "assistant", "content": null, "tool_calls": [
                    { "id": "call_1", "type": "function", "function": { "name": "read_file", "arguments": "{\"path\":\"x\"}" } }
                ] },
                "finish_reason": "tool_calls"
            }]
        });
        let out = openai_response_to_gemini(&resp, "models/test").unwrap();
        let fc = &out["candidates"][0]["content"]["parts"][0]["functionCall"];
        assert_eq!(fc["name"], "read_file");
        assert_eq!(fc["id"], "call_1");
        assert_eq!(fc["args"]["path"], "x");
        assert_eq!(out["candidates"][0]["finishReason"], "STOP");
    }

    #[test]
    fn multiple_tool_calls_converted() {
        let resp = json!({
            "choices": [{
                "message": { "role": "assistant", "content": null, "tool_calls": [
                    { "id": "c1", "function": { "name": "a", "arguments": "{}" } },
                    { "id": "c2", "function": { "name": "b", "arguments": "{\"x\":1}" } }
                ] },
                "finish_reason": "tool_calls"
            }]
        });
        let out = openai_response_to_gemini(&resp, "m").unwrap();
        let parts = out["candidates"][0]["content"]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["functionCall"]["name"], "a");
        assert_eq!(parts[1]["functionCall"]["name"], "b");
    }

    #[test]
    fn malformed_tool_args_rejected() {
        let resp = json!({
            "choices": [{
                "message": { "role": "assistant", "tool_calls": [
                    { "id": "c1", "function": { "name": "a", "arguments": "{not json" } }
                ] },
                "finish_reason": "tool_calls"
            }]
        });
        assert!(openai_response_to_gemini(&resp, "m").is_err());
    }

    #[test]
    fn finish_reason_mapping() {
        assert_eq!(map_finish_reason("stop"), "STOP");
        assert_eq!(map_finish_reason("length"), "MAX_TOKENS");
        assert_eq!(map_finish_reason("tool_calls"), "STOP");
        assert_eq!(map_finish_reason("content_filter"), "SAFETY");
        assert_eq!(map_finish_reason("weird"), "OTHER");
    }

    #[test]
    fn reasoning_usage_not_double_counted() {
        let resp = json!({
            "choices": [{ "message": { "content": "x" }, "finish_reason": "stop" }],
            "usage": {
                "prompt_tokens": 10,
                "completion_tokens": 20,
                "completion_tokens_details": { "reasoning_tokens": 8 }
            }
        });
        let out = openai_response_to_gemini(&resp, "m").unwrap();
        let usage = &out["usageMetadata"];
        assert_eq!(usage["thoughtsTokenCount"], 8);
        // total is prompt+completion, NOT completion+reasoning again.
        assert_eq!(usage["totalTokenCount"], 30);
        assert_eq!(usage["candidatesTokenCount"], 20);
    }

    #[test]
    fn cached_tokens_reported() {
        let resp = json!({
            "choices": [{ "message": { "content": "x" }, "finish_reason": "stop" }],
            "usage": { "prompt_tokens": 100, "completion_tokens": 5, "prompt_tokens_details": { "cached_tokens": 40 } }
        });
        let out = openai_response_to_gemini(&resp, "m").unwrap();
        assert_eq!(out["usageMetadata"]["cachedContentTokenCount"], 40);
    }

    #[test]
    fn empty_content_gets_empty_text_part() {
        let resp = json!({
            "choices": [{ "message": { "role": "assistant", "content": "" }, "finish_reason": "stop" }]
        });
        let out = openai_response_to_gemini(&resp, "m").unwrap();
        assert_eq!(out["candidates"][0]["content"]["parts"][0]["text"], "");
    }

    #[test]
    fn no_choices_is_error() {
        let resp = json!({ "usage": {} });
        assert!(openai_response_to_gemini(&resp, "m").is_err());
    }
}
