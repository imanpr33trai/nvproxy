//! NVIDIA upstream client: URL construction, auth injection, request dispatch.

use reqwest::{Client, Request, Response};
use serde_json::Value;

use crate::config::Config;
use crate::errors::Error;

/// Build the chat-completions URL from configuration, avoiding duplicated `/v1`
/// segments and malformed trailing slashes.
pub fn build_chat_completions_url(config: &Config) -> String {
    if let Some(explicit) = &config.provider.nvidia.chat_completions_url {
        return normalize_url(explicit);
    }
    let base = config.provider.nvidia.base_url.trim_end_matches('/');
    // If the base already ends with /chat/completions, use as-is.
    if base.ends_with("/chat/completions") {
        return base.to_string();
    }
    format!("{base}/chat/completions")
}

/// Normalize a URL: ensure it has a scheme and no problematic trailing slash.
fn normalize_url(url: &str) -> String {
    let url = url.trim();
    let mut out = url.to_string();
    // Ensure scheme.
    if !out.starts_with("http://") && !out.starts_with("https://") {
        out = format!("https://{out}");
    }
    out.trim_end_matches('/').to_string()
}

/// Build the models list URL from configuration.
pub fn build_models_url(config: &Config) -> String {
    let base = config.provider.nvidia.base_url.trim_end_matches('/');
    if base.ends_with("/models") {
        return base.to_string();
    }
    format!("{base}/models")
}

/// The NVIDIA provider client. Holds a reference to the shared HTTP client and
/// the resolved API key. Never exposes the key.
pub struct NvidiaClient<'a> {
    http: &'a Client,
    config: &'a Config,
    api_key: &'a str,
}

impl<'a> NvidiaClient<'a> {
    pub fn new(http: &'a Client, config: &'a Config) -> Result<Self, Error> {
        let api_key = config
            .nvidia_api_key()
            .ok_or_else(|| Error::ProviderNotConfigured {
                env: config.provider.nvidia.api_key_env.clone(),
            })?;
        Ok(Self {
            http,
            config,
            api_key,
        })
    }

    /// The chat-completions endpoint URL.
    pub fn chat_completions_url(&self) -> String {
        build_chat_completions_url(self.config)
    }

    /// Access the underlying configuration (for retry policy, etc.).
    pub fn config(&self) -> &Config {
        self.config
    }

    /// Build an authenticated POST request to the chat-completions endpoint.
    ///
    /// `incoming` headers from the agent request are sanitized (hop-by-hop and
    /// credential headers stripped) and merged, then the required NVIDIA
    /// auth/content-type/accept headers are applied last so they always win.
    /// The body is moved in to avoid copying.
    pub fn post_chat_request(
        &self,
        body: Value,
        incoming: &reqwest::header::HeaderMap,
    ) -> Result<Request, Error> {
        let url = self.chat_completions_url();

        // Start from sanitized incoming headers, then overlay the required ones.
        let mut headers = crate::proxy::headers::sanitize_request_headers(incoming);
        headers.insert(
            reqwest::header::AUTHORIZATION,
            reqwest::header::HeaderValue::from_str(&format!("Bearer {}", self.api_key))
                .map_err(|_| Error::Internal)?,
        );
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            reqwest::header::HeaderValue::from_static("application/json"),
        );
        headers.insert(
            reqwest::header::ACCEPT,
            reqwest::header::HeaderValue::from_static("application/json"),
        );

        self.http
            .post(&url)
            .headers(headers)
            .json(&body)
            .build()
            .map_err(|e| Error::BadRequest(format!("failed to build upstream request: {e}")))
    }

    /// Execute a non-streaming chat request and return the parsed response
    /// together with sanitized response headers.
    pub async fn chat_completion(
        &self,
        body: Value,
        incoming: &reqwest::header::HeaderMap,
    ) -> Result<(Value, reqwest::header::HeaderMap), Error> {
        let request = self.post_chat_request(body, incoming)?;
        let response = self
            .http
            .execute(request)
            .await
            .map_err(map_connect_error)?;
        handle_response(response).await
    }

    /// Execute a streaming chat request, returning the raw streaming response.
    /// The caller is responsible for consuming the stream.
    pub async fn chat_completion_stream(
        &self,
        body: Value,
        incoming: &reqwest::header::HeaderMap,
    ) -> Result<Response, Error> {
        let mut request = self.post_chat_request(body, incoming)?;
        // Ensure SSE is requested/accepted for streaming.
        request.headers_mut().insert(
            reqwest::header::ACCEPT,
            reqwest::header::HeaderValue::from_static("text/event-stream"),
        );
        let response = self
            .http
            .execute(request)
            .await
            .map_err(map_connect_error)?;
        // Validate the response status before committing to streaming. We must
        // not consume the response body here; only inspect the status.
        let status = response.status();
        if !status.is_success() {
            // Drain the body to surface the upstream error, then return it.
            let text = response.text().await.unwrap_or_default();
            return Err(Error::Upstream {
                status: status.as_u16(),
                body: text,
            });
        }
        Ok(response)
    }
}

/// Map a reqwest connect/transport error into our error type.
fn map_connect_error(e: reqwest::Error) -> Error {
    if e.is_timeout() {
        Error::UpstreamTimeout
    } else {
        Error::UpstreamConnect(e.to_string())
    }
}

/// Handle a non-streaming response: check status, parse JSON, and return the
/// sanitized response headers for forwarding to the client.
pub async fn handle_response(
    response: Response,
) -> Result<(Value, reqwest::header::HeaderMap), Error> {
    let status = response.status();
    if !status.is_success() {
        let text = response.text().await.unwrap_or_default();
        return Err(Error::Upstream {
            status: status.as_u16(),
            body: text,
        });
    }
    // Sanitize the upstream response headers before they reach the client.
    let headers = crate::proxy::headers::sanitize_response_headers(response.headers());
    let value = response
        .json::<Value>()
        .await
        .map_err(|e| Error::MalformedUpstream(e.to_string()))?;
    Ok((value, headers))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn url_construction_no_double_v1() {
        let mut cfg = Config::default();
        cfg.provider.nvidia.base_url = "https://integrate.api.nvidia.com/v1".to_string();
        assert_eq!(
            build_chat_completions_url(&cfg),
            "https://integrate.api.nvidia.com/v1/chat/completions"
        );
    }

    #[test]
    fn url_construction_trailing_slash() {
        let mut cfg = Config::default();
        cfg.provider.nvidia.base_url = "https://integrate.api.nvidia.com/v1/".to_string();
        assert_eq!(
            build_chat_completions_url(&cfg),
            "https://integrate.api.nvidia.com/v1/chat/completions"
        );
    }

    #[test]
    fn url_construction_already_has_chat_completions() {
        let mut cfg = Config::default();
        cfg.provider.nvidia.base_url =
            "https://integrate.api.nvidia.com/v1/chat/completions".to_string();
        assert_eq!(
            build_chat_completions_url(&cfg),
            "https://integrate.api.nvidia.com/v1/chat/completions"
        );
    }

    #[test]
    fn explicit_override_used() {
        let mut cfg = Config::default();
        cfg.provider.nvidia.chat_completions_url =
            Some("https://custom.example.com/api/chat".to_string());
        assert_eq!(
            build_chat_completions_url(&cfg),
            "https://custom.example.com/api/chat"
        );
    }

    #[test]
    fn models_url_construction() {
        let mut cfg = Config::default();
        cfg.provider.nvidia.base_url = "https://integrate.api.nvidia.com/v1".to_string();
        assert_eq!(
            build_models_url(&cfg),
            "https://integrate.api.nvidia.com/v1/models"
        );
    }
}
