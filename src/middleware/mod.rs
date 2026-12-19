//! HTTP middleware.

pub mod auth;
pub mod request_id;

pub use auth::{authenticate, require_auth};
pub use request_id::{RequestId, request_id};
