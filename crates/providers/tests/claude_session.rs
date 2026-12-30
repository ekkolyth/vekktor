use futures::StreamExt;
use providers::{
    McpConfig, Prompt, Provider, ProviderEvent, SessionConfig,
    claude::ClaudeProvider,
    questions::{AskHandler, AskReply},
};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
#[path = "support/ask.rs"]
mod ask;
use ask::Reply;

struct Prefix(Vec<OsString>);
impl sandbox::Sandbox for Prefix {
    fn wrap(
        &self,
        program: &Path,
        args: &[OsString],
        _cwd: &Path,
        _: &sandbox::Policy,
    ) -> anyhow::Result<sandbox::WrappedCommand> {
        Ok(sandbox::WrappedCommand {
            program: program.into(),
            args: self.0.iter().cloned().chain(args.iter().cloned()).collect(),
            ..Default::default()
        })
    }
}
const DIR: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../claude_agent_sdk/testdata/contracts"
);

fn config(prefix: Vec<OsString>) -> SessionConfig {
    SessionConfig {
        thread_id: "01JF0000000000000000000003".parse().unwrap(),
        permission_revision: 0,
        model_options: Default::default(),
        interaction_mode: Default::default(),
        permission_mode: Default::default(),
        cwd: std::env::temp_dir(),
        sandbox: Arc::new(Prefix(prefix)),
        policy: sandbox::Policy::default(),
        model: "claude-sonnet-5-5".into(),
        resume: None,
        fork: None,
        instructions: "thread rules".into(),
        mcp: McpConfig {
            servers: vec![],
            url: "http://127.0.0.1:4000/mcp".into(),
            bearer: "cap".into(),
        },
    }
}
fn provider(stall: Duration) -> ClaudeProvider {
    ClaudeProvider {
        stall,
        ..ClaudeProvider::new(test_stubs::bin_path("claude_replay_stub"))
    }
}
fn files(turn: &str, interrupt: &str, report: &Path, extra: &[&str]) -> Vec<OsString> {
    [
        turn.into(),
        interrupt.into(),
        "--echo-args".to_string(),
        report.display().to_string(),
    ]
    .into_iter()
    .chain(extra.iter().map(|s| s.to_string()))
    .map(OsString::from)
    .collect()
}
fn prompt(text: &str) -> Prompt {
    Prompt {
        text: text.into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_turn_streams_events_and_passes_launch_settings() {
    let report = tempfile::NamedTempFile::new().unwrap();
    let mut options = config(files(
        &format!("{DIR}/turn.jsonl"),
        &format!("{DIR}/interrupt.jsonl"),
        report.path(),
        &[],
    ));
    options.model_options = protocol::ModelOptions {
        effort: Some("high".into()),
        fast: Some(true),
        context_tokens: Some(1_000_000),
        ..Default::default()
    };
    let mut session = provider(Duration::from_secs(900))
        .open(options)
        .await
        .unwrap();
    let identity = session.process_group_id().expect("the CLI runs from open");
    // SAFETY: getpgid only reads the process table.
    #[cfg(unix)]
    assert_eq!(
        unsafe { libc::getpgid(identity.pgid) },
        identity.pgid,
        "the CLI leads its own process group"
    );
    assert_eq!(
        providers::process::identity(identity.pgid),
        Some(identity.clone()),
        "the start token is stable"
    );
    let events: Vec<ProviderEvent> = session
        .send(prompt("list files"))
        .await
        .unwrap()
        .collect()
        .await;
    assert_eq!(
        events.first(),
        Some(&ProviderEvent::SessionId(
            "e20e9458-17b4-412c-856d-19f5225b2a67".into()
        ))
    );
    assert_eq!(events.last(), Some(&ProviderEvent::Completed));
    assert!(session.is_reusable());
    session.close().await;
    let first: serde_json::Value = serde_json::from_str(
        std::fs::read_to_string(report.path())
            .unwrap()
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    let args: Vec<String> = serde_json::from_value(first["args"].clone()).unwrap();
    assert!(args.contains(&"--append-system-prompt=thread rules".into()));
    assert!(args.contains(&"--permission-mode=bypassPermissions".into()));
    assert!(args.contains(&"--effort=high".into()));
    assert!(
        args.iter()
            .any(|arg| arg.starts_with("--model=") && arg.ends_with("[1m]"))
    );
    assert!(args.contains(&r#"{"fastMode":true}"#.into()));
    assert!(!args.iter().any(|arg| arg.contains("Bearer cap")));
    let mcp = &args[args.iter().position(|a| a == "--mcp-config").unwrap() + 1];
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(mcp).unwrap(),
        serde_json::json!({"mcpServers": {"vekktor": {"type": "http", "url": "http://127.0.0.1:4000/mcp", "headers": {"Authorization": "Bearer ${VKTR_MCP_BEARER}"}}}})
    );
    assert_eq!(first["env"]["mcpNonblocking"], "0");
}

#[tokio::test]
async fn interrupt_uses_the_control_request_and_keeps_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let lines: Vec<String> = std::fs::read_to_string(format!("{DIR}/interrupt.jsonl"))
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    std::fs::write(dir.path().join("turn.jsonl"), lines[..3].join("\n")).unwrap();
    std::fs::write(dir.path().join("interrupt.jsonl"), lines[3..].join("\n")).unwrap();
    let report = tempfile::NamedTempFile::new().unwrap();
    let mut session = provider(Duration::from_secs(900))
        .open(config(files(
            &dir.path().join("turn.jsonl").display().to_string(),
            &dir.path().join("interrupt.jsonl").display().to_string(),
            report.path(),
            &[],
        )))
        .await
        .unwrap();
    let mut events = session.send(prompt("read everything")).await.unwrap();
    while let Some(e) = events.next().await {
        if matches!(e, ProviderEvent::ToolStarted(_)) {
            break;
        }
    }
    session.interrupt().await.unwrap();
    let rest: Vec<_> = events.collect().await;
    assert_eq!(rest.last(), Some(&ProviderEvent::Interrupted));
    assert!(
        std::fs::read_to_string(report.path())
            .unwrap()
            .contains("\"subtype\":\"interrupt\"")
    );
    assert!(
        session.is_reusable(),
        "an interrupt keeps the CLI for the next turn"
    );
    session.close().await;
}

#[tokio::test]
async fn stall_fails_the_turn_and_retires_the_session() {
    let report = tempfile::NamedTempFile::new().unwrap();
    let mut session = provider(Duration::from_millis(300))
        .open(config(files(
            &format!("{DIR}/turn.jsonl"),
            &format!("{DIR}/interrupt.jsonl"),
            report.path(),
            &["--hang"],
        )))
        .await
        .unwrap();
    let events: Vec<_> = session.send(prompt("hi")).await.unwrap().collect().await;
    assert_eq!(
        events,
        [ProviderEvent::Failed(
            providers::messages::AGENT_STOPPED_RESPONDING.into()
        )]
    );
    assert!(!session.is_reusable());
    session.close().await;
}

#[tokio::test]
async fn exit_reports_the_stderr_tail() {
    // the stub prints "boom" and exits 3 before reading stdin, so `initialize` is never answered:
    // `Query::start` fails with ProcessExited and `open` still returns a session whose send fails
    let report = tempfile::NamedTempFile::new().unwrap();
    let mut session = provider(Duration::from_secs(900))
        .open(config(files(
            &format!("{DIR}/turn.jsonl"),
            &format!("{DIR}/interrupt.jsonl"),
            report.path(),
            &["--stderr", "boom", "--exit-code", "3"],
        )))
        .await
        .unwrap();
    let events: Vec<_> = session.send(prompt("hi")).await.unwrap().collect().await;
    assert_eq!(events.last(), Some(&ProviderEvent::Failed("boom".into())));
    assert_eq!(session.process_group_id(), None, "no CLI process runs");
    assert!(!session.is_reusable());
    session.close().await;
}

#[tokio::test]
async fn a_skill_mention_becomes_a_slash_command_block() {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join(".claude/skills/commit")).unwrap();
    std::fs::write(
        home.path().join(".claude/skills/commit/SKILL.md"),
        "---\nname: commit\n---\n",
    )
    .unwrap();
    let report = tempfile::NamedTempFile::new().unwrap();
    let provider = ClaudeProvider {
        home: Some(home.path().into()),
        ..provider(Duration::from_secs(900))
    };
    let mut session = provider
        .open(config(files(
            &format!("{DIR}/turn.jsonl"),
            &format!("{DIR}/interrupt.jsonl"),
            report.path(),
            &[],
        )))
        .await
        .unwrap();
    let _: Vec<_> = session
        .send(prompt("please $commit this"))
        .await
        .unwrap()
        .collect()
        .await;
    session.close().await;
    let sent = std::fs::read_to_string(report.path())
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .find(|v| v["type"] == "user")
        .unwrap();
    assert_eq!(
        sent["message"]["content"],
        serde_json::json!([{"type": "text", "text": "please /commit this"}, {"type": "text", "text": "/commit this"}])
    );
}

#[tokio::test]
async fn close_removes_the_sandbox_temp_dirs() {
    struct WithTemp(Vec<OsString>, PathBuf);
    impl sandbox::Sandbox for WithTemp {
        fn wrap(
            &self,
            program: &Path,
            args: &[OsString],
            _cwd: &Path,
            _: &sandbox::Policy,
        ) -> anyhow::Result<sandbox::WrappedCommand> {
            std::fs::create_dir_all(&self.1)?;
            Ok(sandbox::WrappedCommand {
                program: program.into(),
                args: self.0.iter().cloned().chain(args.iter().cloned()).collect(),
                env_remove: vec![],
                temp_dir: Some(self.1.clone()),
            })
        }
    }
    let temp = tempfile::tempdir().unwrap();
    let private = temp.path().join("vekktor-test");
    let report = tempfile::NamedTempFile::new().unwrap();
    let mut cfg = config(vec![]);
    cfg.sandbox = Arc::new(WithTemp(
        files(
            &format!("{DIR}/turn.jsonl"),
            &format!("{DIR}/interrupt.jsonl"),
            report.path(),
            &[],
        ),
        private.clone(),
    ));
    let mut session = provider(Duration::from_secs(900)).open(cfg).await.unwrap();
    let _: Vec<_> = session.send(prompt("hi")).await.unwrap().collect().await;
    assert!(private.exists(), "the live process keeps its temp dir");
    session.close().await;
    assert!(!private.exists());
}

#[tokio::test]
async fn interrupting_a_turn_with_subagents_stops_the_whole_process_group() {
    let report = tempfile::NamedTempFile::new().unwrap();
    let mut session = provider(Duration::from_secs(900))
        .open(config(files(
            &format!("{DIR}/subagents.jsonl"),
            &format!("{DIR}/interrupt.jsonl"),
            report.path(),
            &[],
        )))
        .await
        .unwrap();
    let pid = session.process_group_id().unwrap().pgid;
    let mut events = session.send(prompt("delegate")).await.unwrap();
    while let Some(e) = events.next().await {
        if matches!(e, ProviderEvent::TaskUpdated(_)) {
            break;
        }
    }
    session.interrupt().await.unwrap();
    let rest: Vec<_> = events.collect().await;
    assert_eq!(rest.last(), Some(&ProviderEvent::Interrupted));
    assert!(!session.is_reusable());
    // the killed process stays in the group until the SDK reaps it
    let mut alive = true;
    for _ in 0..100 {
        // SAFETY: killpg with signal 0 only checks that the group still has a member.
        #[cfg(unix)]
        {
            alive = unsafe { libc::killpg(pid, 0) } == 0;
        }
        // Windows has no groups to ask about; the leader is what the SDK reaps
        #[cfg(windows)]
        {
            alive = platform::alive(pid as u32);
        }
        if !alive {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!alive, "the CLI's process group is gone");
    assert!(
        !std::fs::read_to_string(report.path())
            .unwrap()
            .contains("\"subtype\":\"interrupt\"")
    );
    session.close().await;
}

#[tokio::test]
async fn usage_limit_stays_adjacent_to_failed_while_subagents_run() {
    let read = |name: &str| std::fs::read_to_string(format!("{DIR}/{name}.jsonl")).unwrap();
    let subagents = read("subagents");
    let started: String = subagents
        .lines()
        .take(4)
        .map(|l| format!("{l}\n"))
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let combined = dir.path().join("limit-with-subagents.jsonl");
    std::fs::write(&combined, format!("{started}{}", read("usage-limit"))).unwrap();
    let report = tempfile::NamedTempFile::new().unwrap();
    let mut session = provider(Duration::from_secs(900))
        .open(config(files(
            combined.to_str().unwrap(),
            &format!("{DIR}/interrupt.jsonl"),
            report.path(),
            &[],
        )))
        .await
        .unwrap();
    let events: Vec<ProviderEvent> = session.send(prompt("go")).await.unwrap().collect().await;
    let limit = events
        .iter()
        .position(|e| matches!(e, ProviderEvent::UsageLimit { .. }))
        .expect("the usage limit is reported");
    assert!(
        matches!(events.get(limit + 1), Some(ProviderEvent::Failed(_))),
        "{events:?}"
    );
    assert!(
        events[..limit].iter().any(|event| matches!(
            event,
            ProviderEvent::TaskUpdated(task) if task.status == protocol::TaskStatus::Failed
        )),
        "the running subagent is failed before the limit: {events:?}"
    );
    session.close().await;
}

#[tokio::test]
async fn the_checklist_context_leads_the_prompt_and_the_hooks_register() {
    let samples: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../protocol/testdata/contracts/checklist/checklist-state.json"
        ))
        .unwrap(),
    )
    .unwrap();
    let state: protocol::checklist::ChecklistState =
        serde_json::from_value(samples["active"].clone()).unwrap();
    let context = providers::checklist::instructions::checklist_context(&state);
    assert!(!context.is_empty());
    let report = tempfile::NamedTempFile::new().unwrap();
    let mut session = provider(Duration::from_secs(900))
        .open(config(files(
            &format!("{DIR}/turn.jsonl"),
            &format!("{DIR}/interrupt.jsonl"),
            report.path(),
            &[],
        )))
        .await
        .unwrap();
    let _: Vec<_> = session
        .send(Prompt {
            text: "list files".into(),
            checklist: Some(providers::ChecklistTurn {
                turn_id: "turn-1".into(),
                writer_id: "writer-1".into(),
                thread_id: "thread-1".into(),
                thread_title: "Thread".into(),
                thread_instructions: String::new(),
                state,
            }),
            ..Default::default()
        })
        .await
        .unwrap()
        .collect()
        .await;
    session.close().await;
    let frames: Vec<serde_json::Value> = std::fs::read_to_string(report.path())
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let sent = frames.iter().find(|frame| frame["type"] == "user").unwrap();
    assert_eq!(
        sent["message"]["content"],
        serde_json::json!([{"type": "text", "text": context}, {"type": "text", "text": "list files"}])
    );
    let init = frames
        .iter()
        .find(|frame| frame["request"]["subtype"] == "initialize")
        .unwrap();
    let hooks = init["request"]["hooks"].as_object().unwrap();
    let mut events: Vec<&str> = hooks.keys().map(String::as_str).collect();
    events.sort_unstable();
    assert_eq!(events, ["PreToolUse", "SessionStart", "SubagentStart"]);
    assert_eq!(hooks["PreToolUse"][0]["matcher"], "Agent");
}

#[tokio::test]
async fn a_sandbox_that_fails_at_spawn_fails_the_turn() {
    // the sandbox reads the filesystem, so it can fail on any spawn: a policy path turns into a
    // symlink, or the temp dir fills
    struct Refuses;
    impl sandbox::Sandbox for Refuses {
        fn wrap(
            &self,
            _program: &Path,
            _args: &[OsString],
            _cwd: &Path,
            _: &sandbox::Policy,
        ) -> anyhow::Result<sandbox::WrappedCommand> {
            anyhow::bail!("policy path resolves to a symlink")
        }
    }
    let mut cfg = config(vec![]);
    cfg.sandbox = Arc::new(Refuses);
    let events: Vec<_> = match provider(Duration::from_secs(900)).open(cfg).await {
        Ok(mut session) => session.send(prompt("hi")).await.unwrap().collect().await,
        Err(error) => vec![ProviderEvent::Failed(error.to_string())],
    };
    assert!(
        matches!(events.last(), Some(ProviderEvent::Failed(message)) if message.contains("symlink")),
        "{events:?}"
    );
}

/// The user frames the stub has recorded, once `count` have arrived.
async fn wait_for_user_frames(path: &Path, count: usize) -> Vec<serde_json::Value> {
    for _ in 0..250 {
        let frames: Vec<serde_json::Value> = std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .filter(|frame: &serde_json::Value| frame["type"] == "user")
            .collect();
        if frames.len() >= count {
            return frames;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the stub never received {count} user frames");
}

#[tokio::test]
async fn a_steer_writes_another_user_message_mid_turn() {
    let report = tempfile::NamedTempFile::new().unwrap();
    let mut session = provider(Duration::from_secs(900))
        .open(config(files(
            &format!("{DIR}/turn.jsonl"),
            &format!("{DIR}/interrupt.jsonl"),
            report.path(),
            &["--hang"],
        )))
        .await
        .unwrap();
    let _events = session.send(prompt("first")).await.unwrap();
    session.steer(prompt("second")).await.unwrap();
    let users = wait_for_user_frames(report.path(), 2).await;
    assert_eq!(users[0]["message"]["content"], "first");
    assert_eq!(users[1]["message"]["content"], "second");
    session.close().await;
}

#[tokio::test]
async fn a_steered_session_is_not_reused() {
    let report = tempfile::NamedTempFile::new().unwrap();
    let mut session = provider(Duration::from_secs(900))
        .open(config(files(
            &format!("{DIR}/turn.jsonl"),
            &format!("{DIR}/interrupt.jsonl"),
            report.path(),
            &[],
        )))
        .await
        .unwrap();
    let stream = session.send(prompt("first")).await.unwrap();
    // the CLI may already have finished, leaving the steer's reply on the pipe
    session.steer(prompt("second")).await.unwrap();
    let events: Vec<ProviderEvent> = stream.collect().await;
    assert!(
        matches!(events.last(), Some(ProviderEvent::Completed)),
        "{events:?}"
    );
    assert!(!session.is_reusable());
    session.close().await;
}

#[tokio::test]
async fn a_steer_with_no_turn_streaming_is_refused() {
    let report = tempfile::NamedTempFile::new().unwrap();
    let mut session = provider(Duration::from_secs(900))
        .open(config(files(
            &format!("{DIR}/turn.jsonl"),
            &format!("{DIR}/interrupt.jsonl"),
            report.path(),
            &[],
        )))
        .await
        .unwrap();
    assert!(
        session.steer(prompt("before any turn")).await.is_err(),
        "a steer before the first turn"
    );
    let events: Vec<ProviderEvent> = session.send(prompt("first")).await.unwrap().collect().await;
    assert!(
        matches!(events.last(), Some(ProviderEvent::Completed)),
        "{events:?}"
    );
    assert!(
        session.steer(prompt("after the turn")).await.is_err(),
        "a steer after the turn ended"
    );
    let users = wait_for_user_frames(report.path(), 1).await;
    assert_eq!(users.len(), 1, "no steer frame reached the CLI");
    session.close().await;
}

const SYNTHETIC: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../claude_agent_sdk/testdata/synthetic"
);

fn asking(fixture: &str, handler: Option<Arc<Reply>>) -> (PathBuf, Prompt) {
    let prompt = Prompt {
        text: "ask".into(),
        questions: handler.map(|handler| handler as Arc<dyn AskHandler>),
        ..Default::default()
    };
    (PathBuf::from(format!("{SYNTHETIC}/{fixture}")), prompt)
}

/// Runs one turn against `turn` and returns its last event and the `control_response` bodies the
/// stub received, in order.
async fn ask_turn(
    stall: Duration,
    turn: &Path,
    prompt: Prompt,
) -> (ProviderEvent, Vec<serde_json::Value>) {
    let report = tempfile::NamedTempFile::new().unwrap();
    let mut session = provider(stall)
        .open(config(files(
            &turn.display().to_string(),
            &format!("{DIR}/interrupt.jsonl"),
            report.path(),
            &[],
        )))
        .await
        .unwrap();
    let events: Vec<ProviderEvent> = session.send(prompt).await.unwrap().collect().await;
    session.close().await;
    let replies = std::fs::read_to_string(report.path())
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|frame| frame["type"] == "control_response")
        .map(|frame| frame["response"]["response"].clone())
        .filter(|body| body.get("behavior").is_some())
        .collect();
    (events.last().cloned().unwrap(), replies)
}

fn one_answer() -> AskReply {
    AskReply::Answered(vec![protocol::QuestionAnswer {
        question_id: "0".into(),
        values: vec!["React".into()],
    }])
}

fn ask_input() -> serde_json::Value {
    serde_json::from_str::<serde_json::Value>(
        std::fs::read_to_string(format!("{SYNTHETIC}/ask-user-question.jsonl"))
            .unwrap()
            .lines()
            .nth(1)
            .unwrap(),
    )
    .unwrap()["request"]["input"]
        .clone()
}

#[tokio::test]
async fn an_answered_question_goes_back_as_updated_input() {
    let handler = Reply::new(one_answer());
    let (turn, prompt) = asking("ask-user-question.jsonl", Some(Arc::clone(&handler)));
    let (end, replies) = ask_turn(Duration::from_secs(900), &turn, prompt).await;
    assert_eq!(end, ProviderEvent::Completed);
    let mut updated = ask_input();
    updated["answers"] = serde_json::json!({"Which framework?": "React"});
    assert_eq!(
        replies,
        [serde_json::json!({"behavior": "allow", "updatedInput": updated})]
    );
    let seen = handler.seen.lock().unwrap();
    assert_eq!(seen[0].tool_use_id, "toolu_q");
    assert_eq!(seen[0].questions[0].id, "0");
}

#[tokio::test]
async fn a_dismissed_question_is_denied() {
    let (turn, prompt) = asking(
        "ask-user-question.jsonl",
        Some(Reply::new(AskReply::Dismissed)),
    );
    let (end, replies) = ask_turn(Duration::from_secs(900), &turn, prompt).await;
    assert_eq!(end, ProviderEvent::Completed);
    assert_eq!(
        replies,
        [serde_json::json!({"behavior": "deny", "message": "The user dismissed the question."})]
    );
}

#[tokio::test]
async fn a_dismissal_with_the_unanswered_capability_is_an_annotated_allow() {
    let directory = tempfile::tempdir().unwrap();
    let fixture = std::fs::read_to_string(format!("{SYNTHETIC}/ask-user-question.jsonl"))
        .unwrap()
        .replace(
            r#""capabilities":[]"#,
            r#""capabilities":["ask_user_question_unanswered_v1"]"#,
        );
    let turn = directory.path().join("turn.jsonl");
    std::fs::write(&turn, fixture).unwrap();
    let (_, prompt) = asking(
        "ask-user-question.jsonl",
        Some(Reply::new(AskReply::Dismissed)),
    );
    let (end, replies) = ask_turn(Duration::from_secs(900), &turn, prompt).await;
    assert_eq!(end, ProviderEvent::Completed);
    let mut updated = ask_input();
    updated["answers"] =
        serde_json::json!({"Which framework?": "The user dismissed the question."});
    updated["annotations"] = serde_json::json!({"Which framework?": {"unanswered": "dismissed"}});
    assert_eq!(
        replies,
        [serde_json::json!({"behavior": "allow", "updatedInput": updated})]
    );
}

#[tokio::test]
async fn without_a_handler_the_question_is_refused() {
    let (turn, prompt) = asking("ask-user-question.jsonl", None);
    let (end, replies) = ask_turn(Duration::from_secs(900), &turn, prompt).await;
    assert_eq!(end, ProviderEvent::Completed);
    assert_eq!(
        replies,
        [serde_json::json!({"behavior": "deny", "message": "Questions are not available."})]
    );
}

#[tokio::test]
async fn an_open_question_pauses_the_stall() {
    let handler = Reply::after(one_answer(), Duration::from_millis(600));
    let (turn, prompt) = asking("ask-user-question.jsonl", Some(handler));
    let (end, _) = ask_turn(Duration::from_millis(200), &turn, prompt).await;
    assert_eq!(end, ProviderEvent::Completed);
}

#[tokio::test]
async fn tools_are_denied_without_an_approval_handler() {
    let (turn, prompt) = asking("can-use-tool.jsonl", None);
    let (end, replies) = ask_turn(Duration::from_secs(900), &turn, prompt).await;
    assert_eq!(end, ProviderEvent::Completed);
    assert_eq!(
        replies,
        [
            serde_json::json!({"behavior": "deny", "message":"Questions are not available."}),
            serde_json::json!({"behavior": "deny", "message":"Questions are not available."}),
        ]
    );
}

#[tokio::test]
async fn a_policy_refusal_retries_supervised_before_sending_the_prompt() {
    let report = tempfile::NamedTempFile::new().unwrap();
    let options = config(files(
        &format!("{DIR}/turn.jsonl"),
        &format!("{DIR}/interrupt.jsonl"),
        report.path(),
        &["--reject-bypass"],
    ));
    let mut session = provider(Duration::from_secs(30))
        .open(options)
        .await
        .unwrap();
    let events: Vec<_> = session.send(prompt("go")).await.unwrap().collect().await;
    assert_eq!(events.last(), Some(&ProviderEvent::Completed));
    session.close().await;
    assert!(
        std::fs::read_to_string(report.path())
            .unwrap()
            .contains("--permission-mode=default")
    );
}

#[tokio::test]
async fn background_frames_remain_on_the_original_stream_during_a_second_prompt() {
    use protocol::{TaskKind, TaskStatus};
    for (fixture, kind) in [
        ("task_after_root", TaskKind::Command),
        ("subagent_after_root", TaskKind::Subagent),
        ("monitor_wake", TaskKind::Monitor),
    ] {
        let report = tempfile::NamedTempFile::new().unwrap();
        let mut session = provider(Duration::from_secs(3))
            .open(config(files(
                &format!("{DIR}/background-{fixture}.jsonl"),
                &format!("{DIR}/interrupt.jsonl"),
                report.path(),
                &["--next-turn", &format!("{DIR}/turn.jsonl")],
            )))
            .await
            .unwrap();
        let mut first = session.send(prompt("start")).await.unwrap();
        let mut started = false;
        while let Some(event) = first.next().await {
            if let ProviderEvent::TaskUpdated(task) = &event
                && task.kind == kind
                && task.background
                && task.status == TaskStatus::Running
            {
                started = true;
            }
            if event == ProviderEvent::WaitingOnTasks(true) {
                break;
            }
        }
        assert!(started, "{fixture}");
        assert!(session.is_reusable());
        let second = session
            .send(prompt("continue"))
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await;
        assert_eq!(second.last(), Some(&ProviderEvent::Completed), "{fixture}");
        let remaining = tokio::time::timeout(Duration::from_secs(2), first.collect::<Vec<_>>())
            .await
            .unwrap();
        assert!(remaining.iter().any(|e| matches!(e,ProviderEvent::TaskUpdated(t) if t.status==TaskStatus::Completed && t.kind==kind && (kind!=TaskKind::Command || t.exit_code==Some(0)))),"{fixture}: {remaining:?}");
        session.close().await;
    }
}
