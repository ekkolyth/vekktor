use codex_app_server::generated::servernotification::ServerNotification;
use protocol::checklist::*;
use providers::checklist::ChecklistTurn;
use providers::checklist::codex::CodexChecklist;
use providers::checklist::projection::Projection;
use providers::checklist::state::{ReduceContext, close_runs, is_open_run, reduce};

const WRITER: &str = "writer";
const THREAD: &str = "thread";
const TITLE: &str = "Checklist";
const SESSION: &str = "native-1";

fn sample(name: &str) -> serde_json::Value {
    let path = format!(
        "{}/../protocol/testdata/contracts/checklist/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn codex_lines() -> Vec<ServerNotification> {
    let path = format!(
        "{}/../codex_app_server/testdata/contracts/checklist.jsonl",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter(|line| line.contains("\"method\"") && !line.contains("\"explanation\":123"))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn notification(method: &str, params: serde_json::Value) -> ServerNotification {
    serde_json::from_value(serde_json::json!({"method": method, "params": params})).unwrap()
}

/// A Codex tracker plus the saved state every emitted update is applied to, the way the daemon
/// would store it.
struct Harness {
    saved: ChecklistState,
    tracker: CodexChecklist,
    open_root: String,
}

fn step(id: &str, title: &str, status: &str) -> (String, String) {
    (format!("{title} [[vktr:task={id}]]"), status.to_owned())
}

impl Harness {
    fn codex() -> Self {
        let mut saved: ChecklistState =
            serde_json::from_value(sample("checklist-state.json")["empty"].clone()).unwrap();
        saved.cursor = Some(ChecklistCursor {
            writer_id: WRITER.into(),
            sequence: 0,
            last_envelope_digest: None,
            acknowledged_revision: 0,
        });
        let tracker = Self::tracker(&saved);
        Self {
            saved,
            tracker,
            open_root: String::new(),
        }
    }

    fn tracker(saved: &ChecklistState) -> CodexChecklist {
        CodexChecklist::new(Projection::new(
            &ChecklistTurn {
                turn_id: String::new(),
                writer_id: WRITER.into(),
                thread_id: THREAD.into(),
                thread_title: TITLE.into(),
                thread_instructions: String::new(),
                state: saved.clone(),
            },
            protocol::Provider::Codex,
        ))
    }

    fn open(&mut self, turn_id: &str, native_turn_id: &str) {
        self.tracker = Self::tracker(&self.saved);
        self.open_root = turn_id.into();
        self.tracker.begin_root(turn_id);
        self.tracker.attach_root(turn_id, SESSION, native_turn_id);
        self.drain();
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

    fn accept(&mut self, frame: &ServerNotification) {
        self.tracker.accept(frame);
        self.drain();
    }

    fn finish_root(&mut self) {
        self.tracker.end_root(&self.open_root);
        let open: Vec<String> = self
            .saved
            .runs
            .iter()
            .filter(|run| is_open_run(run))
            .map(|run| run.id.clone())
            .collect();
        self.saved = close_runs(&self.saved, &open, |_| ExecutionState::Completed, 1);
    }

    fn plan(&mut self, turn: &str, steps: &[(String, String)]) {
        self.plan_from(SESSION, turn, steps, None);
    }

    fn plan_from(
        &mut self,
        thread: &str,
        turn: &str,
        steps: &[(String, String)],
        explanation: Option<&str>,
    ) {
        let plan: Vec<_> = steps
            .iter()
            .map(|(step, status)| serde_json::json!({"step": step, "status": status}))
            .collect();
        let frame = notification(
            "turn/plan/updated",
            serde_json::json!({"threadId": thread, "turnId": turn, "explanation": explanation, "plan": plan}),
        );
        self.accept(&frame);
    }

    fn turn_completed(&mut self, thread: &str, turn: &str) {
        let frame = notification(
            "turn/completed",
            serde_json::json!({"threadId": thread, "turn": {"id": turn, "status": "completed", "error": null, "items": []}}),
        );
        self.accept(&frame);
    }

    fn follow_root(&mut self, run: &str, native_turn_id: &str) {
        self.tracker.follow_root(run, native_turn_id);
    }

    fn end_root(&mut self, run: &str) {
        self.tracker.end_root(run);
    }

    fn task(&self, id: &str) -> &ChecklistTaskRecord {
        self.saved
            .tasks
            .iter()
            .find(|task| task.id == id)
            .unwrap_or_else(|| panic!("no task {id}"))
    }

    fn tasks(&self) -> Vec<(&str, u64, ChecklistTaskStatus, &str)> {
        self.saved
            .tasks
            .iter()
            .map(|task| {
                (
                    task.id.as_str(),
                    task.position,
                    task.status,
                    task.title.as_str(),
                )
            })
            .collect()
    }

    fn tasks_brief(&self) -> Vec<(&str, ChecklistTaskStatus, Option<&str>)> {
        self.saved
            .tasks
            .iter()
            .map(|task| {
                (
                    task.id.as_str(),
                    task.status,
                    task.status_explanation.as_deref(),
                )
            })
            .collect()
    }

    fn workers(&self) -> Vec<&ChecklistAgentRunRecord> {
        self.saved
            .runs
            .iter()
            .filter(|run| run.parent_agent_id.is_some())
            .collect()
    }
}

#[test]
fn replays_sequential_root_updates_and_keeps_stable_ids_across_resume_and_compaction() {
    let lines = codex_lines();
    let mut h = Harness::codex();
    h.open("root-run", "native-2");
    for line in &lines[0..4] {
        h.accept(line);
    }
    assert_eq!(
        h.tasks(),
        [
            ("b", 0, ChecklistTaskStatus::Pending, "Task b"),
            ("a", 1, ChecklistTaskStatus::Completed, "Renamed task a")
        ]
    );
    h.finish_root();
    h.open("resume-run", "native-4");
    for line in &lines[4..19] {
        h.accept(line);
    }
    assert!(h.saved.runs.iter().any(|run| run.parent_agent_id.is_some()
        && run.assigned_task_id.is_none()
        && run.execution_state == ExecutionState::Completed));
    let b = h.task("b");
    assert_eq!(
        (b.status, b.status_explanation.as_deref()),
        (ChecklistTaskStatus::Blocked, Some("Awaiting input"))
    );
    assert!(h.saved.tasks.iter().all(|task| task.id != "c"));
    h.finish_root();
    h.open("after-compaction", "native-14");
    h.accept(&lines[0]);
    for line in &lines[19..] {
        h.accept(line);
    }
    assert_eq!(
        h.tasks_brief(),
        [
            ("b", ChecklistTaskStatus::Completed, None),
            ("a", ChecklistTaskStatus::Completed, None)
        ]
    );
    assert_eq!(h.task("a").title, "Task a renamed");
    assert_eq!(h.workers().len(), 1);
    assert_eq!(
        h.saved
            .identity
            .agents
            .iter()
            .filter(|agent| agent.kind == AgentKind::Root)
            .count(),
        1
    );
}

#[test]
fn keeps_the_root_open_for_the_follow_up_turn() {
    let mut h = Harness::codex();
    h.open("root-run", "native-2");
    h.plan("native-2", &[step("a", "a", "pending")]);
    h.turn_completed(SESSION, "native-2");
    h.plan("stranger", &[step("a", "unrelated turn", "pending")]);
    h.follow_root("root-run", "follow-up");
    h.plan("follow-up", &[step("a", "a", "completed")]);
    assert_eq!(
        h.tasks_brief(),
        [("a", ChecklistTaskStatus::Completed, None)]
    );
    h.turn_completed(SESSION, "follow-up");
    h.end_root("root-run");
    h.plan(
        "follow-up",
        &[step("a", "after the runner turn ended", "pending")],
    );
    assert_eq!(
        (h.task("a").title.as_str(), h.task("a").status),
        ("a", ChecklistTaskStatus::Completed)
    );
}

fn spawn(h: &mut Harness, turn: &str, thread: &str, id: &str, path: &str) {
    let frame = notification(
        "item/completed",
        serde_json::json!({"threadId": SESSION, "turnId": turn, "completedAtMs": 1, "item": {"type": "subAgentActivity", "id": id, "kind": "started", "agentThreadId": thread, "agentPath": path, "model": "gpt-6.2-sol", "reasoningEffort": "low"}}),
    );
    h.accept(&frame);
}

fn grant(task: &str, path: &str) -> String {
    format!(
        "[[vktr:assign={task};agent={}]]",
        path.replace('/', "%2F").replace(' ', "%20")
    )
}

#[test]
fn a_worker_snapshot_is_imported_by_its_assignment_and_not_written_twice() {
    let mut h = Harness::codex();
    h.open("root-run", "native-4");
    h.plan("native-4", &[step("b", "b", "pending")]);
    spawn(
        &mut h,
        "native-4",
        "native-6",
        "native-5",
        "/root/checklist_worker",
    );
    let child = (
        "Child task [[vktr:task=c;parent=b]]".to_owned(),
        "pending".to_owned(),
    );
    h.plan_from("native-6", "native-8", std::slice::from_ref(&child), None);
    assert!(
        h.saved.tasks.iter().all(|task| task.id != "c"),
        "a staged snapshot is not saved"
    );
    h.plan_from(
        SESSION,
        "native-4",
        &[step("b", "b", "pending")],
        Some(&grant("b", "/root/checklist_worker")),
    );
    assert_eq!(h.task("c").parent_task_id.as_deref(), Some("b"));
    let revision = h.saved.revision;
    h.plan_from("native-6", "native-8", std::slice::from_ref(&child), None);
    assert_eq!(
        h.saved.revision, revision,
        "the same snapshot is deduplicated"
    );
    h.plan_from(
        "native-6",
        "native-8",
        &[(
            "Child task [[vktr:task=c;parent=b]]".into(),
            "completed".into(),
        )],
        None,
    );
    assert_eq!(h.task("c").status, ChecklistTaskStatus::Completed);
}

#[test]
fn staged_tasks_with_the_wrong_ancestry_are_not_imported() {
    let mut h = Harness::codex();
    h.open("root-run", "native-4");
    h.plan("native-4", &[step("unrelated", "unrelated", "pending")]);
    spawn(
        &mut h,
        "native-4",
        "native-6",
        "launch",
        "/root/checklist_worker",
    );
    let leaf = (
        "leaf [[vktr:task=leaf;parent=unrelated]]".to_owned(),
        "pending".to_owned(),
    );
    h.plan_from("native-6", "native-8", &[leaf], None);
    h.plan_from(
        SESSION,
        "native-4",
        &[step("parent", "parent", "pending")],
        Some(&grant("parent", "/root/checklist_worker")),
    );
    let ids: Vec<&str> = h.saved.tasks.iter().map(|task| task.id.as_str()).collect();
    assert_eq!(ids, ["parent", "unrelated"]);
    assert!(
        h.workers()
            .iter()
            .all(|worker| worker.assigned_task_id.is_none())
    );
}

#[test]
fn malformed_markers_are_ignored() {
    let mut h = Harness::codex();
    h.open("root-run", "native-2");
    h.plan(
        "native-2",
        &[(
            "Task [[vktr:task=a;status=blocked]]".into(),
            "pending".into(),
        )],
    );
    h.plan(
        "native-2",
        &[("Task [[vktr:task=a]] trailing".into(), "pending".into())],
    );
    assert!(h.saved.tasks.is_empty());
    h.plan(
        "native-2",
        &[(
            "Choose [[vktr:task=a;status=blocked;reason=Awaiting%20input;blockedOn=user_input]]"
                .into(),
            "pending".into(),
        )],
    );
    assert_eq!(h.task("a").blocked_on, Some(BlockedOn::UserInput));
    assert_eq!(
        h.task("a").status_explanation.as_deref(),
        Some("Awaiting input")
    );
}
