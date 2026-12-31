pub mod sections;
pub mod status;
pub mod thread_menu;
pub mod thread_row;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::collapsible::Collapsible;
use gpui_kit::component::sidebar::SidebarGroup;
use gpui_kit::component::{Icon, v_flex};
use gpui_kit::{
    AnyElement, App, Context, ElementId, Entity, FocusHandle, IntoElement, ParentElement as _,
    RenderOnce, SharedString, Styled as _, Subscription, Task, WeakEntity, Window, percentage,
    prelude::FluentBuilder as _,
};
use protocol::{Thread, ThreadId};
use runner_client::runner_list::RunnerList;
use runner_client::{Runner, RunnerStore, StoreEvent};
use serde::Deserialize;

use crate::sections::split;
use crate::status::{pending_input, thread_status};
use crate::thread_row::{ShowMore, ThreadRow, ThreadRows};

/// How many archived threads the list shows at first, and how many more each "Show more" adds.
pub const ARCHIVED_THREADS_STEP: usize = 10;

#[derive(Clone, PartialEq, Deserialize, gpui_kit::Action)]
#[action(namespace = thread_list, no_json)]
pub struct OpenThread {
    pub thread_id: ThreadId,
}

pub fn init(_: &mut App) {}

pub struct ThreadList {
    runner: Option<Entity<Runner>>,
    selected: Option<ThreadId>,
    checked: HashSet<ThreadId>,
    archived_shown: usize,
    /// One per thread the store holds, so a row keeps its focus across frames.
    row_focus: HashMap<ThreadId, FocusHandle>,
    menu_open: Option<ThreadId>,
    this: WeakEntity<ThreadList>,
    _store: Option<Subscription>,
    _tick: Task<()>,
}

impl ThreadList {
    pub fn new(cx: &mut Context<Self>) -> ThreadList {
        // the working timer counts minutes
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(60))
                    .await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        ThreadList {
            runner: None,
            selected: None,
            checked: HashSet::new(),
            archived_shown: ARCHIVED_THREADS_STEP,
            row_focus: HashMap::new(),
            menu_open: None,
            this: cx.weak_entity(),
            _store: None,
            _tick: tick,
        }
    }

    pub fn set_runner(&mut self, runner: Option<Entity<Runner>>, cx: &mut Context<Self>) {
        self.checked.clear();
        self._store = runner.as_ref().map(|runner| {
            let store = runner.read(cx).store();
            cx.subscribe(&store, |list, _, event: &StoreEvent, cx| {
                if matches!(event, StoreEvent::ThreadUpdated(_)) {
                    list.sync_row_focus(cx);
                    cx.notify();
                }
            })
        });
        self.runner = runner;
        self.selected = None;
        self.archived_shown = ARCHIVED_THREADS_STEP;
        self.menu_open = None;
        self.row_focus.clear();
        self.sync_row_focus(cx);
        cx.notify();
    }

    pub fn set_selected(&mut self, thread: Option<ThreadId>, cx: &mut Context<Self>) {
        self.selected = thread;
        cx.notify();
    }

    pub(crate) fn set_menu_open(&mut self, thread: ThreadId, open: bool, cx: &mut Context<Self>) {
        if open {
            self.menu_open = Some(thread);
        } else if self.menu_open == Some(thread) {
            self.menu_open = None;
        }
        cx.notify();
    }

    fn sync_row_focus(&mut self, cx: &mut Context<Self>) {
        let held: HashSet<ThreadId> = match &self.runner {
            Some(runner) => runner
                .read(cx)
                .store()
                .read(cx)
                .threads()
                .map(|thread| thread.id)
                .collect(),
            None => HashSet::new(),
        };
        self.row_focus.retain(|id, _| held.contains(id));
        for id in held {
            self.row_focus
                .entry(id)
                .or_insert_with(|| cx.focus_handle().tab_stop(true));
        }
    }

    /// Chats, then one group per project; empty groups are left out.
    pub fn groups(&self, cx: &App) -> Vec<SidebarGroup<ThreadRows>> {
        self.filtered_groups("", &HashSet::new(), cx)
    }
    pub fn filtered_groups(
        &self,
        query: &str,
        message_hits: &HashSet<ThreadId>,
        cx: &App,
    ) -> Vec<SidebarGroup<ThreadRows>> {
        let Some(runner) = &self.runner else {
            return Vec::new();
        };
        let store = runner.read(cx).store().read(cx);
        if !query.is_empty() {
            let query = query.to_lowercase();
            let mut matches: Vec<_> = store
                .threads()
                .filter(|t| {
                    let matches = |s: &str| s.to_lowercase().contains(&query);
                    message_hits.contains(&t.id)
                        || matches(&t.title)
                        || t.project_id
                            .and_then(|id| store.project(id))
                            .is_some_and(|p| matches(&p.name) || matches(&p.key))
                        || t.worktree_id
                            .and_then(|id| store.worktree(id))
                            .is_some_and(|w| matches(&w.branch))
                        || store.pr_links(t.id).iter().any(|pr| {
                            matches(&pr.url) || matches(&format!("{}#{}", pr.repo, pr.number))
                        })
                })
                .collect();
            matches.sort_by_key(|t| std::cmp::Reverse(t.last_message_at));
            return vec![
                SidebarGroup::new("Search results").child(self.rows(runner, store, &matches, None)),
            ];
        }
        let sections = split(store);
        std::iter::once((SharedString::from("Chats"), sections.chats))
            .chain(
                sections
                    .projects
                    .into_iter()
                    .map(|(name, _, threads)| (name, threads)),
            )
            .filter(|(_, threads)| !threads.is_empty())
            .map(|(label, threads)| {
                let rows = self.rows(runner, store, &threads, None);
                SidebarGroup::new(label).child(rows)
            })
            .collect()
    }

    /// Working, Snoozed and Archived as collapsible sections, for below the sidebar's
    /// scrolling content; `None` when all three are empty.
    pub fn sections_block(&self, cx: &App) -> Option<AnyElement> {
        let runner = self.runner.as_ref()?;
        let store = runner.read(cx).store().read(cx);
        let sections = split(store);
        let checked = sections
            .archived
            .iter()
            .map(|t| t.id)
            .filter(|id| self.checked.contains(id))
            .collect::<Vec<_>>();
        let bulk = (!checked.is_empty()).then(|| {
            let runner = runner.clone();
            Button::new("delete-checked")
                .label(format!("Delete {} selected", checked.len()))
                .on_click(move |_, w, cx| {
                    thread_menu::delete_checked(runner.clone(), checked.clone(), w, cx)
                })
        });
        let archived_more = (sections.archived.len() > self.archived_shown).then(|| {
            let this = self.this.clone();
            ShowMore(Rc::new(move |cx| {
                this.update(cx, |list, cx| {
                    list.archived_shown += ARCHIVED_THREADS_STEP;
                    cx.notify();
                })
                .ok();
            }))
        });
        let shown_archived: Vec<&Thread> = sections
            .archived
            .iter()
            .copied()
            .take(self.archived_shown)
            .collect();
        let blocks = [
            ("Working", sections.working, None),
            ("Snoozed", sections.snoozed, None),
            ("Archived", shown_archived, archived_more),
        ];
        let runners = RunnerList::global(cx).read(cx);
        let blocks: Vec<AnyElement> = blocks
            .into_iter()
            .filter(|(_, threads, _)| !threads.is_empty())
            .map(|(label, threads, show_more)| {
                let open = runners.is_section_open(label);
                let rows = self.rows(runner, store, &threads, show_more);
                self.section(label, open, rows)
            })
            .collect();
        (!blocks.is_empty()).then(|| {
            v_flex()
                .w_full()
                .children(blocks)
                .children(bulk)
                .into_any_element()
        })
    }

    fn section(&self, label: &'static str, open: bool, rows: ThreadRows) -> AnyElement {
        let this = self.this.clone();
        v_flex()
            .child(
                Button::new(SharedString::from(format!("section-{label}")))
                    .ghost()
                    .w_full()
                    .px_2()
                    .icon(
                        Icon::new(IconName::ChevronRight)
                            .size_4()
                            .when(open, |icon| icon.rotate(percentage(0.25))),
                    )
                    .label(label)
                    .on_click(move |_, _, cx| {
                        RunnerList::global(cx)
                            .update(cx, |list, cx| list.set_section_open(label, !open, cx));
                        this.update(cx, |_, cx| cx.notify()).ok();
                    }),
            )
            .child(Collapsible::new().open(open).content(SectionRows {
                id: SharedString::from(format!("section-rows-{label}")).into(),
                rows,
            }))
            .into_any_element()
    }

    fn rows(
        &self,
        runner: &Entity<Runner>,
        store: &RunnerStore,
        threads: &[&Thread],
        show_more: Option<ShowMore>,
    ) -> ThreadRows {
        let rows = threads
            .iter()
            .filter_map(|thread| self.row(runner, store, thread))
            .collect();
        ThreadRows::new(rows, show_more)
    }

    fn row(
        &self,
        runner: &Entity<Runner>,
        store: &RunnerStore,
        thread: &Thread,
    ) -> Option<ThreadRow> {
        let turn = store.latest_turn(thread.id);
        Some(ThreadRow {
            thread: thread.clone(),
            status: thread_status(
                thread,
                turn,
                pending_input(store, thread.id),
                store.background_tasks(thread.id).next().is_some(),
            ),
            branch: thread
                .worktree_id
                .and_then(|id| store.worktree(id))
                .map(|worktree| SharedString::from(worktree.branch.clone())),
            pr: store
                .pr_links(thread.id)
                .first()
                .map(|link| (link.number, link.state)),
            started: turn.map(|turn| turn.started_at.unwrap_or(turn.created_at)),
            selected: self.selected == Some(thread.id),
            menu_open: self.menu_open == Some(thread.id),
            focus: self.row_focus.get(&thread.id)?.clone(),
            runner: runner.clone(),
            list: self.this.clone(),
        })
    }
}

#[derive(IntoElement)]
struct SectionRows {
    id: ElementId,
    rows: ThreadRows,
}

impl RenderOnce for SectionRows {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        self.rows.build(self.id, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::{ThreadStatus, elapsed};
    use crate::thread_row::status_color;
    use gpui_kit::base::test_support::texts;
    use gpui_kit::component::ActiveTheme as _;
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::component::sidebar::Sidebar;
    use gpui_kit::component::theme::{Theme, ThemeMode};
    use gpui_kit::test::{TestEventExt as _, TestQueryExt as _, TestWindowExt as _};
    use gpui_kit::{
        AnyWindowHandle, AppContext as _, IntoElement, MouseButton, Render, TestAppContext, Window,
    };
    use protocol::ThreadAction;
    use runner_client::test_support::{FakeConnector, FakeDaemon, connect, sample_value};
    use serde_json::{Value, json};
    use std::{cell::RefCell, rc::Rc, sync::Arc};

    struct Host {
        list: Entity<ThreadList>,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let list = self.list.read(cx);
            Sidebar::<SidebarGroup<ThreadRows>>::new("sidebar")
                .children(list.groups(cx))
                .when_some(list.sections_block(cx), |sidebar, block| {
                    sidebar.footer(block)
                })
        }
    }

    /// snapshot.json with five threads (one per section), a running turn and a pull request for
    /// "Working thread", and a worktree for "Idle project thread".
    fn fixture_snapshot() -> Value {
        let mut snapshot = sample_value("snapshot.json");
        let base = snapshot["threads"][0].clone();
        let project = snapshot["projects"][0]["id"].clone();
        let thread = |title: &str, project_id: Value, archived_at: Value, snoozed_until: Value| {
            let mut t = base.clone();
            t["id"] = json!(ulid::Ulid::new().to_string());
            t["title"] = json!(title);
            t["project_id"] = project_id;
            t["worktree_id"] = Value::Null;
            t["archived_at"] = archived_at;
            t["snoozed_until"] = snoozed_until;
            t
        };
        let mut idle = thread(
            "Idle project thread",
            project.clone(),
            Value::Null,
            Value::Null,
        );
        idle["worktree_id"] = snapshot["worktrees"][0]["id"].clone();
        let threads = vec![
            thread("Chat thread", Value::Null, Value::Null, Value::Null),
            idle,
            thread("Working thread", project.clone(), Value::Null, Value::Null),
            thread(
                "Snoozed thread",
                project.clone(),
                Value::Null,
                json!("2099-01-01T00:00:00Z"),
            ),
            thread(
                "Archived thread",
                project,
                json!("2026-12-01T00:00:00Z"),
                Value::Null,
            ),
        ];
        let mut turn = sample_value("change-turn.json")["row"]["row"].clone();
        turn["id"] = json!(ulid::Ulid::new().to_string());
        turn["thread_id"] = threads[2]["id"].clone();
        turn["status"] = json!("running");
        turn["started_at"] = json!("2026-12-04T10:00:00Z");
        snapshot["pr_links"][0]["thread_id"] = threads[2]["id"].clone();
        snapshot["threads"] = json!(threads);
        snapshot["turns"] = json!([turn]);
        snapshot
    }

    struct Fixture {
        daemon: Arc<FakeDaemon>,
        window: AnyWindowHandle,
        runner: Entity<Runner>,
        opened: Rc<RefCell<Vec<ThreadId>>>,
        _stream: futures::channel::mpsc::UnboundedSender<String>,
        _client_file: tempfile::TempDir,
    }

    fn open_list(cx: &mut TestAppContext) -> Fixture {
        open_list_with(fixture_snapshot(), cx)
    }

    fn open_list_with(snapshot: Value, cx: &mut TestAppContext) -> Fixture {
        let client_file = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            RunnerList::init(
                client_file.path().join("client.json"),
                Arc::new(|_| FakeConnector::never()),
                cx,
            );
        });
        let daemon = FakeDaemon::paired_with(snapshot);
        let stream = daemon.open_stream();
        let runner = connect(
            &daemon,
            FakeConnector::with(vec![Ok(4000)], vec!["p".into()]),
            cx,
        );
        let list = cx.new(|cx| {
            let mut list = ThreadList::new(cx);
            list.set_runner(Some(runner.clone()), cx);
            list
        });
        let opened = Rc::new(RefCell::new(Vec::new()));
        cx.update(|cx| {
            let opened = opened.clone();
            cx.on_action(move |action: &OpenThread, _| opened.borrow_mut().push(action.thread_id));
        });
        let window = cx.update(|cx| {
            gpui_kit::open_window(Default::default(), cx, |_, cx| {
                cx.new(|_| Host { list: list.clone() })
            })
            .unwrap()
            .0
        });
        Fixture {
            daemon,
            window,
            runner,
            opened,
            _stream: stream,
            _client_file: client_file,
        }
    }

    fn thread_id(fixture: &Fixture, title: &str, cx: &mut TestAppContext) -> ThreadId {
        fixture.runner.read_with(cx, |r, cx| {
            r.store()
                .read(cx)
                .threads()
                .find(|t| t.title == title)
                .unwrap()
                .id
        })
    }

    fn click_label(window: &mut Window, label: &str, cx: &mut gpui_kit::App) {
        let position = window.find_by_label(label).bounds().center();
        window.pointer_down(position, MouseButton::Left, cx);
        window.pointer_up(position, MouseButton::Left, cx);
    }

    /// Every row has an Archive button, so the menu's item is the match inside the popup.
    fn click_menu_item(window: &mut Window, label: &str, cx: &mut gpui_kit::App) {
        let item = window
            .find_all_by_label(label)
            .into_iter()
            .find(|element| format!("{:?}", element.path()).contains("popup-menu"))
            .unwrap_or_else(|| panic!("{label} isn't in the open menu"));
        let position = item.bounds().center();
        window.pointer_down(position, MouseButton::Left, cx);
        window.pointer_up(position, MouseButton::Left, cx);
    }

    /// The row's buttons show while the pointer is over the row.
    fn hover_row(window: &mut Window, title: &str, cx: &mut gpui_kit::App) {
        let position = window.find_by_label(title).bounds().center();
        window.pointer_move(position, None, cx);
        window.render_frame(cx);
    }

    fn patch_body(fixture: &Fixture, thread: ThreadId) -> protocol::UpdateThread {
        let key = format!("PATCH /api/threads/{}", thread.0);
        let (_, _, body) = fixture
            .daemon
            .requests()
            .into_iter()
            .find(|r| r.0 == key)
            .unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    fn open_section(label: &str, cx: &mut TestAppContext) {
        cx.update(|cx| {
            RunnerList::global(cx).update(cx, |list, cx| list.set_section_open(label, true, cx))
        });
    }

    fn painted(window: &Window) -> Vec<String> {
        texts(window).iter().map(|t| t.text().to_string()).collect()
    }

    #[gpui_kit::test]
    fn groups_render_and_a_row_click_opens_the_thread(cx: &mut TestAppContext) {
        let fixture = open_list(cx);
        let idle = thread_id(&fixture, "Idle project thread", cx);
        let project = fixture.runner.read_with(cx, |runner, cx| {
            let store = runner.store().read(cx);
            store.projects().next().unwrap().name.clone()
        });
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            cx.update(|cx| Theme::change(mode, None, cx));
            cx.update_window(fixture.window, |_, window, cx| {
                window.render_frame(cx);
                // group headers and rows carry their label as their accessible name
                for label in [
                    "Chats",
                    project.as_str(),
                    "Chat thread",
                    "Idle project thread",
                ] {
                    assert!(window.try_find_by_label(label).is_some(), "{label}");
                }
            })
            .unwrap();
        }
        cx.update_window(fixture.window, |_, window, cx| {
            click_label(window, "Idle project thread", cx);
        })
        .unwrap();
        assert_eq!(*fixture.opened.borrow(), vec![idle]);
    }

    #[gpui_kit::test]
    fn rows_show_status_title_and_details(cx: &mut TestAppContext) {
        let fixture = open_list(cx);
        open_section("Working", cx);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            let text = painted(window);
            for expected in ["Idle", "Working", "EKK-T/01jf0000", "#240 open"] {
                assert!(text.iter().any(|t| t == expected), "{expected}: {text:?}");
            }
            assert_eq!(
                text.iter().filter(|t| *t == "EKK-T/01jf0000").count(),
                1,
                "the working thread shows its pull request, not a branch"
            );
            let started = "2026-12-04T10:00:00Z".parse().unwrap();
            let timer = elapsed(started, jiff::Timestamp::now());
            assert!(text.contains(&timer), "{timer}: {text:?}");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn status_colours_follow_the_harness(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            let theme = cx.theme();
            for status in [
                ThreadStatus::Question,
                ThreadStatus::Secret,
                ThreadStatus::Unread,
            ] {
                assert_eq!(status_color(status, theme), theme.success);
            }
            assert_eq!(status_color(ThreadStatus::Working, theme), theme.info);
            assert_eq!(
                status_color(ThreadStatus::Waiting, theme),
                theme.sidebar_primary
            );
            assert_eq!(status_color(ThreadStatus::Failed, theme), theme.danger);
            assert_eq!(
                status_color(ThreadStatus::Interrupted, theme),
                theme.warning
            );
            for status in [
                ThreadStatus::Archived,
                ThreadStatus::Snoozed,
                ThreadStatus::Idle,
            ] {
                assert_eq!(status_color(status, theme), theme.muted_foreground);
            }
        });
    }

    #[gpui_kit::test]
    fn sections_open_and_close_and_persist(cx: &mut TestAppContext) {
        let fixture = open_list(cx);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            for header in ["section-Working", "section-Snoozed", "section-Archived"] {
                assert!(window.try_find(header).is_some(), "{header}");
            }
            for row in ["Working thread", "Snoozed thread", "Archived thread"] {
                assert!(
                    window.try_find_by_label(row).is_none(),
                    "{row} starts closed"
                );
            }
            window.click("section-Working", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find_by_label("Working thread").is_some());
            assert!(window.try_find_by_label("Snoozed thread").is_none());
        })
        .unwrap();
        assert!(cx.update(|cx| RunnerList::global(cx).read(cx).is_section_open("Working")));
        cx.update_window(fixture.window, |_, window, cx| {
            window.click("section-Working", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find_by_label("Working thread").is_none());
        })
        .unwrap();
        assert!(!cx.update(|cx| RunnerList::global(cx).read(cx).is_section_open("Working")));
    }

    #[gpui_kit::test]
    fn sections_block_is_absent_without_working_snoozed_or_archived_threads(
        cx: &mut TestAppContext,
    ) {
        let mut snapshot = fixture_snapshot();
        let threads = snapshot["threads"].as_array_mut().unwrap();
        threads.truncate(2);
        snapshot["turns"] = json!([]);
        let fixture = open_list_with(snapshot, cx);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("section-Working").is_none());
            assert!(window.try_find("section-Archived").is_none());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn archive_button_and_context_menu(cx: &mut TestAppContext) {
        let fixture = open_list(cx);
        let idle = thread_id(&fixture, "Idle project thread", cx);
        fixture.daemon.respond(
            &format!("PATCH /api/threads/{}", idle.0),
            204,
            serde_json::Value::Null,
        );
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            hover_row(window, "Idle project thread", cx);
            window.click(SharedString::from(format!("thread-archive-{}", idle.0)), cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(patch_body(&fixture, idle).action, ThreadAction::Archive);
        assert!(fixture.opened.borrow().is_empty());
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            let position = window
                .find_by_label("Idle project thread")
                .bounds()
                .center();
            window.pointer_down(position, MouseButton::Right, cx);
            window.pointer_up(position, MouseButton::Right, cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            for item in ["Snooze", "Rename…", "Add pull request…"] {
                assert!(window.try_find_by_label(item).is_some(), "{item}");
            }
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn tabbing_to_a_row_reveals_its_archive_button(cx: &mut TestAppContext) {
        let fixture = open_list(cx);
        let chat = thread_id(&fixture, "Chat thread", cx);
        let archive = SharedString::from(format!("thread-archive-{}", chat.0));
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            let shown = |window: &Window| {
                window
                    .try_find(archive.clone())
                    .is_some_and(|button| button.visible())
            };
            assert!(!shown(window));
            let mut revealed = false;
            for _ in 0..40 {
                window.focus_next(cx);
                window.render_frame(cx);
                if shown(window) {
                    revealed = true;
                    break;
                }
            }
            assert!(revealed, "Tab never reached the row");
        })
        .unwrap();
    }

    fn open_add_pull_request_dialog(
        fixture: &Fixture,
        thread: ThreadId,
        title: &str,
        cx: &mut TestAppContext,
    ) {
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            hover_row(window, title, cx);
            window.click(
                SharedString::from(format!("thread-actions-{}", thread.0)),
                cx,
            );
            click_label(window, "Add pull request…", cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn type_into(id: &'static str, text: &str, fixture: &Fixture, cx: &mut TestAppContext) {
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            window.click(id, cx);
            window.input(text, cx);
            window.render_frame(cx);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn add_pull_request_dialog_sends_the_url(cx: &mut TestAppContext) {
        let fixture = open_list(cx);
        let idle = thread_id(&fixture, "Idle project thread", cx);
        let key = format!("POST /api/threads/{}/pr-links", idle.0);
        fixture.daemon.respond(&key, 204, serde_json::Value::Null);
        open_add_pull_request_dialog(&fixture, idle, "Idle project thread", cx);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            let text = painted(window);
            assert!(text.iter().any(|t| t == "Pull request URL"), "{text:?}");
            assert!(window.try_find_by_label("Add pull request").is_some());
            assert!(
                window.find("add-pr").disabled() == Some(true),
                "empty until a URL is typed"
            );
        })
        .unwrap();
        type_into(
            "pr-url",
            "https://github.com/owner/repo/pull/123",
            &fixture,
            cx,
        );
        cx.update_window(fixture.window, |_, window, cx| {
            assert_ne!(window.find("add-pr").disabled(), Some(true));
            window.click("add-pr", cx);
        })
        .unwrap();
        cx.run_until_parked();
        let (_, _, body) = fixture
            .daemon
            .requests()
            .into_iter()
            .find(|r| r.0 == key)
            .unwrap();
        let sent: protocol::AddPrLink = serde_json::from_slice(&body).unwrap();
        assert_eq!(sent.url, "https://github.com/owner/repo/pull/123");
        cx.update_window(fixture.window, |_, window, cx| {
            assert!(!window.has_active_dialog(cx), "the dialog closes");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_refused_pull_request_keeps_the_dialog_open(cx: &mut TestAppContext) {
        let fixture = open_list(cx);
        let idle = thread_id(&fixture, "Idle project thread", cx);
        fixture.daemon.respond(
            &format!("POST /api/threads/{}/pr-links", idle.0),
            422,
            sample_value("command-error.json"),
        );
        open_add_pull_request_dialog(&fixture, idle, "Idle project thread", cx);
        type_into(
            "pr-url",
            "https://example.com/not-a-pull-request",
            &fixture,
            cx,
        );
        cx.update_window(fixture.window, |_, window, cx| window.click("add-pr", cx))
            .unwrap();
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            // a notification paints its message as plain text, which UI tests can't read
            assert_eq!(window.notifications(cx).len(), 1);
            assert!(window.has_active_dialog(cx), "the dialog stays open");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn archive_from_the_row_menu_sends_the_command(cx: &mut TestAppContext) {
        let fixture = open_list(cx);
        let idle = thread_id(&fixture, "Idle project thread", cx);
        fixture.daemon.respond(
            &format!("PATCH /api/threads/{}", idle.0),
            204,
            serde_json::Value::Null,
        );
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            hover_row(window, "Idle project thread", cx);
            window.click(SharedString::from(format!("thread-actions-{}", idle.0)), cx);
            click_menu_item(window, "Archive", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(patch_body(&fixture, idle).action, ThreadAction::Archive);
        assert!(
            fixture.opened.borrow().is_empty(),
            "the actions button doesn't open the thread"
        );
    }

    #[gpui_kit::test]
    fn rename_dialog_saves_the_trimmed_title(cx: &mut TestAppContext) {
        let fixture = open_list(cx);
        let idle = thread_id(&fixture, "Idle project thread", cx);
        fixture.daemon.respond(
            &format!("PATCH /api/threads/{}", idle.0),
            204,
            serde_json::Value::Null,
        );
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            hover_row(window, "Idle project thread", cx);
            window.click(SharedString::from(format!("thread-actions-{}", idle.0)), cx);
            click_label(window, "Rename…", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("rename-title", cx);
            window.dispatch_action(Box::new(gpui_kit::component::input::SelectAll), cx);
        })
        .unwrap();
        // the window runs a dispatched action after the current update returns
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.input("  New title  ", cx);
            window.render_frame(cx);
            window.click("rename-save", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            patch_body(&fixture, idle).action,
            ThreadAction::Rename("New title".into())
        );
    }

    #[gpui_kit::test]
    fn show_more_adds_the_next_archived_threads(cx: &mut TestAppContext) {
        let mut snapshot = fixture_snapshot();
        let archived = snapshot["threads"][4].clone();
        for n in 1..=ARCHIVED_THREADS_STEP {
            let mut thread = archived.clone();
            thread["id"] = json!(ulid::Ulid::new().to_string());
            thread["title"] = json!(format!("Archived {n}"));
            snapshot["threads"].as_array_mut().unwrap().push(thread);
        }
        let fixture = open_list_with(snapshot, cx);
        open_section("Archived", cx);
        let shown = |window: &mut Window| {
            std::iter::once("Archived thread".to_string())
                .chain((1..=ARCHIVED_THREADS_STEP).map(|n| format!("Archived {n}")))
                .filter(|label| window.try_find_by_label(label).is_some())
                .count()
        };
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(shown(window), ARCHIVED_THREADS_STEP);
            click_label(window, "Show more", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(shown(window), ARCHIVED_THREADS_STEP + 1);
            assert!(window.try_find_by_label("Show more").is_none());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn deleting_an_archived_thread_sends_the_command(cx: &mut TestAppContext) {
        let fixture = open_list(cx);
        let archived = thread_id(&fixture, "Archived thread", cx);
        open_section("Archived", cx);
        let key = format!("DELETE /api/threads/{}", archived.0);
        fixture.daemon.respond(&key, 204, serde_json::Value::Null);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            hover_row(window, "Archived thread", cx);
            window.click(
                SharedString::from(format!("thread-actions-{}", archived.0)),
                cx,
            );
            click_label(window, "Delete", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("ok", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(fixture.daemon.requests().iter().any(|r| r.0 == key));
    }

    #[gpui_kit::test]
    fn enter_in_the_rename_input_saves(cx: &mut TestAppContext) {
        let fixture = open_list(cx);
        let idle = thread_id(&fixture, "Idle project thread", cx);
        fixture.daemon.respond(
            &format!("PATCH /api/threads/{}", idle.0),
            204,
            serde_json::Value::Null,
        );
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            hover_row(window, "Idle project thread", cx);
            window.click(SharedString::from(format!("thread-actions-{}", idle.0)), cx);
            click_label(window, "Rename…", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("rename-title", cx);
            window.dispatch_action(Box::new(gpui_kit::component::input::SelectAll), cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.input("Entered title", cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            patch_body(&fixture, idle).action,
            ThreadAction::Rename("Entered title".into())
        );
    }
}
