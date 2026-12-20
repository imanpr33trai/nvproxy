//! Gemini SSE streaming translator.
//!
//! Converts an upstream OpenAI-style SSE stream (NVIDIA Chat Completions) into
//! the Gemini `streamGenerateContent` SSE protocol. Each `data:` line carries a
//! complete Gemini `GenerateContentResponse` chunk.
//!
//! # Design
//!
//! [`GeminiStreamTranslator`] is a stateful, incremental converter fed raw
//! transport chunks via [`GeminiStreamTranslator::push`]. It buffers only the
//! partial SSE line needed to reassemble an event (bounded) plus minimal
//! per-tool-call metadata; it never buffers the whole response.
//!
//! Transport chunk boundaries do NOT align with SSE event boundaries, so the
//! translator reassembles events across chunks, handles LF and CRLF line
//! endings, multiple `data:` fields, comments, `[DONE]`, malformed JSON, and
//! abrupt termination.
//!
//! # Function-call streaming
//!
//! NVIDIA may stream a tool call's id, name, and argument JSON across multiple
//! chunks. Each tool call is buffered independently by its OpenAI tool-call
//! index (never a single global buffer). A completed `functionCall` part is
//! emitted only after the arguments are fully received and parse as valid JSON.
//!
//! # Reasoning
//!
//! NVIDIA `reasoning_content` is NOT forwarded as Gemini thought content by
//! default (Gemini `thought`/`thoughtSignature` are a native Gemini concept;
//! fabricating them is forbidden). Reasoning is observed for safe observability
//! only. See [`GeminiStreamTranslator::new`] for the policy knob.

use serde_json::{Value, json};

/// Maximum size of a single buffered SSE event (defensive bound).
const MAX_EVENT_BYTES: usize = 1 << 20; // 1 MiB

/// State for one in-flight OpenAI tool call being streamed.
#[derive(Debug, Default, Clone)]
struct ToolCallState {
    /// The OpenAI tool-call id (may arrive in the first delta).
    id: Option<String>,
    /// The function name (may arrive in the first delta).
    name: Option<String>,
    /// Accumulated argument JSON fragments.
    arguments: String,
    /// Whether this tool call has been emitted as a completed functionCall.
    emitted: bool,
}

/// The incremental Gemini SSE translator.
#[derive(Debug)]
pub struct GeminiStreamTranslator {
    /// Buffer for the partial SSE line/event not yet terminated.
    buf: String,
    /// The Gemini-facing model name to report.
    model: String,
    /// Whether any chunk has been emitted (for the leading modelVersion).
    started: bool,
    /// Whether the terminal state has been reached.
    finished: bool,
    /// Tool-call state keyed by the OpenAI tool-call index.
    tool_calls: std::collections::BTreeMap<usize, ToolCallState>,
    /// The upstream finish reason (if seen).
    finish_reason: Option<String>,
    /// Cumulative input tokens reported by the upstream (if any).
    input_tokens: Option<u64>,
    /// Cumulative output tokens reported by the upstream (if any).
    output_tokens: Option<u64>,
    /// Reasoning token breakdown reported by the upstream (subset of output).
    reasoning_tokens: Option<u64>,
    /// Cached input token breakdown reported by the upstream (if any).
    cached_tokens: Option<u64>,
    /// Whether reasoning was observed (observability only; content never logged).
    reasoning_present: bool,
    /// Whether an error occurred upstream (terminal).
    errored: bool,
}

impl GeminiStreamTranslator {
    /// Create a new translator reporting the given Gemini model name.
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            buf: String::new(),
            model: model.into(),
            started: false,
            finished: false,
            tool_calls: std::collections::BTreeMap::new(),
            finish_reason: None,
            input_tokens: None,
            output_tokens: None,
            reasoning_tokens: None,
            cached_tokens: None,
            reasoning_present: false,
            errored: false,
        }
    }

    /// Feed a raw transport chunk and return any Gemini SSE frames ready to
    /// emit. Each frame is a complete SSE block (`data:` line + blank line).
    ///
    /// Returns an `Err` message if the upstream stream is malformed in a way
    /// that prevents safe continuation.
    pub fn push(&mut self, chunk: &str) -> Result<Vec<String>, String> {
        if self.finished {
            return Ok(Vec::new());
        }
        self.buf.push_str(chunk);

        if self.buf.len() > MAX_EVENT_BYTES {
            return Err("SSE event exceeds maximum size".into());
        }

        let mut frames = Vec::new();
        while let Some(term) = find_event_terminator(&self.buf) {
            let raw_event: String = self.buf[..term.0].to_string();
            let remainder: String = self.buf[term.1..].to_string();
            self.buf = remainder;

            if let Some(frame) = self.process_event(&raw_event)? {
                frames.push(frame);
            }
        }
        Ok(frames)
    }

    /// Finalize the stream: emit any pending completed tool calls and a final
    /// chunk carrying the finish reason and usage. Call when the upstream ends.
    ///
    /// If `errored` is true, this emits a Gemini-compatible error chunk and does
    /// NOT fabricate a successful finish.
    pub fn finish(&mut self, errored: bool) -> Result<Vec<String>, String> {
        if self.finished {
            return Ok(Vec::new());
        }
        self.finished = true;
        self.errored = errored;

        let mut frames = Vec::new();

        if errored {
            frames.push(sse_data_frame(&json!({
                "error": {
                    "code": 500,
                    "message": "Upstream stream failed before completion",
                    "status": "INTERNAL",
                }
            })));
            return Ok(frames);
        }

        // Flush any tool calls that were fully argumented but not yet emitted
        // (defensive; normally emitted during push). Collect the indices first
        // to avoid borrowing `self.tool_calls` and `self` simultaneously.
        let mut pending_parts = Vec::new();
        let indices: Vec<usize> = self.tool_calls.keys().copied().collect();
        for idx in indices {
            let needs_emit = self
                .tool_calls
                .get(&idx)
                .map(|tc| !tc.emitted)
                .unwrap_or(false);
            if needs_emit {
                if let Some(tc) = self.tool_calls.get_mut(&idx) {
                    if let Some(part) = Self::finish_tool_call(tc)? {
                        pending_parts.push(part);
                    }
                }
            }
        }

        // Build the final chunk: finish reason + usage (+ any flushed parts).
        let finish = self
            .finish_reason
            .as_deref()
            .map(crate::adapters::gemini::response::map_finish_reason)
            .unwrap_or("STOP");

        let mut candidate = json!({
            "finishReason": finish,
            "index": 0,
        });
        if !pending_parts.is_empty() {
            candidate["content"] = json!({ "role": "model", "parts": pending_parts });
        }

        let mut chunk = json!({
            "candidates": [candidate],
            "modelVersion": self.model,
        });
        if let Some(usage) = self.build_usage() {
            chunk["usageMetadata"] = usage;
        }
        frames.push(sse_data_frame(&chunk));

        Ok(frames)
    }

    /// Process one complete SSE event (the text between blank-line
    /// terminators). Returns a frame to emit, or `None`.
    fn process_event(&mut self, raw_event: &str) -> Result<Option<String>, String> {
        // Collect the `data:` payload (join multiple data lines with \n).
        let mut data_lines = Vec::new();
        for line in raw_event.lines() {
            if let Some(data) = line.strip_prefix("data:") {
                data_lines.push(data.trim_start());
            }
            // Ignore `event:`, `id:`, `retry:` and comment (`:`) lines.
        }
        if data_lines.is_empty() {
            return Ok(None);
        }
        let data = data_lines.join("\n");

        if data == "[DONE]" {
            return Ok(None);
        }

        let chunk: Value = match serde_json::from_str(&data) {
            Ok(v) => v,
            Err(_) => {
                // Malformed JSON: skip rather than fail the stream.
                return Ok(None);
            }
        };

        self.translate_chunk(&chunk)
    }

    /// Translate one parsed OpenAI chunk into a Gemini SSE frame.
    ///
    /// Returns `Ok(None)` for chunks that carry nothing client-visible (see the
    /// empty-frame suppression below).
    fn translate_chunk(&mut self, chunk: &Value) -> Result<Option<String>, String> {
        self.capture_usage(chunk);

        let mut parts: Vec<Value> = Vec::new();

        let choice = chunk
            .get("choices")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first());

        if let Some(choice) = choice {
            let delta = choice.get("delta");

            if let Some(delta) = delta {
                // Reasoning: observe only; never fabricate Gemini thoughts.
                if let Some(reasoning) = extract_reasoning(delta) {
                    if !reasoning.is_empty() {
                        self.reasoning_present = true;
                    }
                }

                // Text delta.
                if let Some(text) = delta.get("content").and_then(|v| v.as_str()) {
                    if !text.is_empty() {
                        parts.push(json!({ "text": text }));
                    }
                }

                // Tool-call deltas: accumulate per index.
                if let Some(tool_calls) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                    for tc in tool_calls {
                        let tool_index =
                            tc.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                        if let Some(part) = self.accumulate_tool_delta(tool_index, tc)? {
                            parts.push(part);
                        }
                    }
                }
            }

            if let Some(fr) = choice.get("finish_reason").and_then(|v| v.as_str()) {
                self.finish_reason = Some(fr.to_string());
            }
        }

        // Skip chunks that carry no client-visible content parts. This covers:
        //  - reasoning-only / role-only deltas (under the default policy),
        //  - usage-only chunks (NVIDIA's final usage is surfaced on the terminal
        //    chunk emitted by `finish()`), and
        //  - the finish_reason chunk itself (its finish reason is captured in
        //    `self.finish_reason` and emitted on the terminal `finish()` chunk).
        // Emitting an empty-candidate frame for any of these would be noise.
        if parts.is_empty() {
            return Ok(None);
        }

        let candidate = json!({
            "index": 0,
            "content": { "role": "model", "parts": parts },
        });

        let out = json!({
            "candidates": [candidate],
            "modelVersion": self.model,
        });

        self.started = true;
        Ok(Some(sse_data_frame(&out)))
    }

    /// Accumulate one tool-call delta. Returns a completed `functionCall` part
    /// when the call's arguments are complete and valid JSON, else `None`.
    fn accumulate_tool_delta(
        &mut self,
        tool_index: usize,
        tc: &Value,
    ) -> Result<Option<Value>, String> {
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

        // Emit a completed functionCall only when we have a name and the
        // arguments parse as valid JSON. We attempt to parse on each delta; the
        // first time it succeeds with a name present, we emit and mark emitted.
        if state.emitted {
            return Ok(None);
        }
        let Some(name) = state.name.clone() else {
            return Ok(None);
        };
        if state.arguments.trim().is_empty() {
            // Wait for arguments (could be an empty object streamed as "{}").
            return Ok(None);
        }
        let args: Value = match serde_json::from_str(&state.arguments) {
            Ok(v) => v,
            Err(_) => {
                // Incomplete or malformed so far; wait for more (or drop at end).
                return Ok(None);
            }
        };

        state.emitted = true;
        let mut fc = json!({ "name": name, "args": args });
        if let Some(id) = state.id.clone() {
            fc["id"] = json!(id);
        }
        Ok(Some(json!({ "functionCall": fc })))
    }

    /// Emit a completed tool call at finish time (if it has a name and valid
    /// args). Returns the part or `None`.
    fn finish_tool_call(state: &mut ToolCallState) -> Result<Option<Value>, String> {
        if state.emitted {
            return Ok(None);
        }
        let Some(name) = state.name.clone() else {
            return Ok(None);
        };
        let args: Value = if state.arguments.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&state.arguments)
                .map_err(|_| "tool_call arguments are not valid JSON".to_string())?
        };
        state.emitted = true;
        let mut fc = json!({ "name": name, "args": args });
        if let Some(id) = state.id.clone() {
            fc["id"] = json!(id);
        }
        Ok(Some(json!({ "functionCall": fc })))
    }

    /// Capture input/output token counts from a chunk's usage object.
    ///
    /// Also captures reasoning and cached token breakdowns when NVIDIA reports
    /// them, so they can be surfaced as Gemini `usageMetadata` detail fields.
    /// Reasoning tokens are a *breakdown* of `completion_tokens` (already
    /// counted in `output_tokens`), never added on top.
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

    /// Build Gemini usageMetadata from captured counts.
    ///
    /// Only reports `thoughtsTokenCount` / `cachedContentTokenCount` when the
    /// upstream actually provided them. Reasoning tokens are a subset of
    /// `candidatesTokenCount`, so they are never added into the total.
    fn build_usage(&self) -> Option<Value> {
        let input = self.input_tokens?;
        let output = self.output_tokens?;
        let mut usage = json!({
            "promptTokenCount": input,
            "candidatesTokenCount": output,
            "totalTokenCount": input + output,
        });
        if let Some(r) = self.reasoning_tokens {
            usage["thoughtsTokenCount"] = json!(r);
        }
        if let Some(c) = self.cached_tokens {
            usage["cachedContentTokenCount"] = json!(c);
        }
        Some(usage)
    }
}

/// Extract reasoning text from an OpenAI delta (`reasoning_content` or
/// `reasoning`).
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

/// Build a Gemini SSE frame: a single `data:` line plus a trailing blank line.
///
/// Gemini's streaming protocol uses `data:` lines carrying JSON (no named
/// events), so this differs from the Anthropic `event:`+`data:` framing.
fn sse_data_frame(data: &Value) -> String {
    let data_str = serde_json::to_string(data).unwrap_or_else(|_| "{}".to_string());
    format!("data: {data_str}\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn translator() -> GeminiStreamTranslator {
        GeminiStreamTranslator::new("models/test")
    }

    fn push_all(t: &mut GeminiStreamTranslator, chunk: &str) -> String {
        t.push(chunk).unwrap().concat()
    }

    #[test]
    fn text_delta_emits_gemini_chunk() {
        let mut t = translator();
        let all = push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n",
        );
        assert!(all.starts_with("data: "));
        assert!(all.contains("\"text\":\"Hello\""));
        assert!(all.contains("\"modelVersion\":\"models/test\""));
        assert!(all.ends_with("\n\n"));
    }

    #[test]
    fn done_is_not_forwarded() {
        let mut t = translator();
        let all = push_all(&mut t, "data: [DONE]\n\n");
        assert!(all.is_empty());
        assert!(!all.contains("[DONE]"));
    }

    #[test]
    fn finish_emits_finish_reason_and_usage() {
        let mut t = translator();
        push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
        );
        push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        );
        push_all(
            &mut t,
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\n",
        );
        let fin = t.finish(false).unwrap().concat();
        assert!(fin.contains("\"finishReason\":\"STOP\""));
        assert!(fin.contains("\"promptTokenCount\":10"));
        assert!(fin.contains("\"candidatesTokenCount\":5"));
    }

    #[test]
    fn usage_in_finish_chunk_is_emitted() {
        // Real NVIDIA sends the usage object in the SAME chunk as the final
        // finish_reason (not a separate usage-only chunk). The usage is captured
        // and surfaced on the terminal chunk emitted by `finish()`, including the
        // reasoning/cached breakdowns.
        let mut t = translator();
        push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"content\":\"One\"}}]}\n\n",
        );
        push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":29,\"completion_tokens\":129,\"total_tokens\":158,\"prompt_tokens_details\":{\"cached_tokens\":0},\"completion_tokens_details\":{\"reasoning_tokens\":122}}}\n\n",
        );
        let fin = t.finish(false).unwrap().concat();
        // The terminal chunk carries the finish reason AND the usageMetadata.
        assert!(
            fin.contains("usageMetadata"),
            "terminal chunk should emit usageMetadata: {fin}"
        );
        assert!(fin.contains("\"promptTokenCount\":29"));
        assert!(fin.contains("\"candidatesTokenCount\":129"));
        assert!(fin.contains("\"thoughtsTokenCount\":122"));
        assert!(fin.contains("\"finishReason\":\"STOP\""));
    }

    #[test]
    fn tool_call_streamed_across_chunks() {
        let mut t = translator();
        // First chunk: id + name + first arg fragment.
        let all1 = push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n",
        );
        // The functionCall is not complete yet (invalid JSON), so no functionCall part.
        assert!(!all1.contains("functionCall"));
        // Second chunk: completing the arguments.
        let all2 = push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"/x\\\"}\"}}]}}]}\n\n",
        );
        assert!(all2.contains("functionCall"));
        assert!(all2.contains("\"name\":\"read\""));
        assert!(all2.contains("\"id\":\"c1\""));
        assert!(all2.contains("/x"));
    }

    #[test]
    fn parallel_tool_calls_buffered_independently() {
        let mut t = translator();
        // Both tool calls have complete, valid args in one chunk, so they are
        // emitted as completed functionCall parts during push (not held to end).
        let pushed = push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"a\",\"function\":{\"name\":\"fa\",\"arguments\":\"{}\"}},{\"index\":1,\"id\":\"b\",\"function\":{\"name\":\"fb\",\"arguments\":\"{\\\"x\\\":1}\"}}]}}]}\n\n",
        );
        let fin = t.finish(false).unwrap().concat();
        let all = format!("{pushed}{fin}");
        // Both completed function calls appear, with distinct names/ids.
        assert!(all.contains("\"name\":\"fa\""));
        assert!(all.contains("\"name\":\"fb\""));
        assert!(all.contains("\"id\":\"a\""));
        assert!(all.contains("\"id\":\"b\""));
    }

    #[test]
    fn split_events_across_chunks_reassembled() {
        let mut t = translator();
        let all1 = push_all(&mut t, "data: {\"choices\":[{\"delta\":{\"con");
        assert!(all1.is_empty());
        let all2 = push_all(&mut t, "tent\":\"hello\"}}]}\n\n");
        assert!(all2.contains("hello"));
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
    fn crlf_handled() {
        let mut t = translator();
        let all = push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"content\":\"crlf\"}}]}\r\n\r\n",
        );
        assert!(all.contains("crlf"));
    }

    #[test]
    fn error_finish_does_not_fabricate_success() {
        let mut t = translator();
        push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\n",
        );
        let fin = t.finish(true).unwrap().concat();
        assert!(fin.contains("\"status\":\"INTERNAL\""));
        assert!(!fin.contains("\"finishReason\":\"STOP\""));
    }

    #[test]
    fn reasoning_not_forwarded_as_thought() {
        let mut t = translator();
        let all = push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"hidden reasoning\"}}]}\n\n",
        );
        // Reasoning is observed but not emitted as a thought part.
        assert!(!all.contains("hidden reasoning"));
        assert!(!all.contains("\"thought\":true"));
        assert!(t.reasoning_present);
    }

    #[test]
    fn duplicate_finish_is_noop() {
        let mut t = translator();
        push_all(
            &mut t,
            "data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\n",
        );
        let fin1 = t.finish(false).unwrap();
        assert!(!fin1.is_empty());
        let fin2 = t.finish(false).unwrap();
        assert!(fin2.is_empty());
    }

    #[test]
    fn malformed_json_chunk_skipped() {
        let mut t = translator();
        let all = push_all(&mut t, "data: {not valid json\n\n");
        assert!(all.is_empty());
    }
}
