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
        sections(store)
            .into_iter()
            .map(|section| {
                let mut rows: Vec<SidebarMenuItem> = section
                    .threads
                    .iter()
                    .take(if section.archived {
                        self.archived_shown
                    } else {
                        usize::MAX
                    })
                    .map(|thread| self.row(runner, thread, store.latest_turn(thread.id)))
                    .collect();
                if section.archived && section.threads.len() > self.archived_shown {
                    let this = self.this.clone();
                    rows.push(SidebarMenuItem::new("Show more").on_click(move |_, _, cx| {
                        this.update(cx, |list, cx| {
                            list.archived_shown += ARCHIVED_THREADS_STEP;
                            cx.notify();
                        })
                        .ok();
                    }));
                }
                SidebarGroup::new(section.label).child(SidebarMenu::new().children(rows))
            })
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

struct Section<'a> {
    label: SharedString,
    /// Newest message first.
    threads: Vec<&'a Thread>,
    archived: bool,
}

/// Non-empty sections in sidebar order. Project groups sort by name, then by id, since
/// two projects can share a name.
fn sections(store: &RunnerStore) -> Vec<Section<'_>> {
    let mut threads: Vec<&Thread> = store.threads().collect();
    threads.sort_by_key(|thread| std::cmp::Reverse(thread.last_message_at));

    let mut chats = Vec::new();
    let mut by_project: HashMap<ProjectId, Vec<&Thread>> = HashMap::new();
    let mut working = Vec::new();
    let mut snoozed = Vec::new();
    let mut archived = Vec::new();
    for thread in threads {
        if thread.archived_at.is_some() {
            archived.push(thread);
        } else if is_working(store.latest_turn(thread.id)) {
            working.push(thread);
        } else if thread.snoozed_until.is_some() {
            snoozed.push(thread);
        } else {
            match thread.project_id.filter(|id| store.project(*id).is_some()) {
                Some(project) => by_project.entry(project).or_default().push(thread),
                None => chats.push(thread),
            }
        }
    }

    let mut projects: Vec<(SharedString, ProjectId, Vec<&Thread>)> = by_project
        .into_iter()
        .map(|(id, threads)| (project_name(store, id), id, threads))
        .collect();
    projects.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.0.cmp(&b.1.0)));

    let section = |label: SharedString, threads, archived| Section {
        label,
        threads,
        archived,
    };
    std::iter::once(section("Chats".into(), chats, false))
        .chain(
            projects
                .into_iter()
                .map(|(label, _, threads)| section(label, threads, false)),
        )
        .chain([
            section("Working".into(), working, false),
            section("Snoozed".into(), snoozed, false),
            section("Archived".into(), archived, true),
        ])
        .filter(|section| !section.threads.is_empty())
        .collect()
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
        open_list_with(fixture_snapshot(), cx)
    }

    fn open_list_with(snapshot: Value, cx: &mut TestAppContext) -> Fixture {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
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

    fn section_titles(snapshot: Value, cx: &mut TestAppContext) -> Vec<(String, Vec<String>)> {
        let store = cx.new(|_| RunnerStore::default());
        store.update(cx, |store, cx| {
            store.apply_snapshot(serde_json::from_value(snapshot).unwrap(), cx)
        });
        store.read_with(cx, |store, _| {
            sections(store)
                .iter()
                .map(|section| {
                    let titles = section.threads.iter().map(|t| t.title.clone()).collect();
                    (section.label.to_string(), titles)
                })
                .collect()
        })
    }

    #[gpui_kit::test]
    fn each_thread_lands_in_its_own_section(cx: &mut TestAppContext) {
        let snapshot = fixture_snapshot();
        let project = snapshot["projects"][0]["name"]
            .as_str()
            .unwrap()
            .to_string();
        let strings = |items: &[&str]| items.iter().map(|item| item.to_string()).collect();
        assert_eq!(
            section_titles(snapshot, cx),
            vec![
                ("Chats".to_string(), strings(&["Chat thread"])),
                (project, strings(&["Idle project thread"])),
                ("Working".to_string(), strings(&["Working thread"])),
                ("Snoozed".to_string(), strings(&["Snoozed thread"])),
                ("Archived".to_string(), strings(&["Archived thread"])),
            ]
        );
    }

    #[gpui_kit::test]
    fn projects_with_the_same_name_keep_their_order(cx: &mut TestAppContext) {
        let mut snapshot = fixture_snapshot();
        let mut second = snapshot["projects"][0].clone();
        // ids sort by creation time, so this one sorts after the sample's project
        second["id"] = json!(ulid::Ulid::new().to_string());
        second["key"] = json!("second-key");
        let mut thread = snapshot["threads"][1].clone();
        thread["id"] = json!(ulid::Ulid::new().to_string());
        thread["title"] = json!("Second project thread");
        thread["project_id"] = second["id"].clone();
        snapshot["projects"].as_array_mut().unwrap().push(second);
        snapshot["threads"].as_array_mut().unwrap().push(thread);
        for _ in 0..5 {
            let titles: Vec<Vec<String>> = section_titles(snapshot.clone(), cx)
                .into_iter()
                .map(|(_, titles)| titles)
                .collect();
            assert_eq!(
                titles[1..3],
                [
                    vec!["Idle project thread".to_string()],
                    vec!["Second project thread".to_string()]
                ]
            );
        }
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
        let key = format!("DELETE /api/threads/{}", archived.0);
        fixture.daemon.respond(&key, 204, serde_json::Value::Null);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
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
