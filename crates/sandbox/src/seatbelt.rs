// Policy text and composition adapted from openai/codex (Apache-2.0), codex-rs/sandboxing at 30a9e69e; see LICENSE-APACHE-CODEX.
use crate::{Policy, Sandbox, WrappedCommand, exact_existing_paths, existing_paths};
use std::{
    ffi::OsString,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

const BASE_POLICY: &str = include_str!("seatbelt_base_policy.sbpl");
const NETWORK_POLICY: &str = include_str!("seatbelt_network_policy.sbpl");
const PREFERENCES_POLICY: &str = include_str!("seatbelt_preferences_policy.sbpl");
// System libcurl needs this service for TLS.
const TLS_TRUST_POLICY: &str =
    "(allow mach-lookup (global-name \"com.apple.TrustEvaluationAgent\"))\n";

pub(crate) struct Seatbelt {
    pub(crate) temp_root: PathBuf,
}

impl Sandbox for Seatbelt {
    /// `sandbox-exec` cannot change directory, so `cwd` is not part of the
    /// argv: the caller starts the command in it.
    fn wrap(
        &self,
        program: &Path,
        args: &[OsString],
        _cwd: &Path,
        policy: &Policy,
    ) -> anyhow::Result<WrappedCommand> {
        // `env` would read a leading dash as an option and `NAME=value` as an assignment
        let program_text = program.to_string_lossy();
        anyhow::ensure!(
            !program_text.starts_with('-') && !program_text.contains('='),
            "Sandboxed program must not start with a dash or contain an equals sign: {}",
            program.display()
        );
        let private = create_private_dir(&self.temp_root)?;
        match command_args(program, args, policy, &private) {
            Ok(args) => Ok(WrappedCommand {
                program: PathBuf::from("/usr/bin/sandbox-exec"),
                args,
                env_remove: Vec::new(),
                temp_dir: Some(private),
            }),
            Err(error) => {
                // Best effort: the profile error is the one worth reporting.
                let _ = std::fs::remove_dir_all(&private);
                Err(error)
            }
        }
    }
}

/// The shared `temp_root` is hidden and not writable, so sandboxed processes cannot read or write
/// each other's temp files.
fn create_private_dir(temp_root: &Path) -> anyhow::Result<PathBuf> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(temp_root)?;
    let private = temp_root.canonicalize()?.join(format!(
        "vekktor-{}",
        ulid::Ulid::new().to_string().to_lowercase()
    ));
    std::fs::DirBuilder::new().mode(0o700).create(&private)?;
    Ok(private)
}

/// One path the profile mentions, with the `-D` parameter that carries it.
struct Rule {
    path: PathBuf,
    kind: RuleKind,
    param: String,
}

// Declaration order is the tie-break at equal depth: hide, then write, then read.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum RuleKind {
    Hide,
    Write,
    Read,
}

fn command_args(
    program: &Path,
    args: &[OsString],
    policy: &Policy,
    private: &Path,
) -> anyhow::Result<Vec<OsString>> {
    let mut hidden = existing_paths(&policy.hidden)?;
    hidden.extend(private.parent().map(Path::to_path_buf));
    let readable = exact_existing_paths(&policy.readable)?;
    let mut writable = exact_existing_paths(&policy.writable)?;
    writable.push(private.to_path_buf());

    let mut params: Vec<(String, PathBuf)> = Vec::new();
    let mut rules: Vec<Rule> = Vec::new();

    // Codex's read rule, with READABLE_ROOT_0 as the filesystem root. A later
    // rule overrides an earlier one in SBPL, which is how `readable` re-exposes a path.
    let mut sections = vec![BASE_POLICY.to_string()];
    if hidden.is_empty() {
        sections.push("(allow file-read*)".to_string());
    } else {
        params.push(("READABLE_ROOT_0".into(), PathBuf::from("/")));
        let mut required = vec![r#"(subpath (param "READABLE_ROOT_0"))"#.to_string()];
        for (index, path) in hidden.iter().enumerate() {
            let param = format!("READABLE_ROOT_0_EXCLUDED_{index}");
            required.push(format!(r#"(require-not (literal (param "{param}")))"#));
            required.push(format!(r#"(require-not (subpath (param "{param}")))"#));
            params.push((param.clone(), path.clone()));
            rules.push(Rule {
                path: path.clone(),
                kind: RuleKind::Hide,
                param,
            });
        }
        sections.push(format!(
            "(allow file-read* (require-all {}))",
            required.join(" ")
        ));
    }
    for (index, path) in readable.iter().enumerate() {
        let param = format!("READABLE_ROOT_{}", index + 1);
        sections.push(format!(r#"(allow file-read* (subpath (param "{param}")))"#));
        params.push((param.clone(), path.clone()));
        rules.push(Rule {
            path: path.clone(),
            kind: RuleKind::Read,
            param,
        });
    }

    let mut writable_filters = Vec::new();
    let mut unlink_denies = Vec::new();
    for (index, path) in writable.iter().enumerate() {
        let param = format!("WRITABLE_ROOT_{index}");
        writable_filters.push(format!(r#"(subpath (param "{param}"))"#));
        // A sandboxed process must not replace the directory the next policy is built from.
        unlink_denies.push(format!(
            r#"(deny file-write-unlink (require-all (literal (param "{param}")) (vnode-type DIRECTORY)))"#
        ));
        params.push((param.clone(), path.clone()));
        rules.push(Rule {
            path: path.clone(),
            kind: RuleKind::Write,
            param,
        });
    }
    let writable_filters = writable_filters.join(" ");
    sections.push(format!("(allow file-write* {writable_filters})"));
    // A writable root inside a hidden subtree, such as a worktree under the home, stays readable.
    sections.push(format!("(allow file-read* {writable_filters})"));
    sections.extend(unlink_denies);
    for (index, path) in readable
        .iter()
        .filter(|path| writable.iter().any(|root| path.starts_with(root)))
        .enumerate()
    {
        let param = format!("READONLY_{index}");
        sections.push(format!(r#"(deny file-write* (subpath (param "{param}")))"#));
        params.push((param, path.clone()));
    }
    sections.extend(precedence_overrides(&rules));
    // Tools stat each folder above the path they work in (git's leading-directory walk for
    // `worktree add`, `mkdir -p`), and a hidden subtree fails that with EPERM. Bwrap leaves the
    // mount points above an allowed path visible; this is the same, as `stat` on the exact
    // folders and nothing else, so a hidden folder still can't be listed or read.
    let allowed: Vec<&Path> = writable
        .iter()
        .chain(readable.iter())
        .map(PathBuf::as_path)
        .collect();
    let ancestors = hidden_ancestors(&allowed, &hidden);
    if !ancestors.is_empty() {
        let mut literals = Vec::new();
        for (index, path) in ancestors.into_iter().enumerate() {
            let param = format!("HIDDEN_ANCESTOR_{index}");
            literals.push(format!(r#"(literal (param "{param}"))"#));
            params.push((param, path));
        }
        sections.push(format!("(allow file-read-metadata {})", literals.join(" ")));
    }

    if policy.allow_network {
        sections.push(format!(
            "(allow network-outbound)\n(allow network-inbound)\n{NETWORK_POLICY}{TLS_TRUST_POLICY}"
        ));
    }
    sections.push(PREFERENCES_POLICY.to_string());
    sections.push(r#"(deny mach-lookup (xpc-service-name-prefix ""))"#.to_string());
    // These fcntls modify files through read-only descriptors and bypass file-write*.
    sections.push("(deny system-fcntl (fcntl-command 80 110))".to_string());

    let mut argv: Vec<OsString> = vec!["-p".into(), sections.join("\n").into()];
    for (key, path) in params {
        let mut definition = OsString::from(format!("-D{key}="));
        definition.push(path);
        argv.push(definition);
    }
    let mut tmpdir = OsString::from("TMPDIR=");
    tmpdir.push(private);
    tmpdir.push("/");
    argv.extend(
        [
            "--",
            "/usr/bin/env",
            "-u",
            "XDG_RUNTIME_DIR",
            "-u",
            "DBUS_SESSION_BUS_ADDRESS",
        ]
        .map(OsString::from),
    );
    argv.push(tmpdir);
    argv.push(program.as_os_str().to_owned());
    argv.extend(args.iter().cloned());
    Ok(argv)
}

/// The folders above each allowed path that a hidden path covers, from the hidden path itself
/// down to the allowed path's parent, without repeats.
fn hidden_ancestors(allowed: &[&Path], hidden: &[PathBuf]) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    for path in allowed {
        for ancestor in path.ancestors().skip(1) {
            let covered = hidden.iter().any(|hide| ancestor.starts_with(hide));
            if covered && !found.iter().any(|seen| seen == ancestor) {
                found.push(ancestor.to_path_buf());
            }
        }
    }
    found.sort();
    found
}

/// The rules above let a later allow override an earlier hide, which is wrong
/// when the hidden path is deeper than the allowed one. For each such hidden
/// path, replay every rule at or under it in precedence order (deeper path
/// wins, at equal depth read beats write beats hide).
fn precedence_overrides(rules: &[Rule]) -> Vec<String> {
    let nested_hides: Vec<&Path> = rules
        .iter()
        .filter(|rule| rule.kind == RuleKind::Hide)
        .filter(|hide| {
            rules.iter().any(|allow| {
                allow.kind != RuleKind::Hide
                    && hide.path != allow.path
                    && hide.path.starts_with(&allow.path)
            })
        })
        .map(|hide| hide.path.as_path())
        .collect();
    if nested_hides.is_empty() {
        return Vec::new();
    }
    let mut replay: Vec<&Rule> = rules
        .iter()
        .filter(|rule| nested_hides.iter().any(|hide| rule.path.starts_with(hide)))
        .collect();
    replay.sort_by_key(|rule| (rule.path.components().count(), rule.kind));
    replay
        .into_iter()
        .map(|Rule { kind, param, .. }| match kind {
            RuleKind::Hide => format!(r#"(deny file-read* file-write* (subpath (param "{param}")))"#),
            RuleKind::Write => format!(r#"(allow file-read* file-write* (subpath (param "{param}")))"#),
            RuleKind::Read => format!(
                "(allow file-read* (subpath (param \"{param}\")))\n(deny file-write* (subpath (param \"{param}\")))"
            ),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_denies_hidden_reads_and_limits_writes() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let home = base.join("vktr");
        let worktree = home.join("worktrees/W");
        let secrets = home.join("secrets/T");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(&secrets).unwrap();
        std::fs::create_dir_all(base.join("tmp")).unwrap();
        let policy = Policy {
            writable: vec![worktree.clone()],
            readable: vec![secrets],
            hidden: vec![home.clone()],
            memory_max_bytes: None,
            allow_network: true,
        };
        let wrapped = Seatbelt {
            temp_root: base.join("tmp"),
        }
        .wrap(
            Path::new("sh"),
            &["-c".into(), "true".into()],
            &worktree,
            &policy,
        )
        .unwrap();
        let private = wrapped
            .temp_dir
            .clone()
            .expect("a private temp dir per process");
        assert!(private.starts_with(base.join("tmp")) && private.is_dir());
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&private).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(wrapped.program, PathBuf::from("/usr/bin/sandbox-exec"));
        let args: Vec<String> = wrapped
            .args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args[0], "-p");
        let profile = &args[1];
        assert!(profile.starts_with("(version 1)"));
        assert!(profile.contains("(allow file-read* (require-all (subpath (param \"READABLE_ROOT_0\")) (require-not (literal (param \"READABLE_ROOT_0_EXCLUDED_0\"))) (require-not (subpath (param \"READABLE_ROOT_0_EXCLUDED_0\"))) (require-not (literal (param \"READABLE_ROOT_0_EXCLUDED_1\"))) (require-not (subpath (param \"READABLE_ROOT_0_EXCLUDED_1\")))))"));
        assert!(profile.contains("(allow file-read* (subpath (param \"READABLE_ROOT_1\")))"));
        assert!(profile.contains("(allow file-write* (subpath (param \"WRITABLE_ROOT_0\")) (subpath (param \"WRITABLE_ROOT_1\")))"));
        assert!(profile.contains("(allow file-read* (subpath (param \"WRITABLE_ROOT_0\")) (subpath (param \"WRITABLE_ROOT_1\")))"), "a worktree under the hidden home stays readable");
        assert!(profile.contains("(allow network-outbound)\n(allow network-inbound)\n"));
        assert!(profile.contains("(deny system-fcntl (fcntl-command 80 110))"));
        assert!(args.contains(&"-DREADABLE_ROOT_0=/".to_string()));
        assert!(args.contains(&format!("-DREADABLE_ROOT_0_EXCLUDED_0={}", home.display())));
        assert!(args.contains(&format!(
            "-DREADABLE_ROOT_0_EXCLUDED_1={}",
            base.join("tmp").display()
        )));
        assert!(args.contains(&format!("-DWRITABLE_ROOT_0={}", worktree.display())));
        assert!(args.contains(&format!("-DWRITABLE_ROOT_1={}", private.display())));
        assert!(profile.contains("(allow file-read-metadata (literal (param \"HIDDEN_ANCESTOR_0\")) (literal (param \"HIDDEN_ANCESTOR_1\")) (literal (param \"HIDDEN_ANCESTOR_2\")) (literal (param \"HIDDEN_ANCESTOR_3\")))"), "the folders above an allowed path inside a hidden one can be stat'ed");
        let mut ancestors: Vec<String> = args
            .iter()
            .filter_map(|arg| arg.strip_prefix("-DHIDDEN_ANCESTOR_"))
            .map(|arg| arg.split_once('=').unwrap().1.to_owned())
            .collect();
        ancestors.sort();
        let mut expected = vec![
            home.display().to_string(),
            home.join("secrets").display().to_string(),
            home.join("worktrees").display().to_string(),
            base.join("tmp").display().to_string(),
        ];
        expected.sort();
        expected.dedup();
        // the temp root is hidden too, and the private dir under it is writable
        assert_eq!(ancestors.len(), 4, "{ancestors:?}");
        assert_eq!(ancestors, expected);
        let dashdash = args.iter().position(|a| a == "--").unwrap();
        let tmpdir = format!("TMPDIR={}/", private.display());
        assert_eq!(
            &args[dashdash + 1..],
            [
                "/usr/bin/env",
                "-u",
                "XDG_RUNTIME_DIR",
                "-u",
                "DBUS_SESSION_BUS_ADDRESS",
                tmpdir.as_str(),
                "sh",
                "-c",
                "true"
            ]
        );
        assert!(wrapped.env_remove.is_empty());
        let second = Seatbelt {
            temp_root: base.join("tmp"),
        }
        .wrap(Path::new("sh"), &[], &worktree, &policy)
        .unwrap();
        assert_ne!(
            second.temp_dir, wrapped.temp_dir,
            "each wrapped process gets its own temp dir"
        );
    }

    #[test]
    fn other_processes_private_temp_dirs_are_hidden() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let worktree = base.join("worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        let temp_root = base.join("tmp");
        let seatbelt = Seatbelt {
            temp_root: temp_root.clone(),
        };
        let policy = Policy {
            writable: vec![worktree.clone()],
            readable: Vec::new(),
            hidden: Vec::new(),
            memory_max_bytes: None,
            allow_network: false,
        };

        let other = seatbelt
            .wrap(Path::new("sh"), &[], &worktree, &policy)
            .unwrap();
        let wrapped = seatbelt
            .wrap(Path::new("sh"), &[], &worktree, &policy)
            .unwrap();

        let args: Vec<String> = wrapped
            .args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(!args[1].contains("(allow file-read*)\n"));
        assert!(args.contains(&format!(
            "-DREADABLE_ROOT_0_EXCLUDED_0={}",
            temp_root.display()
        )));
        let private = wrapped.temp_dir.unwrap();
        assert!(args.contains(&format!("-DWRITABLE_ROOT_1={}", private.display())));
        assert_ne!(Some(private), other.temp_dir);
    }

    #[test]
    fn a_hidden_path_inside_an_allowed_one_is_denied_after_it() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let home = base.join("vktr");
        let kept = home.join("kept");
        let private_inside_kept = kept.join("private");
        std::fs::create_dir_all(&private_inside_kept).unwrap();
        std::fs::create_dir_all(base.join("tmp")).unwrap();
        let policy = Policy {
            readable: vec![kept],
            hidden: vec![home, private_inside_kept],
            ..Policy::default()
        };
        let wrapped = Seatbelt {
            temp_root: base.join("tmp"),
        }
        .wrap(Path::new("sh"), &[], &base, &policy)
        .unwrap();
        let profile = wrapped.args[1].to_string_lossy().into_owned();
        let allow = profile
            .find("(allow file-read* (subpath (param \"READABLE_ROOT_1\")))")
            .unwrap();
        let deny = profile
            .rfind("(deny file-read* file-write* (subpath (param \"READABLE_ROOT_0_EXCLUDED_1\")))")
            .unwrap();
        assert!(
            allow < deny,
            "the deeper hidden path is denied after the allow that covers it"
        );
    }

    #[test]
    fn a_bad_program_leaves_no_temp_dir_behind() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(base.join("tmp")).unwrap();
        let policy = Policy {
            hidden: vec![PathBuf::from("relative")],
            ..Policy::default()
        };
        let result = Seatbelt {
            temp_root: base.join("tmp"),
        }
        .wrap(Path::new("sh"), &[], &base, &policy);
        assert!(result.is_err());
        assert_eq!(std::fs::read_dir(base.join("tmp")).unwrap().count(), 0);
        let result = Seatbelt {
            temp_root: base.join("tmp"),
        }
        .wrap(Path::new("-sh"), &[], &base, &Policy::default());
        assert!(result.is_err());
    }
}
