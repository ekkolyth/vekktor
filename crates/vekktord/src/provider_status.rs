use std::path::Path;

use laravel::cache;
use laravel::db::{self, Json};
use laravel::http::client;
use laravel::model::{create, update};
use laravel::time::ToSpan;
use protocol::cli::{parse_claude_version, parse_codex_version};
use protocol::{Entity, Provider, Skill};
use providers::skills;
use serde::Deserialize;

use crate::changes;
use crate::codex_install;
use crate::commands::WRITE_ATTEMPTS;
use crate::git;
use crate::models::ProviderStatus;
use crate::provider_sandbox;
use crate::worktrees::stored_precision;

const CLAUDE_RELEASES: &str = "https://downloads.claude.ai/claude-code-releases";
const COMMAND_TIMEOUT_SECONDS: i64 = 4;
const LOOKUP_TIMEOUT_SECONDS: i64 = 4;
const CLAUDE_CACHE_MINUTES: i64 = 10;
// claude code's frontmatter limit; keeps the snapshot small
const MAX_SKILL_DESCRIPTION_LENGTH: usize = 1024;
const MANAGED_SETTINGS: &str = "/etc/claude-code";

struct Probe {
    signed_in: bool,
    account: Option<String>,
    version: Option<String>,
    latest_version: Option<String>,
    pinned_version: Option<String>,
    skills: Vec<Skill>,
}

/// Probes both providers and stores what it found. Usage is left as it was.
pub async fn refresh() -> laravel::Result<()> {
    let (user_home, runner_home) = (crate::home::user_home(), git::runner_home());
    let (claude, codex) = futures::join!(
        probe_claude(&user_home),
        probe_codex(&user_home, &runner_home)
    );
    store(Provider::Claude, claude).await?;
    store(Provider::Codex, codex).await
}

async fn probe_claude(user_home: &Path) -> Probe {
    let provider_home = git::runner_home().join("providers");
    let (version, auth, latest) = futures::join!(
        run(Provider::Claude, user_home, ["claude", "--version"]),
        run(
            Provider::Claude,
            user_home,
            ["claude", "auth", "status", "--json"]
        ),
        latest_claude(&provider_home),
    );
    let auth = auth
        .and_then(|output| serde_json::from_str::<ClaudeAuth>(&output).ok())
        .unwrap_or_default();
    let has_key = providers::claude::api_key(provider_home).await.is_some();
    let signed_in = auth.logged_in || has_key;
    Probe {
        signed_in,
        account: if has_key {
            Some("API key".to_owned())
        } else {
            auth.email.filter(|_| signed_in)
        },
        version: version.as_deref().and_then(parse_claude_version),
        latest_version: latest,
        pinned_version: None,
        skills: scan_skills(
            &git::runner_home()
                .join("providers")
                .join(skills::CLAUDE_ROOT),
        ),
    }
}

async fn probe_codex(user_home: &Path, runner_home: &Path) -> Probe {
    let skills = scan_skills(&runner_home.join("providers").join(skills::CODEX_ROOT));
    let pinned_version = Some(codex_app_server::CODEX_VERSION.to_owned());
    let Some(binary) = codex_install::executable(runner_home) else {
        return Probe {
            signed_in: false,
            account: None,
            version: None,
            latest_version: codex_install::latest().await,
            pinned_version,
            skills,
        };
    };
    let binary = binary.into_os_string();
    let (version, login, latest) = futures::join!(
        run(
            Provider::Codex,
            user_home,
            [binary.clone(), "--version".into()]
        ),
        provider_sandbox::run(
            Provider::Codex,
            [binary.clone(), "login".into(), "status".into()],
            user_home,
            COMMAND_TIMEOUT_SECONDS,
        ),
        codex_install::latest(),
    );
    let login = login.ok().filter(|result| result.successful());
    let account = login.as_ref().and_then(|result| {
        let output = if result.output().trim().is_empty() {
            result.error_output()
        } else {
            result.output()
        };
        output
            .trim()
            .lines()
            .next()
            .map(str::to_owned)
            .filter(|line| !line.is_empty())
    });
    Probe {
        signed_in: login.is_some(),
        account,
        version: version.as_deref().and_then(parse_codex_version),
        latest_version: latest,
        pinned_version,
        skills,
    }
}

#[derive(Default, Deserialize)]
struct ClaudeAuth {
    #[serde(rename = "loggedIn")]
    logged_in: bool,
    email: Option<String>,
}

/// Stdout of a successful sandboxed run; a missing program, a timeout, or a failure is `None`.
async fn run<S: Into<std::ffi::OsString>>(
    provider: Provider,
    cwd: &Path,
    command: impl IntoIterator<Item = S>,
) -> Option<String> {
    let result = provider_sandbox::run(provider, command, cwd, COMMAND_TIMEOUT_SECONDS)
        .await
        .ok()?;
    result.successful().then(|| result.output().into_owned())
}

fn scan_skills(root: &Path) -> Vec<Skill> {
    skills::scan(root)
        .into_iter()
        .map(|skill| Skill {
            name: skill.name,
            description: skill.description.map(|description| {
                description
                    .chars()
                    .take(MAX_SKILL_DESCRIPTION_LENGTH)
                    .collect()
            }),
        })
        .collect()
}

async fn latest_claude(user_home: &Path) -> Option<String> {
    let channel = claude_channel(user_home, Path::new(MANAGED_SETTINGS));
    let cached = cache::remember(
        &format!("claude-latest:{channel}"),
        CLAUDE_CACHE_MINUTES.minutes(),
        async || Ok(fetch_claude_latest(channel).await),
    )
    .await;
    match cached {
        Ok(version) => version,
        Err(error) => {
            tracing::warn!(error = %error, "failed to read claude latest version");
            None
        }
    }
}

async fn fetch_claude_latest(channel: &str) -> Option<String> {
    let response = client::get(format!("{CLAUDE_RELEASES}/{channel}"))
        .timeout(LOOKUP_TIMEOUT_SECONDS.seconds())
        .await
        .ok()
        .filter(|response| response.successful())?;
    let text = response.text();
    let version = text.trim();
    is_version(version).then(|| version.to_owned())
}

/// `<digits>.<digits>.<digits>`
fn is_version(text: &str) -> bool {
    let parts: Vec<&str> = text.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

#[derive(Deserialize)]
struct ChannelSetting {
    #[serde(rename = "autoUpdatesChannel")]
    channel: String,
}

/// The last valid `autoUpdatesChannel` among the user settings, the managed settings, then the
/// managed drop-ins in name order; `latest` when none sets one.
fn claude_channel(user_home: &Path, managed: &Path) -> &'static str {
    let drop_ins = managed.join("managed-settings.d");
    let mut names: Vec<String> = std::fs::read_dir(&drop_ins)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| !name.starts_with('.') && name.ends_with(".json"))
        .collect();
    names.sort();
    let mut files = vec![
        user_home.join(".claude/settings.json"),
        managed.join("managed-settings.json"),
    ];
    files.extend(names.iter().map(|name| drop_ins.join(name)));
    files
        .iter()
        .rev()
        .find_map(|file| {
            if !file.symlink_metadata().is_ok_and(|m| m.is_file()) {
                return None;
            }
            let setting: ChannelSetting =
                serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
            match setting.channel.as_str() {
                "latest" => Some("latest"),
                "stable" => Some("stable"),
                _ => None,
            }
        })
        .unwrap_or("latest")
}

async fn store(provider: Provider, probe: Probe) -> laravel::Result<()> {
    let key = provider.as_str();
    let (models, mut commands) = if probe.signed_in {
        crate::model_catalog::discover(provider, probe.version.as_deref()).await
    } else {
        (vec![], vec![])
    };
    commands.retain(|name| !probe.skills.iter().any(|s| &s.name == name));
    let account = probe.account.filter(|_| probe.signed_in);
    db::transaction_with_attempts(WRITE_ATTEMPTS, async |_tx| {
        let checked_at = stored_precision(laravel::now().timestamp());
        let status = match ProviderStatus::find(key.to_owned()).await? {
            Some(mut status) => {
                update!(status {
                    signed_in: probe.signed_in,
                    account: account.clone(),
                    version: probe.version.clone(),
                    latest_version: probe.latest_version.clone(),
                    pinned_version: probe.pinned_version.clone(),
                    commands: Json(commands.clone()),
                    models: Json(models.clone()),
                    skills: Json(probe.skills.clone()),
                    checked_at,
                })
                .await?;
                status
            }
            None => {
                create!(ProviderStatus {
                    provider: key,
                    signed_in: probe.signed_in,
                    account: account.clone(),
                    version: probe.version.clone(),
                    latest_version: probe.latest_version.clone(),
                    pinned_version: probe.pinned_version.clone(),
                    commands: Json(commands.clone()),
                    models: Json(models.clone()),
                    skills: Json(probe.skills.clone()),
                    checked_at,
                })
                .await?
            }
        };
        changes::record(Entity::ProviderStatus(protocol::ProviderStatus::try_from(
            &status,
        )?))
        .await?;
        Ok(())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_valid_channel_wins() {
        let home = tempfile::tempdir().unwrap();
        let managed = tempfile::tempdir().unwrap();
        assert_eq!(claude_channel(home.path(), managed.path()), "latest");

        std::fs::create_dir_all(home.path().join(".claude")).unwrap();
        std::fs::write(
            home.path().join(".claude/settings.json"),
            r#"{"autoUpdatesChannel":"stable"}"#,
        )
        .unwrap();
        assert_eq!(claude_channel(home.path(), managed.path()), "stable");

        let drop_ins = managed.path().join("managed-settings.d");
        std::fs::create_dir_all(&drop_ins).unwrap();
        std::fs::write(
            drop_ins.join("a.json"),
            r#"{"autoUpdatesChannel":"latest"}"#,
        )
        .unwrap();
        std::fs::write(
            drop_ins.join("b.json"),
            r#"{"autoUpdatesChannel":"nightly"}"#,
        )
        .unwrap();
        std::fs::write(
            drop_ins.join(".c.json"),
            r#"{"autoUpdatesChannel":"stable"}"#,
        )
        .unwrap();
        assert_eq!(claude_channel(home.path(), managed.path()), "latest");
    }

    #[test]
    fn a_release_version_is_three_numbers() {
        assert!(is_version("2.1.31"));
        assert!(!is_version("2.1"));
        assert!(!is_version("2.1.x"));
        assert!(!is_version("<html>"));
    }
}
