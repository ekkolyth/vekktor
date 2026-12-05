use std::ffi::OsString;
use std::path::PathBuf;

pub const HOME_FLAG: &str = "--home";
pub const HOME_ENV: &str = "VKTR_HOME";
pub const DATABASE_URL: &str =
    "sqlite://vekktor.sqlite?mode=rwc&journal_mode=wal&busy_timeout=5000";
const DEFAULT_FOLDER: &str = ".vktr";

#[derive(Debug)]
pub struct HomeArgs {
    pub home: Option<PathBuf>,
    pub arguments: Vec<OsString>,
}

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum HomeFlagError {
    #[error("--home needs a directory")]
    MissingValue,
}

// flag, else `VKTR_HOME`, else `~/.vktr`
pub fn resolve(flag: Option<PathBuf>, env: Option<OsString>) -> PathBuf {
    if let Some(flag) = flag {
        return flag;
    }
    if let Some(env) = env.filter(|value| !value.is_empty()) {
        return PathBuf::from(env);
    }
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(DEFAULT_FOLDER)
}

// strips `--home <dir>` and `--home=<dir>` before Laravel's parser sees the arguments
pub fn take_home_flag(arguments: Vec<OsString>) -> Result<HomeArgs, HomeFlagError> {
    let inline_prefix = format!("{HOME_FLAG}=");
    let mut home = None;
    let mut kept = Vec::with_capacity(arguments.len());
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        if argument == HOME_FLAG {
            let value = arguments
                .next()
                .filter(|value| !value.is_empty())
                .ok_or(HomeFlagError::MissingValue)?;
            home = Some(PathBuf::from(value));
        } else if let Some(value) = argument
            .to_str()
            .and_then(|text| text.strip_prefix(&inline_prefix))
        {
            if value.is_empty() {
                return Err(HomeFlagError::MissingValue);
            }
            home = Some(PathBuf::from(value));
        } else {
            kept.push(argument);
        }
    }
    Ok(HomeArgs {
        home,
        arguments: kept,
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::PathBuf;

    use super::*;

    fn arguments<const N: usize>(values: [&str; N]) -> Vec<OsString> {
        values.into_iter().map(OsString::from).collect()
    }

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
        let user_home = PathBuf::from(std::env::var_os("HOME").expect("HOME is set"));
        assert_eq!(resolve(None, None), user_home.join(".vktr"));
    }

    #[test]
    fn separate_flag_value_is_removed() {
        let split = take_home_flag(arguments([
            "vekktord", "--home", "/x", "migrate", "--force",
        ]))
        .unwrap();
        assert_eq!(split.home, Some(PathBuf::from("/x")));
        assert_eq!(
            split.arguments,
            arguments(["vekktord", "migrate", "--force"])
        );
    }

    #[test]
    fn inline_flag_value_is_removed() {
        let split = take_home_flag(arguments(["vekktord", "serve", "--home=/x"])).unwrap();
        assert_eq!(split.home, Some(PathBuf::from("/x")));
        assert_eq!(split.arguments, arguments(["vekktord", "serve"]));
    }

    #[test]
    fn flag_without_value_is_an_error() {
        assert_eq!(
            take_home_flag(arguments(["vekktord", "--home"])).unwrap_err(),
            HomeFlagError::MissingValue
        );
    }

    #[test]
    fn flag_with_empty_value_is_an_error() {
        assert_eq!(
            take_home_flag(arguments(["vekktord", "--home", ""])).unwrap_err(),
            HomeFlagError::MissingValue
        );
        assert_eq!(
            take_home_flag(arguments(["vekktord", "--home="])).unwrap_err(),
            HomeFlagError::MissingValue
        );
    }

    #[test]
    fn arguments_without_the_flag_pass_through() {
        let split = take_home_flag(arguments(["vekktord", "queue:work"])).unwrap();
        assert_eq!(split.home, None);
        assert_eq!(split.arguments, arguments(["vekktord", "queue:work"]));
    }
}
