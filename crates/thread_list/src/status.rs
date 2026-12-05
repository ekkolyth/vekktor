use protocol::{Thread, Timestamp, Turn, TurnStatus};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadStatus {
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

/// The first rule that matches wins: a running turn, then how the last turn ended, then
/// unread, then where the thread is filed.
pub fn thread_status(thread: &Thread, turn: Option<&Turn>) -> ThreadStatus {
    if is_working(turn) {
        return if turn.is_some_and(|turn| turn.waiting_on_tasks) {
            ThreadStatus::Waiting
        } else {
            ThreadStatus::Working
        };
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
    use runner_client::test_support::sample;

    fn thread() -> protocol::Thread {
        let change: protocol::Change = sample("change-thread.json");
        let Some(protocol::Entity::Thread(mut thread)) = change.row else {
            panic!("change-thread.json carries a thread")
        };
        thread.archived_at = None;
        thread.snoozed_until = None;
        thread.read_at = None;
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

    #[test]
    fn status_order_matches_ekkoos() {
        use protocol::TurnStatus::*;
        let mut t = thread();
        assert_eq!(
            thread_status(&t, Some(&turn(Running))),
            ThreadStatus::Working
        );
        let mut waiting = turn(Running);
        waiting.waiting_on_tasks = true;
        assert_eq!(thread_status(&t, Some(&waiting)), ThreadStatus::Waiting);
        t.archived_at = Some(at(10));
        assert_eq!(
            thread_status(&t, Some(&turn(Failed))),
            ThreadStatus::Failed,
            "a failed last turn outranks where the thread is filed"
        );
        assert_eq!(
            thread_status(&t, Some(&turn(Interrupted))),
            ThreadStatus::Interrupted
        );
        assert_eq!(
            thread_status(&t, Some(&turn(Completed))),
            ThreadStatus::Archived
        );
        t.archived_at = None;
        t.snoozed_until = Some(at(99));
        assert_eq!(
            thread_status(&t, Some(&turn(Completed))),
            ThreadStatus::Snoozed
        );
        t.snoozed_until = None;
        t.last_message_at = at(20);
        assert_eq!(
            thread_status(&t, Some(&turn(Completed))),
            ThreadStatus::Idle,
            "read_at unset never counts as unread"
        );
        t.read_at = Some(at(10));
        assert_eq!(
            thread_status(&t, Some(&turn(Completed))),
            ThreadStatus::Unread
        );
        t.read_at = Some(at(20));
        assert_eq!(
            thread_status(&t, Some(&turn(Completed))),
            ThreadStatus::Idle
        );
    }

    #[test]
    fn labels_and_elapsed_are_ekkoos_text() {
        assert_eq!(ThreadStatus::Interrupted.label(), "Interrupted");
        assert_eq!(elapsed(at(0), at(59)), "0m");
        assert_eq!(elapsed(at(0), at(61 * 60)), "1hr 1m");
        assert_eq!(elapsed(at(0), at(125 * 60)), "2hr 5m");
    }
}
