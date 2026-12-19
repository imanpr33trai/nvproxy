# Cross-Platform Support

This document describes `nvproxy`'s platform support, configuration-directory
resolution, build targets, and what has been verified on each platform.

## Platform support matrix

| Platform | Architecture | Target | Build | Run | Verified |
|---|---|---|---|---|---|
| Linux | x86_64 | `x86_64-unknown-linux-gnu` | native | native | ✅ built, tested, run |
| Linux | ARM64 | `aarch64-unknown-linux-gnu` | cross | qemu | ✅ cross-compiled + smoke-tested under qemu |
| Windows | x86_64 | `x86_64-pc-windows-msvc` | native (CI) | — | ⚙️ compiles for Windows (gnu cross-check); MSVC built in CI |
| Windows | ARM64 | `aarch64-pc-windows-msvc` | cross (CI) | — | ⚙️ best-effort; not run locally |

## Configuration directory resolution

`nvproxy` uses the `dirs` crate to resolve the platform config directory; no
home directory is hardcoded.

| Platform | Config directory | Config file |
|---|---|---|
| Linux | `$XDG_CONFIG_HOME/nvproxy` (default `~/.config/nvproxy`) | `config.json` |
| macOS | `~/Library/Application Support/nvproxy` | `config.json` |
| Windows | `%APPDATA%\nvproxy` | `config.json` |

Print the resolved path:

```bash
nvproxy config path
```

## Path handling

All config paths are built with `std::path::PathBuf` and the platform separators,
so they work identically on Linux and Windows. Atomic writes use a temporary
file in the same directory followed by `std::fs::rename`, which is atomic on
POSIX and replaces existing files on Windows.

## File permissions

On Unix, the configuration file is created with mode `0600` (owner read/write).
On Windows, permissions are inherited from the user profile directory (which is
already per-user). See `docs/JSON_CONFIGURATION.md` for the security model.

## Building from source

### Linux (x86_64)

```bash
cargo build --release
./target/release/nvproxy --version
```

### Linux (ARM64, cross-compile)

Install the cross linker and target:

```bash
rustup target add aarch64-unknown-linux-gnu
# Debian/Ubuntu:
sudo apt-get install -y gcc-aarch64-linux-gnu
```

Configure the linker (`.cargo/config.toml`):

```toml
[target.aarch64-unknown-linux-gnu]
linker = "aarch64-linux-gnu-gcc"
```

Build:

```bash
cargo build --release --target aarch64-unknown-linux-gnu
```

Smoke test under qemu:

```bash
sudo apt-get install -y qemu-user-static
qemu-aarch64-static -L /usr/aarch64-linux-gnu \
  target/aarch64-unknown-linux-gnu/release/nvproxy --version
```

### Windows (x86_64)

On a Windows machine with the MSVC toolchain:

```powershell
cargo build --release
.\target\release\nvproxy.exe --version
```

### Windows (cross-check from Linux, gnu target)

For a compilation check from Linux (not the released MSVC target):

```bash
rustup target add x86_64-pc-windows-gnu
sudo apt-get install -y mingw-w64
# .cargo/config.toml:
#   [target.x86_64-pc-windows-gnu]
#   linker = "x86_64-w64-mingw32-gcc"
cargo build --release --target x86_64-pc-windows-gnu
```

This produces a valid PE32+ executable. The released Windows binaries use the
MSVC target built natively in CI.

## What was verified in this development environment

- **Linux x86_64**: full build, 170-test suite, CLI smoke tests, server run.
- **Linux ARM64**: cross-compiled with `gcc-aarch64-linux-gnu`; the resulting
  ELF binary was confirmed as `ARM aarch64` and smoke-tested under
  `qemu-aarch64-static` (`--version`, `--help`, `config path`, `provider add`,
  `provider list` all work).
- **Windows x86_64**: cross-compiled with `x86_64-w64-mingw32-gcc` producing a
  valid `PE32+ executable (console) x86-64`. **Not run** (no Windows host). The
  released MSVC binary is built and tested in CI on a Windows runner.
- **Windows ARM64**: not built or run locally; built best-effort in CI.

## Known limitations

- Linux binaries are dynamically linked against glibc.
- Windows MSVC binaries may require the Visual C++ Redistributable.
- No macOS targets are produced yet.
- The Windows ARM64 target has not been smoke-tested on real hardware.