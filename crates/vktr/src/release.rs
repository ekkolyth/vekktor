//! `install`, `update` and `update --apply`, ported from EkkoOS's `install/cli` script: releases
//! come from GitHub through an authenticated `gh`, checked against the release's `checksums.txt`.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::daemon;
use crate::lock::LaunchLock;
use crate::process::{self, Command, private_dir};

const REPO: &str = "ekkolyth/vekktor";
const CHECKSUMS: &str = "checksums.txt";

/// The release asset suffix for this machine.
pub fn target() -> anyhow::Result<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Ok("aarch64-apple-darwin"),
        ("linux", "x86_64") => Ok("x86_64-unknown-linux-musl"),
        ("windows", "x86_64") => Ok("x86_64-pc-windows-msvc"),
        (os, arch) => anyhow::bail!(
            "unsupported platform: {os} {arch} (supported: macOS arm64, Linux x86_64, Windows x64)"
        ),
    }
}

/// The release asset of program `name` for this machine, e.g. `vekktord-x86_64-pc-windows-msvc.exe`.
pub fn asset(name: &str) -> anyhow::Result<String> {
    Ok(format!(
        "{name}-{}{}",
        target()?,
        std::env::consts::EXE_SUFFIX
    ))
}

/// Places `vekktord` for `tag` at `<home>/bin/vekktord`.
pub fn install(home: &Path, gh: &Path, tag: &str) -> anyhow::Result<()> {
    let asset = asset("vekktord")?;
    preflight(gh)?;
    let download = Download::new(home)?;
    download.fetch(gh, tag, &[&asset])?;
    let bin = home.join("bin");
    private_dir(&bin)?;
    place(
        &download.read(&asset)?,
        &bin.join(format!(".vekktord.new.{}", std::process::id())),
        &daemon::installed(home),
    )
}

/// Replaces this `vktr` with the latest release, stages its `vekktord`, and runs the new `vktr`'s
/// `update --apply` so the daemon swap runs from the new version.
pub fn update(home: &Path, gh: &Path) -> anyhow::Result<()> {
    let (vktr_asset, daemon_asset) = (asset("vktr")?, asset("vekktord")?);
    preflight(gh)?;
    let tag = latest_tag(gh)?;
    let download = Download::new(home)?;
    download.fetch(gh, &tag, &[&vktr_asset, &daemon_asset])?;
    let vktr_bytes = download.read(&vktr_asset)?;
    let daemon_bytes = download.read(&daemon_asset)?;

    let current = std::env::current_exe()?;
    let current_dir = current
        .parent()
        .ok_or_else(|| anyhow::anyhow!("{} has no folder", current.display()))?;
    place(
        &vktr_bytes,
        &current_dir.join(format!(".vktr.new.{}", std::process::id())),
        &current,
    )?;
    let staging = home.join("staging");
    place(
        &daemon_bytes,
        &staging.join(format!(".vekktord.new.{}", std::process::id())),
        &staging.join(platform::exe_name("vekktord")),
    )?;

    let applied = process::status(
        Command::new(&current)
            .arg("--home")
            .arg(home)
            .args(["update", "--apply"]),
    )?;
    if !applied.success() {
        anyhow::bail!("vktr update --apply exited with {applied}");
    }
    Ok(())
}

/// Swaps `<home>/staging/vekktord` in, stopping the daemon first and relaunching it when it had
/// been running.
pub fn apply(home: &Path) -> anyhow::Result<()> {
    let staged = home.join("staging").join(platform::exe_name("vekktord"));
    if !staged.is_file() {
        return Ok(());
    }
    // a launch between the stop and the rename would start the old binary and survive the swap
    let _lock = LaunchLock::acquire(home)?;
    let was_running = daemon::stop(home)?;
    let installed = daemon::installed(home);
    private_dir(installed.parent().unwrap_or(home))?;
    replace(&staged, &installed)?;
    if was_running {
        daemon::launch_locked(home, &installed)?;
    }
    println!("Updated vekktord to v{}.", env!("CARGO_PKG_VERSION"));
    Ok(())
}

/// `checksums.txt` must list `asset` (in `sha256sum` format) with the SHA-256 of `bytes`.
pub fn verify(checksums: &str, asset: &str, bytes: &[u8]) -> anyhow::Result<()> {
    if listed_sha256(checksums, asset) == Some(hex::encode(Sha256::digest(bytes)).as_str()) {
        return Ok(());
    }
    anyhow::bail!("checksum mismatch for {asset}")
}

/// The hash a `sha256sum`-format listing records for `file`.
pub(crate) fn listed_sha256<'a>(checksums: &'a str, file: &str) -> Option<&'a str> {
    let suffix = format!("  {file}");
    checksums
        .lines()
        .find_map(|line| line.strip_suffix(&suffix))
        .map(str::trim)
}

fn preflight(gh: &Path) -> anyhow::Result<()> {
    match process::output(Command::new(gh).args(["auth", "status"])) {
        Ok(result) if result.status.success() => Ok(()),
        Ok(_) => anyhow::bail!("gh is not authenticated — run: gh auth login"),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            anyhow::bail!("gh is not installed — brew install gh, or https://cli.github.com")
        }
        Err(error) => Err(error.into()),
    }
}

/// The newest `v*` tag. `cli-*` and other releases share the list, so one wide page is read
/// instead of paging.
fn latest_tag(gh: &Path) -> anyhow::Result<String> {
    let result = process::checked(
        Command::new(gh).args([
            "api",
            &format!("repos/{REPO}/releases?per_page=100"),
            "--jq",
            ".[].tag_name",
        ]),
        "gh api",
    )?;
    String::from_utf8_lossy(&result.stdout)
        .lines()
        .map(str::trim)
        .find(|tag| tag.starts_with('v'))
        .map(str::to_owned)
        .ok_or_else(|| anyhow::anyhow!("no v* release found on {REPO}"))
}

/// A private download folder under `<home>/staging`, removed on drop.
struct Download {
    dir: PathBuf,
}

impl Download {
    fn new(home: &Path) -> anyhow::Result<Self> {
        let staging = home.join("staging");
        private_dir(&staging)?;
        let dir = staging.join(format!(".dl-{}", hex::encode(rand::random::<[u8; 8]>())));
        std::fs::create_dir(&dir)?;
        Ok(Self { dir })
    }

    fn fetch(&self, gh: &Path, tag: &str, assets: &[&str]) -> anyhow::Result<()> {
        let mut command = Command::new(gh);
        command.args(["release", "download", tag, "--repo", REPO]);
        for pattern in assets.iter().chain(&[CHECKSUMS]) {
            command.args(["--pattern", pattern]);
        }
        command.arg("--dir").arg(&self.dir);
        process::checked(&mut command, "gh release download")?;
        Ok(())
    }

    /// The asset's bytes once `checksums.txt` vouches for them.
    fn read(&self, asset: &str) -> anyhow::Result<Vec<u8>> {
        let checksums = std::fs::read_to_string(self.dir.join(CHECKSUMS))?;
        let bytes = std::fs::read(self.dir.join(asset))?;
        verify(&checksums, asset, &bytes)?;
        Ok(bytes)
    }
}

impl Drop for Download {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

/// Writes `bytes` to `temp` beside `destination`, makes it executable, and renames it over
/// `destination`, so a reader sees the old file or the whole new one.
fn place(bytes: &[u8], temp: &Path, destination: &Path) -> anyhow::Result<()> {
    if let Some(parent) = temp.parent() {
        private_dir(parent)?;
    }
    let written = std::fs::write(temp, bytes)
        .and_then(|()| platform::set_executable(temp))
        .and_then(|()| replace(temp, destination));
    if written.is_err() {
        std::fs::remove_file(temp).ok();
    }
    Ok(written?)
}

/// Renames `source` over `destination`.
#[cfg(unix)]
fn replace(source: &Path, destination: &Path) -> std::io::Result<()> {
    std::fs::rename(source, destination)
}

/// Renames `source` over `destination`. Windows refuses to replace a running program, but lets it
/// be renamed, so an existing `destination` is first moved aside to `<destination>.old` (left from
/// the previous update and removed once nothing runs it) and put back if the swap fails.
#[cfg(windows)]
fn replace(source: &Path, destination: &Path) -> std::io::Result<()> {
    let mut aside = destination.as_os_str().to_owned();
    aside.push(".old");
    let aside = PathBuf::from(aside);
    std::fs::remove_file(&aside).ok();
    let moved_aside = match std::fs::rename(destination, &aside) {
        Ok(()) => true,
        Err(error) if error.kind() == ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    let swapped = std::fs::rename(source, destination);
    if swapped.is_err() && moved_aside {
        std::fs::rename(&aside, destination).ok();
    }
    swapped
}
