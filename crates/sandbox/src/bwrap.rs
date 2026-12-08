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
        // The X server's abstract socket stays reachable through a shared network, so its
        // cookie must not be readable.
        let mut policy = policy.clone();
        policy.hidden.extend(x_cookies(
            std::env::var_os("HOME"),
            std::env::var_os("XAUTHORITY"),
        ));
        let policy = &policy;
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
                "--unsetenv",
                "DISPLAY",
                "--unsetenv",
                "WAYLAND_DISPLAY",
                "--unsetenv",
                "XAUTHORITY",
            ]
            .map(OsString::from),
        );
        for mount in mounts(policy)? {
            match mount {
                Mount::Hide(path) => out.extend(["--tmpfs".into(), path.into_os_string()]),
                Mount::HideFile(path) => out.extend([
                    "--ro-bind".into(),
                    "/dev/null".into(),
                    path.into_os_string(),
                ]),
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

/// The X11 cookie files the sandboxed process would inherit. A relative or
/// empty `XAUTHORITY` is skipped because a policy path must be absolute.
fn x_cookies(home: Option<OsString>, xauthority: Option<OsString>) -> Vec<PathBuf> {
    home.map(|home| PathBuf::from(home).join(".Xauthority"))
        .into_iter()
        .chain(xauthority.map(PathBuf::from))
        .filter(|path| path.is_absolute())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn argv_matches_ekkoos_order() {
        let root = tempfile::tempdir().unwrap();
        // the policy refuses unresolved paths, and macOS temp dirs sit behind the /var symlink
        let base = root.path().canonicalize().unwrap();
        let hidden = base.join("vktr");
        let worktree = hidden.join("worktrees/EKK-T-0123abcd");
        let git_config = base.join("repo/.git/config");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(git_config.parent().unwrap()).unwrap();
        std::fs::write(&git_config, "").unwrap();
        let policy = Policy {
            // the worktree is deliberately not first: `--chdir` comes from the `cwd` argument
            writable: vec![base.join("repo/.git"), worktree.clone()],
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
        for name in ["DISPLAY", "WAYLAND_DISPLAY", "XAUTHORITY"] {
            assert!(
                bwrap.windows(2).any(|w| w == ["--unsetenv", name]),
                "{name} is not unset"
            );
        }
        assert!(wrapped.env_remove.is_empty());
        assert_eq!(wrapped.temp_dir, None);
    }

    #[test]
    fn a_hidden_file_is_masked_with_dev_null_and_a_symlink_at_its_target() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().canonicalize().unwrap();
        let home = base.join("home");
        let runner = home.join("vktr");
        let worktree = home.join("work");
        let cookie = home.join(".Xauthority");
        let linked_target = base.join("run/xauth_abc");
        let linked = home.join("xauth-link");
        for dir in [&runner, &worktree, linked_target.parent().unwrap()] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(&cookie, "cookie").unwrap();
        std::fs::write(&linked_target, "cookie").unwrap();
        std::os::unix::fs::symlink(&linked_target, &linked).unwrap();
        let policy = Policy {
            writable: vec![worktree.clone()],
            readable: Vec::new(),
            hidden: vec![runner.clone(), cookie.clone(), linked],
            memory_max_bytes: None,
            allow_network: true,
        };
        let wrapped = Bwrap {
            unit_prefix: "vekktor-test".into(),
        }
        .wrap(Path::new("true"), &[], &worktree, &policy)
        .unwrap();
        let args: Vec<String> = wrapped
            .args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let position = |window: &[&str]| {
            args.windows(window.len())
                .position(|w| w == window)
                .unwrap_or_else(|| panic!("missing {window:?} in {args:?}"))
        };
        let hide_dir = position(&["--tmpfs", runner.to_str().unwrap()]);
        let mask_cookie = position(&["--ro-bind", "/dev/null", cookie.to_str().unwrap()]);
        let mask_linked = position(&["--ro-bind", "/dev/null", linked_target.to_str().unwrap()]);
        let bind = position(&[
            "--bind",
            worktree.to_str().unwrap(),
            worktree.to_str().unwrap(),
        ]);
        assert!(
            hide_dir < bind && mask_cookie < bind && mask_linked < bind,
            "hides come before binds at equal depth"
        );
    }

    #[test]
    fn x_cookies_are_home_xauthority_and_the_absolute_xauthority_path() {
        assert_eq!(
            x_cookies(
                Some("/home/u".into()),
                Some("/run/user/1000/xauth_X".into())
            ),
            [
                PathBuf::from("/home/u/.Xauthority"),
                PathBuf::from("/run/user/1000/xauth_X")
            ]
        );
        assert_eq!(
            x_cookies(Some("/home/u".into()), Some("relative".into())),
            [PathBuf::from("/home/u/.Xauthority")]
        );
        assert_eq!(x_cookies(None, Some("".into())), Vec::<PathBuf>::new());
    }
}
