mod support;

use app::jobs::RunTurn;
use app::models::{Message, Question, QuestionStatus, Thread, Turn, TurnStatus};
use app::threads::{parse_content, placeholder_title, require_model};
use laravel::queue;
use laravel::testing::prelude::*;
use protocol::{CreateThread, Provider, ThreadId, WorktreeChoice};
use support::Client;

fn chat(thread_id: ThreadId, content: &str) -> CreateThread {
    CreateThread {
        model_options: Default::default(),
        interaction_mode: Default::default(),
        permission_mode: Default::default(),
        command_id: support::command_id(),
        id: thread_id,
        project_id: None,
        worktree: WorktreeChoice::New,
        provider: Provider::Claude,
        model: "claude-sonnet-5-5".into(),
        content: content.into(),
        attachment_ids: vec![],
    }
}

fn message(content: &str, model: &str) -> protocol::SendMessage {
    protocol::SendMessage {
        model_options: Default::default(),
        command_id: support::command_id(),
        content: content.into(),
        model: model.into(),
        attachment_ids: vec![],
    }
}

#[laravel::test]
fn content_is_trimmed_and_bounded() {
    assert_eq!(parse_content("  hi \n").unwrap(), "hi");
    assert_eq!(
        parse_content("   ").unwrap_err().to_string(),
        "Write a message first."
    );
    assert!(parse_content(&"a".repeat(8000)).is_ok());
    assert_eq!(
        parse_content(&"a".repeat(8001)).unwrap_err().to_string(),
        "That message is too long."
    );
    // JS counts UTF-16 units: 4000 emoji = 8000 units passes, 4001 fails
    assert!(parse_content(&"😀".repeat(4000)).is_ok());
    assert!(parse_content(&"😀".repeat(4001)).is_err());
}

#[laravel::test]
fn unknown_models_are_refused() {
    assert!(require_model(Provider::Claude, "claude-sonnet-5-5").is_ok());
    assert_eq!(
        require_model(Provider::Codex, "claude-sonnet-5-5")
            .unwrap_err()
            .to_string(),
        "That model isn't available."
    );
}

#[laravel::test]
fn placeholder_titles_take_six_words() {
    assert_eq!(
        placeholder_title("  fix   the build on main before the release please "),
        "fix the build on main before"
    );
    assert_eq!(placeholder_title(&"x".repeat(80)).len(), 60);
}

#[laravel::test]
async fn a_chat_thread_starts_with_a_pending_turn(app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let thread_id = ThreadId(laravel::str::Ulid::new());

    app.post("/api/threads")
        .client(&support::token().await)
        .json(&chat(thread_id, "  Fix the flaky test in ci "))
        .await
        .assert_no_content();

    let thread = Thread::find(thread_id.0).await?.expect("thread row");
    assert_eq!(thread.title, "Fix the flaky test in ci");
    assert!(thread.read_at.is_some());
    let turn = Turn::query()
        .filter(Turn::thread_id.eq(thread_id.0))
        .first()
        .await?
        .expect("turn");
    assert_eq!(turn.status, TurnStatus::Pending);
    let message = Message::find(turn.user_message_id)
        .await?
        .expect("user message");
    assert_eq!(message.content, "Fix the flaky test in ci");
    queue.assert_pushed_where::<RunTurn>(|job| job.turn_id.0 == turn.id);

    for entity in ["thread", "message", "turn"] {
        let rows = support::changes(entity).await;
        assert!(
            rows.iter().any(|(op, row)| op == "upsert" && row.is_some()),
            "{entity} change missing"
        );
    }
    Ok(())
}

#[laravel::test]
async fn a_message_during_a_reply_is_queued(app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let token = support::token().await;
    let thread_id = ThreadId(laravel::str::Ulid::new());
    app.post("/api/threads")
        .client(&token)
        .json(&chat(thread_id, "first"))
        .await
        .assert_no_content();

    app.post(&format!("/api/threads/{}/messages", thread_id.0))
        .client(&token)
        .json(&message("second", "claude-opus-5-5"))
        .await
        .assert_no_content();

    let queued = app::models::QueuedMessage::query()
        .filter(app::models::QueuedMessage::thread_id.eq(thread_id.0))
        .get()
        .await?;
    assert_eq!(queued.len(), 1);
    assert_eq!(
        (
            queued[0].content.as_str(),
            queued[0].model.as_str(),
            queued[0].send_now_requested
        ),
        ("second", "claude-opus-5-5", false)
    );
    queue.assert_pushed_times::<RunTurn>(1);
    Ok(())
}

#[laravel::test]
async fn a_replayed_command_does_nothing(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let body = chat(ThreadId(laravel::str::Ulid::new()), "once");
    app.post("/api/threads")
        .client(&token)
        .json(&body)
        .await
        .assert_no_content();
    app.post("/api/threads")
        .client(&token)
        .json(&body)
        .await
        .assert_no_content();
    assert_eq!(Turn::query().count().await?, 1);
    Ok(())
}

#[laravel::test]
async fn a_message_on_a_removed_worktree_recreates_it(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let workflows = laravel::workflow::fake();
    let token = support::token().await;
    let now = laravel::now().timestamp();
    let project = laravel::model::create!(app::models::Project {
        key: "EKK",
        name: "EkkoOS",
        path: "/tmp/ekk",
        default_branch: Some("main".to_owned()),
        setup_commands: laravel::db::Json(Vec::<String>::new()),
        env_globs: laravel::db::Json(Vec::<String>::new()),
    })
    .await?;
    let worktree = laravel::model::create!(app::models::Worktree {
        project_id: project.id,
        name: "EKK-T/01jf0000",
        folder: "EKK-T-01jf0000",
        branch: "EKK-T/01jf0000",
        setup_status: app::models::SetupStatus::Ready,
        created_at: now,
        last_used_at: now,
        removed_at: Some(now),
    })
    .await?;
    let thread = laravel::model::create!(Thread {
        project_id: Some(project.id),
        worktree_id: Some(worktree.id),
        title: "Fix the login redirect",
        provider: app::models::Provider::Claude,
        model: "claude-sonnet-5-5",
        created_at: now,
        last_message_at: now,
    })
    .await?;

    app.post(&format!("/api/threads/{}/messages", thread.id))
        .client(&token)
        .json(&message("again", "claude-sonnet-5-5"))
        .await
        .assert_no_content();

    let worktree = app::models::Worktree::find(worktree.id).await?.unwrap();
    assert_eq!(
        (worktree.removed_at, worktree.path, worktree.setup_status),
        (None, None, app::models::SetupStatus::Pending)
    );
    assert_eq!(
        (
            worktree.name.as_str(),
            worktree.folder.as_str(),
            worktree.branch.as_str()
        ),
        ("EKK-T/01jf0000", "EKK-T-01jf0000", "EKK-T/01jf0000")
    );
    workflows.assert_started_where::<app::workflows::SetupWorktree>(|setup| {
        setup.worktree_id == worktree.id
    });
    Ok(())
}

#[laravel::test]
async fn interrupting_a_pending_turn_finishes_it(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let thread_id = ThreadId(laravel::str::Ulid::new());
    app.post("/api/threads")
        .client(&token)
        .json(&chat(thread_id, "go"))
        .await
        .assert_no_content();

    app.post(&format!("/api/threads/{}/interrupt", thread_id.0))
        .client(&token)
        .json(&protocol::CommandOnly {
            command_id: support::command_id(),
        })
        .await
        .assert_no_content();

    let turn = Turn::query()
        .filter(Turn::thread_id.eq(thread_id.0))
        .first()
        .await?
        .unwrap();
    assert_eq!(turn.status, TurnStatus::Interrupted);
    Ok(())
}

#[laravel::test]
async fn interrupting_a_running_turn_sets_the_flag(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let thread_id = ThreadId(laravel::str::Ulid::new());
    app.post("/api/threads")
        .client(&token)
        .json(&chat(thread_id, "go"))
        .await
        .assert_no_content();
    let mut turn = Turn::query()
        .filter(Turn::thread_id.eq(thread_id.0))
        .first()
        .await?
        .unwrap();
    laravel::model::update!(turn {
        status: TurnStatus::Running
    })
    .await?;

    app.post(&format!("/api/threads/{}/interrupt", thread_id.0))
        .client(&token)
        .json(&protocol::CommandOnly {
            command_id: support::command_id(),
        })
        .await
        .assert_no_content();

    let turn = Turn::find(turn.id).await?.unwrap();
    assert_eq!(
        (turn.status, turn.interrupt_requested),
        (TurnStatus::Running, true)
    );
    Ok(())
}

#[laravel::test]
async fn interrupting_an_unknown_thread_is_not_found(app: Application) -> laravel::Result<()> {
    app.post(&format!(
        "/api/threads/{}/interrupt",
        laravel::str::Ulid::new()
    ))
    .client(&support::token().await)
    .json(&protocol::CommandOnly {
        command_id: support::command_id(),
    })
    .await
    .assert_not_found()
    .assert_json(serde_json::json!({ "code": "not_found", "message": "Thread not found." }));
    Ok(())
}

#[laravel::test]
async fn finishing_promotes_the_oldest_queued_message(app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let token = support::token().await;
    let thread_id = ThreadId(laravel::str::Ulid::new());
    app.post("/api/threads")
        .client(&token)
        .json(&chat(thread_id, "first"))
        .await
        .assert_no_content();
    for content in ["second", "third"] {
        app.post(&format!("/api/threads/{}/messages", thread_id.0))
            .client(&token)
            .json(&message(content, "claude-sonnet-5-5"))
            .await
            .assert_no_content();
    }
    let turn = Turn::query()
        .filter(Turn::thread_id.eq(thread_id.0))
        .first()
        .await?
        .unwrap();

    app::threads::finish_turn(turn, app::threads::TurnEnd::Completed).await?;

    let turns = Turn::query()
        .filter(Turn::thread_id.eq(thread_id.0))
        .order_by(Turn::created_at.asc())
        .get()
        .await?;
    assert_eq!(turns.len(), 2);
    assert_eq!(
        Message::find(turns[1].user_message_id)
            .await?
            .unwrap()
            .content,
        "second"
    );
    assert_eq!(app::models::QueuedMessage::query().count().await?, 1);
    queue.assert_pushed_times::<RunTurn>(2);
    Ok(())
}

#[laravel::test]
async fn a_stopped_reply_holds_the_queue(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let thread_id = ThreadId(laravel::str::Ulid::new());
    app.post("/api/threads")
        .client(&token)
        .json(&chat(thread_id, "first"))
        .await
        .assert_no_content();
    app.post(&format!("/api/threads/{}/messages", thread_id.0))
        .client(&token)
        .json(&message("second", "claude-sonnet-5-5"))
        .await
        .assert_no_content();
    let turn = Turn::query()
        .filter(Turn::thread_id.eq(thread_id.0))
        .first()
        .await?
        .unwrap();

    app::threads::finish_turn(turn, app::threads::TurnEnd::Interrupted).await?;

    assert_eq!(
        Turn::query()
            .filter(Turn::thread_id.eq(thread_id.0))
            .count()
            .await?,
        1
    );
    assert_eq!(app::models::QueuedMessage::query().count().await?, 1);
    Ok(())
}

#[laravel::test]
async fn an_interrupt_request_overrides_a_failure(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let thread_id = ThreadId(laravel::str::Ulid::new());
    app.post("/api/threads")
        .client(&token)
        .json(&chat(thread_id, "go"))
        .await
        .assert_no_content();
    let mut turn = Turn::query()
        .filter(Turn::thread_id.eq(thread_id.0))
        .first()
        .await?
        .unwrap();
    laravel::model::update!(turn {
        status: TurnStatus::Running,
        interrupt_requested: true
    })
    .await?;

    app::threads::finish_turn(
        turn.clone(),
        app::threads::TurnEnd::Failed {
            error: "boom".into(),
            usage_limited: true,
            usage_resets_at: None,
        },
    )
    .await?;

    let turn = Turn::find(turn.id).await?.unwrap();
    assert_eq!(
        (turn.status, turn.error, turn.usage_limited),
        (TurnStatus::Interrupted, None, false)
    );
    Ok(())
}

#[laravel::test]
async fn a_message_page_matches_the_contract(app: Application) -> laravel::Result<()> {
    let seeded = support::seed().await?;
    let token = support::token().await;
    let response = app
        .get(&format!("/api/threads/{}/messages", seeded.thread.id))
        .client(&token)
        .await;
    response.assert_ok();
    let body = response.json();
    let page: protocol::MessagePage =
        serde_json::from_value(body.clone()).expect("decodes as protocol::MessagePage");
    support::assert_same_shape(&body, &support::sample("message-page.json"), "message-page");
    assert_eq!(page.messages.len(), 2);
    assert!(
        page.messages
            .windows(2)
            .all(|pair| pair[0].created_at <= pair[1].created_at),
        "oldest first on the wire"
    );
    assert_eq!(
        page.checklist.is_some(),
        app::checklist::view(ThreadId(seeded.thread.id))
            .await?
            .is_some()
    );
    Ok(())
}

#[laravel::test]
async fn a_message_page_carries_settled_questions_only(app: Application) -> laravel::Result<()> {
    let seeded = support::seed().await?;
    let mut answered = seeded.question.clone();
    laravel::model::update!(answered {
        status: QuestionStatus::Answered
    })
    .await?;
    let open = laravel::model::create!(Question {
        thread_id: seeded.thread.id,
        turn_id: seeded.turn.id,
        tool_use_id: "toolu_02",
        questions: laravel::db::Json(Vec::new()),
        status: QuestionStatus::Open,
        answers: laravel::db::Json(Vec::new()),
        created_at: seeded.question.created_at,
    })
    .await?;
    let token = support::token().await;
    let page: protocol::MessagePage = serde_json::from_value(
        app.get(&format!("/api/threads/{}/messages", seeded.thread.id))
            .client(&token)
            .await
            .json(),
    )?;
    let ids: Vec<_> = page
        .questions
        .iter()
        .map(|question| question.id.0)
        .collect();
    assert_eq!(ids, vec![answered.id]);
    assert!(!ids.contains(&open.id));
    let turn_ids: Vec<_> = page.turns.iter().map(|turn| turn.id.0).collect();
    assert_eq!(turn_ids, vec![seeded.turn.id]);
    assert!(page.messages.iter().all(|message| !message.hidden));
    Ok(())
}

#[laravel::test]
async fn message_pages_hold_fifty_and_page_backwards(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let thread_id = ThreadId(laravel::str::Ulid::new());
    app.post("/api/threads")
        .client(&token)
        .json(&chat(thread_id, "first"))
        .await
        .assert_no_content();
    let start = laravel::now().timestamp();
    for n in 1..=app::threads::PAGE_SIZE as i64 {
        laravel::model::create!(app::models::Message {
            thread_id: thread_id.0,
            role: app::models::Role::User,
            content: format!("message {n}"),
            created_at: start + laravel::time::SignedDuration::from_secs(n),
        })
        .await?;
    }

    let hits = app
        .post(&format!("/api/threads/{}/find", thread_id.0))
        .client(&token)
        .json(&protocol::Search {
            query: "FIRST".into(),
        })
        .await;
    hits.assert_ok();
    assert_eq!(hits.json().as_array().unwrap().len(), 1);
    // settled questions on each side of the page boundary, and one exactly on it
    let turn = app::models::Turn::query()
        .filter(app::models::Turn::thread_id.eq(thread_id.0))
        .first()
        .await?
        .unwrap();
    let mut question_ids = Vec::new();
    for offset in [0, 1, 2] {
        let question = laravel::model::create!(app::models::Question {
            thread_id: thread_id.0,
            turn_id: turn.id,
            tool_use_id: format!("toolu_{offset}"),
            questions: laravel::db::Json(Vec::new()),
            status: app::models::QuestionStatus::Answered,
            answers: laravel::db::Json(Vec::new()),
            created_at: start + laravel::time::SignedDuration::from_secs(offset),
        })
        .await?;
        question_ids.push(question.id);
    }
    let [before_the_page, on_the_boundary, inside_the_page] = question_ids[..] else {
        unreachable!()
    };

    let first: protocol::MessagePage = serde_json::from_value(
        app.get(&format!("/api/threads/{}/messages", thread_id.0))
            .client(&token)
            .await
            .json(),
    )
    .expect("MessagePage");
    assert_eq!((first.messages.len(), first.has_more), (50, true));
    assert_eq!(
        first
            .questions
            .iter()
            .map(|question| question.id.0)
            .collect::<Vec<_>>(),
        vec![on_the_boundary, inside_the_page],
        "the first page takes questions from its oldest message on"
    );
    assert_eq!(first.messages.last().unwrap().content, "message 50");
    assert_eq!(first.messages[0].content, "message 1");

    let before = first.messages[0].id;
    let older: protocol::MessagePage = serde_json::from_value(
        app.get(&format!(
            "/api/threads/{}/messages?before={}",
            thread_id.0, before.0
        ))
        .client(&token)
        .await
        .json(),
    )
    .expect("MessagePage");
    assert_eq!((older.messages.len(), older.has_more), (1, false));
    assert_eq!(older.messages[0].content, "first");
    assert_eq!(
        older
            .questions
            .iter()
            .map(|question| question.id.0)
            .collect::<Vec<_>>(),
        vec![before_the_page],
        "the older page stops short of the cursor message's time"
    );
    assert!(
        older.checklist.is_none()
            && older.checklist_tasks.is_empty()
            && older.checklist_agent_runs.is_empty(),
        "only the first page carries checklist rows"
    );
    Ok(())
}

#[laravel::test]
async fn an_unknown_page_cursor_is_not_reported_as_a_missing_thread(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let thread_id = ThreadId(laravel::str::Ulid::new());
    app.post("/api/threads")
        .client(&token)
        .json(&chat(thread_id, "first"))
        .await
        .assert_no_content();

    app.get(&format!(
        "/api/threads/{}/messages?before={}",
        thread_id.0,
        laravel::str::Ulid::new()
    ))
    .client(&token)
    .await
    .assert_not_found()
    .assert_json(serde_json::json!({
        "code": "not_found",
        "message": app::errors::NOT_FOUND_FALLBACK,
    }));
    Ok(())
}

async fn staged(thread_id: ThreadId, expires_in_seconds: i64) -> app::models::Attachment {
    let now = laravel::now().timestamp();
    laravel::model::create!(app::models::Attachment {
        thread_id: thread_id.0,
        name: "notes.md",
        mime: "text/markdown",
        size_bytes: 12,
        storage_path: "attachments/notes.md",
        created_at: now,
        expires_at: Some(now + laravel::time::SignedDuration::from_secs(expires_in_seconds)),
    })
    .await
    .expect("staged attachment")
}

/// A chat thread whose first reply already finished, so the next message starts a turn.
async fn idle_chat(app: &Application, token: &str) -> laravel::Result<ThreadId> {
    let thread_id = ThreadId(laravel::str::Ulid::new());
    app.post("/api/threads")
        .client(token)
        .json(&chat(thread_id, "first"))
        .await
        .assert_no_content();
    let turn = Turn::query().first().await?.unwrap();
    app::threads::finish_turn(turn, app::threads::TurnEnd::Completed).await?;
    Ok(thread_id)
}

#[laravel::test]
async fn staged_attachments_move_onto_the_message(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let thread_id = idle_chat(&app, &token).await?;
    let attachment = staged(thread_id, 3600).await;
    let mut body = message("see the notes", "claude-sonnet-5-5");
    body.attachment_ids = vec![protocol::AttachmentId(attachment.id)];

    app.post(&format!("/api/threads/{}/messages", thread_id.0))
        .client(&token)
        .json(&body)
        .await
        .assert_no_content();

    let turn = Turn::query()
        .order_by(Turn::created_at.desc())
        .first()
        .await?
        .unwrap();
    let attachment = app::models::Attachment::find(attachment.id).await?.unwrap();
    assert_eq!(
        (attachment.message_id, attachment.expires_at),
        (Some(turn.user_message_id), None)
    );
    Ok(())
}

#[laravel::test]
async fn an_expired_upload_is_refused(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let thread_id = idle_chat(&app, &token).await?;
    let attachment = staged(thread_id, -1).await;
    let mut body = message("see the notes", "claude-sonnet-5-5");
    body.attachment_ids = vec![protocol::AttachmentId(attachment.id)];

    app.post(&format!("/api/threads/{}/messages", thread_id.0))
        .client(&token)
        .json(&body)
        .await
        .assert_unprocessable()
        .assert_json(serde_json::json!({
            "code": "invalid",
            "message": "That file is missing or its details do not match. Attach it again."
        }));
    assert_eq!(Turn::query().count().await?, 1);
    Ok(())
}

#[laravel::test]
async fn accepting_an_active_plan_starts_one_normal_turn(app: Application) -> laravel::Result<()> {
    use protocol::{ImplementPlan, InteractionMode, PlanStatus, TurnId};
    let _queue = queue::fake();
    let token = support::token().await;
    for new_thread_id in [None, Some(ThreadId::new())] {
        let id = ThreadId::new();
        let mut create = chat(id, "Plan this");
        create.interaction_mode = InteractionMode::Plan;
        app::threads::create(create).await?;
        let thread = Thread::find_or_fail(id.0).await?;
        let turn = app::threads::latest_turn(id.0).await?.unwrap();
        let input = Message::find_or_fail(turn.user_message_id).await?;
        let mut writer =
            app::turn_writer::TurnWriter::new(&turn, &thread, input, vec!["private".into()]);
        writer.apply(providers::ProviderEvent::Plan("# Ship private".into()));
        writer.flush().await?;
        let turn_id = TurnId(turn.id);
        app::threads::finish_turn(turn, app::threads::TurnEnd::Completed).await?;
        let plan = Thread::find_or_fail(id.0).await?.active_plan.unwrap().0;
        assert_eq!(plan.status, PlanStatus::Active);
        assert!(!plan.markdown.contains("private"));
        let path = format!("/api/threads/{}/implement-plan", id.0);
        let mut command = ImplementPlan {
            command_id: support::command_id(),
            turn_id,
            new_thread_id,
        };
        for _ in 0..2 {
            app.post(&path)
                .client(&token)
                .json(&command)
                .await
                .assert_no_content();
        }
        command.command_id = support::command_id();
        app.post(&path)
            .client(&token)
            .json(&command)
            .await
            .assert_status(409);
        let destination = new_thread_id.unwrap_or(id);
        let thread = Thread::find_or_fail(destination.0).await?;
        assert_eq!(thread.interaction_mode.0, InteractionMode::Default);
        assert!(thread.active_plan.is_none());
        assert_eq!(
            Turn::find_or_fail(turn_id.0).await?.plan.unwrap().0.status,
            PlanStatus::Completed
        );
        let next = app::threads::active_turn(destination.0).await?.unwrap();
        let content = Message::find_or_fail(next.user_message_id).await?.content;
        assert_eq!(
            content,
            format!("PLEASE IMPLEMENT THIS PLAN:\n\n{}", plan.markdown)
        );
    }
    Ok(())
}
