# Building and running on Windows

## Prerequisites

- Windows 10 1809+ or Windows 11, x64.
- Rust through `rustup` (the toolchain in `rust-toolchain.toml` installs itself on first build).
- Visual Studio 2022 Build Tools with the **Desktop development with C++** workload (MSVC linker
  and Windows SDK).
- Git for Windows.

The repo pins LF line endings in `.gitattributes`, so `core.autocrlf` doesn't matter.

## Build

```powershell
cargo build --workspace
cargo build -p test_stubs   # once, before running the tests
cargo test --workspace
```

A debug build of the GUI keeps its console window for logs; a release build
(`cargo build --release -p vekktor`) is a plain windowed app.

`.cargo/config.toml` puts intermediate build output under `%USERPROFILE%\.cargo\build`. A full
debug build of the workspace needs roughly 15 GB. To build on another drive, set
`CARGO_BUILD_BUILD_DIR` and `CARGO_TARGET_DIR` (and `TMP`/`TEMP` if `C:` is short on space, since
the MSVC linker writes there too).

## Run

```powershell
cargo run -p vekktor
```

The app keeps its settings in `%USERPROFILE%\.vktr\client.json` and runner tokens in Windows
Credential Manager.

### Runners

- **SSH runners** work as on macOS and Linux, using the OpenSSH client that ships with Windows.
  Keys must be in `ssh-agent` or `~/.ssh`; the app never prompts.
- **A local runner** runs the `vktr.exe` and `vekktord.exe` beside `vekktor.exe` when both are
  there (the installer and `cargo build` put them there), else `vktr.exe` from `PATH`. `vktr`,
  `vekktord`, launch, stop, update and pairing all work on Windows, but **agent turns don't**:
  every turn runs inside an OS sandbox (bwrap on Linux, Seatbelt on macOS), and there is no
  Windows backend yet, so turns and Claude sign-in fail with "This platform has no sandbox."
  Until there is one, point the Windows app at an SSH runner (a WSL2 distro running `sshd` can serve as one).

## Install

Each release ships `Vekktor-<version>-x86_64-setup.exe`. It installs `vekktor.exe`, `vktr.exe` and
`vekktord.exe` side by side in `%LOCALAPPDATA%\Programs\Vekktor` (per user, no administrator) and
adds Vekktor to the Start menu. Opening the app is enough: on first run it adds this machine as a
runner and starts the `vekktord` installed beside it, so nothing else is installed. Upgrading or
uninstalling stops that daemon first.

To build the installer locally (needs [Inno Setup 6](https://jrsoftware.org/isinfo.php)):

```powershell
cargo build --release -p vktr -p vekktord -p vekktor
scripts/bundle-windows.ps1 target/release 0.1.0 dist
```

## Platform notes for contributors

- OS-specific process and file-permission code lives in `crates/platform`; other crates stay free
  of `cfg(unix)`/`cfg(windows)` for those concerns.
- A Windows "process group" is the leader and its descendants, found by parent pid when killed.
  There is no SIGTERM: `vktr stop` and turn cancellation end the process tree outright.
- A program that starts a long-lived child (as `vktr launch` starts `vekktord`) must call
  `platform::keep_std_handles_private()` first, or the child holds the caller's stdout pipe open.
- Tests that drive `#!/bin/sh` stand-ins, check Unix modes or symlinks, or need the sandbox are
  `cfg(unix)`.
