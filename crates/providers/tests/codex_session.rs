use futures::StreamExt;
use providers::{McpConfig, Prompt, Provider, ProviderEvent, SessionConfig, codex::CodexProvider};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
#[path = "support/describe.rs"]
mod describe;
use describe::{collapse_text, describe};

const DIR: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../codex_app_server/testdata/contracts"
);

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

fn config(prefix: Vec<OsString>, resume: Option<String>) -> SessionConfig {
    SessionConfig {
        cwd: std::env::temp_dir(),
        sandbox: Arc::new(Prefix(prefix)),
        policy: sandbox::Policy::default(),
        model: "gpt-5.5".into(),
        resume,
        instructions: "thread rules".into(),
        mcp: McpConfig {
            url: "http://127.0.0.1:4000/mcp".into(),
            bearer: "cap".into(),
        },
    }
}

fn prompt(text: &str) -> Prompt {
    Prompt {
        text: text.into(),
        ..Default::default()
    }
}

fn stub(stall: Duration, home: Option<PathBuf>) -> CodexProvider {
    let bin = test_stubs::bin_path("codex_replay_stub");
    CodexProvider {
        stall,
        home,
        ..CodexProvider::new(Arc::new(move || Some(bin.clone())))
    }
}

fn requests(report: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(report)
        .unwrap()
        .lines()
        .skip(1)
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[tokio::test]
async fn start_then_resume() {
    let report = tempfile::NamedTempFile::new().unwrap();
    let prefix = vec![
        OsString::from(DIR),
        "--echo-args".into(),
        report.path().into(),
    ];
    let provider = stub(
        Duration::from_secs(900),
        Some(tempfile::tempdir().unwrap().keep()),
    );
    let mut session = provider.open(config(prefix, None)).await.unwrap();
    let first: Vec<String> = collapse_text(
        session
            .send(prompt("list the files"))
            .await
            .unwrap()
            .collect()
            .await,
    )
    .iter()
    .map(describe)
    .collect();
    assert_eq!(
        first.first().unwrap(),
        "session 01a2297f-e098-7830-a318-45151fe96024"
    );
    assert_eq!(first.last().unwrap(), "completed");
    assert!(
        first.contains(&"tool_completed exec-b5a87a75-279d-4ec4-a051-57bfb2244dd1 18B".to_string())
    );
    let second: Vec<String> =
        collapse_text(session.send(prompt("again")).await.unwrap().collect().await)
            .iter()
            .map(describe)
            .collect();
    assert_eq!(second.last().unwrap(), "completed");
    session.close().await;
    let sent = requests(report.path());
    let methods: Vec<&str> = sent.iter().filter_map(|r| r["method"].as_str()).collect();
    assert_eq!(
        methods,
        [
            "initialize",
            "initialized",
            "thread/start",
            "turn/start",
            "initialize",
            "initialized",
            "thread/resume",
            "turn/start"
        ]
    );
    let start = sent.iter().find(|r| r["method"] == "thread/start").unwrap();
    assert_eq!(start["params"]["approvalPolicy"], "never");
    assert_eq!(start["params"]["sandbox"], "danger-full-access");
    assert_eq!(start["params"]["developerInstructions"], "thread rules");
    let resume = sent
        .iter()
        .find(|r| r["method"] == "thread/resume")
        .unwrap();
    assert_eq!(
        (
            resume["params"]["threadId"].as_str(),
            resume["params"]["excludeTurns"].as_bool()
        ),
        (Some("01a2297f-e098-7830-a318-45151fe96024"), Some(true))
    );
    let first_report: serde_json::Value = serde_json::from_str(
        std::fs::read_to_string(report.path())
            .unwrap()
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    let args: Vec<String> = serde_json::from_value(first_report["args"].clone()).unwrap();
    assert_eq!(
        args,
        [
            "app-server",
            "-c",
            "tools.update_plan.enabled=true",
            "-c",
            "mcp_servers.vekktor.url=\"http://127.0.0.1:4000/mcp\"",
            "-c",
            "mcp_servers.vekktor.bearer_token_env_var=\"VKTR_MCP_BEARER\"",
        ]
    );
}

#[tokio::test]
async fn interrupt_sends_turn_interrupt_once_bound() {
    let report = tempfile::NamedTempFile::new().unwrap();
    let provider = stub(Duration::from_secs(900), None);
    let mut session = provider
        .open(config(
            vec![
                OsString::from(DIR),
                "--echo-args".into(),
                report.path().into(),
            ],
            None,
        ))
        .await
        .unwrap();
    let mut events = session.send(prompt("read everything")).await.unwrap();
    assert!(matches!(
        events.next().await,
        Some(ProviderEvent::SessionId(_))
    ));
    session.interrupt().await.unwrap();
    let rest: Vec<_> = events.collect().await;
    assert_eq!(rest.last(), Some(&ProviderEvent::Interrupted));
    let interrupt = requests(report.path())
        .into_iter()
        .find(|r| r["method"] == "turn/interrupt")
        .unwrap();
    assert_eq!(
        interrupt["params"]["turnId"],
        "01a2297f-e667-74f3-9ef2-a112cfe7fceb"
    );
}

#[tokio::test]
async fn stall_kills_the_process() {
    let report = tempfile::NamedTempFile::new().unwrap();
    let provider = stub(Duration::from_millis(300), None);
    let mut session = provider
        .open(config(
            vec![
                OsString::from(DIR),
                "--hang".into(),
                "--echo-args".into(),
                report.path().into(),
            ],
            None,
        ))
        .await
        .unwrap();
    let events: Vec<_> = session.send(prompt("hi")).await.unwrap().collect().await;
    assert_eq!(
        events.last(),
        Some(&ProviderEvent::Failed(
            providers::messages::AGENT_STOPPED_RESPONDING.into()
        ))
    );
}

#[tokio::test]
async fn a_missing_binary_fails_the_send() {
    let provider = CodexProvider::new(Arc::new(|| None));
    let mut session = provider.open(config(vec![], None)).await.unwrap();
    assert!(session.send(prompt("hi")).await.is_err());
}

#[tokio::test]
async fn the_process_group_is_known_only_while_a_turn_runs() {
    let report = tempfile::NamedTempFile::new().unwrap();
    let provider = stub(Duration::from_secs(900), None);
    let mut session = provider
        .open(config(
            vec![
                OsString::from(DIR),
                "--echo-args".into(),
                report.path().into(),
            ],
            None,
        ))
        .await
        .unwrap();
    assert_eq!(
        session.process_group_id(),
        None,
        "no process before the first send"
    );
    let events = session.send(prompt("list the files")).await.unwrap();
    assert!(
        session.process_group_id().is_some(),
        "app-server runs during the turn"
    );
    let _: Vec<ProviderEvent> = events.collect().await;
    assert_eq!(
        session.process_group_id(),
        None,
        "the client shuts down at turn end"
    );
    session.close().await;
}

#[tokio::test]
async fn closing_the_session_ends_a_running_turn() {
    let provider = stub(Duration::from_secs(900), None);
    let mut session = provider
        .open(config(vec![OsString::from(DIR), "--hang".into()], None))
        .await
        .unwrap();
    let events = session.send(prompt("hi")).await.unwrap();
    session.close().await;
    let events: Vec<_> = tokio::time::timeout(Duration::from_secs(10), events.collect())
        .await
        .expect("closing the session stops app-server");
    assert!(matches!(events.last(), Some(ProviderEvent::Failed(_))));
}

#[tokio::test]
async fn dropping_an_older_stream_keeps_the_newer_turns_handles() {
    let provider = stub(Duration::from_secs(900), None);
    let mut session = provider
        .open(config(vec![OsString::from(DIR), "--hang".into()], None))
        .await
        .unwrap();
    let older = session.send(prompt("first")).await.unwrap();
    let newer = session.send(prompt("second")).await.unwrap();
    drop(older);
    assert!(
        session.process_group_id().is_some(),
        "the newer turn's process is still known"
    );
    session.interrupt().await.unwrap();
    let events: Vec<_> = tokio::time::timeout(Duration::from_secs(10), newer.collect())
        .await
        .expect("interrupt reaches the newer turn");
    assert_eq!(events.last(), Some(&ProviderEvent::Interrupted));
    session.close().await;
}

fn checklist_turn(state: protocol::checklist::ChecklistState) -> providers::ChecklistTurn {
    providers::ChecklistTurn {
        turn_id: "turn-1".into(),
        writer_id: "writer-1".into(),
        thread_id: "thread-1".into(),
        thread_title: "Thread".into(),
        thread_instructions: String::new(),
        state,
    }
}

fn state_sample(name: &str) -> protocol::checklist::ChecklistState {
    let samples: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../protocol/testdata/contracts/checklist/checklist-state.json"
        ))
        .unwrap(),
    )
    .unwrap();
    serde_json::from_value(samples[name].clone()).unwrap()
}

#[tokio::test]
async fn the_checklist_context_is_the_last_turn_start_input_item() {
    let state = state_sample("active");
    let context = providers::checklist::instructions::checklist_context(&state);
    assert!(!context.is_empty());
    let report = tempfile::NamedTempFile::new().unwrap();
    let prefix = vec![
        OsString::from(DIR),
        "--echo-args".into(),
        report.path().into(),
    ];
    let mut session = stub(
        Duration::from_secs(900),
        Some(tempfile::tempdir().unwrap().keep()),
    )
    .open(config(prefix, None))
    .await
    .unwrap();
    let _: Vec<_> = session
        .send(Prompt {
            checklist: Some(checklist_turn(state)),
            ..prompt("list the files")
        })
        .await
        .unwrap()
        .collect()
        .await;
    session.close().await;
    let sent = requests(report.path());
    let start = sent.iter().find(|r| r["method"] == "turn/start").unwrap();
    let input = start["params"]["input"].as_array().unwrap();
    assert_eq!(
        input.last().unwrap(),
        &serde_json::json!({"type": "text", "text": context})
    );
}

#[tokio::test]
async fn a_checklist_replay_yields_sequenced_updates_starting_with_attach_root() {
    let mut state = state_sample("empty");
    state.cursor = Some(protocol::checklist::ChecklistCursor {
        writer_id: "writer-1".into(),
        sequence: 0,
        last_envelope_digest: None,
        acknowledged_revision: 0,
    });
    let dir = tempfile::tempdir().unwrap();
    std::fs::copy(
        format!("{DIR}/checklist.jsonl"),
        dir.path().join("turn.jsonl"),
    )
    .unwrap();
    let mut responses: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(format!("{DIR}/responses.json")).unwrap())
            .unwrap();
    responses["thread/start"]["thread"]["id"] = "native-1".into();
    responses["turn/start"]["turn"]["id"] = "native-2".into();
    responses["turn/start"]["turn"]["rootTurnId"] = "native-2".into();
    std::fs::write(dir.path().join("responses.json"), responses.to_string()).unwrap();
    let prefix = vec![dir.path().as_os_str().to_owned(), "--preserve-ids".into()];
    let mut session = stub(
        Duration::from_secs(900),
        Some(tempfile::tempdir().unwrap().keep()),
    )
    .open(config(prefix, None))
    .await
    .unwrap();
    let events: Vec<ProviderEvent> = session
        .send(Prompt {
            checklist: Some(checklist_turn(state)),
            ..prompt("plan it")
        })
        .await
        .unwrap()
        .collect()
        .await;
    session.close().await;
    let updates: Vec<&providers::ChecklistUpdate> = events
        .iter()
        .filter_map(|event| match event {
            ProviderEvent::Checklist(update) => Some(update),
            _ => None,
        })
        .collect();
    assert!(updates.len() > 3, "{events:?}");
    let sequences: Vec<u64> = updates.iter().map(|update| update.sequence).collect();
    assert_eq!(sequences, (1..=updates.len() as u64).collect::<Vec<_>>());
    let first = serde_json::to_value(&updates[0].change).unwrap();
    assert_eq!(first["type"], "attachRoot");
}
