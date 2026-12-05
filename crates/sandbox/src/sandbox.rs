use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

#[cfg(any(target_os = "linux", test))]
mod bwrap;
#[cfg(any(target_os = "macos", test))]
mod seatbelt;

/// What a sandboxed process may touch, the same on every backend.
///
/// Everything is readable except the `hidden` subtrees. A path in `readable`
/// is read-only: it re-exposes a path inside a hidden subtree, and makes a
/// path inside a `writable` subtree read-only. Only `writable` subtrees (plus
/// the backend's private temp directory) accept writes. The deeper path wins;
/// at equal depth `readable` beats `writable` beats `hidden`. Paths that do
/// not exist are skipped. Every path must be absolute. The order of
/// `writable` carries no meaning.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Policy {
    pub writable: Vec<PathBuf>,
    pub readable: Vec<PathBuf>,
    pub hidden: Vec<PathBuf>,
    /// Linux only: the cgroup memory cap, with swap disabled.
    pub memory_max_bytes: Option<u64>,
    /// Shares the host network, loopback to the daemon included.
    pub allow_network: bool,
}

/// The command a caller spawns in place of the program it wants sandboxed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WrappedCommand {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env_remove: Vec<OsString>,
    /// Private temp directory made for this one process. The caller removes
    /// it after the process exits.
    pub temp_dir: Option<PathBuf>,
}

pub trait Sandbox: Send + Sync {
    /// `cwd` is where the process starts. Seatbelt cannot change directory, so
    /// every caller must also spawn the wrapped command with `current_dir(cwd)`.
    fn wrap(
        &self,
        program: &Path,
        args: &[OsString],
        cwd: &Path,
        policy: &Policy,
    ) -> anyhow::Result<WrappedCommand>;
}

#[cfg(target_os = "linux")]
pub fn native() -> Box<dyn Sandbox> {
    Box::new(bwrap::Bwrap {
        unit_prefix: "vekktor-sandbox".into(),
    })
}

#[cfg(target_os = "macos")]
pub fn native() -> Box<dyn Sandbox> {
    Box::new(seatbelt::Seatbelt {
        temp_root: std::env::temp_dir(),
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
struct Unsupported;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
impl Sandbox for Unsupported {
    fn wrap(
        &self,
        _: &Path,
        _: &[OsString],
        _: &Path,
        _: &Policy,
    ) -> anyhow::Result<WrappedCommand> {
        anyhow::bail!("This platform has no sandbox.")
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn native() -> Box<dyn Sandbox> {
    Box::new(Unsupported)
}

/// Absolute, symlink-resolved forms of the paths that exist. A path that
/// cannot be inspected for any reason other than not existing is an error,
/// because skipping it would leave a hidden path exposed.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn existing_paths(paths: &[PathBuf]) -> anyhow::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for path in paths {
        anyhow::ensure!(
            path.is_absolute(),
            "Sandbox path is not absolute: {}",
            path.display()
        );
        match path.canonicalize() {
            Ok(resolved) => found.push(resolved),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => anyhow::bail!("Cannot resolve sandbox path {}: {error}", path.display()),
        }
    }
    Ok(found)
}

#[cfg(any(target_os = "linux", test))]
enum Mount {
    Hide(PathBuf),
    Write(PathBuf),
    Read(PathBuf),
}

/// Mounts in the order bwrap must apply them: a parent before its children,
/// and at equal depth hide, then write, then read, so the later mount wins.
#[cfg(any(target_os = "linux", test))]
fn mounts(policy: &Policy) -> anyhow::Result<Vec<Mount>> {
    let mut mounts: Vec<Mount> = Vec::new();
    mounts.extend(existing_paths(&policy.hidden)?.into_iter().map(Mount::Hide));
    mounts.extend(
        existing_paths(&policy.writable)?
            .into_iter()
            .map(Mount::Write),
    );
    mounts.extend(
        existing_paths(&policy.readable)?
            .into_iter()
            .map(Mount::Read),
    );
    mounts.sort_by_key(|mount| match mount {
        Mount::Hide(path) => (path.components().count(), 0),
        Mount::Write(path) => (path.components().count(), 1),
        Mount::Read(path) => (path.components().count(), 2),
    });
    Ok(mounts)
}
