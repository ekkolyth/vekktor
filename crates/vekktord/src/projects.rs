use std::path::{Component, Path};

use crate::errors::ApiError;
use crate::git;

pub const LETTERS_ONLY: &str = "Project keys are letters only";
pub const KEY_TAKEN: &str = "Project key already exists";
pub const KEY_LENGTH: &str = "Project keys are 2-10 letters";
pub const NAME_LENGTH: &str = "Project name must be 1-80 characters";
pub const BLANK_SETUP_COMMAND: &str = "Setup commands can't be blank.";
pub const BAD_ENV_GLOB: &str = "Env file patterns must be paths inside the project folder.";
pub const RELATIVE_PATH: &str = "Enter the full path to the project folder.";
pub const MISSING_FOLDER: &str = "That folder doesn't exist on this runner.";
pub const NOT_A_REPOSITORY: &str = "That folder isn't the top of a Git repository.";
const KEY_LENGTHS: std::ops::RangeInclusive<usize> = 2..=10;
const NAME_MAX: usize = 80;
const ORIGIN_PREFIX: &str = "refs/remotes/origin/";

fn invalid(message: &str) -> ApiError {
    ApiError::Invalid(message.to_owned())
}

pub fn project_key(input: &str) -> Result<String, ApiError> {
    if input.is_empty()
        || !input
            .chars()
            .all(|character| character.is_ascii_alphabetic())
    {
        return Err(invalid(LETTERS_ONLY));
    }
    if !KEY_LENGTHS.contains(&input.len()) {
        return Err(invalid(KEY_LENGTH));
    }
    Ok(input.to_ascii_uppercase())
}

pub fn project_name(input: &str) -> Result<String, ApiError> {
    let name = input.trim();
    if name.is_empty() || name.chars().count() > NAME_MAX {
        return Err(invalid(NAME_LENGTH));
    }
    Ok(name.to_owned())
}

pub fn setup_commands(input: &[String]) -> Result<Vec<String>, ApiError> {
    input
        .iter()
        .map(|command| match command.trim() {
            "" => Err(invalid(BLANK_SETUP_COMMAND)),
            command => Ok(command.to_owned()),
        })
        .collect()
}

pub fn env_globs(input: &[String]) -> Result<Vec<String>, ApiError> {
    input
        .iter()
        .map(|glob| {
            let glob = glob.trim();
            let inside = !glob.is_empty()
                && Path::new(glob)
                    .components()
                    .all(|component| matches!(component, Component::Normal(_)));
            if inside {
                Ok(glob.to_owned())
            } else {
                Err(invalid(BAD_ENV_GLOB))
            }
        })
        .collect()
}

pub struct Repository {
    pub path: String,
    pub default_branch: Option<String>,
}

/// The canonical repository root at `path` and its remote default or local branch.
pub async fn repository(path: &str) -> Result<Repository, ApiError> {
    if !Path::new(path).is_absolute() {
        return Err(invalid(RELATIVE_PATH));
    }
    let canonical = platform::canonicalize(path).map_err(|_| invalid(MISSING_FOLDER))?;
    if !canonical.is_dir() {
        return Err(invalid(MISSING_FOLDER));
    }
    let top_level = git::git(&canonical, &["rev-parse", "--show-toplevel"])
        .await
        .map_err(|_| invalid(NOT_A_REPOSITORY))?;
    if Path::new(&top_level) != canonical {
        return Err(invalid(NOT_A_REPOSITORY));
    }
    let default_branch =
        match git::git(&canonical, &["symbolic-ref", "refs/remotes/origin/HEAD"]).await {
            Ok(head) => head.strip_prefix(ORIGIN_PREFIX).map(str::to_owned),
            Err(_)
                if git::git(&canonical, &["rev-parse", "--verify", "HEAD"])
                    .await
                    .is_err() =>
            {
                None
            }
            Err(_) => git::git(&canonical, &["symbolic-ref", "--quiet", "--short", "HEAD"])
                .await
                .ok(),
        };
    Ok(Repository {
        path: canonical.to_string_lossy().into_owned(),
        default_branch,
    })
}

pub async fn branches(path: &Path) -> Result<Vec<String>, ApiError> {
    let rows = git::git(
        path,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/heads",
            "refs/remotes/origin",
        ],
    )
    .await
    .map_err(|e| invalid(&e.message))?;
    Ok(rows
        .lines()
        .filter_map(|r| {
            r.strip_prefix("refs/heads/")
                .or_else(|| r.strip_prefix("refs/remotes/"))
        })
        .filter(|r| *r != "origin/HEAD")
        .map(str::to_owned)
        .collect())
}

pub async fn clone_to(url: &str, path: &str) -> Result<(), ApiError> {
    let target = Path::new(path);
    if !target.is_absolute() {
        return Err(invalid(RELATIVE_PATH));
    }
    if !(url.starts_with("https://") || url.starts_with("ssh://") || url.starts_with("git@"))
        || url.contains(char::is_whitespace)
        || url.contains(char::is_control)
        || url.contains(['?', '#'])
        || url
            .strip_prefix("https://")
            .is_some_and(|u| u.split('/').next().is_some_and(|host| host.contains('@')))
    {
        return Err(invalid(
            "Enter an HTTPS or SSH Git URL without embedded credentials.",
        ));
    }
    tokio::fs::create_dir(target)
        .await
        .map_err(|_| invalid("Choose a new folder in an existing directory."))?;
    let resolved = platform::canonicalize(target).map_err(|_| invalid(MISSING_FOLDER))?;
    if let Err(error) = git::git_sandboxed(
        &resolved,
        &["clone", "--", url, "."],
        git::NETWORK_TIMEOUT_SECONDS,
        std::slice::from_ref(&resolved),
    )
    .await
    {
        tokio::fs::remove_dir(target).await.ok();
        return Err(invalid(&error.message));
    }
    Ok(())
}
