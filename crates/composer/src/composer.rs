mod attachments;
pub mod checklist_panel;
pub mod details_row;
mod list_continuation;
pub mod models;
pub mod provider_logo;
pub mod queue_panel;
pub mod skills;

use gpui_kit::assets::IconName;
use gpui_kit::base::ElementExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{
    Enter, Escape, IndentInline, InlineToken, Input, InputEvent, InputState, MoveDown, MoveUp,
    Rope, RopeExt as _, Textarea, TextareaState,
};
use gpui_kit::component::label::Label;
use gpui_kit::component::list::ListItem;
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::searchable_list::{SearchableGroup, SearchableListItem, SearchableVec};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::{ActiveTheme as _, IndexPath, ThemeStyled as _, h_flex, v_flex};
use gpui_kit::{
    Anchor, AnyElement, App, AppContext as _, Bounds, Context, ElementId, Entity, EventEmitter,
    ExternalPaths, Focusable as _, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, Render, SharedString, Styled as _, Subscription, Window, anchored, deferred, div,
    prelude::FluentBuilder as _, px,
};
use protocol::{AttachmentId, PermissionMode, Provider, ThreadId};
const MODES: [(PermissionMode, &str); 4] = [
    (PermissionMode::Supervised, "Supervised"),
    (PermissionMode::AutoAcceptEdits, "Auto-accept edits"),
    (PermissionMode::Auto, "Auto"),
    (PermissionMode::FullAccess, "Full access"),
];
use runner_client::Runner;

pub use crate::checklist_panel::ChecklistPanel;
pub use crate::queue_panel::QueuePanel;

use crate::attachments::PendingAttachment;
use crate::list_continuation::continue_list;
use crate::models::PROVIDER_NAMES;
use crate::provider_logo::provider_logo;
use crate::skills::{SkillPicker, mention_start, picker_for, runner_skills, skill_content};

gpui_kit::actions!(composer, [AddAttachments]);
gpui_kit::actions!(shell, [NewThread]);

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
    /// The reply to an open question; the staged attachments stay.
    Answer {
        text: String,
    },
    Stop,
}

/// The composer replies to the open question instead of sending a message. A `secret`
/// answer is typed into a masked field and sent as typed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Answering {
    pub secret: bool,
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
    id: (Provider, String),
    label: SharedString,
    provider: Provider,
}

impl SearchableListItem for ModelItem {
    type Value = (Provider, String);

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn display_title(&self) -> Option<AnyElement> {
        Some(
            h_flex()
                .gap_2()
                .items_center()
                .child(provider_logo(self.provider))
                .child(self.label.clone())
                .into_any_element(),
        )
    }

    fn value(&self) -> &Self::Value {
        &self.id
    }
}

fn model_items(
    store: &runner_client::RunnerStore,
    provider_lock: Option<Provider>,
    model: &str,
) -> (
    SearchableVec<SearchableGroup<ModelItem>>,
    Option<IndexPath>,
    Provider,
) {
    let providers: Vec<(Provider, &str)> = PROVIDER_NAMES
        .into_iter()
        .filter(|(provider, _)| provider_lock.is_none_or(|lock| lock == *provider))
        .collect();
    let mut selected = None;
    let mut selected_provider = provider_lock.unwrap_or(Provider::Claude);
    let groups = SearchableVec::new(
        providers
            .into_iter()
            .enumerate()
            .map(|(section, (provider, name))| {
                let mut items: Vec<_> = models::models(provider)
                    .iter()
                    .map(|m| ModelItem {
                        id: (provider, m.id.to_owned()),
                        label: m.label.into(),
                        provider,
                    })
                    .collect();
                if let Some(status) = store.provider(provider) {
                    for live in &status.models {
                        let label = match &live.requires_version {
                            Some(version) => format!("{} (requires {version})", live.label),
                            None => live.label.clone(),
                        };
                        let item = ModelItem {
                            id: (provider, live.id.clone()),
                            label: label.into(),
                            provider,
                        };
                        if let Some(index) = items.iter().position(|m| m.id == item.id) {
                            items[index] = item;
                        } else {
                            items.push(item);
                        }
                    }
                }
                if let Some(row) = items.iter().position(|m| m.id.1 == model) {
                    selected = Some(IndexPath::new(row).section(section));
                    selected_provider = provider;
                }
                SearchableGroup::new(name).items(items)
            })
            .collect::<Vec<_>>(),
    );
    (groups, selected, selected_provider)
}

type ModelSelect = SelectState<SearchableVec<SearchableGroup<ModelItem>>>;

/// The input is this tall empty (`min-h-16`) and grows to this height (`max-h-48`)
/// before it scrolls.
const MIN_HEIGHT: Pixels = px(64.);
const MAX_HEIGHT: Pixels = px(192.);

/// Rows that fill `MAX_HEIGHT`; the last one may be clipped by the height cap.
fn max_rows(line_height: Pixels) -> usize {
    (MAX_HEIGHT / line_height).ceil() as usize
}

pub struct Composer {
    draft_key: String,
    history: Vec<String>,
    history_index: Option<usize>,
    runner: Entity<Runner>,
    thread_id: ThreadId,
    pub interaction_mode: protocol::InteractionMode,
    permission_mode: PermissionMode,
    provider_lock: Option<Provider>,
    input: Entity<TextareaState>,
    /// The input's own line height is smaller than the window's, so its row cap follows
    /// the line height it measured.
    input_max_rows: usize,
    /// Stands in for `input` while a secret question is answered: tokens refuse masked
    /// inputs, so the masked field is its own state.
    secret_input: Option<Entity<InputState>>,
    answering: Option<Answering>,
    picker: Option<SkillPicker>,
    /// The mention Escape closed the picker for, until the caret leaves it.
    dismissed: Option<usize>,
    /// Where the input was last painted; the picker opens above its top left.
    field: Bounds<Pixels>,
    pub model_options: protocol::ModelOptions,
    pub selected_provider: Provider,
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
    _secret_subscription: Option<Subscription>,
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
        let runner_id = runner.read(cx).config().id;
        let draft_key = format!(
            "{runner_id}/{}",
            if provider_lock.is_some() {
                thread_id.0.to_string()
            } else {
                "new".into()
            }
        );
        let list = runner_client::runner_list::RunnerList::available(cx);
        let draft = list.as_ref().and_then(|l| l.read(cx).draft(&draft_key));
        let thread_id = if provider_lock.is_none() {
            draft
                .as_ref()
                .and_then(|d| d.attachments.first())
                .map_or(thread_id, |a| a.thread_id)
        } else {
            thread_id
        };
        let history = list
            .map(|l| l.read(cx).history(runner_id))
            .unwrap_or_default();
        let line_height = window.line_height();
        let input = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx)
                .placeholder("Type a message...")
                .auto_grow(1, (MAX_HEIGHT / line_height).ceil() as usize);
            state.set_submit_on_enter(true, cx);
            state
        });
        let store = runner.read(cx).store();
        let store = store.read(cx);
        let model_options = store
            .thread(thread_id)
            .map(|thread| thread.model_options.clone())
            .unwrap_or_default();
        let (groups, selected, selected_provider) = model_items(store, provider_lock, &model);
        let mut revisions = PROVIDER_NAMES
            .map(|(provider, _)| store.provider(provider).map(|status| status.checked_at));
        let model_select = cx.new(|cx| SelectState::new(groups, selected, window, cx));
        let subscriptions = vec![
            cx.observe_in(
                &runner.read(cx).store(),
                window,
                move |this, store, window, cx| {
                    let store = store.read(cx);
                    let next = PROVIDER_NAMES.map(|(provider, _)| {
                        store.provider(provider).map(|status| status.checked_at)
                    });
                    if next == revisions {
                        return;
                    }
                    revisions = next;
                    let (items, _, _) = model_items(store, this.provider_lock, &this.model);
                    this.model_select.update(cx, |select, cx| {
                        select.set_items(items, window, cx);
                        select.set_selected_value(
                            &(this.selected_provider, this.model.clone()),
                            window,
                            cx,
                        );
                    });
                    cx.notify();
                },
            ),
            cx.subscribe_in(
                &input,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { shift: false, .. } => this.submit(window, cx),
                    InputEvent::PressEnter { shift: true, .. } => this.continue_list(window, cx),
                    InputEvent::Change => {
                        this.history_index = None;
                        this.refresh_picker(cx);
                        this.persist(None, cx)
                    }
                    _ => {}
                },
            ),
            cx.subscribe(
                &model_select,
                |this, _, event: &SelectEvent<SearchableVec<SearchableGroup<ModelItem>>>, cx| {
                    if let SelectEvent::Confirm(Some(id)) = event {
                        if this.model != id.1 || this.selected_provider != id.0 {
                            this.model_options = Default::default();
                            this.selected_provider = id.0;
                            this.model = id.1.clone();
                        }
                        cx.notify();
                    }
                },
            ),
        ];
        let mut composer = Composer {
            draft_key,
            history,
            history_index: None,
            runner,
            thread_id,
            provider_lock,
            interaction_mode: Default::default(),
            permission_mode: PermissionMode::default(),
            input,
            input_max_rows: max_rows(line_height),
            secret_input: None,
            answering: None,
            picker: None,
            dismissed: None,
            field: Bounds::default(),
            model_select,
            model_options,
            selected_provider,
            model,
            attachments: Vec::new(),
            reserved: 0,
            next_key: 0,
            pasted: 0,
            running: false,
            _subscriptions: subscriptions,
            _secret_subscription: None,
        };
        if let Some(draft) = draft {
            composer
                .input
                .update(cx, |input, cx| input.set_value(draft.content, window, cx));
            composer.load_files(draft.attachments);
        }
        composer
    }
    fn persist(&self, sent: Option<String>, cx: &mut Context<Self>) {
        if self.answering.is_some() {
            return;
        }
        let Some(list) = runner_client::runner_list::RunnerList::available(cx) else {
            return;
        };
        let runner = self.runner.read(cx).config().id;
        let draft = protocol::SavedDraft {
            content: self.input.read(cx).value().to_string(),
            attachments: self
                .attachments
                .iter()
                .filter_map(|a| a.saved.clone())
                .collect(),
        };
        list.update(cx, |l, cx| {
            l.save_draft(self.draft_key.clone(), draft, sent.map(|s| (runner, s)), cx)
        });
    }
    fn recall(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.answering.is_some()
            || self.history.is_empty()
            || self.history_index.is_none() && !self.input.read(cx).value().is_empty()
        {
            return;
        }
        let i = self.history_index.unwrap_or(self.history.len());
        let i = if up {
            i.saturating_sub(1)
        } else {
            (i + 1).min(self.history.len())
        };
        self.history_index = (i < self.history.len()).then_some(i);
        self.input.update(cx, |input, cx| {
            input.set_value(self.history.get(i).cloned().unwrap_or_default(), window, cx)
        });
        self.persist(None, cx);
        cx.stop_propagation();
        cx.notify();
    }

    fn placeholder(&self) -> &'static str {
        if self.answering.is_some() {
            "Type your answer..."
        } else if self.running {
            "Queue a message..."
        } else {
            "Type a message..."
        }
    }

    fn show_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = self.placeholder();
        self.input.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx)
        });
        cx.notify();
    }

    pub fn set_running(&mut self, running: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.running == running {
            return;
        }
        self.running = running;
        self.show_placeholder(window, cx);
    }

    /// Switches the composer to answering the open question (`Some`) or back to sending
    /// messages (`None`).
    pub fn set_answering(
        &mut self,
        answering: Option<Answering>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.answering == answering {
            return;
        }
        self.answering = answering;
        match answering {
            Some(Answering { secret: true }) => {
                let secret = cx.new(|cx| {
                    InputState::new(window, cx)
                        .masked(true)
                        .placeholder("Type your answer...")
                });
                self._secret_subscription = Some(cx.subscribe_in(
                    &secret,
                    window,
                    |this, _, event: &InputEvent, window, cx| {
                        if let InputEvent::PressEnter { .. } = event {
                            this.submit(window, cx)
                        }
                    },
                ));
                secret.update(cx, |input, cx| input.focus(window, cx));
                self.secret_input = Some(secret);
            }
            _ => {
                self.secret_input = None;
                self._secret_subscription = None;
            }
        }
        self.picker = None;
        self.show_placeholder(window, cx);
    }

    pub fn permission_mode(&self) -> PermissionMode {
        self.permission_mode
    }

    fn traits_menu(&self, cx: &Context<Self>) -> Option<AnyElement> {
        use gpui_kit::component::menu::PopupMenuItem;
        let store = self.runner.read(cx).store();
        let model = store
            .read(cx)
            .provider(self.selected_provider)?
            .models
            .iter()
            .find(|m| m.id == self.model)?;
        let current = &self.model_options;
        let mut entries = Vec::new();
        for effort in &model.efforts {
            let mut next = current.clone();
            next.effort = Some(effort.clone());
            entries.push((format!("Effort · {effort}"), next));
        }
        for summary in &model.summaries {
            let mut next = current.clone();
            next.summary = Some(summary.clone());
            entries.push((format!("Summary · {summary}"), next));
        }
        for tokens in &model.context_windows {
            let mut next = current.clone();
            next.context_tokens = Some(*tokens);
            entries.push((format!("Context · {}k", tokens / 1000), next));
        }
        for enabled in [true, false] {
            let label = if enabled { "On" } else { "Off" };
            if model.thinking_toggle {
                let mut next = current.clone();
                next.thinking = Some(enabled);
                entries.push((format!("Thinking · {label}"), next));
            }
            if model.fast {
                let mut next = current.clone();
                next.fast = Some(enabled);
                entries.push((format!("Fast mode · {label}"), next));
            }
        }
        if entries.is_empty() {
            return None;
        }
        let entity = cx.entity();
        entries.push(("Model defaults".to_owned(), Default::default()));
        let current = current.clone();
        Some(
            Button::new("composer-options")
                .ghost()
                .label("Options")
                .dropdown_menu(move |mut menu, _, _| {
                    for (label, next) in &entries {
                        let entity = entity.clone();
                        let next = next.clone();
                        menu = menu.item(
                            PopupMenuItem::new(label.clone())
                                .checked(next == current)
                                .on_click(move |_, _, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.model_options = next.clone();
                                        cx.notify();
                                    });
                                }),
                        );
                    }
                    menu
                })
                .into_any_element(),
        )
    }

    fn plan_button(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        use protocol::InteractionMode::{Default, Plan};
        let mode = self
            .runner
            .read(cx)
            .store()
            .read(cx)
            .thread(self.thread_id)
            .map_or(self.interaction_mode, |thread| thread.interaction_mode);
        let next = if mode == Plan { Default } else { Plan };
        Button::new("composer-plan")
            .ghost()
            .label(if mode == Plan { "Planning" } else { "Plan" })
            .tooltip(if mode == Plan {
                "Leave plan mode"
            } else {
                "Ask for a plan before making changes"
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                if this.provider_lock.is_some() {
                    runner_client::send(
                        &this.runner,
                        runner_client::commands::UpdateThreadCmd::new(
                            this.thread_id,
                            protocol::ThreadAction::SetInteractionMode(next),
                        ),
                        window,
                        cx,
                    );
                } else {
                    this.interaction_mode = next;
                    cx.notify();
                }
            }))
    }

    fn permissions(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        use gpui_kit::component::menu::PopupMenuItem;
        let entity = cx.entity();
        let thread_id = self.thread_id;
        let current = self
            .runner
            .read(cx)
            .store()
            .read(cx)
            .thread(thread_id)
            .map_or(self.permission_mode, |thread| thread.permission_mode);
        let label = MODES
            .iter()
            .find(|(mode, _)| *mode == current)
            .expect("every permission mode has a label")
            .1;
        Button::new("composer-permissions")
            .ghost()
            .label(label)
            .tooltip("Permissions for the next turn")
            .dropdown_menu(move |mut menu, _, _| {
                for (mode, title) in MODES {
                    let entity = entity.clone();
                    menu = menu.item(PopupMenuItem::new(title).on_click(move |_, window, cx| {
                        entity.update(cx, |this, cx| {
                            if this.provider_lock.is_some() {
                                runner_client::send(
                                    &this.runner,
                                    runner_client::commands::UpdateThreadCmd::new(
                                        thread_id,
                                        protocol::ThreadAction::SetPermissionMode(mode),
                                    ),
                                    window,
                                    cx,
                                );
                            } else {
                                this.permission_mode = mode;
                                cx.notify();
                            }
                        });
                    }));
                }
                menu
            })
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn thread_id(&self) -> ThreadId {
        self.thread_id
    }

    pub fn append_terminal_selection(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.input.read(cx).value();
        let separator = if current.is_empty() { "" } else { "\n" };
        self.input.update(cx, |input, cx| {
            input.set_value(format!("{current}{separator}{text}"), window, cx);
            input.focus_handle(cx).focus(window, cx);
        });
        self.persist(None, cx);
        cx.notify();
    }

    pub fn can_restore_prompt(&self, cx: &gpui_kit::App) -> bool {
        self.input.read(cx).value().is_empty() && self.attachments.is_empty()
    }
    pub fn restore_prompt(&mut self, content: String, window: &mut Window, cx: &mut Context<Self>) {
        self.restore(
            Draft {
                content,
                attachments: vec![],
            },
            window,
            cx,
        )
    }

    /// Puts a draft back after a failed send, chips included. The text comes back only
    /// into an empty input, so a message typed while the send was in flight is kept.
    pub fn restore(&mut self, draft: Draft, window: &mut Window, cx: &mut Context<Self>) {
        if self.input.read(cx).value().is_empty() {
            let skills = runner_skills(&self.runner, self.provider_lock, cx);
            self.input.update(cx, |input, cx| {
                input.set_value(skill_content(&draft.content, &skills), window, cx)
            });
        }
        self.restore_attachments(draft.attachments, window, cx);
        self.persist(None, cx);
        cx.notify();
    }

    /// The input's own id; `Textarea` takes none of ours.
    pub fn input_element_id(&self) -> ElementId {
        ("input", self.input.entity_id()).into()
    }

    /// Reopens or closes the skill picker for the mention under the caret.
    fn refresh_picker(&mut self, cx: &mut Context<Self>) {
        let (value, caret) = {
            let input = self.input.read(cx);
            (input.value(), input.cursor())
        };
        if self
            .dismissed
            .is_some_and(|start| mention_start(&value, caret) != Some(start))
        {
            self.dismissed = None;
        }
        let skills = runner_skills(&self.runner, self.provider_lock, cx);
        let selected = self.picker.as_ref().map_or(0, |picker| picker.selected);
        let before = &value[..caret];
        if let Some(start) = before.rfind('@').filter(|i| {
            before[..*i]
                .chars()
                .next_back()
                .is_none_or(char::is_whitespace)
                && !before[*i..].contains(char::is_whitespace)
        }) {
            self.picker = None;
            let query = before[start + 1..].to_owned();
            let runner = self.runner.clone();
            let thread_id = self.thread_id;
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(140))
                    .await;
                let valid = |v: &Self, cx: &App| {
                    let input = v.input.read(cx);
                    input.cursor() == caret
                        && input
                            .value()
                            .get(start..caret)
                            .is_some_and(|s| s.strip_prefix('@') == Some(&query))
                };
                let Ok(Some(task)) = this.update(cx, |v, cx| {
                    valid(v, cx).then(|| {
                        runner.update(cx, |r, cx| {
                            r.send(
                                runner_client::commands::FindFiles {
                                    thread_id,
                                    body: protocol::Search {
                                        query: query.clone(),
                                    },
                                },
                                cx,
                            )
                        })
                    })
                }) else {
                    return;
                };
                let Ok(paths) = task.await else { return };
                this.update(cx, |v, cx| {
                    if !valid(v, cx) || paths.is_empty() {
                        return;
                    }
                    v.picker = Some(SkillPicker {
                        start,
                        query: query.clone(),
                        selected: 0,
                        items: paths
                            .into_iter()
                            .map(|name| protocol::Skill {
                                name,
                                description: None,
                            })
                            .collect(),
                    });
                    cx.notify()
                })
                .ok();
            })
            .detach();
            cx.notify();
            return;
        }
        if let Some(query) = before
            .strip_prefix('/')
            .filter(|s| !s.contains(char::is_whitespace))
        {
            let mut items = skills;
            if let Some(status) = self
                .runner
                .read(cx)
                .store()
                .read(cx)
                .provider(self.selected_provider)
            {
                for name in status
                    .commands
                    .iter()
                    .map(String::as_str)
                    .chain(["compact", "model", "clear"])
                    .chain(self.provider_lock.map(|_| "fork"))
                {
                    if !items.iter().any(|s| s.name == name) {
                        items.push(protocol::Skill {
                            name: name.to_owned(),
                            description: None,
                        });
                    }
                }
            }
            items.retain(|s| s.name.starts_with(query));
            self.picker = (!items.is_empty()).then(|| SkillPicker {
                start: 0,
                query: query.to_owned(),
                selected: 0,
                items,
            });
            cx.notify();
            return;
        }
        self.picker = picker_for(&value, caret, &skills, self.dismissed).map(|mut picker| {
            picker.selected = selected.min(picker.items.len() - 1);
            picker
        });
        cx.notify();
    }

    fn move_selection(&mut self, forward: bool, cx: &mut Context<Self>) {
        if let Some(picker) = self.picker.as_mut() {
            let count = picker.items.len();
            picker.selected = if forward {
                (picker.selected + 1) % count
            } else {
                (picker.selected + count - 1) % count
            };
            cx.notify();
        }
    }

    fn dismiss_picker(&mut self, cx: &mut Context<Self>) {
        if let Some(picker) = self.picker.take() {
            self.dismissed = Some(picker.start);
            cx.notify();
        }
    }

    /// Replaces the typed `$query` with the skill's chip and a space.
    fn insert_skill(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = self.picker.take() else {
            return;
        };
        let Some(skill) = picker.items.get(ix) else {
            return;
        };
        let marker = self.input.read(cx).value().as_bytes()[picker.start] as char;
        let marker = if marker == '/'
            && self.selected_provider == Provider::Codex
            && !matches!(skill.name.as_str(), "compact" | "model" | "clear" | "fork")
        {
            '$'
        } else {
            marker
        };
        let token = InlineToken::new(skill.name.clone(), format!("{marker}{}", skill.name));
        self.input.update(cx, |input, cx| {
            let caret = input.cursor();
            if input
                .replace_range_with_token(picker.start..caret, token, window, cx)
                .is_ok()
            {
                input.insert(" ", window, cx);
            }
        });
        cx.notify();
    }

    /// Shift+Enter has put a newline in already; inside a markdown list item it becomes
    /// the next item, or clears an empty one.
    fn continue_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (mut text, newline_end) = {
            let input = self.input.read(cx);
            (input.value().to_string(), input.cursor())
        };
        let newline = newline_end.saturating_sub(1);
        if text.as_bytes().get(newline) != Some(&b'\n') {
            return;
        }
        text.remove(newline);
        let Some(edit) = continue_list(&text, newline) else {
            return;
        };
        text.replace_range(edit.start..edit.end, &edit.text);
        let caret = Rope::from(text.as_str()).offset_to_position(edit.start + edit.text.len());
        let skills = runner_skills(&self.runner, self.provider_lock, cx);
        self.input.update(cx, |input, cx| {
            input.set_value(skill_content(&text, &skills), window, cx);
            input.set_cursor_position(caret, window, cx);
        });
        self.refresh_picker(cx);
    }

    fn local_command(
        &mut self,
        content: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use gpui_kit::component::{WindowExt as _, notification::Notification};
        let (command, arg) = content
            .split_once(char::is_whitespace)
            .unwrap_or((content, ""));
        if !matches!(command, "/clear" | "/model" | "/fork") {
            return false;
        }
        if !self.attachments.is_empty() || (command != "/model" && !arg.is_empty()) {
            window.push_notification(
                Notification::error("Use this command on its own, without attachments."),
                cx,
            );
            return true;
        }
        match command {
            "/clear" => window.dispatch_action(Box::new(NewThread), cx),
            "/fork" => {
                let message_id = self
                    .runner
                    .read(cx)
                    .store()
                    .read(cx)
                    .transcript(self.thread_id)
                    .and_then(|t| {
                        t.messages.iter().rev().find(|m| {
                            m.role == protocol::Role::Assistant
                                && !m.streaming
                                && m.error.is_none()
                                && !m.hidden
                        })
                    })
                    .map(|m| m.id);
                let Some(message_id) = message_id else {
                    window.push_notification(
                        Notification::error("Open a thread with a completed reply first."),
                        cx,
                    );
                    return true;
                };
                runner_client::send(
                    &self.runner,
                    runner_client::commands::ForkCmd(protocol::Fork {
                        command_id: protocol::CommandId::new(),
                        thread_id: ThreadId::new(),
                        message_id,
                    }),
                    window,
                    cx,
                );
            }
            _ => {
                let model = arg.trim();
                if !model.is_empty() {
                    let (_, index, provider) = model_items(
                        self.runner.read(cx).store().read(cx),
                        self.provider_lock,
                        model,
                    );
                    if index.is_none() {
                        window.push_notification(
                            Notification::error("Choose an available model."),
                            cx,
                        );
                        return true;
                    }
                    self.model = model.to_owned();
                    self.selected_provider = provider;
                    self.model_options = Default::default();
                    self.model_select.update(cx, |select, cx| {
                        select.set_selected_value(&(provider, model.to_owned()), window, cx)
                    });
                } else {
                    self.model_select
                        .update(cx, |select, cx| select.focus(window, cx));
                }
            }
        }
        self.picker = None;
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.persist(None, cx);
        cx.notify();
        true
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(answering) = self.answering {
            self.answer(answering, window, cx);
            return;
        }
        let content = self.input.read(cx).value().trim().to_string();
        if self.local_command(&content, window, cx) {
            return;
        }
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
        let sent = content.clone();
        self.history_index = None;
        self.history.push(sent.clone());
        cx.emit(ComposerEvent::Submit {
            content,
            model: self.model.clone(),
            attachment_ids,
            draft,
        });
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.persist(Some(sent), cx);
        self.picker = None;
        cx.notify();
    }

    /// A secret answer goes out exactly as typed.
    fn answer(&mut self, answering: Answering, window: &mut Window, cx: &mut Context<Self>) {
        let text = match (&self.secret_input, answering.secret) {
            (Some(secret), true) => secret.read(cx).value().to_string(),
            _ => self.input.read(cx).value().trim().to_string(),
        };
        if text.is_empty() {
            return;
        }
        cx.emit(ComposerEvent::Answer { text });
        match &self.secret_input {
            Some(secret) if answering.secret => {
                secret.update(cx, |input, cx| input.set_value("", window, cx))
            }
            _ => self
                .input
                .update(cx, |input, cx| input.set_value("", window, cx)),
        }
        self.picker = None;
        cx.notify();
    }

    fn skill_picker(
        &self,
        field: Bounds<Pixels>,
        entity: &Entity<Composer>,
        cx: &App,
    ) -> Option<AnyElement> {
        let picker = self.picker.as_ref()?;
        let rows = picker.items.iter().enumerate().map(|(ix, skill)| {
            let entity = entity.clone();
            ListItem::new(SharedString::from(format!("skill-picker-{}", skill.name)))
                .selected(ix == picker.selected)
                .on_click(move |_, window, cx| {
                    entity.update(cx, |composer, cx| composer.insert_skill(ix, window, cx))
                })
                .child(
                    h_flex()
                        .gap_2()
                        .child(Label::new(skill.name.clone()))
                        .when_some(skill.description.clone(), |row, description| {
                            row.child(
                                Label::new(description).text_color(cx.theme().muted_foreground),
                            )
                        }),
                )
        });
        Some(
            deferred(
                anchored()
                    .anchor(Anchor::BottomLeft)
                    .position(field.origin)
                    .snap_to_window()
                    .child(
                        v_flex()
                            .id("skill-picker")
                            .occlude()
                            .w(field.size.width)
                            .popover_style(cx)
                            // keeps focus in the input while a row is clicked
                            .capture_any_mouse_down(|_, window, _| window.prevent_default())
                            .children(rows),
                    ),
            )
            .into_any_element(),
        )
    }
}

impl Render for Composer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let measured = self.input.read(cx).line_height();
        if let Some(rows) = measured
            .map(max_rows)
            .filter(|rows| *rows != self.input_max_rows)
        {
            self.input_max_rows = rows;
            self.input
                .update(cx, |input, cx| input.set_auto_grow(1, rows, cx));
        }
        let empty = self.input.read(cx).value().is_empty();
        let paste_target = entity.clone();
        let textarea = Textarea::new(&self.input)
            .min_h(MIN_HEIGHT)
            .max_h(MAX_HEIGHT)
            .on_paste(move |item, window, cx| {
                paste_target.update(cx, |composer, cx| composer.paste(item, window, cx))
            });
        let field = match &self.secret_input {
            Some(secret) => Input::new(secret).into_any_element(),
            None => {
                let measure = entity.clone();
                div()
                    .id("composer-field")
                    .on_prepaint(move |bounds, _, cx| {
                        measure.update(cx, |composer, _| composer.field = bounds)
                    })
                    .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                        if this.picker.is_none() {
                            this.recall(false, window, cx);
                            return;
                        }
                        if this.picker.is_some() {
                            this.move_selection(true, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                        if this.picker.is_none() {
                            this.recall(true, window, cx);
                            return;
                        }
                        if this.picker.is_some() {
                            this.move_selection(false, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &Enter, window, cx| {
                        if let Some(selected) = this.picker.as_ref().map(|p| p.selected) {
                            this.insert_skill(selected, window, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                        if let Some(selected) = this.picker.as_ref().map(|p| p.selected) {
                            this.insert_skill(selected, window, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                        if this.picker.is_some() {
                            this.dismiss_picker(cx);
                            cx.stop_propagation();
                        }
                    }))
                    .child(textarea)
                    .children(self.skill_picker(self.field, &entity, cx))
                    .into_any_element()
            }
        };
        let focus = self.input.read(cx).focus_handle(cx);
        let attach = Button::new("composer-attach")
            .ghost()
            .icon(IconName::Plus)
            .tooltip("Attach files")
            .dropdown_menu(move |menu, _, _| {
                menu.menu("Add attachments", Box::new(AddAttachments))
                    .action_context(focus.clone())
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
            .id("composer-drop")
            .gap_2()
            .on_action(
                cx.listener(|this, _: &AddAttachments, window, cx| this.pick_files(window, cx)),
            )
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.add_files(paths.paths().to_vec(), window, cx)
            }))
            .when(
                self.attachments.iter().any(|a| a.status.is_failed()),
                |col| col.child(Label::new("Remove failed attachments before sending.")),
            )
            .when(!self.attachments.is_empty(), |column| {
                column.child(attachments::render(self, &entity))
            })
            .child(field)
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
                            .children(self.traits_menu(cx))
                            .child(self.plan_button(cx))
                            .child(self.permissions(cx))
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
    use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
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
        /// A folder the test's view writes into, removed when the harness drops.
        pub dir: Option<tempfile::TempDir>,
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
            dir: None,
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
        open_composer_with(cx, provider_lock, sample_value("snapshot.json"))
    }

    pub(crate) fn open_composer_with(
        cx: &mut TestAppContext,
        provider_lock: Option<protocol::Provider>,
        snapshot: serde_json::Value,
    ) -> Fixture {
        let harness = open_view(
            cx,
            snapshot,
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
    fn terminal_selection_appends_without_submitting_the_draft(cx: &mut TestAppContext) {
        let fixture = open_composer(cx, Some(protocol::Provider::Claude));
        cx.update_window(fixture.window, |_, window, cx| {
            window.click(fixture.input.clone(), cx);
            window.input("Explain", cx);
            fixture.composer.update(cx, |c, cx| {
                c.append_terminal_selection("line 1\nline 2", window, cx)
            });
        })
        .unwrap();
        assert_eq!(input_value(&fixture, cx), "Explain\nline 1\nline 2");
        assert!(fixture.events.borrow().is_empty());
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

    #[gpui_kit::test]
    fn stop_stays_available_while_a_question_is_open(cx: &mut TestAppContext) {
        let fixture = open_composer(cx, Some(protocol::Provider::Claude));
        cx.update_window(fixture.window, |_, window, cx| {
            fixture.composer.update(cx, |c, cx| {
                c.set_running(true, window, cx);
                c.set_answering(Some(Answering { secret: false }), window, cx)
            });
            window.render_frame(cx);
            assert!(window.try_find("composer-stop").is_some());
            assert!(window.try_find("composer-send").is_none());
            window.click("composer-stop", cx);
        })
        .unwrap();
        assert!(matches!(
            &fixture.events.borrow()[..],
            [ComposerEvent::Stop]
        ));
    }

    fn type_text(fixture: &Fixture, cx: &mut TestAppContext, text: &str) {
        cx.update_window(fixture.window, |_, window, cx| window.input(text, cx))
            .unwrap();
        cx.run_until_parked();
    }

    fn press(fixture: &Fixture, cx: &mut TestAppContext, key: &str) {
        cx.update_window(fixture.window, |_, window, cx| window.press(key, cx))
            .unwrap();
        cx.run_until_parked();
    }

    fn focus_input(fixture: &Fixture, cx: &mut TestAppContext) {
        cx.update_window(fixture.window, |_, window, cx| {
            window.click(fixture.input.clone(), cx)
        })
        .unwrap();
    }

    fn input_value(fixture: &Fixture, cx: &mut TestAppContext) -> String {
        cx.run_until_parked();
        fixture
            .composer
            .read_with(cx, |c, cx| c.input.read(cx).value().to_string())
    }

    #[gpui_kit::test]
    fn shift_enter_continues_a_markdown_list(cx: &mut TestAppContext) {
        let fixture = open_composer(cx, Some(protocol::Provider::Claude));
        focus_input(&fixture, cx);
        type_text(&fixture, cx, "- one");
        press(&fixture, cx, "shift-enter");
        assert_eq!(input_value(&fixture, cx), "- one\n- ");
        press(&fixture, cx, "shift-enter");
        assert_eq!(input_value(&fixture, cx), "- one\n");
        assert!(fixture.events.borrow().is_empty());
    }

    #[gpui_kit::test]
    fn answering_switches_placeholder_and_emits_answer_keeping_attachments(
        cx: &mut TestAppContext,
    ) {
        let fixture = open_composer(cx, Some(protocol::Provider::Claude));
        let _dir = attach_notes(&fixture, cx);
        cx.update_window(fixture.window, |_, window, cx| {
            fixture.composer.update(cx, |c, cx| {
                c.set_answering(Some(Answering { secret: false }), window, cx)
            });
            window.render_frame(cx);
            assert_eq!(
                window.find(fixture.input.clone()).placeholder(),
                Some("Type your answer...")
            );
        })
        .unwrap();
        focus_input(&fixture, cx);
        type_text(&fixture, cx, " Svelte ");
        press(&fixture, cx, "enter");
        assert!(
            matches!(&fixture.events.borrow()[..], [ComposerEvent::Answer { text }] if text == "Svelte")
        );
        assert_eq!(input_value(&fixture, cx), "");
        assert_eq!(
            fixture.composer.read_with(cx, |c, _| c.attachment_count()),
            1
        );
    }

    #[gpui_kit::test]
    fn a_secret_answer_uses_a_masked_input_and_is_not_trimmed(cx: &mut TestAppContext) {
        let fixture = open_composer(cx, Some(protocol::Provider::Claude));
        cx.update_window(fixture.window, |_, window, cx| {
            fixture.composer.update(cx, |c, cx| {
                c.set_answering(Some(Answering { secret: true }), window, cx)
            });
            window.render_frame(cx);
            let secret = fixture
                .composer
                .read_with(cx, |c, _| c.secret_input.as_ref().map(|s| s.entity_id()));
            let secret_id: ElementId = ("input", secret.unwrap()).into();
            assert_eq!(window.find(secret_id).label(), Some("Type your answer..."));
        })
        .unwrap();
        type_text(&fixture, cx, " sk-1 ");
        press(&fixture, cx, "enter");
        assert!(
            matches!(&fixture.events.borrow()[..], [ComposerEvent::Answer { text }] if text == " sk-1 ")
        );
        cx.update_window(fixture.window, |_, window, cx| {
            fixture
                .composer
                .update(cx, |c, cx| c.set_answering(None, window, cx));
            window.render_frame(cx);
            assert!(
                fixture
                    .composer
                    .read_with(cx, |c, _| c.secret_input.is_none())
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn content_over_8000_characters_is_sent_and_the_failed_send_keeps_the_draft(
        cx: &mut TestAppContext,
    ) {
        // the daemon enforces the cap and answers `Invalid`; the failed-send path restores
        let fixture = open_composer(cx, Some(protocol::Provider::Claude));
        focus_input(&fixture, cx);
        let long = "a".repeat(8001);
        // typed one key at a time this takes a minute
        cx.update_window(fixture.window, |_, window, cx| {
            fixture.composer.update(cx, |c, cx| {
                c.input
                    .update(cx, |input, cx| input.set_value(long.clone(), window, cx))
            })
        })
        .unwrap();
        press(&fixture, cx, "enter");
        let Some(ComposerEvent::Submit { content, draft, .. }) =
            fixture.events.borrow().first().cloned()
        else {
            panic!("the long message was submitted");
        };
        assert_eq!(content, long);
        cx.update_window(fixture.window, |_, window, cx| {
            fixture
                .composer
                .update(cx, |c, cx| c.restore(draft, window, cx))
        })
        .unwrap();
        assert_eq!(input_value(&fixture, cx), long);
    }

    #[gpui_kit::test]
    fn the_plus_menu_offers_add_attachments(cx: &mut TestAppContext) {
        let fixture = open_composer(cx, Some(protocol::Provider::Claude));
        cx.update_window(fixture.window, |_, window, cx| {
            window.click("composer-attach", cx)
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find_by_label("Add attachments").is_some());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_model_button_shows_the_provider_logo(cx: &mut TestAppContext) {
        for provider in [protocol::Provider::Claude, protocol::Provider::Codex] {
            let item = ModelItem {
                id: (provider, "m".into()),
                label: "Model".into(),
                provider,
            };
            assert!(item.display_title().is_some());
            assert_eq!(item.title(), "Model");
        }
        let fixture = open_composer(cx, Some(protocol::Provider::Claude));
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            window.render_frame(cx);
            assert!(window.try_find("composer-model").is_some());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_input_grows_from_64_to_192px(cx: &mut TestAppContext) {
        let fixture = open_composer(cx, Some(protocol::Provider::Claude));
        let height = |cx: &mut TestAppContext| {
            cx.update_window(fixture.window, |_, window, cx| {
                window.render_frame(cx);
                window.render_frame(cx);
                f32::from(window.find(fixture.input.clone()).bounds().size.height)
            })
            .unwrap()
        };
        assert_eq!(height(cx), 64.);
        focus_input(&fixture, cx);
        for _ in 0..20 {
            type_text(&fixture, cx, "line");
            press(&fixture, cx, "shift-enter");
        }
        assert_eq!(height(cx), 192.);
    }
}
