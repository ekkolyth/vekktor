pub mod status;
pub mod thread_menu;

use std::collections::HashMap;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::sidebar::{SidebarGroup, SidebarMenu, SidebarMenuItem};
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex};
use gpui_kit::{
    AnyElement, App, Context, Entity, IntoElement as _, ParentElement as _, SharedString,
    Styled as _, Subscription, Task, WeakEntity, prelude::FluentBuilder as _,
};
use protocol::{ProjectId, Thread, ThreadId, Turn};
use runner_client::{Runner, RunnerStore, StoreEvent};
use serde::Deserialize;

use crate::status::{ThreadStatus, elapsed, is_working, thread_status};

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
    archived_shown: usize,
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
            archived_shown: ARCHIVED_THREADS_STEP,
            this: cx.weak_entity(),
            _store: None,
            _tick: tick,
        }
    }

    pub fn set_runner(&mut self, runner: Option<Entity<Runner>>, cx: &mut Context<Self>) {
        self._store = runner.as_ref().map(|runner| {
            let store = runner.read(cx).store();
            cx.subscribe(&store, |_, _, event: &StoreEvent, cx| {
                if matches!(event, StoreEvent::ThreadUpdated(_)) {
                    cx.notify();
                }
            })
        });
        self.runner = runner;
        self.selected = None;
        self.archived_shown = ARCHIVED_THREADS_STEP;
        cx.notify();
    }

    pub fn set_selected(&mut self, thread: Option<ThreadId>, cx: &mut Context<Self>) {
        self.selected = thread;
        cx.notify();
    }

    /// Chats, one group per project, Working, Snoozed, Archived; empty groups are left out.
    pub fn groups(&self, cx: &App) -> Vec<SidebarGroup<SidebarMenu>> {
        let Some(runner) = &self.runner else {
            return Vec::new();
        };
        let store = runner.read(cx).store().read(cx);
        let mut threads: Vec<&Thread> = store.threads().collect();
        threads.sort_by_key(|thread| std::cmp::Reverse(thread.last_message_at));

        let mut chats = Vec::new();
        let mut by_project: HashMap<ProjectId, Vec<SidebarMenuItem>> = HashMap::new();
        let mut working = Vec::new();
        let mut snoozed = Vec::new();
        let mut archived = Vec::new();
        for thread in threads {
            let turn = store.latest_turn(thread.id);
            let row = self.row(runner, thread, turn);
            if thread.archived_at.is_some() {
                archived.push(row);
            } else if is_working(turn) {
                working.push(row);
            } else if thread.snoozed_until.is_some() {
                snoozed.push(row);
            } else {
                match thread.project_id.filter(|id| store.project(*id).is_some()) {
                    Some(project) => by_project.entry(project).or_default().push(row),
                    None => chats.push(row),
                }
            }
        }

        let archived_total = archived.len();
        archived.truncate(self.archived_shown);
        if archived_total > self.archived_shown {
            let this = self.this.clone();
            archived.push(SidebarMenuItem::new("Show more").on_click(move |_, _, cx| {
                this.update(cx, |list, cx| {
                    list.archived_shown += ARCHIVED_THREADS_STEP;
                    cx.notify();
                })
                .ok();
            }));
        }

        let mut projects: Vec<(SharedString, Vec<SidebarMenuItem>)> = by_project
            .into_iter()
            .map(|(id, rows)| (project_name(store, id), rows))
            .collect();
        projects.sort_by(|a, b| a.0.cmp(&b.0));

        std::iter::once((SharedString::from("Chats"), chats))
            .chain(projects)
            .chain([
                ("Working".into(), working),
                ("Snoozed".into(), snoozed),
                ("Archived".into(), archived),
            ])
            .filter(|(_, rows)| !rows.is_empty())
            .map(|(label, rows)| SidebarGroup::new(label).child(SidebarMenu::new().children(rows)))
            .collect()
    }

    fn row(
        &self,
        runner: &Entity<Runner>,
        thread: &Thread,
        turn: Option<&Turn>,
    ) -> SidebarMenuItem {
        let thread_id = thread.id;
        let status = thread_status(thread, turn);
        let started = turn.map(|turn| turn.started_at.unwrap_or(turn.created_at));
        let runner = runner.clone();
        let menu_thread = thread.clone();
        SidebarMenuItem::new(thread.title.clone())
            .active(self.selected == Some(thread_id))
            .on_click(move |_, window, cx| {
                window.dispatch_action(Box::new(OpenThread { thread_id }), cx)
            })
            .suffix(move |_, cx| {
                let runner = runner.clone();
                let menu_thread = menu_thread.clone();
                h_flex()
                    .gap_1()
                    .when_some(status_tag(status), |row, tag| row.child(tag))
                    .when_some(
                        started.filter(|_| status == ThreadStatus::Working),
                        |row, started| {
                            row.child(
                                Label::new(elapsed(started, jiff::Timestamp::now()))
                                    .text_color(cx.theme().muted_foreground),
                            )
                        },
                    )
                    .child(
                        Button::new(SharedString::from(format!(
                            "thread-actions-{}",
                            thread_id.0
                        )))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Ellipsis)
                        .tooltip("Thread actions")
                        .accessibility_label("Thread actions")
                        .dropdown_menu(move |menu, window, cx| {
                            thread_menu::build(menu, runner.clone(), &menu_thread, window, cx)
                        }),
                    )
            })
    }
}

fn project_name(store: &RunnerStore, id: ProjectId) -> SharedString {
    store
        .project(id)
        .map(|project| SharedString::from(project.name.clone()))
        .unwrap_or_default()
}

// Tag paints its text as a plain string, which UI tests can't read, so the label is also
// recorded for them; outside tests `test_text` changes nothing.
fn status_tag(status: ThreadStatus) -> Option<AnyElement> {
    let tag = match status {
        ThreadStatus::Idle => return None,
        ThreadStatus::Working => Tag::info(),
        ThreadStatus::Waiting => Tag::primary(),
        ThreadStatus::Failed => Tag::danger(),
        ThreadStatus::Interrupted => Tag::warning(),
        ThreadStatus::Unread => Tag::success(),
        ThreadStatus::Archived | ThreadStatus::Snoozed => Tag::secondary(),
    };
    Some(
        tag.small()
            .child(status.label())
            .test_text(status.label())
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::base::test_support::texts;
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
            Sidebar::new("sidebar").children(self.list.read(cx).groups(cx))
        }
    }

    /// snapshot.json with five threads (one per section) and a running turn for "Working thread".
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
        let threads = vec![
            thread("Chat thread", Value::Null, Value::Null, Value::Null),
            thread(
                "Idle project thread",
                project.clone(),
                Value::Null,
                Value::Null,
            ),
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
    }

    fn open_list(cx: &mut TestAppContext) -> Fixture {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
        });
        let daemon = FakeDaemon::paired_with(fixture_snapshot());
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

    #[gpui_kit::test]
    fn sections_render_and_a_row_click_opens_the_thread(cx: &mut TestAppContext) {
        let fixture = open_list(cx);
        let idle = thread_id(&fixture, "Idle project thread", cx);
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            cx.update(|cx| Theme::change(mode, None, cx));
            cx.update_window(fixture.window, |_, window, cx| {
                window.render_frame(cx);
                // group headers and rows carry their label as their accessible name
                for label in [
                    "Chats",
                    "Working",
                    "Snoozed",
                    "Archived",
                    "Working thread",
                    "Archived thread",
                ] {
                    assert!(window.try_find_by_label(label).is_some(), "{label}");
                }
                let painted: Vec<String> =
                    texts(window).iter().map(|t| t.text().to_string()).collect();
                for tag in ["Working", "Snoozed", "Archived"] {
                    assert!(painted.iter().any(|t| t == tag), "{tag} tag: {painted:?}");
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
            window.click(SharedString::from(format!("thread-actions-{}", idle.0)), cx);
            click_label(window, "Archive", cx);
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
}
