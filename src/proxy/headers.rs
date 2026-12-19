//! Safe HTTP header filtering for upstream requests and responses.
//!
//! Incoming agent requests may carry headers that must NOT be forwarded to
//! NVIDIA (notably the client's local proxy credential). Upstream responses may
//! carry headers that must NOT be leaked to clients. This module centralizes
//! that filtering.

use reqwest::header::{HeaderMap, HeaderName};
use std::str::FromStr;

/// Headers that must be stripped from an incoming request before forwarding.
const REQUEST_STRIP: &[&str] = &[
    "authorization",
    "host",
    "connection",
    "transfer-encoding",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "upgrade",
    "content-length",
    "x-request-id",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-proto",
];

/// Headers that must be stripped from an upstream response before returning.
const RESPONSE_STRIP: &[&str] = &[
    "connection",
    "transfer-encoding",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "upgrade",
    "server",
    "x-powered-by",
];

/// Build a sanitized header map for an upstream request from an incoming
/// request's headers. Strips hop-by-hop and credential headers. The caller
/// adds the fresh upstream Authorization header separately.
pub fn sanitize_request_headers(incoming: &HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    for (name, value) in incoming.iter() {
        let lower = name.as_str().to_ascii_lowercase();
        if REQUEST_STRIP.contains(&lower.as_str()) {
            continue;
        }
        // Skip any header that looks like a credential.
        if lower.contains("authorization") || lower.contains("api-key") || lower.contains("api_key")
        {
            continue;
        }
        if let Ok(header_name) = HeaderName::from_str(&lower) {
            out.append(header_name, value.clone());
        }
    }
    out
}

/// Build a sanitized header map for a response returned to the client from an
/// upstream response. Strips hop-by-hop and internal headers, and removes any
/// header that could leak credentials.
pub fn sanitize_response_headers(upstream: &HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    for (name, value) in upstream.iter() {
        let lower = name.as_str().to_ascii_lowercase();
        if RESPONSE_STRIP.contains(&lower.as_str()) {
            continue;
        }
        // Never forward authorization or any credential-like header.
        if lower.contains("authorization") || lower.contains("api-key") || lower.contains("api_key")
        {
            continue;
        }
        if let Ok(header_name) = HeaderName::from_str(&lower) {
            out.append(header_name, value.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hn(s: &str) -> HeaderName {
        HeaderName::from_str(s).unwrap()
    }

    #[test]
    fn strips_authorization_from_request() {
        let mut incoming = HeaderMap::new();
        incoming.insert(hn("authorization"), "Bearer local-key".parse().unwrap());
        incoming.insert(hn("content-type"), "application/json".parse().unwrap());
        incoming.insert(hn("x-custom"), "keep-me".parse().unwrap());

        let out = sanitize_request_headers(&incoming);
        assert!(out.get(hn("authorization")).is_none());
        assert_eq!(out.get(hn("content-type")).unwrap(), "application/json");
        assert_eq!(out.get(hn("x-custom")).unwrap(), "keep-me");
    }

    #[test]
    fn strips_hop_by_hop_headers() {
        let mut incoming = HeaderMap::new();
        incoming.insert(hn("connection"), "keep-alive".parse().unwrap());
        incoming.insert(hn("transfer-encoding"), "chunked".parse().unwrap());
        incoming.insert(hn("accept"), "application/json".parse().unwrap());

        let out = sanitize_request_headers(&incoming);
        assert!(out.get(hn("connection")).is_none());
        assert!(out.get(hn("transfer-encoding")).is_none());
        assert!(out.get(hn("accept")).is_some());
    }

    #[test]
    fn strips_credentials_from_response() {
        let mut upstream = HeaderMap::new();
        upstream.insert(hn("authorization"), "Bearer nvidia-key".parse().unwrap());
        upstream.insert(hn("content-type"), "application/json".parse().unwrap());
        upstream.insert(hn("server"), "nginx".parse().unwrap());

        let out = sanitize_response_headers(&upstream);
        assert!(out.get(hn("authorization")).is_none());
        assert!(out.get(hn("server")).is_none());
        assert_eq!(out.get(hn("content-type")).unwrap(), "application/json");
    }

    #[test]
    fn strips_api_key_like_headers() {
        let mut incoming = HeaderMap::new();
        incoming.insert(hn("x-api-key"), "secret".parse().unwrap());
        incoming.insert(hn("x-ok"), "keep".parse().unwrap());
        let out = sanitize_request_headers(&incoming);
        assert!(out.get(hn("x-api-key")).is_none());
        assert!(out.get(hn("x-ok")).is_some());
    }
}
