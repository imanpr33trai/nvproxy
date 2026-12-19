# Releases

This document describes how `nvproxy` releases are built, versioned, verified,
and published.

## Supported platforms

| Platform | Target | Artifact | Status |
|---|---|---|---|
| Linux x86_64 | `x86_64-unknown-linux-gnu` | `nvproxy-linux-x86_64` | **Primary** — built and tested in CI |
| Windows x86_64 | `x86_64-pc-windows-msvc` | `nvproxy-windows-x86_64.exe` | **Primary** — built and tested in CI |
| Linux ARM64 | `aarch64-unknown-linux-gnu` | `nvproxy-linux-aarch64` | Cross-compiled; verified locally (see below) |
| Windows ARM64 | `aarch64-pc-windows-msvc` | `nvproxy-windows-aarch64.exe` | Cross-compiled in CI; best-effort |

The x86_64 Linux and Windows targets are the primary, fully supported releases.
ARM64 targets are built on a best-effort basis; see "ARM64 status" below.

## How to create a release

Releases are triggered by pushing a version tag that matches the Cargo package
version:

```bash
# 1. Bump the version in Cargo.toml (the canonical source).
# 2. Commit the change.
# 3. Tag it with a leading "v".
git tag v0.1.0
git push origin v0.1.0
```

The `release.yml` workflow then:

1. Resolves the version from `cargo metadata` (Cargo.toml is canonical).
2. **Rejects** the build if the tag (minus the leading `v`) does not match the
   Cargo package version.
3. Builds Linux and Windows binaries (x86_64 primary; ARM64 best-effort).
4. Runs the test suite on the build runners.
5. Generates `SHA256SUMS.txt`.
6. Creates a GitHub Release and attaches all binaries + checksums.

A **partially successful build never publishes**: the publish job depends on all
build jobs succeeding.

## Manual dispatch (build without publishing)

You can run the release workflow manually from the Actions tab to build
artifacts **without** publishing a public release. The `publish` input defaults
to `false`, so artifacts are built and stored but no GitHub Release is created.
Set `publish: true` to publish.

## Versioning rules

- `Cargo.toml` `version` is the single source of truth.
- Release tags MUST be `v<version>` and MUST match `Cargo.toml` exactly.
- A tag like `v0.1.0` with `Cargo.toml version = "0.1.0"` is required.
- Mismatched tags fail the build before anything is published.
- Pre-release tags (containing `-`, e.g. `v0.2.0-rc1`) are marked as prereleases.

## Downloading and verifying a release

1. Download the binary for your platform from the GitHub Release page.
2. Download `SHA256SUMS.txt`.
3. Verify the checksum:

**Linux:**

```bash
sha256sum -c SHA256SUMS.txt --ignore-missing
```

**Windows (PowerShell):**

```powershell
# Compute and compare manually, or use Get-FileHash:
Get-FileHash -Algorithm SHA256 .\nvproxy-windows-x86_64.exe
```

4. Make the binary executable (Linux):

```bash
chmod +x nvproxy-linux-x86_64
```

5. Smoke test:

```bash
./nvproxy-linux-x86_64 --version
./nvproxy-linux-x86_64 --help
```

## Artifact contents

Each platform artifact directory contains:

- The binary (`nvproxy-<platform>` or `nvproxy-<platform>.exe`).
- `README.md`
- `LICENSE`

The release also contains `SHA256SUMS.txt` covering all distributed binaries.

**Never** included in a release: `.env`, real credentials, local JSON config,
build caches, or test data.

## ARM64 status

- **Linux ARM64 (`aarch64-unknown-linux-gnu`)**: cross-compiled successfully and
  smoke-tested under `qemu-aarch64-static` during development. The binary runs
  (`--version`, `--help`, `config path`, provider management all work). It is
  built in CI with `gcc-aarch64-linux-gnu` as the cross linker.
- **Windows ARM64 (`aarch64-pc-windows-msvc`)**: built in CI on a Windows
  runner. Not smoke-tested in this development environment (no Windows ARM64
  host); marked best-effort.

## Known platform limitations

- The Linux binaries are dynamically linked against glibc; they require a
  compatible glibc on the target. For maximum portability, a musl static build
  could be added later.
- Windows binaries use the MSVC runtime; the Visual C++ Redistributable may be
  required on bare Windows systems.
- No macOS targets are currently produced.

## Release workflow file

See `.github/workflows/release.yml`. All actions are pinned to immutable commit
SHAs. The workflow uses the built-in `GITHUB_TOKEN` (no personal access token)
and grants `contents: write` only to the publish job.