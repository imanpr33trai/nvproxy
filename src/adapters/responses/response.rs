//! Chat Completions → Responses response translation (pure, no network).
//!
//! Converts an NVIDIA Chat Completions response into a Responses `response`
//! object. The terminal object must carry a stable `id`, a `status`, the
//! client-visible `model`, and (when upstream reported usage) a complete usage
//! block with integer `input_tokens`/`output_tokens`/`total_tokens` — Codex's
//! parser aborts on a missing id or partial usage.

use serde_json::{Value, json};

use crate::errors::Error;
use crate::providers::nvidia::response::extract_usage;

/// Convert a non-streaming Chat Completions response into a Responses object.
///
/// `client_model` is the client-visible alias (never the internal NVIDIA id).
pub fn chat_response_to_responses(
    value: &Value,
    client_model: &str,
    response_id: &str,
) -> Result<Value, Error> {
    let choice = value
        .get("choices")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first());

    let message = choice.and_then(|c| c.get("message"));
    let finish_reason = choice
        .and_then(|c| c.get("finish_reason"))
        .and_then(|v| v.as_str())
        .unwrap_or("stop");

    let created_at = value
        .get("created")
        .and_then(|v| v.as_i64())
        .unwrap_or_else(chrono_now);

    // Build the output items: an assistant message and any function calls.
    let mut output = Vec::new();

    let text = message
        .and_then(|m| m.get("content"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let refusal = message
        .and_then(|m| m.get("refusal"))
        .and_then(|v| v.as_str());

    // Emit a message item when there is text or a refusal.
    if !text.is_empty() || refusal.is_some() {
        let mut content = Vec::new();
        if !text.is_empty() {
            content.push(json!({ "type": "output_text", "text": text }));
        }
        if let Some(r) = refusal {
            content.push(json!({ "type": "refusal", "refusal": r }));
        }
        output.push(json!({
            "id": format!("msg_{response_id}"),
            "type": "message",
            "role": "assistant",
            "status": "completed",
            "content": content,
        }));
    }

    // Emit function_call items from tool_calls.
    if let Some(tool_calls) = message
        .and_then(|m| m.get("tool_calls"))
        .and_then(|v| v.as_array())
    {
        for (i, tc) in tool_calls.iter().enumerate() {
            let call_id = tc
                .get("id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("call_{response_id}_{i}"));
            let name = tc
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let arguments = tc
                .get("function")
                .and_then(|f| f.get("arguments"))
                .and_then(|v| v.as_str())
                .unwrap_or("{}")
                .to_string();
            output.push(json!({
                "id": format!("fc_{call_id}"),
                "type": "function_call",
                "call_id": call_id,
                "name": name,
                "arguments": arguments,
                "status": "completed",
            }));
        }
    }

    // Status: completed, or incomplete on length, or failed on content_filter.
    let (status, incomplete_details) = match finish_reason {
        "length" => ("incomplete", json!({ "reason": "max_output_tokens" })),
        "content_filter" => ("incomplete", json!({ "reason": "content_filter" })),
        _ => ("completed", Value::Null),
    };

    let mut resp = json!({
        "id": response_id,
        "object": "response",
        "created_at": created_at,
        "status": status,
        "error": null,
        "incomplete_details": incomplete_details,
        "model": client_model,
        "output": output,
    });

    // Usage: include only when the upstream actually reported it, and only as a
    // complete integer block (Codex requires all three fields if usage exists).
    if let Some(usage) = extract_usage(value) {
        let total = usage.input.saturating_add(usage.output);
        let mut usage_obj = json!({
            "input_tokens": usage.input,
            "output_tokens": usage.output,
            "total_tokens": total,
        });
        usage_obj["input_tokens_details"] = json!({ "cached_tokens": usage.cached_input });
        usage_obj["output_tokens_details"] = json!({ "reasoning_tokens": usage.reasoning });
        resp["usage"] = usage_obj;
    }

    Ok(resp)
}

/// Map an OpenAI finish reason to a Responses terminal status.
pub fn map_finish_status(finish_reason: &str) -> (&'static str, Value) {
    match finish_reason {
        "length" => ("incomplete", json!({ "reason": "max_output_tokens" })),
        "content_filter" => ("incomplete", json!({ "reason": "content_filter" })),
        _ => ("completed", Value::Null),
    }
}

/// Current unix seconds (no external chrono dependency).
fn chrono_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn simple_text_response() {
        let resp = json!({
            "id": "chatcmpl-1",
            "created": 1700000000,
            "model": "nvidia/m",
            "choices": [{ "message": { "role": "assistant", "content": "hello" }, "finish_reason": "stop" }],
            "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
        });
        let out = chat_response_to_responses(&resp, "m", "resp_abc").unwrap();
        assert_eq!(out["id"], "resp_abc");
        assert_eq!(out["object"], "response");
        assert_eq!(out["status"], "completed");
        assert_eq!(out["model"], "m");
        assert_eq!(out["created_at"], 1700000000);
        assert_eq!(out["output"][0]["type"], "message");
        assert_eq!(out["output"][0]["content"][0]["text"], "hello");
        assert_eq!(out["usage"]["input_tokens"], 10);
        assert_eq!(out["usage"]["output_tokens"], 5);
        assert_eq!(out["usage"]["total_tokens"], 15);
    }

    #[test]
    fn function_call_response() {
        let resp = json!({
            "created": 1,
            "choices": [{ "message": { "role": "assistant", "content": null, "tool_calls": [
                { "id": "call_x", "type": "function", "function": { "name": "get_weather", "arguments": "{\"city\":\"SF\"}" } }
            ]}, "finish_reason": "tool_calls" }],
            "usage": { "prompt_tokens": 3, "completion_tokens": 7, "total_tokens": 10 }
        });
        let out = chat_response_to_responses(&resp, "m", "resp_1").unwrap();
        let fc = out["output"][0].clone();
        assert_eq!(fc["type"], "function_call");
        assert_eq!(fc["call_id"], "call_x");
        assert_eq!(fc["name"], "get_weather");
        assert_eq!(fc["arguments"], "{\"city\":\"SF\"}");
        assert_eq!(fc["status"], "completed");
    }

    #[test]
    fn length_finish_is_incomplete() {
        let resp = json!({
            "created": 1,
            "choices": [{ "message": { "role": "assistant", "content": "trunc" }, "finish_reason": "length" }]
        });
        let out = chat_response_to_responses(&resp, "m", "r").unwrap();
        assert_eq!(out["status"], "incomplete");
        assert_eq!(out["incomplete_details"]["reason"], "max_output_tokens");
    }

    #[test]
    fn missing_usage_omits_usage() {
        let resp = json!({
            "created": 1,
            "choices": [{ "message": { "role": "assistant", "content": "hi" }, "finish_reason": "stop" }]
        });
        let out = chat_response_to_responses(&resp, "m", "r").unwrap();
        assert!(out.get("usage").is_none());
    }

    #[test]
    fn reasoning_tokens_breakdown() {
        let resp = json!({
            "created": 1,
            "choices": [{ "message": { "role": "assistant", "content": "hi" }, "finish_reason": "stop" }],
            "usage": {
                "prompt_tokens": 10, "completion_tokens": 20, "total_tokens": 30,
                "prompt_tokens_details": { "cached_tokens": 4 },
                "completion_tokens_details": { "reasoning_tokens": 12 }
            }
        });
        let out = chat_response_to_responses(&resp, "m", "r").unwrap();
        assert_eq!(out["usage"]["input_tokens_details"]["cached_tokens"], 4);
        assert_eq!(
            out["usage"]["output_tokens_details"]["reasoning_tokens"],
            12
        );
    }

    #[test]
    fn multiple_tool_calls() {
        let resp = json!({
            "created": 1,
            "choices": [{ "message": { "role": "assistant", "content": null, "tool_calls": [
                { "id": "a", "type": "function", "function": { "name": "f1", "arguments": "{}" } },
                { "id": "b", "type": "function", "function": { "name": "f2", "arguments": "{}" } }
            ]}, "finish_reason": "tool_calls" }]
        });
        let out = chat_response_to_responses(&resp, "m", "r").unwrap();
        assert_eq!(out["output"].as_array().unwrap().len(), 2);
        assert_eq!(out["output"][0]["call_id"], "a");
        assert_eq!(out["output"][1]["call_id"], "b");
    }

    #[test]
    fn refusal_response() {
        let resp = json!({
            "created": 1,
            "choices": [{ "message": { "role": "assistant", "content": null, "refusal": "no" }, "finish_reason": "stop" }]
        });
        let out = chat_response_to_responses(&resp, "m", "r").unwrap();
        assert_eq!(out["output"][0]["content"][0]["type"], "refusal");
    }

    #[test]
    fn map_finish_status_variants() {
        assert_eq!(map_finish_status("stop").0, "completed");
        assert_eq!(map_finish_status("length").0, "incomplete");
        assert_eq!(map_finish_status("tool_calls").0, "completed");
        assert_eq!(map_finish_status("content_filter").0, "incomplete");
    }
}
