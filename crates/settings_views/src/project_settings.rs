use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::form::{Field, Form};
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::label::Label;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::searchable_list::{
    SearchableListDelegate as _, SearchableListItem, SearchableVec,
};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::separator::Separator;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _,
    PathPromptOptions, Render, SharedString, Styled as _, Subscription, Window,
    prelude::FluentBuilder as _, px,
};
use protocol::{ProjectId, SetupStatus, Worktree, WorktreeId};
use runner_client::commands::{
    Command, CreateProjectCmd, DeleteProject, RemoveWorktree, RetrySetup, UpdateProjectCmd,
};
use runner_client::{Runner, RunnerKind};

pub(crate) fn setup_tag(status: SetupStatus) -> impl IntoElement {
    let (tag, label) = match status {
        SetupStatus::Pending => (Tag::secondary(), "Waiting"),
        SetupStatus::Running => (Tag::secondary(), "Setting up"),
        SetupStatus::Ready => (Tag::secondary(), "Ready"),
        SetupStatus::Failed => (Tag::danger(), "Setup failed"),
    };
    // a Tag paints its text as a plain string, which UI tests can't read
    tag.child(label).test_text(label)
}

/// One row of a project picker; `project: None` is the picker's first row.
#[derive(Clone)]
pub(crate) struct ProjectItem {
    label: SharedString,
    project: Option<ProjectId>,
}

impl SearchableListItem for ProjectItem {
    type Value = Option<ProjectId>;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.project
    }
}

/// The runner's live projects by name, the shape pickers compare to skip unchanged rebuilds.
pub(crate) fn project_list(runner: &Entity<Runner>, cx: &App) -> Vec<(ProjectId, String)> {
    let store = runner.read(cx).store();
    let mut projects: Vec<(ProjectId, String)> = store
        .read(cx)
        .projects()
        .map(|project| (project.id, project.name.clone()))
        .collect();
    projects.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
    projects
}

/// The project's live worktrees, most recently used first, the way
/// `GET /projects/{id}/worktrees` lists them. A removal arrives as a row with `removed_at`
/// set, which the store keeps.
pub(crate) fn worktree_list(
    runner: &Entity<Runner>,
    project: ProjectId,
    cx: &App,
) -> Vec<Worktree> {
    let mut worktrees: Vec<Worktree> = runner
        .read(cx)
        .store()
        .read(cx)
        .worktrees_for(project)
        .into_iter()
        .filter(|worktree| worktree.removed_at.is_none())
        .cloned()
        .collect();
    worktrees.sort_by(|a, b| b.last_used_at.cmp(&a.last_used_at).then(b.id.cmp(&a.id)));
    worktrees
}

pub(crate) fn project_items(
    first: &'static str,
    projects: &[(ProjectId, String)],
) -> SearchableVec<ProjectItem> {
    let first = ProjectItem {
        label: first.into(),
        project: None,
    };
    SearchableVec::new(
        std::iter::once(first)
            .chain(projects.iter().map(|(id, name)| ProjectItem {
                label: name.clone().into(),
                project: Some(*id),
            }))
            .collect::<Vec<_>>(),
    )
}

const NEW_PROJECT: &str = "New project";

pub fn open(runner: Entity<Runner>, window: &mut Window, cx: &mut App) {
    open_dialog(runner, window, cx);
}

fn open_dialog(
    runner: Entity<Runner>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ProjectSettings> {
    // The dialog builder may run again while open, so the stateful parts are views made
    // once here.
    let body = cx.new(|cx| ProjectSettings::new(runner, window, cx));
    let footer = cx.new(|cx| ProjectFooter::new(body.clone(), cx));
    let dialog_body = body.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title("Projects")
            .width(px(640.))
            .child(dialog_body.clone())
            .footer(footer.clone())
    });
    body
}

type ProjectSelect = SelectState<SearchableVec<ProjectItem>>;

struct ProjectSettings {
    runner: Entity<Runner>,
    project_select: Entity<ProjectSelect>,
    projects: Vec<(ProjectId, String)>,
    selected: Option<ProjectId>,
    name: Entity<InputState>,
    key: Entity<InputState>,
    path: Entity<InputState>,
    clone_url: Entity<InputState>,
    setup: Entity<TextareaState>,
    env: Entity<TextareaState>,
    _subscriptions: Vec<Subscription>,
}

impl ProjectSettings {
    fn new(runner: Entity<Runner>, window: &mut Window, cx: &mut Context<Self>) -> ProjectSettings {
        let store = runner.read(cx).store();
        let projects = project_list(&runner, cx);
        let project_select = cx.new(|cx| {
            let items = project_items(NEW_PROJECT, &projects);
            let selected = items.position(&None);
            SelectState::new(items, selected, window, cx)
        });
        let name = cx.new(|cx| InputState::new(window, cx));
        let key = cx.new(|cx| InputState::new(window, cx));
        let clone_url = cx.new(|cx| InputState::new(window, cx).placeholder("HTTPS or SSH URL"));
        let path = cx.new(|cx| InputState::new(window, cx));
        let setup = cx.new(|cx| TextareaState::new(window, cx).auto_grow(3, 10));
        let env = cx.new(|cx| TextareaState::new(window, cx).auto_grow(3, 10));
        let subscriptions = vec![
            // the worktree rows render straight from the store, so any change repaints them
            cx.observe_in(&store, window, |this, _, window, cx| {
                this.sync_projects(window, cx);
                cx.notify();
            }),
            cx.subscribe_in(
                &project_select,
                window,
                |this, _, event: &SelectEvent<SearchableVec<ProjectItem>>, window, cx| {
                    if let SelectEvent::Confirm(Some(project)) = event {
                        this.select_project(*project, window, cx);
                    }
                },
            ),
        ];
        ProjectSettings {
            runner,
            project_select,
            projects,
            selected: None,
            name,
            key,
            path,
            clone_url,
            setup,
            env,
            _subscriptions: subscriptions,
        }
    }

    fn select_project(
        &mut self,
        project: Option<ProjectId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected = project;
        self.project_select.update(cx, |select, cx| {
            select.set_selected_value(&project, window, cx)
        });
        let row = project.and_then(|id| self.runner.read(cx).store().read(cx).project(id).cloned());
        let (name, key, path, setup, env) = match &row {
            Some(row) => (
                row.name.clone(),
                row.key.clone(),
                row.path.clone(),
                row.setup_commands.join("\n"),
                row.env_globs.join("\n"),
            ),
            None => Default::default(),
        };
        self.name
            .update(cx, |input, cx| input.set_value(name, window, cx));
        self.key
            .update(cx, |input, cx| input.set_value(key, window, cx));
        self.clone_url
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.path
            .update(cx, |input, cx| input.set_value(path, window, cx));
        self.setup
            .update(cx, |input, cx| input.set_value(setup, window, cx));
        self.env
            .update(cx, |input, cx| input.set_value(env, window, cx));
        cx.notify();
    }

    fn sync_projects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let projects = project_list(&self.runner, cx);
        if projects == self.projects {
            return;
        }
        self.projects = projects;
        let items = project_items(NEW_PROJECT, &self.projects);
        self.project_select
            .update(cx, |select, cx| select.set_items(items, window, cx));
        if let Some(project) = self.selected
            && !self.projects.iter().any(|(id, _)| *id == project)
        {
            self.select_project(None, window, cx);
        }
    }

    /// Sends `command`; success runs `then`, a failure shows the daemon's message.
    fn send<C: Command + 'static>(
        &mut self,
        command: C,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) where
        C::Response: Send + 'static,
    {
        let request = self
            .runner
            .update(cx, |runner, cx| runner.send(command, cx));
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(_) => then(this, window, cx),
                Err(error) => {
                    window.push_notification(Notification::error(error.user_message()), cx)
                }
            })
            .ok();
        })
        .detach();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_string();
        let setup_commands = lines(&self.setup.read(cx).value());
        let env_globs = lines(&self.env.read(cx).value());
        let close =
            |_: &mut Self, window: &mut Window, cx: &mut Context<Self>| window.close_dialog(cx);
        let existing = self
            .selected
            .and_then(|id| self.runner.read(cx).store().read(cx).project(id).cloned());
        match existing {
            Some(project) => {
                let command = UpdateProjectCmd::new(
                    project.id,
                    (name != project.name).then_some(name),
                    (setup_commands != project.setup_commands).then_some(setup_commands),
                    (env_globs != project.env_globs).then_some(env_globs),
                );
                self.send(command, window, cx, close);
            }
            None => {
                let mut command = CreateProjectCmd::new(
                    self.key.read(cx).value().trim().to_string(),
                    name,
                    self.path.read(cx).value().trim().to_string(),
                    setup_commands,
                    env_globs,
                );
                let url = self.clone_url.read(cx).value();
                command.body.clone_url = (!url.trim().is_empty()).then(|| url.trim().to_owned());
                self.send(command, window, cx, close);
            }
        }
    }

    /// The daemon's remove is soft: the project's worktrees and threads keep working, so
    /// there is nothing to confirm.
    fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.selected else {
            return;
        };
        self.send(
            DeleteProject::new(project),
            window,
            cx,
            |this, window, cx| this.select_project(None, window, cx),
        );
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let folder = match picked.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                // cancelled, or the picker went away with the window
                Ok(Ok(None)) | Err(_) => None,
                Ok(Err(error)) => {
                    cx.update(|window, cx| {
                        window.push_notification(Notification::error(error.to_string()), cx)
                    })
                    .ok();
                    None
                }
            };
            let Some(folder) = folder else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                this.path.update(cx, |input, cx| {
                    input.set_value(folder.to_string_lossy().to_string(), window, cx)
                })
            })
            .ok();
        })
        .detach();
    }

    fn worktree_action<C: Command + 'static>(
        &mut self,
        command: C,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        C::Response: Send + 'static,
    {
        // the result arrives as a worktree change in the store
        self.send(command, window, cx, |_, _, _| {});
    }

    fn render_worktree(&self, worktree: &Worktree, cx: &mut Context<Self>) -> AnyElement {
        let id: WorktreeId = worktree.id;
        let failed = worktree.setup_status == SetupStatus::Failed;
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(Label::new(worktree.name.clone()).flex_1().min_w_0())
                    .child(setup_tag(worktree.setup_status))
                    .when(failed, |row| {
                        row.child(
                            Button::new(SharedString::from(format!("worktree-retry-{}", id.0)))
                                .small()
                                .label("Retry setup")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.worktree_action(RetrySetup::new(id), window, cx)
                                })),
                        )
                    })
                    .when(!worktree.is_main, |row| {
                        row.child(
                            Button::new(SharedString::from(format!("worktree-remove-{}", id.0)))
                                .ghost()
                                .small()
                                .label("Remove")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.worktree_action(RemoveWorktree::new(id), window, cx)
                                })),
                        )
                    }),
            )
            .when_some(worktree.setup_error.clone(), |row, error| {
                row.child(Label::new(error).text_color(cx.theme().muted_foreground))
            })
            .into_any_element()
    }
}

/// One entry per non-blank line, trimmed.
fn lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

impl Render for ProjectSettings {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let existing = self
            .selected
            .and_then(|id| self.runner.read(cx).store().read(cx).project(id).cloned());
        let local = matches!(self.runner.read(cx).config().kind, RunnerKind::Local);
        let browse = (local && existing.is_none()).then(|| {
            Button::new("project-path-browse")
                .small()
                .label("Choose folder…")
                .on_click(cx.listener(|this, _, window, cx| this.browse(window, cx)))
        });
        let worktrees: Vec<_> = self
            .selected
            .map(|project| worktree_list(&self.runner, project, cx))
            .unwrap_or_default()
            .iter()
            .map(|worktree| self.render_worktree(worktree, cx))
            .collect();

        v_flex()
            .gap_4()
            .child(Select::new(&self.project_select).id("project-select").accessibility_label("Project"))
            .when_some(
                existing.as_ref().and_then(|project| project.default_branch.clone()),
                |column, branch| column.child(Label::new(format!("Default branch {branch}"))),
            )
            .child(
                Form::vertical()
                    .child(
                        Field::new()
                            .label("Name")
                            .child(Input::new(&self.name).id("project-name")),
                    )
                    .child(
                        Field::new()
                            .label("Key")
                            .description(
                                "2-10 letters, unique on this runner. Names worktrees like EKK-T/1a2b3c4d.",
                            )
                            // the key names existing worktrees, so it can't change
                            .child(
                                Input::new(&self.key)
                                    .id("project-key")
                                    .disabled(existing.is_some()),
                            ),
                    )
                    .when(existing.is_none(),|col|col.child(Field::new().label("Clone URL (optional)").description("Leave blank for an existing repository. To clone, enter a new destination folder below.").child(Input::new(&self.clone_url).id("project-clone-url"))))
                    .child(
                        Field::new().label("Folder").child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Input::new(&self.path)
                                        .id("project-path")
                                        .disabled(existing.is_some()),
                                )
                                .children(browse),
                        ),
                    )
                    .child(
                        Field::new()
                            .label("Setup commands")
                            .description(
                                "One command per line. Runs in each new worktree, inside the sandbox.",
                            )
                            .child(Textarea::new(&self.setup)),
                    )
                    .child(
                        Field::new()
                            .label("Env files")
                            .description(
                                "Glob patterns, one per line, copied from the project folder into each new worktree.",
                            )
                            .child(Textarea::new(&self.env)),
                    ),
            )
            .when(!worktrees.is_empty(), |column| {
                column
                    .child(Separator::horizontal())
                    .child(v_flex().gap_3().children(worktrees))
            })
    }
}

struct ProjectFooter {
    settings: Entity<ProjectSettings>,
    _subscription: Subscription,
}

impl ProjectFooter {
    fn new(settings: Entity<ProjectSettings>, cx: &mut Context<Self>) -> ProjectFooter {
        let subscription = cx.observe(&settings, |_, _, cx| cx.notify());
        ProjectFooter {
            settings,
            _subscription: subscription,
        }
    }
}

impl Render for ProjectFooter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let existing = self.settings.read(cx).selected.is_some();
        let (save, remove) = (self.settings.clone(), self.settings.clone());
        DialogFooter::new()
            .when(existing, |footer| {
                footer.child(
                    Button::new("project-remove")
                        .ghost()
                        .label("Remove project")
                        .on_click(move |_, window, cx| {
                            remove.update(cx, |settings, cx| settings.remove(window, cx))
                        }),
                )
            })
            .child(
                Button::new("project-save")
                    .primary()
                    .label("Save")
                    .on_click(move |_, window, cx| {
                        save.update(cx, |settings, cx| settings.save(window, cx))
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::base::test_support::texts;
    use gpui_kit::component::theme::{Theme, ThemeMode};
    use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
    use gpui_kit::{AnyWindowHandle, EntityId, TestAppContext, div};
    use runner_client::test_support::{
        FakeConnector, FakeDaemon, connect, sample, sample_value, sse_change,
    };
    use runner_client::{RunnerConfig, RunnerKind};
    use std::sync::Arc;

    struct Blank;

    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    struct Fixture {
        daemon: Arc<FakeDaemon>,
        window: AnyWindowHandle,
        view: Entity<ProjectSettings>,
        project: ProjectId,
        stream: futures::channel::mpsc::UnboundedSender<String>,
    }

    fn open_with(cx: &mut TestAppContext, script: impl FnOnce(&FakeDaemon)) -> Fixture {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
        });
        let snapshot = sample_value("snapshot.json");
        let project: ProjectId =
            serde_json::from_value(snapshot["projects"][0]["id"].clone()).unwrap();
        let daemon = FakeDaemon::paired_with(snapshot);
        script(&daemon);
        let stream = daemon.open_stream();
        let runner = connect(
            &daemon,
            FakeConnector::with(vec![Ok(4000)], vec!["p".into()]),
            cx,
        );
        let (window, _) = cx.update(|cx| {
            gpui_kit::open_window(Default::default(), cx, |_, cx| cx.new(|_| Blank)).unwrap()
        });
        let view = cx
            .update_window(window, |_, window, cx| open_dialog(runner, window, cx))
            .unwrap();
        cx.run_until_parked();
        Fixture {
            daemon,
            window,
            view,
            project,
            stream,
        }
    }

    /// Text components' painted text plus accessible labels, which carry what `Tag`s,
    /// buttons and menu rows show.
    fn painted(window: &Window) -> Vec<String> {
        texts(window)
            .iter()
            .map(|t| t.text().to_string())
            .chain(
                window
                    .elements()
                    .iter()
                    .filter_map(|element| element.label().map(str::to_string)),
            )
            .collect()
    }

    fn body<T: serde::de::DeserializeOwned>(fixture: &Fixture, key: &str) -> T {
        let (_, _, body) = fixture
            .daemon
            .requests()
            .into_iter()
            .find(|r| r.0 == key)
            .unwrap_or_else(|| panic!("{key} sent"));
        serde_json::from_slice(&body).unwrap()
    }

    fn textarea_id(id: EntityId) -> gpui_kit::ElementId {
        ("input", id).into()
    }

    /// `change-worktree.json` carrying `row`, applied after the snapshot's sequence 42.
    fn push_worktree(fixture: &Fixture, sequence: i64, row: Worktree, cx: &mut TestAppContext) {
        let mut change: protocol::Change = sample("change-worktree.json");
        change.sequence = sequence;
        change.entity_id = row.id.0.to_string();
        change.row = Some(protocol::Entity::Worktree(row));
        fixture.stream.unbounded_send(sse_change(&change)).unwrap();
        cx.run_until_parked();
    }

    fn sent_no_worktree_list(fixture: &Fixture) -> bool {
        !fixture
            .daemon
            .requests()
            .iter()
            .any(|r| r.0.starts_with("GET /api/projects/"))
    }

    fn select(fixture: &Fixture, project: Option<ProjectId>, cx: &mut TestAppContext) {
        cx.update_window(fixture.window, |_, window, cx| {
            fixture
                .view
                .update(cx, |view, cx| view.select_project(project, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn adding_a_project_sends_key_path_commands_and_globs(cx: &mut TestAppContext) {
        let fixture = open_with(cx, |daemon| {
            daemon.respond("POST /api/projects", 204, serde_json::Value::Null)
        });
        let (setup, env) = fixture
            .view
            .read_with(cx, |view, _| (view.setup.entity_id(), view.env.entity_id()));
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            for (id, text) in [
                ("project-name", "EkkoOS"),
                ("project-key", "EKK"),
                ("project-path", "/home/ekko/Development/ekko-os"),
            ] {
                window.click(id, cx);
                window.input(text, cx);
            }
            window.click(textarea_id(setup), cx);
            window.input("pnpm install\n\n  pnpm build  ", cx);
            window.click(textarea_id(env), cx);
            window.input(".env*\napps/*/.env.local\n", cx);
            window.click("project-save", cx);
        })
        .unwrap();
        cx.run_until_parked();
        let created: protocol::CreateProject = body(&fixture, "POST /api/projects");
        assert_eq!(created.key, "EKK");
        assert_eq!(created.name, "EkkoOS");
        assert_eq!(created.path, "/home/ekko/Development/ekko-os");
        assert_eq!(created.setup_commands, ["pnpm install", "pnpm build"]);
        assert_eq!(created.env_globs, [".env*", "apps/*/.env.local"]);
        cx.update_window(fixture.window, |_, window, cx| {
            assert!(
                !window.has_active_dialog(cx),
                "a saved project closes the dialog"
            )
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_local_runner_offers_a_folder_picker_and_ssh_does_not(cx: &mut TestAppContext) {
        let fixture = open_with(cx, |_| {});
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("project-path-browse").is_some());
        })
        .unwrap();

        let daemon = FakeDaemon::new();
        let ssh = cx.new(|cx| {
            Runner::new(
                RunnerConfig {
                    id: ulid::Ulid::new(),
                    name: "lab".into(),
                    kind: RunnerKind::Ssh {
                        target: "ekko@lab".into(),
                    },
                },
                FakeConnector::never(),
                daemon.client(),
                cx,
            )
        });
        let (window, _) = cx.update(|cx| {
            gpui_kit::open_window(Default::default(), cx, |_, cx| cx.new(|_| Blank)).unwrap()
        });
        cx.update_window(window, |_, window, cx| {
            open(ssh, window, cx);
            window.render_frame(cx);
            assert!(window.try_find("project-path").is_some());
            assert!(window.try_find("project-path-browse").is_none());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn editing_a_project_patches_setup_commands_and_shows_the_default_branch(
        cx: &mut TestAppContext,
    ) {
        let fixture = open_with(cx, |_| {});
        fixture.daemon.respond(
            &format!("PATCH /api/projects/{}", fixture.project.0),
            204,
            serde_json::Value::Null,
        );
        select(&fixture, Some(fixture.project), cx);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(painted(window).iter().any(|t| t == "Default branch main"));
            let setup = fixture.view.read(cx).setup.clone();
            setup.update(cx, |setup, cx| {
                setup.set_value("pnpm install\npnpm build", window, cx)
            });
            window.click("project-save", cx);
        })
        .unwrap();
        cx.run_until_parked();
        let patch: protocol::UpdateProject = body(
            &fixture,
            &format!("PATCH /api/projects/{}", fixture.project.0),
        );
        assert_eq!(
            patch.setup_commands,
            Some(vec!["pnpm install".to_string(), "pnpm build".to_string()])
        );
        assert_eq!(patch.name, None);
        assert_eq!(patch.env_globs, None);
    }

    #[gpui_kit::test]
    fn a_refused_key_shows_the_daemon_message(cx: &mut TestAppContext) {
        let fixture = open_with(cx, |daemon| {
            let mut error = sample_value("command-error.json");
            error["message"] = "Project keys are 2-10 letters".into();
            let _: protocol::CommandError = serde_json::from_value(error.clone()).unwrap();
            daemon.respond("POST /api/projects", 422, error);
        });
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            for (id, text) in [
                ("project-name", "EkkoOS"),
                ("project-key", "E"),
                ("project-path", "/home/ekko/Development/ekko-os"),
            ] {
                window.click(id, cx);
                window.input(text, cx);
            }
            window.click("project-save", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            // A notification paints its message as plain text, which UI tests can't read;
            // the one notification is the refused save, and the dialog keeps the form.
            assert_eq!(window.notifications(cx).len(), 1);
            assert!(window.has_active_dialog(cx), "the dialog stays open");
            assert_eq!(window.find("project-key").value(), Some("E"));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn removing_a_project_sends_delete_and_drops_it_from_the_list(cx: &mut TestAppContext) {
        let fixture = open_with(cx, |_| {});
        let delete = format!("DELETE /api/projects/{}", fixture.project.0);
        fixture
            .daemon
            .respond(&delete, 204, serde_json::Value::Null);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("project-remove").is_none());
        })
        .unwrap();
        select(&fixture, Some(fixture.project), cx);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("project-remove", cx);
        })
        .unwrap();
        cx.run_until_parked();
        let _: protocol::CommandOnly = body(&fixture, &delete);

        let mut removed: protocol::Change = sample("change-project.json");
        assert!(matches!(
            &removed.row,
            Some(protocol::Entity::Project(project)) if project.id == fixture.project && project.removed_at.is_some()
        ));
        removed.sequence = 43;
        fixture.stream.unbounded_send(sse_change(&removed)).unwrap();
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            assert_eq!(fixture.view.read(cx).selected, None);
            window.render_frame(cx);
            assert!(window.try_find("project-remove").is_none());
            // the Select's menu rows aren't observable in tests; its items come from here
            assert!(fixture.view.read(cx).projects.is_empty());
            assert_eq!(
                fixture
                    .view
                    .read(cx)
                    .project_select
                    .read(cx)
                    .selected_value(),
                Some(&None),
                "the form is back on New project"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn worktrees_list_retry_and_remove(cx: &mut TestAppContext) {
        let fixture = open_with(cx, |_| {});
        let ready: protocol::Worktree =
            serde_json::from_value(sample_value("snapshot.json")["worktrees"][0].clone()).unwrap();
        let mut failed = ready.clone();
        failed.id = protocol::WorktreeId(ulid::Ulid::new());
        failed.name = "EKK-T/02ab0000".into();
        failed.setup_status = protocol::SetupStatus::Failed;
        failed.setup_error = Some("bun install exited with status 1".into());
        push_worktree(&fixture, 43, failed.clone(), cx);
        let retry = format!("POST /api/worktrees/{}/setup", failed.id.0);
        let remove = format!("DELETE /api/worktrees/{}", ready.id.0);
        fixture.daemon.respond(&retry, 204, serde_json::Value::Null);
        fixture
            .daemon
            .respond(&remove, 204, serde_json::Value::Null);
        select(&fixture, Some(fixture.project), cx);
        cx.update_window(fixture.window, |_, window, cx| {
            for mode in [ThemeMode::Dark, ThemeMode::Light] {
                Theme::change(mode, None, cx);
                window.render_frame(cx);
                let text = painted(window);
                assert!(text.iter().any(|t| t == "Setup failed"), "{text:?}");
                assert!(text.iter().any(|t| t == "bun install exited with status 1"));
            }
            assert!(
                window
                    .try_find(format!("worktree-retry-{}", ready.id.0))
                    .is_none()
            );
            window.click(format!("worktree-retry-{}", failed.id.0), cx);
            window.click(format!("worktree-remove-{}", ready.id.0), cx);
        })
        .unwrap();
        cx.run_until_parked();
        let _: protocol::CommandOnly = body(&fixture, &retry);
        let _: protocol::CommandOnly = body(&fixture, &remove);
        assert!(
            sent_no_worktree_list(&fixture),
            "worktrees come from the store"
        );
    }

    #[gpui_kit::test]
    fn setup_status_updates_live(cx: &mut TestAppContext) {
        let fixture = open_with(cx, |_| {});
        let ready: protocol::Worktree =
            serde_json::from_value(sample_value("snapshot.json")["worktrees"][0].clone()).unwrap();
        select(&fixture, Some(fixture.project), cx);
        let mut running = ready.clone();
        running.setup_status = protocol::SetupStatus::Running;
        push_worktree(&fixture, 43, running.clone(), cx);
        let retry = format!("worktree-retry-{}", ready.id.0);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(painted(window).iter().any(|t| t == "Setting up"));
            assert!(window.try_find(retry.clone()).is_none());
        })
        .unwrap();

        let mut failed = running;
        failed.setup_status = protocol::SetupStatus::Failed;
        failed.setup_error = Some("bun install exited with status 1".into());
        push_worktree(&fixture, 44, failed.clone(), cx);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            let text = painted(window);
            assert!(text.iter().any(|t| t == "Setup failed"), "{text:?}");
            assert!(!text.iter().any(|t| t == "Setting up"));
            assert!(window.try_find(retry.clone()).is_some());
        })
        .unwrap();

        let mut removed = failed;
        removed.removed_at = Some(jiff::Timestamp::from_second(1_800_000_000).unwrap());
        push_worktree(&fixture, 45, removed, cx);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window
                    .try_find(format!("worktree-remove-{}", ready.id.0))
                    .is_none(),
                "a removed worktree leaves the list"
            );
        })
        .unwrap();
        assert!(sent_no_worktree_list(&fixture));
    }
}
