//! Command-line interface.
//!
//! The CLI exposes configuration management (providers, models), an interactive
//! `init` flow, and the existing server flags (`--config`, `--print-config`).
//!
//! Command groups:
//! - `nvproxy` (no subcommand) — start the server.
//! - `nvproxy init` — interactive setup.
//! - `nvproxy config {show,path,validate}`
//! - `nvproxy provider {list,add,set-key,set-url,remove,enable,disable}`
//! - `nvproxy model {list,add,set,remove,default,enable,disable}`
//!
//! Secrets are never accepted as positional arguments that would leak into
//! shell history or process listings; API keys are read via hidden input or
//! stdin (`--key-stdin`).

use std::io::Write as _;
use std::path::PathBuf;

use clap::{Args, Subcommand};

use crate::errors::Error;
use crate::storage::{JsonConfig, ModelEntry, ProviderEntry, store};

/// Top-level CLI.
#[derive(Debug, clap::Parser)]
#[command(
    name = "nvproxy",
    version,
    about = "Lightweight NVIDIA-compatible AI agent gateway"
)]
pub struct Cli {
    /// Path to a TOML configuration file (server settings).
    #[arg(short, long, global = true)]
    pub config: Option<PathBuf>,

    /// Path to the persistent JSON configuration file.
    #[arg(long, global = true)]
    pub json_config: Option<PathBuf>,

    /// Print the resolved configuration (without secrets) and exit.
    #[arg(long, global = true)]
    pub print_config: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Interactive first-time setup.
    Init,
    /// Manage the persistent configuration.
    Config(ConfigArgs),
    /// Manage providers.
    Provider(ProviderArgs),
    /// Manage models.
    Model(ModelArgs),
    /// Configure Claude Code to use nvproxy as its gateway.
    Claude(ClaudeArgs),
    /// Configure Antigravity CLI (agy) to use nvproxy as its Gemini gateway.
    Antigravity(AntigravityArgs),
    /// Configure the OpenAI Codex CLI to use nvproxy as its Responses gateway.
    Codex(CodexArgs),
}

#[derive(Debug, Args)]
pub struct CodexArgs {
    #[command(subcommand)]
    pub command: CodexCommand,
}

#[derive(Debug, Subcommand)]
pub enum CodexCommand {
    /// Point the Codex CLI at the local nvproxy Responses gateway (config.toml).
    Configure(CodexConfigure),
}

#[derive(Debug, Args)]
pub struct CodexConfigure {
    /// The gateway base URL including the /v1 prefix (Codex appends /responses).
    #[arg(long)]
    pub base_url: Option<String>,
    /// The model slug Codex should select (an nvproxy alias or NVIDIA model id).
    #[arg(long)]
    pub model: Option<String>,
    /// The provider id to write (default: nvproxy).
    #[arg(long, default_value = "nvproxy")]
    pub provider_id: String,
    /// The environment variable holding the local nvproxy proxy key.
    #[arg(long, default_value = "NVPROXY_API_KEY")]
    pub env_key: String,
    /// Explicit config.toml path (default: $CODEX_HOME/config.toml or ~/.codex/config.toml).
    #[arg(long)]
    pub config_path: Option<PathBuf>,
    /// Do not write; preview the changes only.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct AntigravityArgs {
    #[command(subcommand)]
    pub command: AntigravityCommand,
}

#[derive(Debug, Subcommand)]
pub enum AntigravityCommand {
    /// Point Antigravity CLI at the local nvproxy Gemini gateway (settings.json).
    Configure(AgyConfigure),
}

#[derive(Debug, Args)]
pub struct AgyConfigure {
    /// The gateway base URL (server root, no /v1beta).
    #[arg(long)]
    pub base_url: Option<String>,
    /// Explicit settings.json path (default: ~/.gemini/antigravity-cli/settings.json).
    #[arg(long)]
    pub settings_path: Option<PathBuf>,
    /// Do not write; preview the changes only.
    #[arg(long)]
    pub dry_run: bool,
    /// Register an NVIDIA model id as an Antigravity custom model (repeatable).
    ///
    /// When omitted, the configured/discovered models are offered. Each value
    /// is the upstream NVIDIA model id nvproxy resolves (e.g.
    /// `qwen/qwen4-35b-a3b`); Antigravity selects it by a generated key.
    #[arg(long = "model", value_name = "MODEL_ID")]
    pub models: Vec<String>,
}

#[derive(Debug, Args)]
pub struct ClaudeArgs {
    #[command(subcommand)]
    pub command: ClaudeCommand,
}

#[derive(Debug, Subcommand)]
pub enum ClaudeCommand {
    /// Point Claude Code at the local nvproxy gateway (settings.json).
    Configure(ClConfigure),
}

#[derive(Debug, Args)]
pub struct ClConfigure {
    /// The gateway base URL (server root, no /v1).
    #[arg(long)]
    pub base_url: Option<String>,
    /// The Claude model id to override (e.g. claude-sonnet-5-5).
    #[arg(long)]
    pub override_model: Option<String>,
    /// The nvproxy Anthropic alias to map it to (e.g. nvproxy-claude-sonnet).
    #[arg(long)]
    pub to_alias: Option<String>,
    /// Write the local proxy API key into settings (ANTHROPIC_AUTH_TOKEN).
    /// Requires explicit confirmation; the key is stored in plaintext.
    #[arg(long)]
    pub write_auth_token: bool,
    /// Explicit settings.json path (default: resolved Claude config dir).
    #[arg(long)]
    pub settings_path: Option<PathBuf>,
    /// Do not write; preview the changes only.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct ConfigArgs {
    #[command(subcommand)]
    pub command: ConfigCommand,
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Show the current configuration (secrets redacted).
    Show,
    /// Print the configuration file path.
    Path,
    /// Validate the configuration file.
    Validate,
    /// Set the local proxy API key that agents must present.
    SetProxyKey(SetProxyKey),
}

#[derive(Debug, Args)]
pub struct SetProxyKey {
    /// Read the key from stdin instead of a hidden prompt.
    #[arg(long)]
    pub key_stdin: bool,
}

#[derive(Debug, Args)]
pub struct ProviderArgs {
    #[command(subcommand)]
    pub command: ProviderCommand,
}

#[derive(Debug, Subcommand)]
pub enum ProviderCommand {
    /// List configured providers.
    List,
    /// Add a new provider.
    Add(AddProvider),
    /// Set a provider's API key (hidden input or stdin).
    SetKey(SetKeyProvider),
    /// Set a provider's base URL.
    SetUrl(SetUrlProvider),
    /// Remove a provider (refuses if models reference it).
    Remove(NameArg),
    /// Enable a provider.
    Enable(NameArg),
    /// Disable a provider.
    Disable(NameArg),
}

#[derive(Debug, Args)]
pub struct AddProvider {
    /// Provider name (used as the registry key), e.g. `nvidia`.
    pub name: String,
    /// Upstream base URL, e.g. `https://integrate.api.nvidia.com/v1`.
    pub base_url: String,
    /// Provider display name (defaults to the registry key).
    #[arg(long)]
    pub display_name: Option<String>,
}

#[derive(Debug, Args)]
pub struct SetKeyProvider {
    /// Provider name.
    pub name: String,
    /// Read the key from stdin instead of a hidden prompt.
    #[arg(long)]
    pub key_stdin: bool,
}

#[derive(Debug, Args)]
pub struct SetUrlProvider {
    /// Provider name.
    pub name: String,
    /// New base URL.
    pub url: String,
}

#[derive(Debug, Args)]
pub struct NameArg {
    /// Name.
    pub name: String,
}

#[derive(Debug, Args)]
pub struct ModelArgs {
    #[command(subcommand)]
    pub command: ModelCommand,
}

#[derive(Debug, Subcommand)]
pub enum ModelCommand {
    /// List configured models.
    List,
    /// Add a new model alias.
    Add(AddModel),
    /// Update an existing model.
    Set(SetModel),
    /// Remove a model.
    Remove(NameArg),
    /// Set the default model.
    Default(NameArg),
    /// Enable a model.
    Enable(NameArg),
    /// Disable a model.
    Disable(NameArg),
    /// Refresh the discovered NVIDIA model catalogue and report changes.
    Sync,
    /// Interactively map a discovered NVIDIA model to an Anthropic model slot.
    MapAnthropic(MapAnthropic),
}

#[derive(Debug, Args)]
pub struct MapAnthropic {
    /// Skip the interactive prompts (requires --nvidia-model and --slot).
    #[arg(long)]
    pub non_interactive: bool,
    /// The upstream NVIDIA model id to map (skips the selection prompt).
    #[arg(long)]
    pub nvidia_model: Option<String>,
    /// The Anthropic slot to replace: opus, sonnet, haiku, or custom.
    #[arg(long)]
    pub slot: Option<String>,
    /// Custom Anthropic model id (used when --slot custom).
    #[arg(long)]
    pub anthropic_model_id: Option<String>,
    /// Do not write to disk (preview only).
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct AddModel {
    /// Model alias (the name agents will use), e.g. `coding`.
    pub alias: String,
    /// Provider this model routes to.
    #[arg(long)]
    pub provider: String,
    /// Upstream model id.
    #[arg(long)]
    pub model_id: String,
    /// Optional description.
    #[arg(long)]
    pub description: Option<String>,
    /// Optional Anthropic-facing model id (for Claude Code). Must contain
    /// "claude" or "anthropic" to be retained by Claude Code discovery.
    #[arg(long)]
    pub anthropic_model_id: Option<String>,
    /// Optional Anthropic-facing display name (for model discovery).
    #[arg(long)]
    pub anthropic_display_name: Option<String>,
}

#[derive(Debug, Args)]
pub struct SetModel {
    /// Model alias to update.
    pub alias: String,
    /// New provider (optional).
    #[arg(long)]
    pub provider: Option<String>,
    /// New model id (optional).
    #[arg(long)]
    pub model_id: Option<String>,
    /// New description (optional).
    #[arg(long)]
    pub description: Option<String>,
    /// New Anthropic-facing model id (optional).
    #[arg(long)]
    pub anthropic_model_id: Option<String>,
    /// New Anthropic-facing display name (optional).
    #[arg(long)]
    pub anthropic_display_name: Option<String>,
}

/// Load the JSON config, or an empty one if it does not exist.
fn load_or_empty(path: Option<&std::path::Path>) -> Result<JsonConfig, Error> {
    let opt = match path {
        Some(p) => store::load_from(p)?,
        None => store::load()?,
    };
    Ok(opt.unwrap_or_else(JsonConfig::empty))
}

/// Persist the JSON config to the given (or default) path.
fn persist(cfg: &JsonConfig, path: Option<&std::path::Path>) -> Result<PathBuf, Error> {
    match path {
        Some(p) => store::save_to(p, cfg),
        None => store::save(cfg),
    }
}

/// Run a management subcommand, given the full parsed CLI (for the JSON config
/// path). Returns a process exit code.
///
/// This is the entry point used by `main` for non-server invocations. The
/// server case (`command: None`) is handled by `main` directly.
pub async fn run_with_command(command: Command, cli: &Cli) -> i32 {
    match command {
        Command::Init => match run_init(&cli.json_config) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        },
        Command::Config(a) => match run_config(a, &cli.json_config) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        },
        Command::Provider(a) => match run_provider(a, &cli.json_config) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        },
        Command::Model(a) => match run_model(a, &cli.json_config).await {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        },
        Command::Claude(a) => match run_claude(a, &cli.json_config) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        },
        Command::Antigravity(a) => match run_antigravity(a, &cli.json_config).await {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        },
        Command::Codex(a) => match run_codex(a, &cli.json_config).await {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        },
    }
}

// ---------------------------------------------------------------------------
// config
// ---------------------------------------------------------------------------

fn run_config(args: ConfigArgs, path: &Option<PathBuf>) -> Result<(), Error> {
    match args.command {
        ConfigCommand::Show => {
            let cfg = load_or_empty(path.as_deref())?;
            print_config_redacted(&cfg);
            Ok(())
        }
        ConfigCommand::Path => {
            let p = match path {
                Some(p) => p.clone(),
                None => crate::storage::paths::config_file().ok_or(Error::Internal)?,
            };
            println!("{}", p.display());
            Ok(())
        }
        ConfigCommand::Validate => {
            let cfg = load_or_empty(path.as_deref())?;
            cfg.validate()?;
            println!(
                "configuration is valid (schema_version {})",
                cfg.schema_version
            );
            Ok(())
        }
        ConfigCommand::SetProxyKey(a) => {
            let mut cfg = load_or_empty(path.as_deref())?;
            let secret = read_secret(a.key_stdin)?;
            if secret.trim().is_empty() {
                return Err(Error::BadRequest("proxy API key must not be empty".into()));
            }
            cfg.settings.proxy_api_key = Some(secret.trim().to_string());
            let p = persist(&cfg, path.as_deref())?;
            println!("proxy API key updated -> {}", p.display());
            println!("Agents must present this key as their API key / auth token.");
            Ok(())
        }
    }
}

/// Print the configuration with API keys redacted.
fn print_config_redacted(cfg: &JsonConfig) {
    println!("schema_version: {}", cfg.schema_version);
    println!(
        "default_provider: {}",
        cfg.settings.default_provider.as_deref().unwrap_or("(none)")
    );
    println!(
        "default_model: {}",
        cfg.settings.default_model.as_deref().unwrap_or("(none)")
    );
    println!("providers:");
    if cfg.providers.is_empty() {
        println!("  (none)");
    }
    for (name, p) in &cfg.providers {
        println!(
            "  {name}: url={} enabled={} key={} default_model={}",
            p.base_url,
            p.enabled,
            if p.has_key() { "(set)" } else { "(unset)" },
            p.default_model.as_deref().unwrap_or("(none)")
        );
    }
    println!("models:");
    if cfg.models.is_empty() {
        println!("  (none)");
    }
    for (alias, m) in &cfg.models {
        println!(
            "  {alias}: provider={} model_id={} enabled={} description={}",
            m.provider,
            m.model_id,
            m.enabled,
            if m.description.is_empty() {
                "(none)"
            } else {
                &m.description
            }
        );
    }
}

// ---------------------------------------------------------------------------
// provider
// ---------------------------------------------------------------------------

fn run_provider(args: ProviderArgs, path: &Option<PathBuf>) -> Result<(), Error> {
    match args.command {
        ProviderCommand::List => {
            let cfg = load_or_empty(path.as_deref())?;
            if cfg.providers.is_empty() {
                println!("no providers configured");
                return Ok(());
            }
            for (name, p) in &cfg.providers {
                println!(
                    "{name}\turl={}\tenabled={}\tkey={}",
                    p.base_url,
                    p.enabled,
                    if p.has_key() { "(set)" } else { "(unset)" }
                );
            }
            Ok(())
        }
        ProviderCommand::Add(a) => {
            let mut cfg = load_or_empty(path.as_deref())?;
            let key = a.name.to_lowercase();
            if cfg.providers.contains_key(&key) {
                return Err(Error::BadRequest(format!(
                    "provider '{}' already exists; use 'provider set-url' or 'provider set-key'",
                    a.name
                )));
            }
            let mut entry =
                ProviderEntry::new(a.display_name.unwrap_or_else(|| a.name.clone()), a.base_url);
            entry.name = a.name.clone();
            cfg.providers.insert(key, entry);
            let p = persist(&cfg, path.as_deref())?;
            println!("added provider '{}' -> {}", a.name, p.display());
            Ok(())
        }
        ProviderCommand::SetKey(a) => {
            let mut cfg = load_or_empty(path.as_deref())?;
            let key = a.name.to_lowercase();
            let entry = cfg
                .providers
                .get_mut(&key)
                .ok_or_else(|| Error::BadRequest(format!("unknown provider '{}'", a.name)))?;
            let secret = read_secret(a.key_stdin)?;
            if secret.trim().is_empty() {
                return Err(Error::BadRequest("API key must not be empty".into()));
            }
            entry.api_key = secret.trim().to_string();
            let p = persist(&cfg, path.as_deref())?;
            println!("updated API key for '{}' -> {}", a.name, p.display());
            Ok(())
        }
        ProviderCommand::SetUrl(a) => {
            let mut cfg = load_or_empty(path.as_deref())?;
            let key = a.name.to_lowercase();
            let entry = cfg
                .providers
                .get_mut(&key)
                .ok_or_else(|| Error::BadRequest(format!("unknown provider '{}'", a.name)))?;
            entry.base_url = a.url;
            let p = persist(&cfg, path.as_deref())?;
            println!("updated base URL for '{}' -> {}", a.name, p.display());
            Ok(())
        }
        ProviderCommand::Remove(a) => {
            let mut cfg = load_or_empty(path.as_deref())?;
            let key = a.name.to_lowercase();
            if !cfg.providers.contains_key(&key) {
                return Err(Error::BadRequest(format!("unknown provider '{}'", a.name)));
            }
            // Refuse if models reference it.
            let dependents: Vec<_> = cfg
                .models
                .iter()
                .filter(|(_, m)| m.provider == key)
                .map(|(alias, _)| alias.as_str())
                .collect();
            if !dependents.is_empty() {
                return Err(Error::BadRequest(format!(
                    "provider '{name}' is referenced by models: {deps}. \
                     remove or reassign those models first",
                    name = a.name,
                    deps = dependents.join(", ")
                )));
            }
            cfg.providers.remove(&key);
            let p = persist(&cfg, path.as_deref())?;
            println!("removed provider '{}' -> {}", a.name, p.display());
            Ok(())
        }
        ProviderCommand::Enable(a) => set_provider_enabled(path, &a.name, true),
        ProviderCommand::Disable(a) => set_provider_enabled(path, &a.name, false),
    }
}

fn set_provider_enabled(path: &Option<PathBuf>, name: &str, enabled: bool) -> Result<(), Error> {
    let mut cfg = load_or_empty(path.as_deref())?;
    let key = name.to_lowercase();
    let entry = cfg
        .providers
        .get_mut(&key)
        .ok_or_else(|| Error::BadRequest(format!("unknown provider '{name}'")))?;
    entry.enabled = enabled;
    let p = persist(&cfg, path.as_deref())?;
    println!(
        "{} provider '{}' -> {}",
        if enabled { "enabled" } else { "disabled" },
        name,
        p.display()
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// model
// ---------------------------------------------------------------------------

async fn run_model(args: ModelArgs, path: &Option<PathBuf>) -> Result<(), Error> {
    match args.command {
        ModelCommand::List => {
            let cfg = load_or_empty(path.as_deref())?;
            if cfg.models.is_empty() {
                println!("no models configured");
                return Ok(());
            }
            for (alias, m) in &cfg.models {
                let is_default = cfg.settings.default_model.as_deref() == Some(alias.as_str());
                println!(
                    "{alias}\tprovider={}\tmodel_id={}\tenabled={}\tdefault={}",
                    m.provider, m.model_id, m.enabled, is_default
                );
            }
            Ok(())
        }
        ModelCommand::Add(a) => {
            let mut cfg = load_or_empty(path.as_deref())?;
            let alias = a.alias.trim().to_string();
            if alias.is_empty() {
                return Err(Error::BadRequest("model alias must not be empty".into()));
            }
            if cfg.models.contains_key(&alias) {
                return Err(Error::BadRequest(format!(
                    "model '{alias}' already exists; use 'model set' to update it"
                )));
            }
            if !cfg.providers.contains_key(&a.provider.to_lowercase()) {
                return Err(Error::BadRequest(format!(
                    "unknown provider '{}' (add it with 'provider add')",
                    a.provider
                )));
            }
            if a.model_id.trim().is_empty() {
                return Err(Error::BadRequest("model_id must not be empty".into()));
            }
            let mut entry = ModelEntry::new(a.provider.to_lowercase(), a.model_id);
            entry.description = a.description.unwrap_or_default();
            entry.anthropic_model_id = a.anthropic_model_id.filter(|s| !s.trim().is_empty());
            entry.anthropic_display_name =
                a.anthropic_display_name.filter(|s| !s.trim().is_empty());
            // Validate uniqueness of the Anthropic id before inserting.
            if let Some(aid) = &entry.anthropic_model_id {
                let dup = cfg
                    .models
                    .values()
                    .any(|m| m.anthropic_model_id.as_deref() == Some(aid.as_str()));
                if dup {
                    return Err(Error::BadRequest(format!(
                        "duplicate anthropic_model_id '{aid}' (must be unique)"
                    )));
                }
            }
            cfg.models.insert(alias, entry);
            let p = persist(&cfg, path.as_deref())?;
            println!("added model -> {}", p.display());
            Ok(())
        }
        ModelCommand::Set(a) => {
            let mut cfg = load_or_empty(path.as_deref())?;
            let alias = a.alias.trim().to_string();
            if !cfg.models.contains_key(&alias) {
                return Err(Error::BadRequest(format!("unknown model '{alias}'")));
            }

            // Compute the new anthropic id and validate uniqueness BEFORE taking
            // a mutable borrow of the model entry.
            let anthropic_id_provided = a.anthropic_model_id.is_some();
            let new_anthropic_id = a.anthropic_model_id.filter(|s| !s.trim().is_empty());
            if let Some(aid) = &new_anthropic_id {
                let dup = cfg.models.iter().any(|(k, m)| {
                    k != &alias && m.anthropic_model_id.as_deref() == Some(aid.as_str())
                });
                if dup {
                    return Err(Error::BadRequest(format!(
                        "duplicate anthropic_model_id '{aid}' (must be unique)"
                    )));
                }
            }

            let entry = cfg
                .models
                .get_mut(&alias)
                .ok_or_else(|| Error::BadRequest(format!("unknown model '{alias}'")))?;
            if let Some(provider) = a.provider {
                let key = provider.to_lowercase();
                if !cfg.providers.contains_key(&key) {
                    return Err(Error::BadRequest(format!("unknown provider '{provider}'")));
                }
                entry.provider = key;
            }
            if let Some(model_id) = a.model_id {
                if model_id.trim().is_empty() {
                    return Err(Error::BadRequest("model_id must not be empty".into()));
                }
                entry.model_id = model_id;
            }
            if let Some(description) = a.description {
                entry.description = description;
            }
            if anthropic_id_provided {
                entry.anthropic_model_id = new_anthropic_id;
            }
            if a.anthropic_display_name.is_some() {
                entry.anthropic_display_name =
                    a.anthropic_display_name.filter(|s| !s.trim().is_empty());
            }
            let p = persist(&cfg, path.as_deref())?;
            println!("updated model '{alias}' -> {}", p.display());
            Ok(())
        }
        ModelCommand::Remove(a) => {
            let mut cfg = load_or_empty(path.as_deref())?;
            let alias = a.name.trim();
            if cfg.models.remove(alias).is_none() {
                return Err(Error::BadRequest(format!("unknown model '{alias}'")));
            }
            // If it was the default, clear the default.
            if cfg.settings.default_model.as_deref() == Some(alias) {
                cfg.settings.default_model = None;
            }
            let p = persist(&cfg, path.as_deref())?;
            println!("removed model '{alias}' -> {}", p.display());
            Ok(())
        }
        ModelCommand::Default(a) => {
            let mut cfg = load_or_empty(path.as_deref())?;
            let alias = a.name.trim();
            let entry = cfg
                .models
                .get(alias)
                .ok_or_else(|| Error::BadRequest(format!("unknown model '{alias}'")))?;
            if !entry.enabled {
                return Err(Error::BadRequest(format!("model '{alias}' is disabled")));
            }
            cfg.settings.default_model = Some(alias.to_string());
            let p = persist(&cfg, path.as_deref())?;
            println!("default model set to '{alias}' -> {}", p.display());
            Ok(())
        }
        ModelCommand::Enable(a) => set_model_enabled(path, &a.name, true),
        ModelCommand::Disable(a) => set_model_enabled(path, &a.name, false),
        ModelCommand::Sync => run_model_sync(path).await,
        ModelCommand::MapAnthropic(a) => run_map_anthropic(a, path).await,
    }
}

fn set_model_enabled(path: &Option<PathBuf>, name: &str, enabled: bool) -> Result<(), Error> {
    let mut cfg = load_or_empty(path.as_deref())?;
    let alias = name.trim();
    let entry = cfg
        .models
        .get_mut(alias)
        .ok_or_else(|| Error::BadRequest(format!("unknown model '{name}'")))?;
    entry.enabled = enabled;
    // Disabling the default model clears the default.
    if !enabled && cfg.settings.default_model.as_deref() == Some(alias) {
        cfg.settings.default_model = None;
    }
    let p = persist(&cfg, path.as_deref())?;
    println!(
        "{} model '{name}' -> {}",
        if enabled { "enabled" } else { "disabled" },
        p.display()
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// model sync / anthropic mapping
// ---------------------------------------------------------------------------

/// Build a runtime [`Config`] from the persistent JSON config so the CLI can
/// reuse the server's discovery fetch (base URL + credential resolution).
///
/// Environment overrides are applied by the loader, so an `NVIDIA_API_KEY` in
/// the environment is honored. Returns an error if no usable provider/key.
fn build_runtime_config(path: &Option<PathBuf>) -> Result<crate::config::Config, Error> {
    let json = load_or_empty(path.as_deref())?;
    // Load without validating: the CLI discovery fetch only needs the provider
    // base URL and credential, not a fully valid server configuration (e.g. a
    // proxy API key is irrelevant here and would otherwise block the command).
    // `load_unvalidated` applies env overrides and resolves secrets from env.
    let mut cfg = crate::config::load_unvalidated(None)?;
    crate::config::apply_json(&mut cfg, &json)?;
    crate::config::reapply_env_overrides(&mut cfg);
    // Mark the provider configured if a key resolved from env or JSON.
    cfg.provider.nvidia.configured = cfg.provider.nvidia.api_key.is_some();
    Ok(cfg)
}

/// Fetch the discovered NVIDIA model list using the configured provider.
///
/// Returns the model ids (sorted). Errors if the provider is not configured or
/// the fetch fails. Never prints the credential.
async fn fetch_discovered_models(
    cfg: &crate::config::Config,
) -> Result<Vec<crate::providers::nvidia::catalog::DiscoveredModel>, Error> {
    if cfg.provider.nvidia.api_key.is_none() {
        return Err(Error::BadRequest(
            "no NVIDIA API key configured; set it with 'nvproxy provider set-key nvidia' \
             or the NVIDIA_API_KEY environment variable"
                .into(),
        ));
    }
    let catalog = crate::providers::nvidia::catalog::ModelCatalog::from_config(cfg);
    let snap = catalog.refresh().await;
    if snap.is_empty() {
        return Err(Error::BadRequest(
            "failed to fetch the NVIDIA model list (provider unreachable or not configured)".into(),
        ));
    }
    Ok(snap.models.values().cloned().collect())
}

/// `nvproxy model sync` — refresh the catalogue and report changes.
async fn run_model_sync(path: &Option<PathBuf>) -> Result<(), Error> {
    {
        let cfg = build_runtime_config(path)?;
        let result = fetch_discovered_models(&cfg).await;

        let json = load_or_empty(path.as_deref())?;
        let configured_count = json.models.len();

        match result {
            Ok(models) => {
                let discovered_ids: std::collections::BTreeSet<String> =
                    models.iter().map(|m| m.id.clone()).collect();
                let known_ids: std::collections::BTreeSet<String> =
                    json.models.values().map(|m| m.model_id.clone()).collect();

                let new_ids: Vec<_> = discovered_ids.difference(&known_ids).collect();
                let missing_ids: Vec<_> = known_ids.difference(&discovered_ids).collect();

                println!("NVIDIA model catalogue refresh: succeeded");
                println!("  discovered models:        {}", models.len());
                println!("  new model ids:            {}", new_ids.len());
                println!(
                    "  configured models no longer present upstream: {}",
                    missing_ids.len()
                );
                println!("  configured mappings:      {}", configured_count);
                if !new_ids.is_empty() {
                    println!();
                    println!("New models available (first 20):");
                    for id in new_ids.iter().take(20) {
                        println!("  + {id}");
                    }
                    if new_ids.len() > 20 {
                        println!("  … and {} more", new_ids.len() - 20);
                    }
                }
                if !missing_ids.is_empty() {
                    println!();
                    println!("Configured models not seen upstream (kept, not removed):");
                    for id in missing_ids.iter().take(20) {
                        println!("  - {id}");
                    }
                }
                println!();
                println!("Mappings are never created or removed automatically.");
                println!("Use 'nvproxy model map-anthropic' to map a model to a Claude slot.");
                Ok(())
            }
            Err(e) => {
                eprintln!("NVIDIA model catalogue refresh: failed");
                eprintln!("  {e}");
                eprintln!("  configured mappings: {}", configured_count);
                eprintln!("Existing configuration is unchanged.");
                Err(e)
            }
        }
    }
}

/// The known Anthropic model slots a user can map to.
const ANTHROPIC_SLOTS: [(&str, &str); 3] = [
    ("opus", "Claude Opus"),
    ("sonnet", "Claude Sonnet"),
    ("haiku", "Claude Haiku"),
];

/// `nvproxy model map-anthropic` — map a discovered NVIDIA model to an
/// Anthropic model slot, persisting an `anthropic_model_id` mapping.
async fn run_map_anthropic(args: MapAnthropic, path: &Option<PathBuf>) -> Result<(), Error> {
    {
        let cfg = build_runtime_config(path)?;
        let models = fetch_discovered_models(&cfg).await?;
        let mut json = load_or_empty(path.as_deref())?;

        // 1. Select the NVIDIA model.
        let nvidia_model = match &args.nvidia_model {
            Some(m) if !m.trim().is_empty() => {
                // Validate it was discovered (warn but allow if not).
                let target = m.trim();
                if !models.iter().any(|d| d.id == target) {
                    eprintln!(
                        "warning: '{target}' was not found in the discovered list; using it anyway"
                    );
                }
                target.to_string()
            }
            _ => {
                println!("NVProxy — Anthropic Model Mapping");
                println!();
                println!("Discovered NVIDIA models:");
                println!();
                for (i, m) in models.iter().enumerate() {
                    println!("[{}] {}", i + 1, m.id);
                }
                println!();
                let selection = prompt_line("Select the NVIDIA model: ", "")?;
                let idx: usize = selection
                    .trim()
                    .parse()
                    .map_err(|_| Error::BadRequest("invalid selection".into()))?;
                if idx == 0 || idx > models.len() {
                    return Err(Error::BadRequest("selection out of range".into()));
                }
                models[idx - 1].id.clone()
            }
        };

        // 2. Select the Anthropic slot.
        let (slot_key, anthropic_id, display_name) = match &args.slot {
            Some(s) => resolve_slot(s.trim(), args.anthropic_model_id.as_deref())?,
            None => {
                println!();
                println!("Which Anthropic model should this replace?");
                println!();
                for (i, (_key, label)) in ANTHROPIC_SLOTS.iter().enumerate() {
                    println!("[{}] {label}", i + 1);
                }
                println!("[{}] Custom Anthropic model ID", ANTHROPIC_SLOTS.len() + 1);
                println!();
                let selection = prompt_line("Select model slot: ", "")?;
                let idx: usize = selection
                    .trim()
                    .parse()
                    .map_err(|_| Error::BadRequest("invalid selection".into()))?;
                if idx == 0 || idx > ANTHROPIC_SLOTS.len() + 1 {
                    return Err(Error::BadRequest("selection out of range".into()));
                }
                if idx <= ANTHROPIC_SLOTS.len() {
                    let (key, label) = ANTHROPIC_SLOTS[idx - 1];
                    let aid = default_anthropic_id_for_slot(key);
                    (key.to_string(), aid, label.to_string())
                } else {
                    let custom = prompt_line("Custom Anthropic model id: ", "")?;
                    if custom.trim().is_empty() {
                        return Err(Error::BadRequest(
                            "custom model id must not be empty".into(),
                        ));
                    }
                    (
                        "custom".to_string(),
                        custom.trim().to_string(),
                        custom.trim().to_string(),
                    )
                }
            }
        };

        // 3. Derive a stable registry alias and display name.
        let slug = model_id_to_slug(&nvidia_model);
        let registry_alias = format!("{slug}-{}", short_slot(&slot_key));
        let display = format!("NVProxy {} ({nvidia_model})", slot_label(&slot_key));

        println!();
        println!("Selected NVIDIA model:");
        println!("  {nvidia_model}");
        println!();
        println!("Selected Anthropic model:");
        println!("  {display_name} ({anthropic_id})");
        println!();
        println!("NVProxy registry alias:");
        println!("  {registry_alias}");
        println!();

        // 4. Confirm and persist.
        if args.dry_run {
            println!("dry-run: no changes written.");
            return Ok(());
        }
        let confirm = prompt_line("Save mapping? [y/N] ", "n")?;
        if !confirm.eq_ignore_ascii_case("y") && !confirm.eq_ignore_ascii_case("yes") {
            println!("aborted; no changes written.");
            return Ok(());
        }

        upsert_anthropic_mapping(
            &mut json,
            &registry_alias,
            &nvidia_model,
            &anthropic_id,
            &display,
        )?;
        let p = persist(&json, path.as_deref())?;
        println!("mapping saved -> {}", p.display());
        println!();
        println!("Claude Code can now discover '{anthropic_id}'.");
        Ok(())
    }
}

/// Resolve a slot key ("opus"/"sonnet"/"haiku"/"custom") to (slot, anthropic_id, display).
fn resolve_slot(slot: &str, custom_id: Option<&str>) -> Result<(String, String, String), Error> {
    match slot.to_ascii_lowercase().as_str() {
        "opus" | "sonnet" | "haiku" => {
            let aid = default_anthropic_id_for_slot(slot);
            Ok((slot.to_string(), aid, slot_label(slot).to_string()))
        }
        "custom" => {
            let cid = custom_id.filter(|s| !s.trim().is_empty()).ok_or_else(|| {
                Error::BadRequest("--anthropic-model-id is required for --slot custom".to_string())
            })?;
            Ok((
                "custom".to_string(),
                cid.trim().to_string(),
                cid.trim().to_string(),
            ))
        }
        other => Err(Error::BadRequest(format!(
            "unknown slot '{other}' (expected opus, sonnet, haiku, or custom)"
        ))),
    }
}

/// The default Anthropic-facing id for a standard slot.
fn default_anthropic_id_for_slot(slot: &str) -> String {
    format!("nvproxy-claude-{slot}")
}

/// A human label for a slot key.
fn slot_label(slot: &str) -> &'static str {
    match slot {
        "opus" => "Opus",
        "sonnet" => "Sonnet",
        "haiku" => "Haiku",
        _ => "Custom",
    }
}

/// A short registry-friendly slot token.
fn short_slot(slot: &str) -> &'static str {
    match slot {
        "opus" => "opus",
        "sonnet" => "sonnet",
        "haiku" => "haiku",
        _ => "custom",
    }
}

/// Convert a model id to a registry-friendly slug (lowercase, non-alnum → '-').
fn model_id_to_slug(model_id: &str) -> String {
    model_id
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}

/// Insert or update a model entry carrying an Anthropic mapping.
fn upsert_anthropic_mapping(
    json: &mut JsonConfig,
    alias: &str,
    nvidia_model: &str,
    anthropic_id: &str,
    display: &str,
) -> Result<(), Error> {
    // Determine the provider: the default provider, else the sole provider.
    let provider = json
        .settings
        .default_provider
        .clone()
        .or_else(|| {
            if json.providers.len() == 1 {
                json.providers.keys().next().cloned()
            } else {
                None
            }
        })
        .ok_or_else(|| Error::BadRequest("no provider configured to map against".to_string()))?;

    // Validate the anthropic id is not already used by a *different* alias.
    let dup = json
        .models
        .iter()
        .any(|(k, m)| k != alias && m.anthropic_model_id.as_deref() == Some(anthropic_id));
    if dup {
        return Err(Error::BadRequest(format!(
            "anthropic_model_id '{anthropic_id}' is already used by another model"
        )));
    }

    let entry = json
        .models
        .entry(alias.to_string())
        .or_insert_with(|| ModelEntry::new(provider.clone(), nvidia_model));
    entry.provider = provider;
    entry.model_id = nvidia_model.to_string();
    entry.enabled = true;
    entry.description = format!("NVIDIA model mapped to {display}");
    entry.anthropic_model_id = Some(anthropic_id.to_string());
    entry.anthropic_display_name = Some(display.to_string());

    json.validate()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// claude configure
// ---------------------------------------------------------------------------

/// `nvproxy claude configure` — point Claude Code at the local nvproxy gateway.
fn run_claude(args: ClaudeArgs, json_path: &Option<PathBuf>) -> Result<(), Error> {
    match args.command {
        ClaudeCommand::Configure(a) => run_claude_configure(a, json_path),
    }
}

fn run_claude_configure(args: ClConfigure, json_path: &Option<PathBuf>) -> Result<(), Error> {
    let json = load_or_empty(json_path.as_deref())?;

    // Determine the base URL: explicit flag, else derive from the server config
    // (host/port) so the default matches where nvproxy actually listens.
    let base_url = match &args.base_url {
        Some(u) if !u.trim().is_empty() => normalize_base_url(u.trim())?,
        _ => {
            let cfg = crate::config::load_unvalidated(None)?;
            let host = if cfg.is_loopback() {
                "127.0.0.1".to_string()
            } else {
                cfg.server.host.clone()
            };
            format!("http://{host}:{}", cfg.server.port)
        }
    };

    // Determine the model override mapping.
    let mut overrides: Vec<(String, String)> = Vec::new();
    match (&args.override_model, &args.to_alias) {
        (Some(m), Some(alias)) if !m.trim().is_empty() && !alias.trim().is_empty() => {
            overrides.push((m.trim().to_string(), alias.trim().to_string()));
        }
        (Some(_), None) | (None, Some(_)) => {
            return Err(Error::BadRequest(
                "--override-model and --to-alias must be used together".to_string(),
            ));
        }
        _ => {
            // No explicit override: if exactly one Anthropic mapping exists, offer
            // it; otherwise skip the override (discovery still lists models).
            let mapped: Vec<_> = json
                .models
                .values()
                .filter_map(|m| m.anthropic_model_id.as_deref())
                .collect();
            if mapped.len() == 1 {
                println!("note: one Anthropic mapping is configured ({}).", mapped[0]);
                println!(
                    "      Pass --override-model <claude-id> --to-alias {} to pin a slot.",
                    mapped[0]
                );
            }
        }
    }

    // Resolve the auth token to write (only if explicitly requested).
    let mut auth_token: Option<String> = None;
    if args.write_auth_token {
        // Prefer the configured proxy key; else generate/require one.
        let configured = json
            .settings
            .proxy_api_key
            .clone()
            .filter(|s| !s.trim().is_empty());
        let token = match configured {
            Some(t) => t,
            None => {
                return Err(Error::BadRequest(
                    "no proxy API key is configured; set one with 'nvproxy config set-proxy-key' \
                     before writing it to settings"
                        .to_string(),
                ));
            }
        };
        // Explicit confirmation: the settings file will contain a plaintext secret.
        println!();
        println!("WARNING: this will write the local proxy API key into the Claude settings file");
        println!("         in plaintext. The file will contain a local credential.");
        let confirm = prompt_line("Write the auth token to settings? [y/N] ", "n")?;
        if !confirm.eq_ignore_ascii_case("y") && !confirm.eq_ignore_ascii_case("yes") {
            println!("auth token not written; continuing without it.");
        } else {
            auth_token = Some(token);
        }
    }

    // Show the exact changes and confirm before writing.
    println!();
    println!("Claude Code gateway configuration:");
    println!("  base URL:  {base_url}");
    if !overrides.is_empty() {
        println!("  model overrides:");
        for (claude_id, alias) in &overrides {
            println!("    {claude_id} -> {alias}");
        }
    }
    println!("  gateway model discovery: enabled");
    println!(
        "  auth token: {}",
        if auth_token.is_some() {
            "will be written (redacted here)"
        } else {
            "not written"
        }
    );

    if args.dry_run {
        println!();
        println!("dry-run: no changes written.");
        return Ok(());
    }

    let confirm = prompt_line("Apply these changes? [y/N] ", "n")?;
    if !confirm.eq_ignore_ascii_case("y") && !confirm.eq_ignore_ascii_case("yes") {
        println!("aborted; no changes written.");
        return Ok(());
    }

    let (update, path) = crate::storage::claude_settings::apply_gateway_settings(
        &base_url,
        &overrides,
        auth_token.as_deref(),
        args.settings_path.as_deref(),
    )?;

    println!();
    println!("settings written to {}", path.display());
    if update.will_backup {
        println!("(a timestamped backup was created next to it)");
    }
    if !update.env_changes.is_empty() {
        println!("env changes:");
        for (k, v) in &update.env_changes {
            println!("  {k} = {v}");
        }
    }
    if !update.model_overrides.is_empty() {
        println!("model overrides:");
        for (k, v) in &update.model_overrides {
            println!("  {k} -> {v}");
        }
    }

    println!();
    println!("Verify with Claude Code:");
    println!("  claude --debug");
    println!("  then inside Claude Code: /status and /model");
    println!("The base URL should point at nvproxy and your NVIDIA-backed alias should appear.");
    Ok(())
}

/// `nvproxy antigravity` — configure Antigravity CLI (agy) for the gateway.
async fn run_antigravity(args: AntigravityArgs, json_path: &Option<PathBuf>) -> Result<(), Error> {
    match args.command {
        AntigravityCommand::Configure(a) => run_antigravity_configure(a, json_path).await,
    }
}

/// Build a registry-friendly Antigravity model key from an NVIDIA model id.
///
/// The key is what the user passes to `agy --model <key>` or picks in `/model`.
fn antigravity_model_key(model_id: &str) -> String {
    format!("nvproxy-{}", model_id_to_slug(model_id))
}

/// A human label for an NVIDIA model id shown in `agy /model`.
fn antigravity_model_label(model_id: &str) -> String {
    format!("NVProxy {model_id}")
}

async fn run_antigravity_configure(
    args: AgyConfigure,
    json_path: &Option<PathBuf>,
) -> Result<(), Error> {
    let json = load_or_empty(json_path.as_deref())?;

    // Determine the base URL: explicit flag, else derive from the server config.
    let base_url = match &args.base_url {
        Some(u) if !u.trim().is_empty() => normalize_base_url(u.trim())?,
        _ => {
            let cfg = crate::config::load_unvalidated(None)?;
            let host = if cfg.is_loopback() {
                "127.0.0.1".to_string()
            } else {
                cfg.server.host.clone()
            };
            format!("http://{host}:{}", cfg.server.port)
        }
    };

    // Resolve which NVIDIA model ids to register as Antigravity custom models.
    // Explicit `--model` flags win; otherwise offer the configured + discovered
    // models. The id stored is the PLAIN upstream id nvproxy resolves — never a
    // `gemini-api://` URI (Antigravity v1.6.1 passes such a scheme through
    // verbatim as the model id and 404s).
    let mut model_ids: Vec<String> = args
        .models
        .iter()
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
        .collect();

    let mut discovery_note = String::new();
    if model_ids.is_empty() {
        // Try to offer discovered + configured models.
        let mut seen = std::collections::BTreeSet::new();
        for alias in json.models.keys() {
            if let Some(entry) = json.models.get(alias) {
                if !entry.model_id.trim().is_empty() {
                    seen.insert(entry.model_id.clone());
                }
            }
        }
        // Best-effort discovery (never fatal): if the provider is reachable,
        // offer the live catalogue too.
        match build_runtime_config(json_path) {
            Ok(cfg) => match fetch_discovered_models(&cfg).await {
                Ok(discovered) => {
                    for m in discovered {
                        seen.insert(m.id);
                    }
                }
                Err(e) => {
                    discovery_note = format!("(model discovery unavailable: {e})");
                }
            },
            Err(e) => {
                discovery_note = format!("(model discovery unavailable: {e})");
            }
        }
        model_ids = seen.into_iter().collect();
    }

    let specs: Vec<crate::storage::antigravity_settings::CustomModelSpec> = model_ids
        .iter()
        .map(|id| crate::storage::antigravity_settings::CustomModelSpec {
            key: antigravity_model_key(id),
            model_name: id.clone(),
            label: antigravity_model_label(id),
        })
        .collect();

    // The proxy key the user must put in GEMINI_API_KEY (the LOCAL proxy key,
    // never the NVIDIA key). Resolved for display only; never written to the
    // settings file.
    let proxy_key_hint = json
        .settings
        .proxy_api_key
        .clone()
        .filter(|s| !s.trim().is_empty())
        .map(|_| "the configured nvproxy proxy key".to_string())
        .unwrap_or_else(|| {
            "your nvproxy proxy key (set one with 'nvproxy config set-proxy-key')".to_string()
        });

    println!();
    println!("Antigravity CLI (agy) gateway configuration:");
    println!("  settings file will set:  modelProvider = \"gemini\"");
    if !specs.is_empty() {
        println!("  and register {} custom model(s):", specs.len());
        for spec in &specs {
            println!("    {}  ->  {}", spec.key, spec.model_name);
        }
    } else {
        println!("  (no models registered — pass --model MODEL_ID to add some)");
    }
    if !discovery_note.is_empty() {
        println!("  {discovery_note}");
    }
    println!();
    println!("Antigravity reads its credential and endpoint from ENVIRONMENT VARIABLES,");
    println!("not from settings.json. Set these in your shell before running `agy`:");
    println!();
    println!("  Bash/Zsh:");
    println!("    export GEMINI_API_KEY=\"<{}>\"", proxy_key_hint);
    println!("    export GOOGLE_GEMINI_BASE_URL=\"{}\"", base_url);
    println!();
    println!("  PowerShell:");
    println!("    $env:GEMINI_API_KEY = \"<{}>\"", proxy_key_hint);
    println!("    $env:GOOGLE_GEMINI_BASE_URL = \"{}\"", base_url);
    println!();
    println!("GEMINI_API_KEY must be the LOCAL nvproxy proxy key, never the NVIDIA API key.");
    println!("nvproxy injects the real NVIDIA credential on egress.");
    println!();
    println!("Note: this configures the Antigravity CLI (`agy`). The Antigravity desktop");
    println!("application does not support a custom Gemini endpoint URL;");
    println!("GOOGLE_GEMINI_BASE_URL does not redirect the desktop app.");

    if args.dry_run {
        println!();
        println!("dry-run: no changes written.");
        return Ok(());
    }

    let confirm = prompt_line("Write these settings to the file? [y/N] ", "n")?;
    if !confirm.eq_ignore_ascii_case("y") && !confirm.eq_ignore_ascii_case("yes") {
        println!("aborted; no changes written.");
        return Ok(());
    }

    let (update, path) = crate::storage::antigravity_settings::apply_gateway_settings(
        args.settings_path.as_deref(),
        &specs,
    )?;

    println!();
    println!("settings written to {}", path.display());
    if update.will_backup {
        println!("(a timestamped backup was created next to it)");
    }
    if update.model_provider_set {
        println!("modelProvider set to \"gemini\"");
    } else {
        println!("modelProvider was already \"gemini\" (unchanged)");
    }
    if !update.custom_models.is_empty() {
        println!(
            "custom models registered: {}",
            update.custom_models.join(", ")
        );
    }

    println!();
    println!("Verify:");
    println!(
        "  curl -sS {}/v1beta/models -H \"x-goog-api-key: $GEMINI_API_KEY\"",
        base_url
    );
    println!("  agy");
    if !specs.is_empty() {
        println!("Then select a model in Antigravity with `/model` (or `agy --model <key>`).");
    } else {
        println!("Then use Antigravity's model selection, or re-run with --model MODEL_ID.");
    }
    Ok(())
}

async fn run_codex(args: CodexArgs, json_path: &Option<PathBuf>) -> Result<(), Error> {
    match args.command {
        CodexCommand::Configure(a) => run_codex_configure(a, json_path).await,
    }
}

async fn run_codex_configure(
    args: CodexConfigure,
    json_path: &Option<PathBuf>,
) -> Result<(), Error> {
    let json = load_or_empty(json_path.as_deref())?;

    // Determine the base URL: explicit flag, else derive from the server config.
    // Codex appends only `/responses`, so the base URL must include `/v1`.
    let base_url = match &args.base_url {
        Some(u) if !u.trim().is_empty() => {
            let normalized = normalize_base_url(u.trim())?;
            format!("{normalized}/v1")
        }
        _ => {
            let cfg = crate::config::load_unvalidated(None)?;
            let host = if cfg.is_loopback() {
                "127.0.0.1".to_string()
            } else {
                cfg.server.host.clone()
            };
            format!("http://{host}:{}", cfg.server.port) + "/v1"
        }
    };

    // Resolve the model slug: explicit flag, else the default model, else the
    // first configured alias.
    let model = match &args.model {
        Some(m) if !m.trim().is_empty() => m.trim().to_string(),
        _ => {
            if let Some(def) = &json.settings.default_model {
                if !def.trim().is_empty() {
                    def.clone()
                } else {
                    json.models
                        .keys()
                        .next()
                        .cloned()
                        .unwrap_or_else(|| "qwen/qwen4-35b-a3b".to_string())
                }
            } else {
                json.models
                    .keys()
                    .next()
                    .cloned()
                    .unwrap_or_else(|| "qwen/qwen4-35b-a3b".to_string())
            }
        }
    };

    let spec = crate::storage::codex_settings::CodexProviderSpec {
        provider_id: args.provider_id.clone(),
        base_url: base_url.clone(),
        env_key: args.env_key.clone(),
        model: model.clone(),
    };

    println!();
    println!("OpenAI Codex CLI gateway configuration:");
    println!("  config file will set:");
    println!("    model = \"{}\"", spec.model);
    println!("    model_provider = \"{}\"", spec.provider_id);
    println!("    [model_providers.{}]", spec.provider_id);
    println!("      base_url = \"{}\"", spec.base_url);
    println!("      wire_api = \"responses\"");
    println!("      env_key = \"{}\"", spec.env_key);
    println!();
    println!("Codex reads its credential from the ENVIRONMENT VARIABLE named by env_key,");
    println!("not from config.toml. Set it in your shell before running `codex`:");
    println!();
    println!("  Bash/Zsh:");
    println!("    export {}=\"<your nvproxy proxy key>\"", spec.env_key);
    println!();
    println!("  PowerShell:");
    println!("    $env:{} = \"<your nvproxy proxy key>\"", spec.env_key);
    println!();
    println!("The value must be the LOCAL nvproxy proxy key, never the NVIDIA API key.");
    println!("nvproxy injects the real NVIDIA credential on egress.");
    println!();
    println!("Note: the base URL includes /v1 because Codex appends only /responses.");
    println!("wire_api = \"chat\" is not valid in recent Codex; only \"responses\" works.");

    if args.dry_run {
        println!();
        println!("dry-run: no changes written.");
        return Ok(());
    }

    let confirm = prompt_line("Write these settings to the file? [y/N] ", "n")?;
    if !confirm.eq_ignore_ascii_case("y") && !confirm.eq_ignore_ascii_case("yes") {
        println!("aborted; no changes written.");
        return Ok(());
    }

    let (update, path) =
        crate::storage::codex_settings::apply_gateway_settings(args.config_path.as_deref(), &spec)?;

    println!();
    println!("config written to {}", path.display());
    if update.will_backup {
        println!("(a timestamped backup was created next to it)");
    }
    if update.model_set {
        println!("model set to \"{}\"", spec.model);
    }
    if update.model_provider_set {
        println!("model_provider set to \"{}\"", spec.provider_id);
    }

    println!();
    println!("Verify:");
    println!(
        "  curl -sS {}/responses -H \"Authorization: Bearer ${}\" \\
         -H \"content-type: application/json\" \\
         -d '{{\"model\":\"{}\",\"input\":\"hi\",\"stream\":false}}'",
        base_url, spec.env_key, model
    );
    println!("  codex exec \"say hello in one word\"");
    Ok(())
}

/// Normalize a base URL: strip a trailing `/v1` or `/` so it is the server root.
fn normalize_base_url(url: &str) -> Result<String, Error> {
    let mut u = url.trim_end_matches('/').to_string();
    if u.ends_with("/v1") {
        u.truncate(u.len() - 3);
    }
    u = u.trim_end_matches('/').to_string();
    if u.is_empty() {
        return Err(Error::BadRequest("base URL must not be empty".to_string()));
    }
    Ok(u)
}

// ---------------------------------------------------------------------------
// secret input
// ---------------------------------------------------------------------------

/// Read a secret from stdin (line) or via a hidden prompt.
fn read_secret(from_stdin: bool) -> Result<String, Error> {
    if from_stdin {
        let mut buf = String::new();
        std::io::stdin()
            .read_line(&mut buf)
            .map_err(|e| Error::BadRequest(format!("failed to read from stdin: {e}")))?;
        return Ok(buf.trim_end_matches(['\n', '\r']).to_string());
    }
    // Hidden prompt (no echo).
    rpassword::prompt_password("API key: ")
        .map_err(|e| Error::BadRequest(format!("failed to read API key: {e}")))
}

// ---------------------------------------------------------------------------
// init
// ---------------------------------------------------------------------------

fn run_init(path: &Option<PathBuf>) -> Result<(), Error> {
    let existing = load_or_empty(path.as_deref())?;
    let has_existing = !existing.providers.is_empty() || !existing.models.is_empty();

    if has_existing {
        println!("An nvproxy configuration already exists.");
        println!("Re-running init will update the NVIDIA provider and add a model.");
    }

    // Provider name + base URL.
    let provider_name = prompt_line("Provider name [nvidia]: ", "nvidia")?;
    let base_url = prompt_line(
        "Base URL [https://integrate.api.nvidia.com/v1]: ",
        "https://integrate.api.nvidia.com/v1",
    )?;

    let mut cfg = existing;
    let key = provider_name.to_lowercase();
    let entry = cfg
        .providers
        .entry(key.clone())
        .or_insert_with(|| ProviderEntry::new(provider_name.clone(), base_url.clone()));
    entry.base_url = base_url;
    if entry.name.is_empty() {
        entry.name = provider_name.clone();
    }

    // API key via hidden input (never echoed).
    println!("Enter the {provider_name} API key (input is hidden):");
    let secret = read_secret(false)?;
    if !secret.trim().is_empty() {
        entry.api_key = secret.trim().to_string();
    }

    // Default model id + friendly alias.
    let model_id = prompt_line("Default model id: ", "")?;
    if !model_id.trim().is_empty() {
        let alias = prompt_line("Friendly model alias [default]: ", "default")?;
        let alias = if alias.trim().is_empty() {
            "default".to_string()
        } else {
            alias.trim().to_string()
        };
        let mut m = ModelEntry::new(key.clone(), model_id.trim());
        m.description = "Created by nvproxy init".into();
        // Anthropic-facing id so Claude Code can discover this model. Derive a
        // sensible default from the alias; the user can override later with
        // `nvproxy model set`.
        let anthropic_id = format!("nvproxy-anthropic-{alias}");
        m.anthropic_model_id = Some(anthropic_id);
        m.anthropic_display_name = Some(format!("NVProxy {alias} (NVIDIA)"));
        cfg.models.insert(alias.clone(), m);
        cfg.settings.default_model = Some(alias);
    }

    // Local proxy API key. Agents present this key to nvproxy (not the NVIDIA
    // key). If the user leaves it blank, a secure random key is generated.
    println!();
    println!("Local proxy API key (agents use this to authenticate to nvproxy).");
    println!("Press Enter to generate a secure random key.");
    let proxy_key_input = prompt_line("Proxy API key: ", "")?;
    let proxy_key = if proxy_key_input.trim().is_empty() {
        generate_proxy_key()
    } else {
        proxy_key_input.trim().to_string()
    };
    cfg.settings.proxy_api_key = Some(proxy_key);

    cfg.validate()?;
    let p = persist(&cfg, path.as_deref())?;
    println!();
    println!("Configuration saved to {}", p.display());
    println!("Summary:");
    print_config_redacted(&cfg);

    // Print the agent configuration so the user knows how to connect.
    println!();
    println!("Next steps — point your agents at nvproxy:");
    println!();
    println!("  Start the server:");
    println!("    nvproxy");
    println!();
    println!("  OpenAI-compatible agents:");
    println!("    OPENAI_BASE_URL=http://127.0.0.1:3000/v1");
    println!("    OPENAI_API_KEY=<the proxy API key above>");
    println!();
    println!("  Claude Code (Anthropic Messages):");
    println!("    ANTHROPIC_BASE_URL=http://127.0.0.1:3000");
    println!("    ANTHROPIC_AUTH_TOKEN=<the proxy API key above>");
    println!("    CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY=1");
    println!();
    println!("The proxy API key is stored in the configuration file above.");
    Ok(())
}

/// Generate a secure random proxy API key.
///
/// Uses the CSPRNG-backed UUID v4 generator, combining two UUIDs for a
/// 71-character key with a recognizable prefix. This avoids adding a
/// dependency while providing ample entropy for a local proxy credential.
fn generate_proxy_key() -> String {
    let a = uuid::Uuid::new_v4().simple();
    let b = uuid::Uuid::new_v4().simple();
    format!("nvproxy-{a}{b}")
}

/// Prompt for a line of input with a default.
fn prompt_line(prompt: &str, default: &str) -> Result<String, Error> {
    print!("{prompt}");
    std::io::stdout()
        .flush()
        .map_err(|e| Error::BadRequest(format!("stdout flush failed: {e}")))?;
    let mut buf = String::new();
    std::io::stdin()
        .read_line(&mut buf)
        .map_err(|e| Error::BadRequest(format!("failed to read input: {e}")))?;
    let trimmed = buf.trim();
    Ok(if trimmed.is_empty() {
        default.to_string()
    } else {
        trimmed.to_string()
    })
}
