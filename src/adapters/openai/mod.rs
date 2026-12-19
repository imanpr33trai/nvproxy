//! OpenAI protocol adapters.

pub mod chat;
pub mod responses;

pub use chat::OpenAiChatAdapter;
pub use responses::OpenAiResponsesAdapter;
