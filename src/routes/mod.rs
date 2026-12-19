//! HTTP route handlers.

pub mod chat;
pub mod health;
pub mod messages;
pub mod metrics;
pub mod models;

pub use chat::chat_completions;
pub use health::{health, ready};
pub use messages::{count_tokens, hello, messages};
pub use metrics::metrics;
pub use models::models;
