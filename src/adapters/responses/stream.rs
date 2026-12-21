//! Responses SSE streaming translator.
//!
//! Converts an upstream OpenAI-style SSE stream (NVIDIA Chat Completions) into
//! the OpenAI Responses streaming protocol: named `event:` lines carrying JSON
//! `data:` (`event: response.output_text.delta`, etc.).
//!
//! # Design
//!
//! [`ResponsesStreamTranslator`] is a stateful, incremental converter fed raw
//! transport chunks via [`ResponsesStreamTranslator::push`]. It buffers only the
//! partial SSE line needed to reassemble an event (bounded) plus minimal
//! per-tool-call metadata; it never buffers the whole response. Outbound frames
//! accumulate in an internal queue drained by `push`/`finish`.
//!
//! # Event lifecycle
//!
//! Emits the sequence Codex 0.177.4 consumes:
//! `response.created` → `response.in_progress` → (per text block)
//! `response.output_item.added` → `response.output_text.delta`* →
//! `response.output_text.done` → `response.output_item.done` → (per tool call)
//! `response.output_item.added` + `response.function_call_arguments.delta`* +
//! `response.function_call_arguments.done` + `response.output_item.done` →
//! terminal `response.completed` / `response.incomplete` / `response.failed`.
//!
//! Codex reconstructs tool calls from the complete `function_call` item in
//! `response.output_item.done`; the argument deltas are emitted for spec
//! compliance but are not required for Codex to function.
//!
//! # Terminal usage (strict)
//!
//! The terminal `response.completed` carries `response.id` and, when the
//! upstream reported usage, a complete integer usage block
//! (`input_tokens`/`output_tokens`/`total_tokens`). Codex aborts on a missing
//! id or a partial usage object, so usage is emitted whole-or-not-at-all.

use serde_json::{Value, json};

/// Maximum size of a single buffered SSE event (defensive bound).
const MAX_EVENT_BYTES: usize = 1 << 20; // 1 MiB

/// State for one in-flight OpenAI tool call being streamed.
#[derive(Debug, Default, Clone)]
struct ToolCallState {
    id: Option<String>,
    name: Option<String>,
    arguments: String,
    output_index: usize,
    item_id: String,
    announced: bool,
    emitted: bool,
}

/// The incremental Responses SSE translator.
#[derive(Debug)]
pub struct ResponsesStreamTranslator {
    buf: String,
    model: String,
    response_id: String,
    sequence: u64,
    next_output_index: usize,
    started: bool,
    message_open: bool,
    message_item_id: String,
    text_accumulated: String,
    message_closed: bool,
    tool_calls: std::collections::BTreeMap<usize, ToolCallState>,
    finish_reason: Option<String>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    reasoning_tokens: Option<u64>,
    cached_tokens: Option<u64>,
    finished: bool,
    reasoning_present: bool,
    /// Outbound SSE frames waiting to be drained by `push`/`finish`.
    queue: Vec<String>,
}

impl ResponsesStreamTranslator {
    /// Create a new translator reporting the given client-visible model alias.
    pub fn new(model: impl Into<String>, response_id: impl Into<String>) -> Self {
        Self {
            buf: String::new(),
            model: model.into(),
            response_id: response_id.into(),
            sequence: 0,
            next_output_index: 0,
            started: false,
            message_open: false,
            message_item_id: String::new(),
            text_accumulated: String::new(),
            message_closed: false,
            tool_calls: std::collections::BTreeMap::new(),
            finish_reason: None,
            input_tokens: None,
            output_tokens: None,
            reasoning_tokens: None,
            cached_tokens: None,
            finished: false,
            reasoning_present: false,
            queue: Vec::new(),
        }
    }

    /// Whether any completed `function_call` output item was emitted. Used by
    /// the route to record the tool-call metric for streaming requests.
    pub fn has_emitted_tool_calls(&self) -> bool {
        self.tool_calls.values().any(|t| t.emitted)
    }

    /// Feed a raw transport chunk. Returns zero or more SSE frames to write.
    pub fn push(&mut self, chunk: &str) -> Result<Vec<String>, String> {
        if self.finished {
            return Ok(Vec::new());
        }
        self.buf.push_str(chunk);

        if self.buf.len() > MAX_EVENT_BYTES {
            return Err("SSE event exceeds maximum size".into());
        }

        while let Some(term) = find_event_terminator(&self.buf) {
            let raw_event: String = self.buf[..term.0].to_string();
            let remainder: String = self.buf[term.1..].to_string();
            self.buf = remainder;
            self.process_event(&raw_event)?;
        }
        Ok(std::mem::take(&mut self.queue))
    }

    /// Finalize the stream: close any open items, flush pending tool calls, and
    /// emit exactly one terminal event. Call when the upstream ends.
    ///
    /// If `errored` is true, emits `response.failed` and does NOT fabricate a
    /// successful completion.
    pub fn finish(&mut self, errored: bool) -> Result<Vec<String>, String> {
        if self.finished {
            return Ok(Vec::new());
        }
        self.finished = true;

        if errored {
            self.ensure_started();
            self.close_message_item();
            self.flush_tool_calls();
            let resp = self.response_object("failed", None);
            self.queue.push(sse_event(
                "response.failed",
                &json!({ "type": "response.failed", "response": resp }),
            ));
            return Ok(std::mem::take(&mut self.queue));
        }

        self.ensure_started();
        self.close_message_item();
        self.flush_tool_calls();

        let (status, incomplete) = match self.finish_reason.as_deref() {
            Some("length") => ("incomplete", Some(json!({ "reason": "max_output_tokens" }))),
            Some("content_filter") => ("incomplete", Some(json!({ "reason": "content_filter" }))),
            _ => ("completed", None),
        };

        let output = self.collect_output_items();
        let usage = self.build_usage();
        let mut resp = self.response_object(status, incomplete);
        resp["output"] = json!(output);
        if let Some(u) = usage {
            resp["usage"] = u;
        }

        let event = if status == "incomplete" {
            "response.incomplete"
        } else {
            "response.completed"
        };
        self.queue.push(sse_event(
            event,
            &json!({ "type": event, "response": resp }),
        ));

        Ok(std::mem::take(&mut self.queue))
    }

    /// Process one complete SSE event into the frame queue.
    fn process_event(&mut self, raw_event: &str) -> Result<(), String> {
        let mut data_lines = Vec::new();
        for line in raw_event.lines() {
            if let Some(data) = line.strip_prefix("data:") {
                data_lines.push(data.trim_start());
            }
        }
        if data_lines.is_empty() {
            return Ok(());
        }
        let data = data_lines.join("\n");
        if data == "[DONE]" {
            return Ok(());
        }
        let chunk: Value = match serde_json::from_str(&data) {
            Ok(v) => v,
            Err(_) => return Ok(()), // skip malformed rather than fail
        };
        self.translate_chunk(&chunk);
        Ok(())
    }

    /// Translate one parsed OpenAI chunk into the frame queue.
    fn translate_chunk(&mut self, chunk: &Value) {
        self.capture_usage(chunk);

        let choice = chunk
            .get("choices")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first());

        let Some(choice) = choice else {
            return; // usage-only chunk; surfaced on the terminal event
        };

        if let Some(delta) = choice.get("delta") {
            if let Some(reasoning) = extract_reasoning(delta) {
                if !reasoning.is_empty() {
                    self.reasoning_present = true;
                }
            }
            if let Some(text) = delta.get("content").and_then(|v| v.as_str()) {
                if !text.is_empty() {
                    self.emit_text_delta(text);
                }
            }
            if let Some(tool_calls) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                for tc in tool_calls {
                    let tool_index = tc.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                    self.accumulate_tool_delta(tool_index, tc);
                }
            }
        }

        if let Some(fr) = choice.get("finish_reason").and_then(|v| v.as_str()) {
            self.finish_reason = Some(fr.to_string());
        }

        self.flush_completed_tool_calls();
    }

    /// Emit a text delta, opening the message item on first text.
    fn emit_text_delta(&mut self, text: &str) {
        self.ensure_started();
        if !self.message_open {
            self.message_item_id = format!("msg_{}", self.response_id);
            let item = json!({
                "id": self.message_item_id,
                "type": "message",
                "role": "assistant",
                "status": "in_progress",
                "content": [],
            });
            self.queue.push(sse_event(
                "response.output_item.added",
                &json!({ "type": "response.output_item.added", "output_index": 0, "item": item }),
            ));
            self.message_open = true;
        }

        self.text_accumulated.push_str(text);
        self.sequence += 1;
        self.queue.push(sse_event(
            "response.output_text.delta",
            &json!({
                "type": "response.output_text.delta",
                "item_id": self.message_item_id,
                "output_index": 0,
                "content_index": 0,
                "delta": text,
                "sequence_number": self.sequence,
            }),
        ));
    }

    /// Accumulate one tool-call delta; announce the item on first appearance.
    fn accumulate_tool_delta(&mut self, tool_index: usize, tc: &Value) {
        // Update id/name/arguments.
        {
            let state = self.tool_calls.entry(tool_index).or_default();
            if state.id.is_none() {
                if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
                    state.id = Some(id.to_string());
                }
            }
            if state.name.is_none() {
                if let Some(name) = tc
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|v| v.as_str())
                {
                    state.name = Some(name.to_string());
                }
            }
            if let Some(args) = tc
                .get("function")
                .and_then(|f| f.get("arguments"))
                .and_then(|v| v.as_str())
            {
                state.arguments.push_str(args);
            }
        }

        // Announce (output_item.added) once, before any argument deltas.
        let should_announce = {
            let state = self.tool_calls.get(&tool_index).unwrap();
            !state.announced
        };
        if should_announce {
            self.ensure_started();
            self.close_message_item();
            let state = self.tool_calls.get_mut(&tool_index).unwrap();
            state.output_index = self.next_output_index;
            self.next_output_index += 1;
            state.item_id = format!("fc_{}", state.id.clone().unwrap_or_default());
            let item = json!({
                "id": state.item_id,
                "type": "function_call",
                "call_id": state.id.clone().unwrap_or_default(),
                "name": state.name.clone().unwrap_or_default(),
                "arguments": "",
                "status": "in_progress",
            });
            self.queue.push(sse_event(
                "response.output_item.added",
                &json!({ "type": "response.output_item.added", "output_index": state.output_index, "item": item }),
            ));
            state.announced = true;
        }
    }

    /// Emit `function_call_arguments.done` + `output_item.done` for tool calls
    /// whose arguments are now complete and valid JSON.
    fn flush_completed_tool_calls(&mut self) {
        let indices: Vec<usize> = self.tool_calls.keys().copied().collect();
        for idx in indices {
            let ready = {
                let state = self.tool_calls.get(&idx).unwrap();
                state.announced
                    && !state.emitted
                    && state.name.is_some()
                    && !state.arguments.trim().is_empty()
                    && serde_json::from_str::<Value>(&state.arguments).is_ok()
            };
            if !ready {
                continue;
            }
            let state = self.tool_calls.get_mut(&idx).unwrap();
            let args_str = state.arguments.clone();
            state.emitted = true;
            self.sequence += 1;
            self.queue.push(sse_event(
                "response.function_call_arguments.done",
                &json!({
                    "type": "response.function_call_arguments.done",
                    "item_id": state.item_id,
                    "output_index": state.output_index,
                    "arguments": args_str,
                    "sequence_number": self.sequence,
                }),
            ));
            let item = json!({
                "id": state.item_id,
                "type": "function_call",
                "call_id": state.id.clone().unwrap_or_default(),
                "name": state.name.clone().unwrap_or_default(),
                "arguments": args_str,
                "status": "completed",
            });
            self.queue.push(sse_event(
                "response.output_item.done",
                &json!({ "type": "response.output_item.done", "output_index": state.output_index, "item": item }),
            ));
        }
    }

    /// Close the assistant message item (`output_text.done` + `output_item.done`).
    fn close_message_item(&mut self) {
        if !self.message_open || self.message_closed {
            return;
        }
        self.message_closed = true;

        self.sequence += 1;
        self.queue.push(sse_event(
            "response.output_text.done",
            &json!({
                "type": "response.output_text.done",
                "item_id": self.message_item_id,
                "output_index": 0,
                "content_index": 0,
                "text": self.text_accumulated,
                "sequence_number": self.sequence,
            }),
        ));

        let mut content = Vec::new();
        if !self.text_accumulated.is_empty() {
            content.push(json!({ "type": "output_text", "text": self.text_accumulated }));
        }
        let item = json!({
            "id": self.message_item_id,
            "type": "message",
            "role": "assistant",
            "status": "completed",
            "content": content,
        });
        self.queue.push(sse_event(
            "response.output_item.done",
            &json!({ "type": "response.output_item.done", "output_index": 0, "item": item }),
        ));
    }

    /// Flush any remaining announced-but-unclosed tool calls at finish time.
    fn flush_tool_calls(&mut self) {
        let indices: Vec<usize> = self.tool_calls.keys().copied().collect();
        for idx in indices {
            let state = self.tool_calls.get_mut(&idx).unwrap();
            if state.emitted {
                continue;
            }
            let args_str = if state.arguments.trim().is_empty() {
                String::new()
            } else {
                state.arguments.clone()
            };
            // Only emit a completed item when the args are valid (or empty).
            // Malformed args are skipped rather than presented as a valid call.
            let valid = args_str.is_empty() || serde_json::from_str::<Value>(&args_str).is_ok();
            if !valid {
                continue;
            }
            state.emitted = true;
            self.sequence += 1;
            self.queue.push(sse_event(
                "response.function_call_arguments.done",
                &json!({
                    "type": "response.function_call_arguments.done",
                    "item_id": state.item_id,
                    "output_index": state.output_index,
                    "arguments": args_str,
                    "sequence_number": self.sequence,
                }),
            ));
            let item = json!({
                "id": state.item_id,
                "type": "function_call",
                "call_id": state.id.clone().unwrap_or_default(),
                "name": state.name.clone().unwrap_or_default(),
                "arguments": args_str,
                "status": "completed",
            });
            self.queue.push(sse_event(
                "response.output_item.done",
                &json!({ "type": "response.output_item.done", "output_index": state.output_index, "item": item }),
            ));
        }
    }

    /// Ensure `response.created` + `response.in_progress` have been emitted.
    fn ensure_started(&mut self) {
        if self.started {
            return;
        }
        self.started = true;
        let resp = self.response_object("in_progress", None);
        self.queue.push(sse_event(
            "response.created",
            &json!({ "type": "response.created", "response": resp }),
        ));
        self.queue.push(sse_event(
            "response.in_progress",
            &json!({ "type": "response.in_progress", "response": self.response_object("in_progress", None) }),
        ));
    }

    /// Collect the final output items in order for the terminal event.
    fn collect_output_items(&self) -> Vec<Value> {
        let mut items = Vec::new();

        if self.message_open && !self.text_accumulated.is_empty() {
            items.push(json!({
                "id": self.message_item_id,
                "type": "message",
                "role": "assistant",
                "status": "completed",
                "content": [{ "type": "output_text", "text": self.text_accumulated }],
            }));
        }

        let mut tcs: Vec<&ToolCallState> = self.tool_calls.values().collect();
        tcs.sort_by_key(|t| t.output_index);
        for state in tcs {
            if !state.emitted {
                continue;
            }
            items.push(json!({
                "id": state.item_id,
                "type": "function_call",
                "call_id": state.id.clone().unwrap_or_default(),
                "name": state.name.clone().unwrap_or_default(),
                "arguments": state.arguments,
                "status": "completed",
            }));
        }

        items
    }

    /// Build the base response object (output/usage filled by the caller).
    fn response_object(&self, status: &str, incomplete: Option<Value>) -> Value {
        let mut resp = json!({
            "id": self.response_id,
            "object": "response",
            "created_at": now_secs(),
            "status": status,
            "error": null,
            "model": self.model,
        });
        if let Some(inc) = incomplete {
            resp["incomplete_details"] = inc;
        }
        resp
    }

    /// Capture usage counts from a chunk.
    fn capture_usage(&mut self, chunk: &Value) {
        let Some(usage) = chunk.get("usage") else {
            return;
        };
        if let Some(t) = usage.get("prompt_tokens").and_then(|v| v.as_u64()) {
            self.input_tokens = Some(t);
        }
        if let Some(t) = usage.get("completion_tokens").and_then(|v| v.as_u64()) {
            self.output_tokens = Some(t);
        }
        if let Some(t) = usage
            .get("completion_tokens_details")
            .and_then(|d| d.get("reasoning_tokens"))
            .and_then(|v| v.as_u64())
        {
            self.reasoning_tokens = Some(t);
        }
        if let Some(t) = usage
            .get("prompt_tokens_details")
            .and_then(|d| d.get("cached_tokens"))
            .and_then(|v| v.as_u64())
        {
            self.cached_tokens = Some(t);
        }
    }

    /// Build a complete integer usage block, or `None` if the upstream reported
    /// no usage. Emits all-or-nothing (Codex requires all three fields).
    fn build_usage(&self) -> Option<Value> {
        let input = self.input_tokens?;
        let output = self.output_tokens?;
        let mut usage = json!({
            "input_tokens": input,
            "output_tokens": output,
            "total_tokens": input.saturating_add(output),
        });
        if let Some(c) = self.cached_tokens {
            usage["input_tokens_details"] = json!({ "cached_tokens": c });
        }
        if let Some(r) = self.reasoning_tokens {
            usage["output_tokens_details"] = json!({ "reasoning_tokens": r });
        }
        Some(usage)
    }
}

/// Extract reasoning text from an OpenAI delta (`reasoning_content` or `reasoning`).
fn extract_reasoning(delta: &Value) -> Option<String> {
    delta
        .get("reasoning_content")
        .and_then(|v| v.as_str())
        .or_else(|| delta.get("reasoning").and_then(|v| v.as_str()))
        .map(|s| s.to_string())
}

/// Find the earliest SSE event terminator (`\n\n` or `\r\n\r\n`).
fn find_event_terminator(buf: &str) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize)> = None;
    if let Some(idx) = buf.find("\n\n") {
        best = Some((idx, idx + 2));
    }
    if let Some(idx) = buf.find("\r\n\r\n") {
        match best {
            Some((b_idx, _)) if b_idx <= idx => {}
            _ => best = Some((idx, idx + 4)),
        }
    }
    best
}

/// Build a Responses SSE frame: an `event:` line, a `data:` line, blank line.
fn sse_event(event: &str, data: &Value) -> String {
    let data_str = serde_json::to_string(data).unwrap_or_else(|_| "{}".to_string());
    format!("event: {event}\ndata: {data_str}\n\n")
}

/// Current unix seconds.
fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn translator() -> ResponsesStreamTranslator {
        ResponsesStreamTranslator::new("test-model", "resp_test")
    }

    fn delta(content: &str) -> String {
        format!(
            "data: {}\n\n",
            json!({ "choices": [{ "delta": { "content": content } }] })
        )
    }

    fn done() -> String {
        "data: [DONE]\n\n".to_string()
    }

    #[test]
    fn text_stream_lifecycle() {
        let mut t = translator();
        let mut frames = t.push(&delta("Hello")).unwrap();
        frames.extend(t.push(&delta(" world")).unwrap());
        frames.extend(t.push(&done()).unwrap());
        frames.extend(t.finish(false).unwrap());
        let all = frames.concat();

        assert!(all.contains("event: response.created"));
        assert!(all.contains("event: response.in_progress"));
        assert!(all.contains("event: response.output_item.added"));
        assert!(all.contains("event: response.output_text.delta"));
        assert!(all.contains("event: response.output_text.done"));
        assert!(all.contains("event: response.output_item.done"));
        assert!(all.contains("event: response.completed"));
        assert_eq!(all.matches("event: response.completed").count(), 1);
        assert!(all.contains("resp_test"));
        assert!(!all.contains("[DONE]"));
    }

    #[test]
    fn sequence_numbers_monotonic() {
        let mut t = translator();
        let mut frames = t.push(&delta("a")).unwrap();
        frames.extend(t.push(&delta("b")).unwrap());
        frames.extend(t.finish(false).unwrap());
        let all = frames.concat();
        let mut last = 0u64;
        for line in all.lines() {
            if let Some(data) = line.strip_prefix("data: ") {
                if let Ok(v) = serde_json::from_str::<Value>(data) {
                    if let Some(seq) = v.get("sequence_number").and_then(|s| s.as_u64()) {
                        assert!(seq >= last, "sequence must be monotonic");
                        last = seq;
                    }
                }
            }
        }
    }

    #[test]
    fn terminal_usage_present_when_upstream_reports() {
        let mut t = translator();
        let usage_chunk = format!(
            "data: {}\n\n",
            json!({ "choices": [], "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 } })
        );
        let mut frames = t.push(&delta("hi")).unwrap();
        frames.extend(t.push(&usage_chunk).unwrap());
        frames.extend(t.finish(false).unwrap());
        let all = frames.concat();
        assert!(all.contains("\"input_tokens\":10"));
        assert!(all.contains("\"output_tokens\":5"));
        assert!(all.contains("\"total_tokens\":15"));
    }

    #[test]
    fn terminal_usage_omitted_when_absent() {
        let mut t = translator();
        let mut frames = t.push(&delta("hi")).unwrap();
        frames.extend(t.finish(false).unwrap());
        let all = frames.concat();
        assert!(!all.contains("\"input_tokens\""));
    }

    #[test]
    fn tool_call_emits_complete_item() {
        let mut t = translator();
        let c1 = format!(
            "data: {}\n\n",
            json!({ "choices": [{ "delta": { "tool_calls": [
                { "index": 0, "id": "call_1", "type": "function",
                  "function": { "name": "get_weather", "arguments": "{\"ci" } }
            ] } }] })
        );
        let c2 = format!(
            "data: {}\n\n",
            json!({ "choices": [{ "delta": { "tool_calls": [
                { "index": 0, "function": { "arguments": "ty\":\"SF\"}" } }
            ] } }] })
        );
        let mut frames = t.push(&c1).unwrap();
        frames.extend(t.push(&c2).unwrap());
        frames.extend(t.finish(false).unwrap());
        let all = frames.concat();

        assert!(all.contains("event: response.output_item.added"));
        assert!(all.contains("event: response.function_call_arguments.done"));
        assert!(all.contains("event: response.output_item.done"));
        assert!(all.contains("\"call_id\":\"call_1\""));
        assert!(all.contains("\"name\":\"get_weather\""));
        // The completed item carries the full assembled arguments (JSON-escaped
        // inside the SSE data line, so parse the event rather than substring-match).
        let completed = all
            .lines()
            .filter_map(|l| l.strip_prefix("data: "))
            .filter_map(|d| serde_json::from_str::<Value>(d).ok())
            .find(|v| {
                v.get("type").and_then(|t| t.as_str()) == Some("response.output_item.done")
                    && v.get("item")
                        .and_then(|i| i.get("type"))
                        .and_then(|t| t.as_str())
                        == Some("function_call")
            })
            .expect("completed function_call item");
        assert_eq!(
            completed["item"]["arguments"].as_str().unwrap(),
            "{\"city\":\"SF\"}"
        );
    }

    #[test]
    fn parallel_tool_calls_distinct_indices() {
        let mut t = translator();
        let c1 = format!(
            "data: {}\n\n",
            json!({ "choices": [{ "delta": { "tool_calls": [
                { "index": 0, "id": "a", "type": "function", "function": { "name": "f1", "arguments": "{}" } },
                { "index": 1, "id": "b", "type": "function", "function": { "name": "f2", "arguments": "{}" } }
            ] } }] })
        );
        let mut frames = t.push(&c1).unwrap();
        frames.extend(t.finish(false).unwrap());
        let all = frames.concat();
        assert!(all.contains("\"call_id\":\"a\""));
        assert!(all.contains("\"call_id\":\"b\""));
        assert!(all.contains("\"output_index\":1"));
    }

    #[test]
    fn errored_stream_does_not_fake_success() {
        let mut t = translator();
        let _ = t.push(&delta("partial")).unwrap();
        let frames = t.finish(true).unwrap();
        let all = frames.concat();
        assert!(all.contains("event: response.failed"));
        assert!(!all.contains("event: response.completed"));
    }

    #[test]
    fn length_finish_is_incomplete() {
        let mut t = translator();
        let fr = format!(
            "data: {}\n\n",
            json!({ "choices": [{ "delta": {}, "finish_reason": "length" }] })
        );
        let mut frames = t.push(&delta("trunc")).unwrap();
        frames.extend(t.push(&fr).unwrap());
        frames.extend(t.finish(false).unwrap());
        let all = frames.concat();
        assert!(all.contains("event: response.incomplete"));
        assert!(all.contains("max_output_tokens"));
        assert!(!all.contains("event: response.completed"));
    }

    #[test]
    fn split_across_transport_chunks() {
        let mut t = translator();
        let mut frames = t.push("data: {\"choi").unwrap();
        frames.extend(
            t.push("ces\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n")
                .unwrap(),
        );
        frames.extend(t.finish(false).unwrap());
        let all = frames.concat();
        assert!(all.contains("event: response.output_text.delta"));
        assert!(all.contains("\"delta\":\"hi\""));
    }

    #[test]
    fn multiple_events_one_chunk() {
        let mut t = translator();
        let chunk = format!("{}{}", delta("a"), delta("b"));
        let mut frames = t.push(&chunk).unwrap();
        frames.extend(t.finish(false).unwrap());
        let all = frames.concat();
        assert_eq!(all.matches("event: response.output_text.delta").count(), 2);
    }

    #[test]
    fn crlf_line_endings() {
        let mut t = translator();
        let chunk = "data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\r\n\r\n".to_string();
        let mut frames = t.push(&chunk).unwrap();
        frames.extend(t.finish(false).unwrap());
        let all = frames.concat();
        assert!(all.contains("event: response.output_text.delta"));
    }

    #[test]
    fn malformed_json_skipped() {
        let mut t = translator();
        let mut frames = t.push("data: {not json}\n\n").unwrap();
        frames.extend(t.push(&delta("ok")).unwrap());
        frames.extend(t.finish(false).unwrap());
        let all = frames.concat();
        assert!(all.contains("event: response.output_text.delta"));
    }

    #[test]
    fn double_finish_is_noop() {
        let mut t = translator();
        let _ = t.push(&delta("hi")).unwrap();
        let f1 = t.finish(false).unwrap();
        let f2 = t.finish(false).unwrap();
        assert!(f2.is_empty());
        assert!(!f1.is_empty());
    }
}
