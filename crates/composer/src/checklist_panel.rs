use std::collections::HashSet;

use gpui_kit::assets::IconName;
use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::collapsible::Collapsible;
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, Entity, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    percentage, prelude::FluentBuilder as _, rems,
};
use protocol::{ChecklistAgentRun, ChecklistTask, ChecklistTaskStatus, ExecutionState, ThreadId};
use runner_client::runner_list::RunnerList;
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

pub struct ActiveTasks<'a> {
    pub root: &'a ChecklistTask,
    pub subtask: Option<&'a ChecklistTask>,
}

/// Children of `parent` (roots for `None`) in `position` order.
fn by_position<'a>(tasks: &[&'a ChecklistTask], parent: Option<&str>) -> Vec<&'a ChecklistTask> {
    let mut found: Vec<&ChecklistTask> = tasks
        .iter()
        .copied()
        .filter(|task| task.parent_task_id.as_deref() == parent)
        .collect();
    found.sort_by_key(|task| task.position);
    found
}

struct Pick<'a> {
    root: &'a ChecklistTask,
    task: &'a ChecklistTask,
    depth: usize,
}

fn visit<'a>(
    tasks: &[&'a ChecklistTask],
    root: &'a ChecklistTask,
    task: &'a ChecklistTask,
    depth: usize,
    best: &mut Option<Pick<'a>>,
) {
    let in_progress = task.status == ChecklistTaskStatus::InProgress;
    let replaces = match best {
        None => in_progress || task.status == ChecklistTaskStatus::Blocked,
        Some(pick) => {
            in_progress
                && (pick.task.status != ChecklistTaskStatus::InProgress || depth > pick.depth)
        }
    };
    if replaces {
        *best = Some(Pick { root, task, depth });
    }
    for child in by_position(tasks, Some(&task.id)) {
        visit(tasks, root, child, depth + 1, best);
    }
}

/// The deepest in-progress task (first in tree order on a tie) with its root; failing
/// that, the first blocked task.
pub fn active_tasks<'a>(tasks: &[&'a ChecklistTask]) -> Option<ActiveTasks<'a>> {
    let mut best = None;
    for root in by_position(tasks, None) {
        visit(tasks, root, root, 0, &mut best);
    }
    best.map(|pick| ActiveTasks {
        root: pick.root,
        subtask: (pick.depth > 0).then_some(pick.task),
    })
}

pub fn all_roots_completed(roots: &[&ChecklistTask]) -> bool {
    !roots.is_empty()
        && roots
            .iter()
            .all(|task| task.status == ChecklistTaskStatus::Completed)
}

#[derive(Clone, Copy)]
struct Palette {
    muted: Hsla,
    success: Hsla,
    warning: Hsla,
    danger: Hsla,
}

fn status_icon(task: &ChecklistTask, palette: Palette) -> Icon {
    let (name, color) = match task.status {
        ChecklistTaskStatus::Pending => (IconName::Circle, palette.muted),
        ChecklistTaskStatus::InProgress => (IconName::CircleDot, palette.muted),
        ChecklistTaskStatus::Blocked => (IconName::CircleAlert, palette.muted),
        ChecklistTaskStatus::Completed => (IconName::Check, palette.success),
        ChecklistTaskStatus::Cancelled => (IconName::CircleMinus, palette.muted),
    };
    let color = if task.blocked_on.is_some() {
        palette.warning
    } else {
        color
    };
    Icon::new(name).size_4().text_color(color)
}

/// What the tree needs to draw, so the recursive row builders stay short.
struct TreeContext<'a> {
    tasks: &'a [&'a ChecklistTask],
    runs: &'a [&'a ChecklistAgentRun],
    runner_online: bool,
    collapsed_workers: &'a HashSet<String>,
    panel: Entity<ChecklistPanel>,
    palette: Palette,
}

impl TreeContext<'_> {
    /// An agent's earlier runs are history; only the latest one shows.
    fn is_latest(&self, run: &ChecklistAgentRun) -> bool {
        self.runs
            .iter()
            .rev()
            .find(|other| other.agent_id == run.agent_id)
            .is_some_and(|other| other.id == run.id)
    }

    fn workers_for(&self, task: &ChecklistTask) -> Vec<&ChecklistAgentRun> {
        self.runs
            .iter()
            .copied()
            .filter(|run| {
                run.parent_agent_id.is_some()
                    && run.assigned_task_id.as_deref() == Some(task.id.as_str())
                    && self.is_latest(run)
            })
            .collect()
    }

    fn unassigned_workers(&self) -> Vec<&ChecklistAgentRun> {
        self.runs
            .iter()
            .copied()
            .filter(|run| {
                run.parent_agent_id.is_some()
                    && !run
                        .assigned_task_id
                        .as_ref()
                        .is_some_and(|id| self.tasks.iter().any(|task| task.id == *id))
                    && self.is_latest(run)
            })
            .collect()
    }

    fn task_row(&self, task: &ChecklistTask, depth: usize, number: Option<usize>) -> AnyElement {
        let children = by_position(self.tasks, Some(&task.id));
        let workers = self.workers_for(task);
        let direct: Vec<&ChecklistTask> = children
            .iter()
            .copied()
            .filter(|child| {
                !workers
                    .iter()
                    .any(|run| run.agent_id == child.owner_agent_id)
            })
            .collect();
        let title = h_flex()
            .gap_2()
            .items_start()
            .children(number.map(|n| Label::new(format!("{n}.")).text_color(self.palette.muted)))
            .child(status_icon(task, self.palette))
            .child(
                v_flex()
                    .child(h_flex().gap_2().child(Label::new(task.title.clone())).when(
                        task.blocked_on.is_some(),
                        |row| {
                            row.child(
                                Label::new(Summary::Waiting.label())
                                    .text_color(self.palette.warning),
                            )
                        },
                    ))
                    .when_some(task.status_explanation.clone(), |column, explanation| {
                        column.child(Label::new(explanation).text_color(self.palette.muted))
                    }),
            );
        let nested: Vec<AnyElement> = direct
            .iter()
            .map(|child| self.task_row(child, depth + 1, None))
            .chain(workers.iter().map(|run| {
                let owned = children
                    .iter()
                    .copied()
                    .filter(|child| child.owner_agent_id == run.agent_id)
                    .collect();
                self.worker_row(run, owned, depth + 1)
            }))
            .collect();
        v_flex()
            .gap_1()
            .child(title)
            .when(!nested.is_empty(), |column| {
                column.child(
                    v_flex()
                        .gap_1()
                        .when(depth < 2, |nested_column| nested_column.pl_4())
                        .children(nested),
                )
            })
            .into_any_element()
    }

    fn worker_row(
        &self,
        run: &ChecklistAgentRun,
        owned: Vec<&ChecklistTask>,
        depth: usize,
    ) -> AnyElement {
        let provider = PROVIDER_NAMES
            .iter()
            .find(|(provider, _)| *provider == run.provider)
            .map_or("", |(_, name)| name);
        let state = if !self.runner_online && is_open(run) {
            Summary::Unavailable
        } else {
            Summary::of_run(run.execution_state)
        };
        let open = !self.collapsed_workers.contains(&run.id);
        let label = format!("{provider} worker");
        let panel = self.panel.clone();
        let run_id = run.id.clone();
        let content = if owned.is_empty() {
            Label::new("No tasks reported")
                .text_color(self.palette.muted)
                .into_any_element()
        } else {
            v_flex()
                .gap_1()
                .children(
                    owned
                        .iter()
                        .map(|task| self.task_row(task, depth + 1, None)),
                )
                .into_any_element()
        };
        Collapsible::new()
            .open(open)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new(SharedString::from(format!("worker-{}", run.id)))
                            .ghost()
                            .xsmall()
                            .label(label.clone())
                            .on_click(move |_, _, cx| {
                                panel.update(cx, |panel, cx| panel.toggle_worker(&run_id, cx))
                            })
                            .test_text(label),
                    )
                    .child(status_tag(state.label(), state.tag())),
            )
            .content(v_flex().pl_4().child(content))
            .into_any_element()
    }

    fn tree(&self) -> AnyElement {
        let unassigned = self.unassigned_workers();
        v_flex()
            .gap_2()
            .children(
                by_position(self.tasks, None)
                    .into_iter()
                    .enumerate()
                    .map(|(ix, root)| self.task_row(root, 0, Some(ix + 1))),
            )
            .when(!unassigned.is_empty(), |column| {
                column.child(
                    v_flex()
                        .gap_1()
                        .child(Label::new("Unknown assignment").text_color(self.palette.muted))
                        .children(
                            unassigned
                                .iter()
                                .map(|run| self.worker_row(run, Vec::new(), 0)),
                        ),
                )
            })
            .into_any_element()
    }

    fn active_row(&self, task: &ChecklistTask, indented: bool) -> AnyElement {
        let (label, tag) = task_status(task.status);
        h_flex()
            .gap_2()
            .items_center()
            .when(indented, |row| row.pl_4())
            .child(status_icon(task, self.palette))
            .child(Label::new(task.title.clone()))
            .child(div().flex_1())
            .child(status_tag(label, tag))
            .into_any_element()
    }
}

/// The agent's checklist for a thread, above the composer.
pub struct ChecklistPanel {
    runner: Entity<Runner>,
    thread_id: ThreadId,
    open: bool,
    previously_completed: bool,
    disclosure_ready: bool,
    /// Workers the user collapsed, by run id; store updates must not reopen them.
    collapsed_workers: HashSet<String>,
    _subscriptions: Vec<Subscription>,
}

impl ChecklistPanel {
    pub fn new(
        runner: Entity<Runner>,
        thread_id: ThreadId,
        cx: &mut Context<ChecklistPanel>,
    ) -> ChecklistPanel {
        let store = runner.read(cx).store();
        let subscriptions = vec![cx.subscribe(&store, |this, _, event: &StoreEvent, cx| {
            match event {
                StoreEvent::ThreadUpdated(thread) if *thread == this.thread_id => cx.notify(),
                // the summary reads the connection
                StoreEvent::ConnectionChanged => cx.notify(),
                _ => {}
            }
        })];
        ChecklistPanel {
            runner,
            thread_id,
            open: false,
            previously_completed: false,
            disclosure_ready: false,
            collapsed_workers: HashSet::new(),
            _subscriptions: subscriptions,
        }
    }

    /// Open unless the user closed it for this thread or every root is done; closes itself
    /// when the last root completes, without recording that as the user's choice.
    fn refresh_disclosure(&mut self, cx: &mut Context<Self>) {
        let store = self.runner.read(cx).store();
        let all_completed = {
            let store = store.read(cx);
            let Some((_, tasks, _)) = store.checklist_for(self.thread_id) else {
                return;
            };
            let roots: Vec<&ChecklistTask> = tasks
                .into_iter()
                .filter(|task| task.parent_task_id.is_none())
                .collect();
            all_roots_completed(&roots)
        };
        if !self.disclosure_ready {
            let closed = RunnerList::global(cx)
                .read(cx)
                .is_checklist_closed(self.thread_id);
            self.open = !closed && !all_completed;
            self.disclosure_ready = true;
        } else if all_completed && !self.previously_completed {
            self.open = false;
        }
        self.previously_completed = all_completed;
    }

    fn toggle(&mut self, cx: &mut Context<Self>) {
        self.open = !self.open;
        let closed = !self.open;
        let thread_id = self.thread_id;
        RunnerList::global(cx).update(cx, |list, cx| {
            list.set_checklist_closed(thread_id, closed, cx)
        });
        cx.notify();
    }

    fn toggle_worker(&mut self, run_id: &str, cx: &mut Context<Self>) {
        if !self.collapsed_workers.remove(run_id) {
            self.collapsed_workers.insert(run_id.to_owned());
        }
        cx.notify();
    }
}

impl Render for ChecklistPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh_disclosure(cx);
        let runner_online = self.runner.read(cx).state() == ConnectionState::Connected;
        let store = self.runner.read(cx).store();
        let store = store.read(cx);
        let Some((_, tasks, runs)) = store.checklist_for(self.thread_id) else {
            return div().into_any_element();
        };
        if tasks.is_empty() {
            return div().into_any_element();
        }
        let roots: Vec<&ChecklistTask> = by_position(&tasks, None);
        let completed = roots
            .iter()
            .filter(|task| task.status == ChecklistTaskStatus::Completed)
            .count();
        let cancelled = roots
            .iter()
            .filter(|task| task.status == ChecklistTaskStatus::Cancelled)
            .count();
        let summary = summary(&tasks, &runs, runner_online);
        let theme = cx.theme();
        let palette = Palette {
            muted: theme.muted_foreground,
            success: theme.success,
            warning: theme.warning,
            danger: theme.danger,
        };
        let chevron_color = match summary {
            Some(Summary::Waiting) => palette.warning,
            Some(Summary::Failed | Summary::Interrupted) => palette.danger,
            _ => palette.muted,
        };
        let context = TreeContext {
            tasks: &tasks,
            runs: &runs,
            runner_online,
            collapsed_workers: &self.collapsed_workers,
            panel: cx.entity(),
            palette,
        };
        let open = self.open;
        let active = active_tasks(&tasks);
        // min(30% of the window, 16rem): the two limits can't be set together
        let max_height =
            (window.viewport_size().height * 0.3).min(rems(16.).to_pixels(window.rem_size()));
        let header = Button::new("checklist-toggle")
            .ghost()
            .w_full()
            .on_click(cx.listener(|this, _, _, cx| this.toggle(cx)))
            .child(
                Icon::new(IconName::ChevronRight)
                    .size_4()
                    .text_color(chevron_color)
                    .when(open, |icon| icon.rotate(percentage(0.25))),
            )
            .child(Label::new("Checklist").font_medium())
            .when_some(summary, |header, summary| {
                header.child(status_tag(summary.label(), summary.tag()))
            })
            .child(div().flex_1())
            .child(
                Label::new(format!("{completed} / {} done", roots.len())).text_color(palette.muted),
            )
            .when(cancelled > 0, |header| {
                header.child(Label::new(format!("{cancelled} cancelled")).text_color(palette.muted))
            });
        let collapsed_rows = active.filter(|_| !open).map(|active| {
            v_flex()
                .gap_1()
                .child(context.active_row(active.root, false))
                .children(
                    active
                        .subtask
                        .map(|subtask| context.active_row(subtask, true)),
                )
        });
        GroupBox::new()
            .id("checklist")
            .outline()
            .title(header)
            .child(
                Collapsible::new()
                    .open(open)
                    .child(v_flex().children(collapsed_rows))
                    .content(
                        v_flex()
                            .id("checklist-tree")
                            .max_h(max_height)
                            .overflow_y_scroll()
                            .child(context.tree()),
                    ),
            )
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

    fn node(id: &str, parent: Option<&str>, status: &str, position: i64) -> ChecklistTask {
        let mut v = serde_json::to_value(task(id, status, false)).unwrap();
        v["parent_task_id"] = json!(parent);
        v["position"] = json!(position);
        serde_json::from_value(v).unwrap()
    }

    fn ids<'a>(active: Option<ActiveTasks<'a>>) -> Option<(&'a str, Option<&'a str>)> {
        active.map(|active| {
            (
                active.root.id.as_str(),
                active.subtask.map(|subtask| subtask.id.as_str()),
            )
        })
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

    #[test]
    fn prefers_the_deepest_in_progress_task_and_shows_its_root() {
        let nodes = [
            node("root-1", None, "in_progress", 1),
            node("root-2", None, "completed", 2),
            node("child", Some("root-1"), "in_progress", 1),
            node("grandchild", Some("child"), "in_progress", 1),
        ];
        let tasks: Vec<&ChecklistTask> = nodes.iter().collect();
        assert_eq!(
            ids(active_tasks(&tasks)),
            Some(("root-1", Some("grandchild")))
        );
    }

    #[test]
    fn shows_only_the_root_when_it_is_the_active_one() {
        let nodes = [
            node("root-1", None, "in_progress", 2),
            node("root-2", None, "pending", 1),
        ];
        let tasks: Vec<&ChecklistTask> = nodes.iter().collect();
        assert_eq!(ids(active_tasks(&tasks)), Some(("root-1", None)));
    }

    #[test]
    fn breaks_depth_ties_by_tree_order() {
        let nodes = [
            node("first", None, "pending", 1),
            node("second", None, "pending", 2),
            node("second-child", Some("second"), "in_progress", 1),
            node("first-child", Some("first"), "in_progress", 1),
        ];
        let tasks: Vec<&ChecklistTask> = nodes.iter().collect();
        assert_eq!(
            ids(active_tasks(&tasks)),
            Some(("first", Some("first-child")))
        );
    }

    #[test]
    fn falls_back_to_the_first_blocked_task_then_nothing() {
        let nodes = [
            node("a", None, "pending", 1),
            node("b", None, "blocked", 2),
            node("c", None, "blocked", 3),
        ];
        let tasks: Vec<&ChecklistTask> = nodes.iter().collect();
        assert_eq!(ids(active_tasks(&tasks)), Some(("b", None)));
        let idle = [
            node("a", None, "pending", 1),
            node("b", None, "completed", 1),
        ];
        let tasks: Vec<&ChecklistTask> = idle.iter().collect();
        assert_eq!(ids(active_tasks(&tasks)), None);
    }

    #[test]
    fn pairs_a_blocked_subtask_with_its_root() {
        let nodes = [
            node("root", None, "pending", 1),
            node("child", Some("root"), "blocked", 1),
        ];
        let tasks: Vec<&ChecklistTask> = nodes.iter().collect();
        assert_eq!(ids(active_tasks(&tasks)), Some(("root", Some("child"))));
    }

    #[test]
    fn all_roots_completed_needs_at_least_one_root() {
        assert!(!all_roots_completed(&[]));
        let done = [task("a", "completed", false), task("b", "completed", false)];
        let tasks: Vec<&ChecklistTask> = done.iter().collect();
        assert!(all_roots_completed(&tasks));
        let mixed = [task("a", "completed", false), task("b", "cancelled", false)];
        let tasks: Vec<&ChecklistTask> = mixed.iter().collect();
        assert!(!all_roots_completed(&tasks));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{Harness, open_view, painted};
    use gpui_kit::component::theme::{Theme, ThemeMode};
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext};
    use runner_client::test_support::{FakeConnector, sample_value, sse_change};
    use serde_json::{Value, json};
    use std::sync::Arc;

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
        let dir = tempfile::tempdir().unwrap();
        let client_file = dir.path().join("client.json");
        let mut harness = open_view(
            cx,
            sample_value("snapshot.json"),
            |daemon| {
                daemon.respond(
                    &format!("GET /api/threads/{}/messages", thread.0),
                    200,
                    page,
                )
            },
            |runner, _, cx| {
                RunnerList::init(client_file, Arc::new(|_| FakeConnector::never()), cx);
                ChecklistPanel::new(runner, thread, cx)
            },
        );
        harness.dir = Some(dir);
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
        v["agent_id"] = json!(format!("{id}-agent"));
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

    fn painted_now(harness: &Harness<ChecklistPanel>, cx: &mut TestAppContext) -> Vec<String> {
        cx.update_window(harness.window, |_, window, cx| {
            window.render_frame(cx);
            painted(window)
        })
        .unwrap()
    }

    fn toggle(harness: &Harness<ChecklistPanel>, cx: &mut TestAppContext) {
        cx.update_window(harness.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("checklist-toggle", cx);
        })
        .unwrap();
    }

    fn has(text: &[String], expected: &str) -> bool {
        text.iter().any(|t| t == expected)
    }

    #[gpui_kit::test]
    fn the_checklist_shows_summary_progress_and_the_numbered_tree(cx: &mut TestAppContext) {
        let harness = sample_checklist(cx);
        let text = painted_now(&harness, cx);
        for expected in [
            "Checklist",
            "Waiting for your reply",
            "1 / 2 done",
            "1.",
            "2.",
            "Plan the change",
            "Ask about the API",
            "Probe the endpoint",
            "Codex worker",
        ] {
            assert!(has(&text, expected), "{expected}: {text:?}");
        }
    }

    #[gpui_kit::test]
    fn collapsed_shows_the_active_task_and_its_root(cx: &mut TestAppContext) {
        let harness = sample_checklist(cx);
        toggle(&harness, cx);
        let text = painted_now(&harness, cx);
        assert!(!has(&text, "Plan the change"), "{text:?}");
        assert!(!has(&text, "Codex worker"), "{text:?}");
        for expected in ["Ask about the API", "Probe the endpoint", "In progress"] {
            assert!(has(&text, expected), "{expected}: {text:?}");
        }
    }

    #[gpui_kit::test]
    fn closing_persists_per_thread(cx: &mut TestAppContext) {
        let harness = sample_checklist(cx);
        let thread = harness.view.read_with(cx, |panel, _| panel.thread_id);
        let closed = |cx: &mut TestAppContext| {
            cx.update(|cx| RunnerList::global(cx).read(cx).is_checklist_closed(thread))
        };
        assert!(!closed(cx));
        toggle(&harness, cx);
        assert!(closed(cx));
        toggle(&harness, cx);
        assert!(!closed(cx));
        toggle(&harness, cx);

        let reopened =
            cx.update(|cx| cx.new(|cx| ChecklistPanel::new(harness.runner.clone(), thread, cx)));
        reopened.update(cx, |panel, cx| panel.refresh_disclosure(cx));
        assert!(!reopened.read_with(cx, |panel, _| panel.open));
    }

    #[gpui_kit::test]
    fn collapses_when_every_root_completes(cx: &mut TestAppContext) {
        let harness = sample_checklist(cx);
        assert!(has(&painted_now(&harness, cx), "Plan the change"));
        let checklist_id = sample_value("change-checklist.json")["row"]["row"]["id"].clone();
        let mut change = sample_value("change-checklist-task.json");
        let mut row = task("ask", None, "Ask about the API", "completed", false);
        row["checklist_id"] = checklist_id.clone();
        change["sequence"] = json!(10_000);
        change["entity_id"] = json!(format!("{}/ask", checklist_id.as_str().unwrap()));
        change["row"]["row"] = row;
        let change: protocol::Change = serde_json::from_value(change).unwrap();
        harness.stream.unbounded_send(sse_change(&change)).unwrap();
        cx.run_until_parked();
        let text = painted_now(&harness, cx);
        assert!(has(&text, "2 / 2 done"), "{text:?}");
        assert!(!has(&text, "Plan the change"), "collapsed: {text:?}");
        assert!(has(&text, "Completed"), "{text:?}");
    }

    #[gpui_kit::test]
    fn a_blocked_task_reads_waiting_for_your_reply(cx: &mut TestAppContext) {
        let harness = open_checklist(
            cx,
            vec![task("ask", None, "Ask about the API", "blocked", true)],
            vec![],
        );
        let text = painted_now(&harness, cx);
        let waiting = text
            .iter()
            .filter(|t| *t == "Waiting for your reply")
            .count();
        assert_eq!(waiting, 2, "the summary and the task: {text:?}");
    }

    #[gpui_kit::test]
    fn a_checklist_without_tasks_is_hidden(cx: &mut TestAppContext) {
        let harness = open_checklist(cx, vec![], vec![]);
        let text = painted_now(&harness, cx);
        assert!(!has(&text, "Checklist"), "{text:?}");
    }

    #[gpui_kit::test]
    fn renders_in_light_and_dark(cx: &mut TestAppContext) {
        let harness = sample_checklist(cx);
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            cx.update_window(harness.window, |_, window, cx| {
                Theme::change(mode, None, cx);
                window.render_frame(cx);
                assert!(has(&painted(window), "1 / 2 done"));
            })
            .unwrap();
        }
    }
}
