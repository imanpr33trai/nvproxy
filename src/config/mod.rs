//! Configuration loading, validation, and environment overrides.

mod loader;
mod merge;
mod validation;

pub use loader::{from_toml, load_unvalidated};
pub use merge::{apply_json, apply_proxy_api_key, reapply_env_overrides};
pub use validation::validate;

use std::collections::BTreeMap;
use std::path::Path;

/// Top-level configuration.
#[derive(Debug, Clone, Default)]
pub struct Config {
    pub server: ServerConfig,
    pub provider: ProviderConfig,
    pub auth: AuthConfig,
    pub retry: RetryConfig,
    pub models: ModelsConfig,
    pub logging: LoggingConfig,
    /// Anthropic-facing behavior (reasoning exposure policy, etc.).
    pub anthropic: AnthropicConfig,
    /// Path the config was loaded from, for diagnostics.
    pub source: Option<String>,
}

/// How the Anthropic adapter exposes upstream reasoning to Anthropic clients.
///
/// NVIDIA reasoning models return `reasoning_content` / `reasoning` fields that
/// have no signed-thinking equivalent in Anthropic's protocol. This policy
/// controls whether and how that content is surfaced. It never fabricates
/// signatures and never changes the caller's `max_tokens`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReasoningMode {
    /// Expose provider reasoning as Anthropic `thinking` content blocks.
    /// Default: this is the most useful behavior and Claude Code tolerates
    /// unsigned thinking blocks (it does not verify signatures).
    #[default]
    ThinkingBlocks,
    /// Expose reasoning as ordinary text blocks (for clients that reject
    /// thinking blocks).
    TextFallback,
    /// Deliberately omit reasoning, recording only that it was present.
    OmitWithWarning,
}

impl ReasoningMode {
    /// Parse from a config string. Unknown values fall back to the default.
    pub fn parse(s: &str) -> Self {
        match s.trim() {
            "thinking_blocks" => ReasoningMode::ThinkingBlocks,
            "text_fallback" => ReasoningMode::TextFallback,
            "omit_with_warning" => ReasoningMode::OmitWithWarning,
            _ => ReasoningMode::default(),
        }
    }

    /// The canonical config string for this mode.
    pub fn as_str(&self) -> &'static str {
        match self {
            ReasoningMode::ThinkingBlocks => "thinking_blocks",
            ReasoningMode::TextFallback => "text_fallback",
            ReasoningMode::OmitWithWarning => "omit_with_warning",
        }
    }
}

/// Anthropic-facing adapter configuration.
#[derive(Debug, Clone, Default)]
pub struct AnthropicConfig {
    /// How upstream reasoning is exposed to Anthropic clients.
    pub reasoning_mode: ReasoningMode,
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub max_concurrent_requests: usize,
    pub max_request_body_bytes: usize,
    pub overload_timeout_ms: u64,
    /// Total wall-clock timeout for a non-streaming upstream request, in ms.
    pub request_timeout_ms: u64,
    /// Timeout waiting for a streaming response to begin, in ms.
    pub stream_idle_timeout_ms: u64,
    /// Whether to bind only loopback and allow disabling auth.
    pub allow_insecure_bind: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 3000,
            max_concurrent_requests: 16,
            max_request_body_bytes: 10 * 1024 * 1024,
            overload_timeout_ms: 1000,
            request_timeout_ms: 120_000,
            stream_idle_timeout_ms: 300_000,
            allow_insecure_bind: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ProviderConfig {
    pub nvidia: NvidiaConfig,
}

#[derive(Debug, Clone)]
pub struct NvidiaConfig {
    pub base_url: String,
    /// Optional explicit chat-completions URL override.
    pub chat_completions_url: Option<String>,
    /// Name of the environment variable holding the NVIDIA API key.
    pub api_key_env: String,
    /// Resolved API key (populated at load time from the env var). Never logged.
    pub api_key: Option<String>,
    pub connect_timeout_ms: u64,
    /// Whether the provider is configured with a usable API key.
    pub configured: bool,
    /// Where the effective NVIDIA API key came from (diagnostics only).
    pub key_source: KeySource,
}

impl Default for NvidiaConfig {
    fn default() -> Self {
        Self {
            base_url: "https://integrate.api.nvidia.com/v1".to_string(),
            chat_completions_url: None,
            api_key_env: "NVIDIA_API_KEY".to_string(),
            api_key: None,
            connect_timeout_ms: 10_000,
            configured: false,
            key_source: KeySource::None,
        }
    }
}

/// Where an effective API key came from. Used for diagnostics so a silent
/// environment override of a stored key is visible. Shared by the proxy API key
/// and the NVIDIA provider API key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeySource {
    /// No key is configured.
    #[default]
    None,
    /// Set directly by a dedicated environment variable. Carries the variable
    /// name so the label is accurate for both `PROXY_API_KEY` and
    /// `NVIDIA_API_KEY`.
    EnvVar(&'static str),
    /// Set via the environment variable named by `api_key_env` (a custom name).
    NamedEnvVar,
    /// Set in the persistent JSON configuration.
    JsonConfig,
}

impl KeySource {
    /// A short, stable label for logs and `--print-config`.
    pub fn label(&self) -> String {
        match self {
            KeySource::None => "none".to_string(),
            KeySource::EnvVar(name) => format!("environment ({name})"),
            KeySource::NamedEnvVar => "environment (custom env var)".to_string(),
            KeySource::JsonConfig => "json config".to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AuthConfig {
    pub enabled: bool,
    /// Name of the env var holding the proxy API key.
    pub api_key_env: String,
    /// Resolved proxy API key. Never logged.
    pub api_key: Option<String>,
    /// Where the effective proxy API key came from (diagnostics only).
    pub key_source: KeySource,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            api_key_env: "PROXY_API_KEY".to_string(),
            api_key: None,
            key_source: KeySource::None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RetryConfig {
    pub enabled: bool,
    pub max_attempts: usize,
    pub retry_429: bool,
    pub retry_502: bool,
    pub retry_503: bool,
    pub retry_504: bool,
    pub max_elapsed_ms: u64,
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_attempts: 2,
            retry_429: true,
            retry_502: true,
            retry_503: true,
            retry_504: true,
            max_elapsed_ms: 30_000,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ModelsConfig {
    /// Default upstream model when the request omits `model`.
    pub default_model: Option<String>,
    /// Alias -> upstream model id.
    pub aliases: BTreeMap<String, String>,
    /// If true, reject requests whose model is not a known alias/default.
    pub strict: bool,
    /// Whether dynamic NVIDIA model discovery is enabled. When true, the
    /// gateway fetches the upstream model list and includes it in listings.
    pub discovery_enabled: bool,
    /// How long a discovered-models cache entry stays fresh, in seconds.
    pub discovery_ttl_secs: u64,
    /// Timeout for a single upstream model-list fetch, in milliseconds.
    pub discovery_timeout_ms: u64,
    /// Anthropic-facing model id -> upstream model id (for `/v1/messages`).
    /// Populated from the JSON config's `anthropic_model_id` fields.
    pub anthropic_aliases: BTreeMap<String, String>,
    /// Anthropic-facing model id -> display name (for model discovery).
    pub anthropic_display_names: BTreeMap<String, String>,
    /// Anthropic-facing model id -> description (for model discovery).
    pub anthropic_descriptions: BTreeMap<String, String>,
    /// Anthropic-facing model id -> per-model routing/behavior overrides.
    /// Populated from the JSON config's `models.*.anthropic` fields.
    pub anthropic_routing: BTreeMap<String, AnthropicModelRouting>,
}

impl Default for ModelsConfig {
    fn default() -> Self {
        Self {
            default_model: None,
            aliases: BTreeMap::new(),
            strict: false,
            discovery_enabled: true,
            discovery_ttl_secs: 600,
            discovery_timeout_ms: 10_000,
            anthropic_aliases: BTreeMap::new(),
            anthropic_display_names: BTreeMap::new(),
            anthropic_descriptions: BTreeMap::new(),
            anthropic_routing: BTreeMap::new(),
        }
    }
}

/// Resolved per-model Anthropic routing for a client-facing Anthropic model id.
///
/// `reasoning_model` / `completion_model` hold the **upstream** model ids
/// (already resolved from the registry aliases at merge time).
#[derive(Debug, Clone, Default)]
pub struct AnthropicModelRouting {
    /// Whether this model is exposed for Anthropic requests.
    pub enabled: bool,
    /// Whether reasoning is expected for this model (informational).
    pub reasoning_enabled: bool,
    /// Per-model override of the global reasoning exposure mode.
    pub thinking_mode: Option<ReasoningMode>,
    /// Upstream model id to use when reasoning is requested (if configured).
    pub reasoning_model: Option<String>,
    /// Upstream model id to use for ordinary completion (if configured).
    pub completion_model: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LoggingConfig {
    pub level: String,
    pub format: String,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            level: "info".to_string(),
            format: "pretty".to_string(),
        }
    }
}

impl Config {
    /// Whether the host binds to a loopback address.
    pub fn is_loopback(&self) -> bool {
        let h = self.server.host.trim();
        h == "127.0.0.1" || h == "::1" || h == "localhost" || h == "*" || h.is_empty()
    }

    /// Resolve the effective proxy API key (already loaded from env).
    pub fn proxy_api_key(&self) -> Option<&str> {
        self.auth.api_key.as_deref()
    }

    /// Resolve the effective NVIDIA API key (already loaded from env).
    pub fn nvidia_api_key(&self) -> Option<&str> {
        self.provider.nvidia.api_key.as_deref()
    }
}

/// Load configuration from an optional TOML file path, applying env overrides.
pub fn load(path: Option<&Path>) -> Result<Config, crate::errors::Error> {
    loader::load(path)
}

/// Load configuration with the full precedence chain:
///
/// 1. TOML file (or defaults) + environment overrides (via [`load`]).
/// 2. Persistent JSON configuration merged on top (providers + models).
/// 3. Environment overrides re-applied so they win over JSON.
///
/// `json_path` selects an explicit JSON config file; `None` uses the platform
/// default location. If no JSON config exists, the TOML/env configuration is
/// returned unchanged.
pub fn load_with_json(
    path: Option<&Path>,
    json_path: Option<&Path>,
) -> Result<Config, crate::errors::Error> {
    // Load TOML + env without validating yet: the persistent JSON config may
    // supply values (notably the proxy API key) that validation depends on.
    let mut cfg = loader::load_unvalidated(path)?;

    // Load the persistent JSON config, if present.
    let json = match json_path {
        Some(p) => crate::storage::store::load_from(p)?,
        None => crate::storage::store::load()?,
    };

    if let Some(json) = json {
        merge::apply_json(&mut cfg, &json)?;
        // The persistent proxy API key (if any) fills in when the environment
        // did not provide one; env still wins.
        merge::apply_proxy_api_key(&mut cfg, &json);
        // Env overrides must win over the JSON merge.
        merge::reapply_env_overrides(&mut cfg);
    }

    // Validate once, after the full merge.
    validation::validate(&cfg)?;

    Ok(cfg)
}
