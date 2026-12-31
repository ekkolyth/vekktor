use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub(crate) fn user_home() -> PathBuf {
    crate::git::resolved(&platform::user_home().unwrap_or_default())
}

pub const HOME_FLAG: &str = "--home";
const DATABASE_FILE: &str = "vekktor.sqlite";
const DATABASE_PARAMETERS: &str = "mode=rwc&journal_mode=wal&busy_timeout=5000";

/// The daemon's database URL for the runner home `home`. Off Windows it is relative, and the
/// framework resolves it against the runner home (`APP_BASE_PATH`); see `sqlite_url` for Windows.
pub fn database_url(home: &Path) -> String {
    if cfg!(windows) {
        sqlite_url(&home.join(DATABASE_FILE), DATABASE_PARAMETERS)
    } else {
        format!("sqlite://{DATABASE_FILE}?{DATABASE_PARAMETERS}")
    }
}

/// `sqlite://<file>?<parameters>` for an absolute `file`.
///
/// On Windows the path goes in with forward slashes. sqlx-sqlite 0.9 turns the file name back into
/// a URL when the database boots and panics on `C:\...`, which parses as host `C` with an invalid
/// port; `C:/...` parses (as an empty port), and Windows accepts `/` in paths. That is also why
/// Windows never gets a relative URL: the framework would join it onto the backslashed home.
pub fn sqlite_url(file: &Path, parameters: &str) -> String {
    let file = file.to_string_lossy();
    let file = if cfg!(windows) {
        file.replace('\\', "/")
    } else {
        file.into_owned()
    };
    format!("sqlite://{file}?{parameters}")
}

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

// strips `--home <dir>` and `--home=<dir>` before Laravel's parser sees the arguments; nothing
// after `--` is an option, so it passes through untouched
pub fn take_home_flag(arguments: Vec<OsString>) -> Result<HomeArgs, HomeFlagError> {
    let inline_prefix = format!("{HOME_FLAG}=");
    let mut home = None;
    let mut kept = Vec::with_capacity(arguments.len());
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        if argument == "--" {
            kept.push(argument);
            kept.extend(arguments.by_ref());
        } else if argument == HOME_FLAG {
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
    fn arguments_after_a_double_dash_pass_through() {
        let split = take_home_flag(arguments([
            "vekktord",
            "--home=/x",
            "run",
            "--",
            "--home",
            "/y",
        ]))
        .unwrap();
        assert_eq!(split.home, Some(PathBuf::from("/x")));
        assert_eq!(
            split.arguments,
            arguments(["vekktord", "run", "--", "--home", "/y"])
        );
    }

    #[test]
    fn arguments_without_the_flag_pass_through() {
        let split = take_home_flag(arguments(["vekktord", "queue:work"])).unwrap();
        assert_eq!(split.home, None);
        assert_eq!(split.arguments, arguments(["vekktord", "queue:work"]));
    }
}
