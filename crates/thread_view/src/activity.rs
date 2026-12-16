//! Rules for how a reply's tool steps are labelled and summarised.

use jiff::{SignedDuration, Timestamp};
use protocol::{Message, ToolEvent, ToolStatus, TurnStatus};

use crate::file_link::{directory_of, find_file_link};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StepKind {
    Command,
    File,
    Search,
    Tool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StepLabel {
    pub kind: StepKind,
    pub text: String,
    pub path: Option<String>,
    pub directory: Option<String>,
    pub line: Option<u32>,
}

const COMMAND_TOOLS: &[&str] = &["Bash", "commandExecution"];
const SEARCH_TOOLS: &[&str] = &["Grep", "Glob", "WebFetch", "WebSearch", "webSearch"];
const FILE_TOOLS: &[&str] = &[
    "Read",
    "Edit",
    "Write",
    "MultiEdit",
    "NotebookEdit",
    "fileChange",
];

fn tool_label(name: &str) -> StepLabel {
    StepLabel {
        kind: StepKind::Tool,
        text: name.to_string(),
        path: None,
        directory: None,
        line: None,
    }
}

/// What a step reads as in the transcript, from its tool name and the preview the runner
/// recorded for it.
pub(crate) fn step_label(name: &str, preview: Option<&str>) -> StepLabel {
    let first_line = preview
        .and_then(|preview| preview.lines().map(str::trim).find(|line| !line.is_empty()))
        .unwrap_or("");
    if first_line.is_empty() {
        return tool_label(name);
    }
    if COMMAND_TOOLS.contains(&name) {
        return StepLabel {
            kind: StepKind::Command,
            text: first_line.to_string(),
            ..tool_label(name)
        };
    }
    if SEARCH_TOOLS.contains(&name) {
        return StepLabel {
            kind: StepKind::Search,
            text: first_line.to_string(),
            ..tool_label(name)
        };
    }
    if FILE_TOOLS.contains(&name)
        && let Some(link) = find_file_link(first_line)
    {
        let file_name = link
            .path
            .rsplit('/')
            .next()
            .unwrap_or(&link.path)
            .to_string();
        let directory = directory_of(&link.path);
        return StepLabel {
            kind: StepKind::File,
            text: file_name,
            directory: (!directory.is_empty()).then(|| directory.to_string()),
            path: Some(link.path),
            line: link.line,
        };
    }
    tool_label(name)
}

/// The step an activity line shows while a reply runs: the last one still running, else the
/// last one.
pub(crate) fn latest_activity_event<'a>(events: &[&'a ToolEvent]) -> Option<&'a ToolEvent> {
    events
        .iter()
        .rev()
        .find(|event| event.status == ToolStatus::Running)
        .or(events.last())
        .copied()
}

/// `45s`, `2m 14s`, `1h 3m`; fractions of a second are dropped.
pub(crate) fn format_duration(duration: SignedDuration) -> String {
    let seconds = duration.as_secs().max(0);
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {}s", seconds / 60, seconds % 60),
        _ => format!("{}h {}m", seconds / 3600, seconds % 3600 / 60),
    }
}

/// From the earliest step start to the latest step completion (a step without one ends at its
/// start), or to `running_until` while that is set.
fn span(events: &[&ToolEvent], running_until: Option<Timestamp>) -> (SignedDuration, usize) {
    let Some(first_start) = events.iter().map(|event| event.started_at).min() else {
        return (SignedDuration::ZERO, 0);
    };
    let last_end = running_until.unwrap_or_else(|| {
        events
            .iter()
            .map(|event| event.completed_at.unwrap_or(event.started_at))
            .max()
            .unwrap_or(first_start)
    });
    (last_end.duration_since(first_start), events.len())
}

/// The time a live reply's steps have taken so far and their count. Only the tests measure a
/// live reply; the transcript shows no timer for one.
#[cfg(test)]
pub(crate) fn activity_summary(events: &[&ToolEvent], now: Timestamp) -> (SignedDuration, usize) {
    let running = events
        .iter()
        .any(|event| event.status == ToolStatus::Running);
    span(events, running.then_some(now))
}

/// The same measure for a reply that has ended, where a step still marked running will never
/// complete.
pub(crate) fn finished_summary(events: &[&ToolEvent]) -> (SignedDuration, usize) {
    span(events, None)
}

pub(crate) fn finished_activity_line(
    worked: Option<SignedDuration>,
    steps: usize,
    failed: Option<&'static str>,
) -> String {
    let noun = if steps == 1 { "step" } else { "steps" };
    let count = format!("{steps} {noun}");
    match (failed, worked) {
        (Some(label), _) => format!("{label} · {count}"),
        (None, Some(worked)) => format!("Worked for {} · {count}", format_duration(worked)),
        (None, None) => count,
    }
}

pub(crate) fn failed_turn_label(status: TurnStatus) -> Option<&'static str> {
    match status {
        TurnStatus::Interrupted => Some("Interrupted"),
        TurnStatus::Failed => Some("Failed"),
        TurnStatus::Pending | TurnStatus::Running | TurnStatus::Completed => None,
    }
}

pub(crate) fn is_waiting_on_first_token(message: &Message, step_count: usize) -> bool {
    message.streaming && message.content.is_empty() && message.thinking.is_none() && step_count == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use runner_client::test_support::sample;

    fn at(seconds: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + seconds).unwrap()
    }

    fn event(started: i64, completed: Option<i64>) -> ToolEvent {
        let change: protocol::Change = sample("change-tool-event.json");
        let Some(protocol::Entity::ToolEvent(mut event)) = change.row else {
            panic!("not a tool event");
        };
        event.started_at = at(started);
        event.completed_at = completed.map(at);
        event.status = if completed.is_some() {
            ToolStatus::Complete
        } else {
            ToolStatus::Running
        };
        event
    }

    fn message(streaming: bool, content: &str, thinking: Option<&str>) -> Message {
        let page: protocol::MessagePage = sample("message-page.json");
        let mut message = page.messages[0].clone();
        message.streaming = streaming;
        message.content = content.into();
        message.thinking = thinking.map(Into::into);
        message
    }

    fn seconds(count: i64) -> SignedDuration {
        SignedDuration::from_secs(count)
    }

    #[test]
    fn command_tools_take_the_first_non_blank_line() {
        for (name, preview, expected) in [
            ("Bash", "bun run test\nmore", Some("bun run test")),
            ("Bash", "  \n", None),
            ("Bash", "\n  bun run test\n", Some("bun run test")),
            ("commandExecution", "ls", Some("ls")),
        ] {
            let label = step_label(name, Some(preview));
            match expected {
                Some(text) => {
                    assert_eq!((label.kind, label.text.as_str()), (StepKind::Command, text))
                }
                None => assert_eq!((label.kind, label.text.as_str()), (StepKind::Tool, name)),
            }
        }
    }

    #[test]
    fn file_tools_split_the_name_from_the_directory() {
        let label = step_label("Read", Some("/repo/src/a.ts"));
        assert_eq!(
            (label.kind, label.text.as_str(), label.path.as_deref()),
            (StepKind::File, "a.ts", Some("/repo/src/a.ts"))
        );
        assert_eq!(label.directory.as_deref(), Some("/repo/src"));

        let label = step_label("Read", Some("src/a.ts:42"));
        assert_eq!(label.text, "a.ts");
        assert_eq!(label.path.as_deref(), Some("src/a.ts"));
        assert_eq!(label.directory.as_deref(), Some("src"));
        assert_eq!(label.line, Some(42));

        let label = step_label("Edit", Some("package.json"));
        assert_eq!(
            (label.kind, label.text.as_str()),
            (StepKind::File, "package.json")
        );
        assert_eq!(label.directory, None);

        let label = step_label("fileChange", Some("src/a.ts\nsrc/b.ts"));
        assert_eq!(
            (label.text.as_str(), label.path.as_deref()),
            ("a.ts", Some("src/a.ts"))
        );
    }

    #[test]
    fn search_tools_show_their_preview() {
        let label = step_label("Glob", Some("**/*.ts"));
        assert_eq!(
            (label.kind, label.text.as_str()),
            (StepKind::Search, "**/*.ts")
        );
        assert_eq!(
            step_label("webSearch", Some("vitest docs")).kind,
            StepKind::Search
        );
    }

    #[test]
    fn other_steps_show_the_tool_name() {
        for (name, preview) in [
            ("TaskUpdate", None),
            ("Bash", None),
            ("Read", Some("two words")),
        ] {
            let label = step_label(name, preview);
            assert_eq!((label.kind, label.text.as_str()), (StepKind::Tool, name));
        }
    }

    #[test]
    fn durations_read_as_seconds_minutes_or_hours() {
        for (duration, expected) in [
            (SignedDuration::ZERO, "0s"),
            (seconds(45), "45s"),
            (SignedDuration::from_millis(59_999), "59s"),
            (seconds(60), "1m 0s"),
            (seconds(134), "2m 14s"),
            (seconds(3780), "1h 3m"),
        ] {
            assert_eq!(format_duration(duration), expected);
        }
    }

    #[test]
    fn the_live_line_follows_the_last_running_step() {
        let (a, b, c) = (event(0, None), event(1, None), event(2, Some(3)));
        assert_eq!(latest_activity_event(&[&a, &b, &c]), Some(&b));
        let (a, b) = (event(0, Some(1)), event(2, Some(3)));
        assert_eq!(latest_activity_event(&[&a, &b]), Some(&b));
        assert_eq!(latest_activity_event(&[]), None);
    }

    #[test]
    fn the_summary_runs_from_the_first_start_to_the_last_completion() {
        let (a, b) = (event(1, Some(5)), event(2, Some(9)));
        assert_eq!(activity_summary(&[&a, &b], at(100)), (seconds(8), 2));
        let (a, b) = (event(1, Some(5)), event(2, None));
        assert_eq!(activity_summary(&[&a, &b], at(12)), (seconds(11), 2));
        assert_eq!(activity_summary(&[], at(12)), (SignedDuration::ZERO, 0));
    }

    #[test]
    fn a_finished_summary_ignores_steps_still_marked_running() {
        let (a, b) = (event(1, Some(5)), event(2, None));
        assert_eq!(finished_summary(&[&a, &b]), (seconds(4), 2));
    }

    #[test]
    fn the_finished_line_counts_steps() {
        assert_eq!(
            finished_activity_line(Some(seconds(4)), 2, None),
            "Worked for 4s · 2 steps"
        );
        assert_eq!(
            finished_activity_line(Some(SignedDuration::ZERO), 1, None),
            "Worked for 0s · 1 step"
        );
        assert_eq!(
            finished_activity_line(Some(seconds(4)), 2, Some("Failed")),
            "Failed · 2 steps"
        );
    }

    #[test]
    fn only_interrupted_and_failed_turns_label_the_reply() {
        assert_eq!(
            failed_turn_label(TurnStatus::Interrupted),
            Some("Interrupted")
        );
        assert_eq!(failed_turn_label(TurnStatus::Failed), Some("Failed"));
        for status in [
            TurnStatus::Completed,
            TurnStatus::Running,
            TurnStatus::Pending,
        ] {
            assert_eq!(failed_turn_label(status), None);
        }
    }

    #[test]
    fn waiting_on_the_first_token_needs_an_empty_streaming_reply() {
        assert!(is_waiting_on_first_token(&message(true, "", None), 0));
        assert!(!is_waiting_on_first_token(&message(false, "", None), 0));
        assert!(!is_waiting_on_first_token(&message(true, "hi", None), 0));
        assert!(!is_waiting_on_first_token(&message(true, "", Some("")), 0));
        assert!(!is_waiting_on_first_token(&message(true, "", None), 1));
    }
}
