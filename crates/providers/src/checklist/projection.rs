use protocol::checklist::{ChecklistChange, ChecklistState, ChecklistUpdate, Version1};

use super::ChecklistTurn;
use super::state::{ReduceContext, reduce};

/// A provider's local copy of the checklist: native frames are applied to it first, and each
/// accepted change is queued as an envelope for the daemon, which numbers and stores it.
pub struct Projection {
    provider: protocol::Provider,
    state: ChecklistState,
    writer_id: String,
    thread_id: String,
    thread_title: String,
    claimed_root: Option<String>,
    finished_root: Option<String>,
    interrupted: bool,
    updates: Vec<ChecklistUpdate>,
}

impl Projection {
    pub fn new(turn: &ChecklistTurn, provider: protocol::Provider) -> Self {
        Self {
            provider,
            state: turn.state.clone(),
            writer_id: turn.writer_id.clone(),
            thread_id: turn.thread_id.clone(),
            thread_title: turn.thread_title.clone(),
            claimed_root: None,
            finished_root: None,
            interrupted: false,
            updates: Vec::new(),
        }
    }

    pub fn provider(&self) -> protocol::Provider {
        self.provider
    }

    pub fn state(&self) -> &ChecklistState {
        &self.state
    }

    pub fn writer_id(&self) -> &str {
        &self.writer_id
    }

    pub fn thread_id(&self) -> &str {
        &self.thread_id
    }

    /// The run only this root may attach as.
    pub fn claim_root(&mut self, turn_id: &str) {
        self.claimed_root = Some(turn_id.to_owned());
    }

    /// Stops the root run from publishing again once its turn is over.
    pub fn finish_root(&mut self, turn_id: &str) {
        self.finished_root = Some(turn_id.to_owned());
    }

    /// After an interrupt only run-state changes publish.
    pub fn interrupt(&mut self) {
        self.interrupted = true;
    }

    fn context(&self) -> ReduceContext {
        ReduceContext {
            claimed_root_run_id: self.claimed_root.clone(),
            now: jiff::Timestamp::now().as_millisecond(),
            thread_id: self.thread_id.clone(),
            thread_title: self.thread_title.clone(),
        }
    }

    /// Whether the change would apply to the local state, without publishing it.
    pub fn accepts(&self, source_run_id: &str, change: &ChecklistChange) -> bool {
        reduce(&self.state, source_run_id, change, &self.context()).is_some()
    }

    pub fn publish(&mut self, source_run_id: &str, change: ChecklistChange) -> bool {
        let blocked = (self.interrupted && !matches!(change, ChecklistChange::Execution { .. }))
            || self.finished_root.as_deref() == Some(source_run_id);
        let Some(cursor) = self.state.cursor.as_ref().filter(|_| !blocked) else {
            return false;
        };
        let update = ChecklistUpdate {
            version: Version1,
            thread_id: self.thread_id.clone(),
            writer_id: self.writer_id.clone(),
            sequence: cursor.sequence + 1,
            source_run_id: source_run_id.to_owned(),
            change,
        };
        let next = update
            .validate()
            .ok()
            .and_then(|()| reduce(&self.state, source_run_id, &update.change, &self.context()));
        let Some(mut next) = next else {
            tracing::warn!("ignored invalid Checklist annotation");
            return false;
        };
        if let Some(next_cursor) = next.cursor.as_mut() {
            next_cursor.sequence = update.sequence;
        }
        self.state = next;
        self.updates.push(update);
        true
    }

    pub fn take_updates(&mut self) -> Vec<ChecklistUpdate> {
        std::mem::take(&mut self.updates)
    }
}
