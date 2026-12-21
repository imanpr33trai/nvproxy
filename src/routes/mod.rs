//! HTTP route handlers.

pub mod chat;
pub mod gemini;
pub mod health;
pub mod messages;
pub mod metrics;
pub mod models;
pub mod responses;

pub use chat::chat_completions;
pub use gemini::{gemini_model_action, get_model, list_models};
pub use health::{health, ready};
pub use messages::{count_tokens, hello, messages};
pub use metrics::metrics;
pub use models::models;
pub use responses::responses;
