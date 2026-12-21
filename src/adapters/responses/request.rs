//! Responses → Chat Completions request translation (pure, no network).
//!
//! Converts a parsed [`ResponsesRequest`] into an NVIDIA Chat Completions body.
//! The conversion is deterministic and side-effect-free so it is fully
//! unit-testable. Tool-call correlation is preserved via `call_id` /
//! `tool_call_id`; reasoning items are dropped (never fabricated).

use serde_json::{Value, json};

use super::types::{ContentPart, InputItem, ResponsesRequest};
use crate::errors::Error;

/// Convert a Responses request into a Chat Completions request body.
///
/// `upstream_model` is the resolved NVIDIA model id (after alias/discovery
/// resolution). The returned body is ready for the shared NVIDIA client.
pub fn responses_request_to_chat(
    upstream_model: &str,
    req: &ResponsesRequest,
) -> Result<Value, Error> {
    let mut messages = Vec::new();

    // Top-level instructions become a leading developer message (spec form).
    // Codex does not send this; it puts instructions as the first input item.
    if let Some(instructions) = &req.instructions {
        messages.push(json!({ "role": "developer", "content": instructions }));
    }

    // Track whether we've emitted an assistant message that can carry tool_calls.
    let mut pending_assistant_tool_calls: Vec<Value> = Vec::new();

    for item in &req.input {
        match item {
            InputItem::Message { role, content } => {
                flush_assistant(&mut messages, &mut pending_assistant_tool_calls);
                messages.push(build_message(role, content)?);
            }
            InputItem::Text { text } => {
                flush_assistant(&mut messages, &mut pending_assistant_tool_calls);
                messages.push(json!({ "role": "user", "content": text }));
            }
            InputItem::FunctionCall {
                call_id,
                name,
                arguments,
            } => {
                // Accumulate into the current assistant turn's tool_calls.
                pending_assistant_tool_calls.push(json!({
                    "id": call_id,
                    "type": "function",
                    "function": { "name": name, "arguments": arguments },
                }));
            }
            InputItem::FunctionCallOutput { call_id, output } => {
                // A tool result: any pending assistant tool_calls must flush first
                // so the assistant message precedes the tool messages.
                flush_assistant(&mut messages, &mut pending_assistant_tool_calls);
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": call_id,
                    "content": output,
                }));
            }
            InputItem::Reasoning => {
                // Drop reasoning items on request. NVIDIA has no field for
                // OpenAI encrypted reasoning; dropping only affects reasoning
                // continuity, not correctness. Never fabricate.
                continue;
            }
            InputItem::Other(kind) => {
                return Err(Error::BadRequest(format!(
                    "unsupported input item '{kind}'"
                )));
            }
        }
    }
    // Flush any trailing assistant tool_calls (e.g. a final function_call with
    // no following tool output).
    flush_assistant(&mut messages, &mut pending_assistant_tool_calls);

    let mut body = json!({
        "model": upstream_model,
        "messages": messages,
    });

    if let Some(max_tokens) = req.max_output_tokens {
        body["max_tokens"] = json!(max_tokens);
    }
    if let Some(temperature) = req.temperature {
        body["temperature"] = json!(temperature);
    }
    if let Some(top_p) = req.top_p {
        body["top_p"] = json!(top_p);
    }

    // Tools: wrap each Responses function tool into the Chat Completions shape.
    if !req.tools.is_empty() {
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                let mut function = json!({
                    "name": t.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                });
                if let Some(desc) = t.get("description").and_then(|v| v.as_str()) {
                    function["description"] = json!(desc);
                }
                if let Some(params) = t.get("parameters") {
                    function["parameters"] = params.clone();
                }
                json!({ "type": "function", "function": function })
            })
            .collect();
        body["tools"] = json!(tools);
    }

    // tool_choice: string or named-function object map directly.
    if let Some(choice) = &req.tool_choice {
        body["tool_choice"] = translate_tool_choice(choice);
    }

    if let Some(parallel) = req.parallel_tool_calls {
        body["parallel_tool_calls"] = json!(parallel);
    }

    // Structured output: text.format json_schema → response_format.
    if let Some(format) = &req.text_format {
        if format.get("type").and_then(|v| v.as_str()) == Some("json_schema") {
            let mut response_format = json!({ "type": "json_schema" });
            if let Some(schema) = format.get("json_schema").and_then(|v| v.get("schema")) {
                response_format["json_schema"] = json!({ "schema": schema });
            }
            if let Some(name) = format
                .get("json_schema")
                .and_then(|v| v.get("name"))
                .and_then(|v| v.as_str())
            {
                response_format["json_schema"]["name"] = json!(name);
            }
            if let Some(strict) = format
                .get("json_schema")
                .and_then(|v| v.get("strict"))
                .and_then(|v| v.as_bool())
            {
                response_format["json_schema"]["strict"] = json!(strict);
            }
            body["response_format"] = response_format;
        }
    }

    // reasoning.effort: forwarded only as a provider hint. NVIDIA may ignore it;
    // it is never silently claimed as honored. (Documented limitation.)
    if let Some(effort) = &req.reasoning_effort {
        body["reasoning_effort"] = json!(effort);
    }

    Ok(body)
}

/// Build a Chat Completions message from a Responses message role + content.
fn build_message(role: &str, content: &[ContentPart]) -> Result<Value, Error> {
    // Map the Responses role onto the Chat Completions role.
    let mapped_role = match role {
        "developer" | "system" => "developer",
        "assistant" => "assistant",
        _ => "user",
    };

    // Collect text and image parts.
    let mut text_parts = Vec::new();
    let mut image_parts: Vec<Value> = Vec::new();

    for part in content {
        match part {
            ContentPart::Text(t) => text_parts.push(t.clone()),
            ContentPart::Image { image_url, file_id } => {
                // Prefer an explicit image_url (data URL or passthrough). A
                // file_id references OpenAI-hosted storage nvproxy cannot fetch.
                if let Some(url) = image_url {
                    image_parts.push(json!({
                        "type": "image_url",
                        "image_url": { "url": url },
                    }));
                } else if file_id.is_some() {
                    return Err(Error::BadRequest(
                        "input_image with file_id is not supported: nvproxy cannot fetch OpenAI-hosted files".into(),
                    ));
                }
            }
            ContentPart::Other(kind) => {
                return Err(Error::BadRequest(format!(
                    "unsupported content part '{kind}'"
                )));
            }
        }
    }

    let text = text_parts.join("");

    if image_parts.is_empty() {
        return Ok(json!({ "role": mapped_role, "content": text }));
    }

    // Multimodal: content is an array of text + image_url parts.
    let mut parts: Vec<Value> = Vec::new();
    if !text.is_empty() {
        parts.push(json!({ "type": "text", "text": text }));
    }
    parts.extend(image_parts);
    Ok(json!({ "role": mapped_role, "content": parts }))
}

/// Flush a pending assistant message carrying accumulated tool_calls.
fn flush_assistant(messages: &mut Vec<Value>, tool_calls: &mut Vec<Value>) {
    if tool_calls.is_empty() {
        return;
    }
    messages.push(json!({
        "role": "assistant",
        "content": Value::Null,
        "tool_calls": std::mem::take(tool_calls),
    }));
}

/// Translate a Responses `tool_choice` into the Chat Completions form.
fn translate_tool_choice(choice: &Value) -> Value {
    match choice {
        Value::String(s) => json!(s),
        Value::Object(obj) => {
            // Named function: { type: "function", function: { name } }.
            if obj.get("type").and_then(|v| v.as_str()) == Some("function") {
                if let Some(name) = obj
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|v| v.as_str())
                {
                    return json!({ "type": "function", "function": { "name": name } });
                }
            }
            json!("auto")
        }
        _ => json!("auto"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(v: Value) -> ResponsesRequest {
        ResponsesRequest::parse(&v).unwrap()
    }

    #[test]
    fn simple_user_input() {
        let req = parse(json!({
            "model": "m",
            "input": [{ "type": "message", "role": "user", "content": "hi" }]
        }));
        let body = responses_request_to_chat("nvidia/m", &req).unwrap();
        assert_eq!(body["model"], "nvidia/m");
        assert_eq!(body["messages"][0]["role"], "user");
        assert_eq!(body["messages"][0]["content"], "hi");
    }

    #[test]
    fn string_input() {
        let req = parse(json!({ "model": "m", "input": "hello" }));
        let body = responses_request_to_chat("m", &req).unwrap();
        assert_eq!(body["messages"][0]["role"], "user");
        assert_eq!(body["messages"][0]["content"], "hello");
    }

    #[test]
    fn instructions_come_first() {
        let req = parse(json!({
            "model": "m",
            "instructions": "be terse",
            "input": [{ "type": "message", "role": "user", "content": "hi" }]
        }));
        let body = responses_request_to_chat("m", &req).unwrap();
        assert_eq!(body["messages"][0]["role"], "developer");
        assert_eq!(body["messages"][0]["content"], "be terse");
        assert_eq!(body["messages"][1]["role"], "user");
    }

    #[test]
    fn developer_user_assistant_ordering() {
        let req = parse(json!({
            "model": "m",
            "input": [
                { "type": "message", "role": "developer", "content": "sys" },
                { "type": "message", "role": "user", "content": "q" },
                { "type": "message", "role": "assistant", "content": "a" }
            ]
        }));
        let body = responses_request_to_chat("m", &req).unwrap();
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs[0]["role"], "developer");
        assert_eq!(msgs[1]["role"], "user");
        assert_eq!(msgs[2]["role"], "assistant");
    }

    #[test]
    fn multiple_content_parts_concatenate() {
        let req = parse(json!({
            "model": "m",
            "input": [{ "type": "message", "role": "user", "content": [
                { "type": "input_text", "text": "foo " },
                { "type": "input_text", "text": "bar" }
            ]}]
        }));
        let body = responses_request_to_chat("m", &req).unwrap();
        assert_eq!(body["messages"][0]["content"], "foo bar");
    }

    #[test]
    fn function_tools_wrapped() {
        let req = parse(json!({
            "model": "m",
            "input": "hi",
            "tools": [{
                "type": "function", "name": "get_weather",
                "description": "weather", "parameters": { "type": "object" }
            }]
        }));
        let body = responses_request_to_chat("m", &req).unwrap();
        let tool = &body["tools"][0];
        assert_eq!(tool["type"], "function");
        assert_eq!(tool["function"]["name"], "get_weather");
        assert_eq!(tool["function"]["description"], "weather");
        assert_eq!(tool["function"]["parameters"]["type"], "object");
    }

    #[test]
    fn hosted_tool_skipped_not_rejected() {
        // Codex sends built-in/hosted tools alongside function tools; nvproxy
        // skips the non-function ones rather than rejecting the request.
        let req = ResponsesRequest::parse(&json!({
            "model": "m", "input": "hi",
            "tools": [
                { "type": "web_search" },
                { "type": "namespace", "name": "message_user" },
                { "type": "function", "name": "real_tool", "parameters": { "type": "object" } }
            ]
        }))
        .expect("request should parse");
        assert_eq!(req.tools.len(), 1, "only the function tool is kept");
        assert_eq!(req.skipped_tools, 2, "hosted/built-in tools are skipped");
    }

    #[test]
    fn function_call_history() {
        let req = parse(json!({
            "model": "m",
            "input": [
                { "type": "message", "role": "user", "content": "weather?" },
                { "type": "function_call", "call_id": "c1", "name": "get_weather", "arguments": "{\"city\":\"SF\"}" },
                { "type": "function_call_output", "call_id": "c1", "output": "sunny" }
            ]
        }));
        let body = responses_request_to_chat("m", &req).unwrap();
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[1]["role"], "assistant");
        assert_eq!(msgs[1]["tool_calls"][0]["id"], "c1");
        assert_eq!(msgs[1]["tool_calls"][0]["function"]["name"], "get_weather");
        assert_eq!(msgs[2]["role"], "tool");
        assert_eq!(msgs[2]["tool_call_id"], "c1");
        assert_eq!(msgs[2]["content"], "sunny");
    }

    #[test]
    fn parallel_tool_calls_distinct_ids() {
        let req = parse(json!({
            "model": "m",
            "input": [
                { "type": "function_call", "call_id": "a", "name": "f1", "arguments": "{}" },
                { "type": "function_call", "call_id": "b", "name": "f2", "arguments": "{}" },
                { "type": "function_call_output", "call_id": "a", "output": "1" },
                { "type": "function_call_output", "call_id": "b", "output": "2" }
            ]
        }));
        let body = responses_request_to_chat("m", &req).unwrap();
        let msgs = body["messages"].as_array().unwrap();
        // One assistant message with both tool calls, then two tool messages.
        assert_eq!(msgs[0]["role"], "assistant");
        assert_eq!(msgs[0]["tool_calls"].as_array().unwrap().len(), 2);
        assert_eq!(msgs[1]["role"], "tool");
        assert_eq!(msgs[2]["role"], "tool");
    }

    #[test]
    fn generation_params() {
        let req = parse(json!({
            "model": "m", "input": "hi",
            "max_output_tokens": 100, "temperature": 0.5, "top_p": 0.9,
            "parallel_tool_calls": false
        }));
        let body = responses_request_to_chat("m", &req).unwrap();
        assert_eq!(body["max_tokens"], 100);
        assert_eq!(body["temperature"], 0.5);
        assert_eq!(body["top_p"], 0.9);
        assert_eq!(body["parallel_tool_calls"], false);
    }

    #[test]
    fn tool_choice_named_function() {
        let req = parse(json!({
            "model": "m", "input": "hi",
            "tool_choice": { "type": "function", "function": { "name": "get_weather" } }
        }));
        let body = responses_request_to_chat("m", &req).unwrap();
        assert_eq!(body["tool_choice"]["function"]["name"], "get_weather");
    }

    #[test]
    fn json_schema_format() {
        let req = parse(json!({
            "model": "m", "input": "hi",
            "text": { "format": { "type": "json_schema", "json_schema": {
                "name": "out", "schema": { "type": "object" }, "strict": true } } }
        }));
        let body = responses_request_to_chat("m", &req).unwrap();
        assert_eq!(body["response_format"]["type"], "json_schema");
        assert_eq!(body["response_format"]["json_schema"]["name"], "out");
        assert_eq!(body["response_format"]["json_schema"]["strict"], true);
    }

    #[test]
    fn previous_response_id_rejected() {
        let err = ResponsesRequest::parse(&json!({
            "model": "m", "input": "hi", "previous_response_id": "resp_1"
        }))
        .unwrap_err();
        assert!(err.to_string().contains("stateless"));
    }

    #[test]
    fn reasoning_items_dropped() {
        let req = parse(json!({
            "model": "m",
            "input": [
                { "type": "reasoning", "id": "r1", "summary": [] },
                { "type": "message", "role": "user", "content": "hi" }
            ]
        }));
        let body = responses_request_to_chat("m", &req).unwrap();
        assert_eq!(body["messages"].as_array().unwrap().len(), 1);
        assert_eq!(body["messages"][0]["role"], "user");
    }

    #[test]
    fn image_input_data_url() {
        let req = parse(json!({
            "model": "m",
            "input": [{ "type": "message", "role": "user", "content": [
                { "type": "input_text", "text": "describe" },
                { "type": "input_image", "image_url": "data:image/png;base64,AAA" }
            ]}]
        }));
        let body = responses_request_to_chat("m", &req).unwrap();
        let content = body["messages"][0]["content"].as_array().unwrap();
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[1]["type"], "image_url");
    }

    #[test]
    fn unsupported_input_item_rejected() {
        let err = ResponsesRequest::parse(&json!({
            "model": "m",
            "input": [{ "type": "computer_call", "id": "x" }]
        }))
        .unwrap_err();
        assert!(err.to_string().contains("computer_call"));
    }

    #[test]
    fn unsupported_content_part_rejected() {
        let err = ResponsesRequest::parse(&json!({
            "model": "m",
            "input": [{ "type": "message", "role": "user", "content": [
                { "type": "input_audio", "data": "x" }
            ]}]
        }))
        .unwrap_err();
        assert!(err.to_string().contains("input_audio"));
    }
}
