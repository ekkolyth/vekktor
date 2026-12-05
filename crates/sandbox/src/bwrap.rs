use crate::{Mount, Policy, Sandbox, WrappedCommand, mounts};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

pub(crate) struct Bwrap {
    pub(crate) unit_prefix: String,
}

impl Sandbox for Bwrap {
    fn wrap(
        &self,
        program: &Path,
        args: &[OsString],
        cwd: &Path,
        policy: &Policy,
    ) -> anyhow::Result<WrappedCommand> {
        // bwrap would read a leading dash as one of its own options
        anyhow::ensure!(
            !program.to_string_lossy().starts_with('-'),
            "Sandboxed program must not start with a dash: {}",
            program.display()
        );
        anyhow::ensure!(
            cwd.is_absolute(),
            "Sandbox cwd is not absolute: {}",
            cwd.display()
        );
        let mut out: Vec<OsString> = Vec::new();
        let program_path = match policy.memory_max_bytes {
            Some(bytes) => {
                // Without MemorySwapMax=0 swap absorbs the cap and the allocation survives.
                let unit = format!(
                    "{}-{}",
                    self.unit_prefix,
                    ulid::Ulid::new().to_string().to_lowercase()
                );
                out.extend(
                    ["--user", "--scope", "--quiet", "--collect", "--unit"].map(OsString::from),
                );
                out.push(unit.into());
                out.extend([
                    "-p".into(),
                    format!("MemoryMax={bytes}").into(),
                    "-p".into(),
                    "MemorySwapMax=0".into(),
                    "--".into(),
                ]);
                out.push("bwrap".into());
                PathBuf::from("systemd-run")
            }
            None => PathBuf::from("bwrap"),
        };
        out.extend(
            [
                "--ro-bind",
                "/",
                "/",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--tmpfs",
                "/tmp",
            ]
            .map(OsString::from),
        );
        // The user manager's bus lives here, and reaching it escapes the sandbox.
        if Path::new("/run/user").exists() {
            out.extend(["--tmpfs".into(), "/run/user".into()]);
        }
        out.extend(
            [
                "--unsetenv",
                "XDG_RUNTIME_DIR",
                "--unsetenv",
                "DBUS_SESSION_BUS_ADDRESS",
            ]
            .map(OsString::from),
        );
        for mount in mounts(policy)? {
            match mount {
                Mount::Hide(path) => out.extend(["--tmpfs".into(), path.into_os_string()]),
                Mount::Write(path) => out.extend([
                    "--bind".into(),
                    path.clone().into_os_string(),
                    path.into_os_string(),
                ]),
                Mount::Read(path) => out.extend([
                    "--ro-bind".into(),
                    path.clone().into_os_string(),
                    path.into_os_string(),
                ]),
            }
        }
        // A fresh session stops the process from injecting keystrokes into the caller's terminal.
        out.push("--new-session".into());
        out.push("--unshare-all".into());
        if policy.allow_network {
            out.push("--share-net".into());
        }
        // Explicit, so a hidden cwd fails the spawn instead of falling back to $HOME.
        out.extend([
            "--die-with-parent".into(),
            "--chdir".into(),
            cwd.as_os_str().to_owned(),
        ]);
        out.push(program.as_os_str().to_owned());
        out.extend(args.iter().cloned());
        Ok(WrappedCommand {
            program: program_path,
            args: out,
            env_remove: Vec::new(),
            temp_dir: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn argv_matches_ekkoos_order() {
        let root = tempfile::tempdir().unwrap();
        let hidden = root.path().join("vktr");
        let worktree = hidden.join("worktrees/EKK-T-0123abcd");
        let git_config = root.path().join("repo/.git/config");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(git_config.parent().unwrap()).unwrap();
        std::fs::write(&git_config, "").unwrap();
        let policy = Policy {
            // the worktree is deliberately not first: `--chdir` comes from the `cwd` argument
            writable: vec![root.path().join("repo/.git"), worktree.clone()],
            readable: vec![git_config.clone()],
            hidden: vec![hidden.clone()],
            memory_max_bytes: Some(64 * 1024 * 1024),
            allow_network: true,
        };
        let wrapped = Bwrap {
            unit_prefix: "vekktor-test".into(),
        }
        .wrap(
            Path::new("sh"),
            &[OsString::from("-c"), OsString::from("true")],
            &worktree,
            &policy,
        )
        .unwrap();
        let args: Vec<String> = wrapped
            .args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(wrapped.program, PathBuf::from("systemd-run"));
        assert_eq!(
            &args[..5],
            ["--user", "--scope", "--quiet", "--collect", "--unit"]
        );
        assert!(args[5].starts_with("vekktor-test-"));
        assert_eq!(
            &args[6..11],
            ["-p", "MemoryMax=67108864", "-p", "MemorySwapMax=0", "--"]
        );
        let bwrap = &args[11..];
        assert_eq!(
            &bwrap[..10],
            [
                "bwrap",
                "--ro-bind",
                "/",
                "/",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--tmpfs",
                "/tmp"
            ]
        );
        let hide = bwrap
            .iter()
            .position(|a| a == hidden.to_str().unwrap())
            .unwrap();
        let bind = bwrap
            .iter()
            .position(|a| a == worktree.to_str().unwrap())
            .unwrap();
        let ro = bwrap
            .iter()
            .rposition(|a| a == git_config.to_str().unwrap())
            .unwrap();
        assert_eq!(bwrap[hide - 1], "--tmpfs");
        assert!(hide < bind && bind < ro, "parents mount before children");
        assert_eq!(bwrap[ro - 2], "--ro-bind");
        let tail: Vec<&str> = bwrap
            .iter()
            .rev()
            .take(8)
            .rev()
            .map(String::as_str)
            .collect();
        assert_eq!(
            tail,
            [
                "--unshare-all",
                "--share-net",
                "--die-with-parent",
                "--chdir",
                worktree.to_str().unwrap(),
                "sh",
                "-c",
                "true"
            ]
        );
        assert!(
            bwrap
                .windows(2)
                .any(|w| w == ["--unsetenv", "XDG_RUNTIME_DIR"])
        );
        assert!(
            bwrap
                .windows(2)
                .any(|w| w == ["--unsetenv", "DBUS_SESSION_BUS_ADDRESS"])
        );
        assert!(wrapped.env_remove.is_empty());
        assert_eq!(wrapped.temp_dir, None);
    }
}
