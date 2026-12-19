//! Anthropic Messages adapter (P1, not yet implemented).
//!
//! This adapter is a placeholder. It is registered only when the Anthropic
//! Messages protocol is fully implemented and tested. See docs/API_COMPATIBILITY.md.

use serde_json::Value;

use super::super::traits::{NormalizedRequest, ProtocolAdapter};
use crate::errors::Error;

/// The Anthropic Messages protocol adapter.
pub struct AnthropicMessagesAdapter;

impl ProtocolAdapter for AnthropicMessagesAdapter {
    fn protocol(&self) -> &'static str {
        "anthropic"
    }

    fn normalize(&self, _body: Value) -> Result<NormalizedRequest, Error> {
        // Not implemented: the Anthropic Messages adapter is pending real
        // protocol inspection. Returning an explicit error rather than silently
        // pretending to support it.
        Err(Error::BadRequest(
            "the /v1/messages adapter is not implemented yet".into(),
        ))
    }
}
