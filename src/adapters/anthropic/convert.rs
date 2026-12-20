//! Anthropic Messages ⇄ OpenAI Chat Completions conversion.
//!
//! This module translates between the two protocols in both directions:
//! - [`anthropic_request_to_openai`]: inbound Anthropic `/v1/messages` body →
//!   outbound OpenAI Chat Completions body (consumed by the existing NVIDIA
//!   client unchanged).
//! - [`openai_response_to_anthropic`]: inbound NVIDIA Chat Completions response
//!   → Anthropic Message object.
//!
//! The conversions are pure functions over `serde_json::Value` so they are
//! independently testable and add no network or runtime coupling.

use serde_json::{Map, Value, json};

use crate::errors::Error;

/// Convert an Anthropic Messages request body into an OpenAI Chat Completions
/// request body.
///
/// `model` is the already-resolved upstream model id. The Anthropic `model`
/// field is replaced with it. All other supported fields are translated;
/// Anthropic-specific fields with no OpenAI equivalent are handled per the
/// compatibility policy (see docs/ANTHROPIC_COMPATIBILITY.md).
pub fn anthropic_request_to_openai(model: &str, body: Value) -> Result<Value, Error> {
    let req = match body {
        Value::Object(m) => m,
        other => {
            return Err(Error::BadRequest(format!(
                "expected a JSON object request body, got {}",
                value_kind(&other)
            )));
        }
    };

    // `messages` is required and must be a non-empty array.
    let messages = req
        .get("messages")
        .cloned()
        .ok_or_else(|| anthropic_error("invalid_request_error", "messages: field required"))?;
    let messages_arr = match &messages {
        Value::Array(a) if !a.is_empty() => a.clone(),
        Value::Array(_) => {
            return Err(anthropic_error(
                "invalid_request_error",
                "messages: at least one message is required",
            ));
        }
        _ => {
            return Err(anthropic_error(
                "invalid_request_error",
                "messages: must be an array",
            ));
        }
    };

    // `max_tokens` is required by the Anthropic Messages API.
    let max_tokens = req
        .get("max_tokens")
        .cloned()
        .ok_or_else(|| anthropic_error("invalid_request_error", "max_tokens: field required"))?;

    // Build the OpenAI messages array.
    let mut openai_messages: Vec<Value> = Vec::new();

    // System prompt: Anthropic `system` (string or content-block array) becomes
    // a leading system message. Mid-conversation system entries are also folded
    // into system messages at their position.
    if let Some(system) = req.get("system") {
        let text = system_to_text(system)?;
        if !text.trim().is_empty() {
            openai_messages.push(json!({
                "role": "system",
                "content": text,
            }));
        }
    }

    for msg in &messages_arr {
        convert_message(msg, &mut openai_messages)?;
    }

    // Assemble the OpenAI request. Start from the translated core fields.
    let mut out = Map::new();
    out.insert("model".into(), Value::String(model.to_string()));
    out.insert("messages".into(), Value::Array(openai_messages));
    out.insert("max_tokens".into(), max_tokens);

    // Optional sampling parameters that map directly.
    copy_if_present(&req, &mut out, "temperature");
    copy_if_present(&req, &mut out, "top_p");
    copy_if_present(&req, &mut out, "stop_sequences_as_stop");

    // stop_sequences → stop
    if let Some(ss) = req.get("stop_sequences") {
        out.insert("stop".into(), ss.clone());
    }

    // stream flag is carried separately by the caller; we do not forward it in
    // the body here (the streaming handler sets it). But preserve if present so
    // non-streaming callers that pass it still work.
    // (The route decides streaming; we intentionally omit `stream` from the
    // outbound body and let the caller control it.)

    // Tools.
    if let Some(tools) = req.get("tools") {
        out.insert("tools".into(), convert_tools(tools)?);
        // tool_choice.
        if let Some(tc) = req.get("tool_choice") {
            out.insert("tool_choice".into(), convert_tool_choice(tc)?);
            // disable_parallel_tool_use → parallel_tool_calls = false.
            if let Some(obj) = tc.as_object() {
                if obj
                    .get("disable_parallel_tool_use")
                    .and_then(|v| v.as_bool())
                    == Some(true)
                {
                    out.insert("parallel_tool_calls".into(), Value::Bool(false));
                }
            }
        }
    }

    // Structured output: output_config.format (json_schema) → response_format.
    if let Some(oc) = req.get("output_config") {
        if let Some(fmt) = oc.get("format") {
            if let Some(rf) = convert_output_format(fmt)? {
                out.insert("response_format".into(), rf);
            }
        }
    }

    // top_k: only forwarded when the caller has signalled support. NVIDIA's
    // Chat Completions does not document a generic `top_k`, so by default we
    // drop it (compatibility mode) rather than send an unknown field. This is
    // documented in docs/ANTHROPIC_COMPATIBILITY.md.
    // (Intentionally not copied.)

    // Thinking / output_config.effort / context_management / safeguards /
    // deferred tools: handled per compatibility policy. Non-essential config is
    // accepted and ignored; see the module docs. We do not forward these.

    Ok(Value::Object(out))
}

/// Convert a single Anthropic message into zero or more OpenAI messages.
///
/// A user message containing tool_result blocks becomes one or more OpenAI
/// `tool` messages. An assistant message containing tool_use blocks becomes a
/// single OpenAI assistant message with `tool_calls`. Text-only messages map
/// directly.
fn convert_message(msg: &Value, out: &mut Vec<Value>) -> Result<(), Error> {
    let role = msg
        .get("role")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anthropic_error("invalid_request_error", "message.role: field required"))?;

    // Mid-conversation system message: fold into a system message.
    if role == "system" {
        let content = msg.get("content").cloned().unwrap_or(Value::Null);
        let text = system_to_text(&content)?;
        if !text.trim().is_empty() {
            out.push(json!({ "role": "system", "content": text }));
        }
        return Ok(());
    }

    let content = msg.get("content").cloned().ok_or_else(|| {
        anthropic_error("invalid_request_error", "message.content: field required")
    })?;

    match role {
        "user" => convert_user_message(&content, out)?,
        "assistant" => convert_assistant_message(&content, out)?,
        other => {
            return Err(anthropic_error(
                "invalid_request_error",
                &format!("message.role: unsupported role '{other}'"),
            ));
        }
    }
    Ok(())
}

/// Convert an Anthropic user message content into OpenAI messages.
fn convert_user_message(content: &Value, out: &mut Vec<Value>) -> Result<(), Error> {
    // String content: a plain user message.
    if let Value::String(s) = content {
        out.push(json!({ "role": "user", "content": s.clone() }));
        return Ok(());
    }

    let blocks = match content.as_array() {
        Some(a) => a,
        None => {
            return Err(anthropic_error(
                "invalid_request_error",
                "message.content: must be a string or an array of content blocks",
            ));
        }
    };

    // Collect tool_result blocks (become OpenAI `tool` messages) and any text /
    // image blocks (become a user message).
    let mut text_parts: Vec<Value> = Vec::new();
    let mut has_tool_result = false;

    for block in blocks {
        let btype = block.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match btype {
            "tool_result" => {
                has_tool_result = true;
                out.push(convert_tool_result(block)?);
            }
            "text" => {
                if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                    text_parts.push(json!({ "type": "text", "text": t }));
                }
            }
            "image" => {
                text_parts.push(convert_image_block(block)?);
            }
            "document" => {
                // Anthropic document blocks: represent as text when possible.
                // NVIDIA Chat Completions has no generic document input, so we
                // surface a clear error rather than silently dropping content.
                return Err(anthropic_error(
                    "invalid_request_error",
                    "document content blocks are not supported by this upstream",
                ));
            }
            other => {
                return Err(anthropic_error(
                    "invalid_request_error",
                    &format!("unsupported user content block type '{other}'"),
                ));
            }
        }
    }

    // If there were text/image blocks alongside tool results, emit a user
    // message for them. OpenAI tool messages must follow the assistant tool
    // calls; mixing text with tool results in the same turn is unusual but we
    // preserve a user message when text/image content exists.
    if !text_parts.is_empty() {
        let content = if text_parts.len() == 1
            && text_parts[0].get("type").and_then(|v| v.as_str()) == Some("text")
        {
            // Single text block: collapse to a plain string for compatibility.
            Value::String(
                text_parts[0]
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
            )
        } else {
            Value::Array(text_parts)
        };
        let _ = has_tool_result;
        out.push(json!({ "role": "user", "content": content }));
    }

    Ok(())
}

/// Convert an Anthropic assistant message content into an OpenAI assistant
/// message (with `tool_calls` when tool_use blocks are present).
fn convert_assistant_message(content: &Value, out: &mut Vec<Value>) -> Result<(), Error> {
    if let Value::String(s) = content {
        out.push(json!({ "role": "assistant", "content": s.clone() }));
        return Ok(());
    }

    let blocks = match content.as_array() {
        Some(a) => a,
        None => {
            return Err(anthropic_error(
                "invalid_request_error",
                "assistant message.content: must be a string or an array",
            ));
        }
    };

    let mut text_parts: Vec<&str> = Vec::new();
    let mut tool_calls: Vec<Value> = Vec::new();

    for block in blocks {
        let btype = block.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match btype {
            "text" => {
                if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                    text_parts.push(t);
                }
            }
            "tool_use" => {
                tool_calls.push(convert_tool_use(block)?);
            }
            "thinking" | "redacted_thinking" => {
                // Historical thinking blocks: accepted and ignored for the
                // outbound request (we do not fabricate signatures). Documented.
            }
            other => {
                return Err(anthropic_error(
                    "invalid_request_error",
                    &format!("unsupported assistant content block type '{other}'"),
                ));
            }
        }
    }

    let text = if text_parts.is_empty() {
        None
    } else {
        Some(text_parts.join(""))
    };

    let mut msg = Map::new();
    msg.insert("role".into(), Value::String("assistant".into()));
    match &text {
        Some(t) => {
            msg.insert("content".into(), Value::String(t.clone()));
        }
        None => {
            // Empty content is allowed when tool_calls are present.
            msg.insert("content".into(), Value::Null);
        }
    }
    if !tool_calls.is_empty() {
        msg.insert("tool_calls".into(), Value::Array(tool_calls));
    }
    out.push(Value::Object(msg));
    Ok(())
}

/// Convert an Anthropic tool_result block into an OpenAI `tool` message.
fn convert_tool_result(block: &Value) -> Result<Value, Error> {
    let tool_use_id = block
        .get("tool_use_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            anthropic_error(
                "invalid_request_error",
                "tool_result.tool_use_id: field required",
            )
        })?;

    // Content can be a string or an array of blocks.
    let content_text = tool_result_content_to_text(block.get("content"))?;

    let mut msg = Map::new();
    msg.insert("role".into(), Value::String("tool".into()));
    msg.insert(
        "tool_call_id".into(),
        Value::String(tool_use_id.to_string()),
    );

    // is_error: Chat Completions has no error flag, so retain the meaning in
    // the textual content by prefixing an error marker when set.
    let is_error = block
        .get("is_error")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if is_error {
        msg.insert(
            "content".into(),
            Value::String(format!("[tool error] {content_text}")),
        );
    } else {
        msg.insert("content".into(), Value::String(content_text));
    }

    Ok(Value::Object(msg))
}

/// Render tool_result content (string or block array) as text.
fn tool_result_content_to_text(content: Option<&Value>) -> Result<String, Error> {
    match content {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) => Ok(s.clone()),
        Some(Value::Array(blocks)) => {
            let mut parts = Vec::new();
            for b in blocks {
                let btype = b.get("type").and_then(|v| v.as_str()).unwrap_or("");
                match btype {
                    "text" => {
                        if let Some(t) = b.get("text").and_then(|v| v.as_str()) {
                            parts.push(t.to_string());
                        }
                    }
                    "image" => {
                        // Image results are not representable as OpenAI tool
                        // message text; surface a clear note rather than drop.
                        parts.push("[image result]".to_string());
                    }
                    other => {
                        return Err(anthropic_error(
                            "invalid_request_error",
                            &format!("unsupported tool_result content block '{other}'"),
                        ));
                    }
                }
            }
            Ok(parts.join("\n"))
        }
        Some(_) => Err(anthropic_error(
            "invalid_request_error",
            "tool_result.content: must be a string or an array",
        )),
    }
}

/// Convert an Anthropic tool_use block into an OpenAI tool_call.
fn convert_tool_use(block: &Value) -> Result<Value, Error> {
    let id = block
        .get("id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anthropic_error("invalid_request_error", "tool_use.id: field required"))?;
    let name = block
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anthropic_error("invalid_request_error", "tool_use.name: field required"))?;
    let input = block.get("input").cloned().unwrap_or_else(|| json!({}));

    // arguments must be a JSON string.
    let arguments = serde_json::to_string(&input)
        .map_err(|e| anthropic_error("invalid_request_error", &format!("tool_use.input: {e}")))?;

    Ok(json!({
        "id": id,
        "type": "function",
        "function": {
            "name": name,
            "arguments": arguments,
        }
    }))
}

/// Convert Anthropic tool definitions into OpenAI function tools.
fn convert_tools(tools: &Value) -> Result<Value, Error> {
    let arr = tools
        .as_array()
        .ok_or_else(|| anthropic_error("invalid_request_error", "tools: must be an array"))?;
    let mut out = Vec::new();
    for t in arr {
        let name = t
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anthropic_error("invalid_request_error", "tool.name: field required"))?;
        let description = t.get("description").and_then(|v| v.as_str()).unwrap_or("");
        let input_schema = t.get("input_schema").cloned().ok_or_else(|| {
            anthropic_error("invalid_request_error", "tool.input_schema: field required")
        })?;

        let mut function = Map::new();
        function.insert("name".into(), Value::String(name.to_string()));
        function.insert("description".into(), Value::String(description.to_string()));
        function.insert("parameters".into(), input_schema);

        out.push(json!({
            "type": "function",
            "function": Value::Object(function),
        }));
    }
    Ok(Value::Array(out))
}

/// Convert an Anthropic tool_choice into the OpenAI equivalent.
fn convert_tool_choice(tc: &Value) -> Result<Value, Error> {
    // String form: auto / any / tool (named) / none.
    if let Value::String(s) = tc {
        return match s.as_str() {
            "auto" => Ok(Value::String("auto".into())),
            "any" => Ok(Value::String("required".into())),
            "none" => Ok(Value::String("none".into())),
            "tool" => Ok(Value::String("required".into())),
            other => Err(anthropic_error(
                "invalid_request_error",
                &format!("unsupported tool_choice '{other}'"),
            )),
        };
    }

    // Object form: { type: "auto"|"any"|"tool"|"none", name?: "..." }.
    let obj = tc
        .as_object()
        .ok_or_else(|| anthropic_error("invalid_request_error", "tool_choice: invalid form"))?;
    let ty = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match ty {
        "auto" => Ok(Value::String("auto".into())),
        "none" => Ok(Value::String("none".into())),
        "any" => Ok(Value::String("required".into())),
        "tool" => {
            let name = obj.get("name").and_then(|v| v.as_str()).ok_or_else(|| {
                anthropic_error("invalid_request_error", "tool_choice.name: field required")
            })?;
            Ok(json!({
                "type": "function",
                "function": { "name": name },
            }))
        }
        other => Err(anthropic_error(
            "invalid_request_error",
            &format!("unsupported tool_choice type '{other}'"),
        )),
    }
}

/// Convert an Anthropic output_config.format into an OpenAI response_format.
fn convert_output_format(fmt: &Value) -> Result<Option<Value>, Error> {
    let ty = fmt.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match ty {
        "json_object" => Ok(Some(json!({ "type": "json_object" }))),
        "json_schema" => {
            let schema = fmt.get("schema").cloned().ok_or_else(|| {
                anthropic_error(
                    "invalid_request_error",
                    "output_config.format.schema: field required",
                )
            })?;
            Ok(Some(json!({
                "type": "json_schema",
                "json_schema": { "schema": schema },
            })))
        }
        "text" => Ok(None),
        other => Err(anthropic_error(
            "invalid_request_error",
            &format!("unsupported output format '{other}'"),
        )),
    }
}

/// Render an Anthropic `system` field (string or content-block array) as text.
fn system_to_text(system: &Value) -> Result<String, Error> {
    match system {
        Value::String(s) => Ok(s.clone()),
        Value::Array(blocks) => {
            let mut parts = Vec::new();
            for b in blocks {
                let btype = b.get("type").and_then(|v| v.as_str()).unwrap_or("");
                match btype {
                    "text" => {
                        if let Some(t) = b.get("text").and_then(|v| v.as_str()) {
                            parts.push(t.to_string());
                        }
                    }
                    other => {
                        return Err(anthropic_error(
                            "invalid_request_error",
                            &format!("unsupported system content block '{other}'"),
                        ));
                    }
                }
            }
            Ok(parts.join("\n\n"))
        }
        Value::Null => Ok(String::new()),
        _ => Err(anthropic_error(
            "invalid_request_error",
            "system: must be a string or an array of content blocks",
        )),
    }
}

/// Convert an Anthropic image content block into an OpenAI image_url block.
fn convert_image_block(block: &Value) -> Result<Value, Error> {
    let source = block
        .get("source")
        .ok_or_else(|| anthropic_error("invalid_request_error", "image.source: field required"))?;
    let src_type = source.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match src_type {
        "base64" => {
            let media_type = source
                .get("media_type")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    anthropic_error(
                        "invalid_request_error",
                        "image.source.media_type: field required",
                    )
                })?;
            let data = source.get("data").and_then(|v| v.as_str()).ok_or_else(|| {
                anthropic_error("invalid_request_error", "image.source.data: field required")
            })?;
            validate_media_type(media_type)?;
            // Validate base64 without decoding into memory unnecessarily.
            validate_base64(data)?;
            Ok(json!({
                "type": "image_url",
                "image_url": { "url": format!("data:{media_type};base64,{data}") },
            }))
        }
        "url" => {
            let url = source.get("url").and_then(|v| v.as_str()).ok_or_else(|| {
                anthropic_error("invalid_request_error", "image.source.url: field required")
            })?;
            // We do not fetch arbitrary URLs; pass the URL through for the
            // upstream to handle (NVIDIA may or may not support it).
            Ok(json!({
                "type": "image_url",
                "image_url": { "url": url },
            }))
        }
        "text" => {
            // PlainTextSource: not an image; treat as unsupported image input.
            Err(anthropic_error(
                "invalid_request_error",
                "unsupported image source type 'text'",
            ))
        }
        other => Err(anthropic_error(
            "invalid_request_error",
            &format!("unsupported image source type '{other}'"),
        )),
    }
}

/// Validate an image MIME type against the set NVIDIA commonly accepts.
fn validate_media_type(media_type: &str) -> Result<(), Error> {
    match media_type {
        "image/png" | "image/jpeg" | "image/jpg" | "image/gif" | "image/webp" => Ok(()),
        other => Err(anthropic_error(
            "invalid_request_error",
            &format!("unsupported image media_type '{other}'"),
        )),
    }
}

/// Validate that a string is valid base64 (without storing a decoded copy).
fn validate_base64(data: &str) -> Result<(), Error> {
    // Use a lightweight check: the STANDARD alphabet plus padding. We avoid
    // pulling in a base64 crate; a full decode is unnecessary for validation.
    let cleaned: String = data.chars().filter(|c| !c.is_whitespace()).collect();
    let mut prev_pad = false;
    for (i, c) in cleaned.chars().enumerate() {
        let is_pad = c == '=';
        if is_pad {
            // Padding only allowed at the end.
            if i + 1 < cleaned.len() {
                return Err(anthropic_error(
                    "invalid_request_error",
                    "image.source.data: invalid base64 (padding in wrong position)",
                ));
            }
            prev_pad = true;
            continue;
        }
        if prev_pad {
            return Err(anthropic_error(
                "invalid_request_error",
                "image.source.data: invalid base64 (data after padding)",
            ));
        }
        if !c.is_ascii_alphanumeric() && c != '+' && c != '/' && c != '-' && c != '_' {
            return Err(anthropic_error(
                "invalid_request_error",
                "image.source.data: invalid base64",
            ));
        }
    }
    Ok(())
}

/// Extract upstream reasoning text from an OpenAI message, if present.
///
/// NVIDIA reasoning models emit reasoning under `reasoning_content` (observed
/// on `thinkingmachines/inkling-2-mini`) or `reasoning`. Policy: prefer
/// `reasoning_content` when present and non-empty, else fall back to `reasoning`.
/// The two are never concatenated (that would duplicate information without
/// evidence the provider intends both to be exposed).
pub fn extract_reasoning(message: &Value) -> Option<String> {
    for field in ["reasoning_content", "reasoning"] {
        if let Some(s) = message.get(field).and_then(|v| v.as_str()) {
            if !s.is_empty() {
                return Some(s.to_string());
            }
        }
    }
    None
}

/// Extract reasoning from an arbitrary JSON object (e.g. a streaming delta).
/// Same selection policy as [`extract_reasoning`].
pub fn extract_reasoning_from_value(obj: &Value) -> Option<String> {
    extract_reasoning(obj)
}

/// Convert an OpenAI Chat Completions response into an Anthropic Message object.
///
/// `client_model` is the Anthropic-facing model id to report back to the client
/// (so the client sees its own alias, not the upstream id).
///
/// Backward-compatible wrapper that applies the default reasoning exposure
/// policy ([`crate::config::ReasoningMode::ThinkingBlocks`]).
pub fn openai_response_to_anthropic(response: &Value, client_model: &str) -> Result<Value, Error> {
    openai_response_to_anthropic_with_mode(
        response,
        client_model,
        crate::config::ReasoningMode::default(),
    )
}

/// Convert an OpenAI Chat Completions response into an Anthropic Message object,
/// applying an explicit reasoning exposure policy.
///
/// Reasoning (when present) is emitted as an ordered leading block before the
/// answer text and any tool-use blocks:
/// - [`ReasoningMode::ThinkingBlocks`]: a `thinking` block (no fabricated
///   `signature`).
/// - [`ReasoningMode::TextFallback`]: an ordinary `text` block.
/// - [`ReasoningMode::OmitWithWarning`]: reasoning is dropped (the route logs
///   that reasoning was present, without logging its content).
pub fn openai_response_to_anthropic_with_mode(
    response: &Value,
    client_model: &str,
    reasoning_mode: crate::config::ReasoningMode,
) -> Result<Value, Error> {
    let choice = response
        .get("choices")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .ok_or_else(|| Error::MalformedUpstream("response has no choices".into()))?;

    let message = choice
        .get("message")
        .ok_or_else(|| Error::MalformedUpstream("choice has no message".into()))?;

    let finish_reason = choice
        .get("finish_reason")
        .and_then(|v| v.as_str())
        .unwrap_or("stop");

    let mut content_blocks: Vec<Value> = Vec::new();

    // Reasoning → leading block (per the exposure policy). This is emitted
    // BEFORE the answer text and tool calls to preserve upstream ordering.
    if let Some(reasoning) = extract_reasoning(message) {
        match reasoning_mode {
            crate::config::ReasoningMode::ThinkingBlocks => {
                content_blocks.push(json!({ "type": "thinking", "thinking": reasoning }));
            }
            crate::config::ReasoningMode::TextFallback => {
                content_blocks.push(json!({ "type": "text", "text": reasoning }));
            }
            crate::config::ReasoningMode::OmitWithWarning => {
                // Deliberately omitted; the caller records the event.
            }
        }
    }

    // Text content.
    let text = message
        .get("content")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !text.is_empty() {
        content_blocks.push(json!({ "type": "text", "text": text }));
    }

    // Tool calls → tool_use blocks.
    if let Some(tool_calls) = message.get("tool_calls").and_then(|v| v.as_array()) {
        for (i, tc) in tool_calls.iter().enumerate() {
            let id = tc
                .get("id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("toolu_nvproxy_generated_{i}"));
            let name = tc
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let arguments_str = tc
                .get("function")
                .and_then(|f| f.get("arguments"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            // Parse arguments into a JSON object; fall back to {} if invalid.
            let input: Value = serde_json::from_str(arguments_str).unwrap_or_else(|_| json!({}));
            content_blocks.push(json!({
                "type": "tool_use",
                "id": id,
                "name": name,
                "input": input,
            }));
        }
    }

    // If no content blocks at all, emit an empty text block (valid Anthropic).
    if content_blocks.is_empty() {
        content_blocks.push(json!({ "type": "text", "text": "" }));
    }

    let stop_reason = map_stop_reason(finish_reason);

    // Usage mapping.
    let usage = response.get("usage").map(|u| {
        let mut usage_obj = Map::new();
        usage_obj.insert(
            "input_tokens".into(),
            u.get("prompt_tokens").cloned().unwrap_or(json!(0)),
        );
        usage_obj.insert(
            "output_tokens".into(),
            u.get("completion_tokens").cloned().unwrap_or(json!(0)),
        );
        Value::Object(usage_obj)
    });

    // Generate an Anthropic-compatible message id from the upstream id.
    let upstream_id = response.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let msg_id = format!("msg_nvproxy_{}", sanitize_id_suffix(upstream_id));

    let mut msg = Map::new();
    msg.insert("id".into(), Value::String(msg_id));
    msg.insert("type".into(), Value::String("message".into()));
    msg.insert("role".into(), Value::String("assistant".into()));
    msg.insert("content".into(), Value::Array(content_blocks));
    msg.insert("model".into(), Value::String(client_model.to_string()));
    msg.insert("stop_reason".into(), stop_reason);
    msg.insert("stop_sequence".into(), Value::Null);
    match usage {
        Some(u) => {
            msg.insert("usage".into(), u);
        }
        None => {
            msg.insert(
                "usage".into(),
                json!({ "input_tokens": 0, "output_tokens": 0 }),
            );
        }
    }

    Ok(Value::Object(msg))
}

/// Map an OpenAI finish reason to an Anthropic stop_reason.
pub fn map_stop_reason(finish_reason: &str) -> Value {
    match finish_reason {
        "stop" => Value::String("end_turn".into()),
        "length" => Value::String("max_tokens".into()),
        "tool_calls" | "function_call" => Value::String("tool_use".into()),
        "content_filter" => Value::String("refusal".into()),
        // Unknown finish reasons: map to end_turn rather than invent a value.
        _ => Value::String("end_turn".into()),
    }
}

/// Produce a safe id suffix from an upstream id (alphanumeric only).
fn sanitize_id_suffix(id: &str) -> String {
    let cleaned: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if cleaned.is_empty() {
        "0".to_string()
    } else {
        cleaned
    }
}

/// Build an Anthropic-format error value.
pub fn anthropic_error_value(err_type: &str, message: &str) -> Value {
    json!({
        "type": "error",
        "error": {
            "type": err_type,
            "message": message,
        }
    })
}

fn anthropic_error(err_type: &str, message: &str) -> Error {
    Error::BadRequest(anthropic_error_value(err_type, message).to_string())
}

fn copy_if_present(from: &Map<String, Value>, to: &mut Map<String, Value>, key: &str) {
    if let Some(v) = from.get(key) {
        to.insert(key.to_string(), v.clone());
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ReasoningMode;

    #[test]
    fn simple_user_message() {
        let body = json!({
            "model": "claude-test",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "Hello"}]
        });
        let out = anthropic_request_to_openai("nvidia-model", body).unwrap();
        assert_eq!(out["model"], "nvidia-model");
        assert_eq!(out["max_tokens"], 1024);
        assert_eq!(out["messages"][0]["role"], "user");
        assert_eq!(out["messages"][0]["content"], "Hello");
    }

    #[test]
    fn system_prompt_string() {
        let body = json!({
            "model": "claude-test",
            "max_tokens": 1024,
            "system": "You are helpful.",
            "messages": [{"role": "user", "content": "Hi"}]
        });
        let out = anthropic_request_to_openai("m", body).unwrap();
        assert_eq!(out["messages"][0]["role"], "system");
        assert_eq!(out["messages"][0]["content"], "You are helpful.");
        assert_eq!(out["messages"][1]["role"], "user");
    }

    #[test]
    fn system_prompt_array() {
        let body = json!({
            "model": "claude-test",
            "max_tokens": 1024,
            "system": [{"type": "text", "text": "Block one."}, {"type": "text", "text": "Block two."}],
            "messages": [{"role": "user", "content": "Hi"}]
        });
        let out = anthropic_request_to_openai("m", body).unwrap();
        assert_eq!(out["messages"][0]["role"], "system");
        assert!(
            out["messages"][0]["content"]
                .as_str()
                .unwrap()
                .contains("Block one.")
        );
        assert!(
            out["messages"][0]["content"]
                .as_str()
                .unwrap()
                .contains("Block two.")
        );
    }

    #[test]
    fn content_block_array_user() {
        let body = json!({
            "model": "claude-test",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": [{"type": "text", "text": "Hello"}]}]
        });
        let out = anthropic_request_to_openai("m", body).unwrap();
        assert_eq!(out["messages"][0]["content"], "Hello");
    }

    #[test]
    fn tools_conversion() {
        let body = json!({
            "model": "claude-test",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "Hi"}],
            "tools": [{
                "name": "Read",
                "description": "Read a file",
                "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}
            }]
        });
        let out = anthropic_request_to_openai("m", body).unwrap();
        assert_eq!(out["tools"][0]["type"], "function");
        assert_eq!(out["tools"][0]["function"]["name"], "Read");
        assert_eq!(
            out["tools"][0]["function"]["parameters"]["required"][0],
            "path"
        );
    }

    #[test]
    fn tool_choice_any_maps_to_required() {
        let body = json!({
            "model": "claude-test",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "Hi"}],
            "tools": [{"name": "T", "input_schema": {"type": "object"}}],
            "tool_choice": {"type": "any"}
        });
        let out = anthropic_request_to_openai("m", body).unwrap();
        assert_eq!(out["tool_choice"], "required");
    }

    #[test]
    fn tool_choice_named_tool() {
        let body = json!({
            "model": "claude-test",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "Hi"}],
            "tools": [{"name": "Read", "input_schema": {"type": "object"}}],
            "tool_choice": {"type": "tool", "name": "Read"}
        });
        let out = anthropic_request_to_openai("m", body).unwrap();
        assert_eq!(out["tool_choice"]["type"], "function");
        assert_eq!(out["tool_choice"]["function"]["name"], "Read");
    }

    #[test]
    fn tool_result_conversion() {
        let body = json!({
            "model": "claude-test",
            "max_tokens": 1024,
            "messages": [
                {"role": "user", "content": "Hi"},
                {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {"path": "x"}}]},
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": "file contents"}]}
            ]
        });
        let out = anthropic_request_to_openai("m", body).unwrap();
        // assistant message has tool_calls
        let assistant = &out["messages"][1];
        assert_eq!(assistant["tool_calls"][0]["id"], "toolu_1");
        assert_eq!(assistant["tool_calls"][0]["function"]["name"], "Read");
        // tool result message
        let tool_msg = &out["messages"][2];
        assert_eq!(tool_msg["role"], "tool");
        assert_eq!(tool_msg["tool_call_id"], "toolu_1");
        assert_eq!(tool_msg["content"], "file contents");
    }

    #[test]
    fn tool_result_is_error() {
        let body = json!({
            "model": "claude-test",
            "max_tokens": 1024,
            "messages": [
                {"role": "user", "content": "Hi"},
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "failed", "is_error": true}]}
            ]
        });
        let out = anthropic_request_to_openai("m", body).unwrap();
        assert!(
            out["messages"][1]["content"]
                .as_str()
                .unwrap()
                .contains("[tool error]")
        );
    }

    #[test]
    fn assistant_tool_use_conversion() {
        let body = json!({
            "model": "claude-test",
            "max_tokens": 1024,
            "messages": [
                {"role": "user", "content": "Hi"},
                {"role": "assistant", "content": [
                    {"type": "text", "text": "Let me read."},
                    {"type": "tool_use", "id": "toolu_9", "name": "Read", "input": {"path": "src/main.rs"}}
                ]}
            ]
        });
        let out = anthropic_request_to_openai("m", body).unwrap();
        let assistant = &out["messages"][1];
        assert_eq!(assistant["content"], "Let me read.");
        assert_eq!(assistant["tool_calls"][0]["id"], "toolu_9");
        let args: serde_json::Value = serde_json::from_str(
            assistant["tool_calls"][0]["function"]["arguments"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(args["path"], "src/main.rs");
    }

    #[test]
    fn missing_max_tokens_rejected() {
        let body = json!({
            "model": "claude-test",
            "messages": [{"role": "user", "content": "Hi"}]
        });
        assert!(anthropic_request_to_openai("m", body).is_err());
    }

    #[test]
    fn missing_messages_rejected() {
        let body = json!({"model": "claude-test", "max_tokens": 10});
        assert!(anthropic_request_to_openai("m", body).is_err());
    }

    #[test]
    fn image_base64_conversion() {
        let body = json!({
            "model": "claude-test",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": [
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo="}}
            ]}]
        });
        let out = anthropic_request_to_openai("m", body).unwrap();
        let url = out["messages"][0]["content"][0]["image_url"]["url"]
            .as_str()
            .unwrap();
        assert!(url.starts_with("data:image/png;base64,"));
    }

    #[test]
    fn invalid_base64_rejected() {
        let body = json!({
            "model": "claude-test",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": [
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "not!valid!!base64"}}
            ]}]
        });
        assert!(anthropic_request_to_openai("m", body).is_err());
    }

    #[test]
    fn unsupported_media_type_rejected() {
        let body = json!({
            "model": "claude-test",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": [
                {"type": "image", "source": {"type": "base64", "media_type": "image/tiff", "data": "AAAA"}}
            ]}]
        });
        assert!(anthropic_request_to_openai("m", body).is_err());
    }

    #[test]
    fn stop_sequences_map_to_stop() {
        let body = json!({
            "model": "claude-test",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "Hi"}],
            "stop_sequences": ["STOP", "END"]
        });
        let out = anthropic_request_to_openai("m", body).unwrap();
        assert_eq!(out["stop"][1], "END");
    }

    #[test]
    fn response_text_conversion() {
        let response = json!({
            "id": "chatcmpl-123",
            "choices": [{"message": {"role": "assistant", "content": "Hello"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 30, "completion_tokens": 12}
        });
        let msg = openai_response_to_anthropic(&response, "nvproxy-anthropic-coding").unwrap();
        assert_eq!(msg["type"], "message");
        assert_eq!(msg["role"], "assistant");
        assert_eq!(msg["model"], "nvproxy-anthropic-coding");
        assert_eq!(msg["content"][0]["type"], "text");
        assert_eq!(msg["content"][0]["text"], "Hello");
        assert_eq!(msg["stop_reason"], "end_turn");
        assert_eq!(msg["usage"]["input_tokens"], 30);
        assert_eq!(msg["usage"]["output_tokens"], 12);
        assert!(msg["id"].as_str().unwrap().starts_with("msg_nvproxy_"));
    }

    #[test]
    fn response_tool_calls_conversion() {
        let response = json!({
            "id": "chatcmpl-9",
            "choices": [{"message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "Read", "arguments": "{\"path\":\"x\"}"}}]
            }, "finish_reason": "tool_calls"}],
            "usage": {"prompt_tokens": 5, "completion_tokens": 3}
        });
        let msg = openai_response_to_anthropic(&response, "m").unwrap();
        assert_eq!(msg["content"][0]["type"], "tool_use");
        assert_eq!(msg["content"][0]["id"], "call_1");
        assert_eq!(msg["content"][0]["name"], "Read");
        assert_eq!(msg["content"][0]["input"]["path"], "x");
        assert_eq!(msg["stop_reason"], "tool_use");
    }

    #[test]
    fn response_invalid_tool_json_falls_back_to_empty() {
        let response = json!({
            "id": "chatcmpl-9",
            "choices": [{"message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{"id": "call_1", "function": {"name": "Read", "arguments": "{not valid json"}}]
            }, "finish_reason": "tool_calls"}]
        });
        let msg = openai_response_to_anthropic(&response, "m").unwrap();
        assert_eq!(msg["content"][0]["input"], json!({}));
    }

    #[test]
    fn stop_reason_mappings() {
        assert_eq!(map_stop_reason("stop"), json!("end_turn"));
        assert_eq!(map_stop_reason("length"), json!("max_tokens"));
        assert_eq!(map_stop_reason("tool_calls"), json!("tool_use"));
        assert_eq!(map_stop_reason("content_filter"), json!("refusal"));
        assert_eq!(map_stop_reason("unknown_thing"), json!("end_turn"));
    }

    #[test]
    fn response_missing_usage_defaults_to_zero() {
        let response = json!({
            "id": "chatcmpl-1",
            "choices": [{"message": {"role": "assistant", "content": "Hi"}, "finish_reason": "stop"}]
        });
        let msg = openai_response_to_anthropic(&response, "m").unwrap();
        assert_eq!(msg["usage"]["input_tokens"], 0);
        assert_eq!(msg["usage"]["output_tokens"], 0);
    }

    // ---- Reasoning → thinking conversion (V2) ----

    #[test]
    fn extract_reasoning_prefers_reasoning_content() {
        let m = json!({ "reasoning_content": "primary", "reasoning": "secondary" });
        assert_eq!(extract_reasoning(&m).unwrap(), "primary");
    }

    #[test]
    fn extract_reasoning_falls_back_to_reasoning() {
        let m = json!({ "reasoning": "only" });
        assert_eq!(extract_reasoning(&m).unwrap(), "only");
    }

    #[test]
    fn extract_reasoning_empty_string_is_absent() {
        let m = json!({ "reasoning_content": "" });
        assert!(extract_reasoning(&m).is_none());
    }

    #[test]
    fn non_stream_reasoning_becomes_thinking_block_first() {
        let response = json!({
            "id": "chatcmpl-1",
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "The answer is 42",
                    "reasoning_content": "Let me compute this."
                },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 10, "completion_tokens": 20 }
        });
        let msg =
            openai_response_to_anthropic_with_mode(&response, "m", ReasoningMode::ThinkingBlocks)
                .unwrap();
        let content = msg["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["type"], json!("thinking"));
        assert_eq!(content[0]["thinking"], json!("Let me compute this."));
        assert_eq!(content[1]["type"], json!("text"));
        assert_eq!(content[1]["text"], json!("The answer is 42"));
        // No fabricated signature field.
        assert!(content[0].get("signature").is_none());
    }

    #[test]
    fn non_stream_reasoning_only_preserves_thinking_block() {
        let response = json!({
            "id": "chatcmpl-1",
            "choices": [{
                "message": { "role": "assistant", "content": null, "reasoning_content": "burning budget" },
                "finish_reason": "length"
            }]
        });
        let msg =
            openai_response_to_anthropic_with_mode(&response, "m", ReasoningMode::ThinkingBlocks)
                .unwrap();
        let content = msg["content"].as_array().unwrap();
        // Not an empty array: the reasoning is preserved.
        assert!(!content.is_empty());
        assert_eq!(content[0]["type"], json!("thinking"));
        assert_eq!(msg["stop_reason"], json!("max_tokens"));
    }

    #[test]
    fn non_stream_reasoning_text_fallback_mode() {
        let response = json!({
            "id": "chatcmpl-1",
            "choices": [{
                "message": { "role": "assistant", "content": "ans", "reasoning_content": "why" },
                "finish_reason": "stop"
            }]
        });
        let msg =
            openai_response_to_anthropic_with_mode(&response, "m", ReasoningMode::TextFallback)
                .unwrap();
        let content = msg["content"].as_array().unwrap();
        assert_eq!(content[0]["type"], json!("text"));
        assert_eq!(content[0]["text"], json!("why"));
    }

    #[test]
    fn non_stream_reasoning_omit_mode_drops_it() {
        let response = json!({
            "id": "chatcmpl-1",
            "choices": [{
                "message": { "role": "assistant", "content": "ans", "reasoning_content": "secret" },
                "finish_reason": "stop"
            }]
        });
        let msg =
            openai_response_to_anthropic_with_mode(&response, "m", ReasoningMode::OmitWithWarning)
                .unwrap();
        let content = msg["content"].as_array().unwrap();
        assert_eq!(content.len(), 1);
        assert_eq!(content[0]["type"], json!("text"));
        assert!(!msg.to_string().contains("secret"));
    }

    #[test]
    fn reasoning_before_tool_calls_preserves_order() {
        let response = json!({
            "id": "chatcmpl-1",
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "reasoning_content": "I should call the tool",
                    "tool_calls": [{ "id": "c1", "type": "function", "function": { "name": "f", "arguments": "{}" } }]
                },
                "finish_reason": "tool_calls"
            }]
        });
        let msg =
            openai_response_to_anthropic_with_mode(&response, "m", ReasoningMode::ThinkingBlocks)
                .unwrap();
        let content = msg["content"].as_array().unwrap();
        assert_eq!(content[0]["type"], json!("thinking"));
        assert_eq!(content[1]["type"], json!("tool_use"));
        assert_eq!(msg["stop_reason"], json!("tool_use"));
    }
}
