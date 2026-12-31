use crate::Policy;
use std::{collections::BTreeMap, path::Path};

fn profile(policy: &Policy, home: &Path) -> anyhow::Result<String> {
    let mut rules = BTreeMap::from([(":root".to_owned(), "read")]);
    for (paths, access) in [
        (&policy.hidden, "deny"),
        (&policy.writable, "write"),
        (&policy.readable, "read"),
    ] {
        for path in paths {
            anyhow::ensure!(path.is_absolute(), "Expected an absolute sandbox path");
            let resolved = match platform::canonicalize(path) {
                Ok(path) => path,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            anyhow::ensure!(
                access == "deny" || resolved == *path,
                "Refusing a redirected sandbox path"
            );
            let key = resolved
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("Non-Unicode sandbox path"))?;
            anyhow::ensure!(
                !key.contains(['*', '?', '[', ']']),
                "A sandbox path cannot contain a glob"
            );
            rules.insert(key.to_owned(), access);
        }
    }
    rules.insert(
        home.to_str()
            .ok_or_else(|| anyhow::anyhow!("Invalid sandbox home"))?
            .to_owned(),
        "deny",
    );
    let files = rules
        .into_iter()
        .map(|(path, access)| format!("{}=\"{access}\"", serde_json::Value::from(path)))
        .collect::<Vec<_>>()
        .join(",");
    Ok(format!(
        "permissions={{vekktor={{filesystem={{{files}}},network={{enabled={}}}}}}}",
        policy.allow_network
    ))
}

#[cfg(windows)]
pub(crate) struct Windows;

#[cfg(windows)]
impl crate::Sandbox for Windows {
    fn wrap(
        &self,
        program: &Path,
        args: &[std::ffi::OsString],
        cwd: &Path,
        policy: &Policy,
    ) -> anyhow::Result<crate::WrappedCommand> {
        use std::ffi::OsString;
        let home = home()?;
        anyhow::ensure!(
            home.join("ready").is_file(),
            "Set up the Windows sandbox with vktr sandbox-setup before running local commands."
        );
        let host = std::env::current_exe()?.with_file_name("vktr.exe");
        anyhow::ensure!(
            host.is_file(),
            "Missing the packaged vktr.exe sandbox launcher"
        );
        let binary = if program.is_absolute() {
            program.to_owned()
        } else {
            anyhow::ensure!(
                program.components().count() == 1,
                "Expected a program name or absolute path"
            );
            let name = program
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("Invalid program name"))?;
            let local = platform::user_home()
                .map(|p| p.join(".local/bin/claude.exe"))
                .filter(|p| name == "claude" && p.is_file());
            local
                .or_else(|| platform::find_in_path(name))
                .ok_or_else(|| anyhow::anyhow!("{name} not found"))?
        };
        let mut words: Vec<OsString> = vec![
            "__sandbox".into(),
            "-c".into(),
            profile(policy, &home)?.into(),
            "-c".into(),
            "windows.sandbox=\"elevated\"".into(),
            "-c".into(),
            "features.prefer_mxc=false".into(),
            "-c".into(),
            "shell_environment_policy.ignore_default_excludes=true".into(),
            "sandbox".into(),
            "--permission-profile".into(),
            "vekktor".into(),
            "-C".into(),
            cwd.into(),
            "--".into(),
            binary.into(),
        ];
        words.extend_from_slice(args);
        Ok(crate::WrappedCommand {
            program: host,
            args: words,
            ..Default::default()
        })
    }
}
#[cfg(windows)]
pub fn home() -> anyhow::Result<std::path::PathBuf> {
    let base =
        std::env::var_os("LOCALAPPDATA").ok_or_else(|| anyhow::anyhow!("Missing LOCALAPPDATA"))?;
    let home = std::path::PathBuf::from(base)
        .join("Vekktor")
        .join("sandbox");
    anyhow::ensure!(home.is_absolute(), "Invalid Windows local data directory");
    Ok(home)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn profile_enforces_file_and_network_rules() {
        let root = tempfile::tempdir().unwrap();
        let dir = platform::canonicalize(root.path()).unwrap();
        let write = dir.join("a.b");
        let read = write.join("read only");
        std::fs::create_dir_all(&read).unwrap();
        let mut policy = Policy {
            hidden: vec![dir.clone()],
            writable: vec![write.clone(), read.clone()],
            readable: vec![read.clone()],
            ..Default::default()
        };
        let config = profile(&policy, &dir.join("state")).unwrap();
        let parsed = toml::from_str::<toml::Value>(&config).unwrap();
        let rules = &parsed["permissions"]["vekktor"]["filesystem"];
        assert_eq!(rules[dir.to_str().unwrap()].as_str(), Some("deny"));
        assert_eq!(rules[write.to_str().unwrap()].as_str(), Some("write"));
        assert_eq!(rules[read.to_str().unwrap()].as_str(), Some("read"));
        assert!(
            !parsed["permissions"]["vekktor"]["network"]["enabled"]
                .as_bool()
                .unwrap()
        );
        policy.allow_network = true;
        assert!(profile(&policy, &dir).unwrap().contains("enabled=true"));
        policy.memory_max_bytes = Some(1024);
        assert!(profile(&policy, &dir).is_ok());
    }
}
