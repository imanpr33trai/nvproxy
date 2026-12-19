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
pub fn run_with_command(command: Command, cli: &Cli) -> i32 {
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
        Command::Model(a) => match run_model(a, &cli.json_config) {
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

fn run_model(args: ModelArgs, path: &Option<PathBuf>) -> Result<(), Error> {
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
