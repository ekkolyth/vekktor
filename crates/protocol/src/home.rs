use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub const HOME_ENV: &str = "VKTR_HOME";
/// Names a `vekktord` for `vktr launch` and `vktr pair` to run instead of the one
/// `vktr install` placed in the home. The desktop app sets it to the daemon packaged with it.
pub const DAEMON_ENV: &str = "VKTR_DAEMON";
const DEFAULT_FOLDER: &str = ".vktr";
/// The pid file `vekktord run` writes in the home folder; `vktr` reads it.
pub const PID_FILE: &str = "vekktord.pid";
/// The port file `vekktord run` writes in the home folder; `vktr` reads it.
pub const PORT_FILE: &str = "vekktord.port";

// flag, else `VKTR_HOME`, else `~/.vktr`
pub fn resolve(flag: Option<PathBuf>, env: Option<OsString>) -> PathBuf {
    if let Some(flag) = flag {
        return flag;
    }
    if let Some(env) = env.filter(|value| !value.is_empty()) {
        return PathBuf::from(env);
    }
    platform::user_home()
        .unwrap_or_default()
        .join(DEFAULT_FOLDER)
}

pub fn installed_daemon(home: &Path) -> PathBuf {
    home.join("bin").join(platform::exe_name("vekktord"))
}

/// a stale pid can name another program or the new runner itself after a restart
pub fn live_daemon_pid(home: &Path, daemon: &Path) -> Option<i32> {
    let pid = std::fs::read_to_string(home.join(PID_FILE))
        .ok()?
        .trim()
        .parse::<i32>()
        .ok()?;
    let id = u32::try_from(pid).ok()?;
    if id == std::process::id() || !platform::alive(id) {
        return None;
    }
    let running = platform::executable(id)?;
    let packaged = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(platform::exe_name("vekktord"))));
    let configured = std::env::var_os(DAEMON_ENV).map(PathBuf::from);
    [
        Some(daemon),
        Some(installed_daemon(home).as_path()),
        packaged.as_deref(),
        configured.as_deref(),
    ]
    .into_iter()
    .flatten()
    .filter_map(|path| platform::canonicalize(path).ok())
    .any(|known| known == running)
    .then_some(pid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_wins_over_env() {
        let home = resolve(
            Some(PathBuf::from("/from/flag")),
            Some(OsString::from("/from/env")),
        );
        assert_eq!(home, PathBuf::from("/from/flag"));
    }

    #[test]
    fn env_is_used_without_a_flag() {
        let home = resolve(None, Some(OsString::from("/from/env")));
        assert_eq!(home, PathBuf::from("/from/env"));
    }

    #[test]
    fn empty_env_falls_back_to_the_default() {
        assert_eq!(resolve(None, Some(OsString::new())), resolve(None, None));
    }

    #[test]
    fn default_is_dot_vktr_in_the_user_home() {
        let user_home = platform::user_home().expect("the home folder is known");
        assert_eq!(resolve(None, None), user_home.join(".vktr"));
    }
}
