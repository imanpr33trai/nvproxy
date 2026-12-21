//! Safe management of the OpenAI Codex CLI's `config.toml`.
//!
//! Codex CLI reads its configuration from `~/.codex/config.toml` (overridable
//! with the `CODEX_HOME` environment variable). To use the local nvproxy
//! gateway, Codex needs a model provider with `wire_api = "responses"`, a
//! `base_url` that already includes the `/v1` prefix (Codex appends only
//! `/responses`), and an `env_key` naming the environment variable holding the
//! **local nvproxy proxy key** (never the NVIDIA key).
//!
//! This module merges a single `[model_providers.nvproxy]` table plus the
//! top-level `model` / `model_provider` selection keys. It does **not** write
//! credentials into the file (the key is an environment variable referenced by
//! `env_key`), does not modify shell profiles, and preserves all unrelated
//! settings and provider definitions.
//!
//! # Safety guarantees (mirroring [`crate::storage::antigravity_settings`])
//!
//! - The existing file is read and parsed strictly; malformed TOML is **never**
//!   overwritten (the error names the path).
//! - Only the `nvproxy` provider table and the selection keys are merged;
//!   unrelated settings and other providers are preserved.
//! - A timestamped backup is created before modifying an existing file.
//! - Writes are atomic (temp file + rename) with owner-only permissions on
//!   Unix.
//!
//! # Scope
//!
//! `wire_api = "chat"` has been removed from recent Codex releases; only
//! `responses` is valid. The generated provider therefore always uses
//! `wire_api = "responses"`.

use std::fs;
use std::path::{Path, PathBuf};

use toml::{Table, Value};

use crate::errors::Error;
use crate::storage::claude_settings::{backup_file, write_settings_atomic};

/// Resolve the Codex CLI config file path.
///
/// Precedence:
/// 1. An explicit `override_path`.
/// 2. `$CODEX_HOME/config.toml` when `CODEX_HOME` is set.
/// 3. The platform home directory: `~/.codex/config.toml`.
///
/// Returns `None` only if the home directory cannot be determined.
pub fn config_path(override_path: Option<&Path>) -> Option<PathBuf> {
    let home = dirs::home_dir();
    resolve_config_path(
        override_path,
        home.as_deref(),
        std::env::var("CODEX_HOME").ok(),
    )
}

/// Pure path resolution (no global state), for deterministic testing.
fn resolve_config_path(
    override_path: Option<&Path>,
    home: Option<&Path>,
    codex_home: Option<String>,
) -> Option<PathBuf> {
    if let Some(p) = override_path {
        return Some(p.to_path_buf());
    }
    if let Some(ch) = codex_home {
        if !ch.trim().is_empty() {
            return Some(PathBuf::from(ch).join("config.toml"));
        }
    }
    let home = home?;
    Some(home.join(".codex").join("config.toml"))
}

/// The merged result of a Codex config update.
#[derive(Debug, Clone, Default)]
pub struct CodexUpdate {
    /// Whether an existing file will be backed up.
    pub will_backup: bool,
    /// Whether the `model` selection key was set or changed.
    pub model_set: bool,
    /// Whether the `model_provider` selection key was set or changed.
    pub model_provider_set: bool,
    /// Whether the `nvproxy` provider table was created or updated.
    pub provider_written: bool,
}

/// The parameters for the nvproxy provider entry.
#[derive(Debug, Clone)]
pub struct CodexProviderSpec {
    /// The provider id used in `model_provider` (default: `nvproxy`).
    pub provider_id: String,
    /// The gateway base URL including the `/v1` prefix.
    pub base_url: String,
    /// The environment variable holding the local nvproxy proxy key.
    pub env_key: String,
    /// The model slug Codex should select by default.
    pub model: String,
}

impl Default for CodexProviderSpec {
    fn default() -> Self {
        Self {
            provider_id: "nvproxy".to_string(),
            base_url: "http://127.0.0.1:3000/v1".to_string(),
            env_key: "NVPROXY_API_KEY".to_string(),
            model: String::new(),
        }
    }
}

/// Merge the nvproxy gateway configuration into the Codex config file.
///
/// Creates/updates the `[model_providers.<id>]` table with
/// `wire_api = "responses"`, the `base_url`, and `env_key`, and sets the
/// top-level `model` / `model_provider` selection keys. Credentials are NOT
/// written here. Existing providers and unrelated settings are preserved.
///
/// Returns the [`CodexUpdate`] describing what changed and the path written.
pub fn apply_gateway_settings(
    path: Option<&Path>,
    spec: &CodexProviderSpec,
) -> Result<(CodexUpdate, PathBuf), Error> {
    let file = config_path(path).ok_or_else(|| {
        Error::BadRequest("could not determine the Codex config directory".to_string())
    })?;

    // Read + parse the existing file strictly (or start empty).
    let mut root: Table = if file.exists() {
        let text = fs::read_to_string(&file)
            .map_err(|e| Error::BadRequest(format!("failed to read {}: {e}", file.display())))?;
        match text.parse::<Table>() {
            Ok(table) => table,
            Err(e) => {
                return Err(Error::BadRequest(format!(
                    "{} contains malformed TOML ({e}); refusing to overwrite it. \
                     Fix or remove the file, then re-run.",
                    file.display()
                )));
            }
        }
    } else {
        Table::new()
    };

    let mut update = CodexUpdate {
        will_backup: file.exists(),
        ..Default::default()
    };

    // Merge the provider table under [model_providers.<id>], preserving other
    // providers.
    let mut model_providers = root
        .get("model_providers")
        .and_then(|v| v.as_table())
        .cloned()
        .unwrap_or_default();

    let mut provider_table = model_providers
        .get(&spec.provider_id)
        .and_then(|v| v.as_table())
        .cloned()
        .unwrap_or_default();

    provider_table.insert("name".to_string(), Value::String("NVProxy".to_string()));
    provider_table.insert("base_url".to_string(), Value::String(spec.base_url.clone()));
    provider_table.insert(
        "wire_api".to_string(),
        Value::String("responses".to_string()),
    );
    provider_table.insert("env_key".to_string(), Value::String(spec.env_key.clone()));
    // Do not require OpenAI auth; nvproxy supplies its own credential upstream.
    provider_table.insert("requires_openai_auth".to_string(), Value::Boolean(false));

    model_providers.insert(spec.provider_id.clone(), Value::Table(provider_table));
    root.insert("model_providers".to_string(), Value::Table(model_providers));
    update.provider_written = true;

    // Merge the selection keys.
    if !spec.model.is_empty() {
        let existing_model = root.get("model").and_then(|v| v.as_str()).unwrap_or("");
        if existing_model != spec.model {
            root.insert("model".to_string(), Value::String(spec.model.clone()));
            update.model_set = true;
        }
    }
    let existing_provider = root
        .get("model_provider")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if existing_provider != spec.provider_id {
        root.insert(
            "model_provider".to_string(),
            Value::String(spec.provider_id.clone()),
        );
        update.model_provider_set = true;
    }

    // Backup the existing file before modifying.
    if file.exists() {
        backup_file(&file)?;
    }

    // Serialize, validate, and write atomically.
    let toml_str = toml::to_string_pretty(&Value::Table(root))
        .map_err(|e| Error::BadRequest(format!("internal: merged TOML invalid: {e}")))?;
    // Round-trip validate.
    toml_str
        .parse::<Table>()
        .map_err(|e| Error::BadRequest(format!("internal: merged TOML invalid: {e}")))?;

    write_settings_atomic(&file, toml_str.as_bytes())?;

    Ok((update, file))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nvproxy-codex-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn spec(model: &str) -> CodexProviderSpec {
        CodexProviderSpec {
            model: model.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn creates_new_config_file() {
        let dir = temp_dir("new");
        let path = dir.join("config.toml");
        let (update, written) = apply_gateway_settings(Some(&path), &spec("qwen/qwen4")).unwrap();
        assert_eq!(written, path);
        assert!(update.provider_written);
        assert!(update.model_set);
        assert!(update.model_provider_set);
        assert!(!update.will_backup);

        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("wire_api = \"responses\""));
        assert!(text.contains("base_url = \"http://127.0.0.1:3000/v1\""));
        assert!(text.contains("env_key = \"NVPROXY_API_KEY\""));
        assert!(text.contains("model = \"qwen/qwen4\""));
        assert!(text.contains("model_provider = \"nvproxy\""));
        // No credential is written.
        assert!(!text.contains("api_key"));
    }

    #[test]
    fn preserves_unrelated_settings_and_providers() {
        let dir = temp_dir("preserve");
        let path = dir.join("config.toml");
        fs::write(
            &path,
            "approval_policy = \"on-request\"\n\n[model_providers.openai]\nbase_url = \"https://api.openai.com/v1\"\n",
        )
        .unwrap();

        apply_gateway_settings(Some(&path), &spec("m")).unwrap();

        let text = fs::read_to_string(&path).unwrap();
        // Unrelated top-level setting preserved.
        assert!(text.contains("approval_policy = \"on-request\""));
        // Other provider preserved.
        assert!(text.contains("[model_providers.openai]"));
        assert!(text.contains("https://api.openai.com/v1"));
        // nvproxy added.
        assert!(text.contains("[model_providers.nvproxy]"));
    }

    #[test]
    fn malformed_toml_is_not_overwritten() {
        let dir = temp_dir("malformed");
        let path = dir.join("config.toml");
        fs::write(&path, "this is not = = valid toml [[[ ").unwrap();

        let err = apply_gateway_settings(Some(&path), &spec("m")).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("malformed TOML"));
        // Original content untouched.
        assert!(fs::read_to_string(&path).unwrap().contains("not = = valid"));
    }

    #[test]
    fn backup_created_before_modify() {
        let dir = temp_dir("backup");
        let path = dir.join("config.toml");
        fs::write(&path, "model = \"old\"\n").unwrap();

        let (update, _) = apply_gateway_settings(Some(&path), &spec("new")).unwrap();
        assert!(update.will_backup);

        let backups: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains("nvproxy-backup"))
            .collect();
        assert_eq!(backups.len(), 1);
    }

    #[test]
    fn repeated_configure_is_idempotent() {
        let dir = temp_dir("idempotent");
        let path = dir.join("config.toml");
        apply_gateway_settings(Some(&path), &spec("m")).unwrap();
        let (update2, _) = apply_gateway_settings(Some(&path), &spec("m")).unwrap();
        // Second run: selection keys unchanged.
        assert!(!update2.model_set);
        assert!(!update2.model_provider_set);
        assert!(update2.provider_written);
    }

    #[test]
    fn resolve_path_codex_home_override() {
        let p = resolve_config_path(
            None,
            Some(Path::new("/home/x")),
            Some("/custom/codex".into()),
        );
        assert_eq!(p, Some(PathBuf::from("/custom/codex/config.toml")));
    }

    #[test]
    fn resolve_path_explicit_wins() {
        let p = resolve_config_path(
            Some(Path::new("/explicit/config.toml")),
            Some(Path::new("/home/x")),
            Some("/custom".into()),
        );
        assert_eq!(p, Some(PathBuf::from("/explicit/config.toml")));
    }

    #[test]
    fn resolve_path_default_home() {
        let p = resolve_config_path(None, Some(Path::new("/home/x")), None);
        assert_eq!(p, Some(PathBuf::from("/home/x/.codex/config.toml")));
    }
}
