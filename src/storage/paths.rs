//! Platform-specific configuration directory resolution.
//!
//! Uses the `dirs` crate so we never hardcode home-directory locations:
//! - Linux/macOS: `$XDG_CONFIG_HOME/nvproxy` or `~/.config/nvproxy`.
//! - Windows: `%APPDATA%\nvproxy`.
//!
//! The persistent configuration file is `config.json` inside that directory.

use std::path::{Path, PathBuf};

/// Name of the configuration directory under the platform config root.
pub const CONFIG_DIR_NAME: &str = "nvproxy";

/// Name of the persistent configuration file inside the config directory.
pub const CONFIG_FILE_NAME: &str = "config.json";

/// Resolve the platform configuration directory for nvproxy.
///
/// Returns `None` if the platform config directory cannot be determined.
pub fn config_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join(CONFIG_DIR_NAME))
}

/// Resolve the full path to the persistent configuration file.
///
/// Returns `None` if the platform config directory cannot be determined.
pub fn config_file() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join(CONFIG_FILE_NAME))
}

/// Resolve the configuration file path, allowing an explicit override.
///
/// If `override_path` is `Some`, it is used as-is (its parent directory is
/// used for atomic writes). Otherwise the platform default is used.
pub fn config_file_or(override_path: Option<&Path>) -> Option<PathBuf> {
    match override_path {
        Some(p) => Some(p.to_path_buf()),
        None => config_file(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_dir_is_under_platform_config() {
        // On any platform with a config dir, the result must end with nvproxy.
        if let Some(dir) = config_dir() {
            assert!(dir.ends_with(CONFIG_DIR_NAME));
            // The parent must be the platform config root (non-empty).
            assert!(dir.parent().is_some());
        }
    }

    #[test]
    fn config_file_ends_with_json() {
        if let Some(file) = config_file() {
            assert_eq!(file.file_name().unwrap(), CONFIG_FILE_NAME);
            assert_eq!(file.extension().unwrap(), "json");
        }
    }

    #[test]
    fn override_path_is_used_verbatim() {
        let p = Path::new("/tmp/custom/config.json");
        assert_eq!(config_file_or(Some(p)).unwrap(), p);
    }

    #[test]
    fn override_none_falls_back_to_default() {
        // Both should agree when no override is given.
        assert_eq!(config_file_or(None), config_file());
    }
}
