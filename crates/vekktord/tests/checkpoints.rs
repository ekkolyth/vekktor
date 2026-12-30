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
