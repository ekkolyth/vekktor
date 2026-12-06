use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::collapsible::Collapsible;
use gpui_kit::component::label::Label;
use gpui_kit::component::list::ListItem;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::tree::{Tree, TreeEvent, TreeItem, TreeState};
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Subscription, Window, div, prelude::FluentBuilder as _, px, rems,
};
use protocol::{ChecklistAgentRun, ChecklistTask, ChecklistTaskStatus, ExecutionState, ThreadId};
use runner_client::{ConnectionState, Runner, StoreEvent};

use crate::models::PROVIDER_NAMES;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Summary {
    Pending,
    Running,
    Waiting,
    Completed,
    Interrupted,
    Failed,
    Unavailable,
}

impl Summary {
    fn label(self) -> &'static str {
        match self {
            Summary::Pending => "Pending",
            Summary::Running => "Running",
            Summary::Waiting => "Waiting for your reply",
            Summary::Completed => "Completed",
            Summary::Interrupted => "Interrupted",
            Summary::Failed => "Failed",
            Summary::Unavailable => "Unavailable",
        }
    }

    fn tag(self) -> Tag {
        match self {
            Summary::Completed => Tag::success(),
            Summary::Running => Tag::info(),
            Summary::Waiting => Tag::warning(),
            Summary::Failed | Summary::Interrupted => Tag::danger(),
            Summary::Pending | Summary::Unavailable => Tag::secondary(),
        }
    }

    fn of_run(state: ExecutionState) -> Summary {
        match state {
            ExecutionState::Pending => Summary::Pending,
            ExecutionState::Running => Summary::Running,
            ExecutionState::Waiting => Summary::Waiting,
            ExecutionState::Completed => Summary::Completed,
            ExecutionState::Interrupted => Summary::Interrupted,
            ExecutionState::Failed => Summary::Failed,
        }
    }
}

fn is_open(run: &ChecklistAgentRun) -> bool {
    matches!(
        run.execution_state,
        ExecutionState::Pending | ExecutionState::Running | ExecutionState::Waiting
    )
}

/// While any agent run is open, the open runs decide; after that the last root run (in
/// arrival order) does, unless a task still waits on the user.
pub fn summary(
    tasks: &[&ChecklistTask],
    runs: &[&ChecklistAgentRun],
    runner_online: bool,
) -> Option<Summary> {
    let waiting = tasks.iter().any(|task| task.blocked_on.is_some());
    let open: Vec<&&ChecklistAgentRun> = runs.iter().filter(|run| is_open(run)).collect();
    if !open.is_empty() {
        if !runner_online {
            return Some(Summary::Unavailable);
        }
        if waiting
            || open
                .iter()
                .any(|run| run.execution_state == ExecutionState::Waiting)
        {
            return Some(Summary::Waiting);
        }
        if open
            .iter()
            .any(|run| run.execution_state == ExecutionState::Running)
        {
            return Some(Summary::Running);
        }
        return Some(Summary::Pending);
    }
    let last = runs
        .iter()
        .rev()
        .find(|run| run.parent_agent_id.is_none())
        .or(runs.last());
    match last.map(|run| run.execution_state) {
        Some(state @ (ExecutionState::Failed | ExecutionState::Interrupted)) => {
            Some(Summary::of_run(state))
        }
        _ if waiting => Some(Summary::Waiting),
        state => state.map(Summary::of_run),
    }
}

fn task_status(status: ChecklistTaskStatus) -> (&'static str, Tag) {
    match status {
        ChecklistTaskStatus::Pending => ("Pending", Tag::secondary()),
        ChecklistTaskStatus::InProgress => ("In progress", Tag::info()),
        ChecklistTaskStatus::Blocked => ("Blocked", Tag::warning()),
        ChecklistTaskStatus::Completed => ("Completed", Tag::success()),
        ChecklistTaskStatus::Cancelled => ("Cancelled", Tag::secondary()),
    }
}

/// Tags paint their text as plain strings, which UI tests can't read, so the text is also
/// recorded for them; outside tests `test_text` changes nothing.
fn status_tag(label: &'static str, tag: Tag) -> AnyElement {
    tag.small().child(label).test_text(label).into_any_element()
}

/// Rows the tree shows now, which drops as the user collapses a task.
fn visible_rows(tree: &TreeState) -> usize {
    (0..).take_while(|ix| tree.entry(*ix).is_some()).count()
}

/// Rows the tree shows before it scrolls.
const MAX_TREE_ROWS: usize = 8;

/// The agent's checklist for a thread, above the composer.
pub struct ChecklistPanel {
    runner: Entity<Runner>,
    thread_id: ThreadId,
    open: bool,
    tree: Entity<TreeState>,
    /// Tasks the user collapsed; a rebuild on every streamed change would reopen them.
    collapsed: HashSet<SharedString>,
    /// Task id → status, for the tree's rows.
    statuses: Rc<HashMap<SharedString, ChecklistTaskStatus>>,
    _subscriptions: Vec<Subscription>,
}

impl ChecklistPanel {
    pub fn new(
        runner: Entity<Runner>,
        thread_id: ThreadId,
        cx: &mut Context<ChecklistPanel>,
    ) -> ChecklistPanel {
        let store = runner.read(cx).store();
        let tree = cx.new(|cx| TreeState::new(cx));
        let subscriptions = vec![
            cx.subscribe(&store, |this, _, event: &StoreEvent, cx| match event {
                StoreEvent::ThreadUpdated(thread) if *thread == this.thread_id => this.rebuild(cx),
                // the summary reads the connection
                StoreEvent::ConnectionChanged => cx.notify(),
                _ => {}
            }),
            cx.subscribe(&tree, |this, _, event: &TreeEvent, _| match event {
                TreeEvent::Collapsed(id) => {
                    this.collapsed.insert(id.clone());
                }
                TreeEvent::Expanded(id) => {
                    this.collapsed.remove(id);
                }
            }),
        ];
        let mut panel = ChecklistPanel {
            runner,
            thread_id,
            open: false,
            tree,
            collapsed: HashSet::new(),
            statuses: Rc::default(),
            _subscriptions: subscriptions,
        };
        panel.rebuild(cx);
        panel
    }

    /// Root tasks in `position` order (the store's order), each with its children below it.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let store = self.runner.read(cx).store();
        let tasks: Vec<ChecklistTask> = store
            .read(cx)
            .checklist_for(self.thread_id)
            .map(|(_, tasks, _)| tasks.into_iter().cloned().collect())
            .unwrap_or_default();
        fn item(
            task: &ChecklistTask,
            tasks: &[ChecklistTask],
            collapsed: &HashSet<SharedString>,
        ) -> TreeItem {
            TreeItem::new(task.id.clone(), task.title.clone())
                .expanded(!collapsed.contains(task.id.as_str()))
                .children(
                    tasks
                        .iter()
                        .filter(|child| child.parent_task_id.as_ref() == Some(&task.id))
                        .map(|child| item(child, tasks, collapsed)),
                )
        }
        let roots: Vec<TreeItem> = tasks
            .iter()
            .filter(|task| task.parent_task_id.is_none())
            .map(|task| item(task, &tasks, &self.collapsed))
            .collect();
        self.statuses = Rc::new(
            tasks
                .iter()
                .map(|task| (SharedString::from(task.id.clone()), task.status))
                .collect(),
        );
        self.tree.update(cx, |tree, cx| tree.set_items(roots, cx));
        cx.notify();
    }

    fn render_tree(&self, rows: usize, window: &Window) -> AnyElement {
        let statuses = self.statuses.clone();
        // a ListItem is one line plus its vertical padding
        let row_height = window.line_height() + px(8.);
        div()
            .h(row_height * rows.min(MAX_TREE_ROWS) as f32)
            .child(Tree::new(&self.tree, move |ix, entry, _, _, _| {
                let item = entry.item();
                let status = statuses
                    .get(&item.id)
                    .copied()
                    .map(task_status)
                    .map(|(label, tag)| status_tag(label, tag));
                ListItem::new(ix).child(
                    h_flex()
                        .gap_2()
                        .pl(rems(entry.depth() as f32))
                        .child(Label::new(item.label.clone()))
                        .children(status),
                )
            }))
            .into_any_element()
    }
}

impl Render for ChecklistPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let runner_online = self.runner.read(cx).state() == ConnectionState::Connected;
        let store = self.runner.read(cx).store();
        let store = store.read(cx);
        let Some((_, tasks, runs)) = store.checklist_for(self.thread_id) else {
            return div().into_any_element();
        };
        let roots: Vec<&&ChecklistTask> = tasks
            .iter()
            .filter(|task| task.parent_task_id.is_none())
            .collect();
        let completed = roots
            .iter()
            .filter(|task| task.status == ChecklistTaskStatus::Completed)
            .count();
        let cancelled = roots
            .iter()
            .filter(|task| task.status == ChecklistTaskStatus::Cancelled)
            .count();
        let summary = summary(&tasks, &runs, runner_online);
        let workers: Vec<AnyElement> = runs
            .iter()
            .filter(|run| run.parent_agent_id.is_some())
            .map(|run| {
                let provider = PROVIDER_NAMES
                    .iter()
                    .find(|(provider, _)| *provider == run.provider)
                    .map_or("", |(_, name)| name);
                let state = if !runner_online && is_open(run) {
                    Summary::Unavailable
                } else {
                    Summary::of_run(run.execution_state)
                };
                let assignment = run
                    .assigned_task_id
                    .as_ref()
                    .and_then(|id| tasks.iter().find(|task| task.id == *id))
                    .map_or_else(
                        || "Unknown assignment".to_string(),
                        |task| task.title.clone(),
                    );
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(Label::new(format!("{provider} worker")))
                    .child(status_tag(state.label(), state.tag()))
                    .child(Label::new(assignment))
                    .into_any_element()
            })
            .collect();
        let content = if tasks.is_empty() {
            Label::new("No tasks reported").into_any_element()
        } else {
            v_flex()
                .gap_2()
                .child(self.render_tree(visible_rows(self.tree.read(cx)), window))
                .children(workers)
                .into_any_element()
        };
        let header = h_flex()
            .gap_2()
            .items_center()
            .child(
                Button::new("checklist-toggle")
                    .ghost()
                    .xsmall()
                    .label("Checklist")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open = !this.open;
                        cx.notify();
                    }))
                    .test_text("Checklist"),
            )
            .child(Label::new(format!("{completed} / {} done", roots.len())))
            .when(cancelled > 0, |header| {
                header.child(Label::new(format!("{cancelled} cancelled")))
            })
            .when_some(summary, |header, summary| {
                header.child(status_tag(summary.label(), summary.tag()))
            });
        Collapsible::new()
            .open(self.open)
            .child(header)
            .content(content)
            .into_any_element()
    }
}

#[cfg(test)]
mod summary_tests {
    use super::*;
    use runner_client::test_support::sample_value;
    use serde_json::{Value, json};

    fn task(id: &str, status: &str, blocked: bool) -> ChecklistTask {
        let mut v = sample_value("change-checklist-task.json")["row"]["row"].clone();
        v["id"] = json!(id);
        v["parent_task_id"] = Value::Null;
        v["status"] = json!(status);
        v["blocked_on"] = if blocked {
            json!("user_input")
        } else {
            Value::Null
        };
        serde_json::from_value(v).unwrap()
    }

    fn run(id: &str, parent_agent: Option<&str>, state: &str) -> ChecklistAgentRun {
        let mut v = sample_value("change-checklist-agent-run.json")["row"]["row"].clone();
        v["id"] = json!(id);
        v["parent_agent_id"] = json!(parent_agent);
        v["execution_state"] = json!(state);
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn summary_follows_ekkoos_rules() {
        use Summary::*;
        let pending = task("a", "pending", false);
        let blocked = task("b", "blocked", true);
        // open runs exist
        assert_eq!(
            summary(&[&pending], &[&run("r", None, "running")], false),
            Some(Unavailable)
        );
        assert_eq!(
            summary(&[&blocked], &[&run("r", None, "running")], true),
            Some(Waiting)
        );
        assert_eq!(
            summary(&[&pending], &[&run("r", None, "waiting")], true),
            Some(Waiting)
        );
        assert_eq!(
            summary(&[&pending], &[&run("r", None, "running")], true),
            Some(Running)
        );
        assert_eq!(
            summary(&[&pending], &[&run("r", None, "pending")], true),
            Some(Pending)
        );
        // no open runs
        let failed_root = run("r", None, "failed");
        let done_worker = run("w", Some("root-agent"), "completed");
        assert_eq!(
            summary(&[&blocked], &[&failed_root, &done_worker], true),
            Some(Failed),
            "the last root run decides"
        );
        assert_eq!(
            summary(&[&blocked], &[&run("r", None, "completed")], true),
            Some(Waiting)
        );
        assert_eq!(
            summary(&[&pending], &[&run("r", None, "completed")], true),
            Some(Completed)
        );
        assert_eq!(summary(&[&pending], &[], true), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{Harness, open_view, painted};
    use gpui_kit::component::theme::{Theme, ThemeMode};
    use gpui_kit::test::{TestEventExt as _, TestQueryExt as _, TestWindowExt as _};
    use gpui_kit::{MouseButton, TestAppContext};
    use runner_client::test_support::sample_value;
    use serde_json::{Value, json};

    /// A thread's first page carries its checklist; the panel shows what the store holds.
    fn open_checklist(
        cx: &mut TestAppContext,
        tasks: Vec<Value>,
        runs: Vec<Value>,
    ) -> Harness<ChecklistPanel> {
        let mut page = sample_value("message-page.json");
        let thread: ThreadId =
            serde_json::from_value(page["messages"][0]["thread_id"].clone()).unwrap();
        let mut checklist = sample_value("change-checklist.json")["row"]["row"].clone();
        checklist["thread_id"] = json!(thread.0.to_string());
        let checklist_id = checklist["id"].clone();
        let with_checklist = |mut rows: Vec<Value>| {
            for row in &mut rows {
                row["checklist_id"] = checklist_id.clone();
            }
            rows
        };
        page["checklist"] = checklist;
        page["checklist_tasks"] = json!(with_checklist(tasks));
        page["checklist_agent_runs"] = json!(with_checklist(runs));
        let harness = open_view(
            cx,
            sample_value("snapshot.json"),
            |daemon| {
                daemon.respond(
                    &format!("GET /api/threads/{}/messages", thread.0),
                    200,
                    page,
                )
            },
            |runner, _, cx| ChecklistPanel::new(runner, thread, cx),
        );
        harness
            .runner
            .update(cx, |runner, cx| runner.load_older(thread, cx))
            .detach();
        cx.run_until_parked();
        harness
    }

    fn task(id: &str, parent: Option<&str>, title: &str, status: &str, blocked: bool) -> Value {
        let mut v = sample_value("change-checklist-task.json")["row"]["row"].clone();
        v["id"] = json!(id);
        v["parent_task_id"] = json!(parent);
        v["title"] = json!(title);
        v["status"] = json!(status);
        v["status_explanation"] = Value::Null;
        v["blocked_on"] = if blocked {
            json!("user_input")
        } else {
            Value::Null
        };
        v
    }

    fn run(
        id: &str,
        provider: &str,
        parent: Option<&str>,
        task: Option<&str>,
        state: &str,
    ) -> Value {
        let mut v = sample_value("change-checklist-agent-run.json")["row"]["row"].clone();
        v["id"] = json!(id);
        v["provider"] = json!(provider);
        v["parent_agent_id"] = json!(parent);
        v["assigned_task_id"] = json!(task);
        v["execution_state"] = json!(state);
        v
    }

    fn sample_checklist(cx: &mut TestAppContext) -> Harness<ChecklistPanel> {
        open_checklist(
            cx,
            vec![
                task("plan", None, "Plan the change", "completed", false),
                task("ask", None, "Ask about the API", "blocked", true),
                task(
                    "probe",
                    Some("ask"),
                    "Probe the endpoint",
                    "in_progress",
                    false,
                ),
            ],
            vec![
                run("root", "claude", None, None, "running"),
                run(
                    "worker",
                    "codex",
                    Some("root-agent"),
                    Some("probe"),
                    "waiting",
                ),
            ],
        )
    }

    #[gpui_kit::test]
    fn the_checklist_shows_progress_tasks_and_workers(cx: &mut TestAppContext) {
        let harness = sample_checklist(cx);
        cx.update_window(harness.window, |_, window, cx| {
            window.render_frame(cx);
            let text = painted(window);
            for expected in ["Checklist", "1 / 2 done", "Waiting for your reply"] {
                assert!(text.iter().any(|t| t == expected), "{expected}: {text:?}");
            }
            assert!(
                !text.iter().any(|t| t == "Plan the change"),
                "collapsed to its header"
            );
            window.click("checklist-toggle", cx);
            window.render_frame(cx);
            let text = painted(window);
            for expected in [
                "Plan the change",
                "Ask about the API",
                "Probe the endpoint",
                "Completed",
                "Blocked",
                "In progress",
                "Codex worker",
            ] {
                assert!(text.iter().any(|t| t == expected), "{expected}: {text:?}");
            }
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_collapsed_task_stays_collapsed_through_store_updates(cx: &mut TestAppContext) {
        let harness = sample_checklist(cx);
        let rows = |cx: &mut TestAppContext| {
            harness
                .view
                .read_with(cx, |panel, cx| visible_rows(panel.tree.read(cx)))
        };
        cx.update_window(harness.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("checklist-toggle", cx);
            window.render_frame(cx);
        })
        .unwrap();
        assert_eq!(rows(cx), 3);
        cx.update_window(harness.window, |_, window, cx| {
            let row = window.find_by_label("Ask about the API").bounds().center();
            window.pointer_down(row, MouseButton::Left, cx);
            window.pointer_up(row, MouseButton::Left, cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(rows(cx), 2, "the click hides the task's child");

        let thread = harness.view.read_with(cx, |panel, _| panel.thread_id);
        let store = harness.runner.read_with(cx, |runner, _| runner.store());
        store.update(cx, |_, cx| cx.emit(StoreEvent::ThreadUpdated(thread)));
        cx.run_until_parked();
        assert_eq!(rows(cx), 2);
    }

    #[gpui_kit::test]
    fn a_checklist_without_tasks_says_so(cx: &mut TestAppContext) {
        let harness = open_checklist(cx, vec![], vec![]);
        cx.update_window(harness.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("checklist-toggle", cx);
            window.render_frame(cx);
            assert!(painted(window).iter().any(|t| t == "No tasks reported"));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn renders_in_light_and_dark(cx: &mut TestAppContext) {
        let harness = sample_checklist(cx);
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            cx.update_window(harness.window, |_, window, cx| {
                Theme::change(mode, None, cx);
                window.render_frame(cx);
                window.click("checklist-toggle", cx);
                window.render_frame(cx);
                assert!(painted(window).iter().any(|t| t == "1 / 2 done"));
            })
            .unwrap();
        }
    }
}
