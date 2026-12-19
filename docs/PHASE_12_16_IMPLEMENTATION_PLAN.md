# Phase 12–16 Implementation Plan

Cross-Platform Releases, Persistent JSON Configuration & CLI Management.

This plan was written **before** making changes, after inspecting the actual
local repository. It records the steps, dependencies, and ordering.

## 0. Repository inspection findings

| Item | Finding |
|---|---|
| Local branch | `master` |
| Local commits | **none** (working tree only) |
| Local remote | **none configured** |
| GitHub remote | `imanpr33trai/nvproxy` exists but is **empty** (default branch `Singh`, 0 branches, size 0) |
| Source of truth | the local working tree (5,240 LOC across `src/` + `tests/`) |
| Existing tests | 116 (per prior report; re-verified during implementation) |
| Existing workflows | none (`.github/` absent) |
| CLI | `clap` derive; flags `--config`, `--print-config`; binary `nvproxy` |
| Config | TOML + env overrides; single hardcoded `NvidiaConfig`; `ModelsConfig.aliases` |
| Model resolution | `providers::nvidia::request::resolve_model(config, model)` |
| Provider client | `providers::nvidia::client::NvidiaClient` (base_url + api_key from `Config`) |

**Conclusion**: the prior-phase implementation is present locally and matches the
reported figures. There is no remote to push to and no default branch to detect
beyond the GitHub-reported `Singh`. We will not initialize a second project, will
not overwrite the existing config architecture, and will not fabricate features.

Because there is no git remote and no authorization to push, **Phases 12–13 are
delivered as workflow files + local validation**, and publication is documented
but not executed (see "Release publication" below).

## 1. Dependency decisions

| Crate | Version | Purpose | MSRV |
|---|---|---|---|
| `dirs` | 6 | platform config dir (`config_dir`) | compatible |
| `rpassword` | 7 | hidden API-key input in `init`/`set-key` | 1.85 |
| `tempfile` | 3 | atomic temp-file writes (dev + prod) | compatible |

`dirs` is preferred over `directories` (smaller, focused). Atomic writes use a
hand-rolled temp-file + rename (std only) in production code; `tempfile` is used
in tests. No database, no keyring, no broker, no GUI.

## 2. Architecture additions

```
src/
├── cli.rs                  # NEW: clap command tree (config/provider/model/init)
├── storage/
│   ├── mod.rs              # NEW: module root + re-exports
│   ├── json_config.rs      # NEW: versioned JSON schema (serialize/deserialize/validate)
│   ├── store.rs            # NEW: atomic load/save, permissions, paths
│   └── paths.rs            # NEW: platform config-dir resolution
├── config/
│   └── merge.rs            # NEW: merge JSON provider/model config into Config
└── (existing modules unchanged except integration points)
```

### Precedence (deterministic, documented)

1. Explicit environment override (`NVIDIA_API_KEY`, `NVIDIA_BASE_URL`, …).
2. Persistent JSON configuration (`~/.config/nvproxy/config.json`).
3. TOML defaults.
4. Built-in safe defaults.

An **empty** environment variable never erases a stored secret: env overrides
only apply when the variable is present and non-empty (already the case for
secrets in `resolve_secrets`; we preserve that).

### Runtime integration model

- JSON is the persistent source of truth for **providers** (base_url + api_key)
  and the **model registry** (alias → provider + model_id + params).
- At startup, `config::load` reads TOML + env, then `storage::store::load` reads
  JSON, then `config::merge::apply_json` folds JSON providers/models into the
  `Config` (alias map, default model, nvidia base_url/api_key).
- The existing `resolve_model`, `NvidiaClient`, streaming, auth, retry, metrics,
  and concurrency paths are **unchanged**; they consume the merged `Config`.
- Changes on disk require a restart (documented MVP behavior; no file watcher).

### Schema versioning

- `schema_version: 1`.
- Unsupported **newer** version → clear compatibility error, original file
  preserved (never overwritten).
- Unknown fields → ignored on read (forward-compatible), preserved where we
  rewrite the file only for fields we manage.

## 3. Phase ordering and dependencies

| Phase | Depends on | Deliverable |
|---|---|---|
| 12 CI | — | `.github/workflows/ci.yml` |
| 13 Release | 12 | `.github/workflows/release.yml`, `docs/RELEASES.md` |
| 14 JSON config | — | `src/storage/*`, `config/config.example.json`, `.gitignore` |
| 15 CLI | 14 | `src/cli.rs`, `docs/CLI_REFERENCE.md` |
| 16 Runtime | 14, 15 | `src/config/merge.rs`, integration in `main.rs`/`config` |

Phases 14 and 16 are the substantive code work; 12/13 are CI YAML; 15 is the CLI
surface over 14.

## 4. Security constraints honored

- Real `config.json` never committed; `.gitignore` adds local config paths but
  keeps `config/config.example.json`.
- Unix config file mode `0600` (owner read/write); documented as plaintext MVP,
  **not** encryption.
- API keys collected via hidden input (`rpassword`); never echoed, never logged,
  never in CLI output, never in HTTP responses.
- Secrets never placed in process argv (read from stdin/hidden prompt instead).
- Release artifacts contain only binary + README + LICENSE + SHA256SUMS.

## 5. Release publication status

No git remote is configured and no push authorization exists in this
environment. Therefore:

- Workflows are written and YAML-validated locally.
- The release pipeline is exercised as far as possible locally (version/tag
  matching logic, checksum generation, artifact assembly are unit-tested).
- **Actual publication to GitHub Releases is NOT performed** and is clearly
  marked as pending in the final report. We do not claim a release was published.

## 6. Verification plan

```bash
cargo fmt --check
cargo check --all-targets --all-features
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
cargo build --release
./target/release/nvproxy --help
./target/release/nvproxy --version
./target/release/nvproxy config path
./target/release/nvproxy config validate
```

Plus: YAML syntax validation of workflows, JSON persistence restart tests, and
cross-platform path-resolution tests (Linux executed; Windows validated by
compilation + CI, smoke-tested where a Windows runner is available).