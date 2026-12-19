//! OpenAI Responses-style adapter (P1, not yet implemented).
//!
//! This adapter is a placeholder. It is registered only when the Responses
//! protocol is fully implemented and tested. See docs/API_COMPATIBILITY.md.

use serde_json::Value;

use super::super::traits::{NormalizedRequest, ProtocolAdapter};
use crate::errors::Error;

/// The OpenAI Responses protocol adapter.
pub struct OpenAiResponsesAdapter;

impl ProtocolAdapter for OpenAiResponsesAdapter {
    fn protocol(&self) -> &'static str {
        "responses"
    }

    fn normalize(&self, _body: Value) -> Result<NormalizedRequest, Error> {
        // Not implemented: the Responses adapter is pending real protocol
        // inspection. Returning an explicit error rather than silently
        // pretending to support it.
        Err(Error::BadRequest(
            "the /v1/responses adapter is not implemented yet".into(),
        ))
    }
}
