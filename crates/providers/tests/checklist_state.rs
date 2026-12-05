use protocol::checklist::*;
use providers::checklist::state::{ReduceContext, close_runs, reduce};

fn sample(name: &str) -> serde_json::Value {
    serde_json::from_str(
        &std::fs::read_to_string(format!(
            "{}/../protocol/testdata/contracts/checklist/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap(),
    )
    .unwrap()
}
fn active() -> ChecklistState {
    serde_json::from_value(sample("checklist-state.json")["active"].clone()).unwrap()
}
fn sample_update(key: &str) -> ChecklistUpdate {
    serde_json::from_value(sample("checklist-updates.json")[key].clone()).unwrap()
}
fn empty_with_cursor(writer: &str) -> ChecklistState {
    let mut s: ChecklistState =
        serde_json::from_value(sample("checklist-state.json")["empty"].clone()).unwrap();
    s.cursor = Some(ChecklistCursor {
        writer_id: writer.into(),
        sequence: 0,
        last_envelope_digest: None,
        acknowledged_revision: 0,
    });
    s
}
fn task(id: &str, run: &ChecklistAgentRunRecord, position: u64) -> ChecklistTaskRecord {
    ChecklistTaskRecord {
        id: id.into(),
        checklist_id: run.checklist_id.clone(),
        parent_task_id: None,
        owner_agent_id: run.agent_id.clone(),
        title: format!("Task {id}"),
        position,
        status_explanation: None,
        status: ChecklistTaskStatus::Pending,
        blocked_on: None,
    }
}
fn codex_op(state: &ChecklistState, run: &ChecklistAgentRunRecord) -> NativeTaskOperation {
    match state
        .identity
        .attempts
        .iter()
        .find(|a| a.run_id == run.id)
        .and_then(|a| a.key.clone())
    {
        Some(NativeAttemptKey::Codex {
            thread_id,
            native_turn_id,
            ..
        }) => NativeTaskOperation::Codex {
            thread_id,
            native_turn_id,
        },
        other => panic!("the active sample's root attempt is a Codex attempt, got {other:?}"),
    }
}
fn cx(root: Option<&str>) -> ReduceContext {
    ReduceContext {
        claimed_root_run_id: root.map(Into::into),
        now: 1,
        thread_id: "thread".into(),
        thread_title: "Checklist".into(),
    }
}

#[test]
fn first_task_write_creates_the_checklist() {
    // CS:318-376: no checklist yet → create {id: source.checklistId, threadId, title, revision 1}
    let mut state = active();
    state.checklist = None;
    state.tasks.clear();
    state.revision = 0;
    let root = state.runs[0].clone();
    let change = ChecklistChange::Tasks {
        tasks: vec![task("a", &root, 0)],
        bindings: vec![],
        native_operation: codex_op(&state, &root),
    };
    let next = reduce(&state, &root.id, &change, &cx(None)).unwrap();
    assert_eq!(
        next.checklist
            .as_ref()
            .map(|c| (c.id.as_str(), c.title.as_str(), c.revision)),
        Some((root.checklist_id.as_str(), "Checklist", 1))
    );
}

#[test]
fn unknown_source_run_is_rejected() {
    assert!(
        reduce(
            &active(),
            "nobody",
            &ChecklistChange::Execution {
                run_id: "x".into(),
                execution_state: ExecutionState::Completed
            },
            &cx(None)
        )
        .is_none()
    );
}

#[test]
fn attach_root_requires_the_claimed_run() {
    let s = sample_update("attachRoot");
    assert!(
        reduce(
            &empty_with_cursor(&s.writer_id),
            &s.source_run_id,
            &s.change,
            &cx(Some("other"))
        )
        .is_none()
    );
    assert!(
        reduce(
            &empty_with_cursor(&s.writer_id),
            &s.source_run_id,
            &s.change,
            &cx(Some(&s.source_run_id))
        )
        .is_some()
    );
}

#[test]
fn reparenting_a_task_into_a_cycle_is_rejected() {
    // CS:433-486: the sample has b under a; putting a under b makes a cycle
    let state = active();
    let root = state.runs[0].clone();
    let mut a = state.tasks.iter().find(|t| t.id == "a").unwrap().clone();
    a.parent_task_id = Some("b".into());
    let change = ChecklistChange::Tasks {
        tasks: vec![a],
        bindings: vec![],
        native_operation: codex_op(&state, &root),
    };
    assert!(reduce(&state, &root.id, &change, &cx(None)).is_none());
}

#[test]
fn a_closed_run_can_no_longer_write() {
    // CS:567-573 (writable = open) and CS:575-620 (closing)
    let state = active();
    let root = state.runs[0].clone();
    let closed = close_runs(
        &state,
        std::slice::from_ref(&root.id),
        |_| ExecutionState::Completed,
        2,
    );
    assert_eq!(closed.runs[0].execution_state, ExecutionState::Completed);
    let change = ChecklistChange::Tasks {
        tasks: vec![task("z", &root, 5)],
        bindings: vec![],
        native_operation: codex_op(&closed, &root),
    };
    assert!(reduce(&closed, &root.id, &change, &cx(None)).is_none());
}

#[test]
fn an_identical_batch_does_not_bump_the_revision() {
    // CS:400-403 (unchanged records keep tasksChanged false), CS:420 (returns state), CS:367-369 (no updateVisibleState)
    let state = active();
    let root = state.runs[0].clone();
    let mut a = state.tasks.iter().find(|t| t.id == "a").unwrap().clone();
    a.title = "Renamed".into();
    let change = ChecklistChange::Tasks {
        tasks: vec![a],
        bindings: vec![],
        native_operation: codex_op(&state, &root),
    };
    let once = reduce(&state, &root.id, &change, &cx(None)).unwrap();
    assert_eq!(once.revision, state.revision + 1);
    let twice = reduce(&once, &root.id, &change, &cx(None)).unwrap();
    assert_eq!(twice, once);
}
