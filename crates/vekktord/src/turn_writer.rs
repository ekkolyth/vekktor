use laravel::db;
use laravel::model::{create, update};
use laravel::str::Ulid;
use laravel::time::{SignedDuration, Timestamp};
use protocol::Entity;
use protocol::checklist::{ChecklistChange, ChecklistTaskRecord};
use providers::limits::{EventsBudget, cap_output};
use providers::messages::INVALID_SESSION;
use providers::{ChecklistUpdate, ProviderEvent, TaskUpdate, ToolStart};

use crate::changes;
use crate::checklist;
use crate::commands::WRITE_ATTEMPTS;
use crate::diagnostics::redact_values;
use crate::models::{Message, Task, TaskStatus, Thread, ToolEvent, ToolStatus, Turn};
use crate::secrets;
use crate::threads::TurnEnd;
use crate::worktrees::stored_precision;

/// Trailing-edge write window: the first change starts the timer and later changes ride the
/// same write.
pub struct Coalescer {
    interval: SignedDuration,
    pending_since: Option<Timestamp>,
}

impl Coalescer {
    pub fn new(interval: SignedDuration) -> Self {
        Self {
            interval,
            pending_since: None,
        }
    }

    pub fn mark(&mut self, now: Timestamp) {
        self.pending_since.get_or_insert(now);
    }

    pub fn due(&self, now: Timestamp) -> bool {
        self.pending_since
            .is_some_and(|since| now.duration_since(since) >= self.interval)
    }

    pub fn flushed(&mut self) {
        self.pending_since = None;
    }
}

fn now() -> Timestamp {
    stored_precision(laravel::now().timestamp())
}

struct ToolSlot {
    id: Ulid,
    start: ToolStart,
    status: ToolStatus,
    exit_code: Option<i32>,
    diff: Option<String>,
    progress: Option<String>,
    output: Option<String>,
    output_truncated: bool,
    started_at: Timestamp,
    completed_at: Option<Timestamp>,
    persisted: bool,
    dirty: bool,
}

struct TaskSlot {
    id: Ulid,
    update: TaskUpdate,
    persisted: bool,
    dirty: bool,
}

/// The in-memory state of one claimed turn's reply, written by `flush`.
pub struct TurnWriter {
    usage: Option<protocol::TurnUsage>,
    compaction: Option<protocol::Compaction>,
    plan: Option<String>,
    turn_id: Ulid,
    thread_id: Ulid,
    message_id: Ulid,
    stored_session_id: Option<String>,
    reply_id: Option<String>,
    session_id: Option<String>,
    content: String,
    thinking: Option<String>,
    events_truncated: bool,
    message_dirty: bool,
    tools: Vec<ToolSlot>,
    tasks: Vec<TaskSlot>,
    budget: EventsBudget,
    checklist: Vec<ChecklistUpdate>,
    usage_limited: bool,
    usage_resets_at: Option<Timestamp>,
    /// Every secret value seen during the turn. It only grows: rows are deleted when the turn
    /// finishes, after the writer's last flush, and a value read from a file can be echoed late.
    redactions: Vec<String>,
}

impl TurnWriter {
    pub fn new(turn: &Turn, thread: &Thread, message: Message, redactions: Vec<String>) -> Self {
        Self {
            usage: None,
            compaction: None,
            plan: None,
            turn_id: turn.id,
            thread_id: thread.id,
            stored_session_id: thread.provider_session_id.clone(),
            reply_id: None,
            session_id: None,
            content: message.content.clone(),
            thinking: message.thinking.clone(),
            events_truncated: message.events_truncated,
            message_id: message.id,
            message_dirty: false,
            tools: Vec::new(),
            tasks: Vec::new(),
            budget: EventsBudget::new(),
            checklist: Vec::new(),
            usage_limited: false,
            usage_resets_at: None,
            redactions,
        }
    }

    /// `text` with every secret value seen so far cut out.
    pub fn redact(&self, text: &str) -> String {
        redact_values(text, &self.redactions)
    }

    /// Whether `flush` has anything to write.
    pub fn is_dirty(&self) -> bool {
        self.usage.is_some()
            || self.compaction.is_some()
            || self.plan.is_some()
            || self.message_dirty
            || self.session_id.is_some()
            || !self.checklist.is_empty()
            || self.tools.iter().any(|tool| tool.dirty)
            || self.tasks.iter().any(|task| task.dirty)
    }

    pub fn apply(&mut self, event: ProviderEvent) -> Option<TurnEnd> {
        match event {
            ProviderEvent::SessionId(id) => match &self.stored_session_id {
                None => {
                    self.stored_session_id = Some(id.clone());
                    self.session_id = Some(id);
                }
                Some(stored) if *stored == id => {}
                Some(_) => return Some(failed(INVALID_SESSION, false, None)),
            },
            ProviderEvent::ReplyId(id) => {
                self.reply_id = Some(id);
                self.message_dirty = true;
            }
            ProviderEvent::Usage(usage) => self.usage = Some(usage),
            ProviderEvent::Compacted(data) => self.compaction = Some(data),
            ProviderEvent::Plan(full) => self.plan = Some(full),
            ProviderEvent::Text(full) => {
                self.content = full;
                self.message_dirty = true;
            }
            ProviderEvent::Thinking(full) => {
                self.thinking = Some(full);
                self.message_dirty = true;
            }
            ProviderEvent::WaitingOnTasks(_) => {}
            ProviderEvent::ToolStarted(start) => self.tools.push(ToolSlot {
                id: laravel::str::ulid(),
                start,
                status: ToolStatus::Running,
                exit_code: None,
                diff: None,
                progress: None,
                output: None,
                output_truncated: false,
                started_at: now(),
                completed_at: None,
                persisted: false,
                dirty: true,
            }),
            ProviderEvent::ToolResultDetails {
                tool_id,
                exit_code,
                diff,
            } => {
                let mut truncated = false;
                let diff = diff.map(|text| {
                    let (capped, cut) = cap_output(&self.redact(&text));
                    let (kept, over) = self.budget.take(&capped);
                    truncated = cut || over;
                    if over {
                        self.events_truncated = true;
                        self.message_dirty = true;
                    }
                    kept
                });
                if let Some(tool) = self.tool(&tool_id) {
                    tool.exit_code = exit_code;
                    tool.diff = diff;
                    tool.output_truncated |= truncated;
                    tool.dirty = true;
                }
            }
            ProviderEvent::ToolOutput { tool_id, output } => {
                let progress = cap_output(&self.redact(&output)).0;
                if let Some(tool) = self.tool(&tool_id) {
                    tool.progress = Some(progress);
                    tool.dirty = true;
                }
            }
            ProviderEvent::ToolCompleted { tool_id, output } => {
                let Some(index) = self
                    .tools
                    .iter()
                    .rposition(|tool| tool.start.tool_id == tool_id)
                else {
                    return None;
                };
                let output = output.map(|output| self.redact(&output));
                let (output, truncated) = match output {
                    Some(output) => {
                        let (capped, capped_cut) = cap_output(&output);
                        let (kept, budget_cut) = self.budget.take(&capped);
                        if budget_cut && !self.events_truncated {
                            self.events_truncated = true;
                            self.message_dirty = true;
                        }
                        (Some(kept), capped_cut || budget_cut)
                    }
                    None => (None, false),
                };
                let tool = &mut self.tools[index];
                tool.progress = None;
                tool.status = ToolStatus::Complete;
                tool.completed_at = Some(now());
                tool.output = output;
                tool.output_truncated = truncated;
                tool.dirty = true;
            }
            ProviderEvent::TaskUpdated(update) => {
                match self
                    .tasks
                    .iter_mut()
                    .find(|task| task.update.native_task_id == update.native_task_id)
                {
                    Some(task) => {
                        task.update = update;
                        task.dirty = true;
                    }
                    None => self.tasks.push(TaskSlot {
                        id: laravel::str::ulid(),
                        update,
                        persisted: false,
                        dirty: true,
                    }),
                }
            }
            ProviderEvent::Checklist(update) => self.checklist.push(update),
            ProviderEvent::UsageLimit { resets_at } => {
                self.usage_limited = true;
                self.usage_resets_at = resets_at;
            }
            ProviderEvent::Completed => return Some(TurnEnd::Completed),
            ProviderEvent::Interrupted => return Some(TurnEnd::Interrupted),
            ProviderEvent::Failed(error) => {
                return Some(failed(&error, self.usage_limited, self.usage_resets_at));
            }
        }
        None
    }

    fn tool(&mut self, tool_id: &str) -> Option<&mut ToolSlot> {
        self.tools
            .iter_mut()
            .rev()
            .find(|tool| tool.start.tool_id == tool_id)
    }

    pub fn running_background(&self) -> Vec<Ulid> {
        self.tasks
            .iter()
            .filter(|slot| {
                slot.update.background && slot.update.status == protocol::TaskStatus::Running
            })
            .map(|slot| slot.id)
            .collect()
    }

    fn task_id(&self, native_task_id: Option<&str>) -> Option<Ulid> {
        let native_task_id = native_task_id?;
        self.tasks
            .iter()
            .find(|task| task.update.native_task_id == native_task_id)
            .map(|task| task.id)
    }

    /// Picks up the values stored since the last load. The size caps cut text through the middle,
    /// so a value must be known before the next event is applied, not only at the next flush.
    pub async fn reload_redactions(&mut self) -> laravel::Result<()> {
        for value in secrets::redactions(self.thread_id).await? {
            if !self.redactions.contains(&value) {
                self.redactions.push(value);
            }
        }
        Ok(())
    }

    /// Writes every changed row, with its change row, in one transaction. Rows are re-read
    /// inside it, so a retried transaction writes the same values again.
    pub async fn flush(&mut self) -> laravel::Result<()> {
        // reloaded every time, even with nothing to write: a value answered mid-turn must be cut
        // from the rest of the reply and from the error a failed turn stores
        self.reload_redactions().await?;
        if !self.is_dirty() {
            return Ok(());
        }
        let writer = Redacted { writer: self };
        db::transaction_with_attempts(WRITE_ATTEMPTS, async |_tx| writer.write().await).await?;
        self.usage = None;
        self.compaction = None;
        self.plan = None;
        self.message_dirty = false;
        self.session_id = None;
        self.checklist.clear();
        for tool in self.tools.iter_mut().filter(|tool| tool.dirty) {
            tool.dirty = false;
            tool.persisted = true;
        }
        for task in self.tasks.iter_mut().filter(|task| task.dirty) {
            task.dirty = false;
            task.persisted = true;
        }
        Ok(())
    }
}

/// A writer whose stored text has the thread's secret values cut out.
struct Redacted<'a> {
    writer: &'a TurnWriter,
}

impl Redacted<'_> {
    fn text(&self, text: &str) -> String {
        self.writer.redact(text)
    }

    fn optional(&self, text: Option<&str>) -> Option<String> {
        text.map(|text| self.text(text))
    }

    async fn write(&self) -> laravel::Result<()> {
        if let Some(session_id) = self.writer.session_id.clone() {
            let mut thread = Thread::find_or_fail(self.writer.thread_id).await?;
            if thread.provider_session_id.is_none() {
                update!(thread {
                    provider_session_id: Some(session_id),
                    pending_fork: None,
                })
                .await?;
                changes::record(Entity::Thread((&thread).into())).await?;
            }
        }
        if self.writer.usage.is_some() || self.writer.compaction.is_some() {
            let mut turn = Turn::find_or_fail(self.writer.turn_id).await?;
            let usage = self
                .writer
                .usage
                .clone()
                .map(db::Json)
                .or_else(|| turn.usage.clone());
            let mut compaction = self
                .writer
                .compaction
                .clone()
                .map(db::Json)
                .or_else(|| turn.compaction.clone());
            if let Some(c) = &mut compaction {
                if c.0.before.is_none() {
                    c.0.before = Turn::query()
                        .filter(
                            Turn::thread_id.eq(turn.thread_id)
                                & Turn::created_at.lt(turn.created_at)
                                & Turn::usage.is_not_null(),
                        )
                        .order_by(Turn::created_at.desc())
                        .first()
                        .await?
                        .and_then(|t| t.usage?.0.context_used);
                }
                if c.0.after.is_none() {
                    c.0.after = self.writer.usage.as_ref().and_then(|u| u.context_used);
                }
            }
            update!(turn {
                usage: usage,
                compaction: compaction
            })
            .await?;
            changes::record(Entity::Turn((&turn).into())).await?;
        }
        if let Some(markdown) = &self.writer.plan {
            let mut turn = Turn::find_or_fail(self.writer.turn_id).await?;
            let plan = protocol::ProposedPlan {
                turn_id: protocol::TurnId(turn.id),
                status: protocol::PlanStatus::Draft,
                markdown: self.text(markdown),
            };
            update!(turn {
                plan: Some(db::Json(plan))
            })
            .await?;
            changes::record(Entity::Turn((&turn).into())).await?;
        }
        if self.writer.message_dirty {
            let mut message = Message::find_or_fail(self.writer.message_id).await?;
            update!(message {
                content: self.text(&self.writer.content),
                fork_point: self
                    .writer
                    .stored_session_id
                    .clone()
                    .zip(self.writer.reply_id.clone())
                    .map(db::Json),
                thinking: self.optional(self.writer.thinking.as_deref()),
                events_truncated: self.writer.events_truncated,
            })
            .await?;
            changes::record(Entity::Message((&message).into())).await?;
        }
        for (index, task) in self
            .writer
            .tasks
            .iter()
            .enumerate()
            .filter(|(_, task)| task.dirty)
        {
            self.write_task(index, task).await?;
        }
        for tool in self.writer.tools.iter().filter(|tool| tool.dirty) {
            self.write_tool(tool).await?;
        }
        if !self.writer.checklist.is_empty() {
            let turn = Turn::find_or_fail(self.writer.turn_id).await?;
            for update in &self.writer.checklist {
                // apply numbers the update and logs a refusal itself; boxed because its future
                // is too large for a test thread's stack nested this deep
                Box::pin(checklist::apply(&turn, self.checklist(update))).await?;
            }
        }
        Ok(())
    }

    fn checklist(&self, update: &ChecklistUpdate) -> ChecklistUpdate {
        let mut update = update.clone();
        let tasks = match &mut update.change {
            ChecklistChange::Tasks { tasks, .. } => tasks,
            ChecklistChange::AssignWorker { initial_tasks, .. } => initial_tasks,
            _ => return update,
        };
        for task in tasks.iter_mut() {
            let ChecklistTaskRecord {
                title,
                status_explanation,
                ..
            } = task;
            *title = self.text(title);
            *status_explanation = self.optional(status_explanation.as_deref());
        }
        update
    }

    async fn write_task(&self, index: usize, slot: &TaskSlot) -> laravel::Result<()> {
        let mut update = slot.update.clone();
        update.description = self.text(&update.description);
        update.last_tool = self.optional(update.last_tool.as_deref());
        update.summary = self.optional(update.summary.as_deref());
        // a parent announced after its child has no row yet; the child's next update links it
        let parent_task_id = update.parent_native_task_id.as_deref().and_then(|native| {
            self.writer
                .tasks
                .iter()
                .enumerate()
                .find(|(_, task)| task.update.native_task_id == native)
                .filter(|(parent, task)| task.persisted || *parent < index)
                .map(|(_, task)| task.id)
        });
        let status: TaskStatus = update.status.into();
        let started_at = stored_precision(update.started_at);
        let completed_at = update.completed_at.map(stored_precision);
        let task = if slot.persisted {
            let mut task = Task::find_or_fail(slot.id).await?;
            update!(task {
                tool_id: update.tool_id,
                parent_task_id,
                subagent_type: update.subagent_type,
                description: update.description,
                status,
                background: update.background,
                last_tool: update.last_tool,
                summary: update.summary,
                tool_uses: update.tool_uses,
                tokens: update.tokens,
                started_at,
                completed_at,
            })
            .await?;
            task
        } else {
            create!(Task {
                thread_id: self.writer.thread_id,
                kind: laravel::db::Json(update.kind),
                process_id: update.process_id,
                id: slot.id,
                message_id: self.writer.message_id,
                native_task_id: update.native_task_id,
                tool_id: update.tool_id,
                parent_task_id,
                subagent_type: update.subagent_type,
                description: update.description,
                status,
                background: update.background,
                last_tool: update.last_tool,
                summary: update.summary,
                tool_uses: update.tool_uses,
                tokens: update.tokens,
                started_at,
                completed_at,
            })
            .await?
        };
        changes::record(Entity::Task((&task).into())).await?;
        Ok(())
    }

    async fn write_tool(&self, slot: &ToolSlot) -> laravel::Result<()> {
        // Codex reports a subagent's tools on their own, naming the subagent's task
        let task_id = self.writer.task_id(slot.start.task_native_id.as_deref());
        let tool = if slot.persisted {
            let mut tool = ToolEvent::find_or_fail(slot.id).await?;
            update!(tool {
                task_id,
                status: slot.status,
                exit_code: slot.exit_code,
                diff: self.optional(slot.diff.as_deref()),
                progress: self.optional(slot.progress.as_deref()),
                output: self.optional(slot.output.as_deref()),
                output_truncated: slot.output_truncated,
                completed_at: slot.completed_at,
            })
            .await?;
            tool
        } else {
            create!(ToolEvent {
                id: slot.id,
                message_id: self.writer.message_id,
                task_id,
                tool_id: slot.start.tool_id.clone(),
                name: slot.start.name.clone(),
                preview: self.optional(slot.start.preview.as_deref()),
                status: slot.status,
                exit_code: slot.exit_code,
                diff: self.optional(slot.diff.as_deref()),
                progress: self.optional(slot.progress.as_deref()),
                output: self.optional(slot.output.as_deref()),
                output_truncated: slot.output_truncated,
                risk_flagged: slot.start.preview.as_deref().is_some_and(|preview| {
                    let lower = preview.to_ascii_lowercase();
                    [
                        "rm -rf ",
                        "git reset --hard",
                        "git clean -f",
                        "git push --force",
                        "drop database ",
                        "drop table ",
                        "remove-item -recurse",
                    ]
                    .iter()
                    .any(|pattern| lower.contains(pattern))
                }),
                started_at: slot.started_at,
                completed_at: slot.completed_at,
            })
            .await?
        };
        if !slot.persisted || slot.status == ToolStatus::Complete {
            let mut row = protocol::ToolEvent::from(&tool);
            row.progress = None;
            changes::record(Entity::ToolEvent(row)).await?;
        }
        Ok(())
    }
}

fn failed(error: &str, usage_limited: bool, usage_resets_at: Option<Timestamp>) -> TurnEnd {
    TurnEnd::Failed {
        error: error.to_owned(),
        usage_resets_at,
        usage_limited,
    }
}
