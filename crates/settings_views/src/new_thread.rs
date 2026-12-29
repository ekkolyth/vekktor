use composer::details_row::details_row;
use composer::{Composer, ComposerEvent, Draft, models};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::searchable_list::{
    SearchableListDelegate as _, SearchableListItem, SearchableVec,
};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::{Disableable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, Window, prelude::FluentBuilder as _, rems,
};
use protocol::{AttachmentId, ProjectId, ThreadId, Worktree, WorktreeChoice};
use runner_client::Runner;
use runner_client::commands::{CreateThreadCmd, RemoveWorktree};
use runner_client::runner_list::RunnerList;
use thread_list::OpenThread;

use crate::project_settings::{ProjectItem, project_items, project_list, setup_tag, worktree_list};

#[derive(Clone)]
struct WorktreeItem {
    label: SharedString,
    choice: WorktreeChoice,
    worktree: Option<Worktree>,
}

impl SearchableListItem for WorktreeItem {
    type Value = WorktreeChoice;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        h_flex()
            .gap_2()
            .child(self.label.clone())
            .when_some(self.worktree.as_ref(), |row, worktree| {
                row.child(setup_tag(worktree.setup_status))
            })
    }

    fn value(&self) -> &Self::Value {
        &self.choice
    }
}

type ProjectSelect = SelectState<SearchableVec<ProjectItem>>;
type WorktreeSelect = SelectState<SearchableVec<WorktreeItem>>;

pub struct NewThread {
    runner: Entity<Runner>,
    project_select: Entity<ProjectSelect>,
    worktree_select: Entity<WorktreeSelect>,
    composer: Entity<Composer>,
    /// The project list the Select shows, so store changes rebuild it only when it changed.
    projects: Vec<(ProjectId, String)>,
    project: Option<ProjectId>,
    /// The worktree list the Select shows, so store changes rebuild it only when it changed.
    worktrees: Vec<Worktree>,
    branches: Vec<String>,
    worktree: WorktreeChoice,
    /// A create is in flight, so its worktree must not be removed under it.
    creating: bool,
    _composer_subscription: Subscription,
    _subscriptions: Vec<Subscription>,
}

impl NewThread {
    pub fn new(runner: Entity<Runner>, window: &mut Window, cx: &mut Context<Self>) -> NewThread {
        let store = runner.read(cx).store();
        let runner_id = runner.read(cx).config().id;
        let projects = project_list(&runner, cx);
        let project = RunnerList::global(cx)
            .read(cx)
            .last_project(runner_id)
            .filter(|last| projects.iter().any(|(id, _)| id == last))
            .or_else(|| projects.first().map(|(id, _)| *id));
        let project_select = cx.new(|cx| {
            let items = project_items("Chats", &projects);
            let selected = items.position(&project);
            SelectState::new(items, selected, window, cx)
        });
        let worktree_select = cx.new(|cx| {
            let items = worktree_items(&[], &[]);
            let selected = items.position(&WorktreeChoice::New);
            SelectState::new(items, selected, window, cx)
        });
        let composer = new_composer(&runner, window, cx);
        let composer_subscription = cx.subscribe_in(&composer, window, Self::on_composer_event);
        let subscriptions = vec![
            cx.observe_in(&store, window, |this, _, window, cx| {
                this.sync_projects(window, cx);
                this.sync_worktrees(window, cx);
            }),
            cx.subscribe_in(
                &project_select,
                window,
                |this, _, event: &SelectEvent<SearchableVec<ProjectItem>>, window, cx| {
                    let SelectEvent::Confirm(Some(project)) = event else {
                        return;
                    };
                    this.select_project(*project, window, cx);
                },
            ),
            cx.subscribe(
                &worktree_select,
                |this, _, event: &SelectEvent<SearchableVec<WorktreeItem>>, cx| {
                    if let SelectEvent::Confirm(Some(choice)) = event {
                        this.worktree = choice.clone();
                        cx.notify();
                    }
                },
            ),
        ];
        let mut view = NewThread {
            runner,
            project_select,
            worktree_select,
            composer,
            projects,
            project: None,
            worktrees: Vec::new(),
            branches: vec![],
            worktree: WorktreeChoice::New,
            creating: false,
            _composer_subscription: composer_subscription,
            _subscriptions: subscriptions,
        };
        if project.is_some() {
            view.select_project(project, window, cx);
        }
        view
    }

    pub fn select_project(
        &mut self,
        project: Option<ProjectId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.project = project;
        self.branches.clear();
        self.worktree = WorktreeChoice::New;
        self.project_select.update(cx, |select, cx| {
            select.set_selected_value(&project, window, cx)
        });
        self.sync_worktrees(window, cx);
        self.set_worktrees(window, cx);
        self.worktree_select.update(cx, |select, cx| {
            select.set_selected_value(&WorktreeChoice::New, window, cx)
        });
        cx.notify();
    }

    fn load_branches(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.project else { return };
        let request = self.runner.update(cx, |runner, cx| {
            runner.send(runner_client::commands::GetBranches { project }, cx)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| {
                if this.project != Some(project) {
                    return;
                }
                match result {
                    Ok(branches) => {
                        this.branches = branches;
                        this.set_worktrees(window, cx);
                        if this.branches.is_empty() {
                            window.push_notification(
                                Notification::error("No branches yet. Use the main checkout."),
                                cx,
                            );
                        }
                    }
                    Err(error) => {
                        window.push_notification(Notification::error(error.user_message()), cx)
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    fn sync_projects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let projects = project_list(&self.runner, cx);
        if projects == self.projects {
            return;
        }
        self.projects = projects;
        let items = project_items("Chats", &self.projects);
        self.project_select
            .update(cx, |select, cx| select.set_items(items, window, cx));
        // a removed project falls back to Chats
        if let Some(project) = self.project
            && !self.projects.iter().any(|(id, _)| *id == project)
        {
            self.select_project(None, window, cx);
        }
    }

    fn sync_worktrees(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let worktrees = self
            .project
            .map(|project| worktree_list(&self.runner, project, cx))
            .unwrap_or_default();
        if worktrees == self.worktrees {
            return;
        }
        self.worktrees = worktrees;
        self.set_worktrees(window, cx);
    }

    fn set_worktrees(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = worktree_items(&self.worktrees, &self.branches);
        if items.position(&self.worktree).is_none() {
            self.worktree = WorktreeChoice::New;
        }
        let choice = self.worktree.clone();
        self.worktree_select.update(cx, |select, cx| {
            select.set_items(items, window, cx);
            select.set_selected_value(&choice, window, cx);
        });
        cx.notify();
    }

    fn remove_worktree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let WorktreeChoice::Existing(worktree_id) = self.worktree else {
            return;
        };
        let request = self.runner.update(cx, |runner, cx| {
            runner.send(RemoveWorktree::new(worktree_id), cx)
        });
        cx.spawn_in(window, async move |_, cx| {
            let result = request.await;
            // the daemon refuses while a turn or setup runs in the worktree; a removal
            // arrives as a worktree change in the store
            if let Err(error) = result {
                cx.update(|window, cx| {
                    window.push_notification(Notification::error(error.user_message()), cx)
                })
                .ok();
            }
        })
        .detach();
    }

    fn on_composer_event(
        &mut self,
        composer: &Entity<Composer>,
        event: &ComposerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ComposerEvent::Submit {
            content,
            model,
            attachment_ids,
            draft,
        } = event
        else {
            return;
        };
        self.create(
            composer.clone(),
            content.clone(),
            model.clone(),
            attachment_ids.clone(),
            draft.clone(),
            window,
            cx,
        );
    }

    fn create(
        &mut self,
        composer: Entity<Composer>,
        content: String,
        model: String,
        attachment_ids: Vec<AttachmentId>,
        draft: Draft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = composer.read(cx).thread_id();
        let project_id = self.project;
        let worktree = if project_id.is_some() {
            self.worktree.clone()
        } else {
            WorktreeChoice::New
        };
        let provider = composer.read(cx).selected_provider;
        let mut command = CreateThreadCmd::new(
            id,
            project_id,
            worktree,
            provider,
            model,
            content,
            attachment_ids,
        );
        command.body.model_options = composer.read(cx).model_options.clone();
        command.body.interaction_mode = composer.read(cx).interaction_mode;
        command.body.permission_mode = composer.read(cx).permission_mode();
        let request = self
            .runner
            .update(cx, |runner, cx| runner.send(command, cx));
        let runner_id = self.runner.read(cx).config().id;
        self.creating = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| {
                this.creating = false;
                cx.notify();
                match result {
                    Ok(_) => {
                        RunnerList::global(cx).update(cx, |list, cx| {
                            list.set_last_project(runner_id, project_id, cx)
                        });
                        window.dispatch_action(Box::new(OpenThread { thread_id: id }), cx);
                        this.replace_composer(window, cx);
                    }
                    Err(error) => {
                        window.push_notification(Notification::error(error.user_message()), cx);
                        // the composer cleared on submit; a failed create keeps the draft
                        composer.update(cx, |composer, cx| composer.restore(draft, window, cx));
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Each thread gets a new id, and attachments upload under the id they will belong to.
    fn replace_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.composer = new_composer(&self.runner, window, cx);
        self._composer_subscription =
            cx.subscribe_in(&self.composer, window, Self::on_composer_event);
        cx.notify();
    }
}

fn new_composer(runner: &Entity<Runner>, window: &mut Window, cx: &mut App) -> Entity<Composer> {
    let runner = runner.clone();
    cx.new(|cx| {
        Composer::new(
            runner,
            ThreadId::new(),
            None,
            models::default_model().into(),
            window,
            cx,
        )
    })
}

fn worktree_items(worktrees: &[Worktree], branches: &[String]) -> SearchableVec<WorktreeItem> {
    let new = WorktreeItem {
        label: "New worktree".into(),
        choice: WorktreeChoice::New,
        worktree: None,
    };
    SearchableVec::new(
        std::iter::once(new)
            .chain(std::iter::once(WorktreeItem {
                label: "Main checkout".into(),
                choice: WorktreeChoice::Main,
                worktree: None,
            }))
            .chain(branches.iter().map(|branch| WorktreeItem {
                label: format!("New from {branch}").into(),
                choice: WorktreeChoice::FromBranch(branch.clone()),
                worktree: None,
            }))
            .chain(
                worktrees
                    .iter()
                    .filter(|w| !w.is_main)
                    .map(|worktree| WorktreeItem {
                        label: worktree.name.clone().into(),
                        choice: WorktreeChoice::Existing(worktree.id),
                        worktree: Some(worktree.clone()),
                    }),
            )
            .collect::<Vec<_>>(),
    )
}

impl Render for NewThread {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let existing = matches!(self.worktree, WorktreeChoice::Existing(_));
        let selects = h_flex()
            .gap_2()
            .items_center()
            .child(
                Select::new(&self.project_select)
                    .id("new-thread-project")
                    .accessibility_label("Project"),
            )
            .when(self.project.is_some(), |row| {
                row.child(
                    Select::new(&self.worktree_select)
                        .id("new-thread-worktree")
                        .accessibility_label("Worktree"),
                )
                .child(
                    Button::new("load-branches")
                        .ghost()
                        .label("Load branches")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.load_branches(window, cx)),
                        ),
                )
                .child(
                    Button::new("new-thread-remove-worktree")
                        .ghost()
                        .label("Remove")
                        .disabled(!existing || self.creating)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.remove_worktree(window, cx)),
                        ),
                )
            });
        v_flex().size_full().items_center().justify_center().child(
            v_flex()
                .w_full()
                .max_w(rems(48.))
                .p_4()
                .gap_3()
                .child(self.composer.clone())
                .child(details_row(Some(selects.into_any_element()), None, cx)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::component::theme::{Theme, ThemeMode};
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AnyWindowHandle, TestAppContext};
    use runner_client::test_support::{
        FakeConnector, FakeDaemon, connect, sample, sample_value, sse_change,
    };
    use std::{cell::RefCell, rc::Rc, sync::Arc};

    struct Fixture {
        daemon: Arc<FakeDaemon>,
        window: AnyWindowHandle,
        view: Entity<NewThread>,
        input: gpui_kit::ElementId,
        opened: Rc<RefCell<Vec<ThreadId>>>,
        project: ProjectId,
        _dir: tempfile::TempDir,
        stream: futures::channel::mpsc::UnboundedSender<String>,
    }

    fn open(cx: &mut TestAppContext) -> Fixture {
        open_remembering(cx, false)
    }

    fn open_remembering(cx: &mut TestAppContext, remember_project: bool) -> Fixture {
        open_with(cx, remember_project, |_| {})
    }

    fn open_with(
        cx: &mut TestAppContext,
        remember_project: bool,
        edit: impl FnOnce(&mut serde_json::Value),
    ) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            composer::init(cx);
            crate::init(cx);
            runner_client::runner_list::RunnerList::init(
                dir.path().join("client.json"),
                Arc::new(|_| FakeConnector::never()),
                cx,
            );
        });
        let mut snapshot = sample_value("snapshot.json");
        let project: ProjectId =
            serde_json::from_value(snapshot["projects"][0]["id"].clone()).unwrap();
        edit(&mut snapshot);
        let daemon = FakeDaemon::paired_with(snapshot);
        daemon.respond("POST /api/threads", 204, serde_json::Value::Null);
        let stream = daemon.open_stream();
        let runner = connect(
            &daemon,
            FakeConnector::with(vec![Ok(4000)], vec!["p".into()]),
            cx,
        );
        if remember_project {
            cx.update(|cx| {
                let runner_id = runner.read(cx).config().id;
                RunnerList::global(cx).update(cx, |list, cx| {
                    list.set_last_project(runner_id, Some(project), cx)
                });
            });
        }
        let opened = Rc::new(RefCell::new(Vec::new()));
        cx.update(|cx| {
            let opened = opened.clone();
            cx.on_action(move |a: &OpenThread, _| opened.borrow_mut().push(a.thread_id));
        });
        let (window, view) = cx.update(|cx| {
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| NewThread::new(runner.clone(), window, cx))
            })
            .unwrap()
        });
        let input = view.read_with(cx, |view, cx| view.composer.read(cx).input_element_id());
        Fixture {
            daemon,
            window,
            view,
            input,
            opened,
            project,
            _dir: dir,
            stream,
        }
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

    fn created(fixture: &Fixture) -> protocol::CreateThread {
        let (_, _, body) = fixture
            .daemon
            .requests()
            .into_iter()
            .find(|r| r.0 == "POST /api/threads")
            .expect("create sent");
        serde_json::from_slice(&body).unwrap()
    }

    #[gpui_kit::test]
    fn a_project_thread_with_a_new_worktree_is_created_and_opened(cx: &mut TestAppContext) {
        let fixture = open(cx);
        cx.update_window(fixture.window, |_, window, cx| {
            fixture.view.update(cx, |view, cx| {
                view.select_project(Some(fixture.project), window, cx)
            });
            window.click(fixture.input.clone(), cx);
            window.input("Add a health check", cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        let body = created(&fixture);
        assert_eq!(body.project_id, Some(fixture.project));
        assert_eq!(body.worktree, protocol::WorktreeChoice::New);
        assert_eq!(body.provider, protocol::Provider::Claude);
        assert_eq!(body.content, "Add a health check");
        assert!(
            !fixture
                .daemon
                .requests()
                .iter()
                .any(|r| r.0.starts_with("GET /api/projects/")),
            "worktrees come from the store"
        );
        assert_eq!(*fixture.opened.borrow(), vec![body.id]);
        cx.update(|cx| {
            let list = runner_client::runner_list::RunnerList::global(cx).read(cx);
            assert_eq!(
                list.last_project(ulid::Ulid::nil()),
                Some(fixture.project),
                "last project is remembered"
            );
        });
        let next = fixture
            .view
            .read_with(cx, |view, cx| view.composer.read(cx).thread_id());
        assert_ne!(next, body.id, "the next thread gets a new id");
    }

    #[gpui_kit::test]
    fn a_refused_create_gives_back_the_draft_and_its_attachments(cx: &mut TestAppContext) {
        let fixture = open(cx);
        let mut error = sample_value("command-error.json");
        error["message"] = "Write a message first.".into();
        fixture.daemon.respond_once("POST /api/threads", 422, error);
        let composer = fixture.view.read_with(cx, |view, _| view.composer.clone());
        let thread = composer.read_with(cx, |c, _| c.thread_id());
        fixture.daemon.respond(
            &format!("POST /api/attachments?thread_id={}&name=notes.md", thread.0),
            201,
            sample_value("change-attachment.json")["row"]["row"].clone(),
        );
        let dir = tempfile::tempdir().unwrap();
        let notes = dir.path().join("notes.md");
        std::fs::write(&notes, b"# notes").unwrap();
        cx.update_window(fixture.window, |_, window, cx| {
            composer.update(cx, |c, cx| c.add_files(vec![notes.clone()], window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            window.click(fixture.input.clone(), cx);
            window.input("see attached", cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(created(&fixture).content, "see attached");
        assert!(fixture.opened.borrow().is_empty());
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find(fixture.input.clone()).value(),
                Some("see attached")
            );
        })
        .unwrap();
        assert_eq!(composer.read_with(cx, |c, _| c.attachment_count()), 1);
    }

    #[gpui_kit::test]
    fn a_chat_has_no_project_and_no_worktree_picker(cx: &mut TestAppContext) {
        let fixture = open(cx);
        cx.update_window(fixture.window, |_, window, cx| {
            fixture
                .view
                .update(cx, |view, cx| view.select_project(None, window, cx));
            window.render_frame(cx);
            assert!(
                window.try_find("new-thread-worktree").is_none(),
                "no worktree picker for Chats"
            );
            window.click(fixture.input.clone(), cx);
            window.input("What does this error mean?", cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(created(&fixture).project_id, None);
    }

    #[gpui_kit::test]
    fn without_projects_the_thread_starts_as_a_chat(cx: &mut TestAppContext) {
        let fixture = open_with(cx, false, |snapshot| {
            snapshot["projects"] = serde_json::json!([])
        });
        assert_eq!(fixture.view.read_with(cx, |view, _| view.project), None);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("new-thread-worktree").is_none());
            window.click(fixture.input.clone(), cx);
            window.input("Hello", cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(created(&fixture).project_id, None);
    }

    #[gpui_kit::test]
    fn switching_project_resets_the_worktree(cx: &mut TestAppContext) {
        let fixture = open_remembering(cx, true);
        let snapshot = sample_value("snapshot.json");
        let worktree: Worktree = serde_json::from_value(snapshot["worktrees"][0].clone()).unwrap();
        cx.update_window(fixture.window, |_, window, cx| {
            fixture.view.update(cx, |view, cx| {
                view.worktree = WorktreeChoice::Existing(worktree.id);
                view.select_project(None, window, cx);
                view.select_project(Some(fixture.project), window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        fixture.view.read_with(cx, |view, _| {
            assert_eq!(view.worktree, WorktreeChoice::New);
        });
    }

    #[gpui_kit::test]
    fn remove_shows_with_a_project_and_is_disabled_for_a_new_worktree(cx: &mut TestAppContext) {
        let fixture = open(cx);
        let snapshot = sample_value("snapshot.json");
        let worktree: Worktree = serde_json::from_value(snapshot["worktrees"][0].clone()).unwrap();
        let delete = format!("DELETE /api/worktrees/{}", worktree.id.0);
        fixture
            .daemon
            .respond(&delete, 204, serde_json::Value::Null);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            let remove = window.find("new-thread-remove-worktree");
            assert_eq!(remove.disabled(), Some(true));
            window.click("new-thread-remove-worktree", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(!fixture.daemon.requests().iter().any(|r| r.0 == delete));
        cx.update_window(fixture.window, |_, window, cx| {
            fixture.view.update(cx, |view, cx| {
                view.worktree = WorktreeChoice::Existing(worktree.id);
                cx.notify();
            });
            window.render_frame(cx);
            assert_ne!(
                window.find("new-thread-remove-worktree").disabled(),
                Some(true)
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_first_project_is_the_default_without_a_last_one(cx: &mut TestAppContext) {
        let fixture = open(cx);
        assert_eq!(
            fixture.view.read_with(cx, |view, _| view.project),
            Some(fixture.project)
        );
    }

    #[gpui_kit::test]
    fn the_selects_sit_below_the_composer(cx: &mut TestAppContext) {
        let fixture = open(cx);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            let selects_top = window.find("new-thread-project").bounds().top();
            let composer_bottom = window.find(fixture.input.clone()).bounds().bottom();
            assert!(selects_top > composer_bottom);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn an_existing_worktree_is_offered_with_remove_in_light_and_dark(cx: &mut TestAppContext) {
        let fixture = open(cx);
        let snapshot = sample_value("snapshot.json");
        let worktree: Worktree = serde_json::from_value(snapshot["worktrees"][0].clone()).unwrap();
        fixture.daemon.respond(
            &format!("DELETE /api/worktrees/{}", worktree.id.0),
            204,
            serde_json::Value::Null,
        );
        cx.update_window(fixture.window, |_, window, cx| {
            fixture.view.update(cx, |view, cx| {
                view.select_project(Some(fixture.project), window, cx)
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            fixture.view.read_with(cx, |view, _| view.worktrees.clone()),
            vec![worktree.clone()],
            "the snapshot's worktree is offered"
        );
        cx.update_window(fixture.window, |_, window, cx| {
            fixture.view.update(cx, |view, cx| {
                view.worktree = WorktreeChoice::Existing(worktree.id);
                cx.notify();
            });
            for mode in [ThemeMode::Dark, ThemeMode::Light] {
                Theme::change(mode, None, cx);
                window.render_frame(cx);
                assert!(window.try_find("new-thread-worktree").is_some());
            }
            window.click("new-thread-remove-worktree", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(
            fixture
                .daemon
                .requests()
                .iter()
                .any(|r| r.0 == format!("DELETE /api/worktrees/{}", worktree.id.0))
        );
    }

    #[gpui_kit::test]
    fn the_last_project_used_is_selected_on_open(cx: &mut TestAppContext) {
        let fixture = open_remembering(cx, true);
        assert_eq!(
            fixture.view.read_with(cx, |view, _| view.project),
            Some(fixture.project)
        );
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("new-thread-worktree").is_some());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_worktree_a_create_targets_cannot_be_removed_meanwhile(cx: &mut TestAppContext) {
        let fixture = open(cx);
        let snapshot = sample_value("snapshot.json");
        let worktree: Worktree = serde_json::from_value(snapshot["worktrees"][0].clone()).unwrap();
        let delete = format!("DELETE /api/worktrees/{}", worktree.id.0);
        fixture
            .daemon
            .respond(&delete, 204, serde_json::Value::Null);
        cx.update_window(fixture.window, |_, window, cx| {
            fixture.view.update(cx, |view, cx| {
                view.select_project(Some(fixture.project), window, cx);
                view.worktree = WorktreeChoice::Existing(worktree.id);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            window.click(fixture.input.clone(), cx);
            window.input("Fix the flaky test", cx);
            window.press("enter", cx);
        })
        .unwrap();
        // the submit event lands when the first update ends, before the create answers
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("new-thread-remove-worktree", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            created(&fixture).worktree,
            WorktreeChoice::Existing(worktree.id)
        );
        assert!(
            !fixture.daemon.requests().iter().any(|r| r.0 == delete),
            "Remove is disabled while the create is in flight"
        );
    }

    #[gpui_kit::test]
    fn worktree_changes_update_the_picker_live(cx: &mut TestAppContext) {
        let fixture = open(cx);
        let snapshot = sample_value("snapshot.json");
        let ready: Worktree = serde_json::from_value(snapshot["worktrees"][0].clone()).unwrap();
        cx.update_window(fixture.window, |_, window, cx| {
            fixture.view.update(cx, |view, cx| {
                view.select_project(Some(fixture.project), window, cx);
                view.worktree = WorktreeChoice::Existing(ready.id);
            });
        })
        .unwrap();
        cx.run_until_parked();

        let mut running = ready.clone();
        running.id = protocol::WorktreeId(ulid::Ulid::new());
        running.name = "EKK-T/02ab0000".into();
        running.setup_status = protocol::SetupStatus::Running;
        push_worktree(&fixture, 43, running.clone(), cx);
        let mut failed = running;
        failed.setup_status = protocol::SetupStatus::Failed;
        push_worktree(&fixture, 44, failed.clone(), cx);
        let statuses = fixture.view.read_with(cx, |view, _| {
            view.worktrees
                .iter()
                .map(|worktree| (worktree.id, worktree.setup_status))
                .collect::<Vec<_>>()
        });
        assert!(statuses.contains(&(failed.id, protocol::SetupStatus::Failed)));

        let mut removed = ready.clone();
        removed.removed_at = Some(jiff::Timestamp::from_second(1_800_000_000).unwrap());
        push_worktree(&fixture, 45, removed, cx);
        fixture.view.read_with(cx, |view, _| {
            assert!(
                view.worktrees
                    .iter()
                    .all(|worktree| worktree.id != ready.id)
            );
            assert_eq!(
                view.worktree,
                WorktreeChoice::New,
                "a removed worktree falls back to a new one"
            );
        });
        assert!(
            !fixture
                .daemon
                .requests()
                .iter()
                .any(|r| r.0.starts_with("GET /api/projects/"))
        );
    }
}
