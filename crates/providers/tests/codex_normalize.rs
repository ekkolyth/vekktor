use codex_app_server::generated::servernotification::ServerNotification;
use providers::{
    ProviderEvent,
    codex::{normalize::CodexNormalizer, tasks::CodexTasks},
};
#[path = "support/describe.rs"]
mod describe;
use describe::{collapse_text, describe};

const DIR: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../codex_app_server/testdata/contracts"
);
const NOW: jiff::Timestamp = jiff::Timestamp::UNIX_EPOCH;

fn notifications(name: &str) -> Vec<ServerNotification> {
    std::fs::read_to_string(format!("{DIR}/{name}"))
        .unwrap()
        .lines()
        .filter(|line| line.contains("\"method\"") && !line.contains("\"explanation\":123"))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn root(name: &str) -> Vec<String> {
    let mut normalizer = CodexNormalizer::root();
    collapse_text(
        notifications(name)
            .iter()
            .flat_map(|frame| normalizer.apply(frame, false, NOW))
            .collect(),
    )
    .iter()
    .map(describe)
    .collect()
}

#[test]
fn turn() {
    assert_eq!(
        root("turn.jsonl"),
        [
            "session 01a2297f-c42b-70d3-8d30-3c2036f75ecb",
            "text 59B I’ll list the current directory, then create `hello.txt`.",
            r#"tool_started exec-b5a87a75-279d-4ec4-a051-57bfb2244dd1 commandExecution /bin/bash -lc "ls -A1 task=None"#,
            "tool_completed exec-b5a87a75-279d-4ec4-a051-57bfb2244dd1 18B",
            r#"result exec-b5a87a75-279d-4ec4-a051-57bfb2244dd1 exit=Some(0) diff=None"#,
            "text 124B The directory contained `.git/` and `README.md`.",
            "completed",
        ]
    );
}

#[test]
fn resume() {
    assert_eq!(
        root("resume.jsonl"),
        [
            "session 01a2297f-c42b-70d3-8d30-3c2036f75ecb",
            "text 65B I’ll list the directory, then ensure `hello.txt` contains `hi`.",
            r#"tool_started exec-9c9794f5-9438-4ff0-b75b-d3f83cf955b9 commandExecution /bin/bash -lc "ls -A1 && printf 'hi\\n' > hello.txt && cat hello.txt" task=None"#,
            "tool_completed exec-9c9794f5-9438-4ff0-b75b-d3f83cf955b9 28B",
            r#"result exec-9c9794f5-9438-4ff0-b75b-d3f83cf955b9 exit=Some(0) diff=None"#,
            "text 167B The directory contained `.git/`, `README.md`, and `hello.txt`.",
            "completed",
        ]
    );
}

#[test]
fn interrupt() {
    assert_eq!(
        root("interrupt.jsonl"),
        [
            "session 01a2297f-e098-7830-a318-45151fe96024",
            "interrupted"
        ]
    );
}

#[test]
fn subagents_become_tasks() {
    let mut tasks = CodexTasks::new();
    let mut events = Vec::new();
    for frame in notifications("subagents.jsonl") {
        let from_root = codex_app_server::view::thread_id(&frame) == Some("root");
        events.extend(if from_root {
            tasks.collaboration("root", &frame, false, NOW)
        } else {
            tasks.apply("root", &frame, false, false, NOW)
        });
    }
    assert_eq!(
        events.iter().map(describe).collect::<Vec<_>>(),
        [
            r#"task child Running bg=true tool=Some("spawn") last=None uses=None tokens=None summary=None"#,
            r#"task child Running bg=true tool=Some("spawn") last=None uses=None tokens=None summary=Some("Inspected source")"#,
            r#"task child Completed bg=true tool=Some("spawn") last=None uses=None tokens=None summary=Some("Inspected source")"#,
        ]
    );
    assert_eq!(tasks.take_subscriptions(), ["child"]);
}

#[test]
fn child_transcripts_keep_file_search_and_dynamic_tools() {
    let frames = notifications("subagents.jsonl");
    let mut child = CodexNormalizer::child();
    let mut root = CodexNormalizer::root();
    let mut child_events = Vec::new();
    for (index, frame) in frames[frames.len() - 3..].iter().enumerate() {
        child_events.extend(child.apply(frame, false, NOW));
        let events = root.apply(frame, false, NOW);
        if index != 1 {
            assert!(events.is_empty());
            continue;
        }
        assert!(events.iter().any(|event| matches!(event,ProviderEvent::ToolResultDetails {tool_id,diff:Some(diff),..} if tool_id=="patch" && diff.ends_with("+Updated text"))));
    }
    let completed: Vec<_> = child_events
        .iter()
        .filter_map(|event| match event {
            ProviderEvent::ToolStarted(start) => Some((start.name.clone(), start.preview.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        completed,
        [
            ("inspectMetadata".into(), Some(r#"{"name":"item"}"#.into())),
            ("fileChange".into(), Some("/test/file.txt".into())),
            ("webSearch".into(), Some("Catalog documentation".into()))
        ]
    );
    let outputs: Vec<_> = child_events
        .iter()
        .filter_map(|event| match event {
            ProviderEvent::ToolCompleted { output, .. } => output.clone(),
            _ => None,
        })
        .collect();
    assert_eq!(
        outputs,
        [
            "Metadata inspected",
            "+Updated text",
            r#"[{"url":"https://example.test/docs"}]"#
        ]
    );
}

#[test]
fn usage_limit_error_reports_the_latest_reset() {
    let frame =
        |value: serde_json::Value| serde_json::from_value::<ServerNotification>(value).unwrap();
    let limits = |used: i64, resets: i64| {
        frame(
            serde_json::json!({"method":"account/rateLimits/updated","params":{"rateLimits":{"limitId":"codex","primary":{"usedPercent":used,"windowDurationMins":300,"resetsAt":resets},"secondary":{"usedPercent":40,"windowDurationMins":10080,"resetsAt":1796405099}}}}),
        )
    };
    let other = frame(
        serde_json::json!({"method":"account/rateLimits/updated","params":{"rateLimits":{"limitId":"other","primary":{"usedPercent":100,"resetsAt":1799999999}}}}),
    );
    let error = |retry: bool| {
        frame(
            serde_json::json!({"method":"error","params":{"threadId":"t","turnId":"u","willRetry":retry,"error":{"message":"Usage limit reached","codexErrorInfo":"usageLimitExceeded"}}}),
        )
    };
    let mut normalizer = CodexNormalizer::root();
    assert!(
        normalizer
            .apply(&limits(80, 1796000000), false, NOW)
            .is_empty()
    );
    assert!(
        normalizer
            .apply(&limits(100, 1796170800), false, NOW)
            .is_empty()
    );
    assert!(normalizer.apply(&other, false, NOW).is_empty());
    assert!(normalizer.apply(&error(true), false, NOW).is_empty());
    assert_eq!(
        normalizer.apply(&error(false), false, NOW),
        [
            ProviderEvent::UsageLimit {
                resets_at: Some(jiff::Timestamp::from_second(1796170800).unwrap())
            },
            ProviderEvent::Failed("Usage limit reached".into()),
        ]
    );
    let mut fresh = CodexNormalizer::root();
    assert_eq!(
        fresh.apply(&error(false), false, NOW)[0],
        ProviderEvent::UsageLimit { resets_at: None }
    );
}

#[test]
fn a_used_up_window_without_a_reset_time_gives_no_reset_time() {
    let snapshot = serde_json::from_value::<ServerNotification>(serde_json::json!({"method":"account/rateLimits/updated","params":{"rateLimits":{"limitId":"codex","primary":{"usedPercent":100,"windowDurationMins":300},"secondary":{"usedPercent":40,"windowDurationMins":10080,"resetsAt":1796405099}}}})).unwrap();
    let mut normalizer = CodexNormalizer::root();
    normalizer.apply(&snapshot, false, NOW);
    assert_eq!(normalizer.usage_resets_at(), None);
}

#[test]
fn rate_limits_are_read_while_the_parent_waits_after_its_turn_ended() {
    let completed = serde_json::from_value::<ServerNotification>(serde_json::json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"u","status":"completed","error":null,"items":[]}}})).unwrap();
    let snapshot = serde_json::from_value::<ServerNotification>(serde_json::json!({"method":"account/rateLimits/updated","params":{"rateLimits":{"limitId":"codex","primary":{"usedPercent":100,"windowDurationMins":300,"resetsAt":1796170800}}}})).unwrap();
    let mut normalizer = CodexNormalizer::root();
    assert_eq!(
        normalizer.apply(&completed, false, NOW).last(),
        Some(&ProviderEvent::Completed)
    );
    assert!(normalizer.apply(&snapshot, false, NOW).is_empty());
    assert_eq!(
        normalizer.usage_resets_at(),
        Some(jiff::Timestamp::from_second(1796170800).unwrap())
    );
}

#[test]
fn non_retry_error_fails_and_retry_does_not() {
    let mut normalizer = CodexNormalizer::root();
    let error = |retry: bool| {
        serde_json::from_value::<ServerNotification>(serde_json::json!({"method":"error","params":{"threadId":"t","turnId":"u","willRetry":retry,"error":{"message":"Child failed"}}})).unwrap()
    };
    assert!(normalizer.apply(&error(true), false, NOW).is_empty());
    assert_eq!(
        normalizer.apply(&error(false), false, NOW),
        [ProviderEvent::Failed("Child failed".into())]
    );
}

#[test]
fn live_output_accumulates_until_command_completion() {
    let mut root = CodexNormalizer::root();
    let id = "exec-b5a87a75-279d-4ec4-a051-57bfb2244dd1";
    for frame in notifications("turn.jsonl") {
        if root
            .apply(&frame, false, NOW)
            .iter()
            .any(|event| matches!(event,ProviderEvent::ToolStarted(s) if s.tool_id==id))
        {
            for (delta, expected) in [("one", "one"), (" two", "one two")] {
                let frame=serde_json::from_value(serde_json::json!({"method":"item/commandExecution/outputDelta","params":{"threadId":"thread","turnId":"turn","itemId":id,"delta":delta}})).unwrap();
                assert_eq!(
                    root.apply(&frame, false, NOW),
                    [ProviderEvent::ToolOutput {
                        tool_id: id.into(),
                        output: expected.into()
                    }]
                );
            }
            return;
        }
    }
    panic!("missing command");
}
