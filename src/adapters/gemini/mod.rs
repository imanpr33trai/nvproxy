//! Google Gemini GenerateContent protocol adapter.
//!
//! Translates the native Gemini Developer API (`/v1beta/models/*`) into the
//! existing NVIDIA Chat Completions pipeline and back. Reuses the shared
//! NVIDIA client, model catalogue, auth, concurrency, metrics, and streaming
//! lifecycle — it does not introduce a second inference pipeline.
//!
//! Modules:
//! - [`request`]: Gemini request → OpenAI Chat Completions conversion.
//! - [`response`]: OpenAI response → Gemini `GenerateContentResponse`.
//! - [`stream`]: incremental OpenAI SSE → Gemini SSE translation.
//! - [`models`]: Gemini model-list / get-model serializers over the catalogue.
//! - [`tokens`]: Gemini `countTokens` (estimator-backed).

pub mod models;
pub mod request;
pub mod response;
pub mod stream;
pub mod tokens;
