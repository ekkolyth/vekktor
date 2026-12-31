use std::ffi::OsString;
use std::path::Path;
use std::sync::LazyLock;

use laravel::db;
use laravel::model::{create, update};
use laravel::process::Process;
use laravel::time::ToSpan;
use protocol::{AddPrLink, CommandId, Entity, EntityKind, PrLinkId, ThreadId};
use regex::Regex;
use serde::Deserialize;

use crate::changes;
use crate::commands::{self, WRITE_ATTEMPTS};
use crate::config::services::Gh;
use crate::errors::ApiError;
use crate::git;
use crate::models::{PrLink, PrState, Thread, Worktree};
use crate::threads::live_thread;
use crate::worktrees::stored_precision;

pub const NOT_A_PR_LINK: &str = "That isn't a GitHub pull request link.";
const GH_TIMEOUT_SECONDS: i64 = 30;
// JS `Number.isSafeInteger` bound, as the harness checks
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

fn now() -> laravel::time::Timestamp {
    stored_precision(laravel::now().timestamp())
}

static PR_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^https://github\.com/([a-z\d-]+/[a-z\d_.-]+)/pull/(\d+)(?:[/?#]\S*)?$")
        .expect("valid regex")
});

pub fn parse_pr_url(url: &str) -> Option<(String, i64)> {
    let captures = PR_URL.captures(url)?;
    let number: i64 = captures[2].parse().ok()?;
    (1..=MAX_SAFE_INTEGER)
        .contains(&number)
        .then(|| (captures[1].to_owned(), number))
}

#[derive(Deserialize)]
#[serde(rename_all = "UPPERCASE")]
enum GhState {
    Open,
    Merged,
    Closed,
}

impl From<GhState> for PrState {
    fn from(state: GhState) -> Self {
        match state {
            GhState::Open => Self::Open,
            GhState::Merged => Self::Merged,
            GhState::Closed => Self::Closed,
        }
    }
}

#[derive(Deserialize)]
struct GhListed {
    url: String,
    state: GhState,
}

#[derive(Deserialize)]
struct GhViewed {
    state: GhState,
}

/// `None` when `gh` is missing, signed out, or failed; logged, never shown.
async fn gh(cwd: &Path, args: &[&str]) -> Option<String> {
    let bin = laravel::config().section::<Gh>().bin.clone();
    let result = Process::new(
        std::iter::once(bin.as_str())
            .chain(args.iter().copied())
            .map(OsString::from),
    )
    .path(cwd)
    .timeout(GH_TIMEOUT_SECONDS.seconds())
    .run()
    .await;
    match result {
        Ok(result) if result.successful() => Some(result.output().into_owned()),
        Ok(result) => {
            tracing::info!(code = ?result.exit_code(), args = ?args, "gh failed");
            None
        }
        Err(error) => {
            tracing::info!(error = %error, "gh unavailable");
            None
        }
    }
}

pub async fn add(thread_id: ThreadId, input: AddPrLink) -> laravel::Result<()> {
    let Some((repo, number)) = parse_pr_url(&input.url) else {
        return Err(ApiError::Invalid(NOT_A_PR_LINK.to_owned()).into());
    };
    let repo = repo.to_lowercase();
    commands::once(input.command_id, async move {
        let thread = live_thread(thread_id.0).await?;
        if find(thread.id, &repo, number).await?.is_some() {
            return Ok(());
        }
        let now = now();
        let link = create!(PrLink {
            thread_id: thread.id,
            repo: repo.as_str(),
            number,
            url: input.url.as_str(),
            state: PrState::Open,
            created_at: now,
            updated_at: now,
        })
        .await?;
        changes::record(Entity::PrLink((&link).into())).await?;
        Ok(())
    })
    .await?;
    Ok(())
}

pub async fn remove(pr_link_id: PrLinkId, command_id: CommandId) -> laravel::Result<()> {
    commands::once(command_id, async move {
        if let Some(link) = PrLink::find(pr_link_id.0).await? {
            let id = link.id.to_string();
            link.delete().await?;
            changes::record_delete(EntityKind::PrLink, &id).await?;
        }
        Ok(())
    })
    .await?;
    Ok(())
}

async fn find(
    thread_id: laravel::str::Ulid,
    repo: &str,
    number: i64,
) -> laravel::Result<Option<PrLink>> {
    PrLink::query()
        .filter(PrLink::thread_id.eq(thread_id) & PrLink::repo.eq(repo) & PrLink::number.eq(number))
        .first()
        .await
}

pub async fn probe_branch(thread_id: ThreadId) -> laravel::Result<()> {
    let Some(thread) = Thread::find(thread_id.0)
        .await?
        .filter(|thread| thread.deleted_at.is_none())
    else {
        return Ok(());
    };
    let Some(worktree_id) = thread.worktree_id else {
        return Ok(());
    };
    let Some(mut worktree) = Worktree::find(worktree_id).await? else {
        return Ok(());
    };
    let Some(path) = worktree.path.as_deref() else {
        return Ok(());
    };
    let path = path.to_owned();
    if let Some(branch) = crate::worktrees::current_branch(Path::new(&path)).await
        && branch != worktree.branch
    {
        update!(worktree { branch }).await?;
        changes::record(Entity::Worktree((&worktree).into())).await?;
    }
    let path = path.as_str();
    // decision 16a: resolve the repo with hardened git, then run gh outside the worktree
    let Some(repo) = git::git(Path::new(path), &["remote", "get-url", "origin"])
        .await
        .inspect_err(|error| tracing::info!(error = %error, "failed to read origin"))
        .ok()
        .and_then(|url| parse_remote_repo(url.trim()))
    else {
        return Ok(());
    };
    let args = [
        "pr",
        "list",
        "--repo",
        repo.as_str(),
        "--head",
        worktree.branch.as_str(),
        "--state",
        "all",
        "--json",
        "number,url,state",
        "--limit",
        "1",
    ];
    let Some(output) = gh(&git::runner_home(), &args).await else {
        return Ok(());
    };
    let Some(listed) = serde_json::from_str::<Vec<GhListed>>(&output)
        .inspect_err(|error| tracing::info!(error = %error, "gh pr list output unreadable"))
        .ok()
        .and_then(|rows| rows.into_iter().next())
    else {
        return Ok(());
    };
    let Some((repo, number)) = parse_pr_url(&listed.url) else {
        return Ok(());
    };
    upsert(
        thread.id,
        &repo.to_lowercase(),
        number,
        &listed.url,
        listed.state.into(),
    )
    .await
}

/// `owner/name` from a GitHub `origin`: `https://github.com/o/r(.git)` or `git@github.com:o/r(.git)`.
pub fn parse_remote_repo(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("git@github.com:"))
        .or_else(|| url.strip_prefix("ssh://git@github.com/"))?;
    let rest = rest
        .strip_suffix(".git")
        .unwrap_or(rest)
        .trim_end_matches('/');
    let (owner, name) = rest.split_once('/')?;
    (!owner.is_empty() && !name.is_empty() && !name.contains('/'))
        .then(|| format!("{owner}/{name}").to_lowercase())
}

pub async fn refresh_open() -> laravel::Result<()> {
    for link in PrLink::query()
        .filter(PrLink::state.eq(PrState::Open))
        .get()
        .await?
    {
        // a deleted thread's links stay until its paged delete purges them
        if Thread::find(link.thread_id)
            .await?
            .is_none_or(|thread| thread.deleted_at.is_some())
        {
            continue;
        }
        let number = link.number.to_string();
        let args = [
            "pr",
            "view",
            number.as_str(),
            "--repo",
            link.repo.as_str(),
            "--json",
            "state",
        ];
        let Some(output) = gh(&git::runner_home(), &args).await else {
            continue;
        };
        let Ok(viewed) = serde_json::from_str::<GhViewed>(&output)
            .inspect_err(|error| tracing::info!(error = %error, "gh pr view output unreadable"))
        else {
            continue;
        };
        upsert(
            link.thread_id,
            &link.repo,
            link.number,
            &link.url,
            viewed.state.into(),
        )
        .await?;
    }
    Ok(())
}

/// Writes a change row only when the link is new or its state moved.
async fn upsert(
    thread_id: laravel::str::Ulid,
    repo: &str,
    number: i64,
    url: &str,
    state: PrState,
) -> laravel::Result<()> {
    db::transaction_with_attempts(WRITE_ATTEMPTS, async move |_tx| {
        let now = now();
        let link = match find(thread_id, repo, number).await? {
            Some(link) if link.state == state => return Ok(()),
            Some(mut link) => {
                update!(link {
                    state,
                    updated_at: now
                })
                .await?;
                link
            }
            None => {
                create!(PrLink {
                    thread_id,
                    repo,
                    number,
                    url,
                    state,
                    created_at: now,
                    updated_at: now
                })
                .await?
            }
        };
        changes::record(Entity::PrLink((&link).into())).await?;
        Ok(())
    })
    .await
}
