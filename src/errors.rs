//! Centralized error types and HTTP error responses.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use thiserror::Error;

/// The single error type used across the proxy.
#[derive(Debug, Error)]
pub enum Error {
    /// Request body exceeded the configured size limit.
    #[error("request body exceeds the configured limit of {limit} bytes")]
    PayloadTooLarge { limit: usize },

    /// Incoming request was not valid JSON.
    #[error("invalid JSON in request body: {0}")]
    InvalidJson(String),

    /// A required field was missing or invalid.
    #[error("invalid request: {0}")]
    BadRequest(String),

    /// The requested model is not available under the current configuration.
    #[error("unknown model: {0}")]
    UnknownModel(String),

    /// Client authentication failed.
    #[error("unauthorized")]
    Unauthorized,

    /// Authentication is required but no proxy API key is configured.
    #[error("authentication is enabled but no proxy API key is configured")]
    AuthNotConfigured,

    /// The NVIDIA provider is not configured with an API key.
    #[error("NVIDIA provider is not configured: missing API key in environment variable {env}")]
    ProviderNotConfigured { env: String },

    /// Concurrency limit reached and the overload timeout elapsed.
    #[error("server is at capacity, please retry later")]
    Overloaded,

    /// The upstream returned an HTTP error status.
    #[error("upstream returned HTTP {status}")]
    Upstream { status: u16, body: String },

    /// A connection or transport error talking to the upstream.
    #[error("upstream connection error: {0}")]
    UpstreamConnect(String),

    /// The upstream request timed out.
    #[error("upstream request timed out")]
    UpstreamTimeout,

    /// The upstream response could not be parsed.
    #[error("malformed upstream response: {0}")]
    MalformedUpstream(String),

    /// The response was committed (headers/bytes sent) and an error occurred.
    /// These cannot be converted into a JSON error response.
    #[error("stream interrupted: {0}")]
    StreamInterrupted(String),

    /// Catch-all for unexpected internal errors.
    #[error("internal error")]
    Internal,
}

impl Error {
    /// The HTTP status code associated with this error.
    pub fn status(&self) -> StatusCode {
        match self {
            Error::PayloadTooLarge { .. } => StatusCode::PAYLOAD_TOO_LARGE,
            Error::InvalidJson(_) | Error::BadRequest(_) => StatusCode::BAD_REQUEST,
            Error::UnknownModel(_) => StatusCode::BAD_REQUEST,
            Error::Unauthorized | Error::AuthNotConfigured => StatusCode::UNAUTHORIZED,
            Error::ProviderNotConfigured { .. } => StatusCode::SERVICE_UNAVAILABLE,
            Error::Overloaded => StatusCode::SERVICE_UNAVAILABLE,
            Error::Upstream { status, .. } => {
                StatusCode::from_u16(*status).unwrap_or(StatusCode::BAD_GATEWAY)
            }
            Error::UpstreamConnect(_) => StatusCode::BAD_GATEWAY,
            Error::UpstreamTimeout => StatusCode::GATEWAY_TIMEOUT,
            Error::MalformedUpstream(_) => StatusCode::BAD_GATEWAY,
            Error::StreamInterrupted(_) => StatusCode::INTERNAL_SERVER_ERROR,
            Error::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// A short, stable error `type` string for OpenAI-compatible errors.
    pub fn error_type(&self) -> &'static str {
        match self {
            Error::PayloadTooLarge { .. } => "payload_too_large",
            Error::InvalidJson(_) => "invalid_request_error",
            Error::BadRequest(_) => "invalid_request_error",
            Error::UnknownModel(_) => "invalid_request_error",
            Error::Unauthorized => "authentication_error",
            Error::AuthNotConfigured => "configuration_error",
            Error::ProviderNotConfigured { .. } => "configuration_error",
            Error::Overloaded => "rate_limit_error",
            Error::Upstream { .. } => "upstream_error",
            Error::UpstreamConnect(_) => "upstream_error",
            Error::UpstreamTimeout => "timeout_error",
            Error::MalformedUpstream(_) => "upstream_error",
            Error::StreamInterrupted(_) => "stream_error",
            Error::Internal => "internal_error",
        }
    }

    /// A stable machine-readable code.
    pub fn code(&self) -> &'static str {
        match self {
            Error::PayloadTooLarge { .. } => "request_too_large",
            Error::InvalidJson(_) => "invalid_json",
            Error::BadRequest(_) => "bad_request",
            Error::UnknownModel(_) => "model_not_found",
            Error::Unauthorized => "invalid_api_key",
            Error::AuthNotConfigured => "auth_not_configured",
            Error::ProviderNotConfigured { .. } => "provider_not_configured",
            Error::Overloaded => "server_overloaded",
            Error::Upstream { status, .. } => match status {
                400 => "invalid_request",
                401 => "authentication_error",
                403 => "permission_denied",
                404 => "model_not_found",
                408 => "timeout",
                429 => "rate_limit_exceeded",
                _ => "provider_error",
            },
            Error::UpstreamConnect(_) => "connection_error",
            Error::UpstreamTimeout => "timeout",
            Error::MalformedUpstream(_) => "malformed_response",
            Error::StreamInterrupted(_) => "stream_interrupted",
            Error::Internal => "internal_error",
        }
    }

    /// A client-safe message. Never includes secrets or internal details.
    pub fn client_message(&self) -> String {
        match self {
            Error::PayloadTooLarge { limit } => {
                format!("Request body exceeds the maximum allowed size of {limit} bytes")
            }
            Error::InvalidJson(_) => "The request body is not valid JSON".to_string(),
            Error::BadRequest(msg) => msg.clone(),
            Error::UnknownModel(model) => {
                format!("The model '{model}' is not available. Check your model configuration.")
            }
            Error::Unauthorized => "Invalid or missing authentication credentials".to_string(),
            Error::AuthNotConfigured => {
                "Authentication is enabled but the server has no proxy API key configured"
                    .to_string()
            }
            Error::ProviderNotConfigured { env } => {
                format!(
                    "The NVIDIA provider is not configured. Set the {env} environment variable."
                )
            }
            Error::Overloaded => {
                "The server has reached its concurrency limit. Please retry later.".to_string()
            }
            Error::Upstream { status, body } => {
                // Include a trimmed upstream body only when it looks like a safe
                // provider message; never include headers or credentials.
                let snippet = sanitize_upstream_body(body);
                if snippet.is_empty() {
                    format!("Upstream provider returned HTTP {status}")
                } else {
                    format!("Upstream provider returned HTTP {status}: {snippet}")
                }
            }
            Error::UpstreamConnect(_) => "Failed to connect to the upstream provider".to_string(),
            Error::UpstreamTimeout => "The upstream provider request timed out".to_string(),
            Error::MalformedUpstream(_) => {
                "The upstream provider returned a malformed response".to_string()
            }
            Error::StreamInterrupted(_) => "The response stream was interrupted".to_string(),
            Error::Internal => "An internal error occurred".to_string(),
        }
    }

    /// Render this error as an OpenAI-compatible JSON error response.
    pub fn to_openai_error(&self) -> Value {
        json!({
            "error": {
                "message": self.client_message(),
                "type": self.error_type(),
                "code": self.code(),
            }
        })
    }

    /// The Anthropic error `type` for this error, mapped from the HTTP status
    /// and error category per the Anthropic error contract.
    pub fn anthropic_error_type(&self) -> &'static str {
        match self.status().as_u16() {
            400 => "invalid_request_error",
            401 => "authentication_error",
            403 => "permission_error",
            404 => "not_found_error",
            413 => "request_too_large",
            429 => "rate_limit_error",
            503 => "overloaded_error",
            504 => "timeout_error",
            // 500, 502 and anything else map to api_error.
            _ => "api_error",
        }
    }

    /// Render this error as an Anthropic-compatible JSON error response.
    ///
    /// Never reveals NVIDIA API keys, stack traces, or internal details; the
    /// message is the same sanitized client message used for OpenAI errors.
    pub fn to_anthropic_error(&self) -> Value {
        json!({
            "type": "error",
            "error": {
                "type": self.anthropic_error_type(),
                "message": self.client_message(),
            }
        })
    }

    /// The Google Gemini API error status string for this error, mapped from
    /// the HTTP status per the Gemini API error contract (`google.rpc.Code`
    /// names). Gemini clients read `error.status` and `error.message`.
    pub fn gemini_error_status(&self) -> &'static str {
        match self.status().as_u16() {
            400 => "INVALID_ARGUMENT",
            401 | 403 => "PERMISSION_DENIED",
            404 => "NOT_FOUND",
            413 => "INVALID_ARGUMENT",
            429 => "RESOURCE_EXHAUSTED",
            501 => "UNIMPLEMENTED",
            503 => "UNAVAILABLE",
            504 => "DEADLINE_EXCEEDED",
            // 500 and anything else map to INTERNAL.
            _ => "INTERNAL",
        }
    }

    /// Render this error as a Google Gemini-compatible JSON error response.
    ///
    /// Shape: `{ "error": { "code", "message", "status" } }`. Never reveals
    /// NVIDIA API keys, stack traces, or internal details.
    pub fn to_gemini_error(&self) -> Value {
        json!({
            "error": {
                "code": self.status().as_u16(),
                "message": self.client_message(),
                "status": self.gemini_error_status(),
            }
        })
    }
}

/// Trim and sanitize an upstream error body so we never leak internal details.
fn sanitize_upstream_body(body: &str) -> String {
    // Only surface short, single-line bodies that look like provider messages.
    let trimmed = body.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return String::new();
    }
    // Drop anything that looks like it contains a key or auth material.
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("api_key") || lower.contains("authorization") || lower.contains("bearer") {
        return String::new();
    }
    // Collapse whitespace to a single line.
    trimmed.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let status = self.status();
        // Log at appropriate level without leaking secrets.
        match &self {
            Error::Internal | Error::MalformedUpstream(_) | Error::StreamInterrupted(_) => {
                tracing::error!(error = %self, "request failed");
            }
            Error::UpstreamConnect(_) | Error::UpstreamTimeout => {
                tracing::warn!(error = %self, "upstream failure");
            }
            _ => {
                tracing::debug!(error = %self, "request rejected");
            }
        }
        let body = Json(self.to_openai_error());
        (status, body).into_response()
    }
}

/// Newtype wrapper so we can return a serde_json::Value as a JSON response.
struct Json(Value);

impl IntoResponse for Json {
    fn into_response(self) -> Response {
        (StatusCode::OK, axum::Json(self.0)).into_response()
    }
}

/// Convenience: build an [`Error::Upstream`] from a reqwest response.
pub fn upstream_error_from_response(status: u16, body: String) -> Error {
    Error::Upstream { status, body }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_codes_map_correctly() {
        assert_eq!(Error::Unauthorized.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(Error::Overloaded.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            Error::Upstream {
                status: 429,
                body: String::new()
            }
            .status(),
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            Error::Upstream {
                status: 500,
                body: String::new()
            }
            .status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }

    #[test]
    fn upstream_body_is_sanitized() {
        // Secrets are stripped.
        assert!(sanitize_upstream_body(r#"{"error":"api_key=sk-***"}"#).is_empty());
        assert!(sanitize_upstream_body("Bearer token xyz").is_empty());
        // Normal short messages pass through.
        assert_eq!(
            sanitize_upstream_body("rate limit exceeded"),
            "rate limit exceeded"
        );
        // Long bodies are dropped.
        let long = "x".repeat(600);
        assert!(sanitize_upstream_body(&long).is_empty());
    }

    #[test]
    fn openai_error_shape() {
        let err = Error::BadRequest("missing field".into());
        let v = err.to_openai_error();
        assert_eq!(v["error"]["type"], "invalid_request_error");
        assert_eq!(v["error"]["code"], "bad_request");
        assert_eq!(v["error"]["message"], "missing field");
    }
}
