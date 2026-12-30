mod support;

use app::checkpoints::{capture, restore};
use laravel::testing::prelude::*;

#[laravel::test(app = support::in_temp_home)]
async fn refuses_later_edits_and_preserves_the_real_index(
    _app: Application,
) -> laravel::Result<()> {
    let cwd = support::git_repository().await;
    let file = cwd.join("README.md");
    let thread = laravel::str::ulid();
    let turn = laravel::str::ulid();
    std::fs::write(&file, "staged").unwrap();
    support::fixture_git(&cwd, &["add", "README.md"]).await;
    let index = std::fs::read(cwd.join(".git/index")).unwrap();
    std::fs::write(&file, "before").unwrap();
    capture(&cwd, thread, turn, "before").await?;
    std::fs::write(&file, "after").unwrap();
    std::fs::write(cwd.join("new"), "created").unwrap();
    capture(&cwd, thread, turn, "after").await?;
    std::fs::write(&file, "later").unwrap();
    assert!(restore(&cwd, thread, turn, turn).await.is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "later");
    std::fs::write(&file, "after").unwrap();
    restore(&cwd, thread, turn, turn).await?;
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "before");
    assert!(!cwd.join("new").exists());
    assert_eq!(std::fs::read(cwd.join(".git/index")).unwrap(), index);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn rewinding_removes_both_sides_and_invalidates_the_session(
    _app: Application,
) -> laravel::Result<()> {
    use app::models::{Message, Role, Thread, TurnStatus};
    use laravel::model::{create, update};
    let seed = support::seed().await?;
    let id = seed.thread.id;
    let mut turn = seed.turn;
    let earlier = create!(Message {
        thread_id: id,
        role: Role::User,
        content: "Earlier",
        created_at: seed.thread.created_at
    })
    .await?;
    let command = protocol::Rewind {
        command_id: protocol::CommandId::new(),
        message_id: protocol::MessageId(seed.user_message.id),
        restore_files: false,
    };
    assert!(app::checkpoints::rewind(id, command.clone()).await.is_err());
    update!(turn {
        status: TurnStatus::Completed
    })
    .await?;
    assert!(app::checkpoints::rewind(id, command.clone()).await.is_err());
    seed.queued_message.delete().await?;
    app::checkpoints::rewind(id, command.clone()).await?;
    app::checkpoints::rewind(id, command).await?;
    assert!(Message::find(earlier.id).await?.is_some());
    assert!(Message::find(seed.user_message.id).await?.is_none());
    assert!(Message::find(seed.assistant_message.id).await?.is_none());
    assert!(
        Thread::find_or_fail(id)
            .await?
            .provider_session_id
            .is_none()
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn diff_scopes_include_new_files_but_skip_ignored_files(
    _app: Application,
) -> laravel::Result<()> {
    use laravel::model::update;
    let cwd = support::git_repository().await;
    let seed = support::seed().await?;
    let mut tree = seed.worktree;
    update!(tree {
        path: Some(cwd.to_string_lossy().into_owned()),
        base_branch: Some("trunk".to_owned())
    })
    .await?;
    let id = seed.thread.id;
    let turn = seed.turn.id;
    capture(&cwd, id, turn, "before").await?;
    std::fs::write(cwd.join(".env.local"), "ignored").unwrap();
    std::fs::write(cwd.join("new"), "created").unwrap();
    capture(&cwd, id, turn, "after").await?;
    for (scope, key) in [
        ("working", String::new()),
        ("branch", String::new()),
        ("turn", turn.to_string()),
    ] {
        let diff = app::checkpoints::diff(id, scope, &key).await?;
        assert!(diff.patch.contains("+created"));
        assert!(!diff.patch.contains("ignored"));
    }
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn fork_stops_at_the_reply_and_retries_once(_app: Application) -> laravel::Result<()> {
    use app::models::{Message, Role, Thread};
    use laravel::model::{create, update};
    let seed = support::seed().await?;
    let mut reply = seed.assistant_message;
    let command = protocol::Fork {
        command_id: protocol::CommandId::new(),
        thread_id: protocol::ThreadId::new(),
        message_id: protocol::MessageId(reply.id),
    };
    assert!(app::threads::fork(command.clone()).await.is_err());
    update!(reply {
        error: None,
        fork_point: Some(laravel::db::Json(("source".to_owned(), "point".to_owned())))
    })
    .await?;
    create!(Message {
        thread_id: seed.thread.id,
        role: Role::User,
        content: "later",
        created_at: laravel::now().timestamp()
    })
    .await?;
    app::threads::fork(command.clone()).await?;
    app::threads::fork(command.clone()).await?;
    let child = Thread::find_or_fail(command.thread_id.0).await?;
    assert_eq!(child.forked_from.unwrap().0.message_id, command.message_id);
    assert_eq!(child.pending_fork.unwrap().0.1, "point");
    assert!(child.provider_session_id.is_none());
    let rows = Message::query()
        .filter(Message::thread_id.eq(child.id))
        .get()
        .await?;
    assert!(rows.iter().any(|m| m.content == reply.content));
    assert!(!rows.iter().any(|m| m.content == "later"));
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn diff_reads_a_managed_worktree_inside_the_runner_home(
    _app: Application,
) -> laravel::Result<()> {
    use laravel::model::update;
    let source = support::git_repository().await;
    let temp = tempfile::tempdir().unwrap();
    support::fixture_git(
        temp.path(),
        &["clone", source.to_str().unwrap(), "original"],
    )
    .await;
    let repo = temp.path().join("original");
    let seed = support::seed().await?;
    let mut tree = seed.worktree;
    let checkout = app::git::runner_home()
        .join("worktrees")
        .join(tree.project_id.to_string())
        .join("demo");
    std::fs::create_dir_all(checkout.parent().unwrap()).unwrap();
    support::fixture_git(
        &repo,
        &[
            "worktree",
            "add",
            "--detach",
            checkout.to_str().unwrap(),
            "HEAD",
        ],
    )
    .await;
    update!(tree {
        path: Some(checkout.to_string_lossy().into_owned())
    })
    .await?;
    std::fs::write(checkout.join("README.md"), "changed\n").unwrap();
    let diff = app::checkpoints::diff(seed.thread.id, "working", "").await?;
    assert!(diff.patch.contains("+changed"));
    Ok(())
}
