mod support;

use support::Client;

use app::models::{Message, PrLink, PrState, Question, QuestionStatus, Thread, Turn};
use app::session_cleanup::delete_claude_session_in;
use app::workflows::DeleteThread;
use laravel::queue;
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use laravel::workflow;
use protocol::{Provider, ThreadAction, ThreadId, UpdateThread, WorktreeChoice};

const SESSION: &str = "4c0d1f0e-6c8e-4b8f-9b37-2f5f3b1a9d21";

#[laravel::test]
fn claude_transcripts_and_sidecars_are_removed() {
    let config = tempfile::tempdir().unwrap();
    let project = config.path().join("projects/-home-ekko-repo");
    std::fs::create_dir_all(project.join(SESSION).join("subagents")).unwrap();
    std::fs::write(project.join(format!("{SESSION}.jsonl")), "{}").unwrap();
    std::fs::write(project.join(SESSION).join("subagents/a.jsonl"), "{}").unwrap();
    std::fs::write(project.join("other.jsonl"), "{}").unwrap();

    delete_claude_session_in(config.path(), SESSION).unwrap();

    assert!(!project.join(format!("{SESSION}.jsonl")).exists());
    assert!(!project.join(SESSION).exists());
    assert!(project.join("other.jsonl").exists());
}

#[cfg(unix)]
#[laravel::test]
fn invalid_ids_and_symlinked_projects_are_refused() {
    let config = tempfile::tempdir().unwrap();
    assert_eq!(
        delete_claude_session_in(config.path(), "../etc")
            .unwrap_err()
            .to_string(),
        "Invalid Claude session ID."
    );
    std::fs::create_dir_all(config.path().join("projects")).unwrap();
    std::os::unix::fs::symlink("/tmp", config.path().join("projects/evil")).unwrap();
    assert_eq!(
        delete_claude_session_in(config.path(), SESSION)
            .unwrap_err()
            .to_string(),
        "Unsafe or changed Claude project directory."
    );
}

fn create_body(id: ThreadId) -> protocol::CreateThread {
    protocol::CreateThread {
        model_options: Default::default(),
        interaction_mode: Default::default(),
        permission_mode: Default::default(),
        command_id: support::command_id(),
        id,
        project_id: None,
        worktree: WorktreeChoice::New,
        provider: Provider::Claude,
        model: "claude-sonnet-5-5".into(),
        content: "go".into(),
        attachment_ids: vec![],
    }
}

async fn archived_chat(app: &Application, token: &str) -> ThreadId {
    let id = ThreadId(laravel::str::Ulid::new());
    app.post("/api/threads")
        .client(token)
        .json(&create_body(id))
        .await
        .assert_no_content();
    app.patch(&format!("/api/threads/{}", id.0))
        .client(token)
        .json(&UpdateThread {
            command_id: support::command_id(),
            action: ThreadAction::Archive,
        })
        .await
        .assert_no_content();
    id
}

async fn delete(app: &Application, token: &str, id: ThreadId) -> TestResponse {
    app.delete(&format!("/api/threads/{}", id.0))
        .client(token)
        .json(&protocol::CommandOnly {
            command_id: support::command_id(),
        })
        .await
}

#[laravel::test]
async fn only_archived_threads_can_be_deleted(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let id = ThreadId(laravel::str::Ulid::new());
    app.post("/api/threads")
        .client(&token)
        .json(&create_body(id))
        .await
        .assert_no_content();

    delete(&app, &token, id)
        .await
        .assert_unprocessable()
        .assert_json(serde_json::json!({ "code": "invalid", "message": "Archive the thread before deleting it." }));
    Ok(())
}

#[laravel::test]
async fn delete_marks_the_thread_and_starts_cleanup(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let workflows = workflow::fake();
    let token = support::token().await;
    let id = archived_chat(&app, &token).await;

    delete(&app, &token, id).await.assert_no_content();

    assert!(Thread::find(id.0).await?.unwrap().deleted_at.is_some());
    workflows.assert_started_where::<DeleteThread>(|run| run.thread_id == id);
    Ok(())
}

#[laravel::test]
async fn deleting_a_missing_thread_is_not_found(app: Application) -> laravel::Result<()> {
    let token = support::token().await;
    delete(&app, &token, ThreadId(laravel::str::Ulid::new()))
        .await
        .assert_not_found()
        .assert_json(serde_json::json!({ "code": "not_found", "message": "Thread not found." }));
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn cleanup_removes_rows_and_folders_then_the_thread(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let id = archived_chat(&app, &token).await;
    let home = laravel::config().app.base_path.clone();
    for folder in ["chats", "attachments", "secrets"] {
        std::fs::create_dir_all(home.join(folder).join(id.0.to_string()))?;
    }
    app::secrets::store_values(
        id.0,
        laravel::str::Ulid::new(),
        None,
        &std::collections::BTreeMap::from([("K".to_owned(), "v".to_owned())]),
    )
    .await?;
    assert_eq!(app::secrets::redactions(id.0).await?, ["v"]);
    let mut thread = Thread::find(id.0).await?.unwrap();
    laravel::model::update!(thread {
        deleted_at: Some(laravel::now().timestamp())
    })
    .await?;

    let turn = Turn::query()
        .filter(Turn::thread_id.eq(id.0))
        .first()
        .await?
        .unwrap();
    laravel::model::create!(Question {
        thread_id: id.0,
        turn_id: turn.id,
        tool_use_id: "toolu_01",
        questions: laravel::db::Json(Vec::new()),
        status: QuestionStatus::Open,
        answers: laravel::db::Json(Vec::new()),
        created_at: laravel::now().timestamp(),
    })
    .await?;
    laravel::model::create!(PrLink {
        thread_id: id.0,
        repo: "ekkolyth/ekko-os",
        number: 240,
        url: "https://github.com/ekkolyth/ekko-os/pull/240",
        state: PrState::Open,
        created_at: laravel::now().timestamp(),
        updated_at: laravel::now().timestamp(),
    })
    .await?;

    let run = app
        .workflow(DeleteThread { thread_id: id })
        .with_step("close session", ())
        .await;

    run.assert_completed();
    assert!(Thread::find(id.0).await?.is_none());
    assert_eq!(
        Message::query()
            .filter(Message::thread_id.eq(id.0))
            .count()
            .await?,
        0
    );
    assert_eq!(
        Turn::query()
            .filter(Turn::thread_id.eq(id.0))
            .count()
            .await?,
        0
    );
    assert_eq!(
        Question::query()
            .filter(Question::thread_id.eq(id.0))
            .count()
            .await?,
        0
    );
    assert_eq!(
        PrLink::query()
            .filter(PrLink::thread_id.eq(id.0))
            .count()
            .await?,
        0
    );
    assert!(app::secrets::redactions(id.0).await?.is_empty());
    for folder in ["chats", "attachments", "secrets"] {
        assert!(!home.join(folder).join(id.0.to_string()).exists());
    }
    assert!(
        support::changes("thread")
            .await
            .iter()
            .any(|(op, _)| op == "delete")
    );
    Ok(())
}

#[laravel::test]
async fn cleanup_waits_for_an_active_turn(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let id = archived_chat(&app, &token).await;
    let mut turn = Turn::query()
        .filter(Turn::thread_id.eq(id.0))
        .first()
        .await?
        .unwrap();
    laravel::model::update!(turn {
        status: app::models::TurnStatus::Running
    })
    .await?;

    let run = app
        .workflow(DeleteThread { thread_id: id })
        .with_step("close session", ())
        .await;
    run.assert_sleeping();

    app::threads::finish_turn(
        Turn::find(turn.id).await?.unwrap(),
        app::threads::TurnEnd::Interrupted,
    )
    .await?;
    app.travel(5.seconds());
    run.advance().await.assert_completed();
    assert!(Thread::find(id.0).await?.is_none());
    Ok(())
}

/// A project and a ready worktree row at `path`, and a deleted thread using it.
async fn deleted_thread_in_worktree(
    repository: &std::path::Path,
    path: &std::path::Path,
    removed_at: Option<laravel::time::Timestamp>,
) -> laravel::Result<(app::models::Worktree, Thread)> {
    let now = laravel::now().timestamp();
    let project = laravel::model::create!(app::models::Project {
        key: "EKK",
        name: "EkkoOS",
        path: repository.to_string_lossy().into_owned(),
        default_branch: Some("trunk".to_owned()),
        setup_commands: laravel::db::Json(Vec::<String>::new()),
        env_globs: laravel::db::Json(Vec::<String>::new()),
    })
    .await?;
    let worktree = laravel::model::create!(app::models::Worktree {
        project_id: project.id,
        name: "EKK-T/01jf0000",
        folder: "EKK-T-01jf0000",
        branch: "EKK-T/01jf0000",
        path: Some(path.to_string_lossy().into_owned()),
        setup_status: app::models::SetupStatus::Ready,
        created_at: now,
        last_used_at: now,
        removed_at,
    })
    .await?;
    let thread = laravel::model::create!(Thread {
        project_id: Some(project.id),
        worktree_id: Some(worktree.id),
        title: "Fix the login redirect",
        provider: app::models::Provider::Claude,
        model: "claude-sonnet-5-5",
        archived_at: Some(now),
        deleted_at: Some(now),
        created_at: now,
        last_message_at: now,
    })
    .await?;
    Ok((worktree, thread))
}

#[cfg_attr(
    windows,
    ignore = "needs the OS sandbox, which Windows does not have yet"
)]
#[laravel::test(app = support::in_temp_home)]
async fn cleanup_removes_a_worktree_no_other_thread_uses(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let repository = support::git_repository().await;
    let path = repository.parent().unwrap().join("EKK-T-01jf0000");
    support::fixture_git(
        &repository,
        &[
            "worktree",
            "add",
            "-b",
            "EKK-T/01jf0000",
            "--",
            path.to_str().unwrap(),
        ],
    )
    .await;
    let (worktree, thread) = deleted_thread_in_worktree(&repository, &path, None).await?;

    app.workflow(DeleteThread {
        thread_id: ThreadId(thread.id),
    })
    .with_step("close session", ())
    .await
    .assert_completed();

    let worktree = app::models::Worktree::find(worktree.id).await?.unwrap();
    assert!(worktree.removed_at.is_some() && worktree.path.is_none());
    assert!(!path.exists());
    assert!(support::changes("worktree").await.iter().any(
        |(_, row)| matches!(row, Some(protocol::Entity::Worktree(w)) if w.removed_at.is_some())
    ));
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn cleanup_leaves_a_worktree_another_removal_is_running_on(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let repository = support::git_repository().await;
    let path = repository.parent().unwrap().join("EKK-T-01jf0000");
    support::fixture_git(
        &repository,
        &[
            "worktree",
            "add",
            "-b",
            "EKK-T/01jf0000",
            "--",
            path.to_str().unwrap(),
        ],
    )
    .await;
    let removing = Some(laravel::now().timestamp());
    let (worktree, thread) = deleted_thread_in_worktree(&repository, &path, removing).await?;

    app.workflow(DeleteThread {
        thread_id: ThreadId(thread.id),
    })
    .with_step("close session", ())
    .await
    .assert_completed();

    assert!(Thread::find(thread.id).await?.is_none());
    let worktree = app::models::Worktree::find(worktree.id).await?.unwrap();
    assert!(worktree.path.is_some());
    assert!(path.exists());
    Ok(())
}

#[laravel::test]
async fn a_failing_session_close_keeps_retrying(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let now = laravel::now().timestamp();
    let thread = laravel::model::create!(Thread {
        title: "Fix the login redirect",
        provider: app::models::Provider::Claude,
        model: "claude-sonnet-5-5",
        provider_session_id: Some("../etc".to_owned()),
        archived_at: Some(now),
        deleted_at: Some(now),
        created_at: now,
        last_message_at: now,
    })
    .await?;

    let run = app
        .workflow(DeleteThread {
            thread_id: ThreadId(thread.id),
        })
        .await;
    run.assert_step_tries("close session", 1);
    app.travel(5.seconds());
    run.advance().await;
    run.assert_step_tries("close session", 2);
    app.travel(30.seconds());
    run.advance().await;
    run.assert_step_tries("close session", 3);
    // the last delay is five minutes, and it repeats
    for tries in 4..6 {
        app.travel(4.minutes());
        run.advance().await;
        run.assert_step_tries("close session", tries - 1);
        app.travel(1.minutes());
        run.advance().await;
        run.assert_retrying("close session")
            .assert_step_tries("close session", tries);
    }
    assert!(Thread::find(thread.id).await?.is_some());
    Ok(())
}

#[laravel::test]
async fn only_archives_older_than_a_week_are_purged(app: Application) -> laravel::Result<()> {
    use laravel::model::update;
    let _queue = queue::fake();
    let workflows = workflow::fake();
    let token = support::token().await;
    let id = archived_chat(&app, &token).await;
    app::thread_lifecycle::purge().await?;
    let mut thread = Thread::find_or_fail(id.0).await?;
    assert!(thread.deleted_at.is_none());
    let old = laravel::now().timestamp() - laravel::time::SignedDuration::from_hours(169);
    update!(thread {
        archived_at: Some(old)
    })
    .await?;
    app::thread_lifecycle::purge().await?;
    workflows.assert_started_where::<DeleteThread>(|run| run.thread_id == id);
    Ok(())
}
