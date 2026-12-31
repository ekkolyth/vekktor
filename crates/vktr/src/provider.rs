//! `vktr provider install|update`: the managed Codex install and Claude Code's own updater and
//! installer (ported from EkkoOS's provider maintenance).

use std::path::{Path, PathBuf};

use protocol::Provider;
use protocol::cli::{
    CodexActive, CodexInstallComplete, CodexLayout, ProviderInstalled, failure_line,
    parse_claude_version,
};
use sha2::{Digest, Sha256};

use crate::process::{self, Command, Stdio, private_dir};
use crate::release::listed_sha256;

/// Anthropic's native installer: a shell script, or a PowerShell one on Windows.
pub const CLAUDE_INSTALLER: &str = if cfg!(windows) {
    "https://claude.ai/install.ps1"
} else {
    "https://claude.ai/install.sh"
};
pub const CODEX_RELEASES: &str = "https://github.com/openai/codex/releases/download";

/// Credentials a provider's updater or installer must not see.
const REMOVED_ENV: [&str; 3] = [
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
];
const WINDOWS_FILES: [&str; 6] = [
    "bin/codex.exe",
    "bin/codex-code-mode-host.exe",
    "bin/codex-exec-server.exe",
    "codex-path/rg.exe",
    "codex-resources/codex-command-runner.exe",
    "codex-resources/codex-windows-sandbox-setup.exe",
];
const PACKAGE_FILES: [&str; 3] = ["bin/codex", "bin/codex-code-mode-host", "codex-path/rg"];
const MANIFEST_LIMIT: u64 = 8192;

/// The Codex package target for this machine.
pub fn codex_target() -> anyhow::Result<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "aarch64") => Ok("aarch64-pc-windows-msvc"),
        ("windows", "x86_64") => Ok("x86_64-pc-windows-msvc"),
        ("macos", "aarch64") => Ok("aarch64-apple-darwin"),
        ("macos", "x86_64") => Ok("x86_64-apple-darwin"),
        ("linux", "aarch64") => Ok("aarch64-unknown-linux-musl"),
        ("linux", "x86_64") => Ok("x86_64-unknown-linux-musl"),
        (os, arch) => anyhow::bail!("unsupported platform: {os} {arch}"),
    }
}

/// Installs Codex `version` under `<home>/tools/codex/<version>` and makes it the active one.
/// An already complete install only becomes active again.
pub fn install_codex(
    home: &Path,
    version: &str,
    base_url: &str,
) -> anyhow::Result<ProviderInstalled> {
    if !is_codex_version(version) {
        anyhow::bail!("invalid Codex version: {version}");
    }
    let target = codex_target()?;
    let layout = CodexLayout::new(home);
    let installed = ProviderInstalled {
        provider: Provider::Codex,
        version: Some(version.to_owned()),
        path: Some(layout.binary(version)),
    };
    if is_complete(&layout, version) {
        activate(&layout, version)?;
        return Ok(installed);
    }

    private_dir(layout.root())?;
    let staging = Staging::new(layout.root())?;
    let archive_name = format!("codex-package-{target}.tar.gz");
    let release = format!("{}/rust-v{version}", base_url.trim_end_matches('/'));
    let archive = staging.dir.join("download.tar.gz");
    let downloads = local_source(base_url)?;
    installer_checked(
        Command::new("curl")
            .args(["-q", "-fsSL", "-o"])
            .arg(&archive)
            .arg(format!("{release}/{archive_name}")),
        Some(&staging.dir),
        &downloads,
        true,
    )?;
    let sums = installer_checked(
        Command::new("curl")
            .args(["-q", "-fsSL"])
            .arg(format!("{release}/codex-package_SHA256SUMS")),
        None,
        &downloads,
        true,
    )?;
    let sums = String::from_utf8_lossy(&sums.stdout);
    let sha256 = hex::encode(Sha256::digest(std::fs::read(&archive)?));
    if listed_sha256(&sums, &archive_name) != Some(sha256.as_str()) {
        anyhow::bail!("The downloaded Codex package failed its checksum.");
    }

    check_entries(&archive)?;
    let runtime = staging.dir.join("runtime");
    std::fs::create_dir(&runtime)?;
    installer_checked(
        Command::new("tar")
            .arg("-xzf")
            .arg(&archive)
            .arg("-C")
            .arg(&runtime),
        Some(&runtime),
        std::slice::from_ref(&archive),
        false,
    )?;
    check_package(&runtime, version, target)?;
    std::fs::write(
        runtime.join(".install-complete.json"),
        serde_json::to_string(&CodexInstallComplete {
            version: version.to_owned(),
            target: target.to_owned(),
            sha256,
        })?,
    )?;
    place(&layout, &runtime, version)?;
    activate(&layout, version)?;
    Ok(installed)
}

fn is_complete(layout: &CodexLayout, version: &str) -> bool {
    std::fs::read(layout.complete_file(version))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<CodexInstallComplete>(&bytes).ok())
        .is_some_and(|complete| complete.version == version)
}

fn place(layout: &CodexLayout, runtime: &Path, version: &str) -> anyhow::Result<()> {
    // another install of this version can finish while this one downloads, and Codex may already
    // run from it; the staged copy is dropped with the staging folder
    if is_complete(layout, version) {
        return Ok(());
    }
    let destination = layout.version_dir(version);
    // a folder without its completion record is a crashed install
    if destination.exists() {
        std::fs::remove_dir_all(&destination)?;
    }
    std::fs::rename(runtime, &destination)?;
    Ok(())
}

/// Runs `<claude> update`; the error is its last error line, else its last line.
pub fn update_claude(claude: &Path) -> anyhow::Result<ProviderInstalled> {
    let home = platform::user_home().ok_or_else(|| anyhow::anyhow!("Missing user home"))?;
    let local = home.join(".local");
    private_dir(&local)?;
    let result = installer_output(
        Command::new(claude).arg("update"),
        Some(&local),
        &claude_access(claude, &local),
        true,
    )?;
    if !result.status.success() {
        let output = format!(
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        anyhow::bail!(failure_line(&output).unwrap_or_else(|| "claude update failed".to_owned()));
    }
    Ok(ProviderInstalled {
        provider: Provider::Claude,
        version: claude_version(claude, &local),
        path: Some(claude.to_owned()),
    })
}

/// Runs Anthropic's native install script with `home_dir` as the user's home folder.
pub fn install_claude(installer_url: &str, home_dir: &Path) -> anyhow::Result<ProviderInstalled> {
    let local_dir = home_dir.join(".local");
    private_dir(&local_dir)?;
    let result = installer_output(
        &installer_command(installer_url, home_dir),
        Some(&local_dir),
        &local_source(installer_url)?,
        true,
    )?;
    if !result.status.success() {
        anyhow::bail!(
            failure_line(&String::from_utf8_lossy(&result.stderr))
                .unwrap_or_else(|| "Claude Code didn't install.".to_owned())
        );
    }
    let local = home_dir
        .join(".local/bin")
        .join(platform::exe_name("claude"));
    let claude = if is_executable(&local) {
        local
    } else {
        PathBuf::from("claude")
    };
    Ok(ProviderInstalled {
        provider: Provider::Claude,
        version: claude_version(&claude, &local_dir),
        path: Some(claude),
    })
}

#[cfg(unix)]
fn installer_command(installer_url: &str, home_dir: &Path) -> Command {
    let mut command = Command::new("bash");
    command
        .args(["-c", r#"set -o pipefail; curl -fsSL "$0" | bash"#])
        .arg(installer_url)
        .env("HOME", home_dir);
    command
}

#[cfg(windows)]
fn installer_command(installer_url: &str, home_dir: &Path) -> Command {
    let mut command = Command::new("powershell.exe");
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
        ])
        .arg("$ErrorActionPreference = 'Stop'; irm $env:VKTR_CLAUDE_INSTALLER | iex")
        .env("VKTR_CLAUDE_INSTALLER", installer_url)
        .env("USERPROFILE", home_dir);
    command
}

pub fn is_executable(path: &Path) -> bool {
    platform::is_executable(path)
}

fn local_source(url: &str) -> anyhow::Result<Vec<PathBuf>> {
    Ok(match url.strip_prefix("file://") {
        Some(path) => vec![platform::canonicalize(path)?],
        None => vec![],
    })
}

fn claude_access(claude: &Path, local: &Path) -> Vec<PathBuf> {
    if claude.is_absolute() && !claude.starts_with(local) {
        claude.parent().map(Path::to_owned).into_iter().collect()
    } else {
        vec![]
    }
}

fn installer_checked(
    command: &Command,
    writable: Option<&Path>,
    readable: &[PathBuf],
    network: bool,
) -> anyhow::Result<process::Output> {
    let result = installer_output(command, writable, readable, network)?;
    if !result.status.success() {
        anyhow::bail!(
            failure_line(&String::from_utf8_lossy(&result.stderr))
                .unwrap_or_else(|| format!("Installer exited with {}", result.status))
        );
    }
    Ok(result)
}

fn installer_output(
    command: &Command,
    writable: Option<&Path>,
    readable: &[PathBuf],
    network: bool,
) -> anyhow::Result<process::Output> {
    let cwd = std::env::temp_dir();
    let mut hidden: Vec<_> = platform::user_home().into_iter().collect();
    hidden.push(protocol::home::resolve(
        None,
        std::env::var_os(protocol::home::HOME_ENV),
    ));
    let policy = sandbox::Policy {
        writable: writable.into_iter().map(Path::to_owned).collect(),
        readable: readable.to_owned(),
        hidden,
        allow_network: network,
        ..Default::default()
    };
    let args = command.get_args().map(|v| v.to_owned()).collect::<Vec<_>>();
    let wrapped = sandbox::native().wrap(Path::new(command.get_program()), &args, &cwd, &policy)?;
    let mut child = Command::new(wrapped.program);
    child.current_dir(cwd).args(wrapped.args);
    for (key, value) in command.get_envs() {
        if let Some(value) = value {
            child.env(key, value);
        } else {
            child.env_remove(key);
        }
    }
    for key in wrapped.env_remove {
        child.env_remove(key);
    }
    let result = process::output(without_credentials(&mut child));
    if let Some(path) = wrapped.temp_dir {
        let _ = std::fs::remove_dir_all(path);
    }
    Ok(result?)
}

/// Interrupting the installer can leave the CLI binary truncated, so stdin is closed and the
/// child is never killed.
fn without_credentials(command: &mut Command) -> &mut Command {
    for key in REMOVED_ENV {
        command.env_remove(key);
    }
    command.stdin(Stdio::null())
}

fn claude_version(claude: &Path, local: &Path) -> Option<String> {
    let result = installer_output(
        Command::new(claude).arg("--version"),
        None,
        &[local.to_owned()]
            .into_iter()
            .chain(claude_access(claude, local))
            .collect::<Vec<_>>(),
        false,
    )
    .ok()?;
    result
        .status
        .success()
        .then(|| parse_claude_version(&String::from_utf8_lossy(&result.stdout)))
        .flatten()
}

/// `<digits>.<digits>.<digits>` with an optional `-<letters, digits, dots, dashes>` suffix.
fn is_codex_version(version: &str) -> bool {
    let (core, suffix) = match version.split_once('-') {
        Some((core, suffix)) => (core, Some(suffix)),
        None => (version, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        && suffix.is_none_or(|suffix| {
            !suffix.is_empty()
                && suffix
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-')
        })
}

/// Only relative regular files and folders that stay inside the extraction folder.
fn check_entries(archive: &Path) -> anyhow::Result<()> {
    let names = installer_checked(
        Command::new("tar").arg("-tzf").arg(archive),
        None,
        &[archive.to_owned()],
        false,
    )?;
    let listing = installer_checked(
        Command::new("tar").arg("-tvzf").arg(archive),
        None,
        &[archive.to_owned()],
        false,
    )?;
    let names = String::from_utf8_lossy(&names.stdout).into_owned();
    let listing = String::from_utf8_lossy(&listing.stdout).into_owned();
    let names: Vec<&str> = names.lines().collect();
    let types: Vec<&str> = listing.lines().collect();
    let unsafe_name = |name: &&str| {
        name.is_empty() || name.starts_with('/') || name.split('/').any(|part| part == "..")
    };
    let unsafe_type = |line: &&str| !matches!(line.as_bytes().first(), Some(b'-' | b'd'));
    if names.len() != types.len() || names.iter().any(unsafe_name) || types.iter().any(unsafe_type)
    {
        anyhow::bail!("The Codex archive contains unsafe entries.");
    }
    Ok(())
}

fn check_package(runtime: &Path, version: &str, target: &str) -> anyhow::Result<()> {
    let manifest_path = runtime.join("codex-package.json");
    let manifest: Option<serde_json::Value> = std::fs::metadata(&manifest_path)
        .ok()
        .filter(|metadata| metadata.is_file() && metadata.len() <= MANIFEST_LIMIT)
        .and_then(|_| std::fs::read(&manifest_path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let field = |name: &str| {
        manifest
            .as_ref()
            .and_then(|manifest| manifest.get(name))
            .and_then(serde_json::Value::as_str)
    };
    let files: &[&str] = if target.ends_with("-pc-windows-msvc") {
        &WINDOWS_FILES
    } else {
        &PACKAGE_FILES
    };
    if field("version") != Some(version)
        || field("target") != Some(target)
        || field("entrypoint") != Some(files[0])
    {
        anyhow::bail!("The downloaded Codex package does not match the expected release.");
    }
    let complete = files.iter().all(|file| {
        let path = runtime.join(file);
        is_executable(&path) && std::fs::metadata(&path).is_ok_and(|metadata| metadata.len() > 0)
    });
    if !complete {
        anyhow::bail!("The managed Codex package is incomplete. Reinstall Codex.");
    }
    Ok(())
}

/// `active.json` through a temp file and a rename, so the daemon never reads half of it.
fn activate(layout: &CodexLayout, version: &str) -> anyhow::Result<()> {
    let active = layout.active_file();
    let temp = layout
        .root()
        .join(format!(".active.json.{}", std::process::id()));
    std::fs::write(
        &temp,
        serde_json::to_string(&CodexActive {
            version: version.to_owned(),
        })?,
    )?;
    if let Err(error) = std::fs::rename(&temp, &active) {
        std::fs::remove_file(&temp).ok();
        return Err(error.into());
    }
    Ok(())
}

/// `<root>/.install-<random hex>`, removed on drop.
struct Staging {
    dir: PathBuf,
}

impl Staging {
    fn new(root: &Path) -> anyhow::Result<Self> {
        let dir = root.join(format!(
            ".install-{}",
            hex::encode(rand::random::<[u8; 8]>())
        ));
        std::fs::create_dir(&dir)?;
        Ok(Self { dir })
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_install_finished_meanwhile_is_kept_not_replaced() {
        let home = tempfile::tempdir().unwrap();
        let layout = CodexLayout::new(home.path());
        let finished = layout.version_dir("0.166.0");
        std::fs::create_dir_all(&finished).unwrap();
        std::fs::write(finished.join("in-use"), "").unwrap();
        std::fs::write(
            layout.complete_file("0.166.0"),
            serde_json::to_string(&CodexInstallComplete {
                version: "0.166.0".to_owned(),
                target: "x86_64-unknown-linux-musl".to_owned(),
                sha256: "0".repeat(64),
            })
            .unwrap(),
        )
        .unwrap();
        let staged = home.path().join("staged");
        std::fs::create_dir(&staged).unwrap();

        place(&layout, &staged, "0.166.0").unwrap();

        assert!(finished.join("in-use").exists());
    }

    #[cfg(unix)]
    fn archive(dir: &Path, name: &str, members: &[&str]) -> PathBuf {
        let archive = dir.join(name);
        let mut tar = Command::new("tar");
        tar.arg("-P")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(dir.join("src"))
            .args(members);
        assert!(process::status(&mut tar).unwrap().success());
        archive
    }

    #[cfg(unix)]
    #[test]
    fn parent_symlink_and_hard_link_entries_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(src.join("bin")).unwrap();
        std::fs::write(src.join("bin/codex"), "x").unwrap();
        std::fs::write(dir.path().join("outside"), "x").unwrap();
        std::os::unix::fs::symlink("/etc/passwd", src.join("link")).unwrap();
        std::fs::hard_link(src.join("bin/codex"), src.join("bin/linked")).unwrap();

        assert!(check_entries(&archive(dir.path(), "plain.tgz", &["bin/codex"])).is_ok());
        for (name, members) in [
            ("parent.tgz", &["../outside"][..]),
            ("symlink.tgz", &["link"]),
            ("hard-link.tgz", &["bin/codex", "bin/linked"]),
        ] {
            assert!(
                check_entries(&archive(dir.path(), name, members)).is_err(),
                "{name} was accepted"
            );
        }
    }

    #[test]
    fn a_crashed_install_is_replaced() {
        let home = tempfile::tempdir().unwrap();
        let layout = CodexLayout::new(home.path());
        let crashed = layout.version_dir("0.166.0");
        std::fs::create_dir_all(&crashed).unwrap();
        std::fs::write(crashed.join("partial"), "").unwrap();
        let staged = home.path().join("staged");
        std::fs::create_dir(&staged).unwrap();
        std::fs::write(staged.join("new"), "").unwrap();

        place(&layout, &staged, "0.166.0").unwrap();

        assert!(crashed.join("new").exists());
        assert!(!crashed.join("partial").exists());
    }
}
