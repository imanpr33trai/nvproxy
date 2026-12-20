//! Anthropic SSE streaming translator (V2).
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
//! [`AnthropicStreamTranslator`] is a stateful, incremental converter driven by
//! an explicit [`BlockState`] machine. It is fed raw transport chunks via
//! [`AnthropicStreamTranslator::push`] and yields zero or more ready-to-emit
//! Anthropic SSE frames. It buffers only the partial SSE line needed to
//! reassemble an event (bounded) plus minimal per-tool-call metadata; it never
//! buffers the whole response.
//!
//! Transport chunk boundaries do NOT align with SSE event boundaries, so the
//! translator reassembles events across chunks, handles LF and CRLF line
//! endings, multiple `data:` fields, comments, `[DONE]`, malformed JSON, and
//! abrupt termination.
//!
//! # Reasoning support
//!
//! NVIDIA reasoning models emit `reasoning_content` / `reasoning` deltas. These
//! are translated to Anthropic `thinking` blocks (or text blocks / omitted per
//! the [`ReasoningMode`](crate::config::ReasoningMode) policy). Reasoning, text,
//! and tool-use blocks each have an independent lifecycle; every opened block is
//! closed before another begins.
//!
//! # Block invariants (enforced and unit-tested)
//!
//! 1. A content block cannot be stopped twice.
//! 2. An unopened block cannot be stopped.
//! 3. A new block closes the previous block first.
//! 4. Block indexes are monotonically increasing per message.
//! 5. Text deltas go to text blocks; reasoning deltas to thinking blocks;
//!    tool-argument deltas to the correct tool-use block.
//! 6. A terminal message event cannot be emitted twice.
//! 7. No content deltas follow `message_stop`.
//! 8. State transitions are deterministic.

use serde_json::{Value, json};

use crate::config::ReasoningMode;

/// Maximum size of a single buffered SSE event (defensive bound). Events beyond
/// this are rejected to prevent unbounded memory growth from a malformed or
/// hostile upstream.
const MAX_EVENT_BYTES: usize = 1 << 20; // 1 MiB

/// The currently-open Anthropic content block.
///
/// Anthropic's streaming protocol is strictly sequential: a block is started,
/// receives deltas, and is stopped before the next block begins. This enum
/// tracks which block (if any) is open so transitions are explicit and
/// deterministic.
#[derive(Debug, Clone, PartialEq, Eq)]
enum BlockState {
    /// No content block is currently open.
    Idle,
    /// A `thinking` block is open at the given content-block index.
    Thinking { index: usize },
    /// A `text` block is open at the given content-block index.
    Text { index: usize },
    /// A `tool_use` block is open. `index` is the Anthropic content-block index;
    /// `tool_index` is the OpenAI tool-call index this block corresponds to.
    ToolUse {
        index: usize,
        tool_index: usize,
        id: String,
        name: String,
    },
}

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
    /// How upstream reasoning is exposed to the client.
    reasoning_mode: ReasoningMode,
    /// Whether `message_start` has been emitted.
    message_started: bool,
    /// Whether the terminal events have been emitted.
    finished: bool,
    /// The next Anthropic content-block index (monotonically increasing).
    next_block_index: usize,
    /// The currently-open content block.
    block_state: BlockState,
    /// Tool-call state keyed by the OpenAI choice tool index.
    tool_calls: std::collections::BTreeMap<usize, ToolCallState>,
    /// The upstream finish reason (if seen).
    finish_reason: Option<String>,
    /// Cumulative input tokens reported by the upstream (if any).
    input_tokens: Option<u64>,
    /// Cumulative output tokens reported by the upstream (if any).
    output_tokens: Option<u64>,
    /// Whether an error occurred upstream (terminal).
    errored: bool,
    /// Whether reasoning was observed (for safe observability; content never
    /// logged).
    reasoning_present: bool,
}

impl AnthropicStreamTranslator {
    /// Create a new translator for a message with the given id and model.
    pub fn new(
        message_id: impl Into<String>,
        model: impl Into<String>,
        reasoning_mode: ReasoningMode,
    ) -> Self {
        Self {
            buf: String::new(),
            message_id: message_id.into(),
            model: model.into(),
            reasoning_mode,
            message_started: false,
            finished: false,
            next_block_index: 0,
            block_state: BlockState::Idle,
            tool_calls: std::collections::BTreeMap::new(),
            finish_reason: None,
            input_tokens: None,
            output_tokens: None,
            errored: false,
            reasoning_present: false,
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
        if !self.message_started {
            frames.push(self.emit_message_start());
        }

        // Close any open content block (text / thinking / active tool).
        frames.extend(self.close_current_block());

        // Close any tool blocks that were started but never became the active
        // block (defensive; does not occur with well-formed sequential streams).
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
        // Attach usage if known. Anthropic's message_delta usage carries
        // output_tokens; we include input_tokens too when the upstream reported
        // it (the final usage-only chunk), which is harmless and more complete.
        let mut usage = json!({});
        if let Some(t) = self.output_tokens {
            usage["output_tokens"] = json!(t);
        }
        if let Some(t) = self.input_tokens {
            usage["input_tokens"] = json!(t);
        }
        if usage.as_object().map(|o| !o.is_empty()).unwrap_or(false) {
            message_delta["usage"] = usage;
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

    /// Ensure `message_start` has been emitted; returns the frame if it was
    /// emitted just now.
    fn ensure_message_started(&mut self) -> Option<String> {
        if self.message_started {
            return None;
        }
        self.message_started = true;
        Some(self.emit_message_start())
    }

    /// Translate one parsed OpenAI chat-completion chunk into an Anthropic frame
    /// (possibly multiple SSE events joined by blank lines).
    fn translate_chunk(&mut self, chunk: &Value) -> Result<String, String> {
        let mut frames: Vec<String> = Vec::new();

        // Capture usage from any chunk (including usage-only chunks with empty
        // choices). This must happen before the choices check so the final
        // usage-only chunk is never dropped.
        self.capture_usage(chunk);

        if let Some(start) = self.ensure_message_started() {
            frames.push(start);
        }

        let choice = chunk
            .get("choices")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first());

        let Some(choice) = choice else {
            // No choices: a usage-only or keep-alive chunk. Emit a ping to keep
            // the downstream connection alive (usage was already captured).
            frames.push(sse_frame("ping", &json!({ "type": "ping" })));
            return Ok(frames.join("\n\n"));
        };

        let delta = choice.get("delta");

        if let Some(delta) = delta {
            // Reasoning deltas → thinking (or text / omitted per policy).
            let reasoning =
                crate::adapters::anthropic::convert::extract_reasoning_from_value(delta);
            if let Some(reasoning) = reasoning {
                if !reasoning.is_empty() {
                    self.reasoning_present = true;
                    frames.extend(self.handle_reasoning(&reasoning));
                }
            }

            // Text content delta.
            if let Some(text) = delta.get("content").and_then(|v| v.as_str()) {
                if !text.is_empty() {
                    frames.extend(self.handle_text(text));
                }
            }

            // Tool-call deltas.
            if let Some(tool_calls) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                for tc in tool_calls {
                    let tool_index = tc.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                    frames.extend(self.handle_tool_delta(tool_index, tc));
                }
            }
        }

        // Finish reason.
        if let Some(fr) = choice.get("finish_reason").and_then(|v| v.as_str()) {
            self.finish_reason = Some(fr.to_string());
        }

        Ok(frames.join("\n\n"))
    }

    /// Capture input/output token counts from a chunk's usage object, if any.
    fn capture_usage(&mut self, chunk: &Value) {
        if let Some(usage) = chunk.get("usage") {
            if let Some(t) = usage.get("prompt_tokens").and_then(|v| v.as_u64()) {
                self.input_tokens = Some(t);
            }
            if let Some(t) = usage.get("completion_tokens").and_then(|v| v.as_u64()) {
                self.output_tokens = Some(t);
            }
        }
    }

    /// Close the currently-open content block, emitting `content_block_stop`.
    fn close_current_block(&mut self) -> Vec<String> {
        match self.block_state.clone() {
            BlockState::Idle => Vec::new(),
            BlockState::Thinking { index } => {
                self.block_state = BlockState::Idle;
                vec![sse_frame(
                    "content_block_stop",
                    &json!({ "type": "content_block_stop", "index": index }),
                )]
            }
            BlockState::Text { index } => {
                self.block_state = BlockState::Idle;
                vec![sse_frame(
                    "content_block_stop",
                    &json!({ "type": "content_block_stop", "index": index }),
                )]
            }
            BlockState::ToolUse {
                index, tool_index, ..
            } => {
                self.block_state = BlockState::Idle;
                if let Some(tc) = self.tool_calls.get_mut(&tool_index) {
                    tc.stopped = true;
                }
                vec![sse_frame(
                    "content_block_stop",
                    &json!({ "type": "content_block_stop", "index": index }),
                )]
            }
        }
    }

    /// Handle a reasoning delta according to the exposure policy.
    fn handle_reasoning(&mut self, reasoning: &str) -> Vec<String> {
        match self.reasoning_mode {
            ReasoningMode::OmitWithWarning => {
                // Deliberately omitted; reasoning_present was already recorded.
                Vec::new()
            }
            ReasoningMode::TextFallback => {
                // Expose reasoning as ordinary text (merge into the text block).
                self.handle_text(reasoning)
            }
            ReasoningMode::ThinkingBlocks => {
                let mut frames = Vec::new();
                match &self.block_state {
                    BlockState::Thinking { index } => {
                        let idx = *index;
                        frames.push(sse_frame(
                            "content_block_delta",
                            &json!({
                                "type": "content_block_delta",
                                "index": idx,
                                "delta": { "type": "thinking_delta", "thinking": reasoning }
                            }),
                        ));
                    }
                    _ => {
                        // Close any open block, then open a thinking block.
                        frames.extend(self.close_current_block());
                        let idx = self.next_block_index;
                        self.next_block_index += 1;
                        self.block_state = BlockState::Thinking { index: idx };
                        frames.push(sse_frame(
                            "content_block_start",
                            &json!({
                                "type": "content_block_start",
                                "index": idx,
                                "content_block": { "type": "thinking", "thinking": "" }
                            }),
                        ));
                        frames.push(sse_frame(
                            "content_block_delta",
                            &json!({
                                "type": "content_block_delta",
                                "index": idx,
                                "delta": { "type": "thinking_delta", "thinking": reasoning }
                            }),
                        ));
                    }
                }
                frames
            }
        }
    }

    /// Handle a text content delta, opening/continuing a text block.
    fn handle_text(&mut self, text: &str) -> Vec<String> {
        let mut frames = Vec::new();
        match &self.block_state {
            BlockState::Text { index } => {
                let idx = *index;
                frames.push(sse_frame(
                    "content_block_delta",
                    &json!({
                        "type": "content_block_delta",
                        "index": idx,
                        "delta": { "type": "text_delta", "text": text }
                    }),
                ));
            }
            _ => {
                frames.extend(self.close_current_block());
                let idx = self.next_block_index;
                self.next_block_index += 1;
                self.block_state = BlockState::Text { index: idx };
                frames.push(sse_frame(
                    "content_block_start",
                    &json!({
                        "type": "content_block_start",
                        "index": idx,
                        "content_block": { "type": "text", "text": "" }
                    }),
                ));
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
        frames
    }

    /// Handle one OpenAI tool-call delta, opening/continuing the matching
    /// tool-use block and forwarding partial argument JSON.
    fn handle_tool_delta(&mut self, tool_index: usize, tc: &Value) -> Vec<String> {
        let mut frames = Vec::new();

        // Get or create the tool state, assigning a fresh content-block index.
        if !self.tool_calls.contains_key(&tool_index) {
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

        // Capture id and name from the delta (first occurrence wins).
        {
            let state = self.tool_calls.get_mut(&tool_index).unwrap();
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
        }

        // Is this tool already the active block?
        let active_tool = match &self.block_state {
            BlockState::ToolUse { tool_index: t, .. } => Some(*t),
            _ => None,
        };
        if active_tool == Some(tool_index) {
            // Already active: just forward the argument fragment.
            frames.extend(self.tool_argument_frames(tool_index, tc));
            return frames;
        }

        // Switch to this tool's block: close the current block first.
        frames.extend(self.close_current_block());

        let state = self.tool_calls.get(&tool_index).unwrap();
        if state.started {
            // Interleaved tool stream (a previously-started tool is receiving
            // deltas again). This does not occur with well-formed sequential
            // upstream streams; defensively skip rather than emit an invalid
            // reopen of a stopped block.
            return frames;
        }

        // Open this tool's block.
        let block_index = state.block_index;
        let id = state
            .id
            .clone()
            .unwrap_or_else(|| format!("toolu_nvproxy_{}", block_index));
        let name = state.name.clone().unwrap_or_default();
        if let Some(tc_state) = self.tool_calls.get_mut(&tool_index) {
            tc_state.started = true;
            tc_state.id = Some(id.clone());
        }
        self.block_state = BlockState::ToolUse {
            index: block_index,
            tool_index,
            id: id.clone(),
            name: name.clone(),
        };
        frames.push(sse_frame(
            "content_block_start",
            &json!({
                "type": "content_block_start",
                "index": block_index,
                "content_block": {
                    "type": "tool_use",
                    "id": id,
                    "name": name,
                    "input": {}
                }
            }),
        ));
        frames.extend(self.tool_argument_frames(tool_index, tc));
        frames
    }

    /// Emit an `input_json_delta` for a tool's argument fragment, if present.
    fn tool_argument_frames(&mut self, tool_index: usize, tc: &Value) -> Vec<String> {
        let Some(args) = tc
            .get("function")
            .and_then(|f| f.get("arguments"))
            .and_then(|v| v.as_str())
        else {
            return Vec::new();
        };
        if args.is_empty() {
            return Vec::new();
        }
        let Some(index) = self.tool_calls.get(&tool_index).map(|s| s.block_index) else {
            return Vec::new();
        };
        vec![sse_frame(
            "content_block_delta",
            &json!({
                "type": "content_block_delta",
                "index": index,
                "delta": {
                    "type": "input_json_delta",
                    "partial_json": args
                }
            }),
        )]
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
        AnthropicStreamTranslator::new(
            "msg_nvproxy_test",
            "nvproxy-anthropic-coding",
            ReasoningMode::ThinkingBlocks,
        )
    }

    fn push_all(t: &mut AnthropicStreamTranslator, chunk: &str) -> String {
        t.push(chunk).unwrap().concat()
    }

    #[test]
    fn text_stream_produces_correct_sequence() {
        let mut t = translator();
        let all = push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n",
        );
        assert!(all.contains("message_start"));

        let all = push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n",
        );
        assert!(all.contains("content_block_start"));
        assert!(all.contains("text_delta"));
        assert!(all.contains("Hello"));

        let all = push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"content\":\" world\"}}]}\n\n",
        );
        assert!(all.contains("world"));

        let _ = push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        );
        let fin = t.finish(false).unwrap().concat();
        assert!(fin.contains("message_delta"));
        assert!(fin.contains("message_stop"));
        assert!(fin.contains("end_turn"));
    }

    #[test]
    fn reasoning_becomes_thinking_block() {
        let mut t = translator();
        let all = push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Let me think\"}}]}\n\n",
        );
        assert!(all.contains("message_start"));
        assert!(all.contains("\"type\":\"thinking\""));
        assert!(all.contains("thinking_delta"));
        assert!(all.contains("Let me think"));

        // A second reasoning chunk continues the same thinking block: it emits
        // only a delta, no new content_block_start.
        let all = push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\" more\"}}]}\n\n",
        );
        assert!(all.contains("thinking_delta"));
        assert!(!all.contains("content_block_start"));
    }

    #[test]
    fn reasoning_then_text_closes_thinking_block() {
        let mut t = translator();
        push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"hmm\"}}]}\n\n",
        );
        let all = push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"content\":\"answer\"}}]}\n\n",
        );
        // Thinking block must be closed before the text block opens.
        assert!(all.contains("content_block_stop"));
        assert!(all.contains("\"type\":\"text\""));
        assert!(all.contains("text_delta"));
        assert!(all.contains("answer"));
    }

    #[test]
    fn reasoning_only_with_length_budget_preserves_thinking() {
        let mut t = translator();
        push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"burning tokens\"}}]}\n\n",
        );
        push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\n",
        );
        let fin = t.finish(false).unwrap().concat();
        // The thinking block is closed, and stop_reason is max_tokens.
        assert!(fin.contains("content_block_stop"));
        assert!(fin.contains("max_tokens"));
        assert!(fin.contains("message_stop"));
    }

    #[test]
    fn reasoning_mode_text_fallback_exposes_reasoning_as_text() {
        let mut t = AnthropicStreamTranslator::new("msg", "m", ReasoningMode::TextFallback);
        let all = push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"visible reasoning\"}}]}\n\n",
        );
        assert!(all.contains("text_delta"));
        assert!(all.contains("visible reasoning"));
        assert!(!all.contains("thinking_delta"));
    }

    #[test]
    fn reasoning_mode_omit_drops_reasoning() {
        let mut t = AnthropicStreamTranslator::new("msg", "m", ReasoningMode::OmitWithWarning);
        let all = push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"hidden\"}}]}\n\n",
        );
        assert!(!all.contains("thinking_delta"));
        assert!(!all.contains("hidden"));
        assert!(t.reasoning_present);
    }

    #[test]
    fn parallel_tool_calls_get_distinct_blocks() {
        let mut t = translator();
        push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n",
        );
        let all = push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_a\",\"function\":{\"name\":\"read\",\"arguments\":\"\"}},{\"index\":1,\"id\":\"call_b\",\"function\":{\"name\":\"write\",\"arguments\":\"\"}}]}}]}\n\n",
        );
        // Two distinct tool_use blocks.
        assert_eq!(all.matches("event: content_block_start").count(), 2);
        assert!(all.contains("call_a"));
        assert!(all.contains("call_b"));
    }

    #[test]
    fn partial_tool_arguments_stream_as_input_json_delta() {
        let mut t = translator();
        push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n",
        );
        let all = push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"/src/main.rs\\\"}\"}}]}}]}\n\n",
        );
        assert!(all.contains("input_json_delta"));
        assert!(all.contains("partial_json"));
    }

    #[test]
    fn tool_then_text_closes_tool_block() {
        let mut t = translator();
        push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"f\",\"arguments\":\"{}\"}}]}}]}\n\n",
        );
        let all = push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"content\":\"done\"}}]}\n\n",
        );
        assert!(all.contains("content_block_stop"));
        assert!(all.contains("text_delta"));
    }

    #[test]
    fn usage_only_final_chunk_is_captured() {
        let mut t = translator();
        push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
        );
        // Usage-only chunk with empty choices.
        let all = push_all(
            &mut t,
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\n",
        );
        assert!(all.contains("ping"));
        let fin = t.finish(false).unwrap().concat();
        assert!(fin.contains("\"output_tokens\":5"));
        assert!(fin.contains("\"input_tokens\":10"));
    }

    #[test]
    fn done_and_finish_emit_terminal_once() {
        let mut t = translator();
        push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\n",
        );
        push_all(&mut t, "data: [DONE]\n\n");
        let fin1 = t.finish(false).unwrap().concat();
        // Exactly one message_stop event (count the SSE event line, which
        // appears once per frame; the JSON body also contains the string).
        assert_eq!(fin1.matches("event: message_stop").count(), 1);
        // A second finish is a no-op.
        let fin2 = t.finish(false).unwrap().concat();
        assert!(fin2.is_empty());
    }

    #[test]
    fn error_finish_emits_error_not_success() {
        let mut t = translator();
        push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\n",
        );
        let fin = t.finish(true).unwrap().concat();
        assert!(fin.contains("\"type\":\"error\""));
        assert!(!fin.contains("message_stop"));
    }

    #[test]
    fn split_events_across_chunks_are_reassembled() {
        let mut t = translator();
        // Split a single event across two transport chunks.
        let all = push_all(&mut t, "data: {\"choices\":[{\"delta\":{\"con");
        assert!(all.is_empty());
        let all = push_all(&mut t, "tent\":\"hello\"}}]}\n\n");
        assert!(all.contains("hello"));
    }

    #[test]
    fn multiple_events_in_one_chunk() {
        let mut t = translator();
        let all = push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"b\"}}]}\n\n",
        );
        assert!(all.contains("\"a\""));
        assert!(all.contains("\"b\""));
    }

    #[test]
    fn crlf_line_endings_handled() {
        let mut t = translator();
        let all = push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"content\":\"crlf\"}}]}\r\n\r\n",
        );
        assert!(all.contains("crlf"));
    }

    #[test]
    fn block_indexes_are_monotonic() {
        let mut t = translator();
        push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"r\"}}]}\n\n",
        );
        push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"content\":\"t\"}}]}\n\n",
        );
        push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c\",\"function\":{\"name\":\"f\",\"arguments\":\"{}\"}}]}}]}\n\n",
        );
        // thinking=0, text=1, tool=2
        assert_eq!(t.next_block_index, 3);
    }
}
