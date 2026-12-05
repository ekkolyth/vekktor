mod support;

use app::checklist::RootOutcome;
use app::models::{Message, Provider, Role, Thread, Turn, TurnStatus};
use codex_app_server::generated::servernotification::ServerNotification;
use laravel::Application;
use laravel::model::{create, update};
use protocol::checklist::*;
use protocol::{ThreadId, TurnId};
use providers::checklist::{ChecklistTurn, codex::CodexChecklist, projection::Projection};

/// A Codex thread titled "Checklist" and its claimed turn.
async fn claimed_turn() -> (Thread, Turn) {
    let now = laravel::now().timestamp();
    let thread = create!(Thread {
        title: "Checklist",
        provider: Provider::Codex,
        model: "gpt-6.2-sol",
        created_at: now,
        last_message_at: now,
    })
    .await
    .unwrap();
    let user_message = create!(Message {
        thread_id: thread.id,
        role: Role::User,
        content: "Plan the work.",
        created_at: now,
    })
    .await
    .unwrap();
    let mut turn = create!(Turn {
        thread_id: thread.id,
        status: TurnStatus::Running,
        model: "gpt-6.2-sol",
        user_message_id: user_message.id,
        created_at: now,
        started_at: Some(now),
    })
    .await
    .unwrap();
    let assistant = create!(Message {
        thread_id: thread.id,
        turn_id: Some(turn.id),
        role: Role::Assistant,
        content: "",
        created_at: now,
    })
    .await
    .unwrap();
    update!(turn {
        assistant_message_id: Some(assistant.id)
    })
    .await
    .unwrap();
    (thread, turn)
}

fn tracker(thread: &Thread, turn: &Turn, state: ChecklistState) -> CodexChecklist {
    let mut checklist = CodexChecklist::new(Projection::new(
        &ChecklistTurn {
            turn_id: turn.id.to_string(),
            writer_id: "writer".into(),
            thread_id: thread.id.to_string(),
            thread_title: thread.title.clone(),
            thread_instructions: String::new(),
            state,
        },
        protocol::Provider::Codex,
    ));
    checklist.begin_root(&turn.id.to_string());
    checklist.attach_root(&turn.id.to_string(), "native-1", "native-2");
    checklist
}

fn plan(turn: &str, steps: &[(&str, &str, &str)]) -> ServerNotification {
    let plan: Vec<_> = steps
        .iter()
        .map(|(id, title, status)| {
            serde_json::json!({"step": format!("{title} [[vktr:task={id}]]"), "status": status})
        })
        .collect();
    serde_json::from_value(serde_json::json!({
        "method": "turn/plan/updated",
        "params": {"threadId": "native-1", "turnId": turn, "explanation": null, "plan": plan}
    }))
    .unwrap()
}

fn codex_lines() -> Vec<ServerNotification> {
    std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../codex_app_server/testdata/contracts/checklist.jsonl"
    ))
    .unwrap()
    .lines()
    .filter(|line| line.contains("\"method\"") && !line.contains("\"explanation\":123"))
    .map(|line| serde_json::from_str(line).unwrap())
    .collect()
}

async fn entities(kind: &str) -> Vec<protocol::Entity> {
    support::changes(kind)
        .await
        .into_iter()
        .filter_map(|(_, row)| row)
        .collect()
}

#[laravel::test]
async fn open_write_and_change_rows(_app: Application) {
    let (thread, turn) = claimed_turn().await;
    let state = app::checklist::open(ThreadId(thread.id), TurnId(turn.id), "writer")
        .await
        .unwrap();
    assert_eq!(
        state
            .cursor
            .as_ref()
            .map(|cursor| (cursor.writer_id.as_str(), cursor.sequence)),
        Some(("writer", 0))
    );
    let mut checklist = tracker(&thread, &turn, state);
    let attach = checklist.take_updates().remove(0);
    assert!(matches!(attach.change, ChecklistChange::AttachRoot { .. }) && attach.sequence == 1);
    assert_eq!(
        app::checklist::write(&attach).await.unwrap().status,
        AckStatus::Applied
    );
    assert_eq!(
        app::checklist::write(&attach).await.unwrap().status,
        AckStatus::Duplicate
    );
    checklist.accept(&plan("native-2", &[("a", "Task a", "pending")]));
    let tasks = checklist.take_updates().remove(0);
    let ack = app::checklist::write(&tasks).await.unwrap();
    assert_eq!((ack.status, ack.revision), (AckStatus::Applied, 1));
    let gap = ChecklistUpdate {
        sequence: 5,
        ..tasks.clone()
    };
    assert_eq!(
        app::checklist::write(&gap).await.unwrap().status,
        AckStatus::Gap
    );
    let stale = ChecklistUpdate {
        writer_id: "someone-else".into(),
        ..tasks
    };
    assert_eq!(
        app::checklist::write(&stale).await.unwrap().status,
        AckStatus::Stale
    );
    assert!(entities("checklist").await.iter().any(|entity| matches!(
        entity,
        protocol::Entity::Checklist(checklist)
            if checklist.revision == 1 && checklist.thread_id == ThreadId(thread.id)
    )));
    assert!(
        entities("checklist_task")
            .await
            .iter()
            .any(|entity| matches!(
                entity,
                protocol::Entity::ChecklistTask(task)
                    if task.id == "a" && task.status == ChecklistTaskStatus::Pending
            ))
    );
    assert!(
        entities("checklist_agent_run")
            .await
            .iter()
            .any(|entity| matches!(
                entity,
                protocol::Entity::ChecklistAgentRun(run) if run.id == turn.id.to_string()
            ))
    );
}

#[laravel::test]
async fn apply_writes_and_delete_page_pages_through_the_rows(_app: Application) {
    let (thread, turn) = claimed_turn().await;
    let state = app::checklist::open(ThreadId(thread.id), TurnId(turn.id), "writer")
        .await
        .unwrap();
    let mut checklist = tracker(&thread, &turn, state);
    for update in checklist.take_updates() {
        app::checklist::apply(&turn, update).await.unwrap();
    }
    checklist.accept(&plan(
        "native-2",
        &[("a", "Task a", "pending"), ("b", "Task b", "pending")],
    ));
    for update in checklist.take_updates() {
        app::checklist::apply(&turn, update).await.unwrap();
    }
    assert_eq!(
        app::checklist::load(ThreadId(thread.id))
            .await
            .unwrap()
            .tasks
            .len(),
        2
    );
    assert!(app::checklist::instructions(protocol::Provider::Codex).starts_with("Use a Checklist"));
    let mut deleted = 0;
    loop {
        let page = app::checklist::delete_page(thread.id, 2).await.unwrap();
        assert!(page <= 2);
        if page == 0 {
            break;
        }
        deleted += page;
    }
    assert_eq!(
        deleted, 6,
        "header, two tasks, the root run, its agent and its attempt"
    );
    let left = app::checklist::load(ThreadId(thread.id)).await.unwrap();
    assert!(left.tasks.is_empty() && left.cursor.is_none());
    assert!(
        app::checklist::view(ThreadId(thread.id))
            .await
            .unwrap()
            .is_none()
    );
}

#[laravel::test]
async fn apply_owns_the_sequence_and_reaches_the_capacity_rule(_app: Application) {
    // the projection numbers its envelopes; the daemon's cursor decides
    let (thread, turn) = claimed_turn().await;
    let state = app::checklist::open(ThreadId(thread.id), TurnId(turn.id), "writer")
        .await
        .unwrap();
    let mut checklist = tracker(&thread, &turn, state);
    let attach = checklist.take_updates().remove(0);
    assert_eq!(
        app::checklist::apply(
            &turn,
            ChecklistUpdate {
                sequence: 9,
                ..attach
            }
        )
        .await
        .unwrap()
        .status,
        AckStatus::Applied
    );
    assert_eq!(
        app::checklist::load(ThreadId(thread.id))
            .await
            .unwrap()
            .cursor
            .unwrap()
            .sequence,
        1
    );
    // the projection accepts a 300 KiB title; the daemon refuses the 256 KiB update with `capacity`
    checklist.accept(&plan(
        "native-2",
        &[("a", &"x".repeat(300 * 1024), "pending")],
    ));
    let oversized = checklist.take_updates().remove(0);
    assert_eq!(
        app::checklist::apply(&turn, oversized)
            .await
            .unwrap()
            .status,
        AckStatus::Capacity
    );
    // the projection is now one envelope ahead of the daemon's cursor
    checklist.accept(&plan("native-2", &[("a", "Task a", "pending")]));
    let next = checklist.take_updates().remove(0);
    assert_eq!(next.sequence, 3);
    assert_eq!(
        app::checklist::apply(&turn, next).await.unwrap().status,
        AckStatus::Capacity,
        "suppressed by the capacity rule, not refused as a gap"
    );
    assert_eq!(
        app::checklist::load(ThreadId(thread.id))
            .await
            .unwrap()
            .cursor
            .unwrap()
            .sequence,
        1
    );
}

#[laravel::test]
async fn a_refused_update_stops_the_writer_until_the_next_open(_app: Application) {
    let (thread, mut turn) = claimed_turn().await;
    let state = app::checklist::open(ThreadId(thread.id), TurnId(turn.id), "writer")
        .await
        .unwrap();
    let mut checklist = tracker(&thread, &turn, state);
    for update in checklist.take_updates() {
        assert_eq!(
            app::checklist::apply(&turn, update).await.unwrap().status,
            AckStatus::Applied
        );
    }
    update!(turn {
        interrupt_requested: true
    })
    .await
    .unwrap();
    checklist.accept(&plan("native-2", &[("a", "Task a", "pending")]));
    let first = checklist.take_updates().remove(0);
    assert_eq!(
        app::checklist::apply(&turn, first).await.unwrap().status,
        AckStatus::Stale,
        "the origin turn was interrupted"
    );
    update!(turn {
        interrupt_requested: false
    })
    .await
    .unwrap();
    checklist.accept(&plan(
        "native-2",
        &[("a", "Task a", "pending"), ("b", "Task b", "pending")],
    ));
    let second = checklist.take_updates().remove(0);
    assert_eq!(
        app::checklist::apply(&turn, second).await.unwrap().status,
        AckStatus::Stale,
        "a stopped writer publishes nothing more"
    );
    assert!(
        app::checklist::load(ThreadId(thread.id))
            .await
            .unwrap()
            .tasks
            .is_empty()
    );
}

#[laravel::test]
async fn open_errors(_app: Application) {
    let (thread, turn) = claimed_turn().await;
    app::checklist::open(ThreadId(thread.id), TurnId(turn.id), "w1")
        .await
        .unwrap();
    assert_eq!(
        app::checklist::open(ThreadId(thread.id), TurnId(turn.id), "w2")
            .await
            .unwrap_err()
            .to_string(),
        "This turn already opened a Checklist writer."
    );
}

#[laravel::test]
async fn finish_root_is_fenced_by_writer_and_recover_clears_the_cursor(_app: Application) {
    let (thread, turn) = claimed_turn().await;
    let state = app::checklist::open(ThreadId(thread.id), TurnId(turn.id), "writer")
        .await
        .unwrap();
    for update in tracker(&thread, &turn, state).take_updates() {
        app::checklist::write(&update).await.unwrap();
    }
    assert!(
        !app::checklist::finish_root(&turn, RootOutcome::Completed, Some("other"))
            .await
            .unwrap()
    );
    assert!(
        app::checklist::finish_root(&turn, RootOutcome::Completed, Some("writer"))
            .await
            .unwrap()
    );
    assert_eq!(
        app::checklist::load(ThreadId(thread.id))
            .await
            .unwrap()
            .runs[0]
            .execution_state,
        ExecutionState::Completed
    );
    assert!(app::checklist::recover_writer(None).await.unwrap());
    assert!(
        app::checklist::load(ThreadId(thread.id))
            .await
            .unwrap()
            .cursor
            .is_none()
    );
    assert!(!app::checklist::recover_writer(None).await.unwrap());
}

#[laravel::test]
async fn interrupt_closes_every_run_of_the_turn(_app: Application) {
    let (thread, turn) = claimed_turn().await;
    let state = app::checklist::open(ThreadId(thread.id), TurnId(turn.id), "writer")
        .await
        .unwrap();
    for update in tracker(&thread, &turn, state).take_updates() {
        app::checklist::write(&update).await.unwrap();
    }
    app::checklist::interrupt_roots(&turn).await.unwrap();
    assert!(
        app::checklist::load(ThreadId(thread.id))
            .await
            .unwrap()
            .runs
            .iter()
            .all(|run| run.execution_state == ExecutionState::Interrupted)
    );
}

#[laravel::test]
async fn codex_sample_replay_persists_the_projected_state(_app: Application) {
    let (thread, turn) = claimed_turn().await;
    let state = app::checklist::open(ThreadId(thread.id), TurnId(turn.id), "writer")
        .await
        .unwrap();
    let mut checklist = tracker(&thread, &turn, state);
    for update in checklist.take_updates() {
        assert_eq!(
            app::checklist::write(&update).await.unwrap().status,
            AckStatus::Applied
        );
    }
    for notification in &codex_lines()[0..4] {
        checklist.accept(notification);
        for update in checklist.take_updates() {
            assert_eq!(
                app::checklist::write(&update).await.unwrap().status,
                AckStatus::Applied
            );
        }
    }
    let saved = app::checklist::load(ThreadId(thread.id)).await.unwrap();
    assert_eq!(
        saved
            .tasks
            .iter()
            .map(|task| (task.id.as_str(), task.position, task.status))
            .collect::<Vec<_>>(),
        [
            ("b", 0, ChecklistTaskStatus::Pending),
            ("a", 1, ChecklistTaskStatus::Completed)
        ]
    );
}

#[laravel::test]
async fn a_turn_failed_by_its_job_closes_its_writer_and_forgets_its_process(_app: Application) {
    let (thread, mut turn) = claimed_turn().await;
    let state = app::checklist::open(ThreadId(thread.id), TurnId(turn.id), "writer")
        .await
        .unwrap();
    for update in tracker(&thread, &turn, state).take_updates() {
        app::checklist::write(&update).await.unwrap();
    }
    update!(turn {
        process_identity: Some(laravel::db::Json(providers::ProcessIdentity {
            pgid: 4242,
            started: "start".into(),
        }))
    })
    .await
    .unwrap();

    app::turns::fail(TurnId(turn.id), "Failed to run turn.")
        .await
        .unwrap();

    let saved = app::checklist::load(ThreadId(thread.id)).await.unwrap();
    assert!(saved.cursor.is_none(), "the writer is closed");
    assert!(
        saved
            .runs
            .iter()
            .all(|run| run.execution_state == ExecutionState::Failed),
        "the turn's runs end failed: {:?}",
        saved.runs
    );
    let turn = Turn::find(turn.id).await.unwrap().unwrap();
    assert_eq!(turn.status, TurnStatus::Failed);
    assert!(turn.process_identity.is_none());
}

#[laravel::test]
async fn checklist_change_rows_match_their_samples(_app: Application) {
    let (thread, turn) = claimed_turn().await;
    let state = app::checklist::open(ThreadId(thread.id), TurnId(turn.id), "writer")
        .await
        .unwrap();
    let mut checklist = tracker(&thread, &turn, state);
    for notification in &codex_lines() {
        checklist.accept(notification);
    }
    for update in checklist.take_updates() {
        app::checklist::write(&update).await.unwrap();
    }

    for (entity, file) in [
        ("checklist", "change-checklist.json"),
        ("checklist_task", "change-checklist-task.json"),
        ("checklist_agent_run", "change-checklist-agent-run.json"),
    ] {
        let change = app::models::ChangeRow::query()
            .filter(app::models::ChangeRow::entity.eq(entity))
            .latest(app::models::ChangeRow::sequence)
            .first()
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("no {entity} change row"))
            .to_protocol()
            .expect("decodes as protocol::Change");
        assert_eq!(change.op, protocol::ChangeOp::Upsert, "{file}");
        support::assert_same_shape(
            &serde_json::to_value(&change).unwrap(),
            &support::sample(file),
            file,
        );
    }
}
