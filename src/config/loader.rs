//! Configuration loading: TOML file + environment variable overrides.

use std::env;
use std::path::Path;

use super::Config;
use crate::errors::Error;

/// Load configuration from an optional path, then apply environment overrides
/// and validate.
pub fn load(path: Option<&Path>) -> Result<Config, Error> {
    let cfg = load_unvalidated(path)?;
    super::validation::validate(&cfg)?;
    Ok(cfg)
}

/// Load configuration from an optional path and apply environment overrides,
/// WITHOUT validating.
///
/// This is used by [`super::load_with_json`], which merges the persistent JSON
/// configuration before validating once. Validating here would reject a
/// configuration whose proxy API key is stored in the JSON file (not yet merged).
pub fn load_unvalidated(path: Option<&Path>) -> Result<Config, Error> {
    let mut cfg = if let Some(p) = path {
        let text = std::fs::read_to_string(p).map_err(|e| {
            Error::BadRequest(format!("failed to read config file {}: {e}", p.display()))
        })?;
        from_toml(&text)?
    } else {
        // Try default location ./config/config.toml if it exists.
        let default = Path::new("config/config.toml");
        if default.exists() {
            let text = std::fs::read_to_string(default)
                .map_err(|e| Error::BadRequest(format!("failed to read default config: {e}")))?;
            from_toml(&text)?
        } else {
            Config::default()
        }
    };

    cfg.source = path.map(|p| p.display().to_string());
    apply_env_overrides(&mut cfg);
    resolve_secrets(&mut cfg);
    Ok(cfg)
}

/// Parse a TOML string into a [`Config`] (env overrides NOT applied).
pub fn from_toml(text: &str) -> Result<Config, Error> {
    #[derive(serde::Deserialize, Default)]
    struct Raw {
        #[serde(default)]
        server: Option<RawServer>,
        #[serde(default)]
        provider: Option<RawProvider>,
        #[serde(default)]
        auth: Option<RawAuth>,
        #[serde(default)]
        retry: Option<RawRetry>,
        #[serde(default)]
        models: Option<RawModels>,
        #[serde(default)]
        logging: Option<RawLogging>,
        #[serde(default)]
        anthropic: Option<RawAnthropic>,
    }

    #[derive(serde::Deserialize, Default)]
    struct RawServer {
        host: Option<String>,
        port: Option<u16>,
        max_concurrent_requests: Option<usize>,
        max_request_body_bytes: Option<usize>,
        overload_timeout_ms: Option<u64>,
        request_timeout_ms: Option<u64>,
        stream_idle_timeout_ms: Option<u64>,
        allow_insecure_bind: Option<bool>,
    }

    #[derive(serde::Deserialize, Default)]
    struct RawProvider {
        #[serde(default)]
        nvidia: Option<RawNvidia>,
    }

    #[derive(serde::Deserialize, Default)]
    struct RawNvidia {
        base_url: Option<String>,
        chat_completions_url: Option<String>,
        api_key_env: Option<String>,
        connect_timeout_ms: Option<u64>,
    }

    #[derive(serde::Deserialize, Default)]
    struct RawAuth {
        enabled: Option<bool>,
        api_key_env: Option<String>,
    }

    #[derive(serde::Deserialize, Default)]
    struct RawRetry {
        enabled: Option<bool>,
        max_attempts: Option<usize>,
        retry_429: Option<bool>,
        retry_502: Option<bool>,
        retry_503: Option<bool>,
        retry_504: Option<bool>,
        max_elapsed_ms: Option<u64>,
    }

    #[derive(serde::Deserialize, Default)]
    struct RawModels {
        default: Option<String>,
        #[serde(default)]
        aliases: std::collections::BTreeMap<String, String>,
        strict: Option<bool>,
        #[serde(default)]
        discovery: Option<RawDiscovery>,
    }

    #[derive(serde::Deserialize, Default)]
    struct RawDiscovery {
        enabled: Option<bool>,
        ttl_secs: Option<u64>,
        timeout_ms: Option<u64>,
    }

    #[derive(serde::Deserialize, Default)]
    struct RawLogging {
        level: Option<String>,
        format: Option<String>,
    }

    #[derive(serde::Deserialize, Default)]
    struct RawAnthropic {
        reasoning_mode: Option<String>,
    }

    let raw: Raw = toml::from_str(text)
        .map_err(|e| Error::BadRequest(format!("invalid TOML configuration: {e}")))?;

    let mut cfg = Config::default();

    if let Some(s) = raw.server {
        if let Some(v) = s.host {
            cfg.server.host = v;
        }
        if let Some(v) = s.port {
            cfg.server.port = v;
        }
        if let Some(v) = s.max_concurrent_requests {
            cfg.server.max_concurrent_requests = v;
        }
        if let Some(v) = s.max_request_body_bytes {
            cfg.server.max_request_body_bytes = v;
        }
        if let Some(v) = s.overload_timeout_ms {
            cfg.server.overload_timeout_ms = v;
        }
        if let Some(v) = s.request_timeout_ms {
            cfg.server.request_timeout_ms = v;
        }
        if let Some(v) = s.stream_idle_timeout_ms {
            cfg.server.stream_idle_timeout_ms = v;
        }
        if let Some(v) = s.allow_insecure_bind {
            cfg.server.allow_insecure_bind = v;
        }
    }

    if let Some(p) = raw.provider {
        if let Some(n) = p.nvidia {
            if let Some(v) = n.base_url {
                cfg.provider.nvidia.base_url = v;
            }
            if let Some(v) = n.chat_completions_url {
                cfg.provider.nvidia.chat_completions_url = Some(v);
            }
            if let Some(v) = n.api_key_env {
                cfg.provider.nvidia.api_key_env = v;
            }
            if let Some(v) = n.connect_timeout_ms {
                cfg.provider.nvidia.connect_timeout_ms = v;
            }
        }
    }

    if let Some(a) = raw.auth {
        if let Some(v) = a.enabled {
            cfg.auth.enabled = v;
        }
        if let Some(v) = a.api_key_env {
            cfg.auth.api_key_env = v;
        }
    }

    if let Some(r) = raw.retry {
        if let Some(v) = r.enabled {
            cfg.retry.enabled = v;
        }
        if let Some(v) = r.max_attempts {
            cfg.retry.max_attempts = v;
        }
        if let Some(v) = r.retry_429 {
            cfg.retry.retry_429 = v;
        }
        if let Some(v) = r.retry_502 {
            cfg.retry.retry_502 = v;
        }
        if let Some(v) = r.retry_503 {
            cfg.retry.retry_503 = v;
        }
        if let Some(v) = r.retry_504 {
            cfg.retry.retry_504 = v;
        }
        if let Some(v) = r.max_elapsed_ms {
            cfg.retry.max_elapsed_ms = v;
        }
    }

    if let Some(m) = raw.models {
        if let Some(v) = m.default {
            cfg.models.default_model = Some(v);
        }
        if !m.aliases.is_empty() {
            cfg.models.aliases = m.aliases;
        }
        if let Some(v) = m.strict {
            cfg.models.strict = v;
        }
        if let Some(d) = m.discovery {
            if let Some(v) = d.enabled {
                cfg.models.discovery_enabled = v;
            }
            if let Some(v) = d.ttl_secs {
                cfg.models.discovery_ttl_secs = v;
            }
            if let Some(v) = d.timeout_ms {
                cfg.models.discovery_timeout_ms = v;
            }
        }
    }

    if let Some(l) = raw.logging {
        if let Some(v) = l.level {
            cfg.logging.level = v;
        }
        if let Some(v) = l.format {
            cfg.logging.format = v;
        }
    }

    if let Some(a) = raw.anthropic {
        if let Some(v) = a.reasoning_mode {
            cfg.anthropic.reasoning_mode = super::ReasoningMode::parse(&v);
        }
    }

    Ok(cfg)
}

/// Apply environment variable overrides on top of the parsed config.
fn apply_env_overrides(cfg: &mut Config) {
    if let Ok(v) = env::var("NVPROXY_HOST") {
        cfg.server.host = v;
    }
    if let Ok(v) = env::var("NVPROXY_PORT") {
        if let Ok(p) = v.parse() {
            cfg.server.port = p;
        }
    }
    if let Ok(v) = env::var("NVIDIA_BASE_URL") {
        cfg.provider.nvidia.base_url = v;
    }
    if let Ok(v) = env::var("NVIDIA_CHAT_COMPLETIONS_URL") {
        cfg.provider.nvidia.chat_completions_url = Some(v);
    }
    if let Ok(v) = env::var("NVIDIA_API_KEY_ENV") {
        cfg.provider.nvidia.api_key_env = v;
    }
    if let Ok(v) = env::var("PROXY_API_KEY_ENV") {
        cfg.auth.api_key_env = v;
    }
    if let Ok(v) = env::var("NVPROXY_AUTH_ENABLED") {
        cfg.auth.enabled = parse_bool(&v).unwrap_or(cfg.auth.enabled);
    }
    if let Ok(v) = env::var("NVIDIA_API_KEY") {
        // Store directly; also reflected via resolve_secrets.
        cfg.provider.nvidia.api_key = Some(v);
        cfg.provider.nvidia.key_source = super::KeySource::EnvVar("NVIDIA_API_KEY");
    }
    if let Ok(v) = env::var("PROXY_API_KEY") {
        cfg.auth.api_key = Some(v);
        cfg.auth.key_source = super::KeySource::EnvVar("PROXY_API_KEY");
    }
    if let Ok(v) = env::var("NVPROXY_MAX_CONCURRENT_REQUESTS") {
        if let Ok(n) = v.parse() {
            cfg.server.max_concurrent_requests = n;
        }
    }
    if let Ok(v) = env::var("NVPROXY_MAX_REQUEST_BODY_BYTES") {
        if let Ok(n) = v.parse() {
            cfg.server.max_request_body_bytes = n;
        }
    }
    if let Ok(v) = env::var("NVPROXY_LOG_LEVEL") {
        cfg.logging.level = v;
    }
    if let Ok(v) = env::var("NVPROXY_MODEL_DISCOVERY_ENABLED") {
        if let Some(b) = parse_bool(&v) {
            cfg.models.discovery_enabled = b;
        }
    }
    if let Ok(v) = env::var("NVPROXY_MODEL_DISCOVERY_TTL_SECS") {
        if let Ok(n) = v.parse() {
            cfg.models.discovery_ttl_secs = n;
        }
    }
}

/// Resolve API keys from their configured environment variable names.
fn resolve_secrets(cfg: &mut Config) {
    // NVIDIA key: prefer direct NVIDIA_API_KEY (already set), else read api_key_env.
    // This is what makes `export NVIDIA_API_KEY=...` picked up automatically from
    // the shell environment, even when the JSON/TOML config stores an empty key.
    if cfg.provider.nvidia.api_key.is_none() {
        let env_name = &cfg.provider.nvidia.api_key_env;
        if let Ok(v) = env::var(env_name) {
            if !v.is_empty() {
                cfg.provider.nvidia.api_key = Some(v);
                cfg.provider.nvidia.key_source = super::KeySource::NamedEnvVar;
            }
        }
    }
    cfg.provider.nvidia.configured = cfg.provider.nvidia.api_key.is_some();

    // Proxy key: prefer direct PROXY_API_KEY (already set), else read api_key_env.
    if cfg.auth.api_key.is_none() {
        let env_name = &cfg.auth.api_key_env;
        if let Ok(v) = env::var(env_name) {
            if !v.is_empty() {
                cfg.auth.api_key = Some(v);
                cfg.auth.key_source = super::KeySource::NamedEnvVar;
            }
        }
    }
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_minimal_toml() {
        let text = r#"
[server]
port = 4000
[models]
default = "meta/llama-3.1-70b"
[models.aliases]
fast = "meta/llama-3.1-8b"
"#;
        let cfg = from_toml(text).unwrap();
        assert_eq!(cfg.server.port, 4000);
        assert_eq!(
            cfg.models.default_model.as_deref(),
            Some("meta/llama-3.1-70b")
        );
        assert_eq!(
            cfg.models.aliases.get("fast").map(|s| s.as_str()),
            Some("meta/llama-3.1-8b")
        );
    }

    #[test]
    fn defaults_applied() {
        let cfg = from_toml("").unwrap();
        assert_eq!(cfg.server.host, "127.0.0.1");
        assert_eq!(cfg.server.port, 3000);
        assert_eq!(
            cfg.provider.nvidia.base_url,
            "https://integrate.api.nvidia.com/v1"
        );
        assert!(!cfg.retry.enabled);
    }

    #[test]
    fn invalid_toml_is_error() {
        assert!(from_toml("not valid toml [[[").is_err());
    }
}
