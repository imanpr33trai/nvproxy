//! Local API authentication middleware.
//!
//! Validates the incoming `Authorization: Bearer <key>` header against the
//! configured proxy API key using constant-time comparison. The incoming
//! credential is NEVER forwarded upstream.

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::errors::Error;
use crate::state::AppState;

/// Middleware that enforces proxy API authentication when enabled.
///
/// The state is provided via `from_fn_with_state`, so this does not depend on
/// the state being present in request extensions. Public endpoints (health,
/// readiness, metrics) are exempt from authentication.
pub async fn require_auth(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let path = request.uri().path().to_string();
    // Public endpoints do not require authentication.
    if is_public_path(&path) {
        return next.run(request).await;
    }
    match authenticate(&state, &request) {
        Ok(()) => next.run(request).await,
        Err(err) => {
            // Return the error in the format expected by the client protocol:
            // Gemini-format for Gemini routes, Anthropic-format for Anthropic
            // routes, OpenAI-format otherwise.
            if is_gemini_path(&path) {
                gemini_error_response(err)
            } else if is_anthropic_path(&path) {
                anthropic_error_response(err)
            } else {
                err.into_response()
            }
        }
    }
}

/// Whether a path belongs to the Anthropic Messages API.
fn is_anthropic_path(path: &str) -> bool {
    path == "/v1/messages" || path.starts_with("/v1/messages/")
}

/// Whether a path belongs to the Google Gemini API.
fn is_gemini_path(path: &str) -> bool {
    path.starts_with("/v1beta/")
}

/// Build an Anthropic-format authentication error response.
fn anthropic_error_response(err: crate::errors::Error) -> Response {
    use axum::response::IntoResponse;
    let status = err.status();
    let body = axum::Json(err.to_anthropic_error());
    (status, body).into_response()
}

/// Build a Gemini-format authentication error response.
fn gemini_error_response(err: crate::errors::Error) -> Response {
    use axum::response::IntoResponse;
    let status = err.status();
    let body = axum::Json(err.to_gemini_error());
    (status, body).into_response()
}

/// Whether a path is a public (unauthenticated) endpoint.
fn is_public_path(path: &str) -> bool {
    matches!(path, "/health" | "/ready" | "/metrics" | "/api/hello")
}

/// Perform the authentication check, returning `Ok(())` on success.
///
/// Accepts any of the following client credentials (each maps to the local
/// proxy key, never the NVIDIA key):
/// - `Authorization: Bearer <key>` (OpenAI / generic).
/// - `x-api-key: <key>` (Anthropic / Claude Code).
/// - `x-goog-api-key: <key>` (Google Gemini).
/// - `?key=<key>` query parameter (legacy Gemini; treated as a secret).
///
/// If multiple credentials are present they must agree; conflicting credentials
/// are rejected. Comparison is constant-time. The `key` query parameter is
/// never logged, never included in request IDs or error messages, and never
/// persisted.
pub fn authenticate(state: &AppState, request: &Request) -> Result<(), Error> {
    // If auth is disabled, pass through.
    if !state.config.auth.enabled {
        return Ok(());
    }

    let expected = state
        .config
        .proxy_api_key()
        .ok_or(Error::AuthNotConfigured)?;

    // Bearer token from the Authorization header.
    let bearer = request
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(extract_bearer);

    // API key from the x-api-key header (Anthropic).
    let api_key = request
        .headers()
        .get("x-api-key")
        .and_then(|v| v.to_str().ok());

    // API key from the x-goog-api-key header (Gemini).
    let goog_key = request
        .headers()
        .get("x-goog-api-key")
        .and_then(|v| v.to_str().ok());

    // Legacy Gemini `?key=` query parameter. Treated as a secret: it is only
    // read here for validation and is never logged or persisted.
    let query_key = request.uri().query().and_then(extract_query_key);

    // Gather all supplied credentials.
    let mut supplied: Vec<&str> = Vec::new();
    if let Some(b) = bearer {
        supplied.push(b);
    }
    if let Some(k) = api_key {
        supplied.push(k);
    }
    if let Some(k) = goog_key {
        supplied.push(k);
    }
    if let Some(k) = query_key {
        supplied.push(k);
    }

    // If multiple credentials are supplied, they must all agree (reject
    // conflicts).
    if let Some(first) = supplied.first() {
        for other in &supplied[1..] {
            if !constant_time_eq(first, other) {
                return Err(Error::Unauthorized);
            }
        }
    }

    // Validate the supplied credential.
    match supplied.first() {
        Some(token) if constant_time_eq(token, expected) => Ok(()),
        _ => Err(Error::Unauthorized),
    }
}

/// Extract the `key` query parameter value (legacy Gemini auth). The value is
/// a secret and must never be logged.
fn extract_query_key(query: &str) -> Option<&str> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == "key" && !v.is_empty() {
                return Some(v);
            }
        }
    }
    None
}

/// Extract the bearer token from an Authorization header value.
fn extract_bearer(value: &str) -> Option<&str> {
    let mut parts = value.splitn(2, ' ');
    let scheme = parts.next()?.trim();
    let token = parts.next()?.trim();
    if scheme.eq_ignore_ascii_case("bearer") && !token.is_empty() {
        Some(token)
    } else {
        None
    }
}

/// Constant-time string comparison to avoid timing side channels.
fn constant_time_eq(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();
    if a.len() != b.len() {
        // Still touch all bytes to keep timing roughly constant on length
        // mismatch, then return false.
        let mut diff = (a.len() ^ b.len()) as u8;
        for (x, y) in a.iter().zip(b.iter()) {
            diff |= x ^ y;
        }
        let _ = diff;
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bearer_extraction() {
        assert_eq!(extract_bearer("Bearer abc123"), Some("abc123"));
        assert_eq!(extract_bearer("bearer abc123"), Some("abc123"));
        assert_eq!(extract_bearer("Basic abc123"), None);
        assert_eq!(extract_bearer("Bearer "), None);
        assert_eq!(extract_bearer("noprefix"), None);
    }

    #[test]
    fn constant_time_eq_works() {
        assert!(constant_time_eq("secret", "secret"));
        assert!(!constant_time_eq("secret", "secrets"));
        assert!(!constant_time_eq("secret", "sesret"));
        assert!(constant_time_eq("", ""));
    }
}
