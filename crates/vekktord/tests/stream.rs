mod support;

use app::changes;
use app::models::CommandReceipt;
use futures::StreamExt;
use laravel::db;
use laravel::model::{create, update};
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use protocol::{EntityKind, PROTOCOL_VERSION, Snapshot, StreamFrame};
use std::time::Duration;

fn recorded(file: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../protocol/testdata/contracts")
        .join(file);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

async fn record_many(count: i64) -> laravel::Result<(i64, i64)> {
    db::transaction(async |_tx| {
        let first = changes::record_delete(EntityKind::Thread, "x").await?;
        let mut last = first;
        for _ in 1..count {
            last = changes::record_delete(EntityKind::Thread, "x").await?;
        }
        Ok((first, last))
    })
    .await
}

#[laravel::test]
async fn the_snapshot_holds_live_rows_and_the_current_sequence(
    app: Application,
) -> laravel::Result<()> {
    let seeded = support::seed().await?;
    let token = app::auth::issue_session("tests").await?;

    let response = app.get("/api/snapshot").token(&token).await;
    response.assert_ok();
    support::assert_same_shape(
        &response.json(),
        &support::sample("snapshot.json"),
        "snapshot",
    );
    let snapshot: Snapshot = serde_json::from_value(response.json())?;

    assert_eq!(snapshot.protocol_version, PROTOCOL_VERSION);
    assert_eq!(snapshot.sequence, changes::latest_sequence().await?);
    assert_eq!(
        snapshot.projects,
        vec![protocol::Project::from(&seeded.project)]
    );
    assert_eq!(
        snapshot.worktrees,
        vec![protocol::Worktree::from(&seeded.worktree)]
    );
    assert_eq!(
        snapshot.threads,
        vec![protocol::Thread::from(&seeded.thread)]
    );
    // The seeded turn's in-memory `completed_at` keeps nanoseconds the database drops.
    let stored_turn = app::models::Turn::find(seeded.turn.id).await?.unwrap();
    assert_eq!(snapshot.turns, vec![protocol::Turn::from(&stored_turn)]);
    assert_eq!(
        snapshot.queued_messages,
        vec![protocol::QueuedMessage::from(&seeded.queued_message)]
    );
    assert_eq!(
        snapshot.pending_secrets,
        vec![protocol::Secret::from(&seeded.secret)]
    );
    assert_eq!(
        snapshot.open_questions,
        vec![protocol::Question::from(&seeded.question)]
    );
    assert_eq!(
        snapshot.pr_links,
        vec![protocol::PrLink::from(&seeded.pr_link)]
    );
    assert!(snapshot.queued_attachments.is_empty());
    assert_eq!(
        snapshot.providers,
        vec![protocol::ProviderStatus::try_from(&seeded.provider_status)?]
    );
    assert_eq!(
        snapshot.provider_tasks,
        vec![protocol::ProviderTask::from(&seeded.provider_task)]
    );
    Ok(())
}

#[laravel::test]
async fn the_snapshot_holds_attachments_staged_on_a_queued_message(
    _app: Application,
) -> laravel::Result<()> {
    let seeded = support::seed().await?;
    let staged = create!(app::models::Attachment {
        thread_id: seeded.thread.id,
        message_id: None,
        queued_message_id: Some(seeded.queued_message.id),
        name: "notes.txt",
        mime: "text/plain",
        size_bytes: 12,
        storage_path: "attachments/notes.txt",
        created_at: seeded.queued_message.created_at,
    })
    .await?;
    create!(app::models::Attachment {
        thread_id: seeded.thread.id,
        message_id: seeded.attachment.message_id,
        queued_message_id: Some(seeded.queued_message.id),
        name: "sent.txt",
        mime: "text/plain",
        size_bytes: 8,
        storage_path: "attachments/sent.txt",
        created_at: seeded.queued_message.created_at,
    })
    .await?;

    let snapshot = app::http::handlers::snapshot::build().await?;

    let ids: Vec<_> = snapshot
        .queued_attachments
        .iter()
        .map(|attachment| attachment.id.0)
        .collect();
    assert_eq!(ids, vec![staged.id]);
    Ok(())
}

#[laravel::test]
async fn a_deleted_threads_rows_leave_the_snapshot_with_it(
    _app: Application,
) -> laravel::Result<()> {
    let seeded = support::seed().await?;
    let mut thread = seeded.thread.clone();
    update!(thread {
        deleted_at: Some(laravel::now().timestamp())
    })
    .await?;

    let snapshot = app::http::handlers::snapshot::build().await?;
    assert!(snapshot.threads.is_empty());
    assert!(snapshot.turns.is_empty());
    assert!(
        snapshot.queued_messages.is_empty(),
        "the deleted thread's queued message is not sent"
    );
    assert!(
        snapshot.pending_secrets.is_empty(),
        "the deleted thread's secret request is not sent"
    );
    assert!(
        snapshot.open_questions.is_empty(),
        "the deleted thread's open question is not sent"
    );
    assert!(
        snapshot.pr_links.is_empty(),
        "the deleted thread's pull request link is not sent"
    );
    assert_eq!(
        snapshot.worktrees,
        vec![protocol::Worktree::from(&seeded.worktree)]
    );
    Ok(())
}

#[laravel::test]
async fn a_removed_project_stays_while_a_live_thread_uses_it(
    _app: Application,
) -> laravel::Result<()> {
    let seeded = support::seed().await?;
    let mut project = seeded.project.clone();
    update!(project {
        removed_at: Some(laravel::now().timestamp())
    })
    .await?;
    let removed = app::models::Project::find(project.id).await?.unwrap();

    let snapshot = app::http::handlers::snapshot::build().await?;
    assert_eq!(
        snapshot.projects,
        vec![protocol::Project::from(&removed)],
        "its live thread still references it"
    );
    assert!(snapshot.projects[0].removed_at.is_some());

    let mut thread = seeded.thread.clone();
    update!(thread {
        deleted_at: Some(laravel::now().timestamp())
    })
    .await?;
    let snapshot = app::http::handlers::snapshot::build().await?;
    assert!(
        snapshot.projects.is_empty(),
        "no live thread references it any more"
    );
    Ok(())
}

#[laravel::test]
async fn reads_need_a_session(app: Application) {
    app.get("/api/snapshot").await.assert_unauthorized();
    app.get("/api/changes/stream?after=0")
        .await
        .assert_unauthorized();
}

#[laravel::test]
async fn changes_resume_after_a_cursor_in_order(_app: Application) -> laravel::Result<()> {
    let (first, last) = record_many(3).await?;
    let resumed = changes::after(first, 100).await?;
    let sequences: Vec<i64> = resumed.iter().map(|change| change.sequence).collect();
    assert_eq!(sequences, vec![first + 1, last]);
    assert!(changes::after(last, 100).await?.is_empty());
    assert_eq!(changes::after(first, 1).await?.len(), 1);
    Ok(())
}

#[laravel::test]
async fn pruning_keeps_the_newest_window(_app: Application) -> laravel::Result<()> {
    let (first, last) = record_many(changes::WINDOW + changes::PRUNE_EVERY + 1).await?;
    let kept = changes::after(first - 1, 100_000).await?;
    let oldest = kept.first().expect("rows kept").sequence;
    assert!(oldest > first, "the oldest rows were pruned");
    assert!(
        last - oldest + 1 >= changes::WINDOW,
        "at least the window is kept"
    );
    assert!(
        last - oldest + 1 < changes::WINDOW + changes::PRUNE_EVERY,
        "no more than one prune period over"
    );
    assert!(changes::needs_snapshot(first - 1).await?);
    assert!(!changes::needs_snapshot(oldest - 1).await?);
    assert!(!changes::needs_snapshot(last).await?);
    assert!(changes::needs_snapshot(last + 1).await?);
    Ok(())
}

#[laravel::test]
async fn old_command_receipts_are_pruned_with_the_log(_app: Application) -> laravel::Result<()> {
    let old = create!(CommandReceipt {
        command_id: laravel::str::ulid(),
        created_at: laravel::now() - (changes::RECEIPT_HOURS + 1).hours()
    })
    .await?;
    let fresh = create!(CommandReceipt {
        command_id: laravel::str::ulid(),
        created_at: laravel::now()
    })
    .await?;
    record_many(changes::PRUNE_EVERY).await?;
    assert!(
        CommandReceipt::find(old.command_id).await?.is_none(),
        "a receipt older than a day is gone"
    );
    assert!(
        CommandReceipt::find(fresh.command_id).await?.is_some(),
        "a recent receipt is kept"
    );
    Ok(())
}

#[laravel::test]
async fn a_stale_cursor_gets_snapshot_required(app: Application) -> laravel::Result<()> {
    let (first, _) = record_many(changes::WINDOW + changes::PRUNE_EVERY + 1).await?;
    let token = app::auth::issue_session("tests").await?;

    let response = app
        .get(format!("/api/changes/stream?after={}", first - 1))
        .token(&token)
        .await;
    response
        .assert_ok()
        .assert_header_contains("content-type", "text/event-stream");
    assert_eq!(
        response.text(),
        recorded("snapshot-required.sse"),
        "the producer's frame matches the contract sample"
    );
    Ok(())
}

#[laravel::test]
async fn a_cursor_ahead_of_the_log_gets_snapshot_required(app: Application) -> laravel::Result<()> {
    let token = app::auth::issue_session("tests").await?;
    let response = app.get("/api/changes/stream?after=999").token(&token).await;
    assert!(response.text().contains("event: snapshot_required"));
    Ok(())
}

#[laravel::test]
async fn a_step_whose_cursor_was_pruned_past_asks_for_a_snapshot(
    _app: Application,
) -> laravel::Result<()> {
    let (first, _) = record_many(5).await?;
    assert!(matches!(
        app::http::handlers::changes::step(first).await?,
        app::http::handlers::changes::Step::Changes(batch) if batch.len() == 4
    ));

    record_many(changes::WINDOW + changes::PRUNE_EVERY).await?;
    assert!(
        matches!(
            app::http::handlers::changes::step(first).await?,
            app::http::handlers::changes::Step::SnapshotRequired
        ),
        "rows exist after the cursor, but the gap before them is gone"
    );
    Ok(())
}

#[laravel::test]
async fn the_frame_stream_sends_changes_then_ends_on_a_pruned_gap(
    _app: Application,
) -> laravel::Result<()> {
    let (first, last) = record_many(3).await?;
    let mut frames = Box::pin(app::http::handlers::changes::frames(first - 1));
    for sequence in first..=last {
        match frames.next().await {
            Some(StreamFrame::Change(change)) => assert_eq!(change.sequence, sequence),
            other => panic!("expected change {sequence}, got {other:?}"),
        }
    }

    record_many(changes::WINDOW + changes::PRUNE_EVERY).await?;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), frames.next()).await,
        Ok(Some(StreamFrame::SnapshotRequired))
    );
    assert!(frames.next().await.is_none(), "the stream ends after it");
    Ok(())
}

#[laravel::test]
async fn an_idle_frame_stream_waits_then_delivers_the_next_change(
    _app: Application,
) -> laravel::Result<()> {
    let (_, last) = record_many(1).await?;
    let mut frames = Box::pin(app::http::handlers::changes::frames(last));
    assert!(
        tokio::time::timeout(Duration::from_millis(200), frames.next())
            .await
            .is_err(),
        "nothing new, so the stream waits"
    );
    record_many(1).await?;
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(5), frames.next()).await,
        Ok(Some(StreamFrame::Change(_)))
    ));
    Ok(())
}

#[laravel::test]
async fn a_change_frame_renders_as_the_recorded_stream(_app: Application) -> laravel::Result<()> {
    use laravel::http::IntoResponse as _;

    let recorded = recorded("change-stream.sse");
    for block in recorded
        .split("\n\n")
        .filter(|block| block.starts_with("event:"))
    {
        let data = block
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .expect("a data line");
        let frame: StreamFrame = serde_json::from_str(data)?;
        let event = app::http::handlers::changes::frame_event(&frame)?;
        let response = laravel::http::sse::EventStream::new(futures::stream::iter([event]))
            .without_end_event()
            .into_response();
        let body =
            laravel::axum::body::to_bytes(response.into_http().into_body(), usize::MAX).await?;
        assert_eq!(String::from_utf8(body.to_vec())?, format!("{block}\n\n"));
    }
    Ok(())
}

#[laravel::test]
async fn tool_previews_are_redacted_and_only_the_result_replays(
    _app: Application,
) -> laravel::Result<()> {
    use providers::{ProviderEvent, ToolStart};
    let seeded = support::seed().await?;
    let mut writer = app::turn_writer::TurnWriter::new(
        &seeded.turn,
        &seeded.thread,
        seeded.assistant_message,
        vec!["private".into()],
    );
    let before = changes::latest_sequence().await?;
    writer.apply(ProviderEvent::ToolStarted(ToolStart {
        tool_id: "preview".into(),
        name: "commandExecution".into(),
        preview: None,
        task_native_id: None,
    }));
    writer.apply(ProviderEvent::ToolOutput {
        tool_id: "preview".into(),
        output: "transient private".into(),
    });
    writer.flush().await?;
    let frames = app::http::handlers::changes::frames(before);
    tokio::pin!(frames);
    let id = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(frame) = frames.next().await {
            if let StreamFrame::ToolProgress { id, progress } = frame
                && progress.starts_with("transient")
            {
                assert!(!progress.contains("private"));
                return id;
            }
        }
        panic!("stream ended");
    })
    .await
    .unwrap();
    writer.apply(ProviderEvent::ToolCompleted {
        tool_id: "preview".into(),
        output: Some("final".into()),
    });
    writer.apply(ProviderEvent::ToolResultDetails {
        tool_id: "preview".into(),
        exit_code: Some(7),
        diff: Some("+private".into()),
    });
    writer.flush().await?;
    let row = app::models::ToolEvent::find(id.0).await?.unwrap();
    assert_eq!(row.exit_code, Some(7));
    assert!(row.progress.is_none());
    assert_eq!(row.output.as_deref(), Some("final"));
    assert!(!row.diff.unwrap().contains("private"));
    let history = serde_json::to_string(&changes::after(before, 500).await?)?;
    assert!(!history.contains("transient"));
    assert!(history.contains("final"));
    Ok(())
}

#[laravel::test]
async fn turn_usage_and_compaction_survive_separate_flushes(
    _app: Application,
) -> laravel::Result<()> {
    let seeded = support::seed().await?;
    let mut writer = app::turn_writer::TurnWriter::new(
        &seeded.turn,
        &seeded.thread,
        seeded.assistant_message,
        vec![],
    );
    writer.apply(providers::ProviderEvent::Compacted(protocol::Compaction {
        before: Some(1200),
        after: None,
    }));
    writer.flush().await?;
    writer.apply(providers::ProviderEvent::Usage(protocol::TurnUsage {
        input: Some(300),
        cached: Some(100),
        output: Some(20),
        reasoning: None,
        context_used: Some(320),
        context_limit: Some(200000),
    }));
    writer.flush().await?;
    let row = app::models::Turn::find_or_fail(seeded.turn.id).await?;
    let turn = protocol::Turn::from(&row);
    assert_eq!(turn.usage.unwrap().cached, Some(100));
    assert_eq!(
        turn.compaction,
        Some(protocol::Compaction {
            before: Some(1200),
            after: Some(320)
        })
    );
    Ok(())
}

#[laravel::test]
async fn revocation_ends_an_open_stream(app: Application) -> laravel::Result<()> {
    app::auth::issue_session("test").await?;
    let id = app::models::RunnerSession::query()
        .first()
        .await?
        .unwrap()
        .id;
    let mut stream = std::pin::pin!(app::http::handlers::changes::session_frames(0, id));
    record_many(1).await?;
    assert!(stream.next().await.is_some());
    app.command("session:revoke --all").await;
    assert!(
        tokio::time::timeout(Duration::from_secs(8), stream.next())
            .await
            .unwrap()
            .is_none()
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn background_work_survives_completion_but_fails_on_restart() -> laravel::Result<()> {
    let seed = support::seed().await?;
    let mut task = seed.task;
    update!(task {
        background: true,
        status: app::models::TaskStatus::Running
    })
    .await?;
    app::threads::finish_turn(seed.turn, app::threads::TurnEnd::Completed).await?;
    let snapshot = app::http::handlers::snapshot::build().await?;
    assert_eq!(snapshot.background_tasks.len(), 1);
    assert_eq!(snapshot.background_tasks[0].id.0, task.id);
    app::turns::recover().await?;
    assert_eq!(
        app::models::Task::find_or_fail(task.id).await?.status,
        app::models::TaskStatus::Failed
    );
    assert!(
        app::http::handlers::snapshot::build()
            .await?
            .background_tasks
            .is_empty()
    );
    Ok(())
}
