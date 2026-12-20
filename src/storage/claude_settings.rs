//! Safe management of Claude Code's `settings.json`.
//!
//! Claude Code reads its configuration from a JSON settings file. nvproxy can
//! point Claude Code at the local gateway by merging a small set of keys
//! (`env.ANTHROPIC_BASE_URL`, `env.CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY`,
//! optionally `env.ANTHROPIC_AUTH_TOKEN`, and `modelOverrides`) into the user's
//! existing settings.
//!
//! # Safety guarantees
//!
//! - The existing file is read and parsed strictly; malformed JSON is **never**
//!   overwritten (the error names the path).
//! - Only the intended `env` and `modelOverrides` entries are merged; unrelated
//!   settings, environment variables, and model overrides are preserved.
//! - A timestamped backup is created before modifying an existing file.
//! - Writes are atomic (temp file + rename) with owner-only permissions on
//!   Unix, mirroring [`crate::storage::store`].
//! - Secrets are never logged. The caller decides whether to write the auth
//!   token and must obtain explicit user approval first.
//!
//! This module does not invent any Claude Code setting; it only writes the
//! documented `env` / `modelOverrides` mechanism.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

use crate::errors::Error;

/// Resolve the Claude Code settings file path.
///
/// Precedence:
/// 1. An explicit `override_path`.
/// 2. `$CLAUDE_CONFIG_DIR/settings.json` when `CLAUDE_CONFIG_DIR` is set.
/// 3. The platform home directory: `~/.claude/settings.json`
///    (`%USERPROFILE%\.claude\settings.json` on Windows).
///
/// Returns `None` only if the home directory cannot be determined.
pub fn settings_path(override_path: Option<&Path>) -> Option<PathBuf> {
    let config_dir_env = std::env::var("CLAUDE_CONFIG_DIR").ok();
    let home = dirs::home_dir();
    resolve_settings_path(override_path, config_dir_env.as_deref(), home.as_deref())
}

/// Pure path resolution (no global state), for deterministic testing.
///
/// Precedence: explicit override, then `CLAUDE_CONFIG_DIR`, then `~/.claude`.
fn resolve_settings_path(
    override_path: Option<&Path>,
    config_dir_env: Option<&str>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(p) = override_path {
        return Some(p.to_path_buf());
    }
    if let Some(dir) = config_dir_env {
        if !dir.trim().is_empty() {
            return Some(Path::new(dir).join("settings.json"));
        }
    }
    let home = home?;
    Some(home.join(".claude").join("settings.json"))
}

/// The merged result of a settings update, for display/confirmation.
#[derive(Debug, Clone, Default)]
pub struct SettingsUpdate {
    /// `env` keys that will be set or changed (value redacted if a secret).
    pub env_changes: Vec<(String, String)>,
    /// `modelOverrides` entries that will be set or changed.
    pub model_overrides: Vec<(String, String)>,
    /// Whether an existing file will be backed up.
    pub will_backup: bool,
}

/// Merge nvproxy gateway settings into Claude Code's settings file.
///
/// # Arguments
/// - `base_url`: the gateway base URL (server root, no `/v1`).
/// - `model_overrides`: map of Claude model id -> nvproxy alias.
/// - `auth_token`: optional local proxy API key. When `Some`, it is written to
///   `env.ANTHROPIC_AUTH_TOKEN`. The caller is responsible for explicit user
///   approval; this function never logs the value.
/// - `path`: optional explicit settings path (else resolved as above).
///
/// Returns the [`SettingsUpdate`] describing what changed and the path written.
pub fn apply_gateway_settings(
    base_url: &str,
    model_overrides: &[(String, String)],
    auth_token: Option<&str>,
    path: Option<&Path>,
) -> Result<(SettingsUpdate, PathBuf), Error> {
    let file = settings_path(path).ok_or_else(|| {
        Error::BadRequest("could not determine the Claude settings directory".to_string())
    })?;

    // Read + parse the existing file strictly (or start empty).
    let mut root: Map<String, Value> = if file.exists() {
        let text = fs::read_to_string(&file)
            .map_err(|e| Error::BadRequest(format!("failed to read {}: {e}", file.display())))?;
        match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(map)) => map,
            Ok(_) => {
                return Err(Error::BadRequest(format!(
                    "{} does not contain a JSON object; refusing to modify it",
                    file.display()
                )));
            }
            Err(e) => {
                return Err(Error::BadRequest(format!(
                    "{} contains malformed JSON ({e}); refusing to overwrite it. \
                     Fix or remove the file, then re-run.",
                    file.display()
                )));
            }
        }
    } else {
        Map::new()
    };

    let mut update = SettingsUpdate {
        will_backup: file.exists(),
        ..Default::default()
    };

    // Merge `env`.
    let env = root
        .entry("env".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let env_map = env
        .as_object_mut()
        .ok_or_else(|| Error::BadRequest("`env` in settings is not an object".to_string()))?;

    set_env(
        env_map,
        "ANTHROPIC_BASE_URL",
        base_url,
        &mut update.env_changes,
    );
    set_env(
        env_map,
        "CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY",
        "1",
        &mut update.env_changes,
    );
    if let Some(token) = auth_token {
        // Redact the secret in the displayed change summary.
        update
            .env_changes
            .push(("ANTHROPIC_AUTH_TOKEN".to_string(), "(redacted)".to_string()));
        env_map.insert(
            "ANTHROPIC_AUTH_TOKEN".to_string(),
            Value::String(token.to_string()),
        );
    }

    // Merge `modelOverrides`.
    if !model_overrides.is_empty() {
        let overrides = root
            .entry("modelOverrides".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        let overrides_map = overrides.as_object_mut().ok_or_else(|| {
            Error::BadRequest("`modelOverrides` in settings is not an object".to_string())
        })?;
        for (claude_id, alias) in model_overrides {
            overrides_map.insert(claude_id.clone(), Value::String(alias.clone()));
            update
                .model_overrides
                .push((claude_id.clone(), alias.clone()));
        }
    }

    // Backup the existing file before modifying.
    if file.exists() {
        backup_file(&file)?;
    }

    // Serialize, validate, and write atomically.
    let new_value = Value::Object(root);
    let json = serde_json::to_string_pretty(&new_value).map_err(|_| Error::Internal)?;
    // Validate the final document parses before replacing the original.
    serde_json::from_str::<Value>(&json)
        .map_err(|e| Error::BadRequest(format!("internal: merged JSON invalid: {e}")))?;

    write_settings_atomic(&file, json.as_bytes())?;

    Ok((update, file))
}

/// Set an `env` entry, recording the change (redacting secrets is the caller's
/// job for non-secret keys; here all values are non-sensitive except the token,
/// which is handled separately).
fn set_env(
    env_map: &mut Map<String, Value>,
    key: &str,
    value: &str,
    changes: &mut Vec<(String, String)>,
) {
    let existing = env_map.get(key).cloned();
    let new_val = Value::String(value.to_string());
    if existing.as_ref() != Some(&new_val) {
        changes.push((key.to_string(), value.to_string()));
    }
    env_map.insert(key.to_string(), new_val);
}

/// Create a timestamped backup of `file` next to it. Best-effort: a failure to
/// back up is reported but the caller may still proceed (the original is only
/// replaced atomically after this point).
pub(crate) fn backup_file(file: &Path) -> Result<PathBuf, Error> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "settings.json".to_string());
    let backup = file.with_file_name(format!("{name}.nvproxy-backup-{stamp}"));
    fs::copy(file, &backup).map_err(|e| {
        Error::BadRequest(format!(
            "failed to create backup {} before modifying settings: {e}",
            backup.display()
        ))
    })?;
    Ok(backup)
}

/// Write `bytes` to a temp file beside `target`, then rename atomically with
/// owner-only permissions on Unix. Cleans up the temp file on failure.
pub(crate) fn write_settings_atomic(target: &Path, bytes: &[u8]) -> Result<(), Error> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            Error::BadRequest(format!(
                "failed to create settings directory {}: {e}",
                parent.display()
            ))
        })?;
    }

    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "settings.json".to_string());
    let pid = std::process::id();
    let tmp = target.with_file_name(format!(".{name}.{pid}.tmp"));

    let result = (|| -> Result<(), Error> {
        let mut f = fs::File::create(&tmp)
            .map_err(|e| Error::BadRequest(format!("failed to create temp file: {e}")))?;
        f.write_all(bytes)
            .map_err(|e| Error::BadRequest(format!("failed to write temp file: {e}")))?;
        f.flush()
            .map_err(|e| Error::BadRequest(format!("failed to flush temp file: {e}")))?;
        let _ = f.sync_all();
        drop(f);

        set_owner_only(&tmp)?;

        fs::rename(&tmp, target)
            .map_err(|e| Error::BadRequest(format!("failed to replace settings file: {e}")))?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Restrict a file to owner read/write on Unix. No-op elsewhere.
#[cfg(unix)]
fn set_owner_only(path: &Path) -> Result<(), Error> {
    use std::os::unix::fs::PermissionsExt;
    let perms = fs::Permissions::from_mode(0o600);
    fs::set_permissions(path, perms)
        .map_err(|e| Error::BadRequest(format!("failed to set file permissions: {e}")))
}

#[cfg(not(unix))]
fn set_owner_only(_path: &Path) -> Result<(), Error> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nvproxy-claude-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn creates_new_settings_file() {
        let dir = temp_dir("new");
        let path = dir.join("settings.json");
        let (update, written) = apply_gateway_settings(
            "http://127.0.0.1:3000",
            &[("claude-sonnet-5-5".into(), "nvproxy-claude-sonnet".into())],
            None,
            Some(&path),
        )
        .unwrap();
        assert_eq!(written, path);
        assert!(!update.will_backup);
        let v: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["env"]["ANTHROPIC_BASE_URL"], "http://127.0.0.1:3000");
        assert_eq!(v["env"]["CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY"], "1");
        assert_eq!(
            v["modelOverrides"]["claude-sonnet-5-5"],
            "nvproxy-claude-sonnet"
        );
        assert!(v["env"].get("ANTHROPIC_AUTH_TOKEN").is_none());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn preserves_unrelated_settings_and_env() {
        let dir = temp_dir("preserve");
        let path = dir.join("settings.json");
        fs::write(
            &path,
            json!({
                "theme": "dark",
                "env": { "MY_OTHER_VAR": "keep-me" },
                "modelOverrides": { "claude-opus-4": "some-other-alias" }
            })
            .to_string(),
        )
        .unwrap();

        apply_gateway_settings(
            "http://127.0.0.1:3000",
            &[("claude-sonnet-5-5".into(), "nvproxy-claude-sonnet".into())],
            None,
            Some(&path),
        )
        .unwrap();

        let v: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        // Unrelated top-level key preserved.
        assert_eq!(v["theme"], "dark");
        // Existing env var preserved; new ones added.
        assert_eq!(v["env"]["MY_OTHER_VAR"], "keep-me");
        assert_eq!(v["env"]["ANTHROPIC_BASE_URL"], "http://127.0.0.1:3000");
        // Existing model override preserved; new one added.
        assert_eq!(v["modelOverrides"]["claude-opus-4"], "some-other-alias");
        assert_eq!(
            v["modelOverrides"]["claude-sonnet-5-5"],
            "nvproxy-claude-sonnet"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn malformed_json_is_not_overwritten() {
        let dir = temp_dir("malformed");
        let path = dir.join("settings.json");
        fs::write(&path, "{ this is not valid json ").unwrap();
        let err =
            apply_gateway_settings("http://127.0.0.1:3000", &[], None, Some(&path)).unwrap_err();
        let msg = err.client_message();
        assert!(msg.contains("malformed JSON") || msg.contains("refusing"));
        // The original file is untouched.
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "{ this is not valid json "
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn backup_is_created_before_modify() {
        let dir = temp_dir("backup");
        let path = dir.join("settings.json");
        fs::write(&path, json!({"theme":"dark"}).to_string()).unwrap();
        let (update, _) =
            apply_gateway_settings("http://127.0.0.1:3000", &[], None, Some(&path)).unwrap();
        assert!(update.will_backup);
        // A backup file exists next to the settings.
        let backups: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains("nvproxy-backup"))
            .collect();
        assert_eq!(backups.len(), 1);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn auth_token_written_but_not_in_update_summary() {
        let dir = temp_dir("token");
        let path = dir.join("settings.json");
        let (update, _) = apply_gateway_settings(
            "http://127.0.0.1:3000",
            &[],
            Some("secret-proxy-key"),
            Some(&path),
        )
        .unwrap();
        // The summary redacts the token.
        let token_entry = update
            .env_changes
            .iter()
            .find(|(k, _)| k == "ANTHROPIC_AUTH_TOKEN")
            .unwrap();
        assert_eq!(token_entry.1, "(redacted)");
        // The actual file contains the token.
        let v: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["env"]["ANTHROPIC_AUTH_TOKEN"], "secret-proxy-key");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn claude_config_dir_is_honored() {
        // Pure resolution: CLAUDE_CONFIG_DIR wins over home.
        let dir = Path::new("/tmp/some-claude-config");
        let home = Path::new("/home/user");
        let resolved =
            resolve_settings_path(None, Some("/tmp/some-claude-config"), Some(home)).unwrap();
        assert_eq!(resolved, dir.join("settings.json"));

        // Empty CLAUDE_CONFIG_DIR falls back to home.
        let resolved = resolve_settings_path(None, Some("  "), Some(home)).unwrap();
        assert_eq!(resolved, home.join(".claude").join("settings.json"));

        // No env dir, no home -> None.
        assert!(resolve_settings_path(None, None, None).is_none());

        // Explicit override wins over everything.
        let explicit = Path::new("/explicit/settings.json");
        let resolved = resolve_settings_path(Some(explicit), Some("/tmp/x"), Some(home)).unwrap();
        assert_eq!(resolved, explicit);
    }
}
