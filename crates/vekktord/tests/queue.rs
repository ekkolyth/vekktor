mod support;

use app::jobs::RunTurn;
use app::models::{Message, QueuedMessage, Turn, TurnStatus};
use app::providers_runtime::ProviderFactory;
use laravel::queue;
use laravel::testing::prelude::*;
use protocol::{CreateThread, Provider, ThreadId, TurnId, WorktreeChoice};
use providers::ProviderEvent;
use providers::fake::FakeProvider;
use support::Client;

fn chat(thread_id: ThreadId, content: &str) -> CreateThread {
    CreateThread {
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
