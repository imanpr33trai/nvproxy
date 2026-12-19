//! Anthropic protocol adapters.

pub mod convert;
pub mod messages;
pub mod stream;

pub use messages::AnthropicMessagesAdapter;
