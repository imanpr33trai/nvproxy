//! Configuration validation.

use super::Config;
use crate::errors::Error;

/// Validate the configuration, returning a meaningful error on failure.
pub fn validate(cfg: &Config) -> Result<(), Error> {
    // Port must be non-zero.
    if cfg.server.port == 0 {
        return Err(Error::BadRequest(
            "server.port must be greater than 0".into(),
        ));
    }

    // Concurrency limit must be at least 1.
    if cfg.server.max_concurrent_requests == 0 {
        return Err(Error::BadRequest(
            "server.max_concurrent_requests must be at least 1".into(),
        ));
    }

    // Body limit must be positive.
    if cfg.server.max_request_body_bytes == 0 {
        return Err(Error::BadRequest(
            "server.max_request_body_bytes must be greater than 0".into(),
        ));
    }

    // Auth must be enabled for non-loopback binds unless explicitly allowed.
    if !cfg.auth.enabled && !cfg.is_loopback() && !cfg.server.allow_insecure_bind {
        return Err(Error::BadRequest(
            "refusing to bind a non-loopback address without authentication; \
             set auth.enabled = true or server.allow_insecure_bind = true"
                .into(),
        ));
    }

    // If auth is enabled, a proxy API key must be available.
    if cfg.auth.enabled && cfg.auth.api_key.is_none() {
        return Err(Error::BadRequest(format!(
            "authentication is enabled but no proxy API key is configured. \
             Fix this by either: (1) running `nvproxy init` to set one up, \
             (2) running `nvproxy config set-proxy-key`, or \
             (3) setting the {} environment variable.",
            cfg.auth.api_key_env
        )));
    }

    // Retry config sanity.
    if cfg.retry.enabled && cfg.retry.max_attempts == 0 {
        return Err(Error::BadRequest(
            "retry.max_attempts must be at least 1 when retries are enabled".into(),
        ));
    }

    // Model aliases must not be empty strings.
    for (alias, target) in &cfg.models.aliases {
        if alias.trim().is_empty() {
            return Err(Error::BadRequest(
                "model alias names must not be empty".into(),
            ));
        }
        if target.trim().is_empty() {
            return Err(Error::BadRequest(format!(
                "model alias '{alias}' maps to an empty model id"
            )));
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn default_config_is_valid_when_loopback() {
        let mut cfg = Config::default();
        cfg.auth.enabled = false; // dev mode
        assert!(validate(&cfg).is_ok());
    }

    #[test]
    fn non_loopback_without_auth_rejected() {
        let mut cfg = Config::default();
        cfg.server.host = "0.0.0.0".to_string();
        cfg.auth.enabled = false;
        cfg.server.allow_insecure_bind = false;
        let err = validate(&cfg).unwrap_err();
        assert!(matches!(err, Error::BadRequest(_)));
    }

    #[test]
    fn non_loopback_without_auth_allowed_with_override() {
        let mut cfg = Config::default();
        cfg.server.host = "0.0.0.0".to_string();
        cfg.auth.enabled = false;
        cfg.server.allow_insecure_bind = true;
        assert!(validate(&cfg).is_ok());
    }

    #[test]
    fn zero_port_rejected() {
        let mut cfg = Config::default();
        cfg.server.port = 0;
        assert!(validate(&cfg).is_err());
    }

    #[test]
    fn empty_alias_target_rejected() {
        let mut cfg = Config::default();
        cfg.models.aliases.insert("fast".into(), "  ".into());
        assert!(validate(&cfg).is_err());
    }
}
