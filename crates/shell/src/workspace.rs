use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::empty::{Empty, EmptyContent, EmptyHeader, EmptyTitle};
use gpui_kit::component::sidebar::{
    Sidebar, SidebarCollapsible, SidebarGroup, SidebarHeader, SidebarMenu,
};
use gpui_kit::component::theme::Theme;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    AnyView, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _,
};
use runner_client::StoreEvent;
use runner_client::runner_list::RunnerList;
use settings_views::{OpenProjects, OpenProviders, project_settings, providers_settings};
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
    runners: Entity<RunnerList>,
    thread_list: Entity<ThreadList>,
    center: Center,
    focus_handle: FocusHandle,
    watched_runner: Option<Ulid>,
    connection_subscription: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Workspace {
        let runners = RunnerList::global(cx);
        let thread_list = cx.new(ThreadList::new);
        Theme::sync_system_appearance(Some(window), cx);
        let subscriptions = vec![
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
        let mut workspace = Workspace {
            runners,
            thread_list,
            center: Center::Empty,
            focus_handle,
            watched_runner: None,
            connection_subscription: None,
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
        self.center = Center::Empty;
        self.thread_list
            .update(cx, |list, cx| list.set_runner(active.clone(), cx));
        self.connection_subscription = active.map(|runner| {
            let store = runner.read(cx).store();
            cx.subscribe(&store, |_, _, event: &StoreEvent, cx| {
                if matches!(event, StoreEvent::ConnectionChanged) {
                    cx.notify();
                }
            })
        });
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

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.runners.read(cx).active();
        let has_runners = !self.runners.read(cx).runners().is_empty();
        let banner = active
            .as_ref()
            .and_then(|runner| connection_banner::render(&runner.read(cx).state(), runner.clone()));
        let workspace = self.focus_handle.clone();
        let new_thread = Button::new("new-thread")
            .ghost()
            .icon(IconName::Plus)
            .tooltip("New thread")
            .accessibility_label("New thread")
            .on_click(move |_, window, cx| workspace.dispatch_action(&NewThread, window, cx));
        let header = SidebarHeader::new()
            .when_some(active.as_ref(), |header, runner| {
                header.child(runner_switcher::render(
                    runner,
                    self.focus_handle.clone(),
                    cx,
                ))
            })
            .child(new_thread);

        h_flex()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::switch_runner))
            .on_action(cx.listener(Self::new_thread))
            .on_action(cx.listener(Self::open_runners))
            .on_action(cx.listener(Self::open_projects))
            .on_action(cx.listener(Self::open_providers))
            .on_action(cx.listener(Self::open_thread))
            .child(
                Sidebar::<SidebarGroup<SidebarMenu>>::new("sidebar")
                    .collapsible(SidebarCollapsible::None)
                    .header(header)
                    .children(self.thread_list.read(cx).groups(cx)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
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
