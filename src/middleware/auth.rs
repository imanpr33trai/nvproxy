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
    // Public endpoints do not require authentication.
    if is_public_path(request.uri().path()) {
        return next.run(request).await;
    }
    match authenticate(&state, &request) {
        Ok(()) => next.run(request).await,
        Err(err) => err.into_response(),
    }
}

/// Whether a path is a public (unauthenticated) endpoint.
fn is_public_path(path: &str) -> bool {
    matches!(path, "/health" | "/ready" | "/metrics")
}

/// Perform the authentication check, returning `Ok(())` on success.
pub fn authenticate(state: &AppState, request: &Request) -> Result<(), Error> {
    // If auth is disabled, pass through.
    if !state.config.auth.enabled {
        return Ok(());
    }

    let expected = state
        .config
        .proxy_api_key()
        .ok_or(Error::AuthNotConfigured)?;

    // Extract the bearer token from the Authorization header.
    let provided = request
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(extract_bearer);

    match provided {
        Some(token) if constant_time_eq(token, expected) => Ok(()),
        _ => Err(Error::Unauthorized),
    }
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
