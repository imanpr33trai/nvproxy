//! Anthropic SSE streaming translator.
//!
//! Converts an upstream OpenAI-style SSE stream (NVIDIA Chat Completions) into
//! the Anthropic Messages streaming event protocol that Claude Code expects.
//!
//! # Event flow produced
//!
//! ```text
//! message_start
//!   (content_block_start | content_block_delta* | content_block_stop)*
//! message_delta
//! message_stop
//! ```
//!
//! # Design
//!
//! [`AnthropicStreamTranslator`] is a stateful, incremental converter. It is fed
//! raw transport chunks via [`AnthropicStreamTranslator::push`] and yields zero
//! or more ready-to-emit Anthropic SSE frames. It buffers only the partial SSE
//! line needed to reassemble an event (bounded) plus the minimal per-tool-call
//! metadata; it never buffers the whole response.
//!
//! Transport chunk boundaries do NOT align with SSE event boundaries, so the
//! translator reassembles events across chunks, handles LF and CRLF line
//! endings, multiple `data:` fields, comments, `[DONE]`, malformed JSON, and
//! abrupt termination.

use serde_json::{Value, json};

/// Maximum size of a single buffered SSE event (defensive bound). Events beyond
/// this are rejected to prevent unbounded memory growth from a malformed or
/// hostile upstream.
const MAX_EVENT_BYTES: usize = 1 << 20; // 1 MiB

/// State for one in-flight OpenAI tool call being streamed.
#[derive(Debug, Default, Clone)]
struct ToolCallState {
    /// The OpenAI tool-call id (may arrive in the first delta).
    id: Option<String>,
    /// The function name (may arrive in the first delta).
    name: Option<String>,
    /// The Anthropic content-block index assigned to this tool call.
    block_index: usize,
    /// Whether we have emitted `content_block_start` for it.
    started: bool,
    /// Whether we have emitted `content_block_stop` for it.
    stopped: bool,
}

/// The incremental Anthropic SSE translator.
#[derive(Debug)]
pub struct AnthropicStreamTranslator {
    /// Buffer for the partial SSE line/event not yet terminated.
    buf: String,
    /// The Anthropic message id to report.
    message_id: String,
    /// The client-visible model alias.
    model: String,
    /// Whether `message_start` has been emitted.
    started: bool,
    /// Whether the terminal events have been emitted.
    finished: bool,
    /// The next Anthropic content-block index.
    next_block_index: usize,
    /// The index of the current open text block (if any).
    open_text_block: Option<usize>,
    /// Text accumulated so far (for the final usage / stop reasoning, not used
    /// for output; kept minimal).
    /// Tool-call state keyed by the OpenAI choice tool index.
    tool_calls: std::collections::BTreeMap<usize, ToolCallState>,
    /// Map from OpenAI tool-call id → our tool state, for correlating deltas.
    /// (We key primarily by the tool index carried in each delta.)
    finish_reason: Option<String>,
    /// Cumulative output tokens reported by the upstream (if any).
    output_tokens: Option<u64>,
    /// Whether an error occurred upstream (terminal).
    errored: bool,
}

impl AnthropicStreamTranslator {
    /// Create a new translator for a message with the given id and model.
    pub fn new(message_id: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            buf: String::new(),
            message_id: message_id.into(),
            model: model.into(),
            started: false,
            finished: false,
            next_block_index: 0,
            open_text_block: None,
            tool_calls: std::collections::BTreeMap::new(),
            finish_reason: None,
            output_tokens: None,
            errored: false,
        }
    }

    /// Feed a raw transport chunk and return any Anthropic SSE frames that are
    /// ready to emit. Each frame is a complete SSE block (event + data lines,
    /// terminated by a blank line) ready to write to the downstream response.
    ///
    /// Returns an `Err` message if the upstream stream is malformed in a way
    /// that prevents safe continuation.
    pub fn push(&mut self, chunk: &str) -> Result<Vec<String>, String> {
        if self.finished {
            return Ok(Vec::new());
        }
        self.buf.push_str(chunk);

        // Guard against unbounded buffering.
        if self.buf.len() > MAX_EVENT_BYTES {
            return Err("SSE event exceeds maximum size".into());
        }

        let mut frames = Vec::new();

        // Process complete events. SSE events are separated by a blank line.
        // We accept both "\n\n" and "\r\n\r\n" terminators.
        while let Some(term_idx) = find_event_terminator(&self.buf) {
            // Take the event slice and the remainder, avoiding a held borrow
            // across the reassignment of `self.buf`.
            let raw_event: String = self.buf[..term_idx.0].to_string();
            let remainder: String = self.buf[term_idx.1..].to_string();
            self.buf = remainder;

            if let Some(frame) = self.process_event(&raw_event)? {
                frames.push(frame);
            }
        }

        Ok(frames)
    }

    /// Finalize the stream: close any open content blocks and emit the terminal
    /// `message_delta` + `message_stop`. Call when the upstream stream ends.
    ///
    /// If `errored` is true (upstream failure), this instead emits an Anthropic
    /// `error` event and does NOT emit a successful terminal sequence.
    pub fn finish(&mut self, errored: bool) -> Result<Vec<String>, String> {
        if self.finished {
            return Ok(Vec::new());
        }
        self.finished = true;
        self.errored = errored;

        let mut frames = Vec::new();

        if errored {
            // Emit an Anthropic error event; do not fabricate success.
            frames.push(sse_frame(
                "error",
                &json!({
                    "type": "error",
                    "error": {
                        "type": "api_error",
                        "message": "Upstream stream failed before completion"
                    }
                }),
            ));
            return Ok(frames);
        }

        // Ensure message_start was emitted (even if upstream sent nothing).
        if !self.started {
            frames.push(self.emit_message_start());
        }

        // Close any open text block.
        if let Some(idx) = self.open_text_block.take() {
            frames.push(sse_frame(
                "content_block_stop",
                &json!({ "type": "content_block_stop", "index": idx }),
            ));
        }

        // Close any open tool-call blocks.
        for tc in self.tool_calls.values_mut() {
            if tc.started && !tc.stopped {
                tc.stopped = true;
                frames.push(sse_frame(
                    "content_block_stop",
                    &json!({ "type": "content_block_stop", "index": tc.block_index }),
                ));
            }
        }

        // Emit message_delta with the stop reason and usage.
        let stop_reason = self
            .finish_reason
            .as_deref()
            .map(crate::adapters::anthropic::convert::map_stop_reason)
            .unwrap_or_else(|| json!("end_turn"));

        let mut message_delta = json!({
            "type": "message_delta",
            "delta": {
                "stop_reason": stop_reason,
                "stop_sequence": null,
            },
        });
        // Attach usage (cumulative output_tokens) if known.
        if let Some(tokens) = self.output_tokens {
            message_delta["usage"] = json!({ "output_tokens": tokens });
        }
        frames.push(sse_frame("message_delta", &message_delta));

        // Emit message_stop.
        frames.push(sse_frame(
            "message_stop",
            &json!({ "type": "message_stop" }),
        ));

        Ok(frames)
    }

    /// Process a single raw SSE event block (already stripped of its terminator).
    fn process_event(&mut self, raw: &str) -> Result<Option<String>, String> {
        // Parse the SSE event: collect `data:` lines and the `event:` name.
        let mut data_lines: Vec<&str> = Vec::new();
        for line in raw.lines() {
            // Strip a single trailing \r for CRLF safety.
            let line = line.strip_suffix('\r').unwrap_or(line);
            if let Some(rest) = line.strip_prefix("data:") {
                data_lines.push(rest.strip_prefix(' ').unwrap_or(rest));
            }
            // Ignore `event:`, `id:`, `retry:`, and comments (`:`).
        }

        if data_lines.is_empty() {
            return Ok(None);
        }
        let data = data_lines.join("\n");

        // Handle [DONE].
        if data.trim() == "[DONE]" {
            return Ok(None);
        }

        // Parse the OpenAI chunk JSON.
        let chunk: Value = match serde_json::from_str(&data) {
            Ok(v) => v,
            Err(_) => {
                // Malformed JSON: skip this event rather than fail the stream.
                return Ok(None);
            }
        };

        Ok(Some(self.translate_chunk(&chunk)?))
    }

    /// Translate one parsed OpenAI chat-completion chunk into an Anthropic frame.
    fn translate_chunk(&mut self, chunk: &Value) -> Result<String, String> {
        let mut frames = Vec::new();

        // Emit message_start on the first chunk.
        if !self.started {
            self.started = true;
            // message_start carries an empty message; we emit it first.
            frames.push(self.emit_message_start());
        }

        let choice = chunk
            .get("choices")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first());

        let Some(choice) = choice else {
            // No choices: possibly a usage-only or keep-alive chunk.
            if let Some(usage) = chunk.get("usage") {
                if let Some(t) = usage.get("completion_tokens").and_then(|v| v.as_u64()) {
                    self.output_tokens = Some(t);
                }
            }
            // Emit a ping to keep the downstream connection alive.
            frames.push(sse_frame("ping", &json!({ "type": "ping" })));
            return Ok(frames.join("\n\n"));
        };

        let delta = choice.get("delta");

        // Text content delta.
        if let Some(delta) = delta {
            if let Some(text) = delta.get("content").and_then(|v| v.as_str()) {
                if !text.is_empty() {
                    // Ensure a text block is open.
                    if self.open_text_block.is_none() {
                        let idx = self.next_block_index;
                        self.next_block_index += 1;
                        self.open_text_block = Some(idx);
                        frames.push(sse_frame(
                            "content_block_start",
                            &json!({
                                "type": "content_block_start",
                                "index": idx,
                                "content_block": { "type": "text", "text": "" }
                            }),
                        ));
                    }
                    let idx = self.open_text_block.unwrap();
                    frames.push(sse_frame(
                        "content_block_delta",
                        &json!({
                            "type": "content_block_delta",
                            "index": idx,
                            "delta": { "type": "text_delta", "text": text }
                        }),
                    ));
                }
            }

            // Tool-call deltas.
            if let Some(tool_calls) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                for tc in tool_calls {
                    let tool_index = tc.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                    frames.extend(self.translate_tool_delta(tool_index, tc)?);
                }
            }
        }

        // Finish reason.
        if let Some(fr) = choice.get("finish_reason").and_then(|v| v.as_str()) {
            self.finish_reason = Some(fr.to_string());
        }

        // Usage (some providers stream usage in the final chunk).
        if let Some(usage) = chunk.get("usage") {
            if let Some(t) = usage.get("completion_tokens").and_then(|v| v.as_u64()) {
                self.output_tokens = Some(t);
            }
        }

        // Combine frames into a single return (the caller writes them in order).
        // Since push() expects one frame per event, but a single OpenAI chunk can
        // produce multiple Anthropic frames, we join them into one SSE payload
        // separated by blank lines. The route writes this verbatim.
        Ok(frames.join("\n\n"))
    }

    /// Translate one OpenAI tool-call delta into Anthropic frames.
    fn translate_tool_delta(
        &mut self,
        tool_index: usize,
        tc: &Value,
    ) -> Result<Vec<String>, String> {
        let mut frames = Vec::new();

        // Assign a fresh content-block index the first time we see this tool
        // index. We check membership before inserting to avoid borrowing
        // `self.next_block_index` while mutably borrowing `self.tool_calls`.
        let is_new = !self.tool_calls.contains_key(&tool_index);
        if is_new {
            let block_index = self.next_block_index;
            self.next_block_index += 1;
            self.tool_calls.insert(
                tool_index,
                ToolCallState {
                    block_index,
                    ..Default::default()
                },
            );
        }

        let state = self.tool_calls.get_mut(&tool_index).unwrap();

        // Capture id and name from the delta.
        if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
            if state.id.is_none() {
                state.id = Some(id.to_string());
            }
        }
        if let Some(name) = tc
            .get("function")
            .and_then(|f| f.get("name"))
            .and_then(|v| v.as_str())
        {
            if state.name.is_none() {
                state.name = Some(name.to_string());
            }
        }

        // Emit content_block_start once we have at least an id or name.
        if !state.started && (state.id.is_some() || state.name.is_some()) {
            state.started = true;
            // Close any open text block before starting a tool block.
            if let Some(text_idx) = self.open_text_block.take() {
                frames.push(sse_frame(
                    "content_block_stop",
                    &json!({ "type": "content_block_stop", "index": text_idx }),
                ));
            }
            let id = state
                .id
                .clone()
                .unwrap_or_else(|| format!("toolu_nvproxy_{}", state.block_index));
            state.id = Some(id.clone());
            let name = state.name.clone().unwrap_or_default();
            frames.push(sse_frame(
                "content_block_start",
                &json!({
                    "type": "content_block_start",
                    "index": state.block_index,
                    "content_block": {
                        "type": "tool_use",
                        "id": id,
                        "name": name,
                        "input": {}
                    }
                }),
            ));
        }

        // Forward partial JSON arguments.
        if state.started && !state.stopped {
            if let Some(args) = tc
                .get("function")
                .and_then(|f| f.get("arguments"))
                .and_then(|v| v.as_str())
            {
                if !args.is_empty() {
                    frames.push(sse_frame(
                        "content_block_delta",
                        &json!({
                            "type": "content_block_delta",
                            "index": state.block_index,
                            "delta": {
                                "type": "input_json_delta",
                                "partial_json": args
                            }
                        }),
                    ));
                }
            }
        }

        Ok(frames)
    }

    /// Emit the `message_start` frame.
    fn emit_message_start(&mut self) -> String {
        sse_frame(
            "message_start",
            &json!({
                "type": "message_start",
                "message": {
                    "id": self.message_id,
                    "type": "message",
                    "role": "assistant",
                    "content": [],
                    "model": self.model,
                    "stop_reason": null,
                    "stop_sequence": null,
                    "usage": { "input_tokens": 0, "output_tokens": 0 }
                }
            }),
        )
    }
}

/// Find the earliest SSE event terminator (`\n\n` or `\r\n\r\n`) and return the
/// byte index of the event start and the byte index after the terminator.
fn find_event_terminator(buf: &str) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize)> = None;
    // LF LF
    if let Some(idx) = buf.find("\n\n") {
        best = Some((idx, idx + 2));
    }
    // CRLF CRLF
    if let Some(idx) = buf.find("\r\n\r\n") {
        match best {
            Some((b_idx, _)) if b_idx <= idx => {}
            _ => best = Some((idx, idx + 4)),
        }
    }
    best
}

/// Build a complete SSE frame: an `event:` line, a `data:` line, and a trailing
/// blank line.
fn sse_frame(event: &str, data: &Value) -> String {
    let data_str = serde_json::to_string(data).unwrap_or_else(|_| "{}".to_string());
    format!("event: {event}\ndata: {data_str}\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn translator() -> AnthropicStreamTranslator {
        AnthropicStreamTranslator::new("msg_nvproxy_test", "nvproxy-anthropic-coding")
    }

    #[test]
    fn text_stream_produces_correct_sequence() {
        let mut t = translator();
        // First chunk: role delta (no content) → message_start.
        let f = t
            .push("data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n")
            .unwrap();
        // The first push emits message_start (joined into one frame string).
        let all: String = f.concat();
        assert!(all.contains("message_start"));

        // Text deltas.
        let f = t
            .push("data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n")
            .unwrap();
        let all: String = f.concat();
        assert!(all.contains("content_block_start"));
        assert!(all.contains("text_delta"));
        assert!(all.contains("Hello"));

        let f = t
            .push("data: {\"choices\":[{\"delta\":{\"content\":\" world\"}}]}\n\n")
            .unwrap();
        let all: String = f.concat();
        assert!(all.contains("world"));

        // Finish reason.
        let f = t
            .push("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n")
            .unwrap();
        let _ = f;

        // Finalize.
        let f = t.finish(false).unwrap();
        let all: String = f.concat();
        assert!(all.contains("content_block_stop"));
        assert!(all.contains("message_delta"));
        assert!(all.contains("end_turn"));
        assert!(all.contains("message_stop"));
    }

    #[test]
    fn multiple_events_in_one_chunk() {
        let mut t = translator();
        let chunk = "data: {\"choices\":[{\"delta\":{\"content\":\"A\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"B\"}}]}\n\n";
        let f = t.push(chunk).unwrap();
        let all: String = f.concat();
        assert!(all.contains("A"));
        assert!(all.contains("B"));
    }

    #[test]
    fn event_split_across_chunks() {
        let mut t = translator();
        // First half of an event.
        let f = t
            .push("data: {\"choices\":[{\"delta\":{\"content\":\"Hel")
            .unwrap();
        assert!(f.concat().is_empty() || !f.concat().contains("Hello"));
        // Second half completes it.
        let f = t.push("lo\"}}]}\n\n").unwrap();
        let all: String = f.concat();
        assert!(all.contains("Hello"));
    }

    #[test]
    fn crlf_line_endings() {
        let mut t = translator();
        let chunk = "data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\r\n\r\n";
        let f = t.push(chunk).unwrap();
        let all: String = f.concat();
        assert!(all.contains("Hi"));
    }

    #[test]
    fn done_terminates_cleanly() {
        let mut t = translator();
        let _ = t
            .push("data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\n")
            .unwrap();
        let f = t.push("data: [DONE]\n\n").unwrap();
        assert!(f.concat().is_empty());
        let f = t.finish(false).unwrap();
        let all: String = f.concat();
        assert!(all.contains("message_stop"));
    }

    #[test]
    fn malformed_json_is_skipped() {
        let mut t = translator();
        let f = t.push("data: {not valid json}\n\n").unwrap();
        // Should not panic; malformed event is skipped.
        let _ = f;
        let f = t
            .push("data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n")
            .unwrap();
        assert!(f.concat().contains("ok"));
    }

    #[test]
    fn tool_call_streaming() {
        let mut t = translator();
        // message_start via first chunk.
        let _ = t
            .push("data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n")
            .unwrap();
        // Tool call start with id + name.
        let f = t
            .push(
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"Read\",\"arguments\":\"\"}}]}}]}\n\n",
            )
            .unwrap();
        let all: String = f.concat();
        assert!(all.contains("content_block_start"));
        assert!(all.contains("tool_use"));
        assert!(all.contains("call_1"));
        assert!(all.contains("Read"));

        // Partial arguments (built with json! to avoid nested-escaping errors).
        let partial_chunk = json!({
            "choices": [{
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "function": { "arguments": "{\"path\":" }
                    }]
                }
            }]
        });
        let f = t.push(&format!("data: {}\n\n", partial_chunk)).unwrap();
        let all: String = f.concat();
        assert!(all.contains("input_json_delta"));
        assert!(all.contains("partial_json"));

        // Finish with tool_calls.
        let _ = t
            .push("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n")
            .unwrap();
        let f = t.finish(false).unwrap();
        let all: String = f.concat();
        assert!(all.contains("content_block_stop"));
        assert!(all.contains("tool_use"));
        assert!(all.contains("message_stop"));
    }

    #[test]
    fn parallel_tool_calls_get_distinct_blocks() {
        let mut t = translator();
        let _ = t
            .push("data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n")
            .unwrap();
        let f = t
            .push(
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"A\",\"arguments\":\"\"}},{\"index\":1,\"id\":\"c2\",\"function\":{\"name\":\"B\",\"arguments\":\"\"}}]}}]}\n\n",
            )
            .unwrap();
        let all: String = f.concat();
        // Two distinct tool_use blocks: count the SSE event lines (each frame
        // mentions "content_block_start" twice — in the event line and the data
        // type — so count the `event:` lines specifically).
        assert_eq!(all.matches("event: content_block_start").count(), 2);
        assert!(all.contains("c1"));
        assert!(all.contains("c2"));
    }

    #[test]
    fn text_then_tool_closes_text_block() {
        let mut t = translator();
        let _ = t
            .push("data: {\"choices\":[{\"delta\":{\"content\":\"thinking\"}}]}\n\n")
            .unwrap();
        let f = t
            .push(
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"A\",\"arguments\":\"{}\"}}]}}]}\n\n",
            )
            .unwrap();
        let all: String = f.concat();
        // The text block must be closed before the tool block starts.
        assert!(all.contains("content_block_stop"));
    }

    #[test]
    fn error_finish_emits_error_event() {
        let mut t = translator();
        let _ = t
            .push("data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\n")
            .unwrap();
        let f = t.finish(true).unwrap();
        let all: String = f.concat();
        assert!(all.contains("event: error"));
        assert!(all.contains("api_error"));
        assert!(!all.contains("message_stop"));
    }

    #[test]
    fn empty_stream_still_emits_valid_sequence() {
        let mut t = translator();
        let f = t.finish(false).unwrap();
        let all: String = f.concat();
        // Even with no upstream chunks, we emit a valid (empty) message.
        assert!(all.contains("message_start"));
        assert!(all.contains("message_delta"));
        assert!(all.contains("message_stop"));
    }

    #[test]
    fn finish_is_idempotent() {
        let mut t = translator();
        let _ = t
            .push("data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\n")
            .unwrap();
        let f1 = t.finish(false).unwrap();
        let f2 = t.finish(false).unwrap();
        assert!(!f1.concat().is_empty());
        assert!(f2.concat().is_empty());
    }

    #[test]
    fn usage_captured_in_message_delta() {
        let mut t = translator();
        let _ = t
            .push("data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\n")
            .unwrap();
        let _ = t
            .push("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"completion_tokens\":42}}\n\n")
            .unwrap();
        let f = t.finish(false).unwrap();
        let all: String = f.concat();
        assert!(all.contains("\"output_tokens\":42"));
    }
}
