use crate::{
    changes, commands,
    errors::ApiError,
    git,
    models::{Approval, Message, Project, Question, QueuedMessage, Role, Thread, Turn, Worktree},
    threads,
};
use laravel::{model::update, str::Ulid};
use protocol::{CheckoutDiff, Entity, EntityKind, Rewind};
use std::path::Path;

fn conflict() -> ApiError {
    ApiError::Conflict(
        "Checkpoint unavailable or checkout changed. Rewind the conversation only.".into(),
    )
}
fn reference(thread: Ulid, turn: Ulid, phase: &str) -> String {
    format!("refs/vekktor/{thread}/{turn}/{phase}")
}

struct Snapshot<'a> {
    cwd: &'a Path,
    common: std::path::PathBuf,
    scratch: tempfile::TempDir,
    tree: String,
}
impl<'a> Snapshot<'a> {
    async fn git(&self, args: &[&str]) -> laravel::Result<String> {
        git::indexed(
            self.cwd,
            args,
            &self.common,
            &self.scratch.path().join("index"),
        )
        .await
        .map_err(|_| conflict().into())
    }
    async fn read(cwd: &'a Path) -> laravel::Result<Self> {
        let common = git::common_dir(cwd).await.map_err(|_| conflict())?;
        let scratch = tempfile::tempdir_in(&common).map_err(|_| conflict())?;
        let mut snapshot = Self {
            cwd,
            common,
            scratch,
            tree: String::new(),
        };
        if git::git(cwd, &["rev-parse", "--verify", "HEAD"])
            .await
            .is_ok()
        {
            snapshot.git(&["read-tree", "HEAD"]).await?;
        } else {
            snapshot.git(&["read-tree", "--empty"]).await?;
        }
        snapshot.git(&["add", "-A"]).await?;
        snapshot.tree = snapshot.git(&["write-tree"]).await?;
        Ok(snapshot)
    }
}

pub async fn capture(cwd: &Path, thread: Ulid, turn: Ulid, phase: &str) -> laravel::Result<()> {
    let snapshot = Snapshot::read(cwd).await?;
    let name = reference(thread, turn, phase);
    if let Ok(head) = snapshot.git(&["rev-parse", "--verify", "HEAD"]).await {
        snapshot
            .git(&["update-ref", &format!("{name}-head"), &head])
            .await?;
    }
    snapshot.git(&["update-ref", &name, &snapshot.tree]).await?;
    Ok(())
}

pub async fn restore(cwd: &Path, thread: Ulid, first: Ulid, last: Ulid) -> laravel::Result<()> {
    let snapshot = Snapshot::read(cwd).await?;
    let before = reference(thread, first, "before");
    let after = reference(thread, last, "after");
    if snapshot.git(&["rev-parse", "--verify", &after]).await? != snapshot.tree
        || snapshot
            .git(&["rev-parse", "--verify", &format!("{before}-head")])
            .await?
            != snapshot.git(&["rev-parse", "--verify", "HEAD"]).await?
    {
        return Err(conflict().into());
    }
    snapshot
        .git(&["read-tree", "-m", "-u", &snapshot.tree, &before])
        .await?;
    Ok(())
}

async fn checkout(thread: &Thread) -> laravel::Result<Worktree> {
    let tree = Worktree::find_or_fail(thread.worktree_id.ok_or_else(conflict)?).await?;
    if tree.removed_at.is_some() || tree.path.is_none() {
        return Err(conflict().into());
    }
    Ok(tree)
}

pub async fn diff(id: Ulid, scope: &str, turn: &str) -> laravel::Result<CheckoutDiff> {
    let thread = threads::live_thread(id).await?;
    let tree = checkout(&thread).await?;
    let cwd = Path::new(tree.path.as_deref().ok_or_else(conflict)?);
    let (from, to) = match scope {
        "turn" => {
            let key = turn.parse::<Ulid>().map_err(|_| conflict())?;
            if Turn::find_or_fail(key).await?.thread_id != id {
                return Err(conflict().into());
            }
            (reference(id, key, "before"), reference(id, key, "after"))
        }
        "working" if turn.is_empty() => ("HEAD".to_owned(), Snapshot::read(cwd).await?.tree),
        "branch" if turn.is_empty() => {
            let project = Project::find_or_fail(tree.project_id).await?;
            let base = tree
                .base_branch
                .or(project.default_branch)
                .ok_or_else(conflict)?;
            let remote = format!("refs/remotes/origin/{}", base.trim_start_matches("origin/"));
            let name = if git::git(cwd, &["show-ref", "--verify", "--quiet", &remote])
                .await
                .is_ok()
            {
                remote
            } else {
                format!("refs/heads/{base}")
            };
            let start = git::git(cwd, &["merge-base", "HEAD", &name])
                .await
                .map_err(|_| conflict())?;
            (start, Snapshot::read(cwd).await?.tree)
        }
        _ => return Err(conflict().into()),
    };
    let raw = git::git_sandboxed(
        cwd,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            &from,
            &to,
            "--",
        ],
        git::DEFAULT_TIMEOUT_SECONDS,
        &[],
    )
    .await
    .map_err(|_| conflict())?;
    let mut patch = crate::diagnostics::redact_values(&raw, &crate::secrets::redactions(id).await?);
    let limit = patch.floor_char_boundary(512 * 1024);
    let truncated = patch.len() > limit;
    patch.truncate(limit);
    Ok(CheckoutDiff { patch, truncated })
}

pub async fn rewind(id: Ulid, input: Rewind) -> laravel::Result<()> {
    commands::once(
        input.command_id,
        Box::pin(async move {
            let mut thread = threads::live_thread(id).await?;
            if threads::active_turn(id).await?.is_some()
                || QueuedMessage::query()
                    .filter(QueuedMessage::thread_id.eq(id))
                    .first()
                    .await?
                    .is_some()
            {
                return Err(ApiError::Conflict(
                    "Finish the reply and clear the queue before rewinding.".into(),
                )
                .into());
            }
            let message = Message::find_or_fail(input.message_id.0).await?;
            if message.thread_id != id || message.hidden || message.role != Role::User {
                return Err(conflict().into());
            }
            let mut turns = Turn::query()
                .filter(Turn::thread_id.eq(id))
                .order_by(Turn::created_at.asc())
                .order_by(Turn::id.asc())
                .get()
                .await?;
            let at = turns
                .iter()
                .position(|t| t.user_message_id == message.id)
                .ok_or_else(conflict)?;
            let removed = turns.split_off(at);
            let ids: Vec<_> = removed.iter().map(|t| t.id).collect();
            let prompts: Vec<_> = removed.iter().map(|t| t.user_message_id).collect();
            let messages = Message::query()
                .filter(Message::thread_id.eq(id))
                .filter(Message::turn_id.is_in(ids.clone()) | Message::id.is_in(prompts))
                .get()
                .await?;
            if input.restore_files {
                let tree = checkout(&thread).await?;
                if tree.is_main
                    || tree.has_active_turn().await?
                    || Thread::query()
                        .filter(Thread::worktree_id.eq(tree.id))
                        .get()
                        .await?
                        .iter()
                        .any(|t| t.id != id && t.deleted_at.is_none())
                {
                    return Err(conflict().into());
                }
                let cwd = Path::new(tree.path.as_deref().ok_or_else(conflict)?);
                for pair in removed.windows(2) {
                    let previous = git::git(
                        cwd,
                        &["rev-parse", "--verify", &reference(id, pair[0].id, "after")],
                    )
                    .await
                    .map_err(|_| conflict())?;
                    let next = git::git(
                        cwd,
                        &[
                            "rev-parse",
                            "--verify",
                            &reference(id, pair[1].id, "before"),
                        ],
                    )
                    .await
                    .map_err(|_| conflict())?;
                    if previous != next {
                        return Err(conflict().into());
                    }
                }
                restore(
                    Path::new(tree.path.as_deref().ok_or_else(conflict)?),
                    id,
                    removed[0].id,
                    removed.last().ok_or_else(conflict)?.id,
                )
                .await?;
            }
            for row in Question::query()
                .filter(Question::turn_id.is_in(ids.clone()))
                .get()
                .await?
            {
                changes::record_delete(EntityKind::Question, &row.id.to_string()).await?;
            }
            for row in Approval::query()
                .filter(Approval::turn_id.is_in(ids))
                .get()
                .await?
            {
                changes::record_delete(EntityKind::Approval, &row.id.to_string()).await?;
            }
            for turn in removed {
                let key = turn.id.to_string();
                turn.delete().await?;
                changes::record_delete(EntityKind::Turn, &key).await?;
            }
            for row in messages {
                let key = row.id.to_string();
                row.delete().await?;
                changes::record_delete(EntityKind::Message, &key).await?;
            }
            if let Some(previous) = turns.last() {
                changes::record(Entity::Turn(previous.into())).await?;
            }
            let revision = thread.permission_revision + 1;
            let last = turns.last().map_or(thread.created_at, |t| t.created_at);
            update!(thread {
                provider_session_id: None,
                pending_fork: None,
                permission_revision: revision,
                active_plan: None,
                continue_at: None,
                last_message_at: last
            })
            .await?;
            changes::record(Entity::Thread((&thread).into())).await?;
            Ok(())
        }),
    )
    .await?;
    Ok(())
}
