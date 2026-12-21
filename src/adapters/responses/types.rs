//! Typed representations for the OpenAI Responses API surface nvproxy bridges.
//!
//! These types model only the parts of the Responses protocol nvproxy actually
//! translates (per the Codex compatibility research). They are used at protocol
//! boundaries; the upstream Chat Completions body stays a `serde_json::Value`
//! so extension fields survive. Unknown inbound Responses fields are ignored by
//! serde (the request is deserialized leniently), never rejected.

use serde_json::Value;

/// A parsed Responses `input` item.
///
/// Only the item shapes nvproxy can translate are represented; anything else
/// (hosted-tool calls, item references, etc.) is surfaced as [`InputItem::Other`]
/// so the caller can reject it explicitly rather than silently dropping it.
#[derive(Debug, Clone)]
pub enum InputItem {
    /// A message item: `{ type: "message", role, content: [...] }`.
    Message {
        role: String,
        content: Vec<ContentPart>,
    },
    /// A plain assistant/user text convenience item: `{ type: "text", text }`.
    Text { text: String },
    /// A function call: `{ type: "function_call", call_id, name, arguments }`.
    FunctionCall {
        call_id: String,
        name: String,
        arguments: String,
    },
    /// A function result: `{ type: "function_call_output", call_id, output }`.
    FunctionCallOutput { call_id: String, output: String },
    /// A reasoning item. nvproxy drops these on request (never fabricates
    /// `encrypted_content`); they are parsed only so they can be skipped.
    Reasoning,
    /// Any other/untranslatable item (hosted tools, item_reference, ...).
    Other(String),
}

/// A content part inside a message item.
#[derive(Debug, Clone)]
pub enum ContentPart {
    /// `{ type: "input_text" | "output_text" | "text", text }`.
    Text(String),
    /// `{ type: "input_image", image_url | file_id }`.
    Image {
        image_url: Option<String>,
        file_id: Option<String>,
    },
    /// Any other/untranslatable part (input_file, audio, video, ...).
    Other(String),
}

/// The subset of a Responses create request nvproxy consumes.
#[derive(Debug, Clone, Default)]
pub struct ResponsesRequest {
    /// Requested model slug (resolved before use).
    pub model: String,
    /// Top-level `instructions` (Codex does not send this; other clients might).
    pub instructions: Option<String>,
    /// The input items in order.
    pub input: Vec<InputItem>,
    /// Function tool definitions (Responses shape), already validated.
    pub tools: Vec<Value>,
    /// `tool_choice` as a raw JSON value (string or object).
    pub tool_choice: Option<Value>,
    /// `parallel_tool_calls`.
    pub parallel_tool_calls: Option<bool>,
    /// `max_output_tokens`.
    pub max_output_tokens: Option<u64>,
    /// `temperature`.
    pub temperature: Option<f64>,
    /// `top_p`.
    pub top_p: Option<f64>,
    /// Whether streaming was requested.
    pub stream: bool,
    /// `reasoning.effort` if present (mapped only when the provider supports it).
    pub reasoning_effort: Option<String>,
    /// `text.format` if present (json_schema → response_format).
    pub text_format: Option<Value>,
    /// `previous_response_id`, if present. nvproxy is stateless; this is an
    /// explicit error rather than silently ignored.
    pub previous_response_id: Option<String>,
    /// Number of non-function (hosted/built-in) tools skipped during parsing.
    /// Recorded for observability; these are never bridged to NVIDIA.
    pub skipped_tools: usize,
}

impl ResponsesRequest {
    /// Parse a raw Responses create-request body into the typed subset.
    ///
    /// Returns an error only for genuinely untranslatable inputs (e.g. a
    /// `previous_response_id` on the stateless HTTP path, or an unsupported
    /// input item). Unknown/irrelevant fields are ignored.
    pub fn parse(value: &Value) -> Result<Self, crate::errors::Error> {
        use crate::errors::Error;

        let model = value
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();

        // Stateless path: reject stored-response continuation explicitly.
        if let Some(prev) = value.get("previous_response_id").and_then(|v| v.as_str()) {
            if !prev.is_empty() {
                return Err(Error::BadRequest(
                    "previous_response_id is not supported: nvproxy is stateless and replays the full input on every turn".into(),
                ));
            }
        }

        let instructions = value
            .get("instructions")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty());

        let input = parse_input(value.get("input"))?;

        // Tools: only the `function` subset is translatable to NVIDIA Chat
        // Completions. Codex sends its own built-in tools (e.g. `namespace`
        // message/multi-agent tools) and clients may send hosted tools
        // (`web_search`, `file_search`, ...). These are executed by the client
        // or an upstream service nvproxy does not provide, so they are SKIPPED
        // rather than rejected — rejecting them would break Codex, whose standard
        // toolset includes built-in tools alongside the function tools it needs
        // bridged. Skipped tools are never advertised as available.
        let mut tools = Vec::new();
        let mut skipped_tools = 0usize;
        if let Some(arr) = value.get("tools").and_then(|v| v.as_array()) {
            for tool in arr {
                match tool.get("type").and_then(|v| v.as_str()) {
                    Some("function") => tools.push(tool.clone()),
                    Some(_) => skipped_tools += 1,
                    // A tool with no type is malformed; skip it defensively
                    // rather than failing the whole request.
                    None => skipped_tools += 1,
                }
            }
        }

        let tool_choice = value.get("tool_choice").cloned().filter(|v| !v.is_null());
        let parallel_tool_calls = value.get("parallel_tool_calls").and_then(|v| v.as_bool());
        let max_output_tokens = value.get("max_output_tokens").and_then(|v| v.as_u64());
        let temperature = value.get("temperature").and_then(|v| v.as_f64());
        let top_p = value.get("top_p").and_then(|v| v.as_f64());
        let stream = value
            .get("stream")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let reasoning_effort = value
            .get("reasoning")
            .and_then(|r| r.get("effort"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        let text_format = value
            .get("text")
            .and_then(|t| t.get("format"))
            .cloned()
            .filter(|v| !v.is_null());

        Ok(Self {
            model,
            instructions,
            input,
            tools,
            tool_choice,
            parallel_tool_calls,
            max_output_tokens,
            temperature,
            top_p,
            stream,
            reasoning_effort,
            text_format,
            previous_response_id: None,
            skipped_tools,
        })
    }
}

/// Parse the `input` field (a string or an array of items).
fn parse_input(input: Option<&Value>) -> Result<Vec<InputItem>, crate::errors::Error> {
    use crate::errors::Error;

    let Some(input) = input else {
        return Err(Error::BadRequest("input is required".into()));
    };

    // String form: a single user message.
    if let Some(text) = input.as_str() {
        return Ok(vec![InputItem::Message {
            role: "user".to_string(),
            content: vec![ContentPart::Text(text.to_string())],
        }]);
    }

    let Some(arr) = input.as_array() else {
        return Err(Error::BadRequest(
            "input must be a string or an array of items".into(),
        ));
    };

    let mut items = Vec::with_capacity(arr.len());
    for raw in arr {
        items.push(parse_input_item(raw)?);
    }
    Ok(items)
}

/// Parse a single input item.
fn parse_input_item(raw: &Value) -> Result<InputItem, crate::errors::Error> {
    let item_type = raw.get("type").and_then(|v| v.as_str()).unwrap_or("");

    // A bare `{ role, content }` message (no explicit type) is also accepted.
    if item_type.is_empty() || item_type == "message" {
        let role = raw
            .get("role")
            .and_then(|v| v.as_str())
            .unwrap_or("user")
            .to_string();
        let content = parse_content(raw.get("content"))?;
        return Ok(InputItem::Message { role, content });
    }

    match item_type {
        "text" => {
            let text = raw
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            Ok(InputItem::Text { text })
        }
        "function_call" => {
            let call_id = raw
                .get("call_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let name = raw
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let arguments = raw
                .get("arguments")
                .and_then(|v| v.as_str())
                .unwrap_or("{}")
                .to_string();
            Ok(InputItem::FunctionCall {
                call_id,
                name,
                arguments,
            })
        }
        "function_call_output" => {
            let call_id = raw
                .get("call_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let output = parse_output_payload(raw.get("output"));
            Ok(InputItem::FunctionCallOutput { call_id, output })
        }
        "reasoning" => Ok(InputItem::Reasoning),
        other => Err(crate::errors::Error::BadRequest(format!(
            "unsupported input item type '{other}'"
        ))),
    }
}

/// Parse a message `content` field (string or array of parts).
fn parse_content(content: Option<&Value>) -> Result<Vec<ContentPart>, crate::errors::Error> {
    use crate::errors::Error;

    let Some(content) = content else {
        return Ok(Vec::new());
    };

    if let Some(text) = content.as_str() {
        return Ok(vec![ContentPart::Text(text.to_string())]);
    }

    let Some(arr) = content.as_array() else {
        return Err(Error::BadRequest(
            "message content must be a string or an array of parts".into(),
        ));
    };

    let mut parts = Vec::with_capacity(arr.len());
    for raw in arr {
        parts.push(parse_content_part(raw)?);
    }
    Ok(parts)
}

/// Parse a single content part.
fn parse_content_part(raw: &Value) -> Result<ContentPart, crate::errors::Error> {
    let part_type = raw.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match part_type {
        "input_text" | "output_text" | "text" => {
            let text = raw
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            Ok(ContentPart::Text(text))
        }
        "input_image" => {
            let image_url = raw
                .get("image_url")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let file_id = raw
                .get("file_id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            Ok(ContentPart::Image { image_url, file_id })
        }
        other => Err(crate::errors::Error::BadRequest(format!(
            "unsupported content part type '{other}'"
        ))),
    }
}

/// Parse a `function_call_output.output` payload (string or structured content).
fn parse_output_payload(output: Option<&Value>) -> String {
    match output {
        None => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => {
            // Join text parts; drop non-text parts (structured outputs are not
            // representable as a Chat Completions tool message).
            let mut texts = Vec::new();
            for part in parts {
                if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
                    texts.push(t.to_string());
                }
            }
            texts.join("\n")
        }
        Some(other) => other.to_string(),
    }
}
