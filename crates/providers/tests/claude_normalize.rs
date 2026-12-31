use claude_agent_sdk::message::{Frame, parse_line};
use providers::{ProviderEvent, claude::normalize::ClaudeNormalizer};
#[path = "support/describe.rs"]
mod describe;
use describe::describe;

const DIR: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../claude_agent_sdk/testdata/contracts"
);
const NOW: jiff::Timestamp = jiff::Timestamp::UNIX_EPOCH;

fn replay(name: &str) -> Vec<String> {
    replay_text(&std::fs::read_to_string(format!("{DIR}/{name}.jsonl")).unwrap())
}

fn replay_text(text: &str) -> Vec<String> {
    let mut normalizer = ClaudeNormalizer::new();
    text.lines()
        .filter_map(|l| match parse_line(l).unwrap() {
            Some(Frame::Message(m)) => Some(m),
            _ => None,
        })
        .flat_map(|m| normalizer.apply(&m, NOW))
        .map(|e| describe(&e))
        .collect()
}

#[test]
fn turn() {
    assert_eq!(
        replay("turn"),
        [
            "session e20e9458-17b4-412c-856d-19f5225b2a67",
            "tool_started toolu_01WaryAiJnPfiJhMsu7SCgJM Bash ls -la task=None",
            "tool_completed toolu_01WaryAiJnPfiJhMsu7SCgJM 200B",
            "tool_started toolu_01LgTkiXoihRe3dyQxKxwguU Write /home/agent/tmp/spike/repo/hello.txt task=None",
            "tool_completed toolu_01LgTkiXoihRe3dyQxKxwguU 134B",
            r#"result toolu_01LgTkiXoihRe3dyQxKxwguU exit=None diff=Some("+hi")"#,
            "text 178B The directory held two entries before I added anything:",
            "usage input=Some(95374) output=Some(262) context=Some(49247)",
            "completed",
        ]
    );
}

#[test]
fn interrupt() {
    assert_eq!(
        replay("interrupt"),
        [
            "session 7593bf5d-4b2e-4558-97f6-06459a5959f6",
            "tool_started toolu_01DspNRdRT23ftuqTVDzNx1h Bash git ls-files; echo ---; find . -path ./.git -prune -o -type f -print task=None",
            "tool_completed toolu_01DspNRdRT23ftuqTVDzNx1h 611B",
            "usage input=Some(46134) output=Some(93) context=Some(46150)",
            "interrupted",
        ]
    );
}

#[test]
fn an_interrupt_outside_a_tool_call_ends_interrupted() {
    // the CLI writes the note without "for tool use" when Stop lands while the model is writing
    let text = std::fs::read_to_string(format!("{DIR}/interrupt.jsonl"))
        .unwrap()
        .replace(
            "[Request interrupted by user for tool use]",
            "[Request interrupted by user]",
        );
    assert_eq!(
        replay_text(&text).last().map(String::as_str),
        Some("interrupted")
    );
}

#[test]
fn error() {
    let line = "There's an issue with the selected model (not-a-model). It may not exist or you may not have access to it. Run --model to pick a different model.";
    assert_eq!(
        replay("error"),
        [
            "session 9cef6b77-912b-46ae-8ef1-66e9c14f721a".to_string(),
            format!("text 145B {line}"),
            "usage input=Some(0) output=Some(0) context=Some(0)".to_string(),
            format!("failed 145B {line}"),
        ]
    );
}

#[test]
fn usage_limit() {
    let line = "You've hit your 5-hour limit · resets 7:20pm (America/New_York)";
    assert_eq!(
        replay("usage-limit"),
        [
            "session 9cef6b77-912b-46ae-8ef1-66e9c14f721a".to_string(),
            format!("text 64B {line}"),
            "usage input=Some(0) output=Some(0) context=Some(0)".to_string(),
            "usage_limit 2026-12-02T00:20:00Z".to_string(), // resetsAt 1796170800 s (usage-limit.jsonl:2)
            format!("failed 64B {line}"),
        ]
    );
}

#[test]
fn subagents() {
    assert_eq!(
        replay("subagents"),
        [
            r#"task task Running bg=true tool=Some("spawn") last=None uses=None tokens=None summary=None"#,
            r#"task task Running bg=true tool=Some("spawn") last=Some("Read") uses=Some(1) tokens=Some(42) summary=None"#,
            r#"task task Completed bg=true tool=Some("spawn") last=Some("Read") uses=Some(1) tokens=Some(42) summary=Some("Inspected source")"#,
        ]
    );
}

#[test]
fn checklist_sample_normalizes_without_failure() {
    // the sample concatenates several CLI turns; a normalizer ignores frames after its turn ends, so start a new one per turn
    let text = std::fs::read_to_string(format!("{DIR}/checklist.jsonl")).unwrap();
    let mut normalizer = ClaudeNormalizer::new();
    let mut events = Vec::new();
    for message in text.lines().filter_map(|l| match parse_line(l).unwrap() {
        Some(Frame::Message(m)) => Some(m),
        _ => None,
    }) {
        let produced = normalizer.apply(&message, NOW);
        let ended = produced.iter().any(|e| {
            matches!(
                e,
                ProviderEvent::Completed | ProviderEvent::Interrupted | ProviderEvent::Failed(_)
            )
        });
        events.extend(produced.iter().map(describe));
        if ended {
            normalizer = ClaudeNormalizer::new();
        }
    }
    assert!(events.first().unwrap().starts_with("session "));
    assert!(
        events
            .iter()
            .any(|e| e.starts_with("tool_started") && e.contains(" TaskCreate "))
    );
    assert!(
        events
            .iter()
            .any(|e| e.starts_with("task ae56ded58451f0609 Running"))
    ); // checklist.jsonl:23 task_started
    assert!(
        events
            .iter()
            .any(|e| e.contains("task=Some(\"ae56ded58451f0609\")"))
    ); // child tool steps nest under the task
    assert!(!events.iter().any(|e| e.starts_with("failed")));
}

#[test]
fn terminate_marks_running_tasks() {
    let mut n = ClaudeNormalizer::new();
    let text = std::fs::read_to_string(format!("{DIR}/subagents.jsonl")).unwrap();
    for m in text
        .lines()
        .take(4)
        .filter_map(|l| match parse_line(l).unwrap() {
            Some(Frame::Message(m)) => Some(m),
            _ => None,
        })
    {
        n.apply(&m, NOW);
    }
    let events: Vec<_> = n
        .terminate(&ProviderEvent::Completed, NOW)
        .iter()
        .map(describe)
        .collect();
    assert_eq!(
        events,
        [
            r#"task task Stopped bg=true tool=Some("spawn") last=Some("Read") uses=Some(1) tokens=Some(42) summary=Some("Tracking ended with the parent turn. The subagent’s final status is unknown.")"#
        ]
    );
}
