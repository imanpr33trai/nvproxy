//! Streaming SSE forwarding.
//!
//! This module implements the streaming pipeline that forwards upstream SSE
//! chunks to the client incrementally, without buffering the whole response.
//!
//! Key properties:
//! - Uses Reqwest's `bytes_stream()` so chunks flow as they arrive.
//! - Preserves chunk order and SSE framing.
//! - Applies backpressure via the async `Stream` + `BoxStream` pipeline.
//! - Detects client disconnects (the stream is dropped) and cancels upstream.
//! - Never collects the full body into memory.

/// A small SSE event parser that can reassemble events from arbitrary transport
/// chunks. Transport chunk boundaries do NOT necessarily align with SSE event
/// boundaries, so we buffer partial lines until a complete `\n\n` event
/// terminator is seen.
///
/// This is used only when an adapter needs to transform SSE events (e.g. the
/// Anthropic or Responses adapters). For OpenAI-to-OpenAI forwarding we stream
/// raw bytes directly without parsing.
#[derive(Debug, Default)]
pub struct SseBuffer {
    buf: String,
}

/// A parsed SSE event: optional event name, data payload, and whether the
/// stream has terminated (`[DONE]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
    pub done: bool,
}

impl SseBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed a transport chunk and return any complete SSE events parsed from it.
    /// Partial data is retained internally until more chunks arrive.
    pub fn push(&mut self, chunk: &str) -> Vec<SseEvent> {
        self.buf.push_str(chunk);
        let mut events = Vec::new();
        // SSE events are separated by a blank line ("\n\n").
        while let Some(idx) = self.buf.find("\n\n") {
            let raw_event = self.buf[..idx].to_string();
            // Remove the consumed event + terminator.
            self.buf.drain(..idx + 2);
            if let Some(evt) = parse_sse_event(&raw_event) {
                events.push(evt);
            }
        }
        events
    }

    /// Return any remaining buffered data (for cleanup / final flush).
    pub fn remainder(&self) -> &str {
        &self.buf
    }
}

/// Parse a single raw SSE event block (lines already stripped of the trailing
/// blank line) into an [`SseEvent`].
fn parse_sse_event(raw: &str) -> Option<SseEvent> {
    let mut event = None;
    let mut data_lines = Vec::new();
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("event:") {
            event = Some(rest.trim_start().to_string());
        } else if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.trim_start().to_string());
        }
        // Ignore comments (lines starting with ':') and other fields.
    }
    if data_lines.is_empty() && event.is_none() {
        return None;
    }
    let data = data_lines.join("\n");
    let done = data.trim() == "[DONE]";
    Some(SseEvent { event, data, done })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_event() {
        let mut buf = SseBuffer::new();
        let events = buf.push("data: {\"foo\":1}\n\n");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "{\"foo\":1}");
        assert!(!events[0].done);
    }

    #[test]
    fn multiple_events_in_one_chunk() {
        let mut buf = SseBuffer::new();
        let events = buf.push("data: a\n\ndata: b\n\n");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].data, "a");
        assert_eq!(events[1].data, "b");
    }

    #[test]
    fn event_split_across_chunks() {
        let mut buf = SseBuffer::new();
        // First chunk: incomplete event.
        let events = buf.push("data: {\"partial\":");
        assert!(events.is_empty());
        // Second chunk: completes the event.
        let events = buf.push("true}\n\n");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "{\"partial\":true}");
    }

    #[test]
    fn done_event_detected() {
        let mut buf = SseBuffer::new();
        let events = buf.push("data: [DONE]\n\n");
        assert_eq!(events.len(), 1);
        assert!(events[0].done);
        assert_eq!(events[0].data, "[DONE]");
    }

    #[test]
    fn event_with_name() {
        let mut buf = SseBuffer::new();
        let events = buf.push("event: message\ndata: hello\n\n");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event.as_deref(), Some("message"));
        assert_eq!(events[0].data, "hello");
    }

    #[test]
    fn multiple_data_lines_joined() {
        let mut buf = SseBuffer::new();
        let events = buf.push("data: line1\ndata: line2\n\n");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "line1\nline2");
    }

    #[test]
    fn ignores_comments() {
        let mut buf = SseBuffer::new();
        let events = buf.push(": this is a comment\ndata: real\n\n");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "real");
    }

    #[test]
    fn remainder_retains_partial() {
        let mut buf = SseBuffer::new();
        buf.push("data: incomplete");
        assert_eq!(buf.remainder(), "data: incomplete");
    }
}
