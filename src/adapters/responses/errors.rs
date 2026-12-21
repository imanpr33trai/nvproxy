//! Responses-compatible error formatting.
//!
//! Maps nvproxy's internal [`Error`] into the OpenAI Responses error shape:
//! `{ "error": { "type", "message", "code", "param" } }` with an appropriate
//! HTTP status. Credentials and internal details are never surfaced.

use axum::Json;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::errors::Error;

/// Render an [`Error`] as a Responses-compatible HTTP error response.
pub fn responses_error_response(err: Error) -> Response {
    let status = err.status();
    let body = error_body(&err);
    (status, Json(body)).into_response()
}

/// Build the Responses error JSON body.
pub fn error_body(err: &Error) -> Value {
    json!({
        "error": {
            "type": err.error_type(),
            "message": err.client_message(),
            "code": err.code(),
            "param": null,
        }
    })
}

/// Build a synthetic terminal `response.failed` SSE frame for errors that occur
/// after streaming has begun (where a JSON error response is no longer possible).
pub fn failed_response_frame(response_id: &str, model: &str, err: &Error) -> String {
    let resp = json!({
        "id": response_id,
        "object": "response",
        "created_at": now_secs(),
        "status": "failed",
        "error": {
            "type": err.error_type(),
            "message": err.client_message(),
            "code": err.code(),
        },
        "model": model,
    });
    let data = serde_json::to_string(&json!({ "type": "response.failed", "response": resp }))
        .unwrap_or_else(|_| "{}".to_string());
    format!("event: response.failed\ndata: {data}\n\n")
}

/// Current unix seconds.
fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bad_request_shape() {
        let body = error_body(&Error::BadRequest("bad model".into()));
        assert_eq!(body["error"]["type"], "invalid_request_error");
        assert!(body["error"]["message"].is_string());
        assert!(body["error"].get("code").is_some());
    }

    #[test]
    fn unauthorized_shape() {
        let body = error_body(&Error::Unauthorized);
        assert_eq!(body["error"]["type"], "authentication_error");
    }

    #[test]
    fn failed_frame_has_response_id() {
        let frame = failed_response_frame("resp_1", "m", &Error::Internal);
        assert!(frame.contains("event: response.failed"));
        assert!(frame.contains("resp_1"));
        assert!(frame.contains("\"status\":\"failed\""));
    }
}
