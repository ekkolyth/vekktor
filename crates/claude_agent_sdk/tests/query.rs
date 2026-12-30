use claude_agent_sdk::*;
use futures::{FutureExt, StreamExt};
use std::{ffi::OsString, path::PathBuf, sync::Arc};

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata");

fn options(turn: &str, interrupt: &str, report: &std::path::Path, extra: &[&str]) -> Options {
    let prefix: Vec<OsString> = [
        format!("{DIR}/{turn}"),
        format!("{DIR}/{interrupt}"),
        "--echo-args".into(),
        report.display().to_string(),
    ]
    .into_iter()
    .chain(extra.iter().map(|s| s.to_string()))
    .map(OsString::from)
    .collect();
    Options {
        cli_path: test_stubs::bin_path("claude_replay_stub"),
        cwd: std::env::temp_dir(),
        model: Some("claude-sonnet-5-5".into()),
        resume: None,
        fork: None,
        append_system_prompt: Some("thread rules".into()),
        mcp_config: None,
        hooks: vec![],
        can_use_tool: None,
        env: vec![],
        permission_mode: Some(PermissionMode::BypassPermissions),
        forward_subagent_text: true,
        max_buffer_size: 2 * 1024 * 1024,
        stderr: None,
        wrap: Some(Box::new(move |program: PathBuf, args: Vec<OsString>| {
            Ok(WrappedCli {
                program,
                args: prefix.iter().cloned().chain(args).collect(),
                env_remove: Vec::new(),
            })
        })),
    }
}

fn reports(path: &std::path::Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// Waits until the stub has recorded `count` control replies, so `close` cannot cut a reply off
/// whatever order the runtime runs the handlers in.
async fn wait_for_replies(path: &std::path::Path, count: usize) {
    for _ in 0..250 {
        let replies = std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|r| r["type"] == "control_response")
            .count();
        if replies >= count {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("the stub never received {count} control replies");
}

#[tokio::test]
async fn initialize_then_turn_streams_typed_messages() {
    let report = tempfile::NamedTempFile::new().unwrap();
    let query = Query::start(options(
        "contracts/turn.jsonl",
        "contracts/interrupt.jsonl",
        report.path(),
        &[],
    ))
    .await
    .unwrap();
    query.send(UserMessage::text("list files")).await.unwrap();
    let kinds: Vec<&'static str> = query
        .messages()
        .take(10)
        .map(|m| match m.unwrap() {
            Message::System(_) => "system",
            Message::Assistant(_) => "assistant",
            Message::User(_) => "user",
            Message::Result(_) => "result",
            Message::RateLimitEvent(_) => "rate_limit",
            Message::StreamEvent(_) => "stream",
        })
        .collect()
        .await;
    assert_eq!(
        kinds,
        [
            "system",
            "system",
            "assistant",
            "user",
            "assistant",
            "rate_limit",
            "user",
            "assistant",
            "assistant",
            "result"
        ]
    );
    query.close().await;
    let seen = reports(report.path());
    let args: Vec<String> = serde_json::from_value(seen[0]["args"].clone()).unwrap();
    assert_eq!(&args[..3], ["--output-format", "stream-json", "--verbose"]);
    assert!(args.contains(&"--append-system-prompt=thread rules".into()));
    assert!(args.contains(&"--model=claude-sonnet-5-5".into()));
    assert!(args.contains(&"--permission-mode=bypassPermissions".into()));
    assert_eq!(&args[args.len() - 2..], ["--input-format", "stream-json"]);
    assert_eq!(seen[1]["request"]["subtype"], "initialize");
    assert_eq!(seen[1]["request"]["forwardSubagentText"], true);
    assert!(
        seen[1]["request_id"]
            .as_str()
            .unwrap()
            .starts_with("req_1_")
    );
    assert_eq!(seen[2]["message"]["content"], "list files");
}

#[tokio::test]
async fn interrupt_sends_a_control_request_and_the_interrupt_frames_follow() {
    let report = tempfile::NamedTempFile::new().unwrap();
    let query = Query::start(options(
        "contracts/turn.jsonl",
        "contracts/interrupt.jsonl",
        report.path(),
        &[],
    ))
    .await
    .unwrap();
    let mut messages = query.messages();
    query.send(UserMessage::text("go")).await.unwrap();
    while !matches!(messages.next().await, Some(Ok(Message::Result(_))) | None) {}
    query.interrupt().await.unwrap();
    let seen = reports(report.path());
    assert_eq!(seen.last().unwrap()["request"]["subtype"], "interrupt");

    let expected: Vec<Message> =
        std::fs::read_to_string(format!("{DIR}/contracts/interrupt.jsonl"))
            .unwrap()
            .lines()
            .filter_map(|line| message::parse_line(line).unwrap())
            .filter_map(|frame| frame.as_message().cloned())
            .collect();
    let mut after = Vec::new();
    while let Some(message) = messages.next().await {
        let message = message.unwrap();
        let done = matches!(message, Message::Result(_));
        after.push(message);
        if done {
            break;
        }
    }
    assert_eq!(after, expected);
    query.close().await;
}

#[tokio::test]
async fn hook_callback_round_trip() {
    let report = tempfile::NamedTempFile::new().unwrap();
    let mut opts = options(
        "synthetic/hook-callback.jsonl",
        "contracts/interrupt.jsonl",
        report.path(),
        &[],
    );
    opts.hooks = vec![HookMatcher {
        event: HookEvent::PreToolUse,
        matcher: Some("Agent".into()),
        timeout_secs: None,
        hooks: vec![Arc::new(|input, tool_use_id| {
            async move {
                assert_eq!(input["tool_name"], "Agent");
                assert_eq!(tool_use_id.as_deref(), Some("toolu_1"));
                Ok(serde_json::json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "additionalContext": "remember the checklist"}}))
            }
            .boxed()
        })],
    }];
    let query = Query::start(opts).await.unwrap();
    query.send(UserMessage::text("go")).await.unwrap();
    let _ = query.messages().take(1).collect::<Vec<_>>().await;
    wait_for_replies(report.path(), 1).await;
    query.close().await;
    let seen = reports(report.path());
    assert_eq!(
        seen[1]["request"]["hooks"]["PreToolUse"][0],
        serde_json::json!({"matcher": "Agent", "hookCallbackIds": ["hook_0"]})
    );
    let reply = seen
        .iter()
        .find(|r| r["type"] == "control_response")
        .unwrap();
    assert_eq!(
        reply["response"],
        serde_json::json!({"subtype": "success", "request_id": "cli_1", "response": {"hookSpecificOutput": {"hookEventName": "PreToolUse", "additionalContext": "remember the checklist"}}})
    );
}

#[tokio::test]
async fn can_use_tool_allow_and_deny() {
    let report = tempfile::NamedTempFile::new().unwrap();
    let mut opts = options(
        "synthetic/can-use-tool.jsonl",
        "contracts/interrupt.jsonl",
        report.path(),
        &[],
    );
    opts.can_use_tool = Some(Arc::new(|_tool, input, _ctx| {
        async move {
            Ok(if input["command"] == "ls" {
                PermissionResult::Allow {
                    updated_permissions: None,
                    updated_input: None,
                }
            } else {
                PermissionResult::Deny {
                    message: "no".into(),
                    interrupt: true,
                }
            })
        }
        .boxed()
    }));
    let query = Query::start(opts).await.unwrap();
    query.send(UserMessage::text("go")).await.unwrap();
    let _ = query.messages().take(1).collect::<Vec<_>>().await;
    wait_for_replies(report.path(), 2).await;
    query.close().await;
    let seen = reports(report.path());
    let args: Vec<String> = serde_json::from_value(seen[0]["args"].clone()).unwrap();
    assert!(args.contains(&"--permission-prompt-tool=stdio".into()));
    let replies: Vec<_> = seen
        .iter()
        .filter(|r| r["type"] == "control_response")
        .map(|r| r["response"]["response"].clone())
        .collect();
    assert!(
        replies
            .contains(&serde_json::json!({"behavior": "allow", "updatedInput": {"command": "ls"}}))
    );
    assert!(
        replies
            .contains(&serde_json::json!({"behavior": "deny", "message": "no", "interrupt": true}))
    );
}

#[tokio::test]
async fn control_returns_the_cli_response_body() {
    let report = tempfile::NamedTempFile::new().unwrap();
    let usage = format!("{DIR}/contracts/get-usage.json");
    let query = Query::start(options(
        "contracts/turn.jsonl",
        "contracts/interrupt.jsonl",
        report.path(),
        &["--usage", &usage],
    ))
    .await
    .unwrap();
    let response = query
        .control("get_usage", serde_json::Map::new())
        .await
        .unwrap();
    let expected: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&usage).unwrap()).unwrap();
    assert_eq!(response, expected);
    query.close().await;
    assert!(
        reports(report.path())
            .iter()
            .any(|r| r["type"] == "control_request" && r["request"]["subtype"] == "get_usage")
    );
}

#[tokio::test]
async fn a_frame_over_the_limit_kills_the_cli() {
    let dir = tempfile::tempdir().unwrap();
    let big = dir.path().join("big.jsonl");
    std::fs::write(
        &big,
        format!(
            "{{\"type\":\"assistant\",\"x\":\"{}\"}}\n",
            "a".repeat(2 * 1024 * 1024 + 1)
        ),
    )
    .unwrap();
    let report = tempfile::NamedTempFile::new().unwrap();
    let mut opts = options(
        "contracts/turn.jsonl",
        "contracts/interrupt.jsonl",
        report.path(),
        &[],
    );
    let prefix: [OsString; 2] = [
        big.clone().into_os_string(),
        format!("{DIR}/contracts/interrupt.jsonl").into(),
    ];
    opts.wrap = Some(Box::new(move |program, args| {
        Ok(WrappedCli {
            program,
            args: prefix.iter().cloned().chain(args).collect(),
            env_remove: Vec::new(),
        })
    }));
    let query = Query::start(opts).await.unwrap();
    query.send(UserMessage::text("go")).await.unwrap();
    let errors: Vec<_> = query
        .messages()
        .filter_map(|m| async move { m.err() })
        .collect()
        .await;
    assert!(matches!(
        errors.as_slice(),
        [Error::OversizedFrame { limit: 2097152 }]
    ));
}

#[tokio::test]
async fn start_fails_fast_when_the_cli_exits_before_answering() {
    // the stub exits before reading stdin, so `initialize` is never answered
    let report = tempfile::NamedTempFile::new().unwrap();
    let started = std::time::Instant::now();
    let error = Query::start(options(
        "contracts/turn.jsonl",
        "contracts/interrupt.jsonl",
        report.path(),
        &["--exit-code", "3"],
    ))
    .await
    .err()
    .unwrap();
    assert!(
        matches!(error, Error::ProcessExited { code: Some(3) }),
        "{error:?}"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "not the 60 s control timeout"
    );
}

#[tokio::test]
async fn close_ends_stdin_then_terminates() {
    let report = tempfile::NamedTempFile::new().unwrap();
    let query = Query::start(options(
        "contracts/turn.jsonl",
        "contracts/interrupt.jsonl",
        report.path(),
        &["--hang"],
    ))
    .await
    .unwrap();
    let started = std::time::Instant::now();
    query.close().await;
    // the stub exits on stdin EOF, so close returns well inside the 5 s grace
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}

#[tokio::test]
async fn variables_the_wrap_removes_do_not_reach_the_cli() {
    let report = tempfile::NamedTempFile::new().unwrap();
    let mut opts = options(
        "contracts/turn.jsonl",
        "contracts/interrupt.jsonl",
        report.path(),
        &["--hang"],
    );
    opts.env = vec![("AGENT_KEY".into(), "leaked".into())];
    let prefix: Vec<OsString> = [
        format!("{DIR}/contracts/turn.jsonl"),
        format!("{DIR}/contracts/interrupt.jsonl"),
        "--echo-args".into(),
        report.path().display().to_string(),
        "--hang".into(),
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    opts.wrap = Some(Box::new(move |program, args| {
        Ok(WrappedCli {
            program,
            args: prefix.iter().cloned().chain(args).collect(),
            env_remove: vec!["AGENT_KEY".into()],
        })
    }));
    let query = Query::start(opts).await.unwrap();
    query.close().await;
    assert_eq!(
        reports(report.path())[0]["env"]["agentKey"],
        serde_json::Value::Null
    );
}

#[tokio::test]
async fn stop_task_names_only_the_requested_background_job() {
    let report = tempfile::NamedTempFile::new().unwrap();
    let query = Query::start(options(
        "contracts/turn.jsonl",
        "contracts/interrupt.jsonl",
        report.path(),
        &[],
    ))
    .await
    .unwrap();
    query.stop_task("watch-1").await.unwrap();
    assert_eq!(
        reports(report.path()).last().unwrap()["request"],
        serde_json::json!({"subtype":"stop_task","task_id":"watch-1"})
    );
    query.close().await;
}
