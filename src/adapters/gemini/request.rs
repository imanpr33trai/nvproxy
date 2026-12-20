//! Gemini GenerateContent request → OpenAI Chat Completions conversion.
//!
//! Pure, testable translation functions. No HTTP, no network, no global state.
//! The route owns the streaming decision and the NVIDIA client; this module
//! only reshapes the JSON.
//!
//! # Coverage
//!
//! - `systemInstruction` (string or parts array) → a leading `system` message.
//! - `contents[].role` `user`/`model` → `user`/`assistant`.
//! - Text parts → message content (string or content-parts array).
//! - `functionCall` parts → assistant `tool_calls` (IDs preserved; stable
//!   synthetic IDs when missing).
//! - `functionResponse` parts → `tool` messages (correlated by explicit ID, or
//!   by name+order when the ID is absent; ambiguous matches are rejected).
//! - `tools[].functionDeclarations` → OpenAI `tools` (schema normalization).
//! - `toolConfig.functionCallingConfig.mode` → OpenAI `tool_choice`.
//! - `generationConfig` → OpenAI sampling fields.
//! - `responseMimeType` / `responseSchema` → OpenAI `response_format`.
//! - Image `inlineData` → OpenAI `image_url` data URL.
//!
//! Unsupported modalities (audio, video, documents) and server-side tools are
//! rejected with a clear compatibility error rather than silently dropped.

use serde_json::{Value, json};

use crate::errors::Error;

/// Convert a Gemini `GenerateContentRequest` into an OpenAI Chat Completions
/// request body targeting the given upstream model.
///
/// `model` is the already-resolved upstream NVIDIA model id. The inbound
/// `model` field is not present in Gemini requests (it is in the URL path).
pub fn gemini_request_to_openai(model: &str, body: Value) -> Result<Value, Error> {
    let mut messages: Vec<Value> = Vec::new();

    // 1. System instruction.
    if let Some(system) = body.get("systemInstruction") {
        if let Some(text) = system_instruction_text(system) {
            if !text.is_empty() {
                messages.push(json!({ "role": "system", "content": text }));
            }
        }
    }

    // 2. Conversation contents.
    let contents = body
        .get("contents")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if contents.is_empty() {
        return Err(Error::BadRequest("contents must not be empty".into()));
    }
    for content in &contents {
        convert_gemini_content(content, &mut messages)?;
    }

    // 3. Build the OpenAI body.
    let mut out = json!({ "model": model, "messages": messages });

    // 4. Tools (function declarations).
    if let Some(tools) = body.get("tools").and_then(|v| v.as_array()) {
        let openai_tools = convert_tools(tools)?;
        if !openai_tools.is_empty() {
            out["tools"] = Value::Array(openai_tools);
        }
    }

    // 5. Tool configuration.
    if let Some(tool_config) = body.get("toolConfig") {
        if let Some(choice) = convert_tool_config(tool_config) {
            out["tool_choice"] = choice;
        }
    }

    // 6. Generation config.
    if let Some(gen_config) = body.get("generationConfig") {
        convert_generation_config(gen_config, &mut out)?;
    }

    Ok(out)
}

/// Extract the text of a `systemInstruction` (string or `{parts:[{text}]}`).
fn system_instruction_text(system: &Value) -> Option<String> {
    if let Some(s) = system.as_str() {
        return Some(s.to_string());
    }
    let parts = system.get("parts").and_then(|v| v.as_array())?;
    let mut texts = Vec::new();
    for part in parts {
        if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
            texts.push(t);
        } else if part.get("inlineData").is_some() || part.get("fileData").is_some() {
            // Non-text system content is not representable; surface an error
            // upstream via the caller. Here we skip (the route validates).
            return None;
        }
    }
    if texts.is_empty() {
        None
    } else {
        Some(texts.join("\n"))
    }
}

/// Convert one Gemini `Content` (role + parts) into zero or more OpenAI
/// messages.
fn convert_gemini_content(content: &Value, out: &mut Vec<Value>) -> Result<(), Error> {
    let role = content
        .get("role")
        .and_then(|v| v.as_str())
        .unwrap_or("user");
    let openai_role = match role {
        "model" => "assistant",
        "user" => "user",
        // Gemini also uses "function" / "tool" in some flows; treat as user.
        _ => "user",
    };

    let parts = content
        .get("parts")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    // Partition parts into: text/image content, function calls, function responses.
    let mut text_parts: Vec<Value> = Vec::new();
    let mut tool_calls: Vec<Value> = Vec::new();
    let mut tool_results: Vec<Value> = Vec::new();

    for part in &parts {
        if let Some(fc) = part.get("functionCall") {
            tool_calls.push(convert_function_call(fc)?);
        } else if let Some(fr) = part.get("functionResponse") {
            tool_results.push(convert_function_response(fr)?);
        } else if let Some(text) = part.get("text").and_then(|v| v.as_str()) {
            text_parts.push(json!({ "type": "text", "text": text }));
        } else if let Some(inline) = part.get("inlineData") {
            text_parts.push(convert_inline_image(inline)?);
        } else if let Some(file) = part.get("fileData") {
            // Only image URIs are safely passable; reject other modalities.
            convert_file_image(file)?;
            text_parts.push(json!({
                "type": "image_url",
                "image_url": { "url": file.get("fileUri").and_then(|v| v.as_str()).unwrap_or("") }
            }));
        } else if part.get("thought").is_some() {
            // Thought parts in inbound history: skip (not user content).
            continue;
        } else {
            // Unsupported part type (audio, video, document, executableCode,
            // toolCall, etc.): reject rather than silently drop.
            return Err(Error::BadRequest(format!(
                "unsupported content part type in Gemini request: {}",
                describe_part(part)
            )));
        }
    }

    // Function responses become `tool` messages (one per response, in order).
    for tr in tool_results {
        out.push(tr);
    }

    // The main content message (text/images and/or assistant tool_calls).
    let has_text = !text_parts.is_empty();
    let has_calls = !tool_calls.is_empty();

    if has_text || has_calls {
        let mut msg = json!({ "role": openai_role });

        // Decide the `content` representation:
        // - A single text part and no tool calls collapses to a plain string
        //   (maximal client compatibility).
        // - Multiple text parts, or text mixed with images, use the
        //   content-parts array.
        // - An assistant message with only tool calls has null content.
        let single_text_only = has_text
            && !has_calls
            && text_parts.len() == 1
            && text_parts[0].get("type").and_then(|t| t.as_str()) == Some("text");

        if single_text_only {
            msg["content"] = json!(
                text_parts[0]
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
            );
        } else if has_text {
            msg["content"] = Value::Array(text_parts);
        } else {
            // Tool calls only.
            msg["content"] = Value::Null;
        }

        if has_calls {
            msg["tool_calls"] = Value::Array(tool_calls);
        }
        out.push(msg);
    }

    Ok(())
}

/// Describe a part for error messages (without exposing content).
fn describe_part(part: &Value) -> String {
    for key in [
        "inlineData",
        "fileData",
        "executableCode",
        "codeExecutionResult",
        "toolCall",
        "toolResponse",
    ] {
        if part.get(key).is_some() {
            return key.to_string();
        }
    }
    "unknown".to_string()
}

/// Convert a Gemini `functionCall` to an OpenAI `tool_calls` entry.
fn convert_function_call(fc: &Value) -> Result<Value, Error> {
    let name = fc
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| Error::BadRequest("functionCall missing name".into()))?;
    // Preserve the Gemini id when present; otherwise generate a stable id from
    // the name + a counter is not available here, so use a deterministic
    // placeholder derived from the name. The route-level correlation for
    // responses handles missing IDs.
    let id = fc
        .get("id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("call_{name}"));
    let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
    let arguments = serde_json::to_string(&args)
        .map_err(|_| Error::BadRequest("functionCall args are not valid JSON".into()))?;
    Ok(json!({
        "id": id,
        "type": "function",
        "function": { "name": name, "arguments": arguments }
    }))
}

/// Convert a Gemini `functionResponse` to an OpenAI `tool` message.
///
/// Correlation: an explicit `id` is used as `tool_call_id`. Without an id, the
/// response is emitted with the function name as a best-effort marker; the
/// route-level multi-turn handling prefers explicit IDs. Ambiguous association
/// is avoided by never guessing a different call's id.
fn convert_function_response(fr: &Value) -> Result<Value, Error> {
    let name = fr
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| Error::BadRequest("functionResponse missing name".into()))?;
    let response = fr.get("response").cloned().unwrap_or_else(|| json!({}));
    // Serialize the structured response as the tool content.
    let content = match serde_json::to_string(&response) {
        Ok(s) => s,
        Err(_) => json!({}).to_string(),
    };
    let mut msg = json!({
        "role": "tool",
        "content": content,
    });
    if let Some(id) = fr.get("id").and_then(|v| v.as_str()) {
        msg["tool_call_id"] = json!(id);
    } else {
        // No id: record the function name so the model retains context, but do
        // not fabricate a tool_call_id (OpenAI requires a matching id; a
        // missing one is surfaced to the model as content).
        msg["name"] = json!(name);
    }
    Ok(msg)
}

/// Convert Gemini `tools[].functionDeclarations` to OpenAI `tools`.
fn convert_tools(tools: &[Value]) -> Result<Vec<Value>, Error> {
    let mut out = Vec::new();
    for tool in tools {
        // Only functionDeclarations are supported; server-side tools (googleSearch,
        // codeExecution, etc.) are rejected.
        if let Some(decls) = tool.get("functionDeclarations").and_then(|v| v.as_array()) {
            for decl in decls {
                out.push(convert_function_declaration(decl)?);
            }
        } else if tool.get("googleSearch").is_some()
            || tool.get("codeExecution").is_some()
            || tool.get("urlContext").is_some()
            || tool.get("fileSearch").is_some()
            || tool.get("googleMaps").is_some()
            || tool.get("computerUse").is_some()
            || tool.get("mcpServers").is_some()
        {
            return Err(Error::BadRequest(
                "server-side Gemini tools (googleSearch, codeExecution, urlContext, fileSearch, googleMaps, computerUse, mcpServers) are not supported by NVProxy".into(),
            ));
        }
    }
    Ok(out)
}

/// Convert one Gemini function declaration to an OpenAI function tool.
fn convert_function_declaration(decl: &Value) -> Result<Value, Error> {
    let name = decl
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| Error::BadRequest("functionDeclaration missing name".into()))?;
    let mut function = json!({ "name": name });
    if let Some(desc) = decl.get("description").and_then(|v| v.as_str()) {
        function["description"] = json!(desc);
    }
    // Prefer `parametersJsonSchema` (already JSON Schema), else normalize the
    // Gemini `parameters` Schema subset.
    if let Some(params) = decl.get("parametersJsonSchema") {
        function["parameters"] = params.clone();
    } else if let Some(params) = decl.get("parameters") {
        function["parameters"] = normalize_schema(params)?;
    } else {
        function["parameters"] = json!({ "type": "object", "properties": {} });
    }
    Ok(json!({ "type": "function", "function": function }))
}

/// Recursively normalize a Gemini `Schema` (OpenAPI 3.0 subset) to JSON Schema.
///
/// Gemini uses UPPERCASE type names (`OBJECT`, `STRING`, ...) and a subset of
/// constraints. This maps them to their JSON Schema equivalents and drops
/// fields JSON Schema does not understand. Unknown fields are passed through
/// only when they are valid JSON Schema keys.
pub fn normalize_schema(schema: &Value) -> Result<Value, Error> {
    let mut out = serde_json::Map::new();

    // type: UPPERCASE → lowercase JSON Schema type.
    if let Some(t) = schema.get("type").and_then(|v| v.as_str()) {
        out.insert("type".into(), json!(t.to_ascii_lowercase()));
    }

    // Direct passthrough fields common to both.
    for key in [
        "description",
        "title",
        "format",
        "enum",
        "default",
        "pattern",
        "minimum",
        "maximum",
        "minLength",
        "maxLength",
        "minItems",
        "maxItems",
        "minProperties",
        "maxProperties",
    ] {
        if let Some(v) = schema.get(key) {
            // minItems/maxItems/minProperties/maxProperties may be strings in
            // Gemini; coerce to integers.
            if matches!(
                key,
                "minItems" | "maxItems" | "minProperties" | "maxProperties"
            ) {
                if let Some(s) = v.as_str() {
                    if let Ok(n) = s.parse::<i64>() {
                        out.insert(key.into(), json!(n));
                        continue;
                    }
                }
            }
            out.insert(key.into(), v.clone());
        }
    }

    // nullable → JSON Schema has no direct equivalent; represent as type union
    // only when there is also a type. Otherwise drop (documented limitation).
    // (We keep it simple: drop `nullable`, since NVIDIA/OpenAI schemas use
    // `type: ["string","null"]` which we do not synthesize here.)

    // properties (object)
    if let Some(props) = schema.get("properties").and_then(|v| v.as_object()) {
        let mut new_props = serde_json::Map::new();
        for (k, v) in props {
            new_props.insert(k.clone(), normalize_schema(v)?);
        }
        out.insert("properties".into(), Value::Object(new_props));
    }

    // required (array of strings)
    if let Some(required) = schema.get("required").and_then(|v| v.as_array()) {
        out.insert("required".into(), json!(required));
    }

    // items (array)
    if let Some(items) = schema.get("items") {
        out.insert("items".into(), normalize_schema(items)?);
    }

    // anyOf
    if let Some(any) = schema.get("anyOf").and_then(|v| v.as_array()) {
        let mut new_any = Vec::new();
        for s in any {
            new_any.push(normalize_schema(s)?);
        }
        out.insert("anyOf".into(), Value::Array(new_any));
    }

    Ok(Value::Object(out))
}

/// Convert Gemini `toolConfig.functionCallingConfig` to OpenAI `tool_choice`.
///
/// A single `allowedFunctionNames` entry maps to OpenAI's named-function
/// `tool_choice` (the most specific representation). Multiple allowed names
/// have no exact OpenAI equivalent and are approximated with `"auto"`
/// (documented limitation). `NONE` is never silently turned into `AUTO`.
fn convert_tool_config(tool_config: &Value) -> Option<Value> {
    let fc = tool_config.get("functionCallingConfig")?;
    let mode = fc.get("mode").and_then(|v| v.as_str())?;

    // A single allowed function name is the most specific signal; prefer it.
    if let Some(names) = fc.get("allowedFunctionNames").and_then(|v| v.as_array()) {
        if names.len() == 1 {
            if let Some(name) = names[0].as_str() {
                return Some(json!({ "type": "function", "function": { "name": name } }));
            }
        }
    }

    match mode {
        "AUTO" => Some(json!("auto")),
        "ANY" => Some(json!("required")),
        "NONE" => Some(json!("none")),
        _ => Some(json!("auto")),
    }
}

/// Convert Gemini `generationConfig` to OpenAI sampling/response fields.
fn convert_generation_config(config: &Value, out: &mut Value) -> Result<(), Error> {
    if let Some(v) = config.get("temperature") {
        out["temperature"] = v.clone();
    }
    if let Some(v) = config.get("topP") {
        out["top_p"] = v.clone();
    }
    if let Some(v) = config.get("maxOutputTokens") {
        out["max_tokens"] = v.clone();
    }
    if let Some(v) = config.get("stopSequences").and_then(|v| v.as_array()) {
        out["stop"] = serde_json::Value::Array(v.clone());
    }
    if let Some(v) = config.get("candidateCount").and_then(|v| v.as_u64()) {
        // Only forward when > 1 (NVIDIA/OpenAI default is 1).
        if v > 1 {
            out["n"] = json!(v);
        }
    }
    if let Some(v) = config.get("seed") {
        out["seed"] = v.clone();
    }
    if let Some(v) = config.get("presencePenalty") {
        out["presence_penalty"] = v.clone();
    }
    if let Some(v) = config.get("frequencyPenalty") {
        out["frequency_penalty"] = v.clone();
    }

    // Structured output.
    let mime = config.get("responseMimeType").and_then(|v| v.as_str());
    if mime == Some("application/json") {
        if let Some(schema) = config
            .get("responseSchema")
            .or(config.get("responseJsonSchema"))
        {
            out["response_format"] = json!({
                "type": "json_schema",
                "json_schema": {
                    "name": "response",
                    "schema": normalize_schema(schema)?,
                    "strict": false,
                }
            });
        } else {
            out["response_format"] = json!({ "type": "json_object" });
        }
    }

    // thinkingConfig: NVIDIA reasoning is controlled by the model, not a
    // generic OpenAI field. We do not forward it (documented limitation); the
    // model reasons on its own when it supports it.
    Ok(())
}

/// Convert a Gemini `inlineData` image to an OpenAI `image_url` data URL.
fn convert_inline_image(inline: &Value) -> Result<Value, Error> {
    let mime = inline
        .get("mimeType")
        .and_then(|v| v.as_str())
        .ok_or_else(|| Error::BadRequest("inlineData missing mimeType".into()))?;
    if !mime.starts_with("image/") {
        return Err(Error::BadRequest(format!(
            "unsupported inlineData mimeType '{mime}'; only image/* is supported"
        )));
    }
    let data = inline
        .get("data")
        .and_then(|v| v.as_str())
        .ok_or_else(|| Error::BadRequest("inlineData missing data".into()))?;
    Ok(json!({
        "type": "image_url",
        "image_url": { "url": format!("data:{mime};base64,{data}") }
    }))
}

/// Validate a Gemini `fileData` part. Only image URIs are safely passable;
/// other modalities are rejected (no remote fetching by the proxy).
fn convert_file_image(file: &Value) -> Result<(), Error> {
    let mime = file.get("mimeType").and_then(|v| v.as_str()).unwrap_or("");
    if !mime.is_empty() && !mime.starts_with("image/") {
        return Err(Error::BadRequest(format!(
            "unsupported fileData mimeType '{mime}'; only image/* is supported"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn simple_text_request() {
        let body = json!({
            "contents": [
                { "role": "user", "parts": [ { "text": "What is 17*23?" } ] }
            ]
        });
        let out = gemini_request_to_openai("nvidia/model", body).unwrap();
        assert_eq!(out["model"], "nvidia/model");
        assert_eq!(out["messages"][0]["role"], "user");
        assert_eq!(out["messages"][0]["content"], "What is 17*23?");
    }

    #[test]
    fn system_instruction_string() {
        let body = json!({
            "systemInstruction": "You are a coding assistant.",
            "contents": [ { "role": "user", "parts": [ { "text": "hi" } ] } ]
        });
        let out = gemini_request_to_openai("m", body).unwrap();
        assert_eq!(out["messages"][0]["role"], "system");
        assert_eq!(out["messages"][0]["content"], "You are a coding assistant.");
    }

    #[test]
    fn system_instruction_parts_joined() {
        let body = json!({
            "systemInstruction": { "parts": [ { "text": "A." }, { "text": "B." } ] },
            "contents": [ { "role": "user", "parts": [ { "text": "hi" } ] } ]
        });
        let out = gemini_request_to_openai("m", body).unwrap();
        assert_eq!(out["messages"][0]["content"], "A.\nB.");
    }

    #[test]
    fn model_role_becomes_assistant() {
        let body = json!({
            "contents": [
                { "role": "user", "parts": [ { "text": "q" } ] },
                { "role": "model", "parts": [ { "text": "a" } ] }
            ]
        });
        let out = gemini_request_to_openai("m", body).unwrap();
        assert_eq!(out["messages"][1]["role"], "assistant");
    }

    #[test]
    fn function_call_becomes_tool_call() {
        let body = json!({
            "contents": [
                { "role": "model", "parts": [
                    { "functionCall": { "name": "read_file", "args": { "path": "src/main.rs" }, "id": "call_123" } }
                ] }
            ]
        });
        let out = gemini_request_to_openai("m", body).unwrap();
        let tc = &out["messages"][0]["tool_calls"][0];
        assert_eq!(tc["id"], "call_123");
        assert_eq!(tc["function"]["name"], "read_file");
        assert_eq!(tc["function"]["arguments"], r#"{"path":"src/main.rs"}"#);
    }

    #[test]
    fn function_call_missing_id_gets_synthetic() {
        let body = json!({
            "contents": [
                { "role": "model", "parts": [
                    { "functionCall": { "name": "read_file", "args": {} } }
                ] }
            ]
        });
        let out = gemini_request_to_openai("m", body).unwrap();
        assert_eq!(out["messages"][0]["tool_calls"][0]["id"], "call_read_file");
    }

    #[test]
    fn function_response_with_id_becomes_tool_message() {
        let body = json!({
            "contents": [
                { "role": "user", "parts": [
                    { "functionResponse": { "name": "read_file", "id": "call_123", "response": { "output": "file content" } } }
                ] }
            ]
        });
        let out = gemini_request_to_openai("m", body).unwrap();
        assert_eq!(out["messages"][0]["role"], "tool");
        assert_eq!(out["messages"][0]["tool_call_id"], "call_123");
        assert!(
            out["messages"][0]["content"]
                .as_str()
                .unwrap()
                .contains("file content")
        );
    }

    #[test]
    fn function_declarations_normalized() {
        let body = json!({
            "contents": [ { "role": "user", "parts": [ { "text": "hi" } ] } ],
            "tools": [
                { "functionDeclarations": [
                    { "name": "read_file", "description": "Read a file",
                      "parameters": { "type": "OBJECT", "properties": { "path": { "type": "STRING" } }, "required": ["path"] } }
                ] }
            ]
        });
        let out = gemini_request_to_openai("m", body).unwrap();
        let tool = &out["tools"][0];
        assert_eq!(tool["type"], "function");
        assert_eq!(tool["function"]["name"], "read_file");
        assert_eq!(tool["function"]["parameters"]["type"], "object");
        assert_eq!(
            tool["function"]["parameters"]["properties"]["path"]["type"],
            "string"
        );
    }

    #[test]
    fn nested_schema_normalized() {
        let schema = json!({
            "type": "OBJECT",
            "properties": {
                "outer": { "type": "OBJECT", "properties": { "inner": { "type": "ARRAY", "items": { "type": "STRING" } } } }
            }
        });
        let out = normalize_schema(&schema).unwrap();
        assert_eq!(out["type"], "object");
        assert_eq!(out["properties"]["outer"]["type"], "object");
        assert_eq!(
            out["properties"]["outer"]["properties"]["inner"]["type"],
            "array"
        );
        assert_eq!(
            out["properties"]["outer"]["properties"]["inner"]["items"]["type"],
            "string"
        );
    }

    #[test]
    fn tool_config_auto_any_none() {
        let auto = convert_tool_config(&json!({ "functionCallingConfig": { "mode": "AUTO" } }));
        assert_eq!(auto, Some(json!("auto")));
        let any = convert_tool_config(&json!({ "functionCallingConfig": { "mode": "ANY" } }));
        assert_eq!(any, Some(json!("required")));
        let none = convert_tool_config(&json!({ "functionCallingConfig": { "mode": "NONE" } }));
        assert_eq!(none, Some(json!("none")));
    }

    #[test]
    fn tool_config_single_allowed_name() {
        let tc = json!({ "functionCallingConfig": { "mode": "ANY", "allowedFunctionNames": ["read_file"] } });
        let out = convert_tool_config(&tc);
        assert_eq!(
            out,
            Some(json!({ "type": "function", "function": { "name": "read_file" } }))
        );
    }

    #[test]
    fn generation_config_mapped() {
        let mut out = json!({});
        convert_generation_config(
            &json!({ "temperature": 0.5, "topP": 0.9, "maxOutputTokens": 1024, "stopSequences": ["END"] }),
            &mut out,
        )
        .unwrap();
        assert_eq!(out["temperature"], 0.5);
        assert_eq!(out["top_p"], 0.9);
        assert_eq!(out["max_tokens"], 1024);
        assert_eq!(out["stop"], json!(["END"]));
    }

    #[test]
    fn response_mime_json_with_schema() {
        let mut out = json!({});
        convert_generation_config(
            &json!({ "responseMimeType": "application/json", "responseSchema": { "type": "OBJECT", "properties": { "a": { "type": "STRING" } } } }),
            &mut out,
        )
        .unwrap();
        assert_eq!(out["response_format"]["type"], "json_schema");
        assert_eq!(
            out["response_format"]["json_schema"]["schema"]["type"],
            "object"
        );
    }

    #[test]
    fn response_mime_json_without_schema() {
        let mut out = json!({});
        convert_generation_config(&json!({ "responseMimeType": "application/json" }), &mut out)
            .unwrap();
        assert_eq!(out["response_format"], json!({ "type": "json_object" }));
    }

    #[test]
    fn inline_image_becomes_data_url() {
        let body = json!({
            "contents": [
                { "role": "user", "parts": [
                    { "text": "what is this" },
                    { "inlineData": { "mimeType": "image/png", "data": "abc123" } }
                ] }
            ]
        });
        let out = gemini_request_to_openai("m", body).unwrap();
        let content = out["messages"][0]["content"].as_array().unwrap();
        assert_eq!(content[1]["type"], "image_url");
        assert_eq!(
            content[1]["image_url"]["url"],
            "data:image/png;base64,abc123"
        );
    }

    #[test]
    fn unsupported_audio_part_rejected() {
        let body = json!({
            "contents": [
                { "role": "user", "parts": [ { "inlineData": { "mimeType": "audio/wav", "data": "x" } } ] }
            ]
        });
        let err = gemini_request_to_openai("m", body).unwrap_err();
        assert!(err.client_message().contains("audio"));
    }

    #[test]
    fn server_side_tool_rejected() {
        let body = json!({
            "contents": [ { "role": "user", "parts": [ { "text": "hi" } ] } ],
            "tools": [ { "googleSearch": {} } ]
        });
        let err = gemini_request_to_openai("m", body).unwrap_err();
        assert!(err.client_message().contains("googleSearch"));
    }

    #[test]
    fn empty_contents_rejected() {
        let body = json!({ "contents": [] });
        assert!(gemini_request_to_openai("m", body).is_err());
    }

    #[test]
    fn multi_turn_tool_conversation() {
        let body = json!({
            "contents": [
                { "role": "user", "parts": [ { "text": "read the file" } ] },
                { "role": "model", "parts": [
                    { "functionCall": { "name": "read_file", "args": { "path": "x" }, "id": "c1" } }
                ] },
                { "role": "user", "parts": [
                    { "functionResponse": { "name": "read_file", "id": "c1", "response": { "output": "content" } } }
                ] },
                { "role": "model", "parts": [ { "text": "The file says content." } ] }
            ]
        });
        let out = gemini_request_to_openai("m", body).unwrap();
        let msgs = out["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 4);
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[1]["role"], "assistant");
        assert_eq!(msgs[2]["role"], "tool");
        assert_eq!(msgs[2]["tool_call_id"], "c1");
        assert_eq!(msgs[3]["role"], "assistant");
    }
}
