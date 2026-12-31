mod support;

use app::jobs::RunTurn;
use app::models::{Message, QueuedMessage, Turn, TurnStatus};
use app::providers_runtime::ProviderFactory;
use app::workflows::ReleaseEditHold;
use laravel::queue;
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use laravel::workflow;
use protocol::{CreateThread, Provider, ThreadId, TurnId, WorktreeChoice};
use providers::ProviderEvent;
use providers::fake::FakeProvider;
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

async fn send(app: &Application, token: &str, thread_id: ThreadId, content: &str) {
    let message = protocol::SendMessage {
        model_options: Default::default(),
        command_id: support::command_id(),
        content: content.into(),
        model: "claude-sonnet-5-5".into(),
        attachment_ids: vec![],
    };
    app.post(&format!("/api/threads/{}/messages", thread_id.0))
        .client(token)
        .json(&message)
        .await
        .assert_no_content();
}

fn command() -> protocol::CommandOnly {
    protocol::CommandOnly {
        command_id: support::command_id(),
    }
}

#[laravel::test]
async fn queued_messages_can_be_edited_and_removed(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (token, thread_id) = (support::token().await, ThreadId(laravel::str::Ulid::new()));
    app.post("/api/threads")
        .client(&token)
        .json(&chat(thread_id, "first"))
        .await
        .assert_no_content();
    send(&app, &token, thread_id, "second").await;
    let queued = QueuedMessage::query().first().await?.unwrap();

    let edit = protocol::UpdateQueued {
        model_options: Default::default(),
        command_id: support::command_id(),
        content: " edited ".into(),
        model: "claude-haiku-5-5".into(),
    };
    app.patch(&format!("/api/queued/{}", queued.id))
        .client(&token)
        .json(&edit)
        .await
        .assert_no_content();
    let edited = QueuedMessage::find(queued.id).await?.unwrap();
    assert_eq!(
        (edited.content.as_str(), edited.model.as_str()),
        ("edited", "claude-haiku-5-5")
    );

    app.delete(&format!("/api/queued/{}", queued.id))
        .client(&token)
        .json(&command())
        .await
        .assert_no_content();
    assert!(QueuedMessage::find(queued.id).await?.is_none());
    assert!(
        support::changes("queued_message")
            .await
            .iter()
            .any(|(op, _)| op == "delete")
    );

    let gone = app
        .patch(&format!("/api/queued/{}", queued.id))
        .client(&token)
        .json(&edit)
        .await;
    gone.assert_not_found().assert_json(serde_json::json!({
        "code": "not_found",
        "message": "That message was already sent or removed."
    }));
    Ok(())
}

#[laravel::test]
async fn send_now_interrupts_the_reply_and_goes_next(app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let (token, thread_id) = (support::token().await, ThreadId(laravel::str::Ulid::new()));
    app.post("/api/threads")
        .client(&token)
        .json(&chat(thread_id, "first"))
        .await
        .assert_no_content();
    send(&app, &token, thread_id, "second").await;
    send(&app, &token, thread_id, "third").await;
    let mut running = Turn::query().first().await?.unwrap();
    laravel::model::update!(running {
        status: TurnStatus::Running
    })
    .await?;
    let third = QueuedMessage::query()
        .filter(QueuedMessage::content.eq("third"))
        .first()
        .await?
        .unwrap();

    app.post(&format!("/api/queued/{}/send-now", third.id))
        .client(&token)
        .json(&command())
        .await
        .assert_no_content();
    assert!(Turn::find(running.id).await?.unwrap().interrupt_requested);

    // the runner ends the interrupted reply: the flagged message goes, the other one waits
    app::threads::finish_turn(
        Turn::find(running.id).await?.unwrap(),
        app::threads::TurnEnd::Completed,
    )
    .await?;
    let latest = Turn::query()
        .order_by(Turn::created_at.desc())
        .first()
        .await?
        .unwrap();
    assert_eq!(
        Message::find(latest.user_message_id)
            .await?
            .unwrap()
            .content,
        "third"
    );
    assert_eq!(QueuedMessage::query().count().await?, 1);
    queue.assert_pushed_times::<RunTurn>(2);
    Ok(())
}

#[laravel::test]
async fn send_now_with_no_reply_promotes_at_once(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (token, thread_id) = (support::token().await, ThreadId(laravel::str::Ulid::new()));
    app.post("/api/threads")
        .client(&token)
        .json(&chat(thread_id, "first"))
        .await
        .assert_no_content();
    send(&app, &token, thread_id, "second").await;
    let first = Turn::query().first().await?.unwrap();
    // stopped: queue held
    app::threads::finish_turn(first, app::threads::TurnEnd::Interrupted).await?;
    let queued = QueuedMessage::query().first().await?.unwrap();

    app.post(&format!("/api/queued/{}/send-now", queued.id))
        .client(&token)
        .json(&command())
        .await
        .assert_no_content();

    assert_eq!(QueuedMessage::query().count().await?, 0);
    assert_eq!(Turn::query().count().await?, 2);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_usage_limited_reply_holds_the_queue(app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let fake = FakeProvider::new(Provider::Claude);
    fake.script(vec![
        ProviderEvent::UsageLimit { resets_at: None },
        ProviderEvent::Failed("You've hit your 5-hour limit".into()),
    ]);
    app.swap(ProviderFactory::new(fake.clone(), fake.clone()));
    let (token, thread_id) = (support::token().await, ThreadId(laravel::str::Ulid::new()));
    app.post("/api/threads")
        .client(&token)
        .json(&chat(thread_id, "first"))
        .await
        .assert_no_content();
    send(&app, &token, thread_id, "second").await;
    send(&app, &token, thread_id, "third").await;
    let turn = Turn::query().first().await?.unwrap();

    app.job(RunTurn {
        turn_id: TurnId(turn.id),
    })
    .await
    .assert_succeeded();

    assert!(
        Turn::find(turn.id).await?.unwrap().usage_limited,
        "the reply should end usage-limited"
    );
    let queued = QueuedMessage::query().count().await?;
    let turns = Turn::query().count().await?;
    assert_eq!(
        (queued, turns),
        (2, 1),
        "queued messages and turns after a usage limit"
    );
    queue.assert_pushed_times::<RunTurn>(1);
    Ok(())
}

/// A thread whose first reply is running, with "second" waiting in its queue.
async fn running_with_queued(
    app: &Application,
    token: &str,
    provider: Provider,
    model: &str,
) -> laravel::Result<(ThreadId, Turn, QueuedMessage)> {
    let thread_id = ThreadId(laravel::str::Ulid::new());
    let mut create = chat(thread_id, "first");
    create.provider = provider;
    create.model = model.into();
    app.post("/api/threads")
        .client(token)
        .json(&create)
        .await
        .assert_no_content();
    let message = protocol::SendMessage {
        model_options: Default::default(),
        command_id: support::command_id(),
        content: "second".into(),
        model: model.into(),
        attachment_ids: vec![],
    };
    app.post(&format!("/api/threads/{}/messages", thread_id.0))
        .client(token)
        .json(&message)
        .await
        .assert_no_content();
    let mut turn = Turn::query().first().await?.unwrap();
    laravel::model::update!(turn {
        status: TurnStatus::Running
    })
    .await?;
    let queued = QueuedMessage::query().first().await?.unwrap();
    Ok((thread_id, turn, queued))
}

async fn post(app: &Application, token: &str, path: String) {
    app.post(&path)
        .client(token)
        .json(&command())
        .await
        .assert_no_content();
}

async fn latest_user_message() -> laravel::Result<String> {
    let latest = Turn::query()
        .order_by(Turn::created_at.desc())
        .first()
        .await?
        .unwrap();
    Ok(Message::find(latest.user_message_id)
        .await?
        .unwrap()
        .content)
}

#[laravel::test]
async fn steer_marks_the_row_for_the_running_claude_turn(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (_, turn, queued) =
        running_with_queued(&app, &token, Provider::Claude, "claude-sonnet-5-5").await?;

    post(&app, &token, format!("/api/queued/{}/steer", queued.id)).await;

    assert_eq!(
        QueuedMessage::find(queued.id).await?.unwrap().turn_id,
        Some(turn.id)
    );
    Ok(())
}

#[laravel::test]
async fn steer_without_a_running_reply_sends_it_as_the_next_turn(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (_, turn, queued) =
        running_with_queued(&app, &token, Provider::Claude, "claude-sonnet-5-5").await?;
    // stopped: the queue is held
    app::threads::finish_turn(turn, app::threads::TurnEnd::Interrupted).await?;
    assert_eq!(QueuedMessage::query().count().await?, 1);

    post(&app, &token, format!("/api/queued/{}/steer", queued.id)).await;

    assert_eq!(Turn::query().count().await?, 2);
    assert_eq!(QueuedMessage::query().count().await?, 0);
    assert_eq!(latest_user_message().await?, "second");
    Ok(())
}

#[laravel::test]
async fn steer_on_a_codex_thread_targets_its_running_turn(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (_, turn, queued) =
        running_with_queued(&app, &token, Provider::Codex, "gpt-6.2-sol").await?;

    post(&app, &token, format!("/api/queued/{}/steer", queued.id)).await;

    let row = QueuedMessage::find(queued.id).await?.unwrap();
    assert_eq!(
        (row.turn_id, row.send_now_requested),
        (Some(turn.id), false)
    );
    assert_eq!(Turn::query().count().await?, 1);
    Ok(())
}

#[laravel::test]
async fn a_steered_row_ignores_edit_remove_and_send_now(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (_, turn, mut queued) =
        running_with_queued(&app, &token, Provider::Claude, "claude-sonnet-5-5").await?;
    laravel::model::update!(queued {
        turn_id: Some(turn.id)
    })
    .await?;

    app.patch(&format!("/api/queued/{}", queued.id))
        .client(&token)
        .json(&protocol::UpdateQueued {
            model_options: Default::default(),
            command_id: support::command_id(),
            content: "changed".into(),
            model: "claude-sonnet-5-5".into(),
        })
        .await
        .assert_no_content();
    app.delete(&format!("/api/queued/{}", queued.id))
        .client(&token)
        .json(&command())
        .await
        .assert_no_content();
    post(&app, &token, format!("/api/queued/{}/send-now", queued.id)).await;
    post(&app, &token, format!("/api/queued/{}/edit", queued.id)).await;

    let row = QueuedMessage::find(queued.id).await?.unwrap();
    assert_eq!(
        (
            row.content.as_str(),
            row.turn_id,
            row.send_now_requested,
            row.editing_at
        ),
        ("second", Some(turn.id), false, None)
    );
    assert!(!Turn::find(turn.id).await?.unwrap().interrupt_requested);
    Ok(())
}

#[laravel::test]
async fn an_edit_hold_keeps_the_row_out_of_auto_send(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let workflows = workflow::fake();
    let token = support::token().await;
    let (_, turn, queued) =
        running_with_queued(&app, &token, Provider::Claude, "claude-sonnet-5-5").await?;

    post(&app, &token, format!("/api/queued/{}/edit", queued.id)).await;

    let held = QueuedMessage::find(queued.id).await?.unwrap();
    let editing_at = held.editing_at.expect("the edit starts a hold");
    workflows.assert_started_where::<ReleaseEditHold>(|hold| {
        hold.queued_id.0 == queued.id && hold.editing_at == editing_at
    });

    app::threads::finish_turn(turn, app::threads::TurnEnd::Completed).await?;
    assert_eq!(
        (
            Turn::query().count().await?,
            QueuedMessage::query().count().await?
        ),
        (1, 1)
    );

    post(
        &app,
        &token,
        format!("/api/queued/{}/edit/cancel", queued.id),
    )
    .await;
    assert_eq!(
        (
            Turn::query().count().await?,
            QueuedMessage::query().count().await?
        ),
        (2, 0)
    );
    assert_eq!(latest_user_message().await?, "second");
    Ok(())
}

#[laravel::test]
async fn saving_an_edit_clears_the_hold(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let _workflows = workflow::fake();
    let token = support::token().await;
    let (_, _, queued) =
        running_with_queued(&app, &token, Provider::Claude, "claude-sonnet-5-5").await?;
    post(&app, &token, format!("/api/queued/{}/edit", queued.id)).await;
    assert!(
        QueuedMessage::find(queued.id)
            .await?
            .unwrap()
            .editing_at
            .is_some()
    );

    app.patch(&format!("/api/queued/{}", queued.id))
        .client(&token)
        .json(&protocol::UpdateQueued {
            model_options: Default::default(),
            command_id: support::command_id(),
            content: "edited".into(),
            model: "claude-sonnet-5-5".into(),
        })
        .await
        .assert_no_content();

    let row = QueuedMessage::find(queued.id).await?.unwrap();
    assert_eq!((row.content.as_str(), row.editing_at), ("edited", None));
    Ok(())
}

#[laravel::test]
async fn the_hold_release_promotes_only_its_own_hold(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (_, turn, queued) =
        running_with_queued(&app, &token, Provider::Claude, "claude-sonnet-5-5").await?;
    {
        let _workflows = workflow::fake();
        post(&app, &token, format!("/api/queued/{}/edit", queued.id)).await;
    }
    let editing_at = QueuedMessage::find(queued.id)
        .await?
        .unwrap()
        .editing_at
        .unwrap();
    app::threads::finish_turn(turn, app::threads::TurnEnd::Completed).await?;
    assert_eq!(Turn::query().count().await?, 1);

    // a hold from an earlier edit leaves the current one alone
    let stale = app
        .workflow(ReleaseEditHold {
            queued_id: protocol::QueuedMessageId(queued.id),
            editing_at: editing_at - 1.minutes(),
        })
        .await;
    stale.assert_sleeping();
    let run = app
        .workflow(ReleaseEditHold {
            queued_id: protocol::QueuedMessageId(queued.id),
            editing_at,
        })
        .await;
    run.assert_sleeping();
    app.travel(11.minutes());
    stale.advance().await.assert_completed();
    assert_eq!(Turn::query().count().await?, 1);
    run.advance().await.assert_completed();
    assert_eq!(
        (
            Turn::query().count().await?,
            QueuedMessage::query().count().await?
        ),
        (2, 0)
    );
    Ok(())
}

/// One turn and the queued "second", counted after the queue was given the chance to send.
async fn turns_and_queued() -> laravel::Result<(u64, u64)> {
    Ok((
        Turn::query().count().await?,
        QueuedMessage::query().count().await?,
    ))
}

#[laravel::test]
async fn cancelling_an_edit_after_a_stopped_reply_keeps_the_queue(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let _workflows = workflow::fake();
    let token = support::token().await;
    let (_, turn, queued) =
        running_with_queued(&app, &token, Provider::Claude, "claude-sonnet-5-5").await?;
    post(&app, &token, format!("/api/queued/{}/edit", queued.id)).await;
    app::threads::finish_turn(turn, app::threads::TurnEnd::Interrupted).await?;

    post(
        &app,
        &token,
        format!("/api/queued/{}/edit/cancel", queued.id),
    )
    .await;

    assert_eq!(turns_and_queued().await?, (1, 1));
    Ok(())
}

#[laravel::test]
async fn saving_an_edit_after_a_stopped_reply_keeps_the_queue(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (_, turn, queued) =
        running_with_queued(&app, &token, Provider::Claude, "claude-sonnet-5-5").await?;
    app::threads::finish_turn(turn, app::threads::TurnEnd::Interrupted).await?;

    app.patch(&format!("/api/queued/{}", queued.id))
        .client(&token)
        .json(&protocol::UpdateQueued {
            model_options: Default::default(),
            command_id: support::command_id(),
            content: "edited".into(),
            model: "claude-sonnet-5-5".into(),
        })
        .await
        .assert_no_content();

    assert_eq!(turns_and_queued().await?, (1, 1));
    Ok(())
}

#[laravel::test]
async fn the_hold_release_after_a_stopped_reply_keeps_the_queue(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (_, turn, queued) =
        running_with_queued(&app, &token, Provider::Claude, "claude-sonnet-5-5").await?;
    {
        let _workflows = workflow::fake();
        post(&app, &token, format!("/api/queued/{}/edit", queued.id)).await;
    }
    let editing_at = QueuedMessage::find(queued.id)
        .await?
        .unwrap()
        .editing_at
        .unwrap();
    app::threads::finish_turn(turn, app::threads::TurnEnd::Interrupted).await?;

    let run = app
        .workflow(ReleaseEditHold {
            queued_id: protocol::QueuedMessageId(queued.id),
            editing_at,
        })
        .await;
    app.travel(11.minutes());
    run.advance().await.assert_completed();

    assert_eq!(turns_and_queued().await?, (1, 1));
    assert!(
        QueuedMessage::find(queued.id)
            .await?
            .unwrap()
            .editing_at
            .is_none()
    );
    Ok(())
}

#[laravel::test]
async fn the_hold_release_on_an_archived_thread_starts_no_turn(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (thread_id, turn, queued) =
        running_with_queued(&app, &token, Provider::Claude, "claude-sonnet-5-5").await?;
    {
        let _workflows = workflow::fake();
        post(&app, &token, format!("/api/queued/{}/edit", queued.id)).await;
    }
    let editing_at = QueuedMessage::find(queued.id)
        .await?
        .unwrap()
        .editing_at
        .unwrap();
    app::threads::finish_turn(turn, app::threads::TurnEnd::Completed).await?;
    let mut thread = app::models::Thread::find(thread_id.0).await?.unwrap();
    laravel::model::update!(thread {
        archived_at: Some(laravel::now().timestamp())
    })
    .await?;

    let run = app
        .workflow(ReleaseEditHold {
            queued_id: protocol::QueuedMessageId(queued.id),
            editing_at,
        })
        .await;
    app.travel(11.minutes());
    run.advance().await.assert_completed();

    assert_eq!(turns_and_queued().await?, (1, 1));
    Ok(())
}

#[laravel::test]
async fn finishing_a_turn_returns_an_undelivered_steer_to_the_queue(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (_, turn, mut queued) =
        running_with_queued(&app, &token, Provider::Claude, "claude-sonnet-5-5").await?;
    laravel::model::update!(queued {
        turn_id: Some(turn.id)
    })
    .await?;

    app::threads::finish_turn(turn, app::threads::TurnEnd::Completed).await?;

    assert_eq!(QueuedMessage::query().count().await?, 0);
    assert_eq!(Turn::query().count().await?, 2);
    assert_eq!(latest_user_message().await?, "second");
    Ok(())
}

#[laravel::test]
async fn send_now_on_an_edit_held_row_does_nothing(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let _workflows = workflow::fake();
    let token = support::token().await;
    let (_, turn, queued) =
        running_with_queued(&app, &token, Provider::Claude, "claude-sonnet-5-5").await?;
    post(&app, &token, format!("/api/queued/{}/edit", queued.id)).await;

    post(&app, &token, format!("/api/queued/{}/send-now", queued.id)).await;

    assert!(
        !QueuedMessage::find(queued.id)
            .await?
            .unwrap()
            .send_now_requested
    );
    assert!(!Turn::find(turn.id).await?.unwrap().interrupt_requested);
    Ok(())
}

#[laravel::test]
async fn queued_model_settings_survive_promotion(app: Application) -> laravel::Result<()> {
    use app::models::ProviderStatus;
    use laravel::db::Json;
    let _queue = queue::fake();
    let token = support::token().await;
    let id = ThreadId::new();
    laravel::model::create!(ProviderStatus {
        provider: "claude",
        signed_in: true,
        skills: Json(Vec::new()),
        models: Json(vec![protocol::AvailableModel {
            id: "live".into(),
            label: "Live".into(),
            efforts: vec!["low".into()],
            ..Default::default()
        }]),
        checked_at: laravel::now().timestamp(),
    })
    .await?;
    app.post("/api/threads")
        .client(&token)
        .json(&chat(id, "first"))
        .await
        .assert_no_content();
    let mut input = protocol::SendMessage {
        command_id: support::command_id(),
        content: "second".into(),
        model: "live".into(),
        model_options: protocol::ModelOptions {
            effort: Some("high".into()),
            ..Default::default()
        },
        attachment_ids: vec![],
    };
    let path = format!("/api/threads/{}/messages", id.0);
    app.post(&path)
        .client(&token)
        .json(&input)
        .await
        .assert_unprocessable();
    input.model_options.effort = Some("low".into());
    app.post(&path)
        .client(&token)
        .json(&input)
        .await
        .assert_no_content();
    let first = Turn::query().first().await?.unwrap();
    app::threads::finish_turn(first, app::threads::TurnEnd::Completed).await?;
    let promoted = Turn::query()
        .filter(Turn::model.eq("live"))
        .first()
        .await?
        .unwrap();
    assert_eq!(promoted.model_options.0, input.model_options);
    Ok(())
}
