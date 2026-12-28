mod support;

use support::Client;

use app::models::{Thread, Turn, TurnStatus};
use app::threads::normalize_title;
use app::workflows::{ContinueOnReset, SnoozeWake};
use laravel::queue;
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use laravel::workflow;
use protocol::{Provider, SnoozeDuration, ThreadAction, ThreadId, UpdateThread, WorktreeChoice};

/// The database keeps microseconds, so a timestamp compared with a stored one is cut to match.
fn stored_now() -> laravel::time::Timestamp {
    app::worktrees::stored_precision(laravel::now().timestamp())
}

#[laravel::test]
fn titles_are_normalized_like_ekkoos() {
    assert_eq!(normalize_title("  \"Fix   the build.\"  "), "Fix the build");
    assert_eq!(normalize_title("`'quoted'`"), "quoted");
    assert_eq!(normalize_title(&"word ".repeat(30)).chars().count(), 60);
    assert_eq!(normalize_title("  ..  "), "");
}

async fn chat(app: &Application, token: &str) -> ThreadId {
    let id = ThreadId(laravel::str::Ulid::new());
    let body = protocol::CreateThread {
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
    };
    app.post("/api/threads")
        .client(token)
        .json(&body)
        .await
        .assert_no_content();
    id
}

async fn act(app: &Application, token: &str, id: ThreadId, action: ThreadAction) -> TestResponse {
    app.patch(&format!("/api/threads/{}", id.0))
        .client(token)
        .json(&UpdateThread {
            command_id: support::command_id(),
            action,
        })
        .await
}

#[laravel::test]
async fn archive_stops_the_reply_and_clears_timers(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let id = chat(&app, &token).await;

    act(&app, &token, id, ThreadAction::Archive)
        .await
        .assert_no_content();

    let thread = Thread::find(id.0).await?.unwrap();
    assert!(
        thread.archived_at.is_some()
            && thread.snoozed_until.is_none()
            && thread.continue_at.is_none()
    );
    assert_eq!(
        Turn::query().first().await?.unwrap().status,
        TurnStatus::Interrupted
    );

    act(&app, &token, id, ThreadAction::Unarchive)
        .await
        .assert_no_content();
    assert!(Thread::find(id.0).await?.unwrap().archived_at.is_none());
    Ok(())
}

#[laravel::test]
async fn rename_records_renamed_at_and_ignores_blank_titles(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let id = chat(&app, &token).await;

    act(&app, &token, id, ThreadAction::Rename("   ".into()))
        .await
        .assert_no_content();
    assert!(Thread::find(id.0).await?.unwrap().renamed_at.is_none());

    act(
        &app,
        &token,
        id,
        ThreadAction::Rename(" New  name. ".into()),
    )
    .await
    .assert_no_content();
    let thread = Thread::find(id.0).await?.unwrap();
    assert_eq!(
        (thread.title.as_str(), thread.renamed_at.is_some()),
        ("New name", true)
    );
    Ok(())
}

#[laravel::test]
async fn mark_read_sets_read_at(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let id = chat(&app, &token).await;
    let before = Thread::find(id.0).await?.unwrap().read_at;
    app.travel(5.minutes());

    act(&app, &token, id, ThreadAction::MarkRead)
        .await
        .assert_no_content();

    assert!(Thread::find(id.0).await?.unwrap().read_at > before);
    Ok(())
}

#[laravel::test]
async fn actions_on_a_missing_thread_are_not_found(app: Application) -> laravel::Result<()> {
    let token = support::token().await;
    act(
        &app,
        &token,
        ThreadId(laravel::str::Ulid::new()),
        ThreadAction::MarkRead,
    )
    .await
    .assert_not_found()
    .assert_json(serde_json::json!({ "code": "not_found", "message": "Thread not found." }));
    Ok(())
}

#[laravel::test]
async fn snoozing_starts_a_wake_at_the_duration(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let workflows = workflow::fake();
    let token = support::token().await;
    let id = chat(&app, &token).await;
    app.freeze_time();
    let now = stored_now();

    act(
        &app,
        &token,
        id,
        ThreadAction::Snooze(SnoozeDuration::ThreeHours),
    )
    .await
    .assert_no_content();

    let until = now + laravel::time::SignedDuration::from_hours(3);
    assert_eq!(
        Thread::find(id.0).await?.unwrap().snoozed_until,
        Some(until)
    );
    workflows
        .assert_started_where::<SnoozeWake>(|wake| wake.thread_id == id && wake.until == until);
    Ok(())
}

#[laravel::test]
async fn the_wake_clears_its_own_snooze_only(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let id = chat(&app, &token).await;
    let until = stored_now() + laravel::time::SignedDuration::from_hours(1);
    let mut thread = Thread::find(id.0).await?.unwrap();
    laravel::model::update!(thread {
        snoozed_until: Some(until)
    })
    .await?;

    let run = app
        .workflow(SnoozeWake {
            thread_id: id,
            until,
        })
        .await;
    run.assert_sleeping();
    app.travel(61.minutes());
    run.advance().await.assert_completed();
    assert!(Thread::find(id.0).await?.unwrap().snoozed_until.is_none());

    // a later snooze has its own wake; a stale one leaves it alone
    let later = stored_now() + laravel::time::SignedDuration::from_hours(24);
    let mut thread = Thread::find(id.0).await?.unwrap();
    laravel::model::update!(thread {
        snoozed_until: Some(later)
    })
    .await?;
    let stale = app
        .workflow(SnoozeWake {
            thread_id: id,
            until: laravel::now().timestamp(),
        })
        .await;
    stale.advance().await.assert_completed();
    assert_eq!(
        Thread::find(id.0).await?.unwrap().snoozed_until,
        Some(later)
    );
    Ok(())
}

async fn limited(id: ThreadId, resets_at: Option<laravel::time::Timestamp>) -> laravel::Result<()> {
    let turn = Turn::query()
        .filter(Turn::thread_id.eq(id.0))
        .first()
        .await?
        .unwrap();
    app::threads::finish_turn(
        turn,
        app::threads::TurnEnd::Failed {
            error: "You've hit your limit".into(),
            usage_limited: true,
            usage_resets_at: resets_at,
        },
    )
    .await
}

#[laravel::test]
async fn continue_on_reset_needs_a_known_reset_time(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let id = chat(&app, &token).await;
    limited(id, None).await?;

    act(&app, &token, id, ThreadAction::ContinueOnReset)
        .await
        .assert_unprocessable()
        .assert_json(serde_json::json!({ "code": "invalid", "message": "This thread isn't waiting on a usage limit with a known reset time." }));
    Ok(())
}

#[laravel::test]
async fn the_continue_run_sends_the_continue_prompt_at_reset(
    app: Application,
) -> laravel::Result<()> {
    let queue = queue::fake();
    let workflows = workflow::fake();
    let token = support::token().await;
    let id = chat(&app, &token).await;
    let at = stored_now() + laravel::time::SignedDuration::from_hours(2);
    limited(id, Some(at)).await?;

    act(&app, &token, id, ThreadAction::ContinueOnReset)
        .await
        .assert_no_content();
    assert_eq!(Thread::find(id.0).await?.unwrap().continue_at, Some(at));
    workflows.assert_started_where::<ContinueOnReset>(|run| run.thread_id == id && run.at == at);
    drop(workflows);

    let run = app.workflow(ContinueOnReset { thread_id: id, at }).await;
    run.assert_sleeping();
    app.travel(121.minutes());
    run.advance().await.assert_completed();

    let latest = Turn::query()
        .filter(Turn::thread_id.eq(id.0))
        .order_by(Turn::created_at.desc())
        .first()
        .await?
        .unwrap();
    let message = app::models::Message::find(latest.user_message_id)
        .await?
        .unwrap();
    assert_eq!(message.content, "Continue from where you left off.");
    assert!(message.hidden);
    assert!(Thread::find(id.0).await?.unwrap().continue_at.is_none());
    queue.assert_pushed_times::<app::jobs::RunTurn>(2);
    Ok(())
}

#[laravel::test]
async fn a_cancelled_continue_does_nothing_when_it_wakes(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let id = chat(&app, &token).await;
    let at = stored_now() + laravel::time::SignedDuration::from_hours(2);
    limited(id, Some(at)).await?;
    let mut thread = Thread::find(id.0).await?.unwrap();
    laravel::model::update!(thread {
        continue_at: Some(at)
    })
    .await?;

    act(&app, &token, id, ThreadAction::CancelContinue)
        .await
        .assert_no_content();
    assert!(Thread::find(id.0).await?.unwrap().continue_at.is_none());

    let run = app.workflow(ContinueOnReset { thread_id: id, at }).await;
    app.travel(121.minutes());
    run.advance().await.assert_completed();
    assert_eq!(
        Turn::query()
            .filter(Turn::thread_id.eq(id.0))
            .count()
            .await?,
        1
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn archiving_keeps_the_threads_redactions(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let id = chat(&app, &token).await;
    let other = chat(&app, &token).await;
    let turn = Turn::query()
        .filter(Turn::thread_id.eq(id.0))
        .first()
        .await?
        .unwrap();
    for thread_id in [id.0, other.0] {
        app::secrets::store_values(
            thread_id,
            laravel::str::Ulid::new(),
            Some(turn.id),
            &std::collections::BTreeMap::from([("K".to_owned(), "v".to_owned())]),
        )
        .await?;
    }
    // a turn's end and a declined request delete the values, not the redactions
    app::secrets::delete_for_turn(turn.id).await?;
    assert_eq!(app::secrets::redactions(id.0).await?, ["v"]);

    act(&app, &token, id, ThreadAction::Archive)
        .await
        .assert_no_content();

    assert_eq!(app::secrets::redactions(id.0).await?, ["v"]);
    assert_eq!(app::secrets::redactions(other.0).await?, ["v"]);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn archiving_revokes_the_threads_secrets(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let id = chat(&app, &token).await;
    let mut turn = Turn::query()
        .filter(Turn::thread_id.eq(id.0))
        .first()
        .await?
        .unwrap();
    laravel::model::update!(turn {
        status: TurnStatus::Running
    })
    .await?;
    app::secrets::request(
        id.0,
        serde_json::from_value(
            serde_json::json!({ "label": "k", "reason": "r", "fields": [{ "name": "K", "label": "k" }] }),
        )?,
    )
    .await
    .expect("request");
    let turn = app::threads::active_turn(id.0).await?.unwrap();
    app::secrets::store_values(
        id.0,
        laravel::str::Ulid::new(),
        Some(turn.id),
        &std::collections::BTreeMap::from([("K".to_owned(), "v".to_owned())]),
    )
    .await?;

    act(&app, &token, id, ThreadAction::Archive)
        .await
        .assert_no_content();

    assert_eq!(
        app::models::SecretValue::query()
            .filter(app::models::SecretValue::thread_id.eq(id.0))
            .count()
            .await?,
        0
    );
    assert!(
        app::models::Secret::query()
            .first()
            .await?
            .unwrap()
            .removed_at
            .is_some()
    );
    Ok(())
}
