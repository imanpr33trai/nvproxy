//! HTTP route handlers.

pub mod chat;
pub mod health;
pub mod metrics;
pub mod models;

pub use chat::chat_completions;
pub use health::{health, ready};
pub use metrics::metrics;
pub use models::models;
