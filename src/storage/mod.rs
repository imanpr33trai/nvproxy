//! Persistent JSON configuration storage.
//!
//! This module is the persistent source of truth for provider credentials and
//! the model registry. It is deliberately small: versioned JSON, atomic
//! file writes, and platform-specific paths. Credential storage is isolated
//! behind [`store`] so an OS keyring backend can be added later.

pub mod antigravity_settings;
pub mod claude_settings;
pub mod codex_settings;
pub mod json_config;
pub mod paths;
pub mod store;

pub use json_config::{CURRENT_SCHEMA_VERSION, JsonConfig, ModelEntry, ProviderEntry, Settings};
pub use store::{load, load_from, save, save_to};
