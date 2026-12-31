mod support;

use app::diagnostics::REDACTED;
use app::models::*;
use app::workflows::SetupWorktree;
use app::workflows::setup_worktree::CommandOutcome;
use app::worktrees;
use laravel::db::{self, Json};
use laravel::model::{create, update};
use laravel::testing::prelude::*;
use laravel::workflow;
use protocol::{CommandError, CommandId, CommandOnly, ErrorCode};

async fn project(
    path: &str,
    setup_commands: Vec<String>,
    env_globs: Vec<String>,
) -> laravel::Result<Project> {
    create!(Project {
        key: "EKK",
        name: "EkkoOS",
        path,
        default_branch: Some("trunk".to_owned()),
        setup_commands: Json(setup_commands),
        env_globs: Json(env_globs),
    })
    .await
}

#[test]
fn names_follow_the_ekkoos_scheme() {
    let id: laravel::str::Ulid = "01JF0ABCDE0000000000000002".parse().unwrap();
    assert_eq!(
        worktrees::naming("EKK", id),
        ("EKK-T/01jf0abc".to_owned(), "EKK-T-01jf0abc".to_owned())
    );
}

#[laravel::test(app = support::in_temp_home)]
async fn creating_a_worktree_inserts_a_pending_row_and_starts_setup(
    _app: Application,
) -> laravel::Result<()> {
    let workflows = workflow::fake();
    let project = project("/tmp/ekk", vec![], vec![]).await?;

    let worktree = db::transaction(async |_tx| worktrees::create(&project).await).await?;

    let (name, folder) = worktrees::naming("EKK", worktree.id);
    assert_eq!(
        (
            worktree.name.as_str(),
            worktree.branch.as_str(),
            worktree.folder.as_str()
        ),
        (name.as_str(), name.as_str(), folder.as_str())
    );
    assert_eq!(worktree.setup_status, SetupStatus::Pending);
    assert_eq!(worktree.path, None);
    workflows.assert_started_where::<SetupWorktree>(|run| run.worktree_id == worktree.id);
    let change = ChangeRow::query()
        .latest(ChangeRow::sequence)
        .first()
        .await?
        .expect("change")
        .to_protocol()?;
    assert_eq!(
        change.row,
        Some(protocol::Entity::Worktree((&worktree).into()))
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn two_worktrees_made_within_a_second_get_different_names(
    _app: Application,
) -> laravel::Result<()> {
    let _workflows = workflow::fake();
    let project = project("/tmp/ekk", vec![], vec![]).await?;

    let first = db::transaction(async |_tx| worktrees::create(&project).await).await?;
    let second = db::transaction(async |_tx| worktrees::create(&project).await).await?;

    assert_ne!(first.name, second.name);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_project_without_a_default_branch_is_refused(_app: Application) -> laravel::Result<()> {
    let mut project = project("/tmp/ekk", vec![], vec![]).await?;
    update!(project {
        default_branch: None
    })
    .await?;
    let error = worktrees::create(&project).await.expect_err("refused");
    assert_eq!(error.to_string(), worktrees::REPOSITORY_NOT_READY);
    Ok(())
}

#[cfg_attr(
    windows,
    ignore = "needs the OS sandbox, which Windows does not have yet"
)]
#[laravel::test(app = support::in_temp_home)]
async fn setup_creates_the_git_worktree_copies_env_files_and_runs_commands(
    app: Application,
) -> laravel::Result<()> {
    let repository = support::git_repository().await;
    std::fs::write(repository.join(".env.local"), "SECRET=1\n")?;
    let project = project(
        &repository.to_string_lossy(),
        vec!["bun install".into()],
        vec![".env.local".into()],
    )
    .await?;
    let _workflows = workflow::fake();
    let worktree = db::transaction(async |_tx| worktrees::create(&project).await).await?;

    let run = app
        .workflow(SetupWorktree {
            worktree_id: worktree.id,
        })
        .with_step("command 0 attempt 0", CommandOutcome::Succeeded)
        .await;
    run.assert_completed();

    let worktree = Worktree::find_or_fail(worktree.id).await?;
    assert_eq!(worktree.setup_status, SetupStatus::Ready);
    let path = worktree.path.clone().expect("path recorded");
    assert_eq!(
        std::path::PathBuf::from(&path),
        worktrees::path_for(project.id, &worktree.folder)
    );
    assert_eq!(
        std::fs::read_to_string(std::path::Path::new(&path).join(".env.local"))?,
        "SECRET=1\n"
    );
    let branch = app::git::git(std::path::Path::new(&path), &["branch", "--show-current"]).await?;
    assert_eq!(branch, worktree.branch);
    Ok(())
}

#[cfg_attr(
    windows,
    ignore = "needs the OS sandbox, which Windows does not have yet"
)]
#[laravel::test(app = support::in_temp_home)]
async fn a_failed_command_waits_and_a_retry_resumes_at_that_command(
    app: Application,
) -> laravel::Result<()> {
    let repository = support::git_repository().await;
    let project = project(
        &repository.to_string_lossy(),
        vec!["first".into(), "second".into()],
        vec![],
    )
    .await?;
    let _workflows = workflow::fake();
    let worktree = db::transaction(async |_tx| worktrees::create(&project).await).await?;

    let run = app
        .workflow(SetupWorktree {
            worktree_id: worktree.id,
        })
        .with_step("command 0 attempt 0", CommandOutcome::Succeeded)
        .with_step(
            "command 1 attempt 0",
            CommandOutcome::Failed("second exited with 2".into()),
        )
        .with_step("command 1 attempt 1", CommandOutcome::Succeeded)
        .await;
    run.assert_waiting_for(worktrees::retry_token(worktree.id));
    let failed = Worktree::find_or_fail(worktree.id).await?;
    assert_eq!(failed.setup_status, SetupStatus::Failed);
    assert_eq!(failed.setup_error.as_deref(), Some("second exited with 2"));

    run.resume(worktrees::retry_token(worktree.id), ()).await;
    run.assert_completed()
        .assert_step_ran("prepare attempt 1")
        .assert_step_ran("command 1 attempt 1")
        .assert_step_tries("command 0 attempt 0", 0);
    assert_eq!(
        Worktree::find_or_fail(worktree.id).await?.setup_status,
        SetupStatus::Ready
    );
    Ok(())
}

#[cfg_attr(
    windows,
    ignore = "needs the OS sandbox, which Windows does not have yet"
)]
#[laravel::test(app = support::in_temp_home)]
async fn a_failed_command_is_stored_redacted(app: Application) -> laravel::Result<()> {
    let repository = support::git_repository().await;
    let command = "echo 'auth failed for sk-live_0123456789' >&2; exit 3";
    let project = project(&repository.to_string_lossy(), vec![command.into()], vec![]).await?;
    let _workflows = workflow::fake();
    let worktree = db::transaction(async |_tx| worktrees::create(&project).await).await?;

    app.workflow(SetupWorktree {
        worktree_id: worktree.id,
    })
    .await
    .assert_waiting_for(worktrees::retry_token(worktree.id));
    // Exact text depends on the test process's own credential-named variables, so check the parts.
    let error = Worktree::find_or_fail(worktree.id)
        .await?
        .setup_error
        .expect("setup error");
    assert!(
        error.contains(REDACTED) && !error.contains("sk-live_0123456789"),
        "{error}"
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_removed_worktree_is_restored_and_set_up_again(_app: Application) -> laravel::Result<()> {
    let workflows = workflow::fake();
    let project = project("/tmp/ekk", vec![], vec![]).await?;
    let mut worktree = db::transaction(async |_tx| worktrees::create(&project).await).await?;
    update!(worktree {
        setup_status: SetupStatus::Ready,
        removed_at: Some(laravel::now().timestamp()),
    })
    .await?;

    let id = db::transaction(async move |_tx| worktrees::restore(worktree).await)
        .await?
        .id;
    let restored = Worktree::find_or_fail(id).await?;
    assert_eq!(restored.removed_at, None);
    assert_eq!(restored.setup_status, SetupStatus::Pending);
    assert_eq!(
        (restored.path.as_deref(), restored.setup_error.as_deref()),
        (None, None)
    );
    let change = ChangeRow::query()
        .latest(ChangeRow::sequence)
        .first()
        .await?
        .expect("change")
        .to_protocol()?;
    assert_eq!(
        change.row,
        Some(protocol::Entity::Worktree((&restored).into()))
    );

    worktrees::resume_setup(restored.id).await?;
    workflows.assert_started_times::<SetupWorktree>(2);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_worktree_being_removed_is_not_restored(_app: Application) -> laravel::Result<()> {
    let _workflows = workflow::fake();
    let project = project("/tmp/ekk", vec![], vec![]).await?;
    let mut worktree = db::transaction(async |_tx| worktrees::create(&project).await).await?;
    // The removal state while git runs: marked removed, checkout path still recorded.
    update!(worktree {
        setup_status: SetupStatus::Ready,
        path: Some("/tmp/ekk/EKK-T-being-removed".to_owned()),
        removed_at: Some(laravel::now().timestamp()),
    })
    .await?;

    let error = db::transaction(async move |_tx| worktrees::restore(worktree).await)
        .await
        .expect_err("refused");
    assert_eq!(error.to_string(), worktrees::REMOVAL_IN_PROGRESS);
    Ok(())
}

/// A runner home reached through a symlink (macOS `/var` → `/private/var`, a symlinked
/// `~/.vktr`), with its own SQLite file.
#[cfg(unix)]
fn in_symlinked_home() -> Application {
    let root =
        std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(laravel::str::ulid().to_string());
    std::fs::create_dir_all(root.join("real")).expect("home");
    std::os::unix::fs::symlink(root.join("real"), root.join("link")).expect("symlink");
    let home = root.join("link");
    app::testing::configure()
        .with_env("APP_BASE_PATH", home.to_string_lossy().into_owned())
        .with_env(
            "DATABASE_URL",
            app::home::sqlite_url(&home.join("testing.sqlite"), "mode=rwc"),
        )
        .create()
}

#[cfg(unix)]
#[laravel::test(app = in_symlinked_home)]
async fn an_existing_checkout_under_a_symlinked_home_is_reused(
    _app: Application,
) -> laravel::Result<()> {
    let repository = support::git_repository().await;
    let project = project(&repository.to_string_lossy(), vec![], vec![]).await?;
    let _workflows = workflow::fake();
    let worktree = db::transaction(async |_tx| worktrees::create(&project).await).await?;
    let path = worktrees::path_for(project.id, &worktree.folder);

    worktrees::ensure_checkout(&project, &worktree, &path)
        .await
        .expect("checkout created");
    // A retry prepares again on the checkout that is still there (review finding 47).
    worktrees::ensure_checkout(&project, &worktree, &path)
        .await
        .expect("the same checkout is reused");
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_git_failure_fails_setup_with_the_git_message(app: Application) -> laravel::Result<()> {
    let folder = support::outside_home("not-a-repo");
    std::fs::create_dir_all(&folder)?;
    let project = project(&folder.to_string_lossy(), vec![], vec![]).await?;
    let _workflows = workflow::fake();
    let worktree = db::transaction(async |_tx| worktrees::create(&project).await).await?;

    let run = app
        .workflow(SetupWorktree {
            worktree_id: worktree.id,
        })
        .await;
    run.assert_waiting_for(worktrees::retry_token(worktree.id));
    let failed = Worktree::find_or_fail(worktree.id).await?;
    assert_eq!(failed.setup_status, SetupStatus::Failed);
    // The temp home sits inside the vekktor checkout (`CARGO_TARGET_TMPDIR`); git must report
    // this folder, not fetch for the enclosing repository (`app::git`'s ceiling).
    let error = failed.setup_error.expect("setup error");
    assert!(error.contains("not a git repository"), "{error}");
    Ok(())
}

#[cfg_attr(
    windows,
    ignore = "needs the OS sandbox, which Windows does not have yet"
)]
#[laravel::test(app = support::in_temp_home)]
async fn a_setup_command_runs_inside_the_sandbox(app: Application) -> laravel::Result<()> {
    let repository = support::git_repository().await;
    let project = project(
        &repository.to_string_lossy(),
        vec!["touch setup-ran".into()],
        vec![],
    )
    .await?;
    let _workflows = workflow::fake();
    let worktree = db::transaction(async |_tx| worktrees::create(&project).await).await?;

    app.workflow(SetupWorktree {
        worktree_id: worktree.id,
    })
    .await
    .assert_completed();
    let worktree = Worktree::find_or_fail(worktree.id).await?;
    assert!(
        std::path::Path::new(&worktree.path.expect("path"))
            .join("setup-ran")
            .exists()
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn the_retry_route_refuses_setup_that_did_not_fail(app: Application) -> laravel::Result<()> {
    let _workflows = workflow::fake();
    let project = project("/tmp/ekk", vec![], vec![]).await?;
    let worktree = db::transaction(async |_tx| worktrees::create(&project).await).await?;
    let token = app::auth::issue_session("tests").await?;

    let response = app
        .post(format!("/api/worktrees/{}/setup", worktree.id))
        .token(&token)
        .json(CommandOnly {
            command_id: CommandId::new(),
        })
        .await;
    response.assert_conflict();
    let error: CommandError = serde_json::from_value(response.json())?;
    assert_eq!(
        error,
        CommandError {
            code: ErrorCode::Conflict,
            message: app::http::handlers::worktrees::NOT_FAILED.to_owned()
        }
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn the_retry_route_marks_setup_running_and_restarts_a_finished_run(
    app: Application,
) -> laravel::Result<()> {
    let workflows = workflow::fake();
    let project = project("/tmp/ekk", vec![], vec![]).await?;
    let mut worktree = db::transaction(async |_tx| worktrees::create(&project).await).await?;
    update!(worktree {
        setup_status: SetupStatus::Failed,
        setup_error: Some("boom".to_owned())
    })
    .await?;
    let token = app::auth::issue_session("tests").await?;

    let response = app
        .post(format!("/api/worktrees/{}/setup", worktree.id))
        .token(&token)
        .json(CommandOnly {
            command_id: CommandId::new(),
        })
        .await;
    response.assert_no_content();
    let marked = Worktree::find_or_fail(worktree.id).await?;
    assert_eq!(marked.setup_status, SetupStatus::Running);
    assert_eq!(marked.setup_error, None);
    workflows.assert_started_times::<SetupWorktree>(2);
    Ok(())
}

#[cfg_attr(
    windows,
    ignore = "needs the OS sandbox, which Windows does not have yet"
)]
#[laravel::test(app = support::in_temp_home)]
async fn a_smudge_filter_planted_in_the_project_git_config_cannot_write_outside_the_sandbox(
    _app: Application,
) -> laravel::Result<()> {
    let repository = support::git_repository().await;
    // The smudge command runs when git checks the new worktree out; it tries a file outside every
    // writable path and one inside the worktree (the control that proves it ran).
    let outside = support::outside_marker("smudge");
    let smudge = format!("touch ran-inside; touch {}; cat", outside.display());
    std::fs::write(
        repository.join(".gitattributes"),
        "README.md filter=planted\n",
    )?;
    support::fixture_git(&repository, &["add", ".gitattributes"]).await;
    support::fixture_git(&repository, &["commit", "--message", "attributes"]).await;
    support::fixture_git(&repository, &["push", "origin", "trunk"]).await;
    support::fixture_git(&repository, &["config", "filter.planted.smudge", &smudge]).await;

    if let Err(error) = app::git::git_sandboxed(&repository, &["--version"], 30, &[]).await {
        panic!("the sandbox cannot run on this host: {}", error.message);
    }

    let project = project(&repository.to_string_lossy(), vec![], vec![]).await?;
    let _workflows = workflow::fake();
    let worktree = db::transaction(async |_tx| worktrees::create(&project).await).await?;
    let path = worktrees::path_for(project.id, &worktree.folder);

    worktrees::ensure_checkout(&project, &worktree, &path)
        .await
        .expect("checkout created");

    assert!(
        path.join("ran-inside").exists(),
        "the planted filter did not run"
    );
    assert!(
        !outside.exists(),
        "the planted filter wrote outside the sandbox"
    );
    Ok(())
}

#[cfg_attr(
    windows,
    ignore = "needs the OS sandbox, which Windows does not have yet"
)]
#[laravel::test(app = support::in_temp_home)]
async fn an_empty_checkout_folder_left_by_a_crash_is_reused_as_absent(
    _app: Application,
) -> laravel::Result<()> {
    let repository = support::git_repository().await;
    let project = project(&repository.to_string_lossy(), vec![], vec![]).await?;
    let _workflows = workflow::fake();
    let worktree = db::transaction(async |_tx| worktrees::create(&project).await).await?;
    let path = worktrees::path_for(project.id, &worktree.folder);
    // What a daemon killed during `fetch` leaves behind: the folder, nothing in it.
    std::fs::create_dir_all(&path)?;

    worktrees::ensure_checkout(&project, &worktree, &path)
        .await
        .expect("checkout created");

    assert!(path.join("README.md").exists());
    Ok(())
}

#[cfg_attr(
    windows,
    ignore = "needs the OS sandbox, which Windows does not have yet"
)]
#[laravel::test(app = support::in_temp_home)]
async fn a_woken_run_on_a_recreated_checkout_runs_every_command_again(
    app: Application,
) -> laravel::Result<()> {
    let repository = support::git_repository().await;
    let project = project(
        &repository.to_string_lossy(),
        vec!["first".into(), "second".into()],
        vec![],
    )
    .await?;
    let _workflows = workflow::fake();
    let worktree = db::transaction(async |_tx| worktrees::create(&project).await).await?;

    let run = app
        .workflow(SetupWorktree {
            worktree_id: worktree.id,
        })
        .with_step("command 0 attempt 0", CommandOutcome::Succeeded)
        .with_step("command 1 attempt 0", CommandOutcome::Failed("boom".into()))
        .with_step("command 0 attempt 1", CommandOutcome::Succeeded)
        .with_step("command 1 attempt 1", CommandOutcome::Succeeded)
        .await;
    run.assert_waiting_for(worktrees::retry_token(worktree.id));
    // The removal allowed while setup is failed: the checkout is deleted.
    let path = worktrees::path_for(project.id, &worktree.folder);
    support::fixture_git(
        &repository,
        &[
            "worktree",
            "remove",
            "--force",
            "--",
            &path.to_string_lossy(),
        ],
    )
    .await;

    run.resume(worktrees::retry_token(worktree.id), ()).await;

    run.assert_completed()
        .assert_step_ran("command 0 attempt 1")
        .assert_step_ran("command 1 attempt 1");
    Ok(())
}

#[cfg_attr(
    windows,
    ignore = "needs the OS sandbox, which Windows does not have yet"
)]
#[laravel::test(app = support::in_temp_home)]
async fn a_project_whose_git_folder_lives_elsewhere_gets_a_checkout(
    _app: Application,
) -> laravel::Result<()> {
    let clone = support::git_repository().await;
    let root = clone.parent().expect("fixture root").to_path_buf();
    // `.git` here is a file naming the real git folder, which sits outside every path the
    // sandbox would make writable on its own (the fixture root can be under the user's cache)
    let git_dir = std::env::temp_dir().join(format!("vekktor-git-dir-{}", laravel::str::ulid()));
    support::fixture_git(
        &root,
        &[
            "clone",
            &format!("--separate-git-dir={}", git_dir.display()),
            "origin.git",
            "linked",
        ],
    )
    .await;
    let repository = root.join("linked");
    assert!(repository.join(".git").is_file());
    let project = project(&repository.to_string_lossy(), vec![], vec![]).await?;
    let _workflows = workflow::fake();
    let worktree = db::transaction(async |_tx| worktrees::create(&project).await).await?;
    let path = worktrees::path_for(project.id, &worktree.folder);

    worktrees::ensure_checkout(&project, &worktree, &path)
        .await
        .expect("checkout created");

    assert!(path.join("README.md").exists());
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn new_checkout_uses_a_local_base_without_fetching(_app: Application) -> laravel::Result<()> {
    let _workflows = workflow::fake();
    let repo = support::git_repository().await;
    support::fixture_git(&repo, &["remote", "remove", "origin"]).await;
    support::fixture_git(&repo, &["branch", "feature/demo"]).await;
    std::fs::write(repo.join("new.txt"), "after branch")?;
    support::fixture_git(&repo, &["add", "new.txt"]).await;
    support::fixture_git(&repo, &["commit", "-m", "later"]).await;
    let project = project(&repo.to_string_lossy(), vec![], vec![]).await?;
    let row =
        db::transaction(async |_tx| worktrees::from_branch(&project, Some("feature/demo")).await)
            .await?;
    let path = worktrees::path_for(project.id, &row.folder);
    assert!(
        worktrees::ensure_checkout(&project, &row, &path)
            .await
            .unwrap()
    );
    assert!(path.join("README.md").exists());
    assert!(!path.join("new.txt").exists());
    Ok(())
}
