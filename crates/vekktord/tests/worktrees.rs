mod support;

use app::models::*;
use app::worktrees::{REMOVAL_IN_PROGRESS, SETUP_IN_PROGRESS, STOP_REPLIES};
use laravel::db::Json;
use laravel::model::{create, update};
use laravel::testing::prelude::*;
use protocol::{CommandError, CommandId, CommandOnly, ErrorCode};

async fn project_at(path: &str) -> laravel::Result<Project> {
    create!(Project {
        key: "EKK",
        name: "EkkoOS",
        path,
        default_branch: Some("trunk".to_owned()),
        setup_commands: Json(vec![]),
        env_globs: Json(vec![]),
    })
    .await
}

async fn worktree(
    project: &Project,
    name: &str,
    path: Option<String>,
    minutes_ago: i64,
) -> laravel::Result<Worktree> {
    let at = laravel::now().timestamp() - minutes_ago.minutes();
    create!(Worktree {
        project_id: project.id,
        name,
        folder: name.replace('/', "-"),
        branch: name,
        path,
        setup_status: SetupStatus::Ready,
        created_at: at,
        last_used_at: at,
    })
    .await
}

fn delete_body() -> CommandOnly {
    CommandOnly {
        command_id: CommandId::new(),
    }
}

#[laravel::test]
async fn worktrees_are_listed_newest_first_without_removed_ones(
    app: Application,
) -> laravel::Result<()> {
    let project = project_at("/tmp/ekk").await?;
    let older = worktree(&project, "EKK-T/aaaaaaaa", None, 10).await?;
    let newer = worktree(&project, "EKK-T/bbbbbbbb", None, 1).await?;
    let mut removed = worktree(&project, "EKK-T/cccccccc", None, 0).await?;
    update!(removed {
        removed_at: Some(laravel::now().timestamp())
    })
    .await?;
    let token = app::auth::issue_session("tests").await?;

    let response = app
        .get(format!("/api/projects/{}/worktrees", project.id))
        .token(&token)
        .await;
    response.assert_ok();
    let listed: Vec<protocol::Worktree> = serde_json::from_value(response.json())?;
    assert_eq!(
        listed,
        vec![
            protocol::Worktree::from(&newer),
            protocol::Worktree::from(&older)
        ]
    );
    Ok(())
}

#[laravel::test]
async fn removal_is_refused_while_a_reply_runs(app: Application) -> laravel::Result<()> {
    let seeded = support::seed().await?;
    let mut worktree = seeded.worktree.clone();
    update!(worktree {
        setup_status: SetupStatus::Ready
    })
    .await?;
    let token = app::auth::issue_session("tests").await?;

    let response = app
        .delete(format!("/api/worktrees/{}", worktree.id))
        .token(&token)
        .json(delete_body())
        .await;
    response.assert_conflict();
    let error: CommandError = serde_json::from_value(response.json())?;
    assert_eq!(
        error,
        CommandError {
            code: ErrorCode::Conflict,
            message: STOP_REPLIES.to_owned()
        }
    );
    Ok(())
}

#[laravel::test]
async fn removal_is_refused_while_a_deleted_threads_reply_is_stopping(
    app: Application,
) -> laravel::Result<()> {
    let seeded = support::seed().await?;
    let mut worktree = seeded.worktree.clone();
    update!(worktree {
        setup_status: SetupStatus::Ready
    })
    .await?;
    let mut thread = seeded.thread.clone();
    let now = laravel::now().timestamp();
    update!(thread {
        archived_at: Some(now),
        deleted_at: Some(now)
    })
    .await?;
    let mut turn = seeded.turn.clone();
    update!(turn {
        interrupt_requested: true
    })
    .await?;
    let token = app::auth::issue_session("tests").await?;

    let response = app
        .delete(format!("/api/worktrees/{}", worktree.id))
        .token(&token)
        .json(delete_body())
        .await;
    response.assert_conflict();
    let error: CommandError = serde_json::from_value(response.json())?;
    assert_eq!(error.message, STOP_REPLIES);
    Ok(())
}

#[laravel::test]
async fn removal_is_refused_while_setup_runs(app: Application) -> laravel::Result<()> {
    let project = project_at("/tmp/ekk").await?;
    let mut pending = worktree(&project, "EKK-T/dddddddd", None, 0).await?;
    update!(pending {
        setup_status: SetupStatus::Running
    })
    .await?;
    let token = app::auth::issue_session("tests").await?;
    let response = app
        .delete(format!("/api/worktrees/{}", pending.id))
        .token(&token)
        .json(delete_body())
        .await;
    response.assert_conflict();
    assert_eq!(
        serde_json::from_value::<CommandError>(response.json())?.message,
        SETUP_IN_PROGRESS
    );
    Ok(())
}

#[cfg_attr(
    windows,
    ignore = "needs the OS sandbox, which Windows does not have yet"
)]
#[laravel::test(app = support::in_temp_home)]
async fn removal_runs_git_worktree_remove(app: Application) -> laravel::Result<()> {
    let repository = support::git_repository().await;
    let checkout = laravel::config()
        .app
        .base_path
        .join("checkouts")
        .join("EKK-T-eeeeeeee");
    support::fixture_git(
        &repository,
        &[
            "worktree",
            "add",
            "--no-track",
            "-b",
            "EKK-T/eeeeeeee",
            "--",
            &checkout.to_string_lossy(),
            "origin/trunk",
        ],
    )
    .await;
    let project = project_at(&repository.to_string_lossy()).await?;
    let row = worktree(
        &project,
        "EKK-T/eeeeeeee",
        Some(checkout.to_string_lossy().into_owned()),
        0,
    )
    .await?;
    let token = app::auth::issue_session("tests").await?;

    app.delete(format!("/api/worktrees/{}", row.id))
        .token(&token)
        .json(delete_body())
        .await
        .assert_no_content();
    assert!(!checkout.exists());
    let row = Worktree::find_or_fail(row.id).await?;
    assert!(row.removed_at.is_some(), "the row stays, marked removed");
    assert_eq!(row.path, None);
    let change = ChangeRow::query()
        .latest(ChangeRow::sequence)
        .first()
        .await?
        .expect("change")
        .to_protocol()?;
    assert_eq!(change.row, Some(protocol::Entity::Worktree((&row).into())));

    app.delete(format!("/api/worktrees/{}", row.id))
        .token(&token)
        .json(delete_body())
        .await
        .assert_no_content();
    Ok(())
}

/// A checkout plus its row, for the removal tests that need git to run.
async fn checkout(name: &str) -> laravel::Result<(std::path::PathBuf, Worktree)> {
    let repository = support::git_repository().await;
    let folder = name.replace('/', "-");
    let checkout = laravel::config()
        .app
        .base_path
        .join("checkouts")
        .join(&folder);
    support::fixture_git(
        &repository,
        &[
            "worktree",
            "add",
            "--no-track",
            "-b",
            name,
            "--",
            &checkout.to_string_lossy(),
            "origin/trunk",
        ],
    )
    .await;
    let project = project_at(&repository.to_string_lossy()).await?;
    let row = worktree(
        &project,
        name,
        Some(checkout.to_string_lossy().into_owned()),
        0,
    )
    .await?;
    Ok((checkout, row))
}

// relies on a mode-000 folder making the folder check fail, which Windows has no counterpart for
#[cfg(unix)]
#[laravel::test(app = support::in_temp_home)]
async fn a_removal_that_fails_before_git_runs_leaves_the_worktree_removable(
    app: Application,
) -> laravel::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let locked = laravel::config().app.base_path.join("locked");
    std::fs::create_dir_all(&locked)?;
    let project = project_at("/nonexistent").await?;
    let row = worktree(
        &project,
        "EKK-T/abababab",
        Some(locked.join("checkout").to_string_lossy().into_owned()),
        0,
    )
    .await?;
    // the folder check errors instead of answering, so the removal fails before git runs
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))?;
    let token = app::auth::issue_session("tests").await?;

    let status = app
        .delete(format!("/api/worktrees/{}", row.id))
        .token(&token)
        .json(delete_body())
        .await
        .status();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700))?;

    assert!(status.is_server_error(), "{status}");
    let row = Worktree::find_or_fail(row.id).await?;
    assert_eq!(row.removed_at, None, "a later removal can try again");
    Ok(())
}

#[cfg_attr(
    windows,
    ignore = "needs the OS sandbox, which Windows does not have yet"
)]
#[laravel::test(app = support::in_temp_home)]
async fn a_removal_git_refuses_puts_the_worktree_back(app: Application) -> laravel::Result<()> {
    let (checkout, row) = checkout("EKK-T/ffffffff").await?;
    std::fs::write(checkout.join("scratch.txt"), "untracked\n")?;
    let token = app::auth::issue_session("tests").await?;

    let response = app
        .delete(format!("/api/worktrees/{}", row.id))
        .token(&token)
        .json(delete_body())
        .await;
    response.assert_conflict();
    assert_eq!(
        serde_json::from_value::<CommandError>(response.json())?.message,
        app::worktrees::DIRTY
    );
    let row = Worktree::find_or_fail(row.id).await?;
    assert_eq!(row.removed_at, None, "the worktree is back");
    assert_eq!(
        row.path.as_deref(),
        Some(checkout.to_string_lossy().as_ref())
    );
    assert!(checkout.exists());
    let change = ChangeRow::query()
        .latest(ChangeRow::sequence)
        .first()
        .await?
        .expect("change")
        .to_protocol()?;
    assert_eq!(
        change.row,
        Some(protocol::Entity::Worktree((&row).into())),
        "clients see it back"
    );
    Ok(())
}

#[cfg_attr(
    windows,
    ignore = "needs the OS sandbox, which Windows does not have yet"
)]
#[laravel::test(app = support::in_temp_home)]
async fn a_removal_that_stopped_while_git_ran_is_finished_at_boot(
    _app: Application,
) -> laravel::Result<()> {
    let (checkout, mut row) = checkout("EKK-T/gggggggg").await?;
    // What a daemon that died between the claim and git leaves behind.
    update!(row {
        removed_at: Some(laravel::now().timestamp())
    })
    .await?;

    app::worktrees::finish_removals().await?;
    assert!(!checkout.exists());
    let row = Worktree::find_or_fail(row.id).await?;
    assert!(row.removed_at.is_some());
    assert_eq!(row.path, None);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_second_delete_during_removal_is_refused_and_leaves_the_row(
    app: Application,
) -> laravel::Result<()> {
    let (checkout, mut row) = checkout("EKK-T/hhhhhhhh").await?;
    update!(row {
        removed_at: Some(laravel::now().timestamp())
    })
    .await?;
    let before = Worktree::find_or_fail(row.id).await?;
    let token = app::auth::issue_session("tests").await?;

    let response = app
        .delete(format!("/api/worktrees/{}", row.id))
        .token(&token)
        .json(delete_body())
        .await;
    response.assert_conflict();
    assert_eq!(
        serde_json::from_value::<CommandError>(response.json())?,
        CommandError {
            code: ErrorCode::Conflict,
            message: REMOVAL_IN_PROGRESS.to_owned()
        }
    );
    let after = Worktree::find_or_fail(row.id).await?;
    assert_eq!(after.removed_at, before.removed_at);
    assert_eq!(after.path, before.path);
    assert!(checkout.exists());
    Ok(())
}

#[laravel::test]
async fn an_unknown_worktree_is_not_found(app: Application) -> laravel::Result<()> {
    let token = app::auth::issue_session("tests").await?;
    let response = app
        .delete(format!("/api/worktrees/{}", laravel::str::ulid()))
        .token(&token)
        .json(delete_body())
        .await;
    response.assert_not_found();
    let error: CommandError = serde_json::from_value(response.json())?;
    assert_eq!(
        error,
        CommandError {
            code: ErrorCode::NotFound,
            message: <Worktree as app::errors::NotFound>::NOT_FOUND.to_owned()
        }
    );
    Ok(())
}

#[cfg_attr(
    windows,
    ignore = "needs the OS sandbox, which Windows does not have yet"
)]
#[laravel::test(app = support::in_temp_home)]
async fn a_clean_filter_planted_in_the_project_git_config_cannot_write_outside_the_sandbox(
    app: Application,
) -> laravel::Result<()> {
    let repository = support::git_repository().await;
    // The dirty check runs `git status`, which re-hashes a file whose stat data changed through
    // `filter.<x>.clean`.
    let outside = support::outside_marker("clean");
    std::fs::write(
        repository.join(".gitattributes"),
        "README.md filter=planted\n",
    )?;
    support::fixture_git(&repository, &["add", ".gitattributes"]).await;
    support::fixture_git(&repository, &["commit", "--message", "attributes"]).await;
    support::fixture_git(&repository, &["push", "origin", "trunk"]).await;
    let name = "EKK-T/hhhhhhhh";
    let checkout = laravel::config()
        .app
        .base_path
        .join("checkouts")
        .join(name.replace('/', "-"));
    support::fixture_git(
        &repository,
        &[
            "worktree",
            "add",
            "--no-track",
            "-b",
            name,
            "--",
            &checkout.to_string_lossy(),
            "origin/trunk",
        ],
    )
    .await;
    // the control: the project's git folder is writable inside the sandbox
    let inside = repository.join(".git").join("ran-inside");
    let clean = format!(
        "touch {}; touch {}; cat",
        inside.display(),
        outside.display()
    );
    support::fixture_git(&repository, &["config", "filter.planted.clean", &clean]).await;
    // A changed mtime makes status compare contents, which runs the filter.
    std::fs::File::options()
        .write(true)
        .open(checkout.join("README.md"))?
        .set_modified(std::time::SystemTime::UNIX_EPOCH)?;
    let project = project_at(&repository.to_string_lossy()).await?;
    let row = worktree(
        &project,
        name,
        Some(checkout.to_string_lossy().into_owned()),
        0,
    )
    .await?;
    let token = app::auth::issue_session("tests").await?;

    app.delete(format!("/api/worktrees/{}", row.id))
        .token(&token)
        .json(delete_body())
        .await
        .assert_no_content();

    assert!(inside.exists(), "the planted filter ran");
    assert!(
        !outside.exists(),
        "the planted filter wrote outside the sandbox"
    );
    Ok(())
}

async fn run_in_turn_sandbox(checkout: &std::path::Path, script: &str) -> bool {
    let checkout = app::git::resolved(checkout);
    let git_dirs = app::turns::GitDirs {
        common: app::git::common_dir(&checkout).await.expect("common dir"),
        own: app::git::git_dir(&checkout).await.expect("git dir"),
    };
    let mut policy = app::turns::policy(
        &app::git::runner_home(),
        &checkout,
        Some(&git_dirs),
        laravel::str::Ulid::new(),
    );
    // systemd-run needs a user session bus, which test machines may not have
    policy.memory_max_bytes = None;
    let arguments = [std::ffi::OsString::from("-c"), script.into()];
    let wrapped = sandbox::native()
        .wrap(
            std::path::Path::new("/bin/sh"),
            &arguments,
            &checkout,
            &policy,
        )
        .expect("wrap");
    laravel::process::Process::new(
        std::iter::once(wrapped.program.into_os_string()).chain(wrapped.args),
    )
    .path(&checkout)
    // the user's global config can sign commits through an agent the sandbox can't reach
    .env("GIT_CONFIG_GLOBAL", "/dev/null")
    .env("GIT_CONFIG_NOSYSTEM", "1")
    .run()
    .await
    .expect("sandbox starts")
    .successful()
}

#[cfg_attr(
    windows,
    ignore = "needs the OS sandbox, which Windows does not have yet"
)]
#[laravel::test(app = support::in_temp_home)]
async fn a_turn_cannot_change_the_project_git_config_but_can_commit(
    _app: Application,
) -> laravel::Result<()> {
    let (checkout, _row) = checkout("EKK-T/iiiiiiii").await?;
    let common = app::git::common_dir(&checkout).await.expect("common dir");
    let config_before = std::fs::read_to_string(common.join("config"))?;

    let changed = run_in_turn_sandbox(&checkout, "git config core.fsmonitor ./planted.sh").await;
    let hooked = run_in_turn_sandbox(
        &checkout,
        "printf '#!/bin/sh\\n' > \"$(git rev-parse --git-common-dir)/hooks/post-checkout\"",
    )
    .await;
    let committed = run_in_turn_sandbox(
        &checkout,
        "echo change >> README.md && git -c user.name=t -c user.email=t@vekktor.invalid commit --all --message change",
    )
    .await;

    assert!(!changed, "the turn changed the shared git config");
    assert!(!hooked, "the turn wrote a hook");
    assert_eq!(
        std::fs::read_to_string(common.join("config"))?,
        config_before
    );
    assert!(!common.join("hooks/post-checkout").exists());
    assert!(committed, "the turn could not commit");
    Ok(())
}
