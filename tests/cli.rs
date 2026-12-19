//! Integration tests for the CLI, invoking the real built binary.
//!
//! Uses `CARGO_BIN_EXE_nvproxy` so the tests exercise the actual command-line
//! surface (argument parsing, output, exit codes) rather than internal helpers.

use std::process::Command;

/// Path to the built nvproxy binary.
fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_nvproxy")
}

/// Run the binary with the given args and a temp JSON config path.
/// Returns (stdout, stderr, exit code).
fn run_with_json(args: &[&str], json_path: &str) -> (String, String, i32) {
    let mut cmd = Command::new(bin());
    cmd.arg("--json-config").arg(json_path);
    cmd.args(args);
    let out = cmd.output().expect("failed to run binary");
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
        out.status.code().unwrap_or(-1),
    )
}

fn temp_json_path(dir: &tempfile::TempDir) -> String {
    dir.path().join("config.json").to_string_lossy().to_string()
}

#[test]
fn version_flag() {
    let out = Command::new(bin()).arg("--version").output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("nvproxy"));
}

#[test]
fn help_flag() {
    let out = Command::new(bin()).arg("--help").output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("init"));
    assert!(stdout.contains("provider"));
    assert!(stdout.contains("model"));
    assert!(stdout.contains("config"));
}

#[test]
fn config_path_prints_location() {
    let dir = tempfile::tempdir().unwrap();
    let jp = temp_json_path(&dir);
    let (stdout, _stderr, code) = run_with_json(&["config", "path"], &jp);
    assert_eq!(code, 0);
    assert_eq!(stdout.trim(), jp);
}

#[test]
fn provider_add_then_list() {
    let dir = tempfile::tempdir().unwrap();
    let jp = temp_json_path(&dir);

    let (_o, e, code) = run_with_json(
        &[
            "provider",
            "add",
            "nvidia",
            "https://integrate.api.nvidia.com/v1",
        ],
        &jp,
    );
    assert_eq!(code, 0, "stderr: {e}");

    let (stdout, _e, code) = run_with_json(&["provider", "list"], &jp);
    assert_eq!(code, 0);
    assert!(stdout.contains("nvidia"));
    assert!(stdout.contains("https://integrate.api.nvidia.com/v1"));
    // Key must be reported as unset, never the value.
    assert!(stdout.contains("(unset)"));
}

#[test]
fn duplicate_provider_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let jp = temp_json_path(&dir);
    run_with_json(&["provider", "add", "nvidia", "https://x/v1"], &jp);
    let (_o, stderr, code) = run_with_json(&["provider", "add", "nvidia", "https://y/v1"], &jp);
    assert_ne!(code, 0);
    assert!(stderr.contains("already exists"));
}

#[test]
fn model_add_requires_provider() {
    let dir = tempfile::tempdir().unwrap();
    let jp = temp_json_path(&dir);
    // No provider added; model add must fail.
    let (_o, stderr, code) = run_with_json(
        &[
            "model",
            "add",
            "coding",
            "--provider",
            "nvidia",
            "--model-id",
            "m",
        ],
        &jp,
    );
    assert_ne!(code, 0);
    assert!(stderr.contains("unknown provider"));
}

#[test]
fn model_add_list_default_remove() {
    let dir = tempfile::tempdir().unwrap();
    let jp = temp_json_path(&dir);
    run_with_json(&["provider", "add", "nvidia", "https://x/v1"], &jp);

    let (_o, e, code) = run_with_json(
        &[
            "model",
            "add",
            "coding",
            "--provider",
            "nvidia",
            "--model-id",
            "m1",
        ],
        &jp,
    );
    assert_eq!(code, 0, "stderr: {e}");

    let (stdout, _e, code) = run_with_json(&["model", "list"], &jp);
    assert_eq!(code, 0);
    assert!(stdout.contains("coding"));
    assert!(stdout.contains("m1"));

    // Set default.
    let (_o, e, code) = run_with_json(&["model", "default", "coding"], &jp);
    assert_eq!(code, 0, "stderr: {e}");

    // Remove.
    let (_o, e, code) = run_with_json(&["model", "remove", "coding"], &jp);
    assert_eq!(code, 0, "stderr: {e}");

    let (stdout, _e, _code) = run_with_json(&["model", "list"], &jp);
    assert!(!stdout.contains("coding"));
}

#[test]
fn model_update_preserves_key() {
    let dir = tempfile::tempdir().unwrap();
    let jp = temp_json_path(&dir);
    run_with_json(&["provider", "add", "nvidia", "https://x/v1"], &jp);
    // Set a key via stdin.
    let mut cmd = Command::new(bin());
    cmd.arg("--json-config")
        .arg(&jp)
        .args(["provider", "set-key", "nvidia", "--key-stdin"]);
    use std::io::Write;
    let mut child = cmd
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"secret-key-123")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());

    // Update a model; the key must survive.
    run_with_json(
        &[
            "model",
            "add",
            "coding",
            "--provider",
            "nvidia",
            "--model-id",
            "m1",
        ],
        &jp,
    );
    let (_o, e, code) = run_with_json(&["model", "set", "coding", "--model-id", "m2"], &jp);
    assert_eq!(code, 0, "stderr: {e}");

    // The provider key must still be set.
    let (stdout, _e, _code) = run_with_json(&["provider", "list"], &jp);
    assert!(stdout.contains("(set)"));
}

#[test]
fn provider_remove_refuses_when_models_depend() {
    let dir = tempfile::tempdir().unwrap();
    let jp = temp_json_path(&dir);
    run_with_json(&["provider", "add", "nvidia", "https://x/v1"], &jp);
    run_with_json(
        &[
            "model",
            "add",
            "coding",
            "--provider",
            "nvidia",
            "--model-id",
            "m1",
        ],
        &jp,
    );
    let (_o, stderr, code) = run_with_json(&["provider", "remove", "nvidia"], &jp);
    assert_ne!(code, 0);
    assert!(stderr.contains("referenced by models"));
}

#[test]
fn config_show_redacts_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let jp = temp_json_path(&dir);
    run_with_json(&["provider", "add", "nvidia", "https://x/v1"], &jp);
    let mut cmd = Command::new(bin());
    cmd.arg("--json-config")
        .arg(&jp)
        .args(["provider", "set-key", "nvidia", "--key-stdin"]);
    use std::io::Write;
    let mut child = cmd
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"super-secret-value")
        .unwrap();
    child.wait_with_output().unwrap();

    let (stdout, _e, code) = run_with_json(&["config", "show"], &jp);
    assert_eq!(code, 0);
    assert!(!stdout.contains("super-secret-value"));
    assert!(stdout.contains("(set)"));
}

#[test]
fn config_validate_on_valid_config() {
    let dir = tempfile::tempdir().unwrap();
    let jp = temp_json_path(&dir);
    run_with_json(&["provider", "add", "nvidia", "https://x/v1"], &jp);
    let (stdout, _e, code) = run_with_json(&["config", "validate"], &jp);
    assert_eq!(code, 0);
    assert!(stdout.contains("valid"));
}

#[test]
fn invalid_command_exits_nonzero() {
    let dir = tempfile::tempdir().unwrap();
    let jp = temp_json_path(&dir);
    // Unknown subcommand under provider.
    let (_o, _e, code) = run_with_json(&["provider", "nonexistent"], &jp);
    assert_ne!(code, 0);
}

#[test]
fn config_set_proxy_key_persists() {
    let dir = tempfile::tempdir().unwrap();
    let jp = temp_json_path(&dir);
    // Set a proxy key via stdin.
    let mut cmd = Command::new(bin());
    cmd.arg("--json-config")
        .arg(&jp)
        .args(["config", "set-proxy-key", "--key-stdin"]);
    use std::io::Write;
    let mut child = cmd
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"my-proxy-key-123")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());

    // The key must be persisted in the JSON config.
    let contents = std::fs::read_to_string(&jp).unwrap();
    assert!(contents.contains("my-proxy-key-123"));
    assert!(contents.contains("proxy_api_key"));
}

#[test]
fn config_set_proxy_key_rejects_empty() {
    let dir = tempfile::tempdir().unwrap();
    let jp = temp_json_path(&dir);
    let mut cmd = Command::new(bin());
    cmd.arg("--json-config")
        .arg(&jp)
        .args(["config", "set-proxy-key", "--key-stdin"]);
    use std::io::Write;
    let mut child = cmd
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"   ").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());
}

#[test]
fn model_add_with_anthropic_id() {
    let dir = tempfile::tempdir().unwrap();
    let jp = temp_json_path(&dir);
    run_with_json(&["provider", "add", "nvidia", "https://x/v1"], &jp);

    let (_o, e, code) = run_with_json(
        &[
            "model",
            "add",
            "coding",
            "--provider",
            "nvidia",
            "--model-id",
            "m1",
            "--anthropic-model-id",
            "nvproxy-anthropic-coding",
            "--anthropic-display-name",
            "NVProxy Coding (NVIDIA)",
        ],
        &jp,
    );
    assert_eq!(code, 0, "stderr: {e}");

    // The anthropic id must be persisted.
    let contents = std::fs::read_to_string(&jp).unwrap();
    assert!(contents.contains("nvproxy-anthropic-coding"));
    assert!(contents.contains("NVProxy Coding (NVIDIA)"));
}

#[test]
fn model_add_duplicate_anthropic_id_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let jp = temp_json_path(&dir);
    run_with_json(&["provider", "add", "nvidia", "https://x/v1"], &jp);
    run_with_json(
        &[
            "model",
            "add",
            "coding",
            "--provider",
            "nvidia",
            "--model-id",
            "m1",
            "--anthropic-model-id",
            "nvproxy-anthropic-coding",
        ],
        &jp,
    );
    // A second model with the same anthropic id must be rejected.
    let (_o, stderr, code) = run_with_json(
        &[
            "model",
            "add",
            "fast",
            "--provider",
            "nvidia",
            "--model-id",
            "m2",
            "--anthropic-model-id",
            "nvproxy-anthropic-coding",
        ],
        &jp,
    );
    assert_ne!(code, 0);
    assert!(stderr.contains("duplicate anthropic_model_id"));
}

#[test]
fn disable_then_enable_model() {
    let dir = tempfile::tempdir().unwrap();
    let jp = temp_json_path(&dir);
    run_with_json(&["provider", "add", "nvidia", "https://x/v1"], &jp);
    run_with_json(
        &[
            "model",
            "add",
            "coding",
            "--provider",
            "nvidia",
            "--model-id",
            "m1",
        ],
        &jp,
    );

    let (_o, e, code) = run_with_json(&["model", "disable", "coding"], &jp);
    assert_eq!(code, 0, "stderr: {e}");

    // Defaulting a disabled model must fail.
    let (_o, stderr, code) = run_with_json(&["model", "default", "coding"], &jp);
    assert_ne!(code, 0);
    assert!(stderr.contains("disabled"));

    let (_o, e, code) = run_with_json(&["model", "enable", "coding"], &jp);
    assert_eq!(code, 0, "stderr: {e}");
}
