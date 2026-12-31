use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::empty::{Empty, EmptyContent, EmptyHeader, EmptyTitle};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::sidebar::{
    Sidebar, SidebarCollapsible, SidebarGroup, SidebarHeader, SidebarToggleButton,
};
use gpui_kit::component::theme::Theme;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyView, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _,
    Subscription, TestSupportExt as _, Window, div, prelude::FluentBuilder as _, px,
};
use protocol::Provider;
use runner_client::runner_list::RunnerList;
use runner_client::{ConnectionState, Runner};
use settings_views::{OpenProjects, OpenProviders, project_settings, providers_settings};
use thread_list::thread_row::ThreadRows;
use thread_list::{OpenThread, ThreadList};
use thread_view::ThreadView;
use ulid::Ulid;

use crate::{
    NewThread, OpenRunners, SwitchRunner, connection_banner, runner_switcher, runners_dialog,
};

/// What fills the area right of the sidebar.
pub enum Center {
    Empty,
    NewThread(AnyView),
    Thread(AnyView),
}

pub struct Workspace {
    badge: usize,
    notices: Option<std::collections::HashSet<(Ulid, &'static str)>>,
    search: Entity<InputState>,
    search_task: Option<gpui_kit::Task<()>>,
    message_hits: std::collections::HashSet<protocol::ThreadId>,
    search_failed: bool,
    runners: Entity<RunnerList>,
    thread_list: Entity<ThreadList>,
    center: Center,
    focus_handle: FocusHandle,
    watched_runner: Option<Ulid>,
    connection_subscription: Option<Subscription>,
    sidebar_collapsed: bool,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Workspace {
        let runners = RunnerList::global(cx);
        let thread_list = cx.new(ThreadList::new);
        Theme::sync_system_appearance(Some(window), cx);
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search threads"));
        let subscriptions = vec![
            cx.subscribe(&search, |this, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.search_messages(cx);
                    cx.notify()
                }
            }),
            cx.observe(&thread_list, |_, _, cx| cx.notify()),
            cx.observe(&runners, |this, _, cx| {
                this.watch_active_runner(cx);
                cx.notify();
            }),
            cx.observe_window_appearance(window, |_, window, cx| {
                Theme::sync_system_appearance(Some(window), cx);
            }),
        ];
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        if !cfg!(debug_assertions) {
            crate::updates::check(window, cx);
        }
        let mut workspace = Workspace {
            badge: 0,
            notices: None,
            search,
            search_task: None,
            message_hits: Default::default(),
            search_failed: false,
            runners,
            thread_list,
            center: Center::Empty,
            focus_handle,
            watched_runner: None,
            connection_subscription: None,
            sidebar_collapsed: false,
            _subscriptions: subscriptions,
        };
        workspace.watch_active_runner(cx);
        workspace
    }

    /// Re-subscribes when the active runner changes, so the banner follows the runner on
    /// screen, and clears the center, which showed the previous runner's thread.
    fn watch_active_runner(&mut self, cx: &mut Context<Self>) {
        let active = self.runners.read(cx).active();
        let id = active.as_ref().map(|runner| runner.read(cx).config().id);
        if id == self.watched_runner {
            return;
        }
        self.watched_runner = id;
        self.search_messages(cx);
        self.notices = None;
        self.center = Center::Empty;
        self.thread_list
            .update(cx, |list, cx| list.set_runner(active.clone(), cx));
        self.connection_subscription = active.map(|runner| {
            let store = runner.read(cx).store();
            // the banner follows the connection, the header the providers' sign-in state
            cx.observe(&store, |_, _, cx| cx.notify())
        });
    }

    fn search_messages(&mut self, cx: &mut Context<Self>) {
        self.search_task = None;
        self.message_hits.clear();
        self.search_failed = false;
        let query = self.search.read(cx).value().trim().to_owned();
        let Some(runner) = self.runners.read(cx).active().filter(|_| !query.is_empty()) else {
            return;
        };
        self.search_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(180))
                .await;
            let task = runner.update(cx, |r, cx| {
                r.send(
                    runner_client::commands::SearchMessages(protocol::Search { query }),
                    cx,
                )
            });
            let hits = task.await;
            this.update(cx, |v, cx| {
                match hits {
                    Ok(ids) => v.message_hits.extend(ids),
                    Err(_) => v.search_failed = true,
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn switch_runner(&mut self, action: &SwitchRunner, _: &mut Window, cx: &mut Context<Self>) {
        self.runners
            .update(cx, |list, cx| list.set_active(action.id, cx));
    }

    fn open_thread(&mut self, action: &OpenThread, window: &mut Window, cx: &mut Context<Self>) {
        let Some(runner) = self.runners.read(cx).active() else {
            return;
        };
        let thread_id = action.thread_id;
        let view = cx.new(|cx| ThreadView::new(runner, thread_id, window, cx));
        self.center = Center::Thread(view.into());
        self.thread_list
            .update(cx, |list, cx| list.set_selected(Some(thread_id), cx));
        cx.notify();
    }

    fn new_thread(&mut self, _: &NewThread, window: &mut Window, cx: &mut Context<Self>) {
        let Some(runner) = self.runners.read(cx).active() else {
            return;
        };
        let view = cx.new(|cx| settings_views::NewThread::new(runner, window, cx));
        self.center = Center::NewThread(view.into());
        self.thread_list
            .update(cx, |list, cx| list.set_selected(None, cx));
        cx.notify();
    }

    fn open_runners(&mut self, _: &OpenRunners, window: &mut Window, cx: &mut Context<Self>) {
        runners_dialog::open(window, cx);
    }

    fn open_projects(&mut self, _: &OpenProjects, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(runner) = self.runners.read(cx).active() {
            project_settings::open(runner, window, cx);
        }
    }

    fn open_providers(&mut self, _: &OpenProviders, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(runner) = self.runners.read(cx).active() {
            providers_settings::open(runner, window, cx);
        }
    }

    fn notify_changes(
        &mut self,
        runner: &Entity<Runner>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use protocol::{Notify, TurnStatus};
        let store = runner.read(cx).store();
        let store = store.read(cx);
        if *store.connection() != ConnectionState::Connected {
            self.notices = None;
            self.update_badge(window, 0);
            return;
        }
        let prefs = self.runners.read(cx).alerts();
        let mut seen = std::collections::HashSet::new();
        let mut count = 0;
        for thread in store
            .threads()
            .filter(|thread| thread.archived_at.is_none())
        {
            let id = thread.id;
            let mut record = |key: Ulid, label: &'static str, input: bool| {
                if input {
                    count += 1;
                }
                seen.insert((key, label));
                if !self
                    .notices
                    .as_ref()
                    .is_some_and(|old| !old.contains(&(key, label)))
                    || (!input && prefs.only_needs_input)
                {
                    return;
                }
                if matches!(prefs.mode, Notify::Both | Notify::Sound) {
                    window.play_system_bell();
                }
                if matches!(prefs.mode, Notify::Both | Notify::System) {
                    let title = thread.title.clone();
                    cx.background_executor()
                        .spawn(async move {
                            if let Err(error) = notify_rust::Notification::new()
                                .appname("Vekktor")
                                .summary(label)
                                .body(&title)
                                .show()
                            {
                                tracing::warn!(%error,"could not show thread notification");
                            }
                        })
                        .detach();
                }
            };
            if let Some(turn) = store.latest_turn(id) {
                match turn.status {
                    TurnStatus::Completed => record(turn.id.0, "Turn finished", false),
                    TurnStatus::Failed => record(turn.id.0, "Turn failed", false),
                    _ => {}
                }
            }
            if let Some(q) = store.open_question(id) {
                record(q.id.0, "Question waiting", true);
            }
            if let Some(a) = store.open_approval(id) {
                record(a.id.0, "Approval waiting", true);
            }
            for s in store.pending_secrets(id) {
                record(s.id.0, "Secret requested", true);
            }
        }
        self.notices = Some(seen);
        self.update_badge(window, if prefs.mode == Notify::Off { 0 } else { count });
    }

    fn update_badge(&mut self, window: &mut Window, count: usize) {
        if count == self.badge {
            return;
        }
        self.badge = count;
        crate::badge::set(window, count);
        if count > 0 {
            window.set_window_title(&format!("({count}) Vekktor"));
        } else {
            window.set_window_title("Vekktor");
        }
    }

    fn render_center(&self, has_runners: bool) -> gpui_kit::AnyElement {
        match &self.center {
            Center::Empty if !has_runners => {
                let workspace = self.focus_handle.clone();
                Empty::new()
                    .size_full()
                    .header(
                        EmptyHeader::new().title(EmptyTitle::new().child("Add a runner to start.")),
                    )
                    .content(
                        EmptyContent::new().child(
                            Button::new("add-runner")
                                .primary()
                                .label("Add runner…")
                                .on_click(move |_, window, cx| {
                                    workspace.dispatch_action(&OpenRunners, window, cx)
                                }),
                        ),
                    )
                    .into_any_element()
            }
            Center::Empty => div().into_any_element(),
            Center::NewThread(view) | Center::Thread(view) => view.clone().into_any_element(),
        }
    }
}

/// Claude then Codex; `None` is "Checking status", for a runner that isn't connected or
/// hasn't sent the provider yet.
fn provider_states(runner: &Entity<Runner>, cx: &App) -> [(&'static str, Option<bool>); 2] {
    let runner = runner.read(cx);
    let connected = runner.state() == ConnectionState::Connected;
    let store = runner.store().read(cx);
    [(Provider::Claude, "Claude"), (Provider::Codex, "Codex")].map(|(provider, name)| {
        let signed_in = store.provider(provider).map(|status| status.signed_in);
        (name, signed_in.filter(|_| connected))
    })
}

fn providers_button(runner: &Entity<Runner>, workspace: FocusHandle, cx: &App) -> Button {
    let states = provider_states(runner, cx);
    let summary = states
        .iter()
        .map(|(name, signed_in)| {
            let status = match signed_in {
                None => "Checking status",
                Some(true) => "Signed in",
                Some(false) => "Signed out",
            };
            format!("{name}: {status}")
        })
        .collect::<Vec<_>>()
        .join(", ");
    let mut button = Button::new("providers")
        .ghost()
        .small()
        .tooltip(summary.clone())
        .accessibility_label(format!("Providers. {summary}"))
        .on_click(move |_, window, cx| workspace.dispatch_action(&OpenProviders, window, cx));
    for (name, signed_in) in states {
        let icon = if signed_in == Some(true) {
            IconName::CircleCheck
        } else {
            IconName::CircleMinus
        };
        button = button.child(
            h_flex()
                .gap_1()
                .child(Label::new(name))
                .child(Icon::new(icon).size_4()),
        );
    }
    button
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.runners.read(cx).active();
        if let Some(runner) = &active {
            self.notify_changes(runner, window, cx);
        } else {
            self.update_badge(window, 0);
        }
        let has_runners = !self.runners.read(cx).runners().is_empty();
        let banner = active
            .as_ref()
            .and_then(|runner| connection_banner::render(&runner.read(cx).state(), runner.clone()));
        let new_thread = {
            let workspace = self.focus_handle.clone();
            Button::new("new-thread")
                .ghost()
                .icon(IconName::Plus)
                .tooltip("New thread")
                .accessibility_label("New thread")
                .on_click(move |_, window, cx| workspace.dispatch_action(&NewThread, window, cx))
        };
        let header = SidebarHeader::new()
            .when(!self.sidebar_collapsed, |h| h.flex_col().items_start())
            .when_some(active.as_ref(), |header, runner| {
                header.child(runner_switcher::render(
                    runner,
                    self.focus_handle.clone(),
                    self.sidebar_collapsed,
                    cx,
                ))
            });
        let main_header = h_flex()
            .justify_between()
            .px_2()
            .py_1()
            .child(
                div().id("sidebar-toggle").test_support().child(
                    SidebarToggleButton::new()
                        .collapsed(self.sidebar_collapsed)
                        .accessibility_label("Toggle sidebar")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sidebar_collapsed = !this.sidebar_collapsed;
                            cx.notify();
                        })),
                ),
            )
            .child(
                h_flex()
                    .gap_1()
                    .when_some(active.as_ref(), |actions, runner| {
                        actions.child(providers_button(runner, self.focus_handle.clone(), cx))
                    })
                    .child(new_thread),
            );

        let query = self.search.read(cx).value();
        let header = header.when(!self.sidebar_collapsed && has_runners, |h| {
            use protocol::Notify;
            let prefs = self.runners.read(cx).alerts();
            h.child(Input::new(&self.search))
                .when(self.search_failed, |h| {
                    h.child(Label::new("Message search unavailable"))
                })
                .child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .gap_1()
                        .child(
                            Button::new("alerts")
                                .small()
                                .ghost()
                                .label(format!("Alerts · {:?}", prefs.mode))
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.runners.update(cx, |list, cx| {
                                        let mut prefs = list.alerts();
                                        prefs.mode = match prefs.mode {
                                            Notify::Off => Notify::System,
                                            Notify::System => Notify::Sound,
                                            Notify::Sound => Notify::Both,
                                            Notify::Both => Notify::Off,
                                        };
                                        list.set_alerts(prefs, cx);
                                    })
                                })),
                        )
                        .when(prefs.mode != Notify::Off, |row| {
                            row.child(
                                Button::new("alerts-input")
                                    .small()
                                    .ghost()
                                    .label(if prefs.only_needs_input {
                                        "Input only"
                                    } else {
                                        "All events"
                                    })
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        v.runners.update(cx, |list, cx| {
                                            let mut prefs = list.alerts();
                                            prefs.only_needs_input = !prefs.only_needs_input;
                                            list.set_alerts(prefs, cx);
                                        })
                                    })),
                            )
                        }),
                )
        });
        let sections_block = self
            .thread_list
            .read(cx)
            .sections_block(cx)
            .filter(|_| query.trim().is_empty());

        h_flex()
            .size_full()
            .track_focus(&self.focus_handle)
            .capture_key_down(
                cx.listener(|this, event: &gpui_kit::KeyDownEvent, window, cx| {
                    let key = &event.keystroke;
                    if matches!(key.key.as_str(), "f" | "j")
                        && (key.modifiers.platform || key.modifiers.control)
                        && let Center::Thread(view) = &this.center
                        && let Ok(thread) = view.clone().downcast::<ThreadView>()
                    {
                        thread.update(cx, |view, cx| {
                            if key.key == "j" {
                                view.toggle_terminal(window, cx)
                            } else {
                                view.open_find(window, cx)
                            }
                        });
                        cx.stop_propagation();
                    }
                }),
            )
            .on_action(cx.listener(Self::switch_runner))
            .on_action(cx.listener(Self::new_thread))
            .on_action(cx.listener(Self::open_runners))
            .on_action(cx.listener(Self::open_projects))
            .on_action(cx.listener(Self::open_providers))
            .on_action(cx.listener(Self::open_thread))
            .child(
                Sidebar::<SidebarGroup<ThreadRows>>::new("sidebar")
                    .w(px(272.))
                    .collapsible(SidebarCollapsible::Icon)
                    .collapsed(self.sidebar_collapsed)
                    .header(header)
                    .children(self.thread_list.read(cx).filtered_groups(
                        query.trim(),
                        &self.message_hits,
                        cx,
                    ))
                    .when_some(
                        sections_block.filter(|_| !self.sidebar_collapsed),
                        |sidebar, block| {
                            sidebar.footer(
                                v_flex()
                                    .id("sections-block")
                                    .test_support()
                                    .w_full()
                                    .max_h(window.viewport_size().height * 0.5)
                                    .overflow_y_scroll()
                                    .child(block),
                            )
                        },
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(main_header)
                    .when_some(banner, |center, banner| {
                        center.child(div().px_4().pt_4().child(banner))
                    })
                    .child(self.render_center(has_runners)),
            )
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use gpui_kit::base::test_support::texts;
    use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
    use gpui_kit::{Bounds, Point, TestAppContext, WindowBounds, WindowOptions, px, size};
    use runner_client::{ConnectionState, test_support::FakeConnector};

    /// Keep the returned TempDir alive for the test: `client.json` is written there.
    pub(crate) fn open(
        cx: &mut TestAppContext,
        runners: &[&str],
    ) -> (gpui_kit::AnyWindowHandle, tempfile::TempDir) {
        let (window, _, dir) = open_workspace(cx, runners);
        (window, dir)
    }

    fn open_workspace(
        cx: &mut TestAppContext,
        runners: &[&str],
    ) -> (
        gpui_kit::AnyWindowHandle,
        Entity<Workspace>,
        tempfile::TempDir,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let window = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            runner_client::runner_list::RunnerList::init(
                dir.path().join("client.json"),
                std::sync::Arc::new(|_| FakeConnector::never()),
                cx,
            );
            for name in runners {
                runner_client::runner_list::RunnerList::global(cx).update(cx, |list, cx| {
                    list.add(
                        runner_client::RunnerConfig {
                            id: ulid::Ulid::new(),
                            name: name.to_string(),
                            kind: runner_client::RunnerKind::Local,
                        },
                        cx,
                    );
                });
            }
            let bounds = Bounds {
                origin: Point::default(),
                size: size(px(1100.), px(700.)),
            };
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| Workspace::new(window, cx)),
            )
            .unwrap()
        });
        (window.0, window.1, dir)
    }

    fn painted(window: &gpui_kit::Window) -> Vec<String> {
        texts(window).iter().map(|t| t.text().to_string()).collect()
    }

    fn set_state(cx: &mut TestAppContext, state: ConnectionState) {
        cx.update(|cx| {
            let runner = runner_client::runner_list::RunnerList::global(cx)
                .read(cx)
                .active()
                .unwrap();
            runner.update(cx, |runner, cx| runner.set_state_for_test(state, cx));
        });
    }

    #[gpui_kit::test]
    fn banner_follows_connection_state(cx: &mut TestAppContext) {
        let (window, _dir) = open(cx, &["lab"]);
        set_state(cx, ConnectionState::Reconnecting { attempt: 2 });
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(painted(window).iter().any(|t| t == "Reconnecting…"));
        })
        .unwrap();
        set_state(cx, ConnectionState::Offline("Connection refused".into()));
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let text = painted(window);
            assert!(text.iter().any(|t| t == "Runner offline"));
            assert!(text.iter().any(|t| t.contains("Connection refused")));
        })
        .unwrap();
        set_state(cx, ConnectionState::Incompatible { daemon: 2 });
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(painted(window).iter().any(|t| t.contains("vktr update")));
            // After `vktr update` the user retries without restarting the app.
            window.click("connection-retry", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            let runner = runner_client::runner_list::RunnerList::global(cx)
                .read(cx)
                .active()
                .unwrap();
            assert!(
                matches!(runner.read(cx).state(), ConnectionState::Connecting),
                "retry restarts the connection loop"
            );
        });
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("connection-retry").is_none());
        })
        .unwrap();
        for mode in [
            gpui_kit::component::theme::ThemeMode::Dark,
            gpui_kit::component::theme::ThemeMode::Light,
        ] {
            cx.update(|cx| gpui_kit::component::theme::Theme::change(mode, None, cx));
            cx.update_window(window, |_, window, cx| window.render_frame(cx))
                .unwrap();
        }
    }

    #[gpui_kit::test]
    fn switcher_lists_runners_and_switches(cx: &mut TestAppContext) {
        let (window, _dir) = open(cx, &["here", "lab"]);
        cx.update_window(window, |_, window, cx| {
            window.click("runner-switcher", cx);
            let position = window.find_by_label("lab").bounds().center();
            gpui_kit::test::TestEventExt::pointer_down(
                window,
                position,
                gpui_kit::MouseButton::Left,
                cx,
            );
            gpui_kit::test::TestEventExt::pointer_up(
                window,
                position,
                gpui_kit::MouseButton::Left,
                cx,
            );
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            let list = runner_client::runner_list::RunnerList::global(cx).read(cx);
            assert_eq!(list.active().unwrap().read(cx).config().name, "lab");
        });
    }

    struct OpenThread;

    impl Render for OpenThread {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    fn show_thread(cx: &mut TestAppContext, workspace: &Entity<Workspace>) {
        cx.update(|cx| {
            let view = cx.new(|_| OpenThread).into();
            workspace.update(cx, |workspace, _| workspace.center = Center::Thread(view));
        });
    }

    fn shows_thread(cx: &mut TestAppContext, workspace: &Entity<Workspace>) -> bool {
        cx.update(|cx| matches!(workspace.read(cx).center, Center::Thread(_)))
    }

    #[gpui_kit::test]
    fn removing_the_active_runner_resets_the_center(cx: &mut TestAppContext) {
        let (_window, workspace, _dir) = open_workspace(cx, &["here", "lab"]);
        show_thread(cx, &workspace);
        cx.update(|cx| {
            let list = runner_client::runner_list::RunnerList::global(cx);
            let active = list.read(cx).active().unwrap().read(cx).config().id;
            list.update(cx, |list, cx| list.remove(active, cx));
        });
        cx.run_until_parked();
        assert!(!shows_thread(cx, &workspace));
    }

    #[gpui_kit::test]
    fn picking_the_active_runner_keeps_the_open_view(cx: &mut TestAppContext) {
        let (window, workspace, _dir) = open_workspace(cx, &["here", "lab"]);
        show_thread(cx, &workspace);
        let active = cx.update(|cx| {
            runner_client::runner_list::RunnerList::global(cx)
                .read(cx)
                .active()
                .unwrap()
                .read(cx)
                .config()
                .id
        });
        cx.update_window(window, |_, window, cx| {
            window.dispatch_action(Box::new(SwitchRunner { id: active }), cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(shows_thread(cx, &workspace));
    }

    #[gpui_kit::test]
    fn opening_a_thread_shows_it_in_the_center(cx: &mut TestAppContext) {
        let (window, workspace, _dir) = open_workspace(cx, &["lab"]);
        let thread_id = protocol::ThreadId(ulid::Ulid::new());
        cx.update_window(window, |_, window, cx| {
            window.dispatch_action(Box::new(thread_list::OpenThread { thread_id }), cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(shows_thread(cx, &workspace));
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            // the runner never connects, so the thread isn't in its store yet
            assert!(painted(window).iter().any(|t| t == "Loading..."));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn new_thread_action_shows_the_new_thread_view(cx: &mut TestAppContext) {
        let (window, workspace, _dir) = open_workspace(cx, &["lab"]);
        show_thread(cx, &workspace);
        cx.update_window(window, |_, window, cx| {
            window.dispatch_action(Box::new(NewThread), cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("new-thread-project").is_some());
        })
        .unwrap();
    }

    fn seed_store(cx: &mut TestAppContext, claude_signed_in: bool) {
        let mut snapshot: protocol::Snapshot = runner_client::test_support::sample("snapshot.json");
        snapshot.providers[0].signed_in = claude_signed_in;
        snapshot.providers[1].signed_in = false;
        seed_snapshot(cx, snapshot);
    }

    fn seed_snapshot(cx: &mut TestAppContext, snapshot: protocol::Snapshot) {
        cx.update(|cx| {
            let runner = runner_client::runner_list::RunnerList::global(cx)
                .read(cx)
                .active()
                .unwrap();
            runner.update(cx, |runner, cx| {
                runner.set_state_for_test(ConnectionState::Connected, cx)
            });
            let store = runner.read(cx).store();
            store.update(cx, |store, cx| store.apply_snapshot(snapshot, cx));
        });
    }

    #[gpui_kit::test]
    fn sections_block_sits_in_the_sidebar_footer(cx: &mut TestAppContext) {
        let (window, _dir) = open(cx, &["lab"]);
        let mut snapshot: protocol::Snapshot = runner_client::test_support::sample("snapshot.json");
        // the sample thread runs a turn, and waits on an open question and a secret
        snapshot.open_questions.clear();
        snapshot.pending_secrets.clear();
        let mut idle = snapshot.threads[0].clone();
        idle.id = protocol::ThreadId(ulid::Ulid::new());
        idle.title = "Idle thread".into();
        idle.project_id = None;
        idle.worktree_id = None;
        snapshot.threads.push(idle);
        seed_snapshot(cx, snapshot);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let idle = window.find_by_label("Idle thread").bounds();
            let header = window.find("section-Working").bounds();
            assert!(
                header.top() >= idle.bottom(),
                "{header:?} should sit below {idle:?}"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn sections_block_stops_at_half_the_window_and_leaves_the_groups_their_height(
        cx: &mut TestAppContext,
    ) {
        let (window, _dir) = open(cx, &["lab"]);
        let mut snapshot: protocol::Snapshot = runner_client::test_support::sample("snapshot.json");
        snapshot.open_questions.clear();
        snapshot.pending_secrets.clear();
        let mut idle = snapshot.threads[0].clone();
        idle.id = protocol::ThreadId(ulid::Ulid::new());
        idle.title = "Idle thread".into();
        idle.project_id = None;
        idle.worktree_id = None;
        for number in 0..30 {
            let mut archived = idle.clone();
            archived.id = protocol::ThreadId(ulid::Ulid::new());
            archived.title = format!("Archived {number}");
            archived.archived_at = Some("2026-12-01T00:00:00Z".parse().unwrap());
            snapshot.threads.push(archived);
        }
        snapshot.threads.push(idle);
        seed_snapshot(cx, snapshot);
        cx.update(|cx| {
            RunnerList::global(cx)
                .update(cx, |list, cx| list.set_section_open("Archived", true, cx))
        });
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let block = window.find("sections-block").bounds();
            let window_height = window.viewport_size().height;

            assert!(
                block.size.height <= window_height * 0.5 + px(1.),
                "{block:?} should stay within half of {window_height:?}"
            );
            let idle = window.find_by_label("Idle thread").bounds();
            assert!(
                idle.size.height > px(0.) && idle.bottom() <= block.top(),
                "{idle:?} should keep its height above {block:?}"
            );
        })
        .unwrap();
    }

    fn render_in_both_themes(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle) {
        for mode in [
            gpui_kit::component::theme::ThemeMode::Dark,
            gpui_kit::component::theme::ThemeMode::Light,
        ] {
            cx.update(|cx| gpui_kit::component::theme::Theme::change(mode, None, cx));
            cx.update_window(window, |_, window, cx| window.render_frame(cx))
                .unwrap();
        }
    }

    #[gpui_kit::test]
    fn header_shows_providers_and_new_thread(cx: &mut TestAppContext) {
        let (window, _dir) = open(cx, &["lab"]);
        seed_store(cx, true);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let text = painted(window);
            assert!(text.iter().any(|t| t == "Claude"), "{text:?}");
            assert!(text.iter().any(|t| t == "Codex"), "{text:?}");
            assert!(window.try_find("providers").is_some());
            assert!(window.try_find("new-thread").is_some());
            assert!(
                window
                    .try_find_by_label("Providers. Claude: Signed in, Codex: Signed out")
                    .is_some()
            );
        })
        .unwrap();
        render_in_both_themes(cx, window);
        cx.update_window(window, |_, window, cx| {
            window.click("providers", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find_by_label("Providers").is_some());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn providers_summary_reads_checking_status_until_the_runner_connects(cx: &mut TestAppContext) {
        let (window, _dir) = open(cx, &["lab"]);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window
                    .try_find_by_label("Providers. Claude: Checking status, Codex: Checking status")
                    .is_some()
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn runner_menu_has_no_providers_item(cx: &mut TestAppContext) {
        let (window, _dir) = open(cx, &["lab"]);
        cx.update_window(window, |_, window, cx| {
            window.click("runner-switcher", cx);
            assert!(window.try_find_by_label("Providers").is_none());
            assert!(window.try_find_by_label("Projects…").is_some());
            assert!(window.try_find_by_label("Runners…").is_some());
        })
        .unwrap();
    }

    /// The toggle is the first thing in the column right of the sidebar, so its left edge
    /// is the sidebar's width plus the header padding.
    fn toggle_x(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle) -> f32 {
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.find("sidebar-toggle").bounds().origin.x.as_f32()
        })
        .unwrap()
    }

    #[gpui_kit::test]
    fn sidebar_collapses_to_the_icon_rail(cx: &mut TestAppContext) {
        let (window, workspace, _dir) = open_workspace(cx, &["lab"]);
        seed_store(cx, true);
        let expanded = toggle_x(cx, window);
        assert!(expanded > 272., "expanded sidebar is 272px: {expanded}");
        cx.update_window(window, |_, window, cx| window.click("sidebar-toggle", cx))
            .unwrap();
        let collapsed = toggle_x(cx, window);
        cx.update(|cx| assert!(workspace.read(cx).sidebar_collapsed));
        assert!(
            (48. ..80.).contains(&collapsed),
            "collapsed sidebar is the 48px rail: {collapsed}"
        );
        cx.update_window(window, |_, window, cx| window.click("sidebar-toggle", cx))
            .unwrap();
        assert_eq!(toggle_x(cx, window), expanded);
        cx.update(|cx| assert!(!workspace.read(cx).sidebar_collapsed));
    }

    #[gpui_kit::test]
    fn clicking_the_labeled_toggle_button_collapses_the_sidebar(cx: &mut TestAppContext) {
        use gpui_kit::{MouseButton, test::TestEventExt as _};
        let (window, workspace, _dir) = open_workspace(cx, &["lab"]);
        seed_store(cx, true);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let center = window.find_by_label("Toggle sidebar").bounds().center();
            window.pointer_down(center, MouseButton::Left, cx);
            window.pointer_up(center, MouseButton::Left, cx);
        })
        .unwrap();
        cx.update(|cx| assert!(workspace.read(cx).sidebar_collapsed));
    }

    #[gpui_kit::test]
    fn the_rail_shows_the_runner_switcher_as_an_icon_that_fits(cx: &mut TestAppContext) {
        let (window, _, _dir) = open_workspace(cx, &["lab"]);
        seed_store(cx, true);
        let switcher_right = |cx: &mut TestAppContext| {
            cx.executor()
                .advance_clock(std::time::Duration::from_secs(1));
            cx.run_until_parked();
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                let bounds = window.find("runner-switcher").bounds();
                (bounds.origin.x + bounds.size.width).as_f32()
            })
            .unwrap()
        };
        let expanded = switcher_right(cx);
        cx.update_window(window, |_, window, cx| window.click("sidebar-toggle", cx))
            .unwrap();
        let collapsed = switcher_right(cx);
        assert!(
            expanded > 48.,
            "the named switcher reaches past the rail: {expanded}"
        );
        assert!(
            collapsed <= 48.,
            "the icon-only switcher fits the rail: {collapsed}"
        );
    }

    #[gpui_kit::test]
    fn no_runners_shows_the_add_runner_entry(cx: &mut TestAppContext) {
        let (window, _dir) = open(cx, &[]);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("add-runner").is_some());
        })
        .unwrap();
    }
}
