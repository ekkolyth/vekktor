pub use composer::NewThread;
use gpui_kit::StatefulInteractiveElement as _;
mod activity;
mod approval_card;
mod attachment_preview;
mod checkpoint_panel;
mod details_row;
mod file_link;
mod file_viewer;
mod find;
mod git_panel;
mod link_preview;
mod markdown_images;
mod message_row;
mod plan_card;
mod preview_http;
mod question_card;
mod question_rows;
mod secret_card;
mod subagent_card;
mod terminal;
mod tool_step;
mod usage_limit_card;

use std::collections::{HashMap, HashSet, VecDeque};

use composer::{ChecklistPanel, Composer, ComposerEvent, QueuePanel};
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::base::text::TextViewState;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{WindowExt as _, v_flex};
use gpui_kit::{
    App, AppContext as _, ClickEvent, Context, DismissEvent, ElementId, Entity, ImageSource,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, SharedUri,
    Styled as _, Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use protocol::{AttachmentId, MessageId, QuestionId, Role, SecretId, ThreadAction, ThreadId};
use runner_client::commands::{Interrupt, SendMessage, UpdateThreadCmd};
use runner_client::{ConnectionState, Runner, RunnerStore, StoreEvent, Transcript, send};
use thread_list::status::{ThreadStatus, is_working, pending_input, thread_status};

use crate::attachment_preview::Preview;
use crate::file_link::{FileLink, link_inline_file_paths};
use crate::file_viewer::FileViewer;
use crate::link_preview::{HostCheck, LinkPreview, resolves_public};
use crate::markdown_images::MarkdownImages;
use crate::question_card::QuestionDraft;
use crate::question_rows::{RowKey, merge_rows};

pub fn init(_: &mut App) {}

const COLUMN_MAX_WIDTH: Pixels = px(768.);

/// One slot of the thread's centered column.
fn column(id: &'static str) -> impl gpui_kit::Styled + gpui_kit::ParentElement + IntoElement {
    v_flex()
        .id(ElementId::from(id))
        .test_support()
        .w_full()
        .max_w(COLUMN_MAX_WIDTH)
        .px_4()
}

pub struct ThreadView {
    show_background: bool,
    background_tick: Option<gpui_kit::Task<()>>,
    first_failed: bool,
    terminal: Option<terminal::Drawer>,
    terminal_layout: terminal::Layout,
    find: Option<find::Find>,
    collapsed_plan: Option<protocol::TurnId>,
    runner: Entity<Runner>,
    thread_id: ThreadId,
    scroller: Entity<MessageScrollerState>,
    /// What the scroller holds rows for, in row order.
    rows: Vec<RowKey>,
    question_draft: Option<(QuestionId, QuestionDraft)>,
    bodies: HashMap<MessageId, Entity<TextViewState>>,
    thinking: HashMap<MessageId, Entity<TextViewState>>,
    /// Tool step, thinking and subagent keys the user opened.
    expanded: HashSet<String>,
    secret_inputs: HashMap<SecretId, SecretInputs>,
    revealed: HashSet<SecretId>,
    /// Secrets whose answer was sent and whose card is still waiting on the runner.
    saving: HashSet<SecretId>,
    previews: HashMap<AttachmentId, Preview>,
    /// One entry per link of a finished reply, for the life of the view.
    link_previews: HashMap<String, LinkPreview>,
    /// Finished replies already searched for links.
    link_scanned: HashSet<MessageId>,
    /// Links waiting for one of the `MAX_PREVIEW_FETCHES` fetch slots.
    queued_previews: VecDeque<String>,
    loading_previews: usize,
    host_check: HostCheck,
    markdown_images: MarkdownImages,
    /// The thread's `last_message_at` when it was last marked read, so each new reply is marked
    /// once while the thread stays open.
    marked_read_at: Option<protocol::Timestamp>,
    /// Cleared when an older page is requested, set again once the user scrolls away from
    /// the first row, so a failed page waits for the next scroll instead of retrying.
    older_armed: bool,
    checklist: Entity<ChecklistPanel>,
    queue: Entity<QueuePanel>,
    /// Made once the thread's row arrives, since it fixes the provider and model.
    composer: Option<(Entity<Composer>, Subscription)>,
    file_viewer: Option<Entity<FileViewer>>,
    _file_viewer_dismiss: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

pub(crate) struct SecretInputs {
    /// `(field name, input)` in the secret's field order.
    pub fields: Vec<(String, Entity<InputState>)>,
    _subscriptions: Vec<Subscription>,
}

impl ThreadView {
    pub fn new(
        runner: Entity<Runner>,
        thread_id: ThreadId,
        window: &mut Window,
        cx: &mut Context<ThreadView>,
    ) -> ThreadView {
        let store = runner.read(cx).store();
        let scroller = cx.new(|cx| MessageScrollerState::new(0, cx));
        let subscriptions = vec![
            cx.subscribe_in(&store, window, Self::on_store_event),
            // rows that only notify the store (worktree, provider) still repaint the header
            cx.observe(&store, |_, _, cx| cx.notify()),
            // the list notifies its state on every wheel, trackpad and scrollbar scroll
            cx.observe_in(&scroller, window, |this, _, window, cx| {
                this.maybe_load_older(window, cx)
            }),
        ];
        let checklist = cx.new(|cx| ChecklistPanel::new(runner.clone(), thread_id, cx));
        let queue = cx.new(|cx| QueuePanel::new(runner.clone(), thread_id, window, cx));
        let mut view = ThreadView {
            show_background: false,
            background_tick: None,
            first_failed: false,
            terminal: None,
            terminal_layout: Default::default(),
            find: None,
            collapsed_plan: None,
            runner,
            thread_id,
            scroller,
            rows: Vec::new(),
            question_draft: None,
            bodies: HashMap::new(),
            thinking: HashMap::new(),
            expanded: HashSet::new(),
            secret_inputs: HashMap::new(),
            revealed: HashSet::new(),
            saving: HashSet::new(),
            previews: HashMap::new(),
            link_previews: HashMap::new(),
            link_scanned: HashSet::new(),
            queued_previews: VecDeque::new(),
            loading_previews: 0,
            host_check: resolves_public,
            markdown_images: MarkdownImages::default(),
            marked_read_at: None,
            older_armed: true,
            checklist,
            queue,
            composer: None,
            file_viewer: None,
            _file_viewer_dismiss: None,
            _subscriptions: subscriptions,
        };
        view.refresh(window, cx);
        view
    }

    /// Resolves the images of Markdown shown in this view, fetching only from public hosts.
    pub(crate) fn image_source(
        &self,
    ) -> impl Fn(&SharedUri) -> ImageSource + Send + Sync + 'static {
        self.markdown_images.resolver(self.host_check)
    }

    pub fn thread_id(&self) -> ThreadId {
        self.thread_id
    }

    #[cfg(test)]
    fn has_preview(&self, id: AttachmentId) -> bool {
        matches!(self.previews.get(&id), Some(Preview::Ready(_)))
    }

    fn store(&self, cx: &App) -> Entity<RunnerStore> {
        self.runner.read(cx).store()
    }

    fn on_store_event(
        &mut self,
        _: &Entity<RunnerStore>,
        event: &StoreEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match *event {
            StoreEvent::ThreadUpdated(thread) | StoreEvent::EntryAdded { thread, .. }
                if thread == self.thread_id =>
            {
                self.refresh(window, cx);
            }
            StoreEvent::EntryUpdated { thread, ix } if thread == self.thread_id => {
                self.refresh(window, cx);
                self.update_texts(ix, cx);
                let message = self
                    .store(cx)
                    .read(cx)
                    .transcript(self.thread_id)
                    .and_then(|transcript| transcript.messages.get(ix))
                    .map(|message| message.id);
                if let Some(message) = message {
                    self.remeasure_message(message, cx);
                }
            }
            // a resumed stream sends no thread change, so a view opened offline loads page one here
            StoreEvent::ConnectionChanged => {
                if self.runner.read(cx).state() == ConnectionState::Connected {
                    // an image whose fetch failed while the connection was down is fetched again
                    self.previews
                        .retain(|_, preview| !matches!(preview, Preview::Failed));
                }
                self.refresh(window, cx);
            }
            _ => {}
        }
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store(cx);
        let connected = self.runner.read(cx).state() == ConnectionState::Connected;
        // A snapshot refetch drops loaded transcripts, so page one is fetched again here.
        if connected && !self.first_failed && store.read(cx).transcript(self.thread_id).is_none() {
            self.load_older(window, cx);
        }
        self.sync_rows(cx);
        self.jump_to_match(window, cx);
        self.ensure_text_states(cx);
        self.ensure_previews(cx);
        self.ensure_link_previews(cx);
        self.ensure_secret_inputs(window, cx);
        self.maybe_mark_read(window, cx);
        self.sync_composer(window, cx);
        self.sync_question(window, cx);
        cx.notify();
    }

    fn sync_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store(cx);
        let store = store.read(cx);
        let Some(thread) = store.thread(self.thread_id) else {
            return;
        };
        let running = is_working(store.latest_turn(self.thread_id));
        let (provider, model) = (thread.provider, thread.model.clone());
        let composer = match &self.composer {
            Some((composer, _)) => composer.clone(),
            None => {
                let runner = self.runner.clone();
                let thread = self.thread_id;
                let composer =
                    cx.new(|cx| Composer::new(runner, thread, Some(provider), model, window, cx));
                let subscription = cx.subscribe_in(&composer, window, Self::on_composer_event);
                self.composer = Some((composer.clone(), subscription));
                composer
            }
        };
        composer.update(cx, |composer, cx| composer.set_running(running, window, cx));
    }

    fn on_composer_event(
        &mut self,
        composer: &Entity<Composer>,
        event: &ComposerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ComposerEvent::Submit {
                content,
                model,
                attachment_ids,
                draft,
            } => {
                let mut command = SendMessage::new(
                    self.thread_id,
                    content.clone(),
                    model.clone(),
                    attachment_ids.clone(),
                );
                command.body.model_options = composer.read(cx).model_options.clone();
                let request = self
                    .runner
                    .update(cx, |runner, cx| runner.send(command, cx));
                let (composer, draft) = (composer.downgrade(), draft.clone());
                window
                    .spawn(cx, async move |cx| {
                        if let Err(error) = request.await {
                            // the window may have closed while the message was sent
                            cx.update(|window, cx| {
                                window.push_notification(
                                    Notification::error(error.user_message()),
                                    cx,
                                );
                                // give the draft back so a failed send loses nothing
                                composer
                                    .update(cx, |composer, cx| composer.restore(draft, window, cx))
                                    .ok();
                            })
                            .ok();
                        }
                    })
                    .detach();
            }
            ComposerEvent::Answer { text } => self.answer_question_text(text, window, cx),
            ComposerEvent::Stop => send(&self.runner, Interrupt::new(self.thread_id), window, cx),
        }
    }

    /// Keeps the scroller's rows in step with the transcript with one splice over the
    /// changed middle, so rows prepended by an older page keep the reader's place.
    fn sync_rows(&mut self, cx: &mut Context<Self>) {
        let store = self.store(cx);
        let store = store.read(cx);
        let ids: Vec<RowKey> = store
            .transcript(self.thread_id)
            .map(|transcript| {
                merge_rows(
                    &transcript.messages,
                    transcript.has_more,
                    &store.settled_questions(self.thread_id),
                )
            })
            .unwrap_or_default();
        if ids == self.rows {
            return;
        }
        let prefix = ids
            .iter()
            .zip(&self.rows)
            .take_while(|(new, old)| new == old)
            .count();
        let suffix = ids[prefix..]
            .iter()
            .rev()
            .zip(self.rows[prefix..].iter().rev())
            .take_while(|(new, old)| new == old)
            .count();
        let old_range = prefix..self.rows.len() - suffix;
        let count = ids.len() - prefix - suffix;
        let total = ids.len();
        self.scroller.update(cx, |scroller, cx| {
            if !scroller.splice(old_range, count, cx) {
                scroller.reset(total, cx);
            }
        });
        self.rows = ids;
    }

    /// A refetched page can hold text that grew during a gap with no delta for it, so
    /// existing states take the page's text too.
    fn ensure_text_states(&mut self, cx: &mut Context<Self>) {
        let store = self.store(cx);
        let Some(transcript) = store.read(cx).transcript(self.thread_id) else {
            return;
        };
        let texts: Vec<(MessageId, Option<String>, Option<String>)> = transcript
            .messages
            .iter()
            .map(|message| {
                let body = (message.role == Role::Assistant).then(|| message.content.clone());
                (message.id, body, message.thinking.clone())
            })
            .filter(|(_, body, thinking)| body.is_some() || thinking.is_some())
            .collect();
        for (id, body, thinking) in texts {
            if let Some(body) = body {
                set_or_insert(&mut self.bodies, id, &link_inline_file_paths(&body), cx);
            }
            if let Some(thinking) = thinking {
                set_or_insert(&mut self.thinking, id, &thinking, cx);
            }
        }
    }

    /// A streamed delta extends the text, which the text state appends instead of
    /// parsing the whole reply again.
    fn update_texts(&mut self, ix: usize, cx: &mut Context<Self>) {
        let store = self.store(cx);
        let Some(message) = store
            .read(cx)
            .transcript(self.thread_id)
            .and_then(|transcript| transcript.messages.get(ix))
            .cloned()
        else {
            return;
        };
        if let Some(body) = self.bodies.get(&message.id) {
            let text = link_inline_file_paths(&message.content);
            body.update(cx, |state, cx| state.set_text(&text, cx));
        }
        if let (Some(thinking), Some(text)) = (self.thinking.get(&message.id), &message.thinking) {
            thinking.update(cx, |state, cx| state.set_text(text, cx));
        }
    }

    fn ensure_secret_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let secrets: Vec<protocol::Secret> = self
            .store(cx)
            .read(cx)
            .pending_secrets(self.thread_id)
            .into_iter()
            .cloned()
            .collect();
        self.secret_inputs
            .retain(|id, _| secrets.iter().any(|secret| secret.id == *id));
        self.revealed
            .retain(|id| secrets.iter().any(|secret| secret.id == *id));
        self.saving
            .retain(|id| secrets.iter().any(|secret| secret.id == *id));
        for secret in secrets {
            if self.secret_inputs.contains_key(&secret.id) {
                continue;
            }
            let mut fields = Vec::new();
            let mut subscriptions = Vec::new();
            for field in &secret.fields {
                let placeholder = field.placeholder.clone();
                let input = cx.new(|cx| {
                    let state = InputState::new(window, cx).masked(true);
                    match placeholder {
                        Some(placeholder) => state.placeholder(placeholder),
                        None => state,
                    }
                });
                // Save is enabled only once every field has a value
                subscriptions.push(cx.subscribe(&input, |_, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                }));
                fields.push((field.name.clone(), input));
            }
            self.secret_inputs.insert(
                secret.id,
                SecretInputs {
                    fields,
                    _subscriptions: subscriptions,
                },
            );
        }
    }

    fn maybe_mark_read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.runner.read(cx).state() != ConnectionState::Connected {
            return;
        }
        let store = self.store(cx);
        let store = store.read(cx);
        let Some(thread) = store.thread(self.thread_id) else {
            return;
        };
        if self.marked_read_at == Some(thread.last_message_at) {
            return;
        }
        let pending = pending_input(store, self.thread_id);
        let unread = thread_status(
            thread,
            store.latest_turn(self.thread_id),
            pending,
            store.background_tasks(self.thread_id).next().is_some(),
        ) == ThreadStatus::Unread
            || thread.read_at < Some(thread.last_message_at);
        self.marked_read_at = Some(thread.last_message_at);
        if unread {
            send(
                &self.runner,
                UpdateThreadCmd::new(self.thread_id, ThreadAction::MarkRead),
                window,
                cx,
            );
        }
    }

    fn maybe_load_older(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (top, scrolled_up) = {
            let scroller = self.scroller.read(cx);
            (
                scroller.logical_scroll_top().item_ix,
                scroller.is_scrolled_up(),
            )
        };
        if top != 0 {
            self.older_armed = true;
            return;
        }
        if !self.older_armed || !scrolled_up {
            return;
        }
        let store = self.store(cx);
        let ready = store
            .read(cx)
            .transcript(self.thread_id)
            .is_some_and(|transcript| transcript.has_more && !transcript.loading_older);
        if !ready {
            return;
        }
        self.older_armed = false;
        self.load_older(window, cx);
    }

    fn load_older(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let thread = self.thread_id;
        let request = self
            .runner
            .update(cx, |runner, cx| runner.load_older(thread, cx));
        cx.spawn_in(window, async move |this, cx| {
            if let Err(error) = request.await {
                this.update_in(cx, |view, window, cx| {
                    if view.store(cx).read(cx).transcript(thread).is_none() {
                        view.first_failed = true;
                        cx.notify();
                    } else {
                        if let Some(f) = &mut view.find {
                            f.pending = None;
                        }
                        window.push_notification(Notification::error(error.user_message()), cx)
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    pub(crate) fn open_file(
        &mut self,
        link: FileLink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let runner = self.runner.clone();
        let thread = self.thread_id;
        let images = self.markdown_images.clone();
        let host_check = self.host_check;
        let viewer =
            cx.new(|cx| FileViewer::new(runner, thread, link, images, host_check, window, cx));
        self._file_viewer_dismiss = Some(cx.subscribe(&viewer, |this, _, _: &DismissEvent, cx| {
            this.file_viewer = None;
            this._file_viewer_dismiss = None;
            cx.notify();
        }));
        self.file_viewer = Some(viewer);
        cx.notify();
    }

    fn toggle(&mut self, key: &str, ix: usize, cx: &mut Context<Self>) {
        if !self.expanded.remove(key) {
            self.expanded.insert(key.to_string());
        }
        self.scroller.update(cx, |scroller, cx| {
            scroller.remeasure_items(ix..ix + 1, cx);
        });
        cx.notify();
    }

    fn remeasure_message(&mut self, message: MessageId, cx: &mut Context<Self>) {
        if let Some(ix) = self
            .rows
            .iter()
            .position(|key| *key == RowKey::Message(message))
        {
            self.scroller.update(cx, |scroller, cx| {
                scroller.remeasure_items(ix..ix + 1, cx);
            });
        }
    }
}

/// Opens or closes the disclosure `key` inside row `ix`.
pub(crate) fn toggle_listener(
    view: &Entity<ThreadView>,
    key: String,
    ix: usize,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let view = view.clone();
    move |_, _, cx| view.update(cx, |view, cx| view.toggle(&key, ix, cx))
}

fn page_one_loading(transcript: Option<&Transcript>) -> bool {
    transcript.is_none_or(|transcript| transcript.messages.is_empty() && transcript.loading_older)
}

impl Render for ThreadView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let store = self.store(cx);
        let store = store.read(cx);
        let Some(thread) = store.thread(self.thread_id) else {
            let text = if *store.connection() == ConnectionState::Connected {
                "Thread not found."
            } else {
                "Loading..."
            };
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .child(Label::new(text))
                .into_any_element();
        };
        let waiting = store
            .background_tasks(self.thread_id)
            .map(|t| t.started_at)
            .min()
            .map(|start| {
                use gpui_kit::component::{button::Button, h_flex};
                let elapsed = thread_list::status::elapsed(start, protocol::Timestamp::now());
                let mut bar =
                    v_flex().gap_2().child(
                        h_flex()
                            .gap_2()
                            .child(Label::new(format!("Waiting · {elapsed}")))
                            .child(Button::new("background-details").label("Details").on_click(
                                cx.listener(|v, _, _, cx| {
                                    v.show_background = !v.show_background;
                                    cx.notify();
                                }),
                            ))
                            .child(Button::new("stop-background").label("Stop").on_click(
                                cx.listener(|v, _, w, cx| {
                                    send(
                                        &v.runner,
                                        runner_client::commands::StopBackground::new(v.thread_id),
                                        w,
                                        cx,
                                    )
                                }),
                            )),
                    );
                if self.show_background {
                    let mut details = v_flex()
                        .id("background-output")
                        .max_h(px(160.))
                        .overflow_y_scroll();
                    for task in store.background_tasks(self.thread_id) {
                        details = details
                            .child(Label::new(task.description.clone()))
                            .children(task.last_tool.clone().map(Label::new))
                            .children(task.summary.clone().map(Label::new));
                    }
                    bar = bar.child(details);
                }
                column("background-slot").pb_2().child(bar)
            });
        if waiting.is_none() {
            self.background_tick = None;
            self.show_background = false;
        } else if self.background_tick.is_none() {
            self.background_tick = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(60))
                        .await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }));
        }
        let messages = if self.first_failed && store.transcript(self.thread_id).is_none() {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .child(Label::new("Couldn’t load this thread."))
                .child(
                    gpui_kit::component::button::Button::new("retry-page")
                        .label("Retry")
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.first_failed = false;
                            view.load_older(window, cx);
                            cx.notify();
                        })),
                )
                .into_any_element()
        } else if page_one_loading(store.transcript(self.thread_id)) {
            v_flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .child(Label::new("Loading..."))
                .into_any_element()
        } else {
            let row_view = view.clone();
            // An id the UI tests can scroll; the scroller itself registers none.
            div()
                .id("messages")
                .test_support()
                .flex_1()
                .min_h_0()
                .child(MessageScroller::new(
                    "message-scroller",
                    self.scroller.clone(),
                    move |ix, _, cx| message_row::render(&row_view, ix, cx),
                ))
                .into_any_element()
        };
        let secrets = store
            .pending_secrets(self.thread_id)
            .into_iter()
            .map(|secret| secret_card::render(self, &view, secret, cx))
            .collect::<Vec<_>>();

        let attention = if let Some(row) = store.open_approval(self.thread_id) {
            approval_card::render(&self.runner, row, cx)
        } else {
            match store.open_question(self.thread_id) {
                Some(question) => question_card::render(self, &view, question, cx),
                None => match store
                    .latest_turn(thread.id)
                    .and_then(|turn| turn.plan.as_ref())
                    .filter(|plan| plan.status == protocol::PlanStatus::Draft)
                    .or(thread.active_plan.as_ref())
                {
                    Some(plan) => plan_card::render(self, thread, plan, cx),
                    None => self.checklist.clone().into_any_element(),
                },
            }
        };
        let setup_alert = details_row::setup_alert(&self.runner, thread, store);
        let details = details_row::render(&self.runner, thread, store, cx);

        v_flex()
            .size_full()
            .items_center()
            .children(self.find_bar(cx))
            .child(
                column("messages-slot")
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(messages)
                    .children(self.file_viewer.clone()),
            )
            .when(!secrets.is_empty(), |stack| {
                stack.child(column("secrets-slot").gap_2().pb_2().children(secrets))
            })
            .child(column("queue-slot").pb_2().child(self.queue.clone()))
            .child(column("attention-slot").pb_2().child(attention))
            .children(setup_alert.map(|alert| column("setup-alert-slot").pb_2().child(alert)))
            .children(self.drawer(cx))
            .children(thread.forked_from.as_ref().map(|origin| {
                let title = store
                    .thread(origin.thread_id)
                    .map_or_else(|| origin.thread_id.0.to_string(), |t| t.title.clone());
                Label::new(format!("Forked from {title}"))
            }))
            .children(waiting)
            .child(
                column("composer-slot")
                    .pb_2()
                    .children(self.composer.as_ref().map(|(composer, _)| composer.clone())),
            )
            .child(column("details-slot").pb_2().child(details))
            .into_any_element()
    }
}

fn set_or_insert(
    states: &mut HashMap<MessageId, Entity<TextViewState>>,
    id: MessageId,
    text: &str,
    cx: &mut Context<ThreadView>,
) {
    match states.get(&id) {
        Some(state) => state.update(cx, |state, cx| state.set_text(text, cx)),
        None => {
            let state = cx.new(|cx| TextViewState::markdown(text, cx));
            states.insert(id, state);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use gpui_kit::base::test_support::texts;
    use gpui_kit::component::theme::{Theme, ThemeMode};
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AnyWindowHandle, Focusable as _, ScrollDelta, SharedString, TestAppContext, Window, point,
        px,
    };
    use runner_client::test_support::{
        FakeConnector, FakeDaemon, connect, sample, sample_value, sse_change,
    };
    use serde_json::json;
    use std::sync::Arc;

    pub(crate) struct Fixture {
        pub daemon: Arc<FakeDaemon>,
        pub runner: Entity<Runner>,
        pub view: Entity<ThreadView>,
        pub window: AnyWindowHandle,
        pub thread: ThreadId,
        pub stream: futures::channel::mpsc::UnboundedSender<String>,
        _client_dir: tempfile::TempDir,
    }

    /// The checklist panel reads the runner list's closed state, so the list must exist. The
    /// returned folder holds its file and goes away with the caller's binding.
    fn init_runner_list(cx: &mut App) -> tempfile::TempDir {
        let client_dir = tempfile::tempdir().unwrap();
        runner_client::runner_list::RunnerList::init(
            client_dir.path().join("client.json"),
            Arc::new(|_| FakeConnector::never()),
            cx,
        );
        client_dir
    }

    pub(crate) fn open_thread(cx: &mut TestAppContext) -> Fixture {
        open_thread_with(cx, sample_value("message-page.json"), |_| {})
    }

    /// The thread of message-page.json, unread (read_at before last_message_at), with `page` as
    /// page one (answers queue per key, so page one is a parameter, not a later `respond`);
    /// `script` adds daemon answers before the runner connects. The frozen page has
    /// `has_more: true`, but two short messages never scroll, so no `before=` request
    /// is sent unless a test scrolls.
    pub(crate) fn open_thread_with(
        cx: &mut TestAppContext,
        mut page: serde_json::Value,
        script: impl FnOnce(&FakeDaemon),
    ) -> Fixture {
        page["questions"] = json!([]);
        open_thread_with_questions(cx, page, json!([]), script)
    }

    /// Like `open_thread_with`, but the page's settled questions are kept and the snapshot
    /// holds `open_questions`.
    fn open_thread_with_questions(
        cx: &mut TestAppContext,
        page: serde_json::Value,
        open_questions: serde_json::Value,
        script: impl FnOnce(&FakeDaemon),
    ) -> Fixture {
        let client_dir = cx.update(|cx| {
            gpui_kit::init(cx);
            thread_list::init(cx);
            crate::init(cx);
            init_runner_list(cx)
        });
        let frozen: protocol::MessagePage = sample("message-page.json");
        let thread = frozen.messages[0].thread_id;
        let daemon = FakeDaemon::paired_with(thread_snapshot(thread, open_questions));
        daemon.respond(
            &format!("GET /api/threads/{}/messages", thread.0),
            if page.is_null() { 500 } else { 200 },
            page,
        );
        daemon.respond(
            &format!("PATCH /api/threads/{}", thread.0),
            204,
            serde_json::Value::Null,
        );
        script(&daemon);
        let stream = daemon.open_stream();
        let runner = connect(
            &daemon,
            FakeConnector::with(vec![Ok(4000)], vec!["p".into()]),
            cx,
        );
        let (window, view) = cx.update(|cx| {
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| ThreadView::new(runner.clone(), thread, window, cx))
            })
            .unwrap()
        });
        cx.run_until_parked();
        Fixture {
            daemon,
            runner,
            view,
            window,
            thread,
            stream,
            _client_dir: client_dir,
        }
    }

    fn thread_snapshot(thread: ThreadId, open_questions: serde_json::Value) -> serde_json::Value {
        let mut snapshot = sample_value("snapshot.json");
        snapshot["open_questions"] = open_questions;
        let mut row = snapshot["threads"][0].clone();
        row["id"] = json!(thread.0.to_string());
        row["read_at"] = json!("2026-12-01T00:00:00Z");
        row["last_message_at"] = json!("2026-12-02T00:00:00Z");
        snapshot["threads"] = json!([row]);
        snapshot
    }

    pub(crate) fn painted(window: &Window) -> Vec<String> {
        texts(window).iter().map(|t| t.text().to_string()).collect()
    }

    /// The row of a frozen `change-<entity>.json` sample.
    pub(crate) fn row<T: serde::de::DeserializeOwned>(name: &str) -> T {
        serde_json::from_value(sample_value(name)["row"]["row"].clone()).unwrap()
    }

    /// An upsert change for any row, with the change-log key `Entity::id()` gives it.
    pub(crate) fn upsert(sequence: i64, row: protocol::Entity) -> protocol::Change {
        protocol::Change {
            sequence,
            op: protocol::ChangeOp::Upsert,
            entity: row.kind(),
            entity_id: row.id(),
            row: Some(row),
            occurred_at: protocol::Timestamp::now(),
        }
    }

    pub(crate) fn push(
        fixture: &Fixture,
        sequence: i64,
        row: protocol::Entity,
        cx: &mut TestAppContext,
    ) {
        fixture
            .stream
            .unbounded_send(sse_change(&upsert(sequence, row)))
            .unwrap();
        cx.run_until_parked();
    }

    /// The PATCH bodies sent for this thread, oldest first (the first is the mark-read on open).
    pub(crate) fn thread_patches(fixture: &Fixture) -> Vec<protocol::ThreadAction> {
        fixture
            .daemon
            .requests()
            .into_iter()
            .filter(|r| r.0 == format!("PATCH /api/threads/{}", fixture.thread.0))
            .map(|r| {
                serde_json::from_slice::<protocol::UpdateThread>(&r.2)
                    .unwrap()
                    .action
            })
            .collect()
    }

    fn message_change(sequence: i64, message: &protocol::Message) -> protocol::Change {
        protocol::Change {
            sequence,
            op: protocol::ChangeOp::Upsert,
            entity: protocol::EntityKind::Message,
            entity_id: message.id.0.to_string(),
            row: Some(protocol::Entity::Message(message.clone())),
            occurred_at: message.created_at,
        }
    }

    fn tool_change(sequence: i64, event: &protocol::ToolEvent) -> protocol::Change {
        protocol::Change {
            sequence,
            op: protocol::ChangeOp::Upsert,
            entity: protocol::EntityKind::ToolEvent,
            entity_id: event.id.0.to_string(),
            row: Some(protocol::Entity::ToolEvent(event.clone())),
            occurred_at: event.started_at,
        }
    }

    #[gpui_kit::test]
    fn a_reply_finishing_while_the_thread_is_open_is_marked_read(cx: &mut TestAppContext) {
        let fixture = open_thread(cx);
        let mut thread: protocol::Thread = serde_json::from_value(
            thread_snapshot(fixture.thread, json!([]))["threads"][0].clone(),
        )
        .unwrap();
        thread.read_at = Some(thread.last_message_at);
        push(&fixture, 900, protocol::Entity::Thread(thread.clone()), cx);
        assert_eq!(thread_patches(&fixture).len(), 1, "read on open");

        thread.last_message_at = "2026-12-03T00:00:00Z".parse().unwrap();
        push(&fixture, 901, protocol::Entity::Thread(thread), cx);

        assert_eq!(
            thread_patches(&fixture),
            [
                protocol::ThreadAction::MarkRead,
                protocol::ThreadAction::MarkRead
            ]
        );
    }

    #[gpui_kit::test]
    fn opening_loads_messages_and_marks_read(cx: &mut TestAppContext) {
        let fixture = open_thread(cx);
        let page: protocol::MessagePage = sample("message-page.json");
        let patch = fixture
            .daemon
            .requests()
            .into_iter()
            .find(|r| r.0 == format!("PATCH /api/threads/{}", fixture.thread.0))
            .expect("mark read was sent");
        let body: protocol::UpdateThread = serde_json::from_slice(&patch.2).unwrap();
        assert_eq!(body.action, protocol::ThreadAction::MarkRead);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            let first_text = page
                .messages
                .iter()
                .find(|m| !m.content.is_empty())
                .unwrap()
                .content
                .lines()
                .next()
                .unwrap()
                .to_string();
            assert!(
                painted(window).iter().any(|t| t.contains(&first_text)),
                "{first_text}"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_streamed_reply_shows_text_thinking_tool_steps_and_notices(cx: &mut TestAppContext) {
        let fixture = open_thread(cx);
        let page: protocol::MessagePage = sample("message-page.json");
        let mut reply = page
            .messages
            .iter()
            .find(|m| m.role == protocol::Role::Assistant)
            .unwrap()
            .clone();
        reply.id = protocol::MessageId(ulid::Ulid::new());
        reply.content = "Working on it".into();
        reply.thinking = Some("Plan the change".into());
        reply.streaming = true;
        reply.events_truncated = true;
        reply.error = Some("The runner restarted during this reply.".into());
        let mut tool: protocol::ToolEvent =
            match sample::<protocol::Change>("change-tool-event.json").row {
                Some(protocol::Entity::ToolEvent(t)) => t,
                _ => panic!(),
            };
        tool.id = protocol::ToolEventId(ulid::Ulid::new());
        tool.message_id = reply.id;
        tool.task_id = None;
        tool.name = "commandExecution".into();
        tool.preview = Some("cargo test".into());
        tool.status = protocol::ToolStatus::Complete;
        tool.output = Some("test result: ok".into());
        tool.output_truncated = true;
        tool.risk_flagged = true;
        fixture
            .stream
            .unbounded_send(sse_change(&message_change(90_001, &reply)))
            .unwrap();
        fixture
            .stream
            .unbounded_send(sse_change(&tool_change(90_002, &tool)))
            .unwrap();
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            let text = painted(window);
            for expected in [
                "Working on it",
                "cargo test",
                "Some later steps were dropped to keep this reply within its size limit.",
                "The runner restarted during this reply.",
            ] {
                assert!(
                    text.iter().any(|t| t.contains(expected)),
                    "{expected}: {text:?}"
                );
            }
            assert!(
                !text.iter().any(|t| t == "Flagged"),
                "a running reply shows one live line, not its steps"
            );
        })
        .unwrap();
        reply.streaming = false;
        push(
            &fixture,
            90_003,
            protocol::Entity::Message(reply.clone()),
            cx,
        );
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                painted(window)
                    .iter()
                    .any(|t| t == "Worked for 30s · 1 step"),
                "{:?}",
                painted(window)
            );
            window.click(SharedString::from(format!("activity-{}", reply.id.0)), cx);
            window.render_frame(cx);
            window.click(SharedString::from(format!("tool-{}", tool.id.0)), cx);
            window.render_frame(cx);
            let text = painted(window);
            for expected in ["Flagged", "test result: ok", "Output shortened to fit."] {
                assert!(
                    text.iter().any(|t| t.contains(expected)),
                    "{expected}: {text:?}"
                );
            }
            assert!(
                !text.iter().any(|t| t == "Plan the change"),
                "reasoning starts collapsed"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_refetch_paints_the_reply_that_finished_during_the_gap(cx: &mut TestAppContext) {
        let fixture = open_thread(cx);
        let page: protocol::MessagePage = sample("message-page.json");
        let last = page.messages.last().unwrap();
        let mut reply = last.clone();
        reply.id = protocol::MessageId(ulid::Ulid::from_parts(last.id.0.timestamp_ms() + 1, 0));
        reply.content = "Working on it".into();
        reply.thinking = Some("Plan the change".into());
        reply.streaming = true;
        push(
            &fixture,
            90_001,
            protocol::Entity::Message(reply.clone()),
            cx,
        );

        reply.content = "Working on it. All tests pass.".into();
        reply.thinking = Some("Plan the change, then run the tests".into());
        reply.streaming = false;
        let mut later_page = sample_value("message-page.json");
        later_page["messages"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::to_value(&reply).unwrap());
        let mut later = thread_snapshot(fixture.thread, json!([]));
        later["sequence"] = json!(later["sequence"].as_i64().unwrap() + 100_000);
        fixture.daemon.respond("GET /api/snapshot", 200, later);
        fixture.daemon.respond(
            &format!("GET /api/threads/{}/messages", fixture.thread.0),
            200,
            later_page,
        );
        let _reopened = fixture.daemon.open_stream();
        fixture
            .stream
            .unbounded_send(
                "event: snapshot_required\ndata: {\"type\":\"snapshot_required\"}\n\n".into(),
            )
            .unwrap();
        cx.run_until_parked();

        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            window.click(SharedString::from(format!("reasoning-{}", reply.id.0)), cx);
            window.render_frame(cx);
            let text = painted(window);
            for expected in [
                "Working on it. All tests pass.",
                "Plan the change, then run the tests",
            ] {
                assert!(
                    text.iter().any(|t| t.contains(expected)),
                    "{expected}: {text:?}"
                );
            }
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn an_out_of_order_message_keeps_the_scroller_in_step(cx: &mut TestAppContext) {
        let fixture = open_thread(cx);
        let page: protocol::MessagePage = sample("message-page.json");
        let last = page.messages.last().unwrap().clone();
        let at = |offset: u64| {
            let mut m = last.clone();
            m.id =
                protocol::MessageId(ulid::Ulid::from_parts(last.id.0.timestamp_ms() + offset, 0));
            m.content = format!("message +{offset}");
            m
        };
        fixture
            .stream
            .unbounded_send(sse_change(&message_change(90_051, &at(2))))
            .unwrap();
        // older id, arrives later
        fixture
            .stream
            .unbounded_send(sse_change(&message_change(90_052, &at(1))))
            .unwrap();
        cx.run_until_parked();
        fixture.view.read_with(cx, |view, cx| {
            let transcript = view
                .runner
                .read(cx)
                .store()
                .read(cx)
                .transcript(fixture.thread)
                .unwrap()
                .messages
                .len();
            assert_eq!(view.scroller.read(cx).item_count(), transcript);
        });
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            let text = painted(window);
            let (one, two) = (
                text.iter().position(|t| t == "message +1").unwrap(),
                text.iter().position(|t| t == "message +2").unwrap(),
            );
            assert!(one < two, "rows paint in id order");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn image_attachments_are_fetched_once_into_a_preview(cx: &mut TestAppContext) {
        let page: protocol::MessagePage = sample("message-page.json");
        let image = page
            .attachments
            .iter()
            .find(|a| a.mime.starts_with("image/"))
            .expect("sample page has an image attachment")
            .clone();
        let key = format!("GET /api/attachments/{}", image.id.0);
        // Bytes are opaque here: the test checks the fetch and the stored preview, not image decoding.
        let fixture = open_thread_with(cx, sample_value("message-page.json"), |daemon| {
            daemon.respond_bytes(&key, 200, &image.mime, b"image bytes".to_vec())
        });
        fixture
            .view
            .read_with(cx, |view, _| assert!(view.has_preview(image.id)));

        let mut user = page
            .messages
            .iter()
            .find(|m| m.id == image.message_id.unwrap())
            .unwrap()
            .clone();
        user.content.push_str(" (edited)");
        fixture
            .stream
            .unbounded_send(sse_change(&message_change(90_100, &user)))
            .unwrap();
        cx.run_until_parked();
        assert_eq!(
            fixture
                .daemon
                .requests()
                .iter()
                .filter(|r| r.0 == key)
                .count(),
            1,
            "bytes are fetched once per attachment"
        );
    }

    #[gpui_kit::test]
    fn a_preview_that_failed_is_fetched_again_after_a_reconnect(cx: &mut TestAppContext) {
        let page: protocol::MessagePage = sample("message-page.json");
        let image = page
            .attachments
            .iter()
            .find(|a| a.mime.starts_with("image/"))
            .expect("sample page has an image attachment")
            .clone();
        let key = format!("GET /api/attachments/{}", image.id.0);
        let fixture = open_thread_with(cx, sample_value("message-page.json"), |daemon| {
            daemon.respond(&key, 500, serde_json::Value::Null);
            daemon.respond_bytes(&key, 200, &image.mime, b"image bytes".to_vec());
        });
        fixture
            .view
            .read_with(cx, |view, _| assert!(!view.has_preview(image.id)));

        for state in [
            ConnectionState::Reconnecting { attempt: 1 },
            ConnectionState::Connected,
        ] {
            fixture
                .runner
                .update(cx, |r, cx| r.set_state_for_test(state, cx));
            cx.run_until_parked();
        }
        fixture
            .view
            .read_with(cx, |view, _| assert!(view.has_preview(image.id)));
        assert_eq!(
            fixture
                .daemon
                .requests()
                .iter()
                .filter(|r| r.0 == key)
                .count(),
            2
        );
    }

    #[gpui_kit::test]
    fn subagent_cards_nest_their_tool_steps(cx: &mut TestAppContext) {
        let fixture = open_thread(cx);
        let page: protocol::MessagePage = sample("message-page.json");
        let reply = page
            .messages
            .iter()
            .find(|m| m.role == protocol::Role::Assistant)
            .unwrap()
            .clone();
        let mut task: protocol::Task = row("change-task.json");
        task.id = protocol::TaskId::new();
        task.message_id = reply.id;
        task.parent_task_id = None;
        task.description = "Survey the crate".into();
        task.status = protocol::TaskStatus::Completed;
        task.subagent_type = Some("explorer".into());
        task.last_tool = Some("Grep".into());
        task.summary = Some("Found three callers".into());
        let mut step: protocol::ToolEvent = row("change-tool-event.json");
        step.id = protocol::ToolEventId::new();
        step.message_id = reply.id;
        step.task_id = Some(task.id);
        step.name = "Read".into();
        step.preview = None;
        step.status = protocol::ToolStatus::Running;
        push(&fixture, 90_201, protocol::Entity::Task(task.clone()), cx);
        push(&fixture, 90_202, protocol::Entity::ToolEvent(step), cx);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            let text = painted(window);
            assert!(text.iter().any(|t| t == "Survey the crate"), "{text:?}");
            assert!(text.iter().any(|t| t == "Completed"));
            assert!(
                !text.iter().any(|t| t.contains("Found three callers")),
                "details start collapsed"
            );
            window.click(SharedString::from(format!("subagent-{}", task.id.0)), cx);
            window.render_frame(cx);
            let text = painted(window);
            for expected in ["explorer", "Grep", "Found three callers"] {
                assert!(
                    text.iter().any(|t| t.contains(expected)),
                    "{expected}: {text:?}"
                );
            }
            assert!(
                text.iter()
                    .any(|t| t.starts_with("Worked for ") && t.ends_with(" · 1 step")),
                "the subagent's own activity summary: {text:?}"
            );
            assert!(
                !text.iter().any(|t| t == "Tracking ended · Read"),
                "nested steps start collapsed"
            );
            window.click(
                SharedString::from(format!("subagent-activity-{}", task.id.0)),
                cx,
            );
            window.render_frame(cx);
            assert!(
                painted(window).iter().any(|t| t == "Tracking ended · Read"),
                "a running step under a finished subagent"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_reply_step_does_not_hide_the_subagents_last_tool(cx: &mut TestAppContext) {
        let fixture = open_thread(cx);
        let reply = page_reply();
        let mut task: protocol::Task = row("change-task.json");
        task.id = protocol::TaskId::new();
        task.message_id = reply.id;
        task.parent_task_id = None;
        task.status = protocol::TaskStatus::Completed;
        task.subagent_type = Some("explorer".into());
        task.last_tool = Some("Grep".into());
        let mut reply_step: protocol::ToolEvent = row("change-tool-event.json");
        reply_step.id = protocol::ToolEventId::new();
        reply_step.message_id = reply.id;
        reply_step.task_id = None;
        reply_step.name = "Grep".into();
        push(&fixture, 90_211, protocol::Entity::Task(task.clone()), cx);
        push(
            &fixture,
            90_212,
            protocol::Entity::ToolEvent(reply_step),
            cx,
        );
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            window.click(SharedString::from(format!("subagent-{}", task.id.0)), cx);
            window.render_frame(cx);
            let text = painted(window);
            assert!(
                text.iter()
                    .any(|t| t.contains("explorer") && t.contains("Grep")),
                "{text:?}"
            );
        })
        .unwrap();
    }

    fn fixture_worktree() -> protocol::Worktree {
        sample::<protocol::Snapshot>("snapshot.json").worktrees[0].clone()
    }

    #[gpui_kit::test]
    fn details_row_shows_worktree_branch_and_setup_alert(cx: &mut TestAppContext) {
        let mut worktree = fixture_worktree();
        let key = format!("POST /api/worktrees/{}/setup", worktree.id.0);
        let fixture = open_thread_with(cx, sample_value("message-page.json"), |daemon| {
            daemon.respond(&key, 204, serde_json::Value::Null)
        });
        worktree.setup_status = protocol::SetupStatus::Failed;
        worktree.setup_error = Some("npm ci exited 1".into());
        push(
            &fixture,
            90_301,
            protocol::Entity::Worktree(worktree.clone()),
            cx,
        );
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            let text = painted(window);
            assert!(text.contains(&worktree.name), "{text:?}");
            assert!(text.contains(&worktree.branch));
            assert!(text.iter().any(|t| t == "Worktree setup failed"));
            assert!(text.iter().any(|t| t.contains("npm ci exited 1")));
            assert!(
                !text.contains(&fixture_thread().title),
                "the thread title is not painted"
            );
            window.click("retry-setup", cx);
        })
        .unwrap();
        cx.run_until_parked();
        let (_, _, body) = fixture
            .daemon
            .requests()
            .into_iter()
            .find(|r| r.0 == key)
            .expect("retry sent");
        assert!(serde_json::from_slice::<protocol::CommandOnly>(&body).is_ok());
    }

    #[gpui_kit::test]
    fn details_row_shows_runner_offline_and_creating_worktree(cx: &mut TestAppContext) {
        let fixture = open_thread(cx);
        let mut worktree = fixture_worktree();
        worktree.path = None;
        push(
            &fixture,
            90_311,
            protocol::Entity::Worktree(worktree.clone()),
            cx,
        );
        let mut turn = sample::<protocol::Snapshot>("snapshot.json").turns[0].clone();
        turn.thread_id = fixture.thread;
        turn.status = protocol::TurnStatus::Running;
        push(&fixture, 90_312, protocol::Entity::Turn(turn), cx);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            let text = painted(window);
            assert!(text.iter().any(|t| t == "Creating worktree"), "{text:?}");
            assert!(!text.iter().any(|t| t == "Runner offline"));
            assert!(window.try_find("retry-setup").is_none());
        })
        .unwrap();

        worktree.path = Some("/home/ekko/.vktr/worktrees/ready".into());
        push(&fixture, 90_313, protocol::Entity::Worktree(worktree), cx);
        fixture.runner.update(cx, |r, cx| {
            r.set_state_for_test(ConnectionState::Reconnecting { attempt: 1 }, cx)
        });
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            let text = painted(window);
            assert!(!text.iter().any(|t| t == "Creating worktree"), "{text:?}");
            assert!(text.iter().any(|t| t == "Runner offline"));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn pr_badges_open_and_remove(cx: &mut TestAppContext) {
        let mut link: protocol::PrLink = row("change-pr-link.json");
        let remove = format!("DELETE /api/pr-links/{}", link.id.0);
        let fixture = open_thread_with(cx, sample_value("message-page.json"), |daemon| {
            daemon.respond(&remove, 204, serde_json::Value::Null)
        });
        link.thread_id = fixture.thread;
        push(&fixture, 90_321, protocol::Entity::PrLink(link.clone()), cx);
        let worktree = fixture_worktree();
        push(
            &fixture,
            90_322,
            protocol::Entity::Worktree(worktree.clone()),
            cx,
        );
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            let badge = format!("#{} open", link.number);
            let snapshots = texts(window);
            let left_of = |text: &str| {
                snapshots
                    .iter()
                    .find(|snapshot| snapshot.text() == text)
                    .unwrap_or_else(|| panic!("{text} not painted"))
                    .bounds()
                    .left()
            };
            assert!(
                left_of(&badge) < left_of(&worktree.name),
                "the badge sits on the start side"
            );
            window.find(format!("pr-{}", link.id.0));
            window.click(format!("remove-pr-{}", link.id.0), cx);
        })
        .unwrap();
        cx.run_until_parked();
        let (_, _, body) = fixture
            .daemon
            .requests()
            .into_iter()
            .find(|r| r.0 == remove)
            .expect("removal sent");
        assert!(serde_json::from_slice::<protocol::CommandOnly>(&body).is_ok());
    }

    #[gpui_kit::test]
    fn stack_order_follows_the_harness(cx: &mut TestAppContext) {
        let mut secret = fixture_secret();
        let fixture = open_with_secret_routes(cx, &secret);
        secret.thread_id = fixture.thread;
        push(&fixture, 90_331, protocol::Entity::Secret(secret), cx);
        let mut queued: protocol::QueuedMessage = row("change-queued-message.json");
        queued.thread_id = fixture.thread;
        push(
            &fixture,
            90_332,
            protocol::Entity::QueuedMessage(queued),
            cx,
        );
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            let tops: Vec<_> = [
                "secrets-slot",
                "queue-slot",
                "attention-slot",
                "composer-slot",
                "thread-actions",
            ]
            .into_iter()
            .map(|id| window.find(id).bounds().top())
            .collect();
            assert!(tops.windows(2).all(|pair| pair[0] < pair[1]), "{tops:?}");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn opening_while_reconnecting_loads_page_one_once_connected(cx: &mut TestAppContext) {
        let _client_dir = cx.update(|cx| {
            gpui_kit::init(cx);
            thread_list::init(cx);
            crate::init(cx);
            init_runner_list(cx)
        });
        let page: protocol::MessagePage = sample("message-page.json");
        let thread = page.messages[0].thread_id;
        let key = format!("GET /api/threads/{}/messages", thread.0);
        let daemon = FakeDaemon::paired_with(thread_snapshot(thread, json!([])));
        let mut page_one = sample_value("message-page.json");
        page_one["questions"] = json!([]);
        daemon.respond(&key, 200, page_one);
        daemon.respond(
            &format!("PATCH /api/threads/{}", thread.0),
            204,
            serde_json::Value::Null,
        );
        let _stream = daemon.open_stream();
        let runner = connect(
            &daemon,
            FakeConnector::with(vec![Ok(4000)], vec!["p".into()]),
            cx,
        );
        runner.update(cx, |r, cx| {
            r.set_state_for_test(ConnectionState::Reconnecting { attempt: 1 }, cx)
        });
        let (window, _view) = cx.update(|cx| {
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| ThreadView::new(runner.clone(), thread, window, cx))
            })
            .unwrap()
        });
        cx.run_until_parked();
        let page_requests = || daemon.requests().into_iter().filter(|r| r.0 == key).count();
        assert_eq!(page_requests(), 0);

        runner.update(cx, |r, cx| {
            r.set_state_for_test(ConnectionState::Connected, cx)
        });
        cx.run_until_parked();
        assert_eq!(page_requests(), 1);
        let first_text = page
            .messages
            .iter()
            .find(|m| !m.content.is_empty())
            .unwrap()
            .content
            .lines()
            .next()
            .unwrap()
            .to_string();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let text = painted(window);
            assert!(text.iter().any(|t| t.contains(&first_text)), "{text:?}");
        })
        .unwrap();
    }

    fn fixture_secret() -> protocol::Secret {
        sample::<protocol::Snapshot>("snapshot.json").pending_secrets[0].clone()
    }

    fn open_with_secret_routes(cx: &mut TestAppContext, secret: &protocol::Secret) -> Fixture {
        let (answer, decline) = (
            format!("POST /api/secrets/{}/answer", secret.id.0),
            format!("POST /api/secrets/{}/decline", secret.id.0),
        );
        open_thread_with(cx, sample_value("message-page.json"), |daemon| {
            daemon.respond(&answer, 204, serde_json::Value::Null);
            daemon.respond(&decline, 204, serde_json::Value::Null);
        })
    }

    #[gpui_kit::test]
    fn a_secret_card_saves_its_fields(cx: &mut TestAppContext) {
        let secret = fixture_secret();
        let field = secret.fields[0].clone();
        let host = secret
            .url
            .as_deref()
            .unwrap()
            .split('/')
            .nth(2)
            .unwrap()
            .to_string();
        let fixture = open_with_secret_routes(cx, &secret);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            let text = painted(window);
            for expected in [
                secret.label.as_str(),
                secret.reason.as_str(),
                field.label.as_str(),
                &format!("Open {host}"),
            ] {
                assert!(text.iter().any(|t| t == expected), "{expected}: {text:?}");
            }
            let save = format!("secret-save-{}", secret.id.0);
            assert_eq!(
                window.find(save.clone()).disabled(),
                Some(true),
                "Save is disabled while a field is empty"
            );
            window.click(format!("secret-field-{}-{}", secret.id.0, field.name), cx);
            window.input("sk_test_123", cx);
            window.click(save, cx);
        })
        .unwrap();
        cx.run_until_parked();
        let (_, _, body) = fixture
            .daemon
            .requests()
            .into_iter()
            .find(|r| r.0.ends_with("/answer"))
            .expect("answer sent");
        let body: protocol::AnswerSecret = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            body.values,
            std::collections::BTreeMap::from([(field.name, "sk_test_123".to_string())])
        );
    }

    #[gpui_kit::test]
    fn a_secret_card_declines(cx: &mut TestAppContext) {
        let secret = fixture_secret();
        let fixture = open_with_secret_routes(cx, &secret);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            window.click(format!("secret-decline-{}", secret.id.0), cx);
        })
        .unwrap();
        cx.run_until_parked();
        let (_, _, body) = fixture
            .daemon
            .requests()
            .into_iter()
            .find(|r| r.0.ends_with("/decline"))
            .expect("decline sent");
        assert!(serde_json::from_slice::<protocol::CommandOnly>(&body).is_ok());
    }

    fn fill_and_save(fixture: &Fixture, secret: &protocol::Secret, cx: &mut TestAppContext) {
        let field = &secret.fields[0];
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            window.click(format!("secret-field-{}-{}", secret.id.0, field.name), cx);
            window.input("sk_test_123", cx);
            window.click(format!("secret-save-{}", secret.id.0), cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn painted_now(window: AnyWindowHandle, cx: &mut TestAppContext) -> Vec<String> {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            painted(window)
        })
        .unwrap()
    }

    #[gpui_kit::test]
    fn saving_shows_waiting_for_the_runner_until_the_secret_leaves(cx: &mut TestAppContext) {
        let secret = fixture_secret();
        let fixture = open_with_secret_routes(cx, &secret);
        fill_and_save(&fixture, &secret, cx);
        let waiting = format!("secret-waiting-{}", secret.id.0);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find(waiting.clone()).label(),
                Some("Waiting for the runner")
            );
            assert!(
                !is_painted(window, "Waiting for the runner"),
                "the spinner carries the words as its label only"
            );
        })
        .unwrap();
        cx.update_window(fixture.window, |_, window, _| {
            let save = window.find(format!("secret-save-{}", secret.id.0));
            assert_eq!(save.disabled(), Some(true));
            let decline = window.find(format!("secret-decline-{}", secret.id.0));
            assert_eq!(decline.disabled(), Some(true));
        })
        .unwrap();

        let mut saved = secret.clone();
        saved.status = protocol::SecretStatus::Saved;
        push(&fixture, 90_341, protocol::Entity::Secret(saved), cx);
        let text = painted_now(fixture.window, cx);
        cx.update_window(fixture.window, |_, window, _| {
            assert!(window.try_find(waiting.clone()).is_none());
        })
        .unwrap();
        assert!(!text.contains(&secret.label), "{text:?}");
    }

    #[gpui_kit::test]
    fn a_failed_save_clears_waiting(cx: &mut TestAppContext) {
        let secret = fixture_secret();
        let fixture = open_thread_with(cx, sample_value("message-page.json"), |daemon| {
            daemon.respond(
                &format!("POST /api/secrets/{}/answer", secret.id.0),
                409,
                sample_value("command-error.json"),
            );
        });
        fill_and_save(&fixture, &secret, cx);
        painted_now(fixture.window, cx);
        cx.update_window(fixture.window, |_, window, cx| {
            assert!(
                window
                    .try_find(format!("secret-waiting-{}", secret.id.0))
                    .is_none()
            );
            assert_eq!(window.notifications(cx).len(), 1);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_secret_error_shows_as_an_alert(cx: &mut TestAppContext) {
        let secret = fixture_secret();
        let fixture = open_with_secret_routes(cx, &secret);
        let mut failed = secret.clone();
        failed.error = Some("The runner couldn't write the file.".into());
        push(&fixture, 90_342, protocol::Entity::Secret(failed), cx);
        assert!(
            painted_now(fixture.window, cx)
                .iter()
                .any(|t| t == "The runner couldn't write the file.")
        );
    }

    #[gpui_kit::test]
    fn offline_disables_save(cx: &mut TestAppContext) {
        let secret = fixture_secret();
        let fixture = open_with_secret_routes(cx, &secret);
        let field = secret.fields[0].clone();
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            window.click(format!("secret-field-{}-{}", secret.id.0, field.name), cx);
            window.input("sk_test_123", cx);
            window.render_frame(cx);
            let save = window.find(format!("secret-save-{}", secret.id.0));
            assert_ne!(save.disabled(), Some(true), "online, a filled card saves");
        })
        .unwrap();
        drop(fixture.stream);
        cx.run_until_parked();
        let text = painted_now(fixture.window, cx);
        assert!(text.iter().any(|t| t == "Runner offline"), "{text:?}");
        cx.update_window(fixture.window, |_, window, _| {
            let save = window.find(format!("secret-save-{}", secret.id.0));
            assert_eq!(save.disabled(), Some(true));
        })
        .unwrap();
    }

    fn limited_turn(resets_at: Option<&str>) -> protocol::Turn {
        let mut turn = sample::<protocol::Snapshot>("snapshot.json").turns[0].clone();
        turn.status = protocol::TurnStatus::Failed;
        turn.usage_limited = true;
        turn.usage_resets_at = resets_at.map(|at| at.parse().unwrap());
        turn
    }

    #[gpui_kit::test]
    fn background_details_and_stop_remain_available_beside_the_composer(cx: &mut TestAppContext) {
        let fixture = open_thread_with(cx, sample_value("message-page.json"), |daemon| {
            let thread = sample::<protocol::MessagePage>("message-page.json").messages[0].thread_id;
            daemon.respond(
                &format!("POST /api/threads/{}/background/stop", thread.0),
                204,
                serde_json::Value::Null,
            );
        });
        let mut task: protocol::Task = row("change-task.json");
        task.thread_id = fixture.thread;
        task.background = true;
        task.started_at = protocol::Timestamp::now();
        task.status = protocol::TaskStatus::Running;
        task.description = "watch the log".into();
        task.summary = Some("ready for changes".into());
        push(&fixture, 90_501, protocol::Entity::Task(task.clone()), cx);
        assert!(painted_has(&fixture, "Waiting · 0m", cx));
        assert!(
            fixture
                .view
                .read_with(cx, |view, _| view.composer.is_some())
        );
        cx.update_window(fixture.window, |_, window, cx| {
            window.click("background-details", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(painted_has(&fixture, "watch the log", cx));
        assert!(painted_has(&fixture, "ready for changes", cx));
        cx.update_window(fixture.window, |_, window, cx| {
            window.click("stop-background", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(fixture.daemon.requests().iter().filter(|r| r.0 == format!("POST /api/threads/{}/background/stop", fixture.thread.0)).count(), 1);
        task.status = protocol::TaskStatus::Stopped;
        push(&fixture, 90_502, protocol::Entity::Task(task), cx);
        assert!(!painted_has(&fixture, "Waiting · 0m", cx));
        assert!(!painted_has(&fixture, "ready for changes", cx));
    }

    #[gpui_kit::test]
    fn the_composer_sends_stops_and_shows_the_queue(cx: &mut TestAppContext) {
        let fixture = open_thread_with(cx, sample_value("message-page.json"), |daemon| {
            let thread = sample::<protocol::MessagePage>("message-page.json").messages[0].thread_id;
            for route in ["messages", "interrupt"] {
                daemon.respond(
                    &format!("POST /api/threads/{}/{route}", thread.0),
                    204,
                    serde_json::Value::Null,
                );
            }
        });
        let composer = fixture
            .view
            .read_with(cx, |view, _| view.composer.as_ref().map(|(c, _)| c.clone()))
            .expect("the composer opens with the thread");
        let input = composer.read_with(cx, |composer, _| composer.input_element_id());
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            window.click(input.clone(), cx);
            window.input("hello", cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        let (_, _, body) = fixture
            .daemon
            .requests()
            .into_iter()
            .find(|r| r.0 == format!("POST /api/threads/{}/messages", fixture.thread.0))
            .expect("the message was sent");
        let body: protocol::SendMessage = serde_json::from_slice(&body).unwrap();
        assert_eq!(body.content, "hello");
        assert_eq!(body.model, fixture_thread().model);
        assert!(body.attachment_ids.is_empty());

        let mut turn = sample::<protocol::Snapshot>("snapshot.json").turns[0].clone();
        turn.thread_id = fixture.thread;
        turn.status = protocol::TurnStatus::Running;
        push(&fixture, 90_501, protocol::Entity::Turn(turn), cx);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("composer-stop", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(
            fixture
                .daemon
                .requests()
                .iter()
                .any(|r| r.0 == format!("POST /api/threads/{}/interrupt", fixture.thread.0))
        );

        let mut queued: protocol::QueuedMessage = row("change-queued-message.json");
        queued.thread_id = fixture.thread;
        push(
            &fixture,
            90_502,
            protocol::Entity::QueuedMessage(queued.clone()),
            cx,
        );
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window
                    .try_find(format!("queue-send-now-{}", queued.id.0))
                    .is_some()
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_refused_send_gives_back_the_draft_and_its_attachments(cx: &mut TestAppContext) {
        let fixture = open_thread_with(cx, sample_value("message-page.json"), |daemon| {
            let thread = sample::<protocol::MessagePage>("message-page.json").messages[0].thread_id;
            let mut error = sample_value("command-error.json");
            error["message"] = "Write a message first.".into();
            daemon.respond(
                &format!("POST /api/threads/{}/messages", thread.0),
                422,
                error,
            );
            let attachment = sample_value("change-attachment.json")["row"]["row"].clone();
            daemon.respond(
                &format!("POST /api/attachments?thread_id={}&name=notes.md", thread.0),
                201,
                attachment,
            );
        });
        let composer = fixture
            .view
            .read_with(cx, |view, _| view.composer.as_ref().map(|(c, _)| c.clone()))
            .expect("the composer opens with the thread");
        let input = composer.read_with(cx, |composer, _| composer.input_element_id());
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
            window.click(input.clone(), cx);
            window.input("see attached", cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(
            fixture
                .daemon
                .requests()
                .iter()
                .any(|r| r.0 == format!("POST /api/threads/{}/messages", fixture.thread.0)),
            "the message was sent"
        );
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find(input.clone()).value(), Some("see attached"));
        })
        .unwrap();
        assert_eq!(composer.read_with(cx, |c, _| c.attachment_count()), 1);
    }

    fn fixture_thread() -> protocol::Thread {
        sample::<protocol::Snapshot>("snapshot.json").threads[0].clone()
    }

    #[gpui_kit::test]
    fn the_usage_limit_card_offers_continue_then_cancel(cx: &mut TestAppContext) {
        let fixture = open_thread(cx);
        push(
            &fixture,
            90_401,
            protocol::Entity::Turn(limited_turn(Some("2099-01-01T10:00:00Z"))),
            cx,
        );
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(painted(window).iter().any(|t| t == "Continue on reset"));
            window.click("continue-on-reset", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            thread_patches(&fixture).last(),
            Some(&protocol::ThreadAction::ContinueOnReset)
        );

        let mut thread = fixture_thread();
        thread.continue_at = Some("2099-01-01T10:00:00Z".parse().unwrap());
        push(
            &fixture,
            90_402,
            protocol::Entity::Thread(thread.clone()),
            cx,
        );
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                painted(window)
                    .iter()
                    .any(|t| t.starts_with("Continues automatically at "))
            );
            window.click("cancel-continue", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            thread_patches(&fixture).last(),
            Some(&protocol::ThreadAction::CancelContinue)
        );

        thread.continue_at = None;
        push(&fixture, 90_403, protocol::Entity::Thread(thread), cx);
        push(
            &fixture,
            90_404,
            protocol::Entity::Turn(limited_turn(None)),
            cx,
        );
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                painted(window)
                    .iter()
                    .any(|t| t == "Waiting for the usage limit to reset.")
            );
        })
        .unwrap();
    }

    /// A Codex usage limit ends the turn the same way, so the same card shows.
    #[gpui_kit::test]
    fn the_usage_limit_card_shows_for_codex_too(cx: &mut TestAppContext) {
        let fixture = open_thread(cx);
        let mut thread = fixture_thread();
        thread.provider = protocol::Provider::Codex;
        thread.model = protocol::catalog::models(protocol::Provider::Codex)[0]
            .id
            .to_string();
        push(&fixture, 90_411, protocol::Entity::Thread(thread), cx);
        push(
            &fixture,
            90_412,
            protocol::Entity::Turn(limited_turn(Some("2099-01-01T10:00:00Z"))),
            cx,
        );
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(painted(window).iter().any(|t| t == "Continue on reset"));
        })
        .unwrap();
    }

    /// Page one: the frozen page with `has_more: true` and messages long enough to scroll.
    fn tall_page() -> serde_json::Value {
        let mut page = sample_value("message-page.json");
        for message in page["messages"].as_array_mut().unwrap() {
            message["content"] = json!("line\n\n".repeat(100));
        }
        page["has_more"] = json!(true);
        page
    }

    /// Two messages older than page one's first, fresh ids, no checklist, `has_more: false`.
    fn older_page(first: protocol::MessageId) -> serde_json::Value {
        let mut page = sample_value("message-page.json");
        let earlier = first.0.timestamp_ms() - 60_000;
        for (n, message) in page["messages"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .enumerate()
        {
            message["id"] = json!(ulid::Ulid::from_parts(earlier + n as u64, 0).to_string());
            message["content"] = json!(format!("older message {n}"));
        }
        for field in [
            "tool_events",
            "tasks",
            "attachments",
            "checklist_tasks",
            "checklist_agent_runs",
        ] {
            page[field] = json!([]);
        }
        page["checklist"] = serde_json::Value::Null;
        page["has_more"] = json!(false);
        page
    }

    fn before_requests(fixture: &Fixture) -> usize {
        fixture
            .daemon
            .requests()
            .iter()
            .filter(|r| r.0.contains("/messages?before="))
            .count()
    }

    /// Two wheel events, as a flick sends several: rows the list hasn't laid out yet have no
    /// height, so the first event stops at the first measured row, and the frame after it
    /// measures the rows above.
    fn scroll_to_top(fixture: &Fixture, cx: &mut TestAppContext) {
        for _ in 0..2 {
            cx.update_window(fixture.window, |_, window, cx| {
                window.render_frame(cx);
                window.scroll(
                    "messages",
                    ScrollDelta::Pixels(point(px(0.), px(100_000.))),
                    cx,
                );
            })
            .unwrap();
            cx.run_until_parked();
        }
    }

    #[gpui_kit::test]
    fn retry_loads_a_failed_first_page(cx: &mut TestAppContext) {
        let fixture = open_thread_with(cx, json!(null), |_| {});
        assert!(painted_has(&fixture, "Couldn’t load this thread.", cx));
        fixture.daemon.respond(
            &format!("GET /api/threads/{}/messages", fixture.thread.0),
            200,
            sample_value("message-page.json"),
        );
        cx.update_window(fixture.window, |_, w, cx| w.click("retry-page", cx))
            .unwrap();
        cx.run_until_parked();
        assert!(!painted_has(&fixture, "Couldn’t load this thread.", cx));
        fixture
            .view
            .read_with(cx, |v, _| assert!(!v.rows.is_empty()));
    }

    #[gpui_kit::test]
    fn opening_does_not_fetch_older_pages(cx: &mut TestAppContext) {
        // `has_more: true`, two short messages: nothing to scroll
        let fixture = open_thread(cx);
        cx.update_window(fixture.window, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.run_until_parked();
        assert_eq!(before_requests(&fixture), 0);
    }

    #[gpui_kit::test]
    fn finding_an_older_message_loads_the_page_without_scrolling(cx: &mut TestAppContext) {
        let page: protocol::MessagePage = sample("message-page.json");
        let first = page.messages[0].id;
        let id = page.messages[0].thread_id.0;
        let older = older_page(first);
        let target: MessageId = serde_json::from_value(older["messages"][0]["id"].clone()).unwrap();
        let fixture = open_thread_with(cx, tall_page(), |d| {
            d.respond(
                &format!("POST /api/threads/{id}/find"),
                200,
                json!([target]),
            );
            d.respond(
                &format!("GET /api/threads/{id}/messages?before={}", first.0),
                200,
                older,
            );
        });
        cx.update_window(fixture.window, |_, w, cx| {
            let input = fixture.view.update(cx, |v, cx| {
                v.open_find(w, cx);
                v.find.as_ref().unwrap().input.clone()
            });
            input.update(cx, |input, cx| {
                input.set_value("older", w, cx);
                cx.emit(InputEvent::Change)
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(250));
        cx.run_until_parked();
        assert_eq!(
            before_requests(&fixture),
            1,
            "{:?}",
            fixture.daemon.requests()
        );
        fixture.view.read_with(cx, |v, cx| {
            assert!(v.rows.contains(&RowKey::Message(target)));
            assert_eq!(v.scroller.read(cx).logical_scroll_top().item_ix, 0);
        });
    }

    #[gpui_kit::test]
    fn scrolling_to_the_top_loads_the_older_page_once(cx: &mut TestAppContext) {
        let page: protocol::MessagePage = sample("message-page.json");
        let first = page.messages[0].id;
        let key = format!(
            "GET /api/threads/{}/messages?before={}",
            page.messages[0].thread_id.0, first.0
        );
        let fixture = open_thread_with(cx, tall_page(), |daemon| {
            daemon.respond(&key, 200, older_page(first))
        });
        assert_eq!(
            before_requests(&fixture),
            0,
            "nothing older is fetched before a scroll"
        );
        scroll_to_top(&fixture, cx);
        assert_eq!(before_requests(&fixture), 1);
        // the new rows go above the reader's place, so they show on the next scroll up
        scroll_to_top(&fixture, cx);
        assert_eq!(
            before_requests(&fixture),
            1,
            "the last page has nothing older"
        );
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                painted(window)
                    .iter()
                    .any(|t| t.contains("older message 0"))
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_failed_older_page_is_not_retried_until_the_next_scroll(cx: &mut TestAppContext) {
        let page: protocol::MessagePage = sample("message-page.json");
        let key = format!(
            "GET /api/threads/{}/messages?before={}",
            page.messages[0].thread_id.0, page.messages[0].id.0
        );
        let fixture = open_thread_with(cx, tall_page(), |daemon| {
            daemon.respond(&key, 500, serde_json::Value::Null)
        });
        scroll_to_top(&fixture, cx);
        cx.run_until_parked();
        assert_eq!(before_requests(&fixture), 1, "a failure does not loop");
    }

    fn two_step_question() -> serde_json::Value {
        let mut question = sample_value("snapshot.json")["open_questions"][0].clone();
        let option = |label: &str, description: &str| json!({"label": label, "description": description, "preview": null});
        question["questions"] = json!([
            {"id": "framework", "question": "Which framework?", "header": "Framework",
             "multi_select": false, "is_secret": false,
             "options": [option("React", "UI library"), option("Vue", "Progressive framework")]},
            {"id": "features", "question": "Which features?", "header": "Features",
             "multi_select": true, "is_secret": false,
             "options": [option("Auth", "Sign in"), option("Billing", "Payments")]},
        ]);
        question
    }

    #[gpui_kit::test]
    fn a_subagent_approval_answers_the_right_request(cx: &mut TestAppContext) {
        let fixture = open_thread(cx);
        let change: protocol::Change = sample("change-approval.json");
        let Some(protocol::Entity::Approval(mut row)) = change.row else {
            panic!("approval sample")
        };
        row.thread_id = fixture.thread;
        row.subagent = Some("Reviewer".into());
        let id = row.id.0;
        let route = format!("POST /api/approvals/{id}/answer");
        fixture.daemon.respond(&route, 204, serde_json::Value::Null);
        push(&fixture, 90_510, protocol::Entity::Approval(row), cx);
        click_id(&fixture, format!("approval-{id}-Decline"), cx);
        let posts: Vec<protocol::AnswerApproval> = fixture
            .daemon
            .requests()
            .into_iter()
            .filter(|request| request.0 == route)
            .map(|request| serde_json::from_slice(&request.2).unwrap())
            .collect();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].decision, protocol::ApprovalDecision::Decline);
    }
    fn open_question_fixture(cx: &mut TestAppContext, answer_status: u16) -> (Fixture, String) {
        let question = two_step_question();
        let route = format!(
            "POST /api/questions/{}/answer",
            question["id"].as_str().unwrap()
        );
        let body = if answer_status == 204 {
            serde_json::Value::Null
        } else {
            sample_value("command-error.json")
        };
        let fixture = open_thread_with_questions(
            cx,
            sample_value("message-page.json"),
            json!([question]),
            |daemon| daemon.respond(&route, answer_status, body),
        );
        (fixture, route)
    }

    fn option_id(step: &str, index: usize) -> String {
        let qid = two_step_question()["id"].as_str().unwrap().to_string();
        format!("question-option-{qid}-{step}-{index}")
    }

    fn click_id(fixture: &Fixture, id: String, cx: &mut TestAppContext) {
        cx.update_window(fixture.window, |_, window, cx| window.click(id, cx))
            .unwrap();
        cx.run_until_parked();
    }

    fn answer_posts(fixture: &Fixture, route: &str) -> Vec<protocol::AnswerQuestion> {
        fixture
            .daemon
            .requests()
            .into_iter()
            .filter(|request| request.0 == route)
            .map(|request| serde_json::from_slice(&request.2).unwrap())
            .collect()
    }

    fn painted_has(fixture: &Fixture, text: &str, cx: &mut TestAppContext) -> bool {
        painted_now(fixture.window, cx).iter().any(|t| t == text)
    }

    #[gpui_kit::test]
    fn an_open_question_replaces_the_checklist_and_answers_step_by_step(cx: &mut TestAppContext) {
        let (fixture, route) = open_question_fixture(cx, 204);
        for text in [
            "Framework",
            "1 / 2",
            "Which framework?",
            "React",
            "UI library",
        ] {
            assert!(painted_has(&fixture, text, cx), "{text}");
        }
        assert!(!painted_has(&fixture, "Checklist", cx));

        click_id(&fixture, option_id("framework", 1), cx);
        assert!(painted_has(&fixture, "Features", cx));
        assert!(painted_has(&fixture, "2 / 2", cx));
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find("question-continue").disabled(), Some(true));
        })
        .unwrap();

        click_id(&fixture, option_id("features", 0), cx);
        click_id(&fixture, "question-continue".into(), cx);
        let posts = answer_posts(&fixture, &route);
        assert_eq!(posts.len(), 1);
        let answers: Vec<_> = posts[0]
            .answers
            .iter()
            .map(|answer| (answer.question_id.as_str(), answer.values.clone()))
            .collect();
        assert_eq!(
            answers,
            [
                ("framework", vec!["Vue".to_string()]),
                ("features", vec!["Auth".to_string()])
            ]
        );
    }

    #[gpui_kit::test]
    fn a_failed_answer_returns_to_the_last_step(cx: &mut TestAppContext) {
        let (fixture, _) = open_question_fixture(cx, 409);
        click_id(&fixture, option_id("framework", 0), cx);
        click_id(&fixture, option_id("features", 0), cx);
        click_id(&fixture, "question-continue".into(), cx);
        assert!(painted_has(&fixture, "2 / 2", cx));
        cx.update_window(fixture.window, |_, window, cx| {
            assert_eq!(window.notifications(cx).len(), 1);
            assert_eq!(window.find(option_id("features", 0)).checked(), Some(true));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn enter_on_a_focused_option_answers_it(cx: &mut TestAppContext) {
        let (fixture, route) = open_question_fixture(cx, 204);
        let input = fixture.view.read_with(cx, |view, cx| {
            view.composer
                .as_ref()
                .unwrap()
                .0
                .read(cx)
                .input_element_id()
        });
        cx.update_window(fixture.window, |_, window, cx| {
            window.click(input, cx);
            window.press("shift-tab", cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(painted_has(&fixture, "2 / 2", cx));
        assert!(answer_posts(&fixture, &route).is_empty());
    }

    #[gpui_kit::test]
    fn composer_text_answers_the_current_step(cx: &mut TestAppContext) {
        let (fixture, _) = open_question_fixture(cx, 204);
        let input = fixture.view.read_with(cx, |view, cx| {
            view.composer
                .as_ref()
                .unwrap()
                .0
                .read(cx)
                .input_element_id()
        });
        cx.update_window(fixture.window, |_, window, cx| {
            window.click(input, cx);
            window.input("Svelte", cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(painted_has(&fixture, "2 / 2", cx));
        assert!(
            !fixture
                .daemon
                .requests()
                .iter()
                .any(|request| request.0
                    == format!("POST /api/threads/{}/messages", fixture.thread.0))
        );
    }

    #[gpui_kit::test]
    fn resume_shows_once_the_turn_stopped(cx: &mut TestAppContext) {
        let (fixture, _) = open_question_fixture(cx, 204);
        let question = two_step_question();
        let resume = format!(
            "POST /api/questions/{}/resume",
            question["id"].as_str().unwrap()
        );
        fixture
            .daemon
            .respond(&resume, 204, serde_json::Value::Null);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("question-resume").is_none());
        })
        .unwrap();
        let mut turn: protocol::Turn = row("change-turn.json");
        turn.id = serde_json::from_value(question["turn_id"].clone()).unwrap();
        turn.thread_id = fixture.thread;
        turn.status = protocol::TurnStatus::Interrupted;
        push(&fixture, 90_601, protocol::Entity::Turn(turn), cx);
        click_id(&fixture, "question-resume".into(), cx);
        let (_, _, body) = fixture
            .daemon
            .requests()
            .into_iter()
            .find(|request| request.0 == resume)
            .expect("resume sent");
        assert!(serde_json::from_slice::<protocol::CommandOnly>(&body).is_ok());
    }

    #[gpui_kit::test]
    fn settled_questions_render_as_two_transcript_rows(cx: &mut TestAppContext) {
        let fixture =
            open_thread_with_questions(cx, sample_value("message-page.json"), json!([]), |_| {});
        let text = painted_now(fixture.window, cx);
        assert!(text.iter().any(|t| t.contains("Database")), "{text:?}");
        assert!(text.iter().any(|t| t.contains("Postgres")), "{text:?}");
    }

    #[gpui_kit::test]
    fn question_card_renders_in_light_and_dark(cx: &mut TestAppContext) {
        let (fixture, _) = open_question_fixture(cx, 204);
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            cx.update_window(fixture.window, |_, window, cx| {
                Theme::change(mode, None, cx);
                window.render_frame(cx);
                assert!(painted(window).iter().any(|t| t == "Which framework?"));
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn renders_in_light_and_dark(cx: &mut TestAppContext) {
        let fixture = open_thread(cx);
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            cx.update_window(fixture.window, |_, window, cx| {
                Theme::change(mode, None, cx);
                window.render_frame(cx);
                assert!(
                    painted(window)
                        .iter()
                        .any(|t| t.contains("Fix the login redirect."))
                );
            })
            .unwrap();
        }
    }

    fn file_key(fixture: &Fixture, path: &str) -> String {
        format!(
            "GET /api/threads/{}/file?path={}",
            fixture.thread.0,
            path.replace('/', "%2F")
        )
    }

    fn file_requests(fixture: &Fixture) -> Vec<String> {
        let prefix = format!("GET /api/threads/{}/file?", fixture.thread.0);
        fixture
            .daemon
            .requests()
            .into_iter()
            .map(|request| request.0)
            .filter(|key| key.starts_with(&prefix))
            .collect()
    }

    fn open_file(fixture: &Fixture, path: &str, line: Option<u32>, cx: &mut TestAppContext) {
        cx.update_window(fixture.window, |_, window, cx| {
            let link = FileLink {
                path: path.into(),
                line,
            };
            fixture
                .view
                .update(cx, |view, cx| view.open_file(link, window, cx));
        })
        .unwrap();
    }

    fn viewer_line(fixture: &Fixture, cx: &mut TestAppContext) -> Option<u32> {
        cx.update(|cx| {
            let viewer = fixture.view.read(cx).file_viewer.clone()?;
            viewer.read(cx).target_line()
        })
    }

    fn has_viewer(fixture: &Fixture, cx: &mut TestAppContext) -> bool {
        cx.update(|cx| fixture.view.read(cx).file_viewer.is_some())
    }

    fn click_painted(window: &mut Window, text: &str, cx: &mut App) {
        window.render_frame(cx);
        let bounds = texts(window)
            .into_iter()
            .find(|snapshot| snapshot.text() == text)
            .unwrap_or_else(|| panic!("{text} is not painted"))
            .bounds();
        let slot = window.try_find("messages-slot").expect("slot").bounds();
        // the painted text spans the whole line, so the click lands on its first characters
        let start = bounds.origin + point(px(4.), bounds.size.height / 2.);
        window.click_at("messages-slot", start - slot.origin, cx);
    }

    fn push_reply(fixture: &Fixture, content: &str, cx: &mut TestAppContext) {
        let page: protocol::MessagePage = sample("message-page.json");
        let last = page.messages.last().unwrap();
        let mut reply = last.clone();
        reply.id = protocol::MessageId(ulid::Ulid::from_parts(last.id.0.timestamp_ms() + 1, 0));
        reply.role = protocol::Role::Assistant;
        reply.content = content.into();
        reply.thinking = None;
        reply.streaming = false;
        reply.error = None;
        push(fixture, 90_001, protocol::Entity::Message(reply), cx);
    }

    fn file_sample(path: &str, content: &str, truncated: bool) -> serde_json::Value {
        let mut file = sample_value("file-content.json");
        file["path"] = json!(path);
        file["content"] = json!(content);
        file["truncated"] = json!(truncated);
        file
    }

    #[gpui_kit::test]
    fn body_links_open_files_or_the_browser(cx: &mut TestAppContext) {
        serve_links(cx, Vec::new());
        let fixture = open_thread(cx);
        push_reply(
            &fixture,
            "[the spec](docs/a.md#L3)\n\n`src/b.rs:9`\n\n[the site](https://example.com)\n\nhttps://example.com/bare",
            cx,
        );
        cx.update_window(fixture.window, |_, window, cx| {
            click_painted(window, "the site", cx);
        })
        .unwrap();
        assert!(!has_viewer(&fixture, cx));
        assert_eq!(cx.opened_url().as_deref(), Some("https://example.com"));
        cx.update_window(fixture.window, |_, window, cx| {
            click_painted(window, "https://example.com/bare", cx);
        })
        .unwrap();
        assert!(!has_viewer(&fixture, cx));
        assert_eq!(cx.opened_url().as_deref(), Some("https://example.com/bare"));

        cx.update_window(fixture.window, |_, window, cx| {
            click_painted(window, "the spec", cx);
        })
        .unwrap();
        assert!(has_viewer(&fixture, cx));
        assert_eq!(viewer_line(&fixture, cx), Some(3));
        cx.run_until_parked();
        assert_eq!(file_requests(&fixture), [file_key(&fixture, "docs/a.md")]);

        cx.update_window(fixture.window, |_, window, cx| {
            click_painted(window, "src/b.rs:9", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            file_requests(&fixture).last(),
            Some(&file_key(&fixture, "src/b.rs"))
        );
        assert_eq!(viewer_line(&fixture, cx), Some(9));
    }

    #[gpui_kit::test]
    fn viewer_states_follow_the_read(cx: &mut TestAppContext) {
        let fixture = open_thread(cx);
        let error = |code: &str| {
            let mut error = sample_value("command-error.json");
            error["code"] = json!(code);
            error
        };
        fixture.daemon.respond(
            &file_key(&fixture, "src/main.rs"),
            200,
            file_sample("src/main.rs", "fn main() {}\n", true),
        );
        fixture
            .daemon
            .respond(&file_key(&fixture, "gone.md"), 404, error("not_found"));
        fixture.daemon.respond(
            &file_key(&fixture, "outside.md"),
            422,
            error("outside_worktree"),
        );
        fixture
            .daemon
            .respond(&file_key(&fixture, "image.json"), 422, error("binary"));

        open_file(&fixture, "src/main.rs", None, cx);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("file-viewer-loading").is_some());
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            let text = painted(window);
            for expected in [
                "main.rs",
                "src",
                "Copy path",
                "Close",
                "Showing the first 256 KB.",
            ] {
                assert!(text.iter().any(|t| t == expected), "{expected}: {text:?}");
            }
            assert!(window.try_find("file-viewer-loading").is_none());
        })
        .unwrap();

        for (path, message) in [
            ("gone.md", "File not found."),
            ("outside.md", "This file is outside the thread's worktree."),
            ("image.json", "Can't preview this file."),
        ] {
            open_file(&fixture, path, None, cx);
            cx.run_until_parked();
            cx.update_window(fixture.window, |_, window, cx| {
                window.render_frame(cx);
                assert!(painted(window).iter().any(|t| t == message), "{message}");
            })
            .unwrap();
        }

        fixture.runner.update(cx, |runner, cx| {
            runner.set_state_for_test(ConnectionState::Reconnecting { attempt: 1 }, cx)
        });
        let offline_count = |cx: &mut TestAppContext| {
            cx.update_window(fixture.window, |_, window, cx| {
                window.render_frame(cx);
                painted(window)
                    .iter()
                    .filter(|t| *t == "Runner offline")
                    .count()
            })
            .unwrap()
        };
        // the details row already says it, so the viewer's own line is the second
        let before = offline_count(cx);
        open_file(&fixture, "src/main.rs", None, cx);
        cx.run_until_parked();
        assert_eq!(offline_count(cx), before + 1);
    }

    #[gpui_kit::test]
    fn the_truncation_note_stays_inside_the_viewer(cx: &mut TestAppContext) {
        let fixture = open_thread(cx);
        let content: String = (1..=300)
            .map(|n| format!("let line_{n} = {n};\n"))
            .collect();
        fixture.daemon.respond(
            &file_key(&fixture, "src/long.rs"),
            200,
            file_sample("src/long.rs", &content, true),
        );
        open_file(&fixture, "src/long.rs", None, cx);
        cx.run_until_parked();
        render_and_settle(&fixture, cx);
        cx.update_window(fixture.window, |_, window, _| {
            let viewer = window.try_find("file-viewer").expect("viewer").bounds();
            let note = window
                .try_find("file-viewer-truncated")
                .expect("the note")
                .bounds();
            assert!(
                note.top() >= viewer.top() && note.bottom() <= viewer.bottom(),
                "{note:?} is not inside {viewer:?}"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_target_line_is_selected_and_scrolled_into_view(cx: &mut TestAppContext) {
        let fixture = open_thread(cx);
        let content: String = (1..=300)
            .map(|n| format!("let line_{n} = {n};\n"))
            .collect();
        fixture.daemon.respond(
            &file_key(&fixture, "src/long.rs"),
            200,
            file_sample("src/long.rs", &content, false),
        );
        open_file(&fixture, "src/long.rs", Some(250), cx);
        cx.run_until_parked();
        for _ in 0..3 {
            cx.update_window(fixture.window, |_, window, cx| window.render_frame(cx))
                .unwrap();
            cx.run_until_parked();
        }
        let (selected, scroll_y) = cx.update(|cx| {
            let viewer = fixture.view.read(cx).file_viewer.clone().unwrap();
            viewer.read(cx).code_view(cx).expect("code file")
        });
        assert_eq!(selected, "let line_250 = 250;");
        assert!(
            scroll_y < -1000.,
            "line 250 is below the first screen: {scroll_y}"
        );
    }

    #[gpui_kit::test]
    fn viewer_closes_on_escape_and_close(cx: &mut TestAppContext) {
        let fixture = open_thread(cx);
        fixture.daemon.respond(
            &file_key(&fixture, "src/main.rs"),
            200,
            file_sample("src/main.rs", "fn main() {}\n", false),
        );
        open_file(&fixture, "src/main.rs", None, cx);
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            let viewer = fixture.view.read(cx).file_viewer.clone().unwrap();
            assert!(viewer.focus_handle(cx).contains_focused(window, cx));
            window.press("escape", cx);
        })
        .unwrap();
        assert!(!has_viewer(&fixture, cx));

        open_file(&fixture, "src/main.rs", None, cx);
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.click("file-viewer-close", cx)
        })
        .unwrap();
        assert!(!has_viewer(&fixture, cx));
    }

    #[gpui_kit::test]
    fn markdown_files_render_and_follow_relative_links(cx: &mut TestAppContext) {
        let fixture = open_thread(cx);
        fixture.daemon.respond(
            &file_key(&fixture, "docs/specs/a.md"),
            200,
            file_sample("docs/specs/a.md", "[the plan](../plans/x.md)", false),
        );
        fixture.daemon.respond(
            &file_key(&fixture, "docs/plans/x.md"),
            200,
            file_sample("docs/plans/x.md", "second file", false),
        );
        open_file(&fixture, "docs/specs/a.md", None, cx);
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            click_painted(window, "the plan", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            file_requests(&fixture).last(),
            Some(&file_key(&fixture, "docs/plans/x.md"))
        );
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(painted(window).iter().any(|t| t == "second file"));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn copy_path_writes_the_clipboard(cx: &mut TestAppContext) {
        let fixture = open_thread(cx);
        fixture.daemon.respond(
            &file_key(&fixture, "src/main.rs"),
            200,
            file_sample("src/main.rs", "fn main() {}\n", false),
        );
        open_file(&fixture, "src/main.rs", None, cx);
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.click("file-viewer-copy", cx)
        })
        .unwrap();
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some("src/main.rs".to_string())
        );
    }

    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8,
        0xCF, 0xC0, 0xF0, 0x1F, 0x00, 0x05, 0x00, 0x01, 0xFF, 0x89, 0x99, 0x3D, 0x1D, 0x00, 0x00,
        0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    fn page_reply() -> protocol::Message {
        sample::<protocol::MessagePage>("message-page.json").messages[1].clone()
    }

    fn step(
        reply: protocol::MessageId,
        name: &str,
        preview: Option<&str>,
        started: &str,
        completed: Option<&str>,
    ) -> protocol::ToolEvent {
        let mut event: protocol::ToolEvent = row("change-tool-event.json");
        event.id = protocol::ToolEventId::new();
        event.message_id = reply;
        event.task_id = None;
        event.name = name.into();
        event.preview = preview.map(Into::into);
        event.progress = None;
        event.output = None;
        event.output_truncated = false;
        event.risk_flagged = false;
        event.started_at = started.parse().unwrap();
        event.completed_at = completed.map(|at| at.parse().unwrap());
        event.status = if completed.is_some() {
            protocol::ToolStatus::Complete
        } else {
            protocol::ToolStatus::Running
        };
        event
    }

    /// The frozen page with its reply finished, its turn at `status`, and `events` as its steps.
    fn finished_reply_page(status: &str, events: &[protocol::ToolEvent]) -> serde_json::Value {
        let mut page = sample_value("message-page.json");
        page["messages"][1]["streaming"] = json!(false);
        page["turns"][0]["status"] = json!(status);
        page["tool_events"] = serde_json::to_value(events).unwrap();
        page["tasks"] = json!([]);
        page
    }

    fn is_painted(window: &Window, expected: &str) -> bool {
        painted(window).iter().any(|text| text == expected)
    }

    #[gpui_kit::test]
    fn user_message_is_plain_text_with_skill_chips(cx: &mut TestAppContext) {
        let fixture = open_thread(cx);
        let page: protocol::MessagePage = sample("message-page.json");
        let mut user = page.messages[0].clone();
        user.content = "Run $commit please\n# not a heading".into();
        push(&fixture, 90_501, protocol::Entity::Message(user), cx);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            for expected in ["Run ", "commit", " please", "# not a heading"] {
                assert!(
                    is_painted(window, expected),
                    "{expected}: {:?}",
                    painted(window)
                );
            }
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn attachments_open_or_save(cx: &mut TestAppContext) {
        let mut page = sample_value("message-page.json");
        let png: protocol::Attachment =
            sample::<protocol::MessagePage>("message-page.json").attachments[0].clone();
        let mut pdf = serde_json::to_value(&png).unwrap();
        let pdf_id = protocol::AttachmentId::new();
        pdf["id"] = json!(pdf_id.0.to_string());
        pdf["name"] = json!("report.pdf");
        pdf["mime"] = json!("application/pdf");
        page["attachments"].as_array_mut().unwrap().push(pdf);
        let png_key = format!("GET /api/attachments/{}", png.id.0);
        let pdf_key = format!("GET /api/attachments/{}", pdf_id.0);
        let fixture = open_thread_with(cx, page, |daemon| {
            daemon.respond_bytes(&png_key, 200, "image/png", TINY_PNG.to_vec());
            daemon.respond_bytes(&pdf_key, 200, "application/pdf", b"%PDF-1.7".to_vec());
        });
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window
                    .try_find(SharedString::from(format!("attachment-image-{}", png.id.0)))
                    .is_some(),
                "the png shows as an image"
            );
            assert!(is_painted(window, "report.pdf"), "the pdf shows as a badge");
            window.click(SharedString::from(format!("attachment-{}", pdf_id.0)), cx);
        })
        .unwrap();
        let folder = tempfile::tempdir().unwrap();
        let saved = folder.path().join("report.pdf");
        let target = saved.clone();
        cx.simulate_new_path_selection(move |_| Some(target));
        cx.run_until_parked();
        assert_eq!(std::fs::read(&saved).unwrap(), b"%PDF-1.7");
    }

    #[gpui_kit::test]
    fn finished_reply_shows_the_activity_summary(cx: &mut TestAppContext) {
        let reply = page_reply();
        let events: Vec<protocol::ToolEvent> = (0..7)
            .map(|n| {
                let started = format!("2026-12-01T10:{:02}:{:02}Z", n * 10 / 60, n * 10 % 60);
                let completed = if n == 6 {
                    "2026-12-01T10:02:13Z".to_string()
                } else {
                    format!("2026-12-01T10:{:02}:{:02}Z", n * 10 / 60, n * 10 % 60 + 5)
                };
                step(
                    reply.id,
                    "Bash",
                    Some(&format!("step {n}")),
                    &started,
                    Some(&completed),
                )
            })
            .collect();
        let fixture = open_thread_with(cx, finished_reply_page("completed", &events), |_| {});
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                is_painted(window, "Worked for 2m 13s · 7 steps"),
                "a turn from the message page: {:?}",
                painted(window)
            );
            assert!(!is_painted(window, "step 0"), "steps start collapsed");
            window.click(SharedString::from(format!("activity-{}", reply.id.0)), cx);
            window.render_frame(cx);
            for n in 0..7 {
                let label = format!("step {n}");
                assert!(is_painted(window, &label), "{label}: {:?}", painted(window));
            }
        })
        .unwrap();

        let mut turn = sample::<protocol::MessagePage>("message-page.json").turns[0].clone();
        turn.status = protocol::TurnStatus::Interrupted;
        push(&fixture, 90_601, protocol::Entity::Turn(turn), cx);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                is_painted(window, "Interrupted · 7 steps"),
                "{:?}",
                painted(window)
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn running_reply_shows_one_live_line(cx: &mut TestAppContext) {
        let fixture = open_thread(cx);
        let mut reply = page_reply();
        reply.id = protocol::MessageId(ulid::Ulid::new());
        reply.turn_id = None;
        reply.streaming = true;
        reply.content = "Working".into();
        push(
            &fixture,
            90_701,
            protocol::Entity::Message(reply.clone()),
            cx,
        );
        let read = step(
            reply.id,
            "Read",
            Some("src/a.ts"),
            "2026-12-01T10:00:00Z",
            Some("2026-12-01T10:00:01Z"),
        );
        let command = step(
            reply.id,
            "Bash",
            Some("cargo test"),
            "2026-12-01T10:00:02Z",
            None,
        );
        push(&fixture, 90_702, protocol::Entity::ToolEvent(read), cx);
        push(&fixture, 90_703, protocol::Entity::ToolEvent(command), cx);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            let text = painted(window);
            assert!(text.iter().any(|t| t == "cargo test"), "{text:?}");
            assert!(!text.iter().any(|t| t.contains("a.ts")), "{text:?}");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn reply_with_no_steps_shows_reasoning(cx: &mut TestAppContext) {
        let fixture = open_thread(cx);
        let mut reply = page_reply();
        reply.id = protocol::MessageId(ulid::Ulid::new());
        reply.turn_id = None;
        reply.streaming = true;
        reply.content = String::new();
        reply.thinking = None;
        push(
            &fixture,
            90_801,
            protocol::Entity::Message(reply.clone()),
            cx,
        );
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                is_painted(window, "Reasoning"),
                "waiting on the first token"
            );
            assert!(!is_painted(window, "pondering"));
        })
        .unwrap();

        reply.thinking = Some("pondering".into());
        push(&fixture, 90_802, protocol::Entity::Message(reply), cx);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(is_painted(window, "Reasoning"));
            assert!(is_painted(window, "pondering"), "{:?}", painted(window));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn step_content_shows_path_flag_detail_output(cx: &mut TestAppContext) {
        let reply = page_reply();
        let mut event = step(
            reply.id,
            "Read",
            Some("src/a.ts:42"),
            "2026-12-01T10:00:00Z",
            Some("2026-12-01T10:00:03Z"),
        );
        event.risk_flagged = true;
        event.progress = Some("Reading the file".into());
        event.output = Some("export const a = 1".into());
        event.output_truncated = true;
        let fixture = open_thread_with(
            cx,
            finished_reply_page("completed", &[event.clone()]),
            |_| {},
        );
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            window.click(SharedString::from(format!("activity-{}", reply.id.0)), cx);
            window.render_frame(cx);
            assert!(is_painted(window, "a.ts"), "the title is the file name");
            assert!(!is_painted(window, "Flagged"), "details start collapsed");
            window.click(SharedString::from(format!("tool-{}", event.id.0)), cx);
            window.render_frame(cx);
            let text = painted(window);
            for expected in ["src/a.ts", "Flagged", "Output shortened to fit."] {
                assert!(text.iter().any(|t| t == expected), "{expected}: {text:?}");
            }
            assert!(
                text.iter()
                    .any(|t| t.contains("src/a.ts:42") && t.contains("Reading the file")),
                "preview and progress: {text:?}"
            );
            window.click(SharedString::from(format!("step-path-{}", event.id.0)), cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(has_viewer(&fixture, cx), "the path opens the file viewer");
        assert_eq!(file_requests(&fixture), [file_key(&fixture, "src/a.ts")]);
    }

    #[gpui_kit::test]
    fn usage_limit_sits_on_the_limited_reply(cx: &mut TestAppContext) {
        let fixture = open_thread(cx);
        push(
            &fixture,
            90_901,
            protocol::Entity::Turn(limited_turn(Some("2099-01-01T10:00:00Z"))),
            cx,
        );
        let reply = page_reply();
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            let row = window
                .try_find(SharedString::from(format!("reply-{}", reply.id.0)))
                .expect("the limited reply")
                .bounds();
            let card = window
                .try_find("continue-on-reset")
                .expect("the card")
                .bounds();
            assert_eq!(
                painted(window)
                    .iter()
                    .filter(|text| *text == "Continue on reset")
                    .count(),
                1,
                "the card is not repeated under the transcript"
            );
            assert!(
                card.left() >= row.left()
                    && card.right() <= row.right()
                    && card.top() >= row.top()
                    && card.bottom() <= row.bottom(),
                "{card:?} is not inside {row:?}"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn reply_avatar_is_the_provider_logo(cx: &mut TestAppContext) {
        let fixture = open_thread(cx);
        let reply = page_reply();
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window
                    .try_find(SharedString::from(format!("provider-logo-{}", reply.id.0)))
                    .is_some()
            );
            assert!(!is_painted(window, "C"), "no initials avatar");
        })
        .unwrap();
    }

    /// Serves `pages` (`url`, status, content type, body) and records each requested url; a url
    /// not listed never answers.
    fn serve_links(
        cx: &mut TestAppContext,
        pages: Vec<(&'static str, u16, &'static str, Vec<u8>)>,
    ) -> Arc<std::sync::Mutex<Vec<String>>> {
        let requested = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = requested.clone();
        let client = http_client::FakeHttpClient::create(move |request| {
            let url = request.uri().to_string();
            log.lock().unwrap().push(url.clone());
            let page = pages.iter().find(|page| page.0 == url).cloned();
            async move {
                let Some((_, status, content_type, body)) = page else {
                    return futures::future::pending().await;
                };
                Ok(http_client::Response::builder()
                    .status(status)
                    .header("content-type", content_type)
                    .body(http_client::AsyncBody::from(body))
                    .unwrap())
            }
        });
        cx.update(|cx| cx.set_global(crate::preview_http::PreviewHttp(client)));
        requested
    }

    fn streaming_reply(content: &str) -> protocol::Message {
        let mut reply = page_reply();
        reply.id = protocol::MessageId(ulid::Ulid::new());
        reply.turn_id = None;
        reply.streaming = true;
        reply.content = content.into();
        reply
    }

    #[gpui_kit::test]
    fn previews_render_only_links_with_an_image(cx: &mut TestAppContext) {
        let requested = serve_links(
            cx,
            vec![
                (
                    "https://a.com/page",
                    200,
                    "text/html; charset=utf-8",
                    br#"<meta property="og:title" content="A page"><meta property="og:image" content="https://a.com/i.png">"#.to_vec(),
                ),
                ("https://a.com/i.png", 200, "image/png", TINY_PNG.to_vec()),
                (
                    "https://b.com/",
                    200,
                    "text/html",
                    br#"<meta property="og:title" content="B page">"#.to_vec(),
                ),
            ],
        );
        let fixture = open_thread(cx);
        fixture
            .view
            .update(cx, |view, _| view.host_check = |_| true);
        let mut reply = streaming_reply("see https://a.com/page and https://b.com");
        push(
            &fixture,
            90_801,
            protocol::Entity::Message(reply.clone()),
            cx,
        );
        assert!(
            requested.lock().unwrap().is_empty(),
            "no request while the reply streams"
        );
        reply.streaming = false;
        push(&fixture, 90_802, protocol::Entity::Message(reply), cx);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(is_painted(window, "A page"), "{:?}", painted(window));
            assert!(!is_painted(window, "B page"), "{:?}", painted(window));
            assert!(
                window
                    .try_find(SharedString::from("link-preview-https://b.com/"))
                    .is_none()
            );
            window.click(SharedString::from("link-preview-https://a.com/page"), cx);
        })
        .unwrap();
        assert_eq!(cx.opened_url().as_deref(), Some("https://a.com/page"));
        let requested = requested.lock().unwrap();
        assert_eq!(
            requested
                .iter()
                .filter(|url| *url == "https://a.com/page")
                .count(),
            1,
            "{requested:?}"
        );
    }

    #[gpui_kit::test]
    fn private_hosts_get_no_preview(cx: &mut TestAppContext) {
        let requested = serve_links(cx, Vec::new());
        let fixture = open_thread(cx);
        push_reply(
            &fixture,
            "try http://127.0.0.1:3000/ and http://localhost/ and http://[::1]/",
            cx,
        );
        cx.run_until_parked();
        assert!(requested.lock().unwrap().is_empty());
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            for link in ["http://127.0.0.1:3000/", "http://localhost/"] {
                assert!(
                    window
                        .try_find(SharedString::from(format!("link-preview-{link}")))
                        .is_none(),
                    "{link}"
                );
            }
            assert!(
                painted(window)
                    .iter()
                    .any(|text| text.contains("http://127.0.0.1:3000/")),
                "{:?}",
                painted(window)
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn failed_previews_render_nothing(cx: &mut TestAppContext) {
        let requested = serve_links(
            cx,
            vec![("https://a.com/broken", 500, "text/html", b"oops".to_vec())],
        );
        let fixture = open_thread(cx);
        fixture
            .view
            .update(cx, |view, _| view.host_check = |_| true);
        push_reply(&fixture, "https://a.com/broken and https://a.com/slow", cx);
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(6));
        cx.run_until_parked();
        assert_eq!(requested.lock().unwrap().len(), 2);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            for link in ["https://a.com/broken", "https://a.com/slow"] {
                assert!(
                    window
                        .try_find(SharedString::from(format!("link-preview-{link}")))
                        .is_none(),
                    "{link}"
                );
            }
            assert!(window.notifications(cx).is_empty());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_preview_redirect_to_a_private_host_is_never_requested(cx: &mut TestAppContext) {
        let requested = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = requested.clone();
        let client = http_client::FakeHttpClient::create(move |request| {
            log.lock().unwrap().push(request.uri().to_string());
            async move {
                Ok(http_client::Response::builder()
                    .status(302)
                    .header("location", "http://127.0.0.1/admin")
                    .body(http_client::AsyncBody::empty())
                    .unwrap())
            }
        });
        cx.update(|cx| cx.set_global(crate::preview_http::PreviewHttp(client)));
        let fixture = open_thread(cx);
        fixture.view.update(cx, |view, _| {
            view.host_check = |url| url.host_str() != Some("127.0.0.1")
        });
        push_reply(&fixture, "https://a.com/page", cx);
        cx.run_until_parked();
        assert_eq!(*requested.lock().unwrap(), ["https://a.com/page"]);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window
                    .try_find(SharedString::from("link-preview-https://a.com/page"))
                    .is_none()
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn at_most_four_link_previews_load_at_a_time(cx: &mut TestAppContext) {
        let requested = serve_links(cx, Vec::new());
        let fixture = open_thread(cx);
        fixture
            .view
            .update(cx, |view, _| view.host_check = |_| true);
        let links: Vec<String> = (0..10).map(|n| format!("https://a{n}.com/")).collect();
        push_reply(&fixture, &links.join(" "), cx);
        cx.run_until_parked();
        assert_eq!(requested.lock().unwrap().len(), 4);
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(6));
        cx.run_until_parked();
        assert_eq!(requested.lock().unwrap().len(), 8);
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(6));
        cx.run_until_parked();
        assert_eq!(requested.lock().unwrap().len(), 10);
    }

    fn render_and_settle(fixture: &Fixture, cx: &mut TestAppContext) {
        for _ in 0..2 {
            cx.update_window(fixture.window, |_, window, cx| window.render_frame(cx))
                .unwrap();
            cx.run_until_parked();
        }
    }

    #[gpui_kit::test]
    fn reply_images_on_private_hosts_are_not_fetched(cx: &mut TestAppContext) {
        let requested = serve_links(cx, Vec::new());
        let fixture = open_thread(cx);
        push_reply(
            &fixture,
            "![a](http://169.254.169.254/latest/) ![b](http://192.168.1.1/x.png) ![c](http://127.0.0.1:9/y.png)",
            cx,
        );
        render_and_settle(&fixture, cx);
        assert!(
            requested.lock().unwrap().is_empty(),
            "{:?}",
            requested.lock().unwrap()
        );
    }

    #[gpui_kit::test]
    fn reply_images_on_public_hosts_load(cx: &mut TestAppContext) {
        let requested = serve_links(
            cx,
            vec![("https://a.com/i.png", 200, "image/png", TINY_PNG.to_vec())],
        );
        let fixture = open_thread(cx);
        fixture
            .view
            .update(cx, |view, _| view.host_check = |_| true);
        push_reply(&fixture, "![a](https://a.com/i.png)", cx);
        render_and_settle(&fixture, cx);
        assert!(
            requested
                .lock()
                .unwrap()
                .contains(&"https://a.com/i.png".to_string())
        );
        let outcome = fixture.view.read_with(cx, |view, _| {
            view.markdown_images.outcome("https://a.com/i.png")
        });
        assert_eq!(outcome, "ready");
    }

    #[gpui_kit::test]
    fn reply_images_do_not_follow_a_redirect_to_a_private_host(cx: &mut TestAppContext) {
        let requested = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = requested.clone();
        let client = http_client::FakeHttpClient::create(move |request| {
            log.lock().unwrap().push(request.uri().to_string());
            async move {
                Ok(http_client::Response::builder()
                    .status(302)
                    .header("location", "http://127.0.0.1/secret.png")
                    .body(http_client::AsyncBody::empty())
                    .unwrap())
            }
        });
        cx.update(|cx| cx.set_global(crate::preview_http::PreviewHttp(client)));
        let fixture = open_thread(cx);
        fixture.view.update(cx, |view, _| {
            view.host_check = |url| url.host_str() != Some("127.0.0.1")
        });
        push_reply(&fixture, "![a](https://a.com/i.png)", cx);
        render_and_settle(&fixture, cx);
        let requested = requested.lock().unwrap();
        assert!(
            requested.iter().all(|url| url == "https://a.com/i.png"),
            "{requested:?}"
        );
        let outcome = fixture.view.read_with(cx, |view, _| {
            view.markdown_images.outcome("https://a.com/i.png")
        });
        assert_eq!(outcome, "failed");
    }

    #[gpui_kit::test]
    fn question_card_images_on_private_hosts_are_not_fetched(cx: &mut TestAppContext) {
        let requested = serve_links(cx, Vec::new());
        let mut question = two_step_question();
        question["questions"][0]["question"] = json!("![a](http://169.254.169.254/q.png)");
        question["questions"][0]["options"][0]["preview"] = json!("![b](http://192.168.1.1/p.png)");
        let fixture = open_thread_with_questions(
            cx,
            sample_value("message-page.json"),
            json!([question]),
            |_| {},
        );
        render_and_settle(&fixture, cx);
        assert!(
            requested.lock().unwrap().is_empty(),
            "{:?}",
            requested.lock().unwrap()
        );
    }

    #[gpui_kit::test]
    fn markdown_file_images_on_private_hosts_are_not_fetched(cx: &mut TestAppContext) {
        let requested = serve_links(cx, Vec::new());
        let fixture = open_thread(cx);
        fixture.daemon.respond(
            &file_key(&fixture, "notes.md"),
            200,
            file_sample("notes.md", "![x](http://169.254.169.254/latest/)", false),
        );
        open_file(&fixture, "notes.md", None, cx);
        cx.run_until_parked();
        render_and_settle(&fixture, cx);
        assert!(
            requested.lock().unwrap().is_empty(),
            "{:?}",
            requested.lock().unwrap()
        );
    }
}
