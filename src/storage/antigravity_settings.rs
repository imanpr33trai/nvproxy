//! Safe management of Antigravity CLI's `settings.json`.
//!
//! Antigravity CLI (`agy`) reads its configuration from
//! `~/.gemini/antigravity-cli/settings.json`. To use a custom Gemini-compatible
//! endpoint (such as the local nvproxy gateway), the settings file must set
//! `"modelProvider": "gemini"`, and the client must be given the environment
//! variables `GEMINI_API_KEY` (the **local nvproxy proxy key**, not the NVIDIA
//! key) and `GOOGLE_GEMINI_BASE_URL` (pointing at nvproxy).
//!
//! This module only writes the documented `modelProvider` key. It does **not**
//! write credentials into the settings file (the API key is an environment
//! variable), does not modify shell profiles automatically, and preserves all
//! unrelated settings.
//!
//! # Safety guarantees (mirroring [`crate::storage::claude_settings`])
//!
//! - The existing file is read and parsed strictly; malformed JSON is **never**
//!   overwritten (the error names the path).
//! - Only the `modelProvider` key is merged; unrelated settings are preserved.
//! - A timestamped backup is created before modifying an existing file.
//! - Writes are atomic (temp file + rename) with owner-only permissions on
//!   Unix.
//!
//! # Scope
//!
//! This targets the Antigravity **CLI** (`agy`), not the Antigravity desktop
//! application. The desktop app does not support a custom Gemini endpoint URL;
//! `GOOGLE_GEMINI_BASE_URL` does not redirect it. See
//! `docs/ANTIGRAVITY_SETUP.md`.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::errors::Error;
use crate::storage::claude_settings::{backup_file, write_settings_atomic};

/// Resolve the Antigravity CLI settings file path.
///
/// Precedence:
/// 1. An explicit `override_path`.
/// 2. The platform home directory: `~/.gemini/antigravity-cli/settings.json`
///    (`%USERPROFILE%\.gemini\antigravity-cli\settings.json` on Windows).
///
/// Returns `None` only if the home directory cannot be determined.
pub fn settings_path(override_path: Option<&Path>) -> Option<PathBuf> {
    let home = dirs::home_dir();
    resolve_settings_path(override_path, home.as_deref())
}

/// Pure path resolution (no global state), for deterministic testing.
fn resolve_settings_path(override_path: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = override_path {
        return Some(p.to_path_buf());
    }
    let home = home?;
    Some(
        home.join(".gemini")
            .join("antigravity-cli")
            .join("settings.json"),
    )
}

/// The merged result of an Antigravity settings update.
#[derive(Debug, Clone, Default)]
pub struct AntigravityUpdate {
    /// Whether `modelProvider` was set or changed.
    pub model_provider_set: bool,
    /// Whether an existing file will be backed up.
    pub will_backup: bool,
    /// The custom model keys registered (or already present) under
    /// `customModelsConfig.customModels`.
    pub custom_models: Vec<String>,
}

/// A custom model to register with the Antigravity CLI.
///
/// Antigravity CLI (`agy`) only knows a fixed set of built-in Gemini model
/// names. To use an NVIDIA-backed model served through nvproxy, it must be
/// registered under `customModelsConfig.customModels`. The `key` selects the
/// model in `/model` / `--model`; the `model_name` is the **plain** upstream
/// model id that nvproxy resolves (Antigravity builds the request path from it
/// and uses `GOOGLE_GEMINI_BASE_URL` as the host — do NOT wrap it in a
/// `gemini-api://` scheme, which Antigravity v1.6.1 passes through verbatim as
/// the model id and 404s).
#[derive(Debug, Clone)]
pub struct CustomModelSpec {
    /// The selector key used by `/model` / `--model`.
    pub key: String,
    /// The plain upstream model id nvproxy resolves (e.g. `qwen/qwen4-35b-a3b`).
    pub model_name: String,
    /// A human-readable label shown in `/model`.
    pub label: String,
}

/// Merge the Antigravity gateway settings into the CLI settings file.
///
/// Sets `"modelProvider": "gemini"` (required for the custom Gemini endpoint)
/// and registers any [`CustomModelSpec`]s under `customModelsConfig.customModels`
/// so `agy` can select the NVIDIA-backed models. Credentials are NOT written
/// here — the user supplies `GEMINI_API_KEY` and `GOOGLE_GEMINI_BASE_URL` as
/// environment variables.
///
/// Existing custom models and unrelated settings are preserved; only the
/// supplied keys are added or updated.
///
/// Returns the [`AntigravityUpdate`] describing what changed and the path
/// written.
pub fn apply_gateway_settings(
    path: Option<&Path>,
    custom_models: &[CustomModelSpec],
) -> Result<(AntigravityUpdate, PathBuf), Error> {
    let file = settings_path(path).ok_or_else(|| {
        Error::BadRequest("could not determine the Antigravity settings directory".to_string())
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

    let mut update = AntigravityUpdate {
        will_backup: file.exists(),
        ..Default::default()
    };

    // Merge `modelProvider`.
    let existing = root.get("modelProvider").cloned();
    let already_correct = existing.as_ref().and_then(|v| v.as_str()) == Some("gemini");
    if !already_correct {
        root.insert(
            "modelProvider".to_string(),
            Value::String("gemini".to_string()),
        );
        update.model_provider_set = true;
    }

    // Merge `customModelsConfig.customModels`, preserving existing entries and
    // only adding/updating the supplied keys.
    if !custom_models.is_empty() {
        let mut cm_root = root
            .get("customModelsConfig")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        let mut models = cm_root
            .get("customModels")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();

        for spec in custom_models {
            let entry = serde_json::json!({
                "modelName": spec.model_name,
                "label": spec.label,
                // NVIDIA-backed text/tool models served through nvproxy do not
                // accept image/audio/video/PDF inputs; declare only what works
                // so `agy` does not offer unsupported modalities.
                "modelFeatures": {
                    "supportsImages": false,
                    "supportsVideo": false,
                    "supportsPdf": false,
                    "supportsAudio": false,
                    "supportsToolCalls": true,
                    "supportsThinking": true,
                },
            });
            models.insert(spec.key.clone(), entry);
            update.custom_models.push(spec.key.clone());
        }

        cm_root.insert("customModels".to_string(), Value::Object(models));
        root.insert("customModelsConfig".to_string(), Value::Object(cm_root));
    }

    // Backup the existing file before modifying.
    if file.exists() {
        backup_file(&file)?;
    }

    // Serialize, validate, and write atomically.
    let new_value = Value::Object(root);
    let json = serde_json::to_string_pretty(&new_value).map_err(|_| Error::Internal)?;
    serde_json::from_str::<Value>(&json)
        .map_err(|e| Error::BadRequest(format!("internal: merged JSON invalid: {e}")))?;

    write_settings_atomic(&file, json.as_bytes())?;

    Ok((update, file))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("nvproxy-antigravity-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn creates_new_settings_file() {
        let dir = temp_dir("new");
        let path = dir.join("settings.json");
        let (update, written) = apply_gateway_settings(Some(&path), &[]).unwrap();
        assert_eq!(written, path);
        assert!(update.model_provider_set);
        assert!(!update.will_backup);
        let v: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["modelProvider"], "gemini");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn preserves_unrelated_settings() {
        let dir = temp_dir("preserve");
        let path = dir.join("settings.json");
        fs::write(
            &path,
            json!({
                "agentMode": "edit",
                "toolPermission": "request-review",
                "theme": "dark"
            })
            .to_string(),
        )
        .unwrap();
        apply_gateway_settings(Some(&path), &[]).unwrap();
        let v: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["modelProvider"], "gemini");
        assert_eq!(v["agentMode"], "edit");
        assert_eq!(v["toolPermission"], "request-review");
        assert_eq!(v["theme"], "dark");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn preserves_correct_model_provider_without_churn() {
        let dir = temp_dir("already");
        let path = dir.join("settings.json");
        fs::write(&path, json!({ "modelProvider": "gemini" }).to_string()).unwrap();
        let (update, _) = apply_gateway_settings(Some(&path), &[]).unwrap();
        // Already correct: no change reported.
        assert!(!update.model_provider_set);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn malformed_json_is_not_overwritten() {
        let dir = temp_dir("malformed");
        let path = dir.join("settings.json");
        fs::write(&path, "{ not valid json ").unwrap();
        let err = apply_gateway_settings(Some(&path), &[]).unwrap_err();
        assert!(
            err.client_message().contains("malformed JSON")
                || err.client_message().contains("refusing")
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "{ not valid json ");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn backup_is_created_before_modify() {
        let dir = temp_dir("backup");
        let path = dir.join("settings.json");
        fs::write(&path, json!({ "agentMode": "edit" }).to_string()).unwrap();
        let (update, _) = apply_gateway_settings(Some(&path), &[]).unwrap();
        assert!(update.will_backup);
        let backups: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains("nvproxy-backup"))
            .collect();
        assert_eq!(backups.len(), 1);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn registers_custom_models_with_plain_model_name() {
        let dir = temp_dir("custom");
        let path = dir.join("settings.json");
        let specs = vec![CustomModelSpec {
            key: "qwen-nvproxy".to_string(),
            model_name: "qwen/qwen4-35b-a3b".to_string(),
            label: "Qwen NVProxy".to_string(),
        }];
        let (update, _) = apply_gateway_settings(Some(&path), &specs).unwrap();
        assert_eq!(update.custom_models, vec!["qwen-nvproxy".to_string()]);
        let v: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["modelProvider"], "gemini");
        // The model name must be the PLAIN upstream id, not a gemini-api:// URI.
        assert_eq!(
            v["customModelsConfig"]["customModels"]["qwen-nvproxy"]["modelName"],
            "qwen/qwen4-35b-a3b"
        );
        assert_eq!(
            v["customModelsConfig"]["customModels"]["qwen-nvproxy"]["label"],
            "Qwen NVProxy"
        );
        assert_eq!(
            v["customModelsConfig"]["customModels"]["qwen-nvproxy"]["modelFeatures"]["supportsToolCalls"],
            true
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn preserves_existing_custom_models_when_adding() {
        let dir = temp_dir("custom-preserve");
        let path = dir.join("settings.json");
        fs::write(
            &path,
            json!({
                "modelProvider": "gemini",
                "customModelsConfig": {
                    "customModels": {
                        "existing": { "modelName": "old/model", "label": "Old" }
                    }
                },
                "agentMode": "edit"
            })
            .to_string(),
        )
        .unwrap();
        let specs = vec![CustomModelSpec {
            key: "new-model".to_string(),
            model_name: "new/model".to_string(),
            label: "New".to_string(),
        }];
        apply_gateway_settings(Some(&path), &specs).unwrap();
        let v: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        // Existing custom model preserved, new one added, unrelated kept.
        assert_eq!(
            v["customModelsConfig"]["customModels"]["existing"]["modelName"],
            "old/model"
        );
        assert_eq!(
            v["customModelsConfig"]["customModels"]["new-model"]["modelName"],
            "new/model"
        );
        assert_eq!(v["agentMode"], "edit");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn path_resolution() {
        // Explicit override wins.
        let explicit = Path::new("/explicit/settings.json");
        assert_eq!(
            resolve_settings_path(Some(explicit), Some(Path::new("/home/user"))),
            Some(explicit.to_path_buf())
        );
        // Home fallback.
        assert_eq!(
            resolve_settings_path(None, Some(Path::new("/home/user"))),
            Some(Path::new("/home/user/.gemini/antigravity-cli/settings.json").to_path_buf())
        );
        // No home -> None.
        assert_eq!(resolve_settings_path(None, None), None);
    }
}
