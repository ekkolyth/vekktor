use crate::{
    changes,
    errors::ApiError,
    git,
    models::{Task, TaskStatus, Thread, Worktree},
    threads, worktrees,
};
use laravel::{db, model::update};
use protocol::Entity;
use std::path::Path;

fn refused() -> ApiError {
    ApiError::Conflict("Cannot safely archive this checkout. Check for running work, credentials, ignored files or nested repositories.".into())
}

fn sensitive(path: &str) -> bool {
    path.split('/').any(|part| {
        let part = part.to_ascii_lowercase();
        matches!(
            part.as_str(),
            ".git"
                | ".ssh"
                | ".aws"
                | ".npmrc"
                | ".netrc"
                | "id_rsa"
                | "id_ed25519"
                | "credentials"
                | "credentials.json"
                | "auth.json"
        ) || part.starts_with(".env")
            || part.ends_with(".pem")
            || part.ends_with(".key")
            || part.ends_with(".p12")
    })
}

pub async fn prepare(thread: &Thread) -> laravel::Result<()> {
    let Some(id) = thread.worktree_id else {
        return Ok(());
    };
    let mut tree = Worktree::find_or_fail(id).await?;
    if tree.is_main
        || tree.removed_at.is_some()
        || Thread::query()
            .filter(Thread::worktree_id.eq(Some(id)))
            .get()
            .await?
            .len()
            != 1
    {
        return Ok(());
    }
    let Some(path) = tree.path.as_deref() else {
        return Ok(());
    };
    let cwd = Path::new(path);
    if cwd != worktrees::path_for(tree.project_id, &tree.folder)
        || threads::active_turn(thread.id).await?.is_some()
        || Task::query()
            .filter(Task::thread_id.eq(thread.id) & Task::status.eq(TaskStatus::Running))
            .first()
            .await?
            .is_some()
    {
        return Err(refused().into());
    }
    let branch = git::git(cwd, &["symbolic-ref", "--short", "HEAD"])
        .await
        .map_err(|_| refused())?;
    let common = git::common_dir(cwd).await.map_err(|_| refused())?;
    let dir = git::runner_home()
        .join("archives")
        .join(thread.id.to_string());
    platform::private_dir(&dir)?;
    let scratch = tempfile::tempdir_in(&dir)?;
    let bundle = scratch.path().join("checkout.bundle");
    let writable = [common, cwd.to_owned(), scratch.path().to_owned()];
    let run = async |args: &[&str]| {
        git::git_sandboxed(cwd, args, git::DEFAULT_TIMEOUT_SECONDS, &writable)
            .await
            .map_err(|_| refused())
    };
    let files = run(&["ls-files", "-z", "--cached", "--others"]).await?;
    if files.split('\0').any(|f| sensitive(f) || f.ends_with('/'))
        || !run(&[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "-z",
        ])
        .await?
        .is_empty()
        || run(&["ls-files", "--stage"])
            .await?
            .lines()
            .any(|line| line.starts_with("160000 "))
    {
        return Err(refused().into());
    }
    if !run(&["status", "--porcelain", "--untracked-files=all"])
        .await?
        .is_empty()
    {
        run(&["add", "-A"]).await?;
        run(&[
            "-c",
            "user.name=Vekktor",
            "-c",
            "user.email=vekktor@localhost",
            "commit",
            "--no-gpg-sign",
            "-m",
            "wip: archived",
        ])
        .await?;
    }
    let bundle_path = bundle.to_str().ok_or_else(refused)?;
    run(&[
        "bundle",
        "create",
        bundle_path,
        &format!("refs/heads/{branch}"),
    ])
    .await?;
    run(&["bundle", "verify", bundle_path]).await?;
    std::fs::rename(&bundle, dir.join("checkout.bundle"))?;
    update!(tree { branch }).await?;
    changes::record(Entity::Worktree((&tree).into())).await?;
    let thread_id = thread.id;
    db::after_commit(async move || {
        if Thread::find(thread_id)
            .await?
            .is_some_and(|t| t.archived_at.is_some())
            && let Err(error) = worktrees::remove(tree).await
        {
            tracing::warn!(%error,%thread_id,"retained archived checkout");
        }
        Ok(())
    })
    .await
}

#[test]
fn credential_paths_are_refused() {
    for path in [
        "config/.env.local",
        "one/.git/config",
        "keys/server.PEM",
        ".npmrc",
    ] {
        assert!(sensitive(path));
    }
    assert!(!sensitive("src/main.rs"));
}

pub async fn restore_branch(thread: &Thread, tree: &Worktree) -> laravel::Result<()> {
    let bundle = git::runner_home()
        .join("archives")
        .join(thread.id.to_string())
        .join("checkout.bundle");
    if tree.is_main || !bundle.try_exists()? {
        return Ok(());
    }
    let project = crate::models::Project::find_or_fail(tree.project_id).await?;
    let cwd = Path::new(&project.path);
    let target = format!("refs/heads/{}", tree.branch);
    if git::git(cwd, &["show-ref", "--verify", "--quiet", &target])
        .await
        .is_ok()
    {
        return Ok(());
    }
    let common = git::common_dir(cwd).await.map_err(|_| refused())?;
    git::git_sandboxed(
        cwd,
        &[
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--",
            bundle.to_str().ok_or_else(refused)?,
            &format!("{target}:{target}"),
        ],
        git::DEFAULT_TIMEOUT_SECONDS,
        &[common],
    )
    .await
    .map_err(|_| ApiError::Conflict("Could not restore the archived branch.".into()))?;
    Ok(())
}
