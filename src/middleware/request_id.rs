//! Request ID middleware.
//!
//! Assigns a unique request ID to every request, either from an incoming
//! `X-Request-Id` header or a freshly generated UUID. The ID is attached to the
//! request extensions and echoed back in the `X-Request-Id` response header.

use axum::extract::Request;
use axum::middleware::Next;
use axum::response::Response;

/// A request ID carried through the request lifecycle.
#[derive(Debug, Clone)]
pub struct RequestId(pub String);

/// Middleware that ensures every request has an ID.
pub async fn request_id(request: Request, next: Next) -> Response {
    let id = request
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .map(|s| s.to_string())
        .unwrap_or_else(new_request_id);

    let mut request = request;
    request.extensions_mut().insert(RequestId(id.clone()));

    let mut response = next.run(request).await;
    response.headers_mut().insert(
        "x-request-id",
        axum::http::HeaderValue::from_str(&id)
            .unwrap_or_else(|_| axum::http::HeaderValue::from_static("invalid")),
    );
    response
}

/// Generate a new random request ID.
fn new_request_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids_are_unique() {
        let a = super::new_request_id();
        let b = super::new_request_id();
        assert_ne!(a, b);
        assert_eq!(a.len(), 36);
    }
}
