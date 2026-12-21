//! Application wiring: router, middleware stack, and body-size limiting.

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::errors::Error;
use crate::middleware::{request_id, require_auth};
use crate::routes;
use crate::state::AppState;

/// Build the Axum router with the full middleware stack.
pub fn build_router(state: AppState) -> Router {
    Router::new()
        // Public endpoints (no auth required).
        .route("/health", axum::routing::get(routes::health))
        .route("/ready", axum::routing::get(routes::ready))
        .route("/metrics", axum::routing::get(routes::metrics))
        // Protected endpoints.
        .route(
            "/v1/chat/completions",
            axum::routing::post(routes::chat_completions),
        )
        .route("/v1/models", axum::routing::get(routes::models))
        // Anthropic Messages API (Claude Code).
        .route("/v1/messages", axum::routing::post(routes::messages))
        .route("/v1/responses", axum::routing::post(routes::responses))
        .route(
            "/v1/messages/count_tokens",
            axum::routing::post(routes::count_tokens),
        )
        // Google Gemini GenerateContent API.
        //
        // Gemini uses `:action` suffixes on the model segment (e.g.
        // `/v1beta/models/{model}:generateContent`). Axum allows only one
        // parameter per path segment, so these are matched by a catch-all and
        // the `model:action` is parsed in the handler.
        .route("/v1beta/models", axum::routing::get(routes::list_models))
        .route(
            "/v1beta/models/{*rest}",
            axum::routing::get(routes::get_model).post(routes::gemini_model_action),
        )
        // Claude Code connection-warming endpoint.
        .route(
            "/api/hello",
            axum::routing::head(routes::hello).get(routes::hello),
        )
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            request_id_mw,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            require_auth,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            body_limit_mw,
        ))
        .with_state(state)
}

/// Middleware wrapper for request IDs (state-aware).
async fn request_id_mw(State(_state): State<AppState>, request: Request, next: Next) -> Response {
    request_id::request_id(request, next).await
}

/// Middleware that enforces the maximum request body size.
///
/// Reads the body with a hard cap; if the body exceeds the limit, returns
/// 413 Payload Too Large before the handler sees it.
async fn body_limit_mw(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let limit = state.config.server.max_request_body_bytes;

    let content_length = request
        .headers()
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok());

    // Fast reject based on Content-Length when present.
    if let Some(len) = content_length {
        if len > limit {
            return Error::PayloadTooLarge { limit }.into_response();
        }
    }

    // Read the body with a hard cap using axum's bounded collector. We replace
    // the body with an empty one so the request stays usable, then restore it.
    let body = std::mem::replace(request.body_mut(), Body::empty());
    let collected = match axum::body::to_bytes(body, limit).await {
        Ok(bytes) => bytes,
        Err(_) => return Error::PayloadTooLarge { limit }.into_response(),
    };

    // Restore the collected body.
    *request.body_mut() = Body::from(collected);

    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn router_builds() {
        let mut cfg = crate::config::Config::default();
        cfg.auth.enabled = false;
        let state = AppState::new(cfg).unwrap();
        let _router = build_router(state);
    }
}
