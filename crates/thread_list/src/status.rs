use protocol::{Thread, ThreadId, Timestamp, Turn, TurnStatus};
use runner_client::RunnerStore;

/// What a thread is waiting on the user for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingInput {
    Approval,
    Question,
    Secret,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadStatus {
    PlanReady,
    Approval,
    Question,
    Secret,
    Working,
    Waiting,
    Failed,
    Interrupted,
    Unread,
    Archived,
    Snoozed,
    Idle,
}

impl ThreadStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::PlanReady => "Plan ready",
            Self::Approval => "Approval",
            Self::Question => "Question",
            Self::Secret => "Secret",
            Self::Working => "Working",
            Self::Waiting => "Waiting",
            Self::Failed => "Failed",
            Self::Interrupted => "Interrupted",
            Self::Unread => "Unread",
            Self::Archived => "Archived",
            Self::Snoozed => "Snoozed",
            Self::Idle => "Idle",
        }
    }
}

pub fn is_working(turn: Option<&Turn>) -> bool {
    matches!(
        turn.map(|turn| turn.status),
        Some(TurnStatus::Pending | TurnStatus::Running)
    )
}

/// An open question comes before a pending secret.
pub fn pending_input(store: &RunnerStore, thread_id: ThreadId) -> Option<PendingInput> {
    if store.open_approval(thread_id).is_some() {
        Some(PendingInput::Approval)
    } else if store.open_question(thread_id).is_some() {
        Some(PendingInput::Question)
    } else if !store.pending_secrets(thread_id).is_empty() {
        Some(PendingInput::Secret)
    } else {
        None
    }
}

/// The first rule that matches wins: input the user owes, a running turn, how the last turn
/// ended, unread, then where the thread is filed. An unanswered question outranks the turn it
/// holds open.
pub fn thread_status(
    thread: &Thread,
    turn: Option<&Turn>,
    pending: Option<PendingInput>,
) -> ThreadStatus {
    match pending {
        Some(PendingInput::Approval) => return ThreadStatus::Approval,
        Some(PendingInput::Question) => return ThreadStatus::Question,
        Some(PendingInput::Secret) => return ThreadStatus::Secret,
        None => {}
    }
    if is_working(turn) {
        return if turn.is_some_and(|turn| turn.waiting_on_tasks) {
            ThreadStatus::Waiting
        } else {
            ThreadStatus::Working
        };
    }
    if thread.active_plan.is_some() {
        return ThreadStatus::PlanReady;
    }
    match turn.map(|turn| turn.status) {
        Some(TurnStatus::Failed) => return ThreadStatus::Failed,
        Some(TurnStatus::Interrupted) => return ThreadStatus::Interrupted,
        _ => {}
    }
    let completed = turn.is_some_and(|turn| turn.status == TurnStatus::Completed);
    // A thread never opened has no `read_at`, and that doesn't make it unread.
    if thread.archived_at.is_none()
        && thread.snoozed_until.is_none()
        && completed
        && thread
            .read_at
            .is_some_and(|read| thread.last_message_at > read)
    {
        return ThreadStatus::Unread;
    }
    if thread.archived_at.is_some() {
        return ThreadStatus::Archived;
    }
    if thread.snoozed_until.is_some() {
        return ThreadStatus::Snoozed;
    }
    ThreadStatus::Idle
}

/// How long a turn has run: `{h}hr {m}m`, or `{m}m` under an hour.
pub fn elapsed(started: Timestamp, now: Timestamp) -> String {
    let minutes = (now.as_second() - started.as_second()).max(0) / 60;
    let hours = minutes / 60;
    if hours > 0 {
        format!("{hours}hr {}m", minutes % 60)
    } else {
        format!("{minutes}m")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::TurnStatus::*;
    use runner_client::test_support::sample;

    fn thread() -> protocol::Thread {
        let change: protocol::Change = sample("change-thread.json");
        let Some(protocol::Entity::Thread(mut thread)) = change.row else {
            panic!("change-thread.json carries a thread")
        };
        thread.archived_at = None;
        thread.snoozed_until = None;
        thread.read_at = None;
        thread.last_message_at = at(0);
        thread
    }

    fn turn(status: protocol::TurnStatus) -> protocol::Turn {
        let change: protocol::Change = sample("change-turn.json");
        let Some(protocol::Entity::Turn(mut turn)) = change.row else {
            panic!("change-turn.json carries a turn")
        };
        turn.status = status;
        turn.waiting_on_tasks = false;
        turn
    }

    fn at(seconds: i64) -> protocol::Timestamp {
        jiff::Timestamp::from_second(seconds).unwrap()
    }

    fn status(thread: &protocol::Thread, turn: &protocol::Turn) -> ThreadStatus {
        thread_status(thread, Some(turn), None)
    }

    #[test]
    fn a_plain_thread_is_idle() {
        assert_eq!(status(&thread(), &turn(Completed)), ThreadStatus::Idle);
        assert_eq!(thread_status(&thread(), None, None), ThreadStatus::Idle);
    }

    #[test]
    fn filing_decides_a_thread_with_no_live_turn() {
        let mut snoozed = thread();
        snoozed.snoozed_until = Some(at(5));
        assert_eq!(status(&snoozed, &turn(Completed)), ThreadStatus::Snoozed);
        let mut archived = thread();
        archived.archived_at = Some(at(5));
        assert_eq!(status(&archived, &turn(Completed)), ThreadStatus::Archived);
    }

    #[test]
    fn a_running_turn_outranks_filing() {
        let mut t = thread();
        t.snoozed_until = Some(at(5));
        assert_eq!(status(&t, &turn(Running)), ThreadStatus::Working);
        t.archived_at = Some(at(3));
        assert_eq!(status(&t, &turn(Running)), ThreadStatus::Working);
    }

    #[test]
    fn a_failed_or_interrupted_turn_outranks_filing() {
        let mut snoozed = thread();
        snoozed.snoozed_until = Some(at(5));
        assert_eq!(status(&snoozed, &turn(Failed)), ThreadStatus::Failed);
        let mut archived = thread();
        archived.archived_at = Some(at(5));
        assert_eq!(
            status(&archived, &turn(Interrupted)),
            ThreadStatus::Interrupted
        );
    }

    #[test]
    fn unread_needs_a_read_time_before_the_last_message() {
        let mut t = thread();
        t.read_at = Some(at(1));
        t.last_message_at = at(2);
        assert_eq!(status(&t, &turn(Completed)), ThreadStatus::Unread);
        t.read_at = Some(at(2));
        assert_eq!(status(&t, &turn(Completed)), ThreadStatus::Idle);
        t.read_at = Some(at(3));
        assert_eq!(status(&t, &turn(Completed)), ThreadStatus::Idle);
        t.read_at = None;
        assert_eq!(
            status(&t, &turn(Completed)),
            ThreadStatus::Idle,
            "a thread never opened isn't unread"
        );
    }

    #[test]
    fn a_failed_or_interrupted_turn_outranks_unread() {
        let mut t = thread();
        t.read_at = Some(at(1));
        t.last_message_at = at(2);
        assert_eq!(status(&t, &turn(Failed)), ThreadStatus::Failed);
        assert_eq!(status(&t, &turn(Interrupted)), ThreadStatus::Interrupted);
    }

    #[test]
    fn filing_outranks_unread() {
        let mut t = thread();
        t.read_at = Some(at(1));
        t.last_message_at = at(2);
        t.archived_at = Some(at(3));
        assert_eq!(status(&t, &turn(Completed)), ThreadStatus::Archived);
        t.archived_at = None;
        t.snoozed_until = Some(at(3));
        assert_eq!(status(&t, &turn(Completed)), ThreadStatus::Snoozed);
    }

    #[test]
    fn waiting_on_tasks_is_waiting_only_while_running() {
        let mut running = turn(Running);
        running.waiting_on_tasks = true;
        assert_eq!(status(&thread(), &running), ThreadStatus::Waiting);
        let mut interrupted = turn(Interrupted);
        interrupted.waiting_on_tasks = true;
        assert_eq!(status(&thread(), &interrupted), ThreadStatus::Interrupted);
    }

    #[test]
    fn pending_input_outranks_the_turn_it_holds_open() {
        let mut waiting = turn(Running);
        waiting.waiting_on_tasks = true;
        let t = thread();
        let with = |pending| thread_status(&t, Some(&waiting), pending);
        assert_eq!(with(Some(PendingInput::Question)), ThreadStatus::Question);
        assert_eq!(with(Some(PendingInput::Secret)), ThreadStatus::Secret);
        assert_eq!(with(None), ThreadStatus::Waiting);
    }

    #[test]
    fn labels_and_elapsed_are_ekkoos_text() {
        assert_eq!(ThreadStatus::Question.label(), "Question");
        assert_eq!(ThreadStatus::Secret.label(), "Secret");
        assert_eq!(ThreadStatus::Interrupted.label(), "Interrupted");
        assert_eq!(elapsed(at(0), at(59)), "0m");
        assert_eq!(elapsed(at(0), at(61 * 60)), "1hr 1m");
        assert_eq!(elapsed(at(0), at(125 * 60)), "2hr 5m");
    }
}
