//! Protocol adapters.

pub mod anthropic;
pub mod gemini;
pub mod openai;
pub mod responses;
pub mod traits;

pub use traits::{NormalizedRequest, ProtocolAdapter};
