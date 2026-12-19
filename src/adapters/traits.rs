//! Adapter traits.
//!
//! Protocol adapters translate an incoming agent API into the internal
//! representation and back. They must NOT perform network requests; that is
//! the provider's responsibility.

use serde_json::Value;

use crate::errors::Error;

/// The result of normalizing an incoming request: the resolved upstream model
/// and the (possibly transformed) request body to send upstream.
#[derive(Debug, Clone)]
pub struct NormalizedRequest {
    /// The resolved upstream model id.
    pub model: String,
    /// Whether the client requested streaming.
    pub stream: bool,
    /// The outbound request body (already normalized for the provider).
    pub body: Value,
}

/// A protocol adapter translates an incoming request into a normalized form.
pub trait ProtocolAdapter: Send + Sync {
    /// The canonical protocol name (e.g. "openai", "anthropic", "responses").
    fn protocol(&self) -> &'static str;

    /// Normalize an incoming request body into a [`NormalizedRequest`].
    fn normalize(&self, body: Value) -> Result<NormalizedRequest, Error>;
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyAdapter;

    impl ProtocolAdapter for DummyAdapter {
        fn protocol(&self) -> &'static str {
            "dummy"
        }
        fn normalize(&self, body: Value) -> Result<NormalizedRequest, Error> {
            Ok(NormalizedRequest {
                model: "dummy-model".into(),
                stream: false,
                body,
            })
        }
    }

    #[test]
    fn dummy_adapter_normalizes() {
        let adapter = DummyAdapter;
        let out = adapter.normalize(serde_json::json!({"x": 1})).unwrap();
        assert_eq!(out.model, "dummy-model");
        assert!(!out.stream);
    }
}
