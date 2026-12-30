mod support;

use std::sync::Arc;

use app::jobs::RunTurn;
use app::models::{Message, QueuedMessage, Role, Thread, ToolEvent, Turn, TurnStatus};
use app::providers_runtime::ProviderFactory;
use app::turn_writer::Coalescer;
use codex_app_server::generated::servernotification::ServerNotification;
use laravel::queue;
use laravel::testing::prelude::*;
use laravel::time::{SignedDuration, Timestamp};
use protocol::{Provider, ThreadId, TurnId, WorktreeChoice};
use providers::checklist::{codex::CodexChecklist, projection::Projection};
use providers::fake::FakeProvider;
use providers::{ProviderEvent, ToolStart};

#[laravel::test]
fn writes_wait_250ms_after_the_first_change() {
    let start = Timestamp::from_second(1_800_000_000).unwrap();
    let at = |ms: i64| start + SignedDuration::from_millis(ms);
    let mut coalescer = Coalescer::new(SignedDuration::from_millis(250));
    assert!(!coalescer.due(at(0)));
    coalescer.mark(at(0));
    coalescer.mark(at(100));
    assert!(!coalescer.due(at(249)));
    assert!(coalescer.due(at(250)));
    coalescer.flushed();
    assert!(!coalescer.due(at(600)));
    coalescer.mark(at(600));
    assert!(coalescer.due(at(850)));
}

#[laravel::test]
fn hmac_matches_rfc_4231_case_2() {
    let mac = app::secrets::hmac_sha256(b"Jefe", b"what do ya want for nothing?");
    assert_eq!(
        hex::encode(mac),
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
}

#[laravel::test(app = support::in_temp_home)]
fn a_thread_keeps_one_capability(_app: Application) -> laravel::Result<()> {
    let thread = laravel::str::Ulid::new();
    let first = app::secrets::capability(thread)?;
    assert_eq!(first, app::secrets::capability(thread)?);
    assert_ne!(first, app::secrets::capability(laravel::str::Ulid::new())?);
    assert_eq!(first.len(), 64);
    assert_eq!(app::secrets::capability_hash(&first).len(), 64);
    Ok(())
}

/// The first turns after a fresh install race to create the key file; a reader must never see
/// it half-written.
#[laravel::test(app = support::in_temp_home)]
async fn concurrent_first_use_agrees_on_one_capability(_app: Application) -> laravel::Result<()> {
    const ROUNDS: usize = 200;
    const CALLERS: usize = 8;
    let key_file = laravel::config()
        .app
        .base_path
        .join("secret-capability-key");
    let thread = laravel::str::Ulid::new();
    for _ in 0..ROUNDS {
        let _ = std::fs::remove_file(&key_file);
        let start = Arc::new(std::sync::Barrier::new(CALLERS));
        let callers: Vec<_> = (0..CALLERS)
            .map(|_| {
                let start = Arc::clone(&start);
                laravel::task::spawn_blocking(move || {
                    start.wait();
                    app::secrets::capability(thread)
                })
            })
            .collect();
        let mut capabilities = Vec::with_capacity(CALLERS);
        for caller in callers {
            capabilities.push(caller.await??);
        }
        assert!(capabilities.iter().all(|value| *value == capabilities[0]));
    }
    Ok(())
}

async fn pending_chat(content: &str) -> laravel::Result<(Thread, Turn)> {
    let thread_id = ThreadId(laravel::str::Ulid::new());
    app::threads::create(protocol::CreateThread {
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
    })
    .await
    .expect("create");
    let thread = Thread::find(thread_id.0).await?.unwrap();
    let turn = Turn::query()
        .filter(Turn::thread_id.eq(thread.id))
        .first()
        .await?
        .unwrap();
    Ok((thread, turn))
}

/// A value the turn received, as an answered secret leaves it.
async fn seed_secret(thread: &Thread, turn: &Turn) -> laravel::Result<()> {
    store_token(thread.id, turn.id).await
}

async fn store_token(
    thread_id: laravel::str::Ulid,
    turn_id: laravel::str::Ulid,
) -> laravel::Result<()> {
    app::secrets::store_values(
        thread_id,
        laravel::str::Ulid::new(),
        Some(turn_id),
        &std::collections::BTreeMap::from([("TOKEN".to_owned(), "ghp_live_value".to_owned())]),
    )
    .await
}

async fn assert_no_secret_values() -> laravel::Result<()> {
    assert_eq!(app::models::SecretValue::query().count().await?, 0);
    Ok(())
}

fn with_fake(app: &Application, fake: &Arc<FakeProvider>) {
    app.swap(ProviderFactory::new(fake.clone(), fake.clone()));
}

/// One scripted reply on the fake provider.
fn scripted(events: Vec<ProviderEvent>) -> Arc<FakeProvider> {
    let fake = FakeProvider::new(Provider::Claude);
    fake.script(events);
    fake
}

#[laravel::test(app = support::in_temp_home)]
async fn a_turn_streams_text_and_tools_then_completes(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let fake = scripted(vec![
        ProviderEvent::SessionId("4c0d1f0e-6c8e-4b8f-9b37-2f5f3b1a9d21".into()),
        ProviderEvent::Text("Hel".into()),
        ProviderEvent::Text("Hello".into()),
        ProviderEvent::ToolStarted(ToolStart {
            tool_id: "t1".into(),
            name: "Bash".into(),
            preview: Some("ls".into()),
            task_native_id: None,
        }),
        ProviderEvent::ToolCompleted {
            tool_id: "t1".into(),
            output: Some("a\nb".into()),
        },
        ProviderEvent::Completed,
    ]);
    with_fake(&app, &fake);
    let (thread, turn) = pending_chat("list files").await?;

    app.job(RunTurn {
        turn_id: TurnId(turn.id),
    })
    .await
    .assert_succeeded();

    let turn = Turn::find(turn.id).await?.unwrap();
    assert_eq!(turn.status, TurnStatus::Completed);
    assert!(turn.secret_capability_hash.is_some());
    let reply = Message::find(turn.assistant_message_id.unwrap())
        .await?
        .unwrap();
    assert_eq!((reply.content.as_str(), reply.streaming), ("Hello", false));
    let tool = ToolEvent::query()
        .filter(ToolEvent::message_id.eq(reply.id))
        .first()
        .await?
        .unwrap();
    assert_eq!(
        (
            tool.name.as_str(),
            tool.preview.as_deref(),
            tool.output.as_deref()
        ),
        ("Bash", Some("ls"), Some("a\nb"))
    );
    assert_eq!(
        Thread::find(thread.id)
            .await?
            .unwrap()
            .provider_session_id
            .as_deref(),
        Some("4c0d1f0e-6c8e-4b8f-9b37-2f5f3b1a9d21")
    );

    let sent = fake.sends();
    assert_eq!(sent[0].text, "list files");
    let opened = fake.opened();
    assert_eq!(opened[0].mcp.bearer, app::secrets::capability(thread.id)?);
    assert!(opened[0].instructions.contains(&thread.id.to_string()));

    // every write coalesced: the instant script yields one streaming write at most, plus the final one
    let message_upserts = support::changes("message")
        .await
        .into_iter()
        .filter(|(op, _)| op == "upsert")
        .count();
    assert!(
        message_upserts <= 4,
        "user message + claim + at most two writes, got {message_upserts}"
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_provider_failure_fails_the_turn_and_its_message(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let fake = scripted(vec![
        ProviderEvent::Text("partial".into()),
        ProviderEvent::Failed("The agent stopped responding.".into()),
    ]);
    with_fake(&app, &fake);
    let (_thread, turn) = pending_chat("go").await?;

    app.job(RunTurn {
        turn_id: TurnId(turn.id),
    })
    .await
    .assert_succeeded();

    let turn = Turn::find(turn.id).await?.unwrap();
    assert_eq!(
        (turn.status, turn.error.as_deref()),
        (TurnStatus::Failed, Some("The agent stopped responding."))
    );
    let reply = Message::find(turn.assistant_message_id.unwrap())
        .await?
        .unwrap();
    assert_eq!(
        (reply.content.as_str(), reply.error.as_deref()),
        ("partial", Some("The agent stopped responding."))
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_usage_limit_records_the_reset_time(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let resets = laravel::time::Timestamp::from_second(1_796_170_800).unwrap();
    let fake = scripted(vec![
        ProviderEvent::UsageLimit {
            resets_at: Some(resets),
        },
        ProviderEvent::Failed(
            "You've hit your 5-hour limit · resets 7:20pm (America/New_York)".into(),
        ),
    ]);
    with_fake(&app, &fake);
    let (_thread, turn) = pending_chat("go").await?;

    app.job(RunTurn {
        turn_id: TurnId(turn.id),
    })
    .await
    .assert_succeeded();

    let turn = Turn::find(turn.id).await?.unwrap();
    assert_eq!(
        (turn.status, turn.usage_limited, turn.usage_resets_at),
        (TurnStatus::Failed, true, Some(resets))
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_spawn_error_fails_with_the_generic_message(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let fake = FakeProvider::new(protocol::Provider::Claude);
    fake.fail_open("sandbox refused");
    with_fake(&app, &fake);
    let (_thread, turn) = pending_chat("go").await?;

    app.job(RunTurn {
        turn_id: TurnId(turn.id),
    })
    .await
    .assert_succeeded();

    assert_eq!(
        Turn::find(turn.id).await?.unwrap().error.as_deref(),
        Some("Failed to run provider.")
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_completed_turn_promotes_the_queue(app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let fake = scripted(vec![
        ProviderEvent::Text("done".into()),
        ProviderEvent::Completed,
    ]);
    with_fake(&app, &fake);
    let (mut thread, turn) = pending_chat("first").await?;
    app::threads::send_thread_message(&mut thread, "second", "claude-sonnet-5-5", &[]).await?;

    app.job(RunTurn {
        turn_id: TurnId(turn.id),
    })
    .await
    .assert_succeeded();

    assert_eq!(
        Turn::query()
            .filter(Turn::thread_id.eq(thread.id))
            .count()
            .await?,
        2
    );
    queue.assert_pushed_times::<RunTurn>(2);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_turn_claimed_twice_runs_once(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let fake = scripted(vec![ProviderEvent::Completed]);
    with_fake(&app, &fake);
    let (_thread, turn) = pending_chat("go").await?;

    app.job(RunTurn {
        turn_id: TurnId(turn.id),
    })
    .await
    .assert_succeeded();
    app.job(RunTurn {
        turn_id: TurnId(turn.id),
    })
    .await
    .assert_succeeded();

    assert_eq!(fake.sends().len(), 1);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn provider_interrupt_ends_the_turn_despite_a_waiting_event(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let fake = scripted(vec![
        ProviderEvent::WaitingOnTasks(true),
        ProviderEvent::Text("paused".into()),
        ProviderEvent::Interrupted,
    ]);
    with_fake(&app, &fake);
    let (_thread, turn) = pending_chat("go").await?;

    app.job(RunTurn {
        turn_id: TurnId(turn.id),
    })
    .await
    .assert_succeeded();

    let turn = Turn::find(turn.id).await?.unwrap();
    assert_eq!(turn.status, TurnStatus::Interrupted);
    Ok(())
}

#[laravel::test]
async fn a_finished_setup_dispatches_its_waiting_turns(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let seeded = support::seed().await?;
    let mut turn = seeded.turn;
    laravel::model::update!(turn {
        status: TurnStatus::Pending
    })
    .await?;

    app::worktrees::mark(seeded.worktree.id, app::models::SetupStatus::Ready, None).await?;

    queue.assert_pushed_where::<RunTurn>(|job| job.turn_id.0 == turn.id);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_steered_message_reaches_the_running_turn(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let fake = FakeProvider::new(protocol::Provider::Claude);
    fake.script_until_steer(
        vec![ProviderEvent::Text("working".into())],
        vec![ProviderEvent::Completed],
    );
    with_fake(&app, &fake);
    let (thread, turn) = pending_chat("go").await?;
    let queued = laravel::model::create!(QueuedMessage {
        thread_id: thread.id,
        content: "also this",
        model: thread.model.as_str(),
        send_now_requested: false,
        created_at: laravel::now().timestamp(),
    })
    .await?;
    let (id, queued_id) = (turn.id, queued.id);
    let steer = laravel::task::spawn(async move {
        until_reply_reads(id, "working").await?;
        let mut queued = QueuedMessage::find(queued_id).await?.unwrap();
        laravel::model::update!(queued { turn_id: Some(id) }).await?;
        Ok::<_, laravel::Error>(())
    });

    app.job(RunTurn {
        turn_id: TurnId(id),
    })
    .await
    .assert_succeeded();
    steer.await??;

    assert_eq!(fake.steers()[0].text, "also this");
    assert!(QueuedMessage::find(queued_id).await?.is_none());
    assert!(
        Message::query()
            .filter(Message::content.eq("also this") & Message::role.eq(Role::User))
            .first()
            .await?
            .is_some()
    );
    assert_eq!(Turn::find(id).await?.unwrap().status, TurnStatus::Completed);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_refused_steer_can_be_steered_again_in_the_same_turn(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let fake = FakeProvider::new(protocol::Provider::Claude);
    fake.script_until_steer(
        vec![ProviderEvent::Text("working".into())],
        vec![ProviderEvent::Completed],
    );
    fake.refuse_next_steer();
    with_fake(&app, &fake);
    let (thread, turn) = pending_chat("go").await?;
    let queued = laravel::model::create!(QueuedMessage {
        thread_id: thread.id,
        content: "also this",
        model: thread.model.as_str(),
        send_now_requested: false,
        created_at: laravel::now().timestamp(),
    })
    .await?;
    let (id, queued_id) = (turn.id, queued.id);
    let steer = laravel::task::spawn({
        let fake = Arc::clone(&fake);
        async move {
            until_reply_reads(id, "working").await?;
            let mut queued = QueuedMessage::find(queued_id).await?.unwrap();
            laravel::model::update!(queued { turn_id: Some(id) }).await?;
            // the refusal puts it back in the queue, and the user steers it again
            until(|| async { Ok(fake.steers().len() == 1) }).await?;
            until(|| async {
                Ok(QueuedMessage::find(queued_id)
                    .await?
                    .is_some_and(|queued| queued.turn_id.is_none()))
            })
            .await?;
            let mut queued = QueuedMessage::find(queued_id).await?.unwrap();
            laravel::model::update!(queued { turn_id: Some(id) }).await?;
            Ok::<_, laravel::Error>(())
        }
    });

    let job = app.job(RunTurn {
        turn_id: TurnId(id),
    });
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(20), job)
        .await
        .expect("the second steer was never delivered");
    outcome.assert_succeeded();
    steer.await??;

    assert_eq!(fake.steers().len(), 2);
    assert!(QueuedMessage::find(queued_id).await?.is_none());
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_steer_marked_on_an_interrupted_turn_stays_queued(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let fake = FakeProvider::new(protocol::Provider::Claude);
    fake.script_until_interrupt(
        vec![ProviderEvent::Text("working".into())],
        vec![ProviderEvent::Completed],
    );
    with_fake(&app, &fake);
    let (thread, turn) = pending_chat("go").await?;
    let queued = laravel::model::create!(QueuedMessage {
        thread_id: thread.id,
        content: "also this",
        model: thread.model.as_str(),
        send_now_requested: false,
        created_at: laravel::now().timestamp(),
    })
    .await?;
    let (id, queued_id) = (turn.id, queued.id);
    let flag = laravel::task::spawn(async move {
        until_reply_reads(id, "working").await?;
        let mut turn = Turn::find(id).await?.unwrap();
        let mut queued = QueuedMessage::find(queued_id).await?.unwrap();
        laravel::model::update!(turn {
            interrupt_requested: true
        })
        .await?;
        laravel::model::update!(queued { turn_id: Some(id) }).await?;
        Ok::<_, laravel::Error>(())
    });

    app.job(RunTurn {
        turn_id: TurnId(id),
    })
    .await
    .assert_succeeded();
    flag.await??;

    assert_eq!(
        Turn::find(id).await?.unwrap().status,
        TurnStatus::Interrupted
    );
    assert!(
        fake.steers().is_empty(),
        "nothing is written to a stopping provider"
    );
    let row = QueuedMessage::find(queued_id)
        .await?
        .expect("the row stays queued");
    assert_eq!(row.turn_id, None);
    assert!(
        Message::query()
            .filter(Message::content.eq("also this") & Message::role.eq(Role::User))
            .first()
            .await?
            .is_none()
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn an_interrupt_request_stops_the_session(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let fake = FakeProvider::new(protocol::Provider::Claude);
    fake.script_until_interrupt(
        vec![ProviderEvent::Text("working".into())],
        vec![ProviderEvent::Completed],
    );
    with_fake(&app, &fake);
    let (_thread, turn) = pending_chat("go").await?;
    let id = turn.id;
    let flag = laravel::task::spawn(async move {
        until_reply_reads(id, "working").await?;
        let mut turn = Turn::find(id).await?.unwrap();
        laravel::model::update!(turn {
            interrupt_requested: true
        })
        .await?;
        Ok::<_, laravel::Error>(())
    });

    app.job(RunTurn {
        turn_id: TurnId(id),
    })
    .await
    .assert_succeeded();
    flag.await??;

    assert_eq!(fake.interrupts(), 1);
    let turn = Turn::find(id).await?.unwrap();
    assert_eq!(turn.status, TurnStatus::Interrupted);
    assert_eq!(
        Message::find(turn.assistant_message_id.unwrap())
            .await?
            .unwrap()
            .content,
        "working"
    );
    Ok(())
}

#[laravel::test]
async fn a_timed_out_job_fails_its_turn(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (_thread, mut turn) = pending_chat("go").await?;
    laravel::model::update!(turn {
        status: TurnStatus::Running
    })
    .await?;

    RunTurn {
        turn_id: TurnId(turn.id),
    }
    .failed(&laravel::Error::msg("job timed out"))
    .await?;

    let turn = Turn::find(turn.id).await?.unwrap();
    assert_eq!(
        (turn.status, turn.error.as_deref()),
        (TurnStatus::Failed, Some("Failed to run turn."))
    );
    Ok(())
}

#[laravel::test]
async fn recovery_fails_running_turns_and_provider_tasks(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (_thread, mut turn) = pending_chat("go").await?;
    laravel::model::update!(turn {
        status: TurnStatus::Running
    })
    .await?;
    let task = laravel::model::create!(app::models::ProviderTask {
        provider: app::models::Provider::Codex,
        kind: app::models::ProviderTaskKind::SignIn,
        status: app::models::ProviderTaskStatus::Waiting,
        url: None,
        response: Some("pasted"),
        error: None,
        started_at: None,
        completed_at: None,
    })
    .await?;

    assert_eq!(app::turns::recover().await?, 1);

    let turn = Turn::find(turn.id).await?.unwrap();
    assert_eq!(
        (turn.status, turn.error.as_deref()),
        (
            TurnStatus::Failed,
            Some("The runner restarted during this reply.")
        )
    );
    let task = app::models::ProviderTask::find(task.id).await?.unwrap();
    assert_eq!(
        (task.status, task.error.as_deref(), task.response),
        (
            app::models::ProviderTaskStatus::Failed,
            Some("The runner restarted. Start again."),
            None
        )
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_running_turn_stores_its_process_group_until_it_ends(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let fake = FakeProvider::new(protocol::Provider::Claude);
    fake.set_process_group_id(Some(providers::ProcessIdentity {
        pgid: 4242,
        started: "t".into(),
    }));
    fake.script_until_interrupt(
        vec![ProviderEvent::Text("working".into())],
        vec![ProviderEvent::Completed],
    );
    with_fake(&app, &fake);
    let (_thread, turn) = pending_chat("go").await?;
    let id = turn.id;
    let seen = laravel::task::spawn(async move {
        until(|| async move { Ok(Turn::find(id).await?.unwrap().process_identity.is_some()) })
            .await?;
        let mut turn = Turn::find(id).await?.unwrap();
        let seen = turn.process_identity.clone().map(|identity| identity.0);
        laravel::model::update!(turn {
            interrupt_requested: true
        })
        .await?;
        Ok::<_, laravel::Error>(seen)
    });

    app.job(RunTurn {
        turn_id: TurnId(id),
    })
    .await
    .assert_succeeded();

    assert_eq!(
        seen.await??,
        Some(providers::ProcessIdentity {
            pgid: 4242,
            started: "t".into()
        }),
        "stored while the provider runs"
    );
    assert!(
        Turn::find(id).await?.unwrap().process_identity.is_none(),
        "cleared when the turn ends"
    );
    Ok(())
}

#[cfg(unix)]
#[laravel::test]
async fn recovery_kills_a_process_group_only_when_its_start_matches(
    _app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let mut owned = tokio::process::Command::new("sleep")
        .arg("60")
        .process_group(0)
        .kill_on_drop(true)
        .spawn()?;
    let owned_pgid =
        i32::try_from(owned.id().expect("sleep is running")).expect("a pid fits in i32");
    let owned_identity = providers::process::identity(owned_pgid).expect("sleep is running");
    let (_thread, mut matching) = pending_chat("go").await?;
    laravel::model::update!(matching {
        status: TurnStatus::Running,
        process_identity: Some(laravel::db::Json(owned_identity))
    })
    .await?;
    // A process that reuses a stored pid has a different start token: recovery must leave it alone.
    let mut stranger = tokio::process::Command::new("sleep")
        .arg("60")
        .process_group(0)
        .kill_on_drop(true)
        .spawn()?;
    let stranger_pgid =
        i32::try_from(stranger.id().expect("sleep is running")).expect("a pid fits in i32");
    let (_other, mut mismatched) = pending_chat("again").await?;
    laravel::model::update!(mismatched {
        status: TurnStatus::Running,
        process_identity: Some(laravel::db::Json(providers::ProcessIdentity {
            pgid: stranger_pgid,
            started: "an earlier process".to_owned()
        }))
    })
    .await?;
    // A group that is already gone, as on Linux where bwrap's --die-with-parent ended it with the worker.
    let mut exited = tokio::process::Command::new("true")
        .process_group(0)
        .spawn()?;
    let gone = i32::try_from(exited.id().expect("true was spawned")).expect("a pid fits in i32");
    exited.wait().await?;
    let (_third, mut orphaned) = pending_chat("once more").await?;
    laravel::model::update!(orphaned {
        status: TurnStatus::Running,
        process_identity: Some(laravel::db::Json(providers::ProcessIdentity {
            pgid: gone,
            started: "gone".to_owned()
        }))
    })
    .await?;

    assert_eq!(app::turns::recover().await?, 3);

    let status = tokio::time::timeout(std::time::Duration::from_secs(5), owned.wait())
        .await
        .expect("recovery killed the matching group")?;
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&status),
        Some(libc::SIGKILL)
    );
    assert!(
        stranger.try_wait()?.is_none(),
        "a mismatched start token is skipped"
    );
    stranger.kill().await?;
    for id in [matching.id, mismatched.id, orphaned.id] {
        let turn = Turn::find(id).await?.unwrap();
        assert_eq!(turn.status, TurnStatus::Failed);
        assert!(turn.process_identity.is_none());
    }
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_subagent_tool_links_to_its_task_and_output_is_capped(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let started_at = laravel::now().timestamp();
    let fake = scripted(vec![
        ProviderEvent::TaskUpdated(providers::TaskUpdate {
            exit_code: None,
            kind: protocol::TaskKind::Subagent,
            process_id: None,
            native_task_id: "agent-1".into(),
            tool_id: Some("spawn".into()),
            parent_native_task_id: None,
            subagent_type: Some("explorer".into()),
            description: "Look around".into(),
            status: protocol::TaskStatus::Running,
            background: false,
            last_tool: None,
            summary: None,
            tool_uses: None,
            tokens: None,
            started_at,
            completed_at: None,
        }),
        ProviderEvent::ToolStarted(ToolStart {
            tool_id: "t1".into(),
            name: "Bash".into(),
            preview: None,
            task_native_id: Some("agent-1".into()),
        }),
        ProviderEvent::ToolCompleted {
            tool_id: "t1".into(),
            output: Some("x".repeat(40 * 1024)),
        },
        ProviderEvent::Completed,
    ]);
    with_fake(&app, &fake);
    let (_thread, turn) = pending_chat("go").await?;

    app.job(RunTurn {
        turn_id: TurnId(turn.id),
    })
    .await
    .assert_succeeded();

    let reply_id = Turn::find(turn.id)
        .await?
        .unwrap()
        .assistant_message_id
        .unwrap();
    let task = app::models::Task::query()
        .filter(app::models::Task::message_id.eq(reply_id))
        .first()
        .await?
        .unwrap();
    let tool = ToolEvent::query()
        .filter(ToolEvent::message_id.eq(reply_id))
        .first()
        .await?
        .unwrap();
    assert_eq!(tool.task_id, Some(task.id));
    assert!(tool.output_truncated);
    assert!(tool.output.unwrap().len() <= providers::limits::MAX_OUTPUT_BYTES);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn attachments_reach_the_prompt(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let fake = scripted(vec![ProviderEvent::Completed]);
    with_fake(&app, &fake);
    let thread = ThreadId(laravel::str::Ulid::new());
    let image =
        app::attachments::store(thread.0, "shot.png", "image/png", &[0x89, b'P', b'N', b'G'])
            .await
            .expect("store");
    let doc = app::attachments::store(thread.0, "spec.md", "text/markdown", b"# spec")
        .await
        .expect("store");
    app::threads::create(protocol::CreateThread {
        model_options: Default::default(),
        interaction_mode: Default::default(),
        permission_mode: Default::default(),
        command_id: support::command_id(),
        id: thread,
        project_id: None,
        worktree: WorktreeChoice::New,
        provider: Provider::Claude,
        model: "claude-sonnet-5-5".into(),
        content: "look".into(),
        attachment_ids: vec![
            protocol::AttachmentId(image.id),
            protocol::AttachmentId(doc.id),
        ],
    })
    .await
    .expect("create");
    let turn = Turn::query()
        .filter(Turn::thread_id.eq(thread.0))
        .first()
        .await?
        .unwrap();

    app.job(RunTurn {
        turn_id: TurnId(turn.id),
    })
    .await
    .assert_succeeded();

    let prompt = &fake.sends()[0];
    assert_eq!(prompt.text, "look");
    assert!(
        prompt
            .attachment_text
            .starts_with("\n\n[Attached file \"shot.png\" is saved at: ")
    );
    assert!(
        prompt
            .attachment_text
            .contains("[Attached file \"spec.md\" is saved at: ")
    );
    assert_eq!(
        prompt.images,
        vec![std::path::PathBuf::from(&image.storage_path)]
    );
    assert_eq!(prompt.files.len(), 2);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn secret_values_never_reach_stored_output(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (mut thread, turn) = pending_chat("use the token").await?;
    // the checklist store takes updates only from the thread's own provider
    laravel::model::update!(thread {
        provider: app::models::Provider::Codex
    })
    .await?;
    seed_secret(&thread, &turn).await?;
    let fake = FakeProvider::new(Provider::Claude);
    let plan = plan("use ghp_live_value");
    fake.script_from(move |prompt| {
        let mut events = checklist_events(prompt, &plan);
        events.extend([
            ProviderEvent::Text("it is ghp_live_value".into()),
            ProviderEvent::ToolStarted(ToolStart {
                tool_id: "t".into(),
                name: "Bash".into(),
                preview: Some("echo ghp_live_value".into()),
                task_native_id: None,
            }),
            ProviderEvent::ToolCompleted {
                tool_id: "t".into(),
                output: Some("ghp_live_value".into()),
            },
            ProviderEvent::Completed,
        ]);
        events
    });
    with_fake(&app, &fake);

    app.job(RunTurn {
        turn_id: TurnId(turn.id),
    })
    .await
    .assert_succeeded();

    let reply = Message::find(
        Turn::find(turn.id)
            .await?
            .unwrap()
            .assistant_message_id
            .unwrap(),
    )
    .await?
    .unwrap();
    assert_eq!(reply.content, "it is [redacted]");
    let tool = ToolEvent::query()
        .filter(ToolEvent::message_id.eq(reply.id))
        .first()
        .await?
        .unwrap();
    assert_eq!(
        (tool.preview.as_deref(), tool.output.as_deref()),
        (Some("echo [redacted]"), Some("[redacted]"))
    );
    let (_, tasks, _) = app::checklist::view(ThreadId(thread.id)).await?.unwrap();
    assert_eq!(
        tasks
            .iter()
            .map(|task| task.title.as_str())
            .collect::<Vec<_>>(),
        ["use [redacted]"]
    );
    for (_, row) in support::changes("message")
        .await
        .into_iter()
        .chain(support::changes("tool_event").await)
        .chain(support::changes("checklist_task").await)
    {
        assert!(
            !serde_json::to_string(&row)
                .unwrap()
                .contains("ghp_live_value")
        );
    }
    assert_no_secret_values().await?;
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn capped_tool_output_keeps_no_fragment_of_a_value(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (thread, turn) = pending_chat("use the token").await?;
    seed_secret(&thread, &turn).await?;
    // over the output cap, so the middle cut lands inside some copy of the value
    let output = "ghp_live_value ".repeat(3000);
    let fake = scripted(vec![
        ProviderEvent::ToolStarted(ToolStart {
            tool_id: "t".into(),
            name: "Bash".into(),
            preview: None,
            task_native_id: None,
        }),
        ProviderEvent::ToolCompleted {
            tool_id: "t".into(),
            output: Some(output),
        },
        ProviderEvent::Completed,
    ]);
    with_fake(&app, &fake);

    app.job(RunTurn {
        turn_id: TurnId(turn.id),
    })
    .await
    .assert_succeeded();

    let tool = ToolEvent::query()
        .filter(ToolEvent::message_id.eq(reply_of(turn.id).await?.id))
        .first()
        .await?
        .unwrap();
    let stored = tool.output.unwrap();
    assert!(tool.output_truncated);
    assert!(
        stored
            .split("\n… [truncated] …\n")
            .flat_map(|side| side.split(' '))
            .all(|word| "[redacted]".contains(word)),
        "nothing but redactions, possibly cut, on either side of the cut"
    );
    assert_no_secret_values().await?;
    Ok(())
}

/// A Codex plan with one task titled `title`.
fn plan(title: &str) -> ServerNotification {
    serde_json::from_value(serde_json::json!({
        "method": "turn/plan/updated",
        "params": {
            "threadId": "native-1",
            "turnId": "native-2",
            "explanation": null,
            "plan": [{"step": format!("{title} [[vktr:task=a]]"), "status": "pending"}],
        }
    }))
    .unwrap()
}

/// The root attach and `plan`'s tasks, projected for the prompt's checklist writer.
fn checklist_events(prompt: &providers::Prompt, plan: &ServerNotification) -> Vec<ProviderEvent> {
    let turn = prompt.checklist.as_ref().expect("a checklist turn");
    let mut checklist = CodexChecklist::new(Projection::new(turn, Provider::Codex));
    checklist.begin_root(&turn.turn_id);
    checklist.attach_root(&turn.turn_id, "native-1", "native-2");
    checklist.accept(plan);
    checklist
        .take_updates()
        .into_iter()
        .map(ProviderEvent::Checklist)
        .collect()
}

/// Holds the scripted stream open after `before` until a message is steered into the turn,
/// running `between` first, then plays `after`.
async fn run_with_value_change<Fut>(
    app: &Application,
    thread: &Thread,
    turn_id: laravel::str::Ulid,
    before: Vec<ProviderEvent>,
    after: Vec<ProviderEvent>,
    between: impl FnOnce() -> Fut + Send + 'static,
) -> laravel::Result<()>
where
    Fut: std::future::Future<Output = laravel::Result<()>> + Send + 'static,
{
    let fake = FakeProvider::new(Provider::Claude);
    fake.script_until_steer(before, after);
    with_fake(app, &fake);
    let queued = laravel::model::create!(QueuedMessage {
        thread_id: thread.id,
        content: "carry on",
        model: thread.model.as_str(),
        send_now_requested: false,
        created_at: laravel::now().timestamp(),
    })
    .await?;
    let queued_id = queued.id;
    let change = laravel::task::spawn(async move {
        // `before` is flushed on its own before the stored values change
        until_reply_reads(turn_id, "working").await?;
        between().await?;
        let mut queued = QueuedMessage::find(queued_id).await?.unwrap();
        laravel::model::update!(queued {
            turn_id: Some(turn_id)
        })
        .await?;
        Ok::<_, laravel::Error>(())
    });
    app.job(RunTurn {
        turn_id: TurnId(turn_id),
    })
    .await
    .assert_succeeded();
    change.await??;
    Ok(())
}

/// Polls until `ready` holds, so a test acts once the job has reached that point rather than
/// after a guessed delay.
async fn until<F>(ready: impl Fn() -> F) -> laravel::Result<()>
where
    F: std::future::Future<Output = laravel::Result<bool>>,
{
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !ready().await? {
        assert!(
            std::time::Instant::now() < deadline,
            "the turn never reached the awaited state"
        );
        laravel::task::sleep(laravel::time::ToSpan::milliseconds(20)).await;
    }
    Ok(())
}

async fn until_reply_reads(turn_id: laravel::str::Ulid, text: &'static str) -> laravel::Result<()> {
    until(|| async move {
        let turn = Turn::find(turn_id).await?.unwrap();
        let Some(message_id) = turn.assistant_message_id else {
            return Ok(false);
        };
        Ok(Message::find(message_id)
            .await?
            .is_some_and(|message| message.content == text))
    })
    .await
}

async fn reply_of(turn_id: laravel::str::Ulid) -> laravel::Result<Message> {
    let turn = Turn::find(turn_id).await?.unwrap();
    Ok(Message::find(turn.assistant_message_id.unwrap())
        .await?
        .unwrap())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_value_from_an_earlier_turn_stays_redacted(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (thread, turn) = pending_chat("use the token").await?;
    seed_secret(&thread, &turn).await?;
    // the turn that received the value ended, and its rows went with it
    app::secrets::delete_for_turn(turn.id).await?;
    assert_no_secret_values().await?;
    let fake = scripted(vec![
        ProviderEvent::Text("it is ghp_live_value".into()),
        ProviderEvent::ToolStarted(ToolStart {
            tool_id: "t".into(),
            name: "Bash".into(),
            preview: Some("echo ghp_live_value".into()),
            task_native_id: None,
        }),
        ProviderEvent::ToolCompleted {
            tool_id: "t".into(),
            output: Some("ghp_live_value".into()),
        },
        ProviderEvent::Completed,
    ]);
    with_fake(&app, &fake);

    app.job(RunTurn {
        turn_id: TurnId(turn.id),
    })
    .await
    .assert_succeeded();

    let reply = reply_of(turn.id).await?;
    assert_eq!(reply.content, "it is [redacted]");
    let tool = ToolEvent::query()
        .filter(ToolEvent::message_id.eq(reply.id))
        .first()
        .await?
        .unwrap();
    assert_eq!(
        (tool.preview.as_deref(), tool.output.as_deref()),
        (Some("echo [redacted]"), Some("[redacted]"))
    );
    for (_, row) in support::changes("message")
        .await
        .into_iter()
        .chain(support::changes("tool_event").await)
    {
        assert!(
            !serde_json::to_string(&row)
                .unwrap()
                .contains("ghp_live_value")
        );
    }
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_value_stays_redacted_after_the_thread_is_archived_and_used_again(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (thread, turn) = pending_chat("use the token").await?;
    seed_secret(&thread, &turn).await?;
    app::secrets::delete_for_turn(turn.id).await?;
    app::thread_lifecycle::update(
        ThreadId(thread.id),
        protocol::UpdateThread {
            command_id: support::command_id(),
            action: protocol::ThreadAction::Archive,
        },
    )
    .await?;
    app::threads::send(
        ThreadId(thread.id),
        protocol::SendMessage {
            model_options: Default::default(),
            command_id: support::command_id(),
            content: "again".into(),
            model: "claude-sonnet-5-5".into(),
            attachment_ids: vec![],
        },
    )
    .await?;
    assert!(
        Thread::find(thread.id)
            .await?
            .unwrap()
            .archived_at
            .is_none()
    );
    let later = Turn::query()
        .filter(Turn::thread_id.eq(thread.id) & Turn::id.ne(turn.id))
        .first()
        .await?
        .unwrap();
    with_fake(
        &app,
        &scripted(vec![
            ProviderEvent::Text("it is ghp_live_value".into()),
            ProviderEvent::Completed,
        ]),
    );

    app.job(RunTurn {
        turn_id: TurnId(later.id),
    })
    .await
    .assert_succeeded();

    assert_eq!(reply_of(later.id).await?.content, "it is [redacted]");
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_value_deleted_mid_turn_stays_redacted(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (thread, turn) = pending_chat("use the token").await?;
    seed_secret(&thread, &turn).await?;
    let turn_id = turn.id;

    run_with_value_change(
        &app,
        &thread,
        turn.id,
        vec![ProviderEvent::Text("working".into())],
        vec![
            ProviderEvent::Text("it is ghp_live_value".into()),
            ProviderEvent::Completed,
        ],
        move || app::secrets::delete_for_turn(turn_id),
    )
    .await?;

    assert_eq!(reply_of(turn.id).await?.content, "it is [redacted]");
    for (_, row) in support::changes("message").await {
        assert!(
            !serde_json::to_string(&row)
                .unwrap()
                .contains("ghp_live_value")
        );
    }
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_value_answered_mid_turn_is_redacted_from_later_writes(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (thread, turn) = pending_chat("use the token").await?;
    let (thread_id, turn_id) = (thread.id, turn.id);

    run_with_value_change(
        &app,
        &thread,
        turn.id,
        vec![ProviderEvent::Text("working".into())],
        vec![
            ProviderEvent::Text("it is ghp_live_value".into()),
            ProviderEvent::Completed,
        ],
        move || store_token(thread_id, turn_id),
    )
    .await?;
    assert_no_secret_values().await?;

    let contents: Vec<String> = support::changes("message")
        .await
        .into_iter()
        .filter_map(|(_, row)| match row {
            Some(protocol::Entity::Message(message)) => Some(message.content),
            _ => None,
        })
        .collect();
    assert!(
        contents.iter().any(|content| content == "working"),
        "the first flush lands before the value is stored: {contents:?}"
    );
    assert_eq!(reply_of(turn.id).await?.content, "it is [redacted]");
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_value_answered_mid_turn_is_cut_from_output_before_the_size_cap(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (thread, turn) = pending_chat("use the token").await?;
    let (thread_id, turn_id) = (thread.id, turn.id);
    // the cap keeps this many bytes at each end; the value straddles the end of the head
    let kept = (providers::limits::MAX_OUTPUT_BYTES - "\n… [truncated] …\n".len()) / 2;
    let output = format!(
        "{}ghp_live_value{}",
        "a".repeat(kept - 5),
        "b".repeat(40_000)
    );

    run_with_value_change(
        &app,
        &thread,
        turn.id,
        vec![ProviderEvent::Text("working".into())],
        vec![
            ProviderEvent::ToolStarted(ToolStart {
                tool_id: "t".into(),
                name: "Bash".into(),
                preview: None,
                task_native_id: None,
            }),
            ProviderEvent::ToolCompleted {
                tool_id: "t".into(),
                output: Some(output),
            },
            ProviderEvent::Completed,
        ],
        move || store_token(thread_id, turn_id),
    )
    .await?;

    let tool = ToolEvent::query()
        .filter(ToolEvent::message_id.eq(reply_of(turn.id).await?.id))
        .first()
        .await?
        .unwrap();
    let stored = tool.output.unwrap();
    assert!(!stored.contains("ghp_"), "a piece of the value was stored");
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_failed_turn_keeps_secret_values_out_of_its_error(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (thread, turn) = pending_chat("use the token").await?;
    seed_secret(&thread, &turn).await?;
    let fake = scripted(vec![ProviderEvent::Failed(
        "auth failed for ghp_live_value".into(),
    )]);
    with_fake(&app, &fake);

    app.job(RunTurn {
        turn_id: TurnId(turn.id),
    })
    .await
    .assert_succeeded();

    let turn = Turn::find(turn.id).await?.unwrap();
    assert_eq!(turn.error.as_deref(), Some("auth failed for [redacted]"));
    assert_no_secret_values().await?;
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_value_answered_after_the_last_write_stays_out_of_the_error(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (thread, turn) = pending_chat("use the token").await?;
    let (thread_id, turn_id) = (thread.id, turn.id);

    // answered once the first write has landed, and nothing is written before the turn fails
    run_with_value_change(
        &app,
        &thread,
        turn.id,
        vec![ProviderEvent::Text("working".into())],
        vec![ProviderEvent::Failed(
            "auth failed for ghp_live_value".into(),
        )],
        move || store_token(thread_id, turn_id),
    )
    .await?;

    let turn = Turn::find(turn.id).await?.unwrap();
    assert_eq!(turn.error.as_deref(), Some("auth failed for [redacted]"));
    assert_no_secret_values().await?;
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn redaction_covers_events_recorded_late_in_the_turn(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (thread, turn) = pending_chat("use the token").await?;
    seed_secret(&thread, &turn).await?;
    let turn_id = turn.id;

    // the row is gone mid-turn, and the value is still echoed afterwards
    run_with_value_change(
        &app,
        &thread,
        turn.id,
        vec![ProviderEvent::Text("working".into())],
        vec![
            ProviderEvent::Text("token ghp_live_value".into()),
            ProviderEvent::ToolStarted(ToolStart {
                tool_id: "t".into(),
                name: "Bash".into(),
                preview: None,
                task_native_id: None,
            }),
            ProviderEvent::ToolCompleted {
                tool_id: "t".into(),
                output: Some("ghp_live_value".into()),
            },
            ProviderEvent::Failed("auth failed for ghp_live_value".into()),
        ],
        move || app::secrets::delete_for_turn(turn_id),
    )
    .await?;

    let reply = reply_of(turn.id).await?;
    assert_eq!(reply.content, "token [redacted]");
    let tool = ToolEvent::query()
        .filter(ToolEvent::message_id.eq(reply.id))
        .first()
        .await?
        .unwrap();
    assert_eq!(tool.output.as_deref(), Some("[redacted]"));
    assert_eq!(
        Turn::find(turn.id).await?.unwrap().error.as_deref(),
        Some("auth failed for [redacted]")
    );
    for entity in ["message", "tool_event", "turn"] {
        for (_, row) in support::changes(entity).await {
            assert!(
                !serde_json::to_string(&row)
                    .unwrap()
                    .contains("ghp_live_value"),
                "{entity}"
            );
        }
    }
    assert_no_secret_values().await?;
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_setup_failure_holds_the_queue_until_retry_succeeds(
    app: Application,
) -> laravel::Result<()> {
    use app::models::SetupStatus;
    let _queue = queue::fake();
    let seeded = support::seed().await?;
    let mut turn = seeded.turn;
    laravel::model::update!(turn {
        status: TurnStatus::Pending,
        started_at: None
    })
    .await?;
    let worktree = seeded.worktree.id;
    app::worktrees::mark(worktree, SetupStatus::Failed, Some("setup".into())).await?;
    app.job(RunTurn {
        turn_id: TurnId(turn.id),
    })
    .await
    .assert_succeeded();
    let latest = || app::threads::latest_turn(seeded.thread.id);
    let failed = latest().await?.unwrap();
    assert_eq!(failed.id, turn.id);
    assert_eq!(failed.status, TurnStatus::Failed);
    assert_eq!(failed.error.as_deref(), Some(app::threads::SETUP_FAILED));
    app::worktrees::mark(worktree, SetupStatus::Running, None).await?;
    assert_eq!(latest().await?.unwrap().id, turn.id);
    app::worktrees::mark(worktree, SetupStatus::Ready, None).await?;
    let next = latest().await?.unwrap();
    assert_eq!(next.status, TurnStatus::Pending);
    assert_eq!(
        Message::find_or_fail(next.user_message_id).await?.content,
        "Also update the tests."
    );
    Ok(())
}

#[laravel::test]
async fn restart_continues_twice_without_consuming_the_queue(
    _app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (mut thread, mut turn) = pending_chat("go").await?;
    laravel::model::update!(thread {
        provider_session_id: Some("session".to_owned())
    })
    .await?;
    let model = turn.model.clone();
    let app::threads::Sent::Queued(id) =
        app::threads::send_thread_message(&mut thread, "later", &model, &[]).await?
    else {
        panic!("expected queued message")
    };
    for attempt in 0..=2 {
        assert_eq!(turn.restart_attempt, attempt);
        laravel::model::update!(turn {
            status: TurnStatus::Running
        })
        .await?;
        assert_eq!(app::turns::recover().await?, 1);
        assert_eq!(app::turns::recover().await?, 0);
        assert!(QueuedMessage::find(id).await?.is_some());
        if attempt == 2 {
            assert!(app::threads::active_turn(thread.id).await?.is_none());
            break;
        }
        assert_eq!(
            Turn::find_or_fail(turn.id).await?.status,
            TurnStatus::Interrupted
        );
        turn = app::threads::active_turn(thread.id).await?.unwrap();
        let prompt = Message::find_or_fail(turn.user_message_id).await?;
        assert!(prompt.hidden);
        assert_eq!(prompt.content, app::thread_lifecycle::CONTINUE_PROMPT);
    }
    Ok(())
}

fn background_update() -> providers::TaskUpdate {
    let started_at = laravel::now().timestamp();
    providers::TaskUpdate {
        exit_code: None,
        kind: protocol::TaskKind::Subagent,
        process_id: None,
        native_task_id: "agent-1".into(),
        tool_id: Some("spawn".into()),
        parent_native_task_id: None,
        subagent_type: Some("explorer".into()),
        description: "Look around".into(),
        status: protocol::TaskStatus::Running,
        background: true,
        last_tool: None,
        summary: None,
        tool_uses: None,
        tokens: None,
        started_at,
        completed_at: None,
    }
}

#[laravel::test(app = support::in_temp_home)]
async fn completion_starts_a_hidden_continuation(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let mut task = background_update();
    let start = ProviderEvent::TaskUpdated(task.clone());
    task.status = protocol::TaskStatus::Completed;
    let fake = scripted(vec![
        start,
        ProviderEvent::WaitingOnTasks(true),
        ProviderEvent::TaskUpdated(task),
        ProviderEvent::Completed,
    ]);
    with_fake(&app, &fake);
    let (thread, turn) = pending_chat("go").await?;
    app.job(RunTurn {
        turn_id: TurnId(turn.id),
    })
    .await
    .assert_succeeded();
    for _ in 0..100 {
        if let Some(next) = app::threads::active_turn(thread.id).await?
            && next.id != turn.id
        {
            let prompt = Message::find_or_fail(next.user_message_id).await?;
            assert!(prompt.hidden);
            assert!(prompt.content.contains("Subagent finished · Look around"));
            return Ok(());
        }
        laravel::task::sleep(laravel::time::ToSpan::milliseconds(20)).await;
    }
    panic!("no continuation")
}

#[laravel::test(app = support::in_temp_home)]
async fn background_work_allows_messages_and_stops_separately(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let fake = FakeProvider::new(Provider::Claude);
    fake.script_until_interrupt(
        vec![
            ProviderEvent::TaskUpdated(background_update()),
            ProviderEvent::WaitingOnTasks(true),
        ],
        vec![ProviderEvent::Completed],
    );
    with_fake(&app, &fake);
    let (mut thread, turn) = pending_chat("go").await?;
    app.job(RunTurn {
        turn_id: TurnId(turn.id),
    })
    .await
    .assert_succeeded();
    assert!(app::threads::active_turn(thread.id).await?.is_none());
    let model = thread.model.clone();
    assert!(matches!(
        app::threads::send_thread_message(&mut thread, "and this", &model, &[]).await?,
        app::threads::Sent::Started(_)
    ));
    app::threads::stop_background(ThreadId(thread.id), protocol::CommandId::new()).await?;
    for _ in 0..100 {
        if app::models::Task::query().first().await?.unwrap().status
            == app::models::TaskStatus::Stopped
        {
            assert!(app::threads::active_turn(thread.id).await?.is_some());
            return Ok(());
        }
        laravel::task::sleep(laravel::time::ToSpan::milliseconds(20)).await;
    }
    panic!("background stop timed out")
}

#[laravel::test(app = support::in_temp_home)]
async fn completion_queues_behind_a_user_turn_and_pending_message(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let fake = FakeProvider::new(Provider::Claude);
    let mut task = background_update();
    task.kind = protocol::TaskKind::Command;
    task.description = "make test".into();
    let start = ProviderEvent::TaskUpdated(task.clone());
    task.status = protocol::TaskStatus::Failed;
    task.exit_code = Some(1);
    let finish = fake.script_until_interrupt(
        vec![start, ProviderEvent::WaitingOnTasks(true)],
        vec![ProviderEvent::TaskUpdated(task), ProviderEvent::Completed],
    );
    with_fake(&app, &fake);
    let (mut thread, turn) = pending_chat("go").await?;
    app.job(RunTurn {
        turn_id: TurnId(turn.id),
    })
    .await
    .assert_succeeded();
    let model = thread.model.clone();
    assert!(matches!(
        app::threads::send_thread_message(&mut thread, "foreground", &model, &[]).await?,
        app::threads::Sent::Started(_)
    ));
    assert!(matches!(
        app::threads::send_thread_message(&mut thread, "queued", &model, &[]).await?,
        app::threads::Sent::Queued(_)
    ));
    finish.notify_one();
    for _ in 0..100 {
        let rows: Vec<QueuedMessage> = QueuedMessage::query()
            .order_by(QueuedMessage::created_at.asc())
            .get()
            .await?;
        if rows.len() == 2 {
            assert_eq!(rows[0].content, "queued");
            assert!(rows[1].hidden);
            assert_eq!(
                rows[1].content,
                format!(
                    "{}Command failed (exit 1) · make test",
                    protocol::BACKGROUND_NOTICE
                )
            );
            return Ok(());
        }
        laravel::task::sleep(laravel::time::ToSpan::milliseconds(20)).await;
    }
    panic!("no queued continuation")
}
