use claude_agent_sdk::message::{Message, parse_line};
use protocol::checklist::*;
use providers::checklist::ChecklistTurn;
use providers::checklist::claude::ClaudeChecklist;
use providers::checklist::projection::Projection;
use providers::checklist::state::{ReduceContext, close_runs, reduce};

const WRITER: &str = "writer";
const THREAD: &str = "thread";
const TITLE: &str = "Checklist";

struct Line {
    raw: String,
    message: Option<Message>,
}

fn claude_lines() -> Vec<Line> {
    let path = format!(
        "{}/../claude_agent_sdk/testdata/contracts/checklist.jsonl",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|raw| Line {
            raw: raw.to_owned(),
            message: parse_line(raw)
                .unwrap()
                .and_then(|frame| frame.as_message().cloned()),
        })
        .collect()
}

fn empty_state() -> ChecklistState {
    let path = format!(
        "{}/../protocol/testdata/contracts/checklist/checklist-state.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let samples: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut state: ChecklistState = serde_json::from_value(samples["empty"].clone()).unwrap();
    state.cursor = Some(ChecklistCursor {
        writer_id: WRITER.into(),
        sequence: 0,
        last_envelope_digest: None,
        acknowledged_revision: 0,
    });
    state
}

/// A Claude tracker plus the saved state every emitted update is applied to, the way the daemon
/// would store it.
struct Harness {
    saved: ChecklistState,
    tracker: ClaudeChecklist,
    open_root: String,
}

impl Harness {
    fn claude() -> Self {
        let saved = empty_state();
        let tracker = Self::tracker(&saved);
        Self {
            saved,
            tracker,
            open_root: String::new(),
        }
    }

    fn tracker(saved: &ChecklistState) -> ClaudeChecklist {
        ClaudeChecklist::new(Projection::new(
            &ChecklistTurn {
                turn_id: String::new(),
                writer_id: WRITER.into(),
                thread_id: THREAD.into(),
                thread_title: TITLE.into(),
                thread_instructions: String::new(),
                state: saved.clone(),
            },
            protocol::Provider::Claude,
        ))
    }

    fn open(&mut self, turn_id: &str) {
        self.tracker = Self::tracker(&self.saved);
        self.open_root = turn_id.into();
        self.tracker.begin_root(turn_id);
    }

    fn drain(&mut self) {
        for update in self.tracker.take_updates() {
            let cx = ReduceContext {
                claimed_root_run_id: Some(self.open_root.clone()),
                now: 1,
                thread_id: THREAD.into(),
                thread_title: TITLE.into(),
            };
            let mut next = reduce(&self.saved, &update.source_run_id, &update.change, &cx)
                .unwrap_or_else(|| panic!("the daemon would refuse {:?}", update.change));
            next.cursor.as_mut().unwrap().sequence = update.sequence;
            self.saved = next;
        }
    }

    fn accept(&mut self, line: &Line) {
        if let Some(message) = &line.message {
            self.tracker.accept(message);
        }
        self.drain();
    }

    fn finish_root(&mut self) {
        self.tracker.end_root(&self.open_root);
        let root = self.open_root.clone();
        self.saved = close_runs(&self.saved, &[root], |_| ExecutionState::Completed, 2);
    }

    fn saved(&self) -> &ChecklistState {
        &self.saved
    }

    fn task(&self, id: &str) -> &ChecklistTaskRecord {
        self.saved
            .tasks
            .iter()
            .find(|task| task.id == id)
            .unwrap_or_else(|| panic!("no task {id}"))
    }
}

#[test]
fn projects_a_root_task_only_after_its_structured_result() {
    let lines = claude_lines();
    let mut h = Harness::claude();
    h.open("root-run");
    let creation = lines
        .iter()
        .position(|line| line.raw.contains("toolu_01MQ4Kjd15xLRUg8tggdyW2E"))
        .unwrap();
    for line in &lines[..=creation] {
        h.accept(line);
    }
    assert!(h.saved().tasks.is_empty());
    h.accept(&lines[creation + 1]);
    assert_eq!(h.task("a").title, "Task a");
    assert_eq!(
        h.saved()
            .bindings
            .iter()
            .map(|binding| (
                binding.task_id.as_str(),
                binding.native_task_id.as_str(),
                binding.native_status
            ))
            .collect::<Vec<_>>(),
        [("a", "1", NativeStatus::Pending)]
    );
}

#[test]
fn keeps_projecting_root_tasks_while_the_parent_waits() {
    let lines = claude_lines();
    let mut h = Harness::claude();
    h.open("root-run");
    for line in &lines[0..5] {
        h.accept(line);
    }
    h.accept(&lines[15]);
    h.accept(&lines[7]);
    h.accept(&lines[9]);
    assert_eq!(h.task("a").status, ChecklistTaskStatus::InProgress);
}

#[test]
fn replays_native_child_creation_and_worker_resume() {
    let lines = claude_lines();
    let mut h = Harness::claude();
    h.open("root-run");
    for line in &lines[0..16] {
        h.accept(line);
    }
    h.finish_root();
    h.open("delegate");
    for line in &lines[16..33] {
        h.accept(line);
    }
    let workers: Vec<_> = h
        .saved()
        .runs
        .iter()
        .filter(|run| run.parent_agent_id.is_some())
        .cloned()
        .collect();
    assert_eq!(
        workers
            .iter()
            .map(|worker| (worker.assigned_task_id.as_deref(), worker.execution_state))
            .collect::<Vec<_>>(),
        [(Some("b"), ExecutionState::Completed)]
    );
    assert_eq!(
        (
            h.task("b").status,
            h.task("b").status_explanation.as_deref()
        ),
        (ChecklistTaskStatus::Blocked, Some("Awaiting input"))
    );
    assert_eq!(
        (
            h.task("c").title.as_str(),
            h.task("c").parent_task_id.as_deref(),
            h.task("c").status
        ),
        ("Task c", Some("b"), ChecklistTaskStatus::Completed)
    );
    h.finish_root();
    h.open("resume");
    for line in &lines[38..45] {
        h.accept(line);
    }
    assert_eq!(
        (h.task("c").title.as_str(), h.task("c").status),
        ("Task c renamed", ChecklistTaskStatus::InProgress)
    );
    for line in &lines[45..51] {
        h.accept(line);
    }
    assert_eq!(
        (
            h.task("c").status,
            h.task("c").status_explanation.as_deref()
        ),
        (ChecklistTaskStatus::Blocked, Some("Awaiting input"))
    );
    for line in &lines[51..55] {
        h.accept(line);
    }
    assert_eq!(
        (
            h.task("c").status,
            h.task("c").status_explanation.as_deref()
        ),
        (ChecklistTaskStatus::InProgress, None)
    );
    assert_eq!(
        (
            h.task("d").status,
            h.task("d").status_explanation.as_deref()
        ),
        (ChecklistTaskStatus::Cancelled, Some("Deleted in Claude"))
    );
    for line in &lines[55..59] {
        h.accept(line);
    }
    assert_eq!(
        h.saved()
            .runs
            .iter()
            .rfind(|run| run.parent_agent_id.is_some())
            .unwrap()
            .execution_state,
        ExecutionState::Completed
    );
    assert_eq!(h.task("b").status, ChecklistTaskStatus::Blocked);
}
