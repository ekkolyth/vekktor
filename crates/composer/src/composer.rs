mod attachments;
pub mod checklist_panel;
pub mod details_row;
pub mod models;
pub mod provider_logo;
pub mod queue_panel;
pub mod skills;

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, InputEvent, RopeExt as _};
use gpui_kit::component::searchable_list::{SearchableGroup, SearchableListItem, SearchableVec};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::{IndexPath, h_flex, v_flex};
use gpui_kit::{
    App, AppContext as _, Context, ElementId, Entity, EventEmitter, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, Window,
    prelude::FluentBuilder as _,
};
use protocol::{AttachmentId, Provider, ThreadId};
use runner_client::Runner;

pub use crate::checklist_panel::ChecklistPanel;
pub use crate::queue_panel::QueuePanel;

use crate::attachments::PendingAttachment;
use crate::models::PROVIDER_NAMES;
use crate::skills::SkillCompletions;

pub fn init(_: &mut App) {}

#[derive(Clone, Debug)]
pub enum ComposerEvent {
    Submit {
        content: String,
        model: String,
        attachment_ids: Vec<AttachmentId>,
        /// Handed back to `Composer::restore` when the send fails.
        draft: Draft,
    },
    Stop,
}

/// The submitted text and attachment chips. A send the daemon answers with an error rolls
/// back there, so the staged attachment ids stay valid to send again. A transport failure
/// after the daemon committed leaves them claimed, and the resend is refused as missing.
#[derive(Clone, Debug)]
pub struct Draft {
    content: String,
    attachments: Vec<PendingAttachment>,
}

#[derive(Clone)]
struct ModelItem {
    id: &'static str,
    label: SharedString,
}

impl SearchableListItem for ModelItem {
    type Value = &'static str;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.id
    }
}

type ModelSelect = SelectState<SearchableVec<SearchableGroup<ModelItem>>>;

/// At most this many rows before the editor scrolls.
const MAX_ROWS: usize = 8;

pub struct Composer {
    runner: Entity<Runner>,
    thread_id: ThreadId,
    input: Entity<EditorState>,
    model_select: Entity<ModelSelect>,
    model: String,
    attachments: Vec<PendingAttachment>,
    /// Files of `add_files` batches still being sized, so two quick batches can't pass the
    /// limit together.
    reserved: usize,
    next_key: u64,
    /// Numbers the names of pasted images.
    pasted: usize,
    running: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ComposerEvent> for Composer {}

impl Composer {
    /// `thread_id` scopes attachment uploads; a new thread passes the id it will create.
    /// `provider_lock` limits the models (and skills) to the thread's provider.
    pub fn new(
        runner: Entity<Runner>,
        thread_id: ThreadId,
        provider_lock: Option<Provider>,
        model: String,
        window: &mut Window,
        cx: &mut Context<Composer>,
    ) -> Composer {
        let completions = Rc::new(SkillCompletions::new(runner.clone(), provider_lock));
        let input = cx.new(|cx| {
            let mut state = EditorState::new(window, cx).placeholder("Type a message...");
            // a message box has no gutter
            state.set_line_number(false, window, cx);
            state.set_submit_on_enter(true, cx);
            state.lsp_mut().completion_provider = Some(completions);
            state
        });
        let providers: Vec<(Provider, &str)> = PROVIDER_NAMES
            .into_iter()
            .filter(|(provider, _)| provider_lock.is_none_or(|lock| lock == *provider))
            .collect();
        let selected = providers
            .iter()
            .enumerate()
            .find_map(|(section, (provider, _))| {
                models::models(*provider)
                    .iter()
                    .position(|candidate| candidate.id == model)
                    .map(|row| IndexPath::new(row).section(section))
            });
        let groups = SearchableVec::new(
            providers
                .into_iter()
                .map(|(provider, name)| {
                    SearchableGroup::new(name).items(models::models(provider).iter().map(|model| {
                        ModelItem {
                            id: model.id,
                            label: model.label.into(),
                        }
                    }))
                })
                .collect::<Vec<_>>(),
        );
        let model_select = cx.new(|cx| SelectState::new(groups, selected, window, cx));
        let subscriptions = vec![
            cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
                match event {
                    InputEvent::PressEnter { shift: false, .. } => this.submit(window, cx),
                    // the editor grows with its lines
                    InputEvent::Change => cx.notify(),
                    _ => {}
                }
            }),
            cx.subscribe(
                &model_select,
                |this, _, event: &SelectEvent<SearchableVec<SearchableGroup<ModelItem>>>, cx| {
                    if let SelectEvent::Confirm(Some(id)) = event {
                        this.model = id.to_string();
                        cx.notify();
                    }
                },
            ),
        ];
        Composer {
            runner,
            thread_id,
            input,
            model_select,
            model,
            attachments: Vec::new(),
            reserved: 0,
            next_key: 0,
            pasted: 0,
            running: false,
            _subscriptions: subscriptions,
        }
    }

    pub fn set_running(&mut self, running: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.running == running {
            return;
        }
        self.running = running;
        let placeholder = if running {
            "Queue a message..."
        } else {
            "Type a message..."
        };
        self.input.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx)
        });
        cx.notify();
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn thread_id(&self) -> ThreadId {
        self.thread_id
    }

    /// Puts a draft back after a failed send. The text comes back only into an empty
    /// input, so a message typed while the send was in flight is kept.
    pub fn restore(&mut self, draft: Draft, window: &mut Window, cx: &mut Context<Self>) {
        if self.input.read(cx).value().is_empty() {
            self.input
                .update(cx, |input, cx| input.set_value(draft.content, window, cx));
        }
        self.attachments.splice(0..0, draft.attachments);
        cx.notify();
    }

    /// The editor's own id; `Editor` takes none of ours.
    pub fn input_element_id(&self) -> ElementId {
        ("input", self.input.entity_id()).into()
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let content = self.input.read(cx).value().trim().to_string();
        // the daemon refuses a message without text, attachments or not
        if content.is_empty() {
            return;
        }
        // a failed file stays until it's removed, so the message never goes out without it
        if self
            .attachments
            .iter()
            .any(|attachment| attachment.status.is_in_progress() || attachment.status.is_failed())
        {
            return;
        }
        let attachment_ids = self
            .attachments
            .iter()
            .filter_map(|attachment| attachment.id)
            .collect();
        let draft = Draft {
            content: content.clone(),
            attachments: std::mem::take(&mut self.attachments),
        };
        cx.emit(ComposerEvent::Submit {
            content,
            model: self.model.clone(),
            attachment_ids,
            draft,
        });
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let input = self.input.read(cx);
        let rows = input.text().lines_len().clamp(1, MAX_ROWS);
        let empty = input.value().is_empty();
        let paste_target = entity.clone();
        let editor = Editor::new(&self.input)
            .h(window.line_height() * rows as f32)
            .on_paste(move |item, window, cx| {
                paste_target.update(cx, |composer, cx| composer.paste(item, window, cx))
            });
        let attach_target = entity.clone();
        let attach = Button::new("composer-attach")
            .ghost()
            .icon(IconName::Paperclip)
            .tooltip("Attach files")
            .on_click(move |_, window, cx| {
                attach_target.update(cx, |composer, cx| composer.pick_files(window, cx))
            });
        let action = if self.running && empty {
            Button::new("composer-stop")
                .icon(IconName::Square)
                .tooltip("Stop replying")
                .on_click(cx.listener(|_, _, _, cx| cx.emit(ComposerEvent::Stop)))
        } else {
            Button::new("composer-send")
                .primary()
                .icon(IconName::ArrowUp)
                .tooltip("Send message")
                .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)))
        };
        v_flex()
            .gap_2()
            .when(!self.attachments.is_empty(), |column| {
                column.child(attachments::render(self, &entity))
            })
            .child(editor)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Select::new(&self.model_select)
                                    .id("composer-model")
                                    .disabled(self.running),
                            )
                            .child(attach),
                    )
                    .child(action),
            )
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use gpui_kit::base::test_support::texts;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AnyWindowHandle, TestAppContext};
    use runner_client::test_support::{FakeConnector, FakeDaemon, connect, sample_value};
    use std::{cell::RefCell, rc::Rc};

    /// A view on a connected runner whose daemon serves `snapshot`.
    pub(crate) struct Harness<V: 'static> {
        pub window: AnyWindowHandle,
        pub view: Entity<V>,
        pub daemon: std::sync::Arc<FakeDaemon>,
        pub runner: Entity<Runner>,
        /// Dropping the change stream drops the connection.
        pub stream: futures::channel::mpsc::UnboundedSender<String>,
    }

    pub(crate) fn open_view<V: Render + 'static>(
        cx: &mut TestAppContext,
        snapshot: serde_json::Value,
        script: impl FnOnce(&FakeDaemon),
        build: impl FnOnce(Entity<Runner>, &mut Window, &mut Context<V>) -> V,
    ) -> Harness<V> {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
        });
        let daemon = FakeDaemon::paired_with(snapshot);
        script(&daemon);
        let stream = daemon.open_stream();
        let runner = connect(
            &daemon,
            FakeConnector::with(vec![Ok(4000)], vec!["p".into()]),
            cx,
        );
        let (window, view) = cx.update(|cx| {
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| build(runner.clone(), window, cx))
            })
            .unwrap()
        });
        Harness {
            window,
            view,
            daemon,
            runner,
            stream,
        }
    }

    pub(crate) struct Fixture {
        pub window: AnyWindowHandle,
        pub composer: Entity<Composer>,
        pub input: gpui_kit::ElementId,
        pub events: Rc<RefCell<Vec<ComposerEvent>>>,
        pub daemon: std::sync::Arc<FakeDaemon>,
        _stream: futures::channel::mpsc::UnboundedSender<String>,
    }

    pub(crate) fn open_composer(
        cx: &mut TestAppContext,
        provider_lock: Option<protocol::Provider>,
    ) -> Fixture {
        let harness = open_view(
            cx,
            sample_value("snapshot.json"),
            |_| {},
            |runner, window, cx| {
                Composer::new(
                    runner,
                    protocol::ThreadId::new(),
                    provider_lock,
                    "claude-opus-5-5".into(),
                    window,
                    cx,
                )
            },
        );
        let events = Rc::new(RefCell::new(Vec::new()));
        let sink = events.clone();
        cx.update(|cx| {
            cx.subscribe(&harness.view, move |_, event: &ComposerEvent, _| {
                sink.borrow_mut().push(event.clone())
            })
            .detach()
        });
        let input = harness.view.read_with(cx, |c, _| c.input_element_id());
        Fixture {
            window: harness.window,
            composer: harness.view,
            input,
            events,
            daemon: harness.daemon,
            _stream: harness.stream,
        }
    }

    pub(crate) fn painted(window: &gpui_kit::Window) -> Vec<String> {
        texts(window).iter().map(|t| t.text().to_string()).collect()
    }

    #[gpui_kit::test]
    fn enter_submits_trimmed_text_and_clears(cx: &mut TestAppContext) {
        let fixture = open_composer(cx, Some(protocol::Provider::Claude));
        cx.update_window(fixture.window, |_, window, cx| {
            window.click(fixture.input.clone(), cx);
            window.press("enter", cx); // empty: nothing
            window.input("  fix the build  ", cx);
            window.press("enter", cx);
        })
        .unwrap();
        // the submit runs when the editor's event is delivered, after the key press
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find(fixture.input.clone()).value(), Some(""));
        })
        .unwrap();
        let events = fixture.events.borrow();
        assert_eq!(events.len(), 1);
        assert!(
            matches!(&events[0], ComposerEvent::Submit { content, model, attachment_ids, .. } if content == "fix the build" && model == "claude-opus-5-5" && attachment_ids.is_empty())
        );
    }

    #[gpui_kit::test]
    fn attachments_without_text_are_not_sent(cx: &mut TestAppContext) {
        let fixture = open_composer(cx, Some(protocol::Provider::Claude));
        let _dir = attach_notes(&fixture, cx);
        cx.update_window(fixture.window, |_, window, cx| {
            window.click(fixture.input.clone(), cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(
            fixture.events.borrow().is_empty(),
            "the daemon refuses empty content"
        );
        assert_eq!(
            fixture.composer.read_with(cx, |c, _| c.attachment_count()),
            1
        );
    }

    #[gpui_kit::test]
    fn restore_keeps_text_typed_since_the_send(cx: &mut TestAppContext) {
        let fixture = open_composer(cx, Some(protocol::Provider::Claude));
        let _dir = attach_notes(&fixture, cx);
        cx.update_window(fixture.window, |_, window, cx| {
            window.click(fixture.input.clone(), cx);
            window.input("first", cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        let Some(ComposerEvent::Submit { draft, .. }) = fixture.events.borrow().first().cloned()
        else {
            panic!("the first message was submitted");
        };
        cx.update_window(fixture.window, |_, window, cx| {
            window.input("second", cx);
            fixture
                .composer
                .update(cx, |c, cx| c.restore(draft, window, cx));
            window.render_frame(cx);
            assert_eq!(window.find(fixture.input.clone()).value(), Some("second"));
        })
        .unwrap();
        assert_eq!(
            fixture.composer.read_with(cx, |c, _| c.attachment_count()),
            1
        );
    }

    /// Uploads `notes.md` into the composer; the returned dir keeps the file alive.
    pub(crate) fn attach_notes(fixture: &Fixture, cx: &mut TestAppContext) -> tempfile::TempDir {
        let attachment = runner_client::test_support::sample_value("change-attachment.json")["row"]
            ["row"]
            .clone();
        let thread = fixture.composer.read_with(cx, |c, _| c.thread_id());
        fixture.daemon.respond(
            &format!("POST /api/attachments?thread_id={}&name=notes.md", thread.0),
            201,
            attachment,
        );
        let dir = tempfile::tempdir().unwrap();
        let notes = dir.path().join("notes.md");
        std::fs::write(&notes, b"# notes").unwrap();
        cx.update_window(fixture.window, |_, window, cx| {
            fixture
                .composer
                .update(cx, |c, cx| c.add_files(vec![notes.clone()], window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        dir
    }

    #[gpui_kit::test]
    fn running_switches_placeholder_and_offers_stop(cx: &mut TestAppContext) {
        let fixture = open_composer(cx, Some(protocol::Provider::Claude));
        cx.update_window(fixture.window, |_, window, cx| {
            fixture
                .composer
                .update(cx, |c, cx| c.set_running(true, window, cx));
            window.render_frame(cx);
            assert_eq!(
                window.find(fixture.input.clone()).placeholder(),
                Some("Queue a message...")
            );
            assert_eq!(window.find("composer-model").disabled(), Some(true));
            window.click("composer-stop", cx);
        })
        .unwrap();
        assert!(matches!(fixture.events.borrow()[0], ComposerEvent::Stop));
    }
}
