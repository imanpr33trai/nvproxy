//! OpenAI Responses API adapter (`POST /v1/responses`).
//!
//! Translates Responses requests into the existing NVIDIA Chat Completions
//! pipeline and back, enabling the OpenAI Codex CLI (and other Responses
//! clients) to drive NVIDIA-backed models through nvproxy. Reuses the shared
//! NVIDIA client, model catalogue, concurrency permit, request guard, metrics,
//! and streaming lifecycle — it does not introduce a second inference pipeline
//! or NVIDIA client.
//!
//! Modules:
//! - [`types`]: typed Responses request/input-item representations.
//! - [`request`]: pure Responses → Chat Completions request translation.
//! - [`response`]: pure Chat Completions → Responses response translation.
//! - [`stream`]: stateful incremental Responses SSE translator.
//! - [`errors`]: Responses-compatible error formatting.

pub mod errors;
pub mod request;
pub mod response;
pub mod stream;
pub mod types;

pub use request::responses_request_to_chat;
pub use response::chat_response_to_responses;
pub use stream::ResponsesStreamTranslator;
pub use types::ResponsesRequest;
