use std::collections::{HashMap, HashSet};

use gpui_kit::{Context, EventEmitter};
use protocol::{
    Approval, ApprovalId, Attachment, Change, ChangeOp, Checklist, ChecklistAgentRun,
    ChecklistTask, Entity, EntityKind, Message, MessageId, MessagePage, PrLink, PrLinkId, Project,
    ProjectId, ProviderStatus, ProviderTask, ProviderTaskId, Question, QuestionId, QuestionStatus,
    QueuedMessage, QueuedMessageId, Secret, SecretId, SecretStatus, Snapshot, Thread, ThreadId,
    ToolEvent, Turn, TurnId, Worktree, WorktreeId,
};

use crate::ConnectionState;

/// The client's copy of one runner's read model: the snapshot, kept current by the change
/// log, plus the transcripts of threads whose message pages have been loaded.
#[derive(Default)]
pub struct RunnerStore {
    background: HashMap<protocol::TaskId, protocol::Task>,
    sequence: i64,
    /// Mirrored from `Runner` so views read connection state from the store.
    connection: ConnectionState,
    projects: HashMap<ProjectId, Project>,
    worktrees: HashMap<WorktreeId, Worktree>,
    threads: HashMap<ThreadId, Thread>,
    turns: HashMap<TurnId, Turn>,
    queued: HashMap<QueuedMessageId, QueuedMessage>,
    secrets: HashMap<SecretId, Secret>,
    /// Open approvals and questions come from the snapshot, settled ones from message pages.
    approvals: HashMap<ApprovalId, Approval>,
    questions: HashMap<QuestionId, Question>,
    pr_links: HashMap<PrLinkId, PrLink>,
    /// Attachments staged for a queued message, which has no transcript entry yet.
    queued_attachments: HashMap<QueuedMessageId, Vec<Attachment>>,
    providers: HashMap<protocol::Provider, ProviderStatus>,
    provider_tasks: HashMap<ProviderTaskId, ProviderTask>,
    checklists: HashMap<String, Checklist>,
    /// Keyed by the change log's `entity_id` (`<checklist>/<task>`).
    checklist_tasks: HashMap<String, ChecklistTask>,
    /// Arrival order, replaced in place by id: runs carry no timestamp, so the last run
    /// in this list is the latest one.
    checklist_runs: Vec<ChecklistAgentRun>,
    transcripts: HashMap<ThreadId, Transcript>,
    last_generation: u64,
}

#[derive(Default)]
pub struct Transcript {
    /// Ascending by id (ULID order is creation order).
    pub messages: Vec<Message>,
    pub tool_events: HashMap<MessageId, Vec<ToolEvent>>,
    pub tasks: HashMap<MessageId, Vec<protocol::Task>>,
    pub attachments: HashMap<MessageId, Vec<Attachment>>,
    pub has_more: bool,
    pub loading_older: bool,
    /// Rows that arrived while a page was loading for messages the page will bring, in
    /// arrival order; they are newer than the page, so they're replayed over it.
    pub(crate) pending: Vec<Entity>,
    /// Set when the transcript is created, so a page requested for an earlier transcript
    /// of the thread (dropped by a refetch) is not merged into this one.
    pub(crate) generation: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum StoreEvent {
    ThreadUpdated(ThreadId),
    EntryAdded { thread: ThreadId, ix: usize },
    EntryUpdated { thread: ThreadId, ix: usize },
    ConnectionChanged,
}

impl EventEmitter<StoreEvent> for RunnerStore {}

impl Transcript {
    fn index_of(&self, id: MessageId) -> Option<usize> {
        self.messages
            .binary_search_by_key(&id, |message| message.id)
            .ok()
    }

    /// A row already here came from a change applied while the page was in flight, so it
    /// is newer than the page's copy and wins.
    fn merge_page(&mut self, page: MessagePage) {
        for message in page.messages.into_iter().filter(|message| {
            !message.hidden || message.content.starts_with(protocol::BACKGROUND_NOTICE)
        }) {
            if let Err(ix) = self
                .messages
                .binary_search_by_key(&message.id, |row| row.id)
            {
                self.messages.insert(ix, message);
            }
        }
        for event in page.tool_events {
            push_if_absent(
                self.tool_events.entry(event.message_id).or_default(),
                event,
                |row| row.id,
            );
        }
        for task in page.tasks {
            push_if_absent(
                self.tasks.entry(task.message_id).or_default(),
                task,
                |row| row.id,
            );
        }
        for attachment in page.attachments {
            if let Some(message_id) = attachment.message_id {
                push_if_absent(
                    self.attachments.entry(message_id).or_default(),
                    attachment,
                    |row| row.id,
                );
            }
        }
        self.has_more = page.has_more;
    }
}

fn replace_or_push<T, K: PartialEq>(rows: &mut Vec<T>, row: T, key: impl Fn(&T) -> K) {
    match rows.iter_mut().find(|existing| key(existing) == key(&row)) {
        Some(existing) => *existing = row,
        None => rows.push(row),
    }
}

fn push_if_absent<T, K: PartialEq>(rows: &mut Vec<T>, row: T, key: impl Fn(&T) -> K) {
    if !rows.iter().any(|existing| key(existing) == key(&row)) {
        rows.push(row);
    }
}

fn remove_by<T>(
    map: &mut HashMap<MessageId, Vec<T>>,
    matches: impl Fn(&T) -> bool,
) -> Option<MessageId> {
    for (message_id, rows) in map.iter_mut() {
        if let Some(position) = rows.iter().position(&matches) {
            rows.remove(position);
            return Some(*message_id);
        }
    }
    None
}

impl RunnerStore {
    /// Replaces every snapshot-owned map. A refetch (the store already had a sequence,
    /// so changes were missed) also drops the loaded transcripts, and `ThreadUpdated`
    /// tells open views to reload page one.
    pub fn apply_snapshot(&mut self, snapshot: Snapshot, cx: &mut Context<Self>) {
        let mut updated: HashSet<ThreadId> = HashSet::new();
        if self.sequence != 0 {
            updated.extend(self.transcripts.drain().map(|(thread, _)| thread));
            // checklist changes in the gap were missed too; page one brings them back
            self.checklists.clear();
            self.checklist_tasks.clear();
            self.checklist_runs.clear();
        }
        self.background = snapshot
            .background_tasks
            .into_iter()
            .map(|t| (t.id, t))
            .collect();
        self.sequence = snapshot.sequence;
        self.projects = snapshot
            .projects
            .into_iter()
            .map(|row| (row.id, row))
            .collect();
        self.worktrees = snapshot
            .worktrees
            .into_iter()
            .map(|row| (row.id, row))
            .collect();
        self.threads = snapshot
            .threads
            .into_iter()
            .map(|row| (row.id, row))
            .collect();
        self.turns = snapshot
            .turns
            .into_iter()
            .map(|row| (row.id, row))
            .collect();
        self.queued = snapshot
            .queued_messages
            .into_iter()
            .map(|row| (row.id, row))
            .collect();
        self.secrets = snapshot
            .pending_secrets
            .into_iter()
            .map(|row| (row.id, row))
            .collect();
        self.approvals = snapshot
            .open_approvals
            .into_iter()
            .map(|row| (row.id, row))
            .collect();
        self.questions = snapshot
            .open_questions
            .into_iter()
            .map(|row| (row.id, row))
            .collect();
        self.pr_links = snapshot
            .pr_links
            .into_iter()
            .map(|row| (row.id, row))
            .collect();
        self.queued_attachments.clear();
        for attachment in snapshot.queued_attachments {
            if let Some(queued) = attachment.queued_message_id {
                self.queued_attachments
                    .entry(queued)
                    .or_default()
                    .push(attachment);
            }
        }
        self.providers = snapshot
            .providers
            .into_iter()
            .map(|row| (row.provider, row))
            .collect();
        self.provider_tasks = snapshot
            .provider_tasks
            .into_iter()
            .map(|row| (row.id, row))
            .collect();
        updated.extend(self.threads.keys().copied());
        for thread in updated {
            cx.emit(StoreEvent::ThreadUpdated(thread));
        }
        cx.notify();
    }

    /// Creates the thread's transcript, or merges an older page into it. Only a thread's
    /// first page carries checklist rows; they fill only rows the store doesn't hold, since
    /// a held row came from a change newer than the page.
    pub fn apply_page(&mut self, thread: ThreadId, mut page: MessagePage, cx: &mut Context<Self>) {
        if let Some(checklist) = page.checklist.take() {
            for row in page.checklist_tasks.drain(..) {
                self.checklist_tasks
                    .entry(Entity::ChecklistTask(row.clone()).id())
                    .or_insert(row);
            }
            for run in page.checklist_agent_runs.drain(..) {
                push_if_absent(&mut self.checklist_runs, run, |row| {
                    (row.checklist_id.clone(), row.id.clone())
                });
            }
            self.checklists
                .entry(checklist.id.clone())
                .or_insert(checklist);
        }
        for row in page.approvals.drain(..) {
            self.approvals.entry(row.id).or_insert(row);
        }
        for row in page.questions.drain(..) {
            self.questions.entry(row.id).or_insert(row);
        }
        for turn in page.turns.drain(..) {
            self.turns.entry(turn.id).or_insert(turn);
        }
        let transcript = self.transcripts.entry(thread).or_default();
        transcript.merge_page(page);
        for row in std::mem::take(&mut transcript.pending) {
            self.upsert_transcript_row(row, Some(thread), cx);
        }
        cx.emit(StoreEvent::ThreadUpdated(thread));
        cx.notify();
    }

    pub fn set_connection(&mut self, state: ConnectionState, cx: &mut Context<Self>) {
        self.connection = state;
        cx.emit(StoreEvent::ConnectionChanged);
        cx.notify();
    }

    pub(crate) fn tool_progress(
        &mut self,
        id: protocol::ToolEventId,
        progress: String,
        cx: &mut Context<Self>,
    ) {
        for (thread, transcript) in &mut self.transcripts {
            if let Some(row) = transcript
                .tool_events
                .values_mut()
                .flatten()
                .find(|row| row.id == id && row.status == protocol::ToolStatus::Running)
            {
                row.progress = Some(progress);
                let message = row.message_id;
                if let Some(ix) = transcript.index_of(message) {
                    cx.emit(StoreEvent::EntryUpdated {
                        thread: *thread,
                        ix,
                    });
                    cx.notify();
                }
                break;
            }
        }
    }

    /// Changes at or below the current sequence are replays after a resume and are
    /// ignored.
    pub fn apply_change(&mut self, change: Change, cx: &mut Context<Self>) {
        if change.sequence <= self.sequence {
            return;
        }
        self.sequence = change.sequence;
        match (change.op, change.row) {
            (ChangeOp::Upsert, Some(row)) => self.upsert(row, cx),
            (ChangeOp::Upsert, None) => {
                log::warn!(
                    sequence = change.sequence, entity = change.entity.as_str(); "ignored upsert without row"
                );
            }
            (ChangeOp::Delete, _) => self.delete(change.entity, &change.entity_id, cx),
        }
        cx.notify();
    }

    pub fn background_tasks(&self, id: ThreadId) -> impl Iterator<Item = &protocol::Task> {
        self.background
            .values()
            .filter(move |task| task.thread_id == id)
    }
    fn upsert(&mut self, row: Entity, cx: &mut Context<Self>) {
        if let Entity::Task(t) = &row {
            if t.background && t.status == protocol::TaskStatus::Running {
                self.background.insert(t.id, t.clone());
            } else {
                self.background.remove(&t.id);
            }
            cx.emit(StoreEvent::ThreadUpdated(t.thread_id));
        }
        match row {
            Entity::Thread(thread) => {
                let id = thread.id;
                if thread.deleted_at.is_some() {
                    self.remove_thread(id);
                } else {
                    self.threads.insert(id, thread);
                }
                cx.emit(StoreEvent::ThreadUpdated(id));
            }
            Entity::Turn(turn) => {
                let thread = turn.thread_id;
                self.turns.insert(turn.id, turn);
                cx.emit(StoreEvent::ThreadUpdated(thread));
            }
            Entity::QueuedMessage(queued) => {
                let thread = queued.thread_id;
                self.queued.insert(queued.id, queued);
                cx.emit(StoreEvent::ThreadUpdated(thread));
            }
            Entity::Secret(secret) => {
                let thread = secret.thread_id;
                self.secrets.insert(secret.id, secret);
                cx.emit(StoreEvent::ThreadUpdated(thread));
            }
            Entity::Approval(approval) => {
                let thread = approval.thread_id;
                self.approvals.insert(approval.id, approval);
                cx.emit(StoreEvent::ThreadUpdated(thread));
            }
            Entity::Question(question) => {
                let thread = question.thread_id;
                self.questions.insert(question.id, question);
                cx.emit(StoreEvent::ThreadUpdated(thread));
            }
            Entity::PrLink(link) => {
                let thread = link.thread_id;
                self.pr_links.insert(link.id, link);
                cx.emit(StoreEvent::ThreadUpdated(thread));
            }
            Entity::Checklist(checklist) => {
                let thread = checklist.thread_id;
                self.checklists.insert(checklist.id.clone(), checklist);
                cx.emit(StoreEvent::ThreadUpdated(thread));
            }
            Entity::ChecklistTask(task) => {
                let thread = self.checklist_thread(&task.checklist_id);
                self.checklist_tasks
                    .insert(Entity::ChecklistTask(task.clone()).id(), task);
                if let Some(thread) = thread {
                    cx.emit(StoreEvent::ThreadUpdated(thread));
                }
            }
            Entity::ChecklistAgentRun(run) => {
                let thread = self.checklist_thread(&run.checklist_id);
                replace_or_push(&mut self.checklist_runs, run, |row| {
                    (row.checklist_id.clone(), row.id.clone())
                });
                if let Some(thread) = thread {
                    cx.emit(StoreEvent::ThreadUpdated(thread));
                }
            }
            Entity::Project(project) => {
                self.projects.insert(project.id, project);
            }
            Entity::Worktree(worktree) => {
                self.worktrees.insert(worktree.id, worktree);
            }
            Entity::ProviderStatus(status) => {
                self.providers.insert(status.provider, status);
            }
            Entity::ProviderTask(task) => {
                self.provider_tasks.insert(task.id, task);
            }
            row @ (Entity::Message(_)
            | Entity::ToolEvent(_)
            | Entity::Task(_)
            | Entity::Attachment(_)) => self.upsert_transcript_row(row, None, cx),
        }
    }

    /// `replaying` is the thread whose held rows are being replayed over its new page:
    /// only that transcript is updated, and nothing is held again.
    fn upsert_transcript_row(
        &mut self,
        row: Entity,
        replaying: Option<ThreadId>,
        cx: &mut Context<Self>,
    ) {
        if let Entity::Attachment(attachment) = &row {
            self.stage_or_unstage_attachment(attachment, cx);
        }
        let message_id = match &row {
            Entity::Message(message) => {
                return self.upsert_message(message.clone(), replaying.is_none(), cx);
            }
            Entity::ToolEvent(event) => event.message_id,
            Entity::Task(task) => task.message_id,
            // An attachment staged for a queued message has no transcript entry yet.
            Entity::Attachment(Attachment {
                message_id: Some(message_id),
                ..
            }) => *message_id,
            _ => return,
        };
        self.upsert_entry(message_id, row, replaying, cx);
    }

    /// An attachment with no message is staged for a queued message; once it carries a
    /// message id the queued message was sent, so it leaves the staged lists.
    fn stage_or_unstage_attachment(&mut self, attachment: &Attachment, cx: &mut Context<Self>) {
        match (attachment.message_id, attachment.queued_message_id) {
            (None, Some(queued)) => {
                push_if_absent(
                    self.queued_attachments.entry(queued).or_default(),
                    attachment.clone(),
                    |row| row.id,
                );
                cx.emit(StoreEvent::ThreadUpdated(attachment.thread_id));
            }
            (Some(_), _) => {
                for rows in self.queued_attachments.values_mut() {
                    rows.retain(|row| row.id != attachment.id);
                }
                self.queued_attachments.retain(|_, rows| !rows.is_empty());
            }
            (None, None) => {}
        }
    }

    fn upsert_message(&mut self, message: Message, hold: bool, cx: &mut Context<Self>) {
        if message.hidden && !message.content.starts_with(protocol::BACKGROUND_NOTICE) {
            return;
        }
        let thread = message.thread_id;
        let Some(transcript) = self.transcripts.get_mut(&thread) else {
            return;
        };
        match transcript
            .messages
            .binary_search_by_key(&message.id, |row| row.id)
        {
            Ok(ix) => {
                transcript.messages[ix] = message;
                cx.emit(StoreEvent::EntryUpdated { thread, ix });
            }
            // Older than the first loaded message: it belongs to a page not loaded yet,
            // unless that page is loading now.
            Err(0) if !transcript.messages.is_empty() => {
                if hold && transcript.loading_older {
                    transcript.pending.push(Entity::Message(message));
                }
            }
            Err(ix) => {
                transcript.messages.insert(ix, message);
                cx.emit(StoreEvent::EntryAdded { thread, ix });
            }
        }
    }

    /// Applies a tool event, task or attachment to the loaded transcript that holds
    /// `message_id`, and reports the owning message as updated. With no such transcript,
    /// every loading transcript holds the row, since the row doesn't name its thread.
    fn upsert_entry(
        &mut self,
        message_id: MessageId,
        row: Entity,
        replaying: Option<ThreadId>,
        cx: &mut Context<Self>,
    ) {
        let found = self
            .transcripts
            .iter_mut()
            .filter(|(thread, _)| replaying.is_none_or(|replaying| replaying == **thread))
            .find_map(|(thread, transcript)| {
                transcript
                    .index_of(message_id)
                    .map(|ix| (*thread, ix, transcript))
            });
        let Some((thread, ix, transcript)) = found else {
            if replaying.is_none() {
                for transcript in self
                    .transcripts
                    .values_mut()
                    .filter(|transcript| transcript.loading_older)
                {
                    transcript.pending.push(row.clone());
                }
            }
            return;
        };
        match row {
            Entity::ToolEvent(event) => replace_or_push(
                transcript.tool_events.entry(message_id).or_default(),
                event,
                |row| row.id,
            ),
            Entity::Task(task) => replace_or_push(
                transcript.tasks.entry(message_id).or_default(),
                task,
                |row| row.id,
            ),
            Entity::Attachment(attachment) => replace_or_push(
                transcript.attachments.entry(message_id).or_default(),
                attachment,
                |row| row.id,
            ),
            _ => return,
        }
        cx.emit(StoreEvent::EntryUpdated { thread, ix });
    }

    fn delete(&mut self, kind: EntityKind, id: &str, cx: &mut Context<Self>) {
        let thread = match kind {
            EntityKind::Thread => parse(id).inspect(|thread| self.remove_thread(*thread)),
            EntityKind::Turn => parse(id)
                .and_then(|id| self.turns.remove(&id))
                .map(|row| row.thread_id),
            EntityKind::QueuedMessage => parse(id)
                .and_then(|id| {
                    self.queued_attachments.remove(&id);
                    self.queued.remove(&id)
                })
                .map(|row| row.thread_id),
            EntityKind::Approval => parse(id)
                .and_then(|id| self.approvals.remove(&id))
                .map(|row| row.thread_id),
            EntityKind::Question => parse(id)
                .and_then(|id| self.questions.remove(&id))
                .map(|row| row.thread_id),
            EntityKind::PrLink => parse(id)
                .and_then(|id| self.pr_links.remove(&id))
                .map(|row| row.thread_id),
            EntityKind::Secret => parse(id)
                .and_then(|id| self.secrets.remove(&id))
                .map(|row| row.thread_id),
            EntityKind::Checklist => self.checklists.remove(id).map(|row| row.thread_id),
            EntityKind::ChecklistTask => self
                .checklist_tasks
                .remove(id)
                .and_then(|row| self.checklist_thread(&row.checklist_id)),
            EntityKind::ChecklistAgentRun => {
                let position = self
                    .checklist_runs
                    .iter()
                    .position(|row| Entity::ChecklistAgentRun(row.clone()).id() == id);
                position
                    .map(|position| self.checklist_runs.remove(position))
                    .and_then(|row| self.checklist_thread(&row.checklist_id))
            }
            EntityKind::Project => {
                parse(id).map(|id| self.projects.remove(&id));
                None
            }
            EntityKind::Worktree => {
                parse(id).map(|id| self.worktrees.remove(&id));
                None
            }
            EntityKind::ProviderStatus => {
                if let Ok(provider) = id.parse() {
                    self.providers.remove(&provider);
                }
                None
            }
            EntityKind::ProviderTask => {
                parse(id).map(|id| self.provider_tasks.remove(&id));
                None
            }
            EntityKind::Message => {
                let id: Option<MessageId> = parse(id);
                id.and_then(|id| {
                    self.transcripts
                        .iter_mut()
                        .find_map(|(thread, transcript)| {
                            let ix = transcript.index_of(id)?;
                            transcript.messages.remove(ix);
                            transcript.tool_events.remove(&id);
                            transcript.tasks.remove(&id);
                            transcript.attachments.remove(&id);
                            Some(*thread)
                        })
                })
            }
            EntityKind::ToolEvent => {
                let id = parse(id);
                self.delete_entry(cx, |transcript| {
                    remove_by(&mut transcript.tool_events, |row| Some(row.id) == id)
                });
                None
            }
            EntityKind::Task => {
                let id = parse(id);
                if let Some(row) = id.and_then(|key| self.background.remove(&key)) {
                    cx.emit(StoreEvent::ThreadUpdated(row.thread_id));
                }
                self.delete_entry(cx, |transcript| {
                    remove_by(&mut transcript.tasks, |row| Some(row.id) == id)
                });
                None
            }
            EntityKind::Attachment => {
                let id = parse(id);
                self.delete_entry(cx, |transcript| {
                    remove_by(&mut transcript.attachments, |row| Some(row.id) == id)
                });
                self.queued_attachments
                    .values()
                    .flatten()
                    .find(|row| Some(row.id) == id)
                    .map(|row| row.thread_id)
                    .inspect(|_| {
                        for rows in self.queued_attachments.values_mut() {
                            rows.retain(|row| Some(row.id) != id);
                        }
                        self.queued_attachments.retain(|_, rows| !rows.is_empty());
                    })
            }
        };
        if let Some(thread) = thread {
            cx.emit(StoreEvent::ThreadUpdated(thread));
        }
    }

    fn delete_entry(
        &mut self,
        cx: &mut Context<Self>,
        remove: impl Fn(&mut Transcript) -> Option<MessageId>,
    ) {
        for (thread, transcript) in self.transcripts.iter_mut() {
            if let Some(message_id) = remove(transcript) {
                if let Some(ix) = transcript.index_of(message_id) {
                    cx.emit(StoreEvent::EntryUpdated {
                        thread: *thread,
                        ix,
                    });
                }
                return;
            }
        }
    }

    /// The daemon writes no change rows for a deleted thread's children, so everything
    /// the store holds for it goes here.
    fn remove_thread(&mut self, thread: ThreadId) {
        self.background.retain(|_, task| task.thread_id != thread);
        self.threads.remove(&thread);
        self.turns.retain(|_, row| row.thread_id != thread);
        self.queued.retain(|_, row| row.thread_id != thread);
        self.secrets.retain(|_, row| row.thread_id != thread);
        self.approvals.retain(|_, row| row.thread_id != thread);
        self.questions.retain(|_, row| row.thread_id != thread);
        self.pr_links.retain(|_, row| row.thread_id != thread);
        for rows in self.queued_attachments.values_mut() {
            rows.retain(|row| row.thread_id != thread);
        }
        self.queued_attachments.retain(|_, rows| !rows.is_empty());
        self.remove_checklists(thread);
        self.transcripts.remove(&thread);
    }

    fn remove_checklists(&mut self, thread: ThreadId) {
        let removed: HashSet<String> = self
            .checklists
            .extract_if(|_, row| row.thread_id == thread)
            .map(|(id, _)| id)
            .collect();
        self.checklist_tasks
            .retain(|_, row| !removed.contains(&row.checklist_id));
        self.checklist_runs
            .retain(|row| !removed.contains(&row.checklist_id));
    }

    fn checklist_thread(&self, checklist_id: &str) -> Option<ThreadId> {
        self.checklists.get(checklist_id).map(|row| row.thread_id)
    }

    pub fn sequence(&self) -> i64 {
        self.sequence
    }

    pub fn connection(&self) -> &ConnectionState {
        &self.connection
    }

    /// The row the store holds under a change log key, for any entity kind.
    pub fn entity(&self, kind: EntityKind, id: &str) -> Option<Entity> {
        match kind {
            EntityKind::Project => parse(id)
                .and_then(|id| self.projects.get(&id))
                .cloned()
                .map(Entity::Project),
            EntityKind::Worktree => parse(id)
                .and_then(|id| self.worktrees.get(&id))
                .cloned()
                .map(Entity::Worktree),
            EntityKind::Thread => parse(id)
                .and_then(|id| self.threads.get(&id))
                .cloned()
                .map(Entity::Thread),
            EntityKind::Turn => parse(id)
                .and_then(|id| self.turns.get(&id))
                .cloned()
                .map(Entity::Turn),
            EntityKind::QueuedMessage => parse(id)
                .and_then(|id| self.queued.get(&id))
                .cloned()
                .map(Entity::QueuedMessage),
            EntityKind::Secret => parse(id)
                .and_then(|id| self.secrets.get(&id))
                .cloned()
                .map(Entity::Secret),
            EntityKind::Approval => parse(id)
                .and_then(|id| self.approvals.get(&id))
                .cloned()
                .map(Entity::Approval),
            EntityKind::Question => parse(id)
                .and_then(|id| self.questions.get(&id))
                .cloned()
                .map(Entity::Question),
            EntityKind::PrLink => parse(id)
                .and_then(|id| self.pr_links.get(&id))
                .cloned()
                .map(Entity::PrLink),
            EntityKind::ProviderStatus => id
                .parse()
                .ok()
                .and_then(|provider| self.providers.get(&provider))
                .cloned()
                .map(Entity::ProviderStatus),
            EntityKind::ProviderTask => parse(id)
                .and_then(|id| self.provider_tasks.get(&id))
                .cloned()
                .map(Entity::ProviderTask),
            EntityKind::Checklist => self.checklists.get(id).cloned().map(Entity::Checklist),
            EntityKind::ChecklistTask => self
                .checklist_tasks
                .get(id)
                .cloned()
                .map(Entity::ChecklistTask),
            EntityKind::ChecklistAgentRun => self
                .checklist_runs
                .iter()
                .map(|row| Entity::ChecklistAgentRun(row.clone()))
                .find(|row| row.id() == id),
            EntityKind::Message => {
                let id = parse(id)?;
                self.transcripts.values().find_map(|transcript| {
                    let ix = transcript.index_of(id)?;
                    Some(Entity::Message(transcript.messages[ix].clone()))
                })
            }
            EntityKind::ToolEvent => {
                let id = parse(id)?;
                self.transcripts
                    .values()
                    .flat_map(|transcript| transcript.tool_events.values().flatten())
                    .find(|row| row.id == id)
                    .cloned()
                    .map(Entity::ToolEvent)
            }
            EntityKind::Task => {
                let id = parse(id)?;
                self.transcripts
                    .values()
                    .flat_map(|transcript| transcript.tasks.values().flatten())
                    .find(|row| row.id == id)
                    .cloned()
                    .map(Entity::Task)
            }
            EntityKind::Attachment => {
                let id = parse(id)?;
                self.transcripts
                    .values()
                    .flat_map(|transcript| transcript.attachments.values().flatten())
                    .chain(self.queued_attachments.values().flatten())
                    .find(|row| row.id == id)
                    .cloned()
                    .map(Entity::Attachment)
            }
        }
    }

    /// Excludes removed projects. The snapshot keeps a removed project only while a live
    /// thread still references it, so `project(id)` can still name that thread's project.
    pub fn projects(&self) -> impl Iterator<Item = &Project> {
        self.projects
            .values()
            .filter(|project| project.removed_at.is_none())
    }

    pub fn project(&self, id: ProjectId) -> Option<&Project> {
        self.projects.get(&id)
    }

    pub fn worktrees_for(&self, project: ProjectId) -> Vec<&Worktree> {
        let mut worktrees: Vec<&Worktree> = self
            .worktrees
            .values()
            .filter(|worktree| worktree.project_id == project)
            .collect();
        worktrees.sort_by_key(|worktree| (worktree.created_at, worktree.id));
        worktrees
    }

    pub fn worktree(&self, id: WorktreeId) -> Option<&Worktree> {
        self.worktrees.get(&id)
    }

    pub fn threads(&self) -> impl Iterator<Item = &Thread> {
        self.threads
            .values()
            .filter(|thread| thread.deleted_at.is_none())
    }

    pub fn thread(&self, id: ThreadId) -> Option<&Thread> {
        self.threads.get(&id)
    }

    pub fn latest_turn(&self, thread: ThreadId) -> Option<&Turn> {
        self.turns
            .values()
            .filter(|turn| turn.thread_id == thread)
            .max_by_key(|turn| (turn.created_at, turn.id))
    }

    /// Send-now requests first, then oldest first.
    pub fn queued_for(&self, thread: ThreadId) -> Vec<&QueuedMessage> {
        let mut queued: Vec<&QueuedMessage> = self
            .queued
            .values()
            .filter(|row| row.thread_id == thread)
            .collect();
        queued.sort_by_key(|row| (!row.send_now_requested, row.created_at, row.id));
        queued
    }

    pub fn pending_secrets(&self, thread: ThreadId) -> Vec<&Secret> {
        let mut secrets: Vec<&Secret> = self
            .secrets
            .values()
            .filter(|row| {
                row.thread_id == thread
                    && row.status == SecretStatus::Pending
                    && row.removed_at.is_none()
            })
            .collect();
        secrets.sort_by_key(|row| (row.created_at, row.id));
        secrets
    }

    pub fn open_approval(&self, thread_id: ThreadId) -> Option<&Approval> {
        self.approvals
            .values()
            .filter(|row| row.thread_id == thread_id && row.decision.is_none())
            .min_by_key(|row| (row.created_at, row.id))
    }

    /// Oldest first.
    pub fn settled_approvals(&self, thread_id: ThreadId) -> Vec<&Approval> {
        let mut approvals: Vec<&Approval> = self
            .approvals
            .values()
            .filter(|row| row.thread_id == thread_id && row.decision.is_some())
            .collect();
        approvals.sort_by_key(|row| (row.created_at, row.id));
        approvals
    }
    /// A thread has at most one open question in practice; the oldest is the pick.
    pub fn open_question(&self, thread_id: ThreadId) -> Option<&Question> {
        self.questions
            .values()
            .filter(|row| row.thread_id == thread_id && row.status == QuestionStatus::Open)
            .min_by_key(|row| (row.created_at, row.id))
    }

    /// Oldest first.
    pub fn settled_questions(&self, thread_id: ThreadId) -> Vec<&Question> {
        let mut questions: Vec<&Question> = self
            .questions
            .values()
            .filter(|row| row.thread_id == thread_id && row.status != QuestionStatus::Open)
            .collect();
        questions.sort_by_key(|row| (row.created_at, row.id));
        questions
    }

    /// Newest first.
    pub fn pr_links(&self, thread_id: ThreadId) -> Vec<&PrLink> {
        let mut links: Vec<&PrLink> = self
            .pr_links
            .values()
            .filter(|row| row.thread_id == thread_id)
            .collect();
        links.sort_by_key(|row| std::cmp::Reverse((row.created_at, row.id)));
        links
    }

    /// Oldest first.
    pub fn attachments_for_queued(&self, queued_id: QueuedMessageId) -> Vec<&Attachment> {
        self.queued_attachments
            .get(&queued_id)
            .map(|rows| rows.iter().collect())
            .unwrap_or_default()
    }

    pub fn prompt_turn(&self, id: MessageId) -> Option<TurnId> {
        self.turns
            .values()
            .find(|turn| turn.user_message_id == id)
            .map(|t| t.id)
    }

    pub fn turn(&self, turn_id: TurnId) -> Option<&Turn> {
        self.turns.get(&turn_id)
    }

    pub fn provider(&self, provider: protocol::Provider) -> Option<&ProviderStatus> {
        self.providers.get(&provider)
    }

    pub fn latest_provider_task(&self, provider: protocol::Provider) -> Option<&ProviderTask> {
        self.provider_tasks
            .values()
            .filter(|task| task.provider == provider)
            .max_by_key(|task| (task.created_at, task.id))
    }

    /// Tasks in `position` order; runs in arrival order.
    pub fn checklist_for(
        &self,
        thread: ThreadId,
    ) -> Option<(&Checklist, Vec<&ChecklistTask>, Vec<&ChecklistAgentRun>)> {
        let checklist = self
            .checklists
            .values()
            .find(|checklist| checklist.thread_id == thread)?;
        let mut tasks: Vec<&ChecklistTask> = self
            .checklist_tasks
            .values()
            .filter(|task| task.checklist_id == checklist.id)
            .collect();
        tasks.sort_by(|a, b| (a.position, &a.id).cmp(&(b.position, &b.id)));
        let runs = self
            .checklist_runs
            .iter()
            .filter(|run| run.checklist_id == checklist.id)
            .collect();
        Some((checklist, tasks, runs))
    }

    pub fn transcript(&self, thread: ThreadId) -> Option<&Transcript> {
        self.transcripts.get(&thread)
    }

    pub(crate) fn transcript_mut(&mut self, thread: ThreadId) -> Option<&mut Transcript> {
        self.transcripts.get_mut(&thread)
    }

    /// An empty transcript while page one loads, so message changes for the thread land in
    /// it instead of being dropped.
    pub(crate) fn start_transcript(&mut self, thread: ThreadId) -> u64 {
        self.last_generation += 1;
        self.transcripts.insert(
            thread,
            Transcript {
                loading_older: true,
                generation: self.last_generation,
                ..Transcript::default()
            },
        );
        self.last_generation
    }

    /// Back to "not loaded" after page one failed, so the next `load_older` asks for page
    /// one again.
    pub(crate) fn drop_transcript(&mut self, thread: ThreadId) {
        self.transcripts.remove(&thread);
    }
}

fn parse<T: std::str::FromStr>(id: &str) -> Option<T> {
    id.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{sample, sample_changes, sample_value};
    use gpui_kit::{AppContext as _, TestAppContext};
    use std::collections::HashMap;

    /// Consumer side of the change-log contract: every frozen change sample the daemon's
    /// producer tests also check folds into a store whose rows equal the last row per id.
    /// The thread sample is kept live here (`deleted_at` cleared); deletion has its own
    /// test below.
    #[gpui_kit::test]
    fn change_samples_fold_into_the_expected_store(cx: &mut TestAppContext) {
        let snapshot: protocol::Snapshot = sample("snapshot.json");
        let page: protocol::MessagePage = sample("message-page.json");
        let thread = page.messages[0].thread_id;
        let changes: Vec<protocol::Change> = sample_changes(snapshot.sequence)
            .into_iter()
            .map(|mut change| {
                if let Some(protocol::Entity::Thread(row)) = change.row.as_mut() {
                    row.deleted_at = None;
                }
                change
            })
            .collect();
        let store = cx.new(|_| RunnerStore::default());
        store.update(cx, |store, cx| {
            store.apply_snapshot(snapshot.clone(), cx);
            // Messages and tool rows land only in a loaded transcript.
            store.apply_page(thread, page.clone(), cx);
            for change in &changes {
                store.apply_change(change.clone(), cx);
            }
        });

        let mut expected: HashMap<(protocol::EntityKind, String), Option<protocol::Entity>> =
            HashMap::new();
        for change in &changes {
            expected.insert(
                (change.entity, change.entity_id.clone()),
                change.row.clone(),
            );
        }
        store.read_with(cx, |store, _| {
            assert_eq!(
                store.sequence(),
                changes
                    .last()
                    .map_or(snapshot.sequence, |change| change.sequence)
            );
            for ((kind, id), row) in &expected {
                assert_eq!(
                    store.entity(*kind, id).as_ref(),
                    row.as_ref(),
                    "{kind:?} {id}"
                );
            }
        });
    }

    #[gpui_kit::test]
    fn questions_come_from_the_snapshot_pages_and_changes(cx: &mut TestAppContext) {
        let snapshot: protocol::Snapshot = sample("snapshot.json");
        let page: protocol::MessagePage = sample("message-page.json");
        let thread = snapshot.open_questions[0].thread_id;
        let store = cx.new(|_| RunnerStore::default());
        store.update(cx, |store, cx| {
            store.apply_snapshot(snapshot.clone(), cx);
            store.apply_page(thread, page.clone(), cx);
        });
        store.read_with(cx, |store, _| {
            assert_eq!(store.open_question(thread), snapshot.open_questions.first());
            assert_eq!(
                store.settled_questions(thread),
                page.questions.iter().collect::<Vec<_>>()
            );
            assert_eq!(
                store.pr_links(thread),
                snapshot.pr_links.iter().collect::<Vec<_>>()
            );
        });

        let mut answered = snapshot.open_questions[0].clone();
        answered.status = protocol::QuestionStatus::Answered;
        store.update(cx, |store, cx| {
            store.apply_change(
                protocol::Change {
                    sequence: snapshot.sequence + 1,
                    op: protocol::ChangeOp::Upsert,
                    entity: protocol::EntityKind::Question,
                    entity_id: answered.id.0.to_string(),
                    row: Some(protocol::Entity::Question(answered.clone())),
                    occurred_at: answered.created_at,
                },
                cx,
            );
            let mut delete: protocol::Change = sample("change-delete.json");
            delete.sequence = snapshot.sequence + 2;
            delete.entity = protocol::EntityKind::PrLink;
            delete.entity_id = snapshot.pr_links[0].id.0.to_string();
            store.apply_change(delete, cx);
        });
        store.read_with(cx, |store, _| {
            assert_eq!(store.open_question(thread), None);
            assert!(store.settled_questions(thread).contains(&&answered));
            assert!(store.pr_links(thread).is_empty());
        });
    }

    /// The page's turn and attachment use fresh ids: the shared samples give the snapshot
    /// and the page conflicting rows under the same ids, and a held row wins over a page row.
    #[gpui_kit::test]
    fn pages_bring_turns_and_hidden_messages_are_dropped(cx: &mut TestAppContext) {
        let snapshot: protocol::Snapshot = sample("snapshot.json");
        let mut page: protocol::MessagePage = sample("message-page.json");
        let thread = page.messages[0].thread_id;
        let mut page_turn = page.turns[0].clone();
        page_turn.id = protocol::TurnId(ulid::Ulid::new());
        page.turns = vec![page_turn.clone()];
        let mut hidden = page.messages[0].clone();
        hidden.id = protocol::MessageId(ulid::Ulid::new());
        hidden.hidden = true;
        page.messages.push(hidden.clone());
        let store = cx.new(|_| RunnerStore::default());
        store.update(cx, |store, cx| {
            store.apply_snapshot(snapshot.clone(), cx);
            store.apply_page(thread, page.clone(), cx);
        });
        store.read_with(cx, |store, _| {
            assert_eq!(store.turn(page_turn.id), Some(&page_turn));
            let transcript = store.transcript(thread).unwrap();
            assert!(transcript.messages.iter().all(|message| !message.hidden));
            assert!(
                transcript
                    .messages
                    .iter()
                    .any(|message| message.id == page.messages[0].id)
            );
        });

        let mut streamed = hidden;
        streamed.id = protocol::MessageId(ulid::Ulid::new());
        store.update(cx, |store, cx| {
            store.apply_change(
                protocol::Change {
                    sequence: snapshot.sequence + 1,
                    op: protocol::ChangeOp::Upsert,
                    entity: protocol::EntityKind::Message,
                    entity_id: streamed.id.0.to_string(),
                    row: Some(protocol::Entity::Message(streamed.clone())),
                    occurred_at: streamed.created_at,
                },
                cx,
            );
        });
        store.read_with(cx, |store, _| {
            let transcript = store.transcript(thread).unwrap();
            assert!(
                transcript
                    .messages
                    .iter()
                    .all(|message| message.id != streamed.id)
            );
        });
    }

    #[gpui_kit::test]
    fn queued_attachments_stay_staged_until_the_message_is_sent(cx: &mut TestAppContext) {
        let snapshot: protocol::Snapshot = sample("snapshot.json");
        let staged = snapshot.queued_attachments[0].clone();
        let queued = staged.queued_message_id.unwrap();
        let thread = staged.thread_id;
        let store = cx.new(|_| RunnerStore::default());
        store.update(cx, |store, cx| store.apply_snapshot(snapshot.clone(), cx));
        store.read_with(cx, |store, _| {
            assert_eq!(store.attachments_for_queued(queued), vec![&staged]);
        });

        let mut second = staged.clone();
        second.id = protocol::AttachmentId(ulid::Ulid::new());
        let attachment_change = |sequence, row: &protocol::Attachment| protocol::Change {
            sequence,
            op: protocol::ChangeOp::Upsert,
            entity: protocol::EntityKind::Attachment,
            entity_id: row.id.0.to_string(),
            row: Some(protocol::Entity::Attachment(row.clone())),
            occurred_at: row.created_at,
        };
        store.update(cx, |store, cx| {
            store.apply_change(attachment_change(snapshot.sequence + 1, &second), cx);
        });
        store.read_with(cx, |store, _| {
            assert_eq!(store.attachments_for_queued(queued), vec![&staged, &second]);
        });

        let mut sent = staged;
        sent.message_id = Some(protocol::MessageId(ulid::Ulid::new()));
        store.update(cx, |store, cx| {
            store.apply_change(attachment_change(snapshot.sequence + 2, &sent), cx);
        });
        store.read_with(cx, |store, _| {
            assert_eq!(store.attachments_for_queued(queued), vec![&second]);
        });

        let mut delete: protocol::Change = sample("change-delete.json");
        delete.sequence = snapshot.sequence + 3;
        delete.entity = protocol::EntityKind::QueuedMessage;
        delete.entity_id = queued.0.to_string();
        store.update(cx, |store, cx| store.apply_change(delete, cx));
        store.read_with(cx, |store, _| {
            assert!(store.attachments_for_queued(queued).is_empty());
            assert!(store.queued_for(thread).iter().all(|row| row.id != queued));
        });
    }

    #[gpui_kit::test]
    fn deleting_a_staged_attachment_removes_it_from_its_queued_message(cx: &mut TestAppContext) {
        let snapshot: protocol::Snapshot = sample("snapshot.json");
        let staged = snapshot.queued_attachments[0].clone();
        let queued = staged.queued_message_id.unwrap();
        let store = cx.new(|_| RunnerStore::default());
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let _subscription = cx.update(|cx| {
            let events = events.clone();
            cx.subscribe(&store, move |_, event: &StoreEvent, _| {
                events.borrow_mut().push(event.clone())
            })
        });
        store.update(cx, |store, cx| store.apply_snapshot(snapshot.clone(), cx));
        store.read_with(cx, |store, _| {
            assert!(
                store
                    .entity(protocol::EntityKind::Attachment, &staged.id.0.to_string())
                    .is_some()
            );
        });

        events.borrow_mut().clear();
        let mut delete: protocol::Change = sample("change-delete.json");
        delete.sequence = snapshot.sequence + 1;
        delete.entity = protocol::EntityKind::Attachment;
        delete.entity_id = staged.id.0.to_string();
        store.update(cx, |store, cx| store.apply_change(delete, cx));
        cx.run_until_parked();

        store.read_with(cx, |store, _| {
            assert!(store.attachments_for_queued(queued).is_empty());
        });
        assert!(
            events
                .borrow()
                .iter()
                .any(|event| matches!(event, StoreEvent::ThreadUpdated(thread) if *thread == staged.thread_id))
        );
    }

    #[gpui_kit::test]
    fn message_changes_emit_entry_events_for_a_loaded_transcript(cx: &mut TestAppContext) {
        let page: protocol::MessagePage = sample("message-page.json");
        let first = page
            .messages
            .first()
            .cloned()
            .expect("sample page has a message");
        let thread = first.thread_id;
        let store = cx.new(|_| RunnerStore::default());
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let _subscription = cx.update(|cx| {
            let events = events.clone();
            cx.subscribe(&store, move |_, event: &StoreEvent, _| {
                events.borrow_mut().push(event.clone())
            })
        });
        store.update(cx, |store, cx| store.apply_page(thread, page.clone(), cx));

        let mut streamed = first;
        streamed.id = protocol::MessageId(ulid::Ulid::new());
        streamed.content = "partial".into();
        let change = |sequence, message: &protocol::Message| protocol::Change {
            sequence,
            op: protocol::ChangeOp::Upsert,
            entity: protocol::EntityKind::Message,
            entity_id: message.id.0.to_string(),
            row: Some(protocol::Entity::Message(message.clone())),
            occurred_at: message.created_at,
        };
        store.update(cx, |store, cx| {
            store.apply_change(change(10_000, &streamed), cx)
        });
        streamed.content = "partial and more".into();
        store.update(cx, |store, cx| {
            store.apply_change(change(10_001, &streamed), cx)
        });
        cx.run_until_parked();

        let ix = page.messages.len();
        assert_eq!(
            events
                .borrow()
                .iter()
                .filter(|event| matches!(event, StoreEvent::EntryAdded { ix: i, .. } if *i == ix))
                .count(),
            1
        );
        assert_eq!(
            events
                .borrow()
                .iter()
                .filter(|event| matches!(event, StoreEvent::EntryUpdated { ix: i, .. } if *i == ix))
                .count(),
            1
        );
        store.read_with(cx, |store, _| {
            assert_eq!(
                store.transcript(thread).unwrap().messages[ix].content,
                "partial and more"
            );
        });
    }

    /// The daemon records only the thread's own change on delete; children are dropped
    /// client-side.
    #[gpui_kit::test]
    fn a_deleted_thread_drops_its_children(cx: &mut TestAppContext) {
        let snapshot: protocol::Snapshot = sample("snapshot.json");
        let thread = snapshot.threads[0].clone();
        let mut deleted = thread.clone();
        deleted.deleted_at = Some(thread.last_message_at);
        let upsert = protocol::Change {
            sequence: snapshot.sequence + 1,
            op: protocol::ChangeOp::Upsert,
            entity: protocol::EntityKind::Thread,
            entity_id: thread.id.0.to_string(),
            row: Some(protocol::Entity::Thread(deleted)),
            occurred_at: thread.last_message_at,
        };
        let mut delete: protocol::Change = sample("change-delete.json");
        delete.sequence = snapshot.sequence + 2;
        delete.entity = protocol::EntityKind::Thread;
        delete.entity_id = thread.id.0.to_string();
        // the delete alone must drop the children too, not only the upsert before it
        for changes in [vec![upsert, delete.clone()], vec![delete]] {
            let store = cx.new(|_| RunnerStore::default());
            store.update(cx, |store, cx| {
                store.apply_snapshot(snapshot.clone(), cx);
                store.apply_page(thread.id, sample("message-page.json"), cx);
            });
            store.read_with(cx, |store, _| {
                assert!(store.latest_turn(thread.id).is_some());
                assert!(store.transcript(thread.id).is_some());
            });
            store.update(cx, |store, cx| {
                for change in changes {
                    store.apply_change(change, cx);
                }
            });
            store.read_with(cx, |store, _| {
                assert!(store.thread(thread.id).is_none());
                assert!(store.threads().all(|row| row.id != thread.id));
                assert!(store.latest_turn(thread.id).is_none());
                assert!(store.queued_for(thread.id).is_empty());
                assert!(store.pending_secrets(thread.id).is_empty());
                assert!(store.open_question(thread.id).is_none());
                assert!(store.settled_questions(thread.id).is_empty());
                assert!(store.pr_links(thread.id).is_empty());
                assert!(store.checklist_for(thread.id).is_none());
                assert!(store.transcript(thread.id).is_none());
            });
        }
    }

    /// Checklist rows arrive with a thread's first page, then by change.
    #[gpui_kit::test]
    fn the_first_page_brings_the_checklist(cx: &mut TestAppContext) {
        let mut page = sample_value("message-page.json");
        page["checklist"] = sample_value("change-checklist.json")["row"]["row"].clone();
        page["checklist_tasks"] =
            serde_json::json!([sample_value("change-checklist-task.json")["row"]["row"].clone()]);
        page["checklist_agent_runs"] =
            serde_json::json!([
                sample_value("change-checklist-agent-run.json")["row"]["row"].clone()
            ]);
        let page: protocol::MessagePage =
            serde_json::from_value(page).expect("checklist fields decode as protocol types");
        let thread = page.messages[0].thread_id;
        let store = cx.new(|_| RunnerStore::default());
        store.update(cx, |store, cx| store.apply_page(thread, page, cx));
        store.read_with(cx, |store, _| {
            let (_, tasks, runs) = store
                .checklist_for(thread)
                .expect("checklist loaded with page one");
            assert_eq!((tasks.len(), runs.len()), (1, 1));
        });
    }

    /// Checklist changes missed during a `snapshot_required` gap are only fixed by the
    /// page one that follows the refetch.
    #[gpui_kit::test]
    fn after_a_refetch_page_one_replaces_the_pre_gap_checklist(cx: &mut TestAppContext) {
        let snapshot: protocol::Snapshot = sample("snapshot.json");
        let before: protocol::MessagePage = sample("message-page.json");
        let thread = before.messages[0].thread_id;
        let mut after = before.clone();
        let checklist = after
            .checklist
            .as_mut()
            .expect("sample page has a checklist");
        checklist.title = "Renamed during the gap".into();
        after.checklist_tasks[0].title = "Retitled during the gap".into();
        let mut later = snapshot.clone();
        later.sequence += 500;
        let store = cx.new(|_| RunnerStore::default());
        store.update(cx, |store, cx| {
            store.apply_snapshot(snapshot, cx);
            store.apply_page(thread, before, cx);
            store.apply_snapshot(later, cx);
            store.apply_page(thread, after.clone(), cx);
        });
        store.read_with(cx, |store, _| {
            let (checklist, tasks, _) = store.checklist_for(thread).unwrap();
            assert_eq!(checklist.title, "Renamed during the gap");
            let task = tasks
                .iter()
                .find(|row| row.id == after.checklist_tasks[0].id)
                .unwrap();
            assert_eq!(task.title, "Retitled during the gap");
        });
    }
}
