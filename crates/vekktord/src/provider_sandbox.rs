use std::ffi::OsString;
use std::path::{Path, PathBuf};

use laravel::process::{Process, ProcessResult};
use laravel::time::ToSpan;

use protocol::Provider;

use crate::git;

pub fn env(provider: Provider) -> Vec<(OsString, OsString)> {
    providers::home_env(provider, &git::runner_home().join("providers"))
}

pub fn config_dir(home: &Path, provider: Provider) -> PathBuf {
    home.join("providers").join(match provider {
        Provider::Claude => ".claude",
        Provider::Codex => ".codex",
    })
}

pub fn hidden(home: &Path) -> Vec<PathBuf> {
    let personal = crate::home::user_home();
    let mut paths = vec![home.to_path_buf()];
    paths.extend(
        [".claude", ".claude.json", ".codex"].map(|name| git::resolved(&personal.join(name))),
    );
    for key in ["CLAUDE_CONFIG_DIR", "CODEX_HOME", "CODEX_SQLITE_HOME"] {
        if let Some(path) = std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        {
            paths.push(git::resolved(&path));
        }
    }
    paths
}

pub fn prepare(home: &Path, provider: Provider) -> std::io::Result<PathBuf> {
    let config = config_dir(home, provider);
    for path in [home.join("providers"), config.clone()] {
        platform::private_dir(&path)?;
        if !path.symlink_metadata()?.is_dir() || platform::canonicalize(&path)? != path {
            return Err(std::io::Error::other("Unsafe provider home"));
        }
    }
    Ok(config)
}

pub fn policy(provider: Provider) -> std::io::Result<sandbox::Policy> {
    let home = git::runner_home();
    Ok(sandbox::Policy {
        writable: vec![prepare(&home, provider)?],
        readable: vec![home.join("tools")],
        hidden: hidden(&home),
        memory_max_bytes: None,
        allow_network: true,
    })
}

/// `program` wrapped in the provider sandbox, starting in `cwd`. The caller removes the
/// command's `temp_dir` once the process exits.
pub fn wrap(
    provider: Provider,
    program: &Path,
    args: &[OsString],
    cwd: &Path,
) -> anyhow::Result<sandbox::WrappedCommand> {
    sandbox::native().wrap(program, args, &git::resolved(cwd), &policy(provider)?)
}

pub async fn claude_env() -> Vec<(OsString, OsString)> {
    let mut vars = env(Provider::Claude);
    if let Some(key) = providers::claude::api_key(git::runner_home().join("providers")).await {
        vars.push(("ANTHROPIC_API_KEY".into(), key.into()));
    }
    vars
}

/// Runs `command` (program first) in the provider sandbox.
pub async fn run<S: Into<OsString>>(
    provider: Provider,
    command: impl IntoIterator<Item = S>,
    cwd: &Path,
    timeout_seconds: i64,
) -> laravel::Result<ProcessResult> {
    let mut words = command.into_iter().map(Into::into);
    let program = PathBuf::from(words.next().unwrap_or_default());
    let args: Vec<OsString> = words.collect();
    let wrapped = wrap(provider, &program, &args, cwd)?;
    let mut process =
        Process::new(std::iter::once(wrapped.program.into_os_string()).chain(wrapped.args))
            .path(cwd)
            .timeout(timeout_seconds.seconds());
    let vars =
        if provider == Provider::Claude && args.iter().any(|arg| arg == "--print" || arg == "-p") {
            claude_env().await
        } else {
            env(provider)
        };
    for (name, value) in vars {
        process = process.env(name, value);
    }
    for name in wrapped.env_remove {
        process = process.remove_env(name);
    }
    let result = process.run().await;
    if let Some(dir) = wrapped.temp_dir {
        tokio::fs::remove_dir_all(dir).await.ok();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_provider_reuses_only_its_own_config() {
        let temp = tempfile::tempdir().unwrap();
        let root = git::resolved(temp.path());
        let claude = prepare(&root, Provider::Claude).unwrap();
        let codex = prepare(&root, Provider::Codex).unwrap();
        assert_ne!(claude, codex);
        for (provider, path) in [(Provider::Claude, claude), (Provider::Codex, codex)] {
            assert_eq!(prepare(&root, provider).unwrap(), path);
            assert!(
                providers::home_env(provider, &root.join("providers"))
                    .iter()
                    .all(|(_, value)| Path::new(value) == path)
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn refuses_linked_provider_homes() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let root = git::resolved(temp.path());
        let personal = tempfile::tempdir().unwrap();
        let base = root.join("providers");
        symlink(personal.path(), &base).unwrap();
        assert!(prepare(&root, Provider::Claude).is_err());
        assert!(!personal.path().join(".claude").exists());
        std::fs::remove_file(&base).unwrap();
        std::fs::create_dir(&base).unwrap();
        symlink(personal.path(), base.join(".codex")).unwrap();
        assert!(prepare(&root, Provider::Codex).is_err());
    }
}
