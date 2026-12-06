//! The daemon's authority over a thread's Checklist: validates each provider update, stores the
//! rows and records their change rows. Every function but `apply` and `delete_page` runs inside
//! the caller's transaction.
use std::collections::{HashMap, HashSet};

use laravel::db::{self, Json};
use laravel::model::{create, update};
use laravel::str::Ulid;
use protocol::checklist::{
    AckStatus, ChecklistAck, ChecklistChange, ChecklistCursor, ChecklistState, ChecklistUpdate,
    NativeAgentBinding, NativeTaskBinding, NativeToolReceipt, digest, worker_run_id,
};
use protocol::{
    Checklist, ChecklistAgentRun, ChecklistTask, Entity, ExecutionState, ThreadId, TurnId,
};
use providers::checklist::state::{ReduceContext, close_runs, compare_tasks, is_open_run, reduce};
use serde_json::{Value, json};

use crate::changes;
use crate::commands::WRITE_ATTEMPTS;
use crate::models::{
    ChecklistAgentRow, ChecklistAttemptRow, ChecklistBindingRow, ChecklistReceiptRow, ChecklistRow,
    ChecklistRunRow, ChecklistTaskRow, OpenedRoot, Thread, Turn, TurnStatus,
};

const MAX_CHILD_ROWS: usize = 512;
const MAX_ARRAY_ENTRIES: usize = 512;
const MAX_THREAD_BYTES: usize = 512 * 1024;
const MAX_ROW_BYTES: usize = 64 * 1024;
const MAX_UPDATE_BYTES: usize = 256 * 1024;
const MAX_WRITER_BYTES: usize = 128;
const MAX_TURN_SLOT_BYTES: usize = 128;
const MAX_OPEN_ORIGINS: usize = 8;
/// what a stored row adds to its body: its id and creation time
const ROW_METADATA_BYTES: usize = 128;

const NEEDS_CLAIMED_TURN: &str = "Checklist writer requires a claimed turn.";
const WRITER_TOO_LARGE: &str = "Checklist writer exceeds its capacity.";
const WRITER_OF_ANOTHER_THREAD: &str = "Checklist writer belongs to another thread.";
const TURN_ALREADY_OPENED: &str = "This turn already opened a Checklist writer.";
const ANOTHER_TURN_OWNS_WRITER: &str = "Another turn owns the Checklist writer.";
const STORAGE_TOO_LARGE: &str = "Checklist storage exceeds its capacity.";
const ROOT_ALREADY_ATTACHED: &str = "Checklist root is already attached.";
const WRITER_ALREADY_CLOSED: &str = "Checklist writer is already closed.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootOutcome {
    Completed,
    Interrupted,
    Failed,
}

impl RootOutcome {
    fn execution_state(self) -> ExecutionState {
        match self {
            Self::Completed => ExecutionState::Completed,
            Self::Interrupted => ExecutionState::Interrupted,
            Self::Failed => ExecutionState::Failed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseReason {
    Interrupted,
    Failed,
}

impl From<CloseReason> for RootOutcome {
    fn from(reason: CloseReason) -> Self {
        match reason {
            CloseReason::Interrupted => Self::Interrupted,
            CloseReason::Failed => Self::Failed,
        }
    }
}

/// A thread's stored rows next to the state they decode to.
struct Saved {
    state: ChecklistState,
    tasks: Vec<ChecklistTaskRow>,
    runs: Vec<ChecklistRunRow>,
    agents: Vec<ChecklistAgentRow>,
    attempts: Vec<ChecklistAttemptRow>,
    bindings: Vec<ChecklistBindingRow>,
    receipts: Vec<ChecklistReceiptRow>,
}

fn now_millis() -> i64 {
    laravel::now().timestamp().as_millisecond()
}

fn is_claimed_root(turn: &Turn) -> bool {
    turn.status == TurnStatus::Running
        && turn.started_at.is_some()
        && turn.assistant_message_id.is_some()
}

fn encoded_bytes(value: &impl serde::Serialize) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |bytes| bytes.len())
}

fn has_oversized_array(value: &Value) -> bool {
    match value {
        Value::Array(items) => {
            items.len() > MAX_ARRAY_ENTRIES || items.iter().any(has_oversized_array)
        }
        Value::Object(fields) => fields.values().any(has_oversized_array),
        _ => false,
    }
}

async fn header_row(thread_id: Ulid) -> laravel::Result<Option<ChecklistRow>> {
    ChecklistRow::query()
        .filter(ChecklistRow::thread_id.eq(thread_id))
        .first()
        .await
}

async fn turn_by_id(id: &str) -> laravel::Result<Option<Turn>> {
    match id.parse::<Ulid>() {
        Ok(id) => Turn::query().filter(Turn::id.eq(id)).first().await,
        Err(_) => Ok(None),
    }
}

async fn origin_was_interrupted(id: &str) -> laravel::Result<bool> {
    Ok(turn_by_id(id)
        .await?
        .is_some_and(|turn| turn.interrupt_requested || turn.status == TurnStatus::Interrupted))
}

fn state_for_thread(mut state: ChecklistState, thread_id: Ulid) -> ChecklistState {
    if let Some(checklist) = &mut state.checklist {
        checklist.thread_id = thread_id.to_string();
    }
    state
}

pub async fn open(
    thread: ThreadId,
    turn: TurnId,
    writer_id: &str,
) -> laravel::Result<ChecklistState> {
    let (thread_id, turn_id) = (thread.0, turn.0);
    let claimed = turn_by_id(&turn_id.to_string()).await?.filter(|row| {
        row.thread_id == thread_id && is_claimed_root(row) && !row.interrupt_requested
    });
    if claimed.is_none() || writer_id.is_empty() {
        return Err(laravel::Error::msg(NEEDS_CLAIMED_TURN));
    }
    let turn_text = turn_id.to_string();
    if writer_id.len() > MAX_WRITER_BYTES || encoded_bytes(&turn_text) > MAX_TURN_SLOT_BYTES {
        return Err(laravel::Error::msg(WRITER_TOO_LARGE));
    }

    let writers = ChecklistRow::query()
        .filter(ChecklistRow::cursor.is_not_null())
        .get()
        .await?;
    let existing_writer = writers.iter().find(|row| {
        row.cursor
            .as_ref()
            .is_some_and(|cursor| cursor.0.writer_id == writer_id)
    });
    if existing_writer.is_some_and(|row| row.thread_id != thread_id) {
        return Err(laravel::Error::msg(WRITER_OF_ANOTHER_THREAD));
    }

    let header = header_row(thread_id).await?;
    let opened = header
        .as_ref()
        .and_then(|row| row.opened_root.as_ref())
        .map(|opened| opened.0.clone());
    let cursor_writer = header
        .as_ref()
        .and_then(|row| row.cursor.as_ref())
        .map(|cursor| cursor.0.writer_id.clone());
    if let Some(opened) = &opened {
        if opened.turn_id == turn_text {
            if opened.writer_id != writer_id || cursor_writer.as_deref() != Some(writer_id) {
                return Err(laravel::Error::msg(TURN_ALREADY_OPENED));
            }
        } else if turn_by_id(&opened.turn_id).await?.is_some_and(|previous| {
            matches!(previous.status, TurnStatus::Running | TurnStatus::Pending)
        }) {
            return Err(laravel::Error::msg(ANOTHER_TURN_OWNS_WRITER));
        }
    }

    let saved = load_saved(thread_id).await?;
    if !fits(thread_id, &saved.state, writer_id) {
        return Err(laravel::Error::msg(STORAGE_TOO_LARGE));
    }
    let new_opened = OpenedRoot {
        turn_id: turn_text.clone(),
        writer_id: writer_id.to_owned(),
        suppressed: false,
        failed: None,
    };
    if cursor_writer.as_deref() == Some(writer_id) {
        if let Some(mut header) = header
            && opened.as_ref().map(|opened| opened.turn_id.as_str()) != Some(turn_text.as_str())
        {
            update!(header {
                opened_root: Some(Json(new_opened))
            })
            .await?;
        }
        return Ok(state_for_thread(saved.state, thread_id));
    }
    if saved
        .state
        .identity
        .attempts
        .iter()
        .any(|attempt| attempt.run_id == turn_text)
    {
        return Err(laravel::Error::msg(ROOT_ALREADY_ATTACHED));
    }
    if opened
        .as_ref()
        .is_some_and(|opened| opened.writer_id == writer_id)
        || saved
            .state
            .identity
            .attempts
            .iter()
            .any(|attempt| attempt.writer_id == writer_id)
    {
        return Err(laravel::Error::msg(WRITER_ALREADY_CLOSED));
    }

    let mut next = reconcile_writer(&saved.state, CloseReason::Failed, now_millis()).await?;
    next.cursor = Some(ChecklistCursor {
        writer_id: writer_id.to_owned(),
        sequence: 0,
        last_envelope_digest: None,
        acknowledged_revision: next.revision,
    });
    match header {
        Some(mut header) => {
            persist(thread_id, &mut header, &saved, &next).await?;
            update!(header {
                opened_root: Some(Json(new_opened))
            })
            .await?;
        }
        None => {
            create!(ChecklistRow {
                thread_id,
                checklist: None,
                cursor: next.cursor.clone().map(Json),
                opened_root: Some(Json(new_opened)),
                revision: i64::try_from(next.revision).unwrap_or(i64::MAX),
            })
            .await?;
        }
    }
    Ok(state_for_thread(next, thread_id))
}

pub async fn write(update: &ChecklistUpdate) -> laravel::Result<ChecklistAck> {
    let Ok(thread_id) = update.thread_id.parse::<Ulid>() else {
        return Ok(ChecklistAck {
            status: AckStatus::Stale,
            revision: 0,
        });
    };
    let header = header_row(thread_id).await?;
    let revision = header
        .as_ref()
        .map_or(0, |row| u64::try_from(row.revision).unwrap_or(0));
    let ack = |status| Ok(ChecklistAck { status, revision });
    let Some(header) = header else {
        return ack(AckStatus::Stale);
    };
    let Some(cursor) = header.cursor.as_ref().map(|cursor| cursor.0.clone()) else {
        return ack(AckStatus::Stale);
    };
    if cursor.writer_id != update.writer_id {
        return ack(AckStatus::Stale);
    }
    if update.sequence == 0 {
        return ack(AckStatus::Invalid);
    }
    if update.sequence < cursor.sequence {
        return ack(AckStatus::Stale);
    }
    if update.sequence > cursor.sequence + 1 {
        return ack(AckStatus::Gap);
    }
    if update.sequence == cursor.sequence {
        if update.validate().is_err() {
            return ack(AckStatus::Invalid);
        }
        return if cursor.last_envelope_digest.as_deref() == Some(digest(update).as_str()) {
            Ok(ChecklistAck {
                status: AckStatus::Duplicate,
                revision: cursor.acknowledged_revision,
            })
        } else {
            ack(AckStatus::Invalid)
        };
    }

    let Some(thread) = Thread::query()
        .filter(Thread::id.eq(thread_id))
        .first()
        .await?
    else {
        return ack(AckStatus::Invalid);
    };
    let saved = load_saved(thread_id).await?;
    let change = &update.change;
    let source = saved
        .state
        .runs
        .iter()
        .find(|run| run.id == update.source_run_id);
    let source_attempt = saved
        .state
        .identity
        .attempts
        .iter()
        .find(|attempt| attempt.run_id == update.source_run_id);

    let mut claimed_root_run_id = None;
    if let ChecklistChange::AttachRoot { run, .. } = change {
        let Some(opened) = header.opened_root.as_ref().map(|opened| &opened.0) else {
            return ack(AckStatus::Invalid);
        };
        if opened.writer_id != update.writer_id
            || opened.turn_id != update.source_run_id
            || run.provider != protocol::Provider::from(thread.provider)
        {
            return ack(AckStatus::Invalid);
        }
        let Some(turn) = turn_by_id(&opened.turn_id)
            .await?
            .filter(|turn| turn.thread_id == thread_id)
        else {
            return ack(AckStatus::Invalid);
        };
        if !is_claimed_root(&turn) || turn.interrupt_requested {
            return ack(AckStatus::Stale);
        }
        claimed_root_run_id = Some(turn.id.to_string());
    } else {
        let (Some(source), Some(source_attempt)) = (source, source_attempt) else {
            return ack(AckStatus::Invalid);
        };
        if source_attempt.writer_id != cursor.writer_id || !is_open_run(source) {
            return ack(AckStatus::Stale);
        }
        if origin_was_interrupted(&source_attempt.origin_turn_id).await? {
            return ack(AckStatus::Stale);
        }
    }
    let context = ReduceContext {
        claimed_root_run_id,
        now: now_millis(),
        thread_id: thread_id.to_string(),
        thread_title: thread.title.clone(),
    };
    if let ChecklistChange::RegisterWorker { run, attempt, .. } = change {
        let launch = attempt
            .launch_id
            .as_deref()
            .filter(|launch| !launch.is_empty());
        let Some(launch) = launch else {
            return ack(AckStatus::Invalid);
        };
        if attempt.launching_run_id.as_deref() != Some(update.source_run_id.as_str())
            || worker_run_id(&update.writer_id, &update.source_run_id, launch) != run.id
        {
            return ack(AckStatus::Invalid);
        }
    }
    let encoded = serde_json::to_value(update)?;
    if has_oversized_array(&encoded) || encoded_bytes(&encoded) > MAX_UPDATE_BYTES {
        let eligible = without_annotations(&saved.state, change).map(|change| ChecklistUpdate {
            change,
            ..update.clone()
        });
        let eligible = eligible.is_some_and(|eligible| {
            eligible.validate().is_ok()
                && reduce(
                    &saved.state,
                    &update.source_run_id,
                    &eligible.change,
                    &context,
                )
                .is_some()
        });
        return ack(if eligible {
            AckStatus::Capacity
        } else {
            AckStatus::Invalid
        });
    }
    if update.validate().is_err() {
        return ack(AckStatus::Invalid);
    }
    let Some(mut next) = reduce(&saved.state, &update.source_run_id, change, &context) else {
        return ack(AckStatus::Invalid);
    };
    if !fits(thread_id, &next, &cursor.writer_id) {
        return ack(AckStatus::Capacity);
    }
    next.cursor = Some(ChecklistCursor {
        writer_id: update.writer_id.clone(),
        sequence: update.sequence,
        last_envelope_digest: Some(digest(update)),
        acknowledged_revision: next.revision,
    });
    let mut header = header;
    persist(thread_id, &mut header, &saved, &next).await?;
    Ok(ChecklistAck {
        status: AckStatus::Applied,
        revision: next.revision,
    })
}

pub async fn close(thread: ThreadId, writer_id: &str, reason: CloseReason) -> laravel::Result<()> {
    if let Some(header) = header_row(thread.0).await?
        && header
            .cursor
            .as_ref()
            .is_some_and(|cursor| cursor.0.writer_id == writer_id)
    {
        close_writer(header, reason, now_millis()).await?;
    }
    Ok(())
}

/// The writer `turn` opened, while it still holds the thread's cursor.
pub async fn open_writer(turn: &Turn) -> laravel::Result<Option<String>> {
    let turn_id = turn.id.to_string();
    Ok(header_row(turn.thread_id).await?.and_then(|header| {
        let opened = header.opened_root?.0;
        let cursor = header.cursor?.0;
        (opened.turn_id == turn_id && cursor.writer_id == opened.writer_id)
            .then_some(opened.writer_id)
    }))
}

pub async fn view(
    thread: ThreadId,
) -> laravel::Result<Option<(Checklist, Vec<ChecklistTask>, Vec<ChecklistAgentRun>)>> {
    let Some(checklist) = header_row(thread.0)
        .await?
        .and_then(|header| header.entity())
    else {
        return Ok(None);
    };
    let saved = load_saved(thread.0).await?;
    let mut tasks: Vec<_> = saved.tasks.iter().collect();
    tasks.sort_by(|left, right| compare_tasks(&left.task.0, &right.task.0));
    Ok(Some((
        checklist,
        tasks.into_iter().map(ChecklistTask::from).collect(),
        saved.runs.iter().map(ChecklistAgentRun::from).collect(),
    )))
}

pub async fn load(thread: ThreadId) -> laravel::Result<ChecklistState> {
    Ok(load_saved(thread.0).await?.state)
}

/// Ends the root run of `turn`. `false` when the writer that opened it is not `expected_writer`.
pub async fn finish_root(
    turn: &Turn,
    status: RootOutcome,
    expected_writer: Option<&str>,
) -> laravel::Result<bool> {
    let thread_id = turn.thread_id;
    let turn_text = turn.id.to_string();
    let Some(mut header) = header_row(thread_id).await? else {
        return Ok(expected_writer.is_none());
    };
    let saved = load_saved(thread_id).await?;
    let attachment = saved
        .state
        .identity
        .attempts
        .iter()
        .find(|attempt| attempt.run_id == turn_text);
    let opened = header
        .opened_root
        .as_ref()
        .map(|opened| &opened.0)
        .filter(|opened| opened.turn_id == turn_text);
    let writer_id = opened
        .map(|opened| opened.writer_id.as_str())
        .or(attachment.map(|attempt| attempt.writer_id.as_str()));
    if writer_id != expected_writer {
        return Ok(false);
    }
    let Some(writer_id) = writer_id else {
        return Ok(true);
    };
    if attachment.is_some_and(|attempt| attempt.writer_id != writer_id)
        || header
            .cursor
            .as_ref()
            .is_some_and(|cursor| cursor.0.writer_id != writer_id)
    {
        return Ok(false);
    }
    let next = close_root_scope(&saved.state, &turn_text, status, now_millis());
    if next != saved.state {
        persist(thread_id, &mut header, &saved, &next).await?;
    }
    Ok(true)
}

pub async fn interrupt_roots(turn: &Turn) -> laravel::Result<()> {
    let thread_id = turn.thread_id;
    let Some(mut header) = header_row(thread_id).await? else {
        return Ok(());
    };
    let saved = load_saved(thread_id).await?;
    let next = close_root_scope(
        &saved.state,
        &turn.id.to_string(),
        RootOutcome::Interrupted,
        now_millis(),
    );
    if next != saved.state {
        persist(thread_id, &mut header, &saved, &next).await?;
    }
    Ok(())
}

fn close_root_scope(
    state: &ChecklistState,
    origin_turn_id: &str,
    status: RootOutcome,
    now: i64,
) -> ChecklistState {
    let affected: HashSet<&str> = state
        .identity
        .attempts
        .iter()
        .filter(|attempt| {
            if status == RootOutcome::Interrupted {
                attempt.origin_turn_id == origin_turn_id
            } else {
                attempt.run_id == origin_turn_id
            }
        })
        .map(|attempt| attempt.run_id.as_str())
        .collect();
    let runs: Vec<String> = state
        .runs
        .iter()
        .filter(|run| affected.contains(run.id.as_str()))
        .map(|run| run.id.clone())
        .collect();
    close_runs(state, &runs, |_| status.execution_state(), now)
}

/// Closes the open writer of `thread` (or the first thread's writer found) as failed.
pub async fn recover_writer(thread: Option<ThreadId>) -> laravel::Result<bool> {
    let header = match thread {
        Some(thread) => header_row(thread.0).await?,
        None => {
            ChecklistRow::query()
                .filter(ChecklistRow::cursor.is_not_null())
                .first()
                .await?
        }
    };
    match header {
        Some(header) if header.cursor.is_some() => {
            close_writer(header, CloseReason::Failed, now_millis()).await?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

async fn close_writer(
    mut header: ChecklistRow,
    reason: CloseReason,
    now: i64,
) -> laravel::Result<()> {
    let thread_id = header.thread_id;
    let saved = load_saved(thread_id).await?;
    let mut next = reconcile_writer(&saved.state, reason, now).await?;
    next.cursor = None;
    persist(thread_id, &mut header, &saved, &next).await
}

/// Closes the open runs the writer started: interrupted for an interrupted origin turn, else as
/// `reason` says.
async fn reconcile_writer(
    state: &ChecklistState,
    reason: CloseReason,
    now: i64,
) -> laravel::Result<ChecklistState> {
    let Some(cursor) = &state.cursor else {
        return Ok(state.clone());
    };
    let origin_by_run: HashMap<&str, &str> = state
        .identity
        .attempts
        .iter()
        .filter(|attempt| attempt.writer_id == cursor.writer_id)
        .map(|attempt| (attempt.run_id.as_str(), attempt.origin_turn_id.as_str()))
        .collect();
    let runs: Vec<String> = state
        .runs
        .iter()
        .filter(|run| origin_by_run.contains_key(run.id.as_str()) && is_open_run(run))
        .map(|run| run.id.clone())
        .collect();
    if reason == CloseReason::Interrupted {
        return Ok(close_runs(
            state,
            &runs,
            |_| ExecutionState::Interrupted,
            now,
        ));
    }
    let mut interrupted = HashSet::new();
    for run in &runs {
        let origin = origin_by_run[run.as_str()];
        if origin_was_interrupted(origin).await? {
            interrupted.insert(origin);
        }
    }
    Ok(close_runs(
        state,
        &runs,
        |run| {
            if origin_by_run
                .get(run.id.as_str())
                .is_some_and(|origin| interrupted.contains(origin))
            {
                ExecutionState::Interrupted
            } else {
                ExecutionState::Failed
            }
        },
        now,
    ))
}

async fn load_saved(thread_id: Ulid) -> laravel::Result<Saved> {
    let header = header_row(thread_id).await?;
    let tasks = ChecklistTaskRow::query()
        .filter(ChecklistTaskRow::thread_id.eq(thread_id))
        .get()
        .await?;
    let runs = ChecklistRunRow::query()
        .filter(ChecklistRunRow::thread_id.eq(thread_id))
        .get()
        .await?;
    let agents = ChecklistAgentRow::query()
        .filter(ChecklistAgentRow::thread_id.eq(thread_id))
        .get()
        .await?;
    let attempts = ChecklistAttemptRow::query()
        .filter(ChecklistAttemptRow::thread_id.eq(thread_id))
        .get()
        .await?;
    let bindings = ChecklistBindingRow::query()
        .filter(ChecklistBindingRow::thread_id.eq(thread_id))
        .get()
        .await?;
    let receipts = ChecklistReceiptRow::query()
        .filter(ChecklistReceiptRow::thread_id.eq(thread_id))
        .get()
        .await?;
    let mut state_tasks: Vec<_> = tasks.iter().map(|row| row.task.0.clone()).collect();
    state_tasks.sort_by(compare_tasks);
    let state = ChecklistState {
        checklist: header
            .as_ref()
            .and_then(|row| row.checklist.as_ref())
            .map(|checklist| checklist.0.clone()),
        cursor: header
            .as_ref()
            .and_then(|row| row.cursor.as_ref())
            .map(|cursor| cursor.0.clone()),
        revision: header
            .as_ref()
            .map_or(0, |row| u64::try_from(row.revision).unwrap_or(0)),
        tasks: state_tasks,
        runs: runs.iter().map(|row| row.run.0.clone()).collect(),
        identity: protocol::checklist::NativeIdentityState {
            agents: agents.iter().map(|row| row.binding.0.clone()).collect(),
            attempts: attempts.iter().map(|row| row.binding.0.clone()).collect(),
            accepted_tools: receipts.iter().map(|row| row.receipt.0.clone()).collect(),
        },
        bindings: bindings.iter().map(|row| row.binding.0.clone()).collect(),
    };
    Ok(Saved {
        state,
        tasks,
        runs,
        agents,
        attempts,
        bindings,
        receipts,
    })
}

/// What an update that is too large would still change once its tasks and bindings are dropped.
fn without_annotations(
    state: &ChecklistState,
    change: &ChecklistChange,
) -> Option<ChecklistChange> {
    match change {
        ChecklistChange::AttachRoot { agent, .. } => agent
            .forwarded_parent_tool_use_ids
            .is_empty()
            .then(|| change.clone()),
        ChecklistChange::RegisterWorker {
            run,
            agent,
            attempt,
        } => {
            let mut agent = agent.clone();
            agent.forwarded_parent_tool_use_ids.clear();
            Some(ChecklistChange::RegisterWorker {
                run: run.clone(),
                agent,
                attempt: attempt.clone(),
            })
        }
        ChecklistChange::AssignWorker {
            run_id,
            task_id,
            initial_tasks,
            bindings,
        } => {
            // a provisional worker can receive a grant without importing a snapshot
            let provisional = state
                .runs
                .iter()
                .find(|run| &run.id == run_id)
                .is_some_and(|run| run.assigned_task_id.is_none())
                && !state
                    .identity
                    .attempts
                    .iter()
                    .find(|attempt| &attempt.run_id == run_id)
                    .is_some_and(|attempt| attempt.key.is_some());
            if (!initial_tasks.is_empty() || !bindings.is_empty()) && provisional {
                return None;
            }
            Some(ChecklistChange::AssignWorker {
                run_id: run_id.clone(),
                task_id: task_id.clone(),
                initial_tasks: Vec::new(),
                bindings: Vec::new(),
            })
        }
        ChecklistChange::Tasks {
            native_operation, ..
        } => Some(ChecklistChange::Tasks {
            tasks: Vec::new(),
            bindings: Vec::new(),
            native_operation: native_operation.clone(),
        }),
        ChecklistChange::BindWorkerAttempt { .. } | ChecklistChange::Execution { .. } => {
            Some(change.clone())
        }
    }
}

fn agent_key(binding: &NativeAgentBinding) -> String {
    json!([
        binding.key.provider,
        binding.key.root_session_id,
        binding.key.native_agent_id
    ])
    .to_string()
}

fn binding_key(binding: &NativeTaskBinding) -> String {
    json!([binding.session_id, binding.native_task_id]).to_string()
}

fn receipt_key(receipt: &NativeToolReceipt) -> String {
    json!([receipt.run_id, receipt.tool_use_id]).to_string()
}

/// Whether the next state stays inside the row, byte and writer limits the thread has.
fn fits(thread_id: Ulid, next: &ChecklistState, writer_id: &str) -> bool {
    let identity = &next.identity;
    let row_count = next.tasks.len()
        + next.runs.len()
        + next.bindings.len()
        + identity.agents.len()
        + identity.attempts.len()
        + identity.accepted_tools.len();
    if row_count > MAX_CHILD_ROWS {
        return false;
    }
    let open_runs: HashSet<&str> = next
        .runs
        .iter()
        .filter(|run| is_open_run(run))
        .map(|run| run.id.as_str())
        .collect();
    let origins: HashSet<&str> = identity
        .attempts
        .iter()
        .filter(|attempt| {
            attempt.writer_id == writer_id && open_runs.contains(attempt.run_id.as_str())
        })
        .map(|attempt| attempt.origin_turn_id.as_str())
        .collect();
    if origins.len() > MAX_OPEN_ORIGINS {
        return false;
    }

    // reserve the largest lifecycle header even when the cursor or open marker is absent
    let number_slot = "0".repeat(30);
    let writer_slot = "\0".repeat(MAX_WRITER_BYTES);
    let thread_text = thread_id.to_string();
    let header_bytes = encoded_bytes(&json!({
        "threadId": thread_text,
        "checklist": next.checklist.as_ref().map(|checklist| json!({
            "id": checklist.id,
            "threadId": thread_text,
            "title": checklist.title,
            "revision": number_slot,
            "createdAt": number_slot,
            "updatedAt": number_slot,
        })),
        "revision": number_slot,
        "cursor": {
            "writerId": writer_slot,
            "sequence": number_slot,
            "lastEnvelopeDigest": "0".repeat(64),
            "acknowledgedRevision": number_slot,
        },
        "openedRoot": {
            "writerId": writer_slot,
            "turnId": "0".repeat(MAX_TURN_SLOT_BYTES - 2),
        },
    })) + ROW_METADATA_BYTES;
    if header_bytes > MAX_ROW_BYTES {
        return false;
    }

    let mut bytes = header_bytes;
    let mut charge_rows = |field: &str, bodies: Vec<Value>| -> bool {
        for body in bodies {
            if has_oversized_array(&body) {
                return false;
            }
            let charge =
                encoded_bytes(&json!({"threadId": thread_text, field: body})) + ROW_METADATA_BYTES;
            bytes += charge;
            if charge > MAX_ROW_BYTES || bytes > MAX_THREAD_BYTES {
                return false;
            }
        }
        true
    };

    let runs = next
        .runs
        .iter()
        .map(|run| {
            let mut body = to_json(run);
            body["executionState"] = json!("interrupted"); // the longest state name
            body
        })
        .collect();
    charge_rows("task", values(&next.tasks))
        && charge_rows("run", runs)
        && charge_rows("binding", values(&identity.agents))
        && charge_rows("binding", values(&identity.attempts))
        && charge_rows("binding", values(&next.bindings))
        && charge_rows("receipt", values(&identity.accepted_tools))
}

fn values<T: serde::Serialize>(items: &[T]) -> Vec<Value> {
    items.iter().map(to_json).collect()
}

fn to_json<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// Stores the changes from `saved` to `next`. Each task, run and header change gets a change row.
async fn persist(
    thread_id: Ulid,
    header: &mut ChecklistRow,
    saved: &Saved,
    next: &ChecklistState,
) -> laravel::Result<()> {
    let revision = i64::try_from(next.revision).unwrap_or(i64::MAX);
    if next.checklist != saved.state.checklist
        || next.cursor != saved.state.cursor
        || next.revision != saved.state.revision
    {
        update!(header {
            checklist: next.checklist.clone().map(Json),
            cursor: next.cursor.clone().map(Json),
            revision,
        })
        .await?;
        if next.checklist != saved.state.checklist
            && let Some(checklist) = header.entity()
        {
            changes::record(Entity::Checklist(checklist)).await?;
        }
    }

    for task in &next.tasks {
        match saved.tasks.iter().find(|row| row.task.0.id == task.id) {
            None => {
                let row = create!(ChecklistTaskRow {
                    thread_id,
                    task: Json(task.clone()),
                })
                .await?;
                changes::record(Entity::ChecklistTask((&row).into())).await?;
            }
            Some(existing) if existing.task.0 != *task => {
                let mut row = existing.clone();
                update!(row {
                    task: Json(task.clone())
                })
                .await?;
                changes::record(Entity::ChecklistTask((&row).into())).await?;
            }
            Some(_) => {}
        }
    }
    for run in &next.runs {
        match saved.runs.iter().find(|row| row.run.0.id == run.id) {
            None => {
                let row = create!(ChecklistRunRow {
                    thread_id,
                    run: Json(run.clone()),
                })
                .await?;
                changes::record(Entity::ChecklistAgentRun((&row).into())).await?;
            }
            Some(existing) if existing.run.0 != *run => {
                let mut row = existing.clone();
                update!(row {
                    run: Json(run.clone())
                })
                .await?;
                changes::record(Entity::ChecklistAgentRun((&row).into())).await?;
            }
            Some(_) => {}
        }
    }
    for agent in &next.identity.agents {
        match saved
            .agents
            .iter()
            .find(|row| agent_key(&row.binding.0) == agent_key(agent))
        {
            None => {
                create!(ChecklistAgentRow {
                    thread_id,
                    binding: Json(agent.clone()),
                })
                .await?;
            }
            Some(existing) if existing.binding.0 != *agent => {
                let mut row = existing.clone();
                update!(row {
                    binding: Json(agent.clone())
                })
                .await?;
            }
            Some(_) => {}
        }
    }
    for attempt in &next.identity.attempts {
        match saved
            .attempts
            .iter()
            .find(|row| row.binding.0.run_id == attempt.run_id)
        {
            None => {
                create!(ChecklistAttemptRow {
                    thread_id,
                    binding: Json(attempt.clone()),
                })
                .await?;
            }
            Some(existing) if existing.binding.0 != *attempt => {
                let mut row = existing.clone();
                update!(row {
                    binding: Json(attempt.clone())
                })
                .await?;
            }
            Some(_) => {}
        }
    }
    for binding in &next.bindings {
        match saved
            .bindings
            .iter()
            .find(|row| binding_key(&row.binding.0) == binding_key(binding))
        {
            None => {
                create!(ChecklistBindingRow {
                    thread_id,
                    binding: Json(binding.clone()),
                })
                .await?;
            }
            Some(existing) if existing.binding.0 != *binding => {
                let mut row = existing.clone();
                update!(row {
                    binding: Json(binding.clone())
                })
                .await?;
            }
            Some(_) => {}
        }
    }
    let kept: HashSet<String> = next
        .identity
        .accepted_tools
        .iter()
        .map(receipt_key)
        .collect();
    for receipt in &next.identity.accepted_tools {
        match saved
            .receipts
            .iter()
            .find(|row| receipt_key(&row.receipt.0) == receipt_key(receipt))
        {
            None => {
                create!(ChecklistReceiptRow {
                    thread_id,
                    receipt: Json(receipt.clone()),
                })
                .await?;
            }
            Some(existing) if existing.receipt.0 != *receipt => {
                let mut row = existing.clone();
                update!(row {
                    receipt: Json(receipt.clone())
                })
                .await?;
            }
            Some(_) => {}
        }
    }
    for row in &saved.receipts {
        if !kept.contains(&receipt_key(&row.receipt.0)) {
            row.clone().delete().await?;
        }
    }
    Ok(())
}

/// Applies one provider update for the claimed `turn`. The daemon numbers the update itself
/// (the provider has no ack channel) and stops a writer whose update it refused.
pub async fn apply(turn: &Turn, update: ChecklistUpdate) -> laravel::Result<ChecklistAck> {
    let thread_id = turn.thread_id;
    db::transaction_with_attempts(WRITE_ATTEMPTS, async move |_tx| {
        let mut update = update.clone();
        let mut header = header_row(thread_id).await?;
        let mut opened = header
            .as_ref()
            .and_then(|row| row.opened_root.as_ref())
            .map(|opened| opened.0.clone())
            .filter(|opened| opened.writer_id == update.writer_id);
        let revision = header
            .as_ref()
            .map_or(0, |row| u64::try_from(row.revision).unwrap_or(0));
        if let Some(status) = opened.as_ref().and_then(|opened| opened.failed) {
            return Ok(ChecklistAck { status, revision });
        }
        let is_execution = matches!(update.change, ChecklistChange::Execution { .. });
        if opened.as_ref().is_some_and(|opened| opened.suppressed) && !is_execution {
            return Ok(ChecklistAck {
                status: AckStatus::Capacity,
                revision,
            });
        }
        if let Some(cursor) = header
            .as_ref()
            .and_then(|row| row.cursor.as_ref())
            .filter(|cursor| cursor.0.writer_id == update.writer_id)
        {
            update.sequence = cursor.0.sequence + 1;
        }
        let ack = write(&update).await?;
        if let (Some(opened), Some(header)) = (opened.as_mut(), header.as_mut()) {
            match ack.status {
                AckStatus::Capacity => opened.suppressed = true,
                AckStatus::Stale | AckStatus::Invalid | AckStatus::Gap => {
                    opened.failed = Some(ack.status);
                }
                AckStatus::Applied | AckStatus::Duplicate => {}
            }
            if opened.suppressed || opened.failed.is_some() {
                let stored = Json(opened.clone());
                update!(header {
                    opened_root: Some(stored)
                })
                .await?;
            }
        }
        if ack.status != AckStatus::Applied {
            tracing::warn!(
                status = ack.status.as_str(),
                thread_id = %update.thread_id,
                writer_id = %update.writer_id,
                "Checklist update refused"
            );
        }
        Ok(ack)
    })
    .await
}

pub fn instructions(provider: protocol::Provider) -> String {
    providers::checklist::instructions::checklist_instructions(provider)
}

/// Deletes up to `budget` of the thread's checklist rows, children first, header last. Writes no
/// change rows. Returns how many it deleted.
pub async fn delete_page(thread_id: Ulid, budget: usize) -> laravel::Result<usize> {
    db::transaction(async move |_tx| {
        let mut left = budget;
        macro_rules! page {
            ($($model:ident),+) => {$(
                if left > 0 {
                    let rows = $model::query()
                        .filter($model::thread_id.eq(thread_id))
                        .limit(left as u64)
                        .get()
                        .await?;
                    let count = rows.len();
                    for row in rows {
                        row.delete().await?;
                    }
                    left -= count;
                }
            )+};
        }
        page!(
            ChecklistReceiptRow,
            ChecklistBindingRow,
            ChecklistAttemptRow,
            ChecklistAgentRow,
            ChecklistRunRow,
            ChecklistTaskRow,
            ChecklistRow
        );
        Ok(budget - left)
    })
    .await
}
