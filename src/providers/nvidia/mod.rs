//! NVIDIA provider integration.

pub mod catalog;
pub mod client;
pub mod request;
pub mod response;
pub mod streaming;
pub mod tokenizer;

pub use client::NvidiaClient;
pub use request::{ChatRequestSpec, build_chat_request, resolve_model};
pub use response::{ChatCompletion, parse_chat_response};
