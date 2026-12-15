use codex_app_server::{
    CodexClient,
    generated::{
        initializeresponse::InitializeResponse, threadstartresponse::ThreadStartResponse,
        turnstartresponse::TurnStartResponse,
    },
    params, view,
};
use futures::StreamExt;
use std::ffi::OsString;

fn stub(extra: &[&str]) -> sandbox::WrappedCommand {
    let mut args = vec![OsString::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/testdata/contracts"
    ))];
    args.extend(extra.iter().map(OsString::from));
    sandbox::WrappedCommand {
        program: test_stubs::bin_path("codex_replay_stub"),
        args,
        ..Default::default()
    }
}

#[tokio::test]
async fn handshake_turn_and_notifications() {
    let client = CodexClient::spawn(
        &stub(&["--exit-after-replay"]),
        std::path::Path::new("."),
        &[],
    )
    .unwrap();
    let init: InitializeResponse = client
        .request("initialize", params::initialize())
        .await
        .unwrap();
    assert!(init.user_agent.contains("0.172.0"));
    client.notify("initialized", None).unwrap();
    let thread: ThreadStartResponse = client
        .request(
            "thread/start",
            params::thread_start("/w".into(), "gpt-6.2-sol".into(), None, None),
        )
        .await
        .unwrap();
    let mut notifications = client.notifications();
    let _turn: TurnStartResponse = client
        .request(
            "turn/start",
            params::turn_start(thread.thread.id.clone(), vec![params::text("hi")]),
        )
        .await
        .unwrap();
    let mut last = None;
    while let Some(n) = notifications.next().await {
        if let view::Event::TurnCompleted(p) = view::event(&n) {
            last = Some(p.turn.id.clone());
            break;
        }
    }
    assert_eq!(
        last.as_deref(),
        Some("01a2297f-e667-74f3-9ef2-a112cfe7fceb")
    );
    client.shutdown().await;
}

#[tokio::test]
async fn unknown_method_fails_the_pending_request_when_the_process_exits() {
    let client = CodexClient::spawn(&stub(&[]), std::path::Path::new("."), &[]).unwrap();
    let err = client
        .request::<_, serde_json::Value>("thread/start", serde_json::json!({}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("exited"), "{err}");
    assert_eq!(client.exit().await.code, Some(2));
}

#[tokio::test]
async fn shutdown_removes_the_sandbox_temp_dir() {
    let temp = tempfile::tempdir().unwrap();
    let private = temp.path().join("vekktor-test");
    std::fs::create_dir(&private).unwrap();
    let command = sandbox::WrappedCommand {
        temp_dir: Some(private.clone()),
        ..stub(&[])
    };
    let client = CodexClient::spawn(&command, std::path::Path::new("."), &[]).unwrap();
    assert!(client.pid().is_some(), "a running child has a pid");
    client.shutdown().await;
    assert!(!private.exists());
}

#[tokio::test]
async fn oversized_frame_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    for f in ["responses.json", "turn.jsonl"] {
        std::fs::copy(
            concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/contracts/").to_owned() + f,
            dir.path().join(f),
        )
        .unwrap();
    }
    let big = format!(
        "{{\"method\":\"x\",\"params\":\"{}\"}}\n",
        "a".repeat(codex_app_server::MAX_FRAME_BYTES + 1)
    );
    std::fs::write(dir.path().join("before-turn-response.jsonl"), big).unwrap();
    let command = sandbox::WrappedCommand {
        program: test_stubs::bin_path("codex_replay_stub"),
        args: vec![dir.path().into()],
        ..Default::default()
    };
    let client = CodexClient::spawn(&command, std::path::Path::new("."), &[]).unwrap();
    let _: serde_json::Value = client
        .request("initialize", params::initialize())
        .await
        .unwrap();
    client.notify("initialized", None).unwrap();
    let _: serde_json::Value = client
        .request("thread/start", serde_json::json!({}))
        .await
        .unwrap();
    assert!(
        client
            .request::<_, serde_json::Value>(
                "turn/start",
                serde_json::json!({"threadId":"x","input":[]})
            )
            .await
            .is_err()
    );
    assert!(client.exit().await.oversized_frame);
}

async fn grandchild_is_running(pid: i32) -> bool {
    if !platform::alive(pid as u32) {
        return false;
    }
    // Windows has no zombies: a process that exited is no longer alive
    if cfg!(windows) {
        return true;
    }
    // a zombie still exists on Unix, but it has stopped running
    let state = tokio::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .await
        .unwrap();
    !String::from_utf8_lossy(&state.stdout)
        .trim()
        .starts_with('Z')
}

/// Starts a client whose process exits at once and leaves a grandchild in its group.
async fn client_with_orphaned_grandchild(dir: &std::path::Path) -> (CodexClient, i32) {
    let pid_file = dir.join("grandchild.pid");
    let client = CodexClient::spawn(
        &stub(&["--grandchild-pid-file", pid_file.to_str().unwrap()]),
        std::path::Path::new("."),
        &[],
    )
    .unwrap();
    client.exit().await;
    let pid: i32 = std::fs::read_to_string(pid_file).unwrap().parse().unwrap();
    assert!(
        grandchild_is_running(pid).await,
        "the grandchild outlives the leader"
    );
    (client, pid)
}

async fn wait_until_gone(pid: i32) {
    for _ in 0..100 {
        if !grandchild_is_running(pid).await {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("grandchild {pid} is still running");
}

#[tokio::test]
async fn shutdown_kills_the_group_after_the_leader_exited() {
    let dir = tempfile::tempdir().unwrap();
    let (client, pid) = client_with_orphaned_grandchild(dir.path()).await;
    client.shutdown().await;
    wait_until_gone(pid).await;
}

#[tokio::test]
async fn drop_kills_the_group_after_the_leader_exited() {
    let dir = tempfile::tempdir().unwrap();
    let (client, pid) = client_with_orphaned_grandchild(dir.path()).await;
    drop(client);
    wait_until_gone(pid).await;
}

/// A stub directory with the recorded responses and turn, plus `before-turn-response.jsonl`
/// printed just before the `turn/start` reply.
fn contracts_with_before_turn(before_turn: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for file in ["responses.json", "turn.jsonl"] {
        std::fs::copy(
            concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/contracts/").to_owned() + file,
            dir.path().join(file),
        )
        .unwrap();
    }
    std::fs::write(dir.path().join("before-turn-response.jsonl"), before_turn).unwrap();
    dir
}

async fn start_turn(client: &CodexClient) {
    let _: serde_json::Value = client
        .request("initialize", params::initialize())
        .await
        .unwrap();
    client.notify("initialized", None).unwrap();
    let thread: ThreadStartResponse = client
        .request(
            "thread/start",
            params::thread_start("/w".into(), "gpt-6.2-sol".into(), None, None),
        )
        .await
        .unwrap();
    let _: TurnStartResponse = client
        .request(
            "turn/start",
            params::turn_start(thread.thread.id, vec![params::text("hi")]),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn a_server_request_is_refused_at_once() {
    let dir = contracts_with_before_turn(
        r#"{"id":41,"method":"item/fs/write","params":{"threadId":"t","turnId":"u","itemId":"i","questions":[]}}"#,
    );
    let report = dir.path().join("report.jsonl");
    let command = sandbox::WrappedCommand {
        program: test_stubs::bin_path("codex_replay_stub"),
        args: vec![
            dir.path().into(),
            "--echo-args".into(),
            report.clone().into(),
        ],
        ..Default::default()
    };
    let client = CodexClient::spawn(&command, std::path::Path::new("."), &[]).unwrap();
    start_turn(&client).await;
    let mut answer = None;
    for _ in 0..250 {
        answer = std::fs::read_to_string(&report)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|frame| frame["id"] == 41);
        if answer.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let answer = answer.expect("the stub received an answer");
    assert_eq!(answer["error"]["code"], -32601);
    assert!(answer.get("result").is_none());
    client.shutdown().await;
}

const USER_INPUT_REQUEST: &str = r#"{"id":41,"method":"item/tool/requestUserInput","params":{"threadId":"t","turnId":"u","itemId":"i","questions":[]}}"#;

fn spawn_stub(dir: &tempfile::TempDir) -> (CodexClient, std::path::PathBuf) {
    let report = dir.path().join("report.jsonl");
    let command = sandbox::WrappedCommand {
        program: test_stubs::bin_path("codex_replay_stub"),
        args: vec![
            dir.path().into(),
            "--echo-args".into(),
            report.clone().into(),
        ],
        ..Default::default()
    };
    let client = CodexClient::spawn(&command, std::path::Path::new("."), &[]).unwrap();
    (client, report)
}

async fn reported_answer(report: &std::path::Path) -> serde_json::Value {
    for _ in 0..250 {
        let answer = std::fs::read_to_string(report)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|frame| frame["id"] == 41);
        if let Some(answer) = answer {
            return answer;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("the stub received no answer");
}

#[tokio::test]
async fn a_request_user_input_waits_for_the_caller() {
    use futures::StreamExt as _;
    let dir = contracts_with_before_turn(USER_INPUT_REQUEST);
    let (client, report) = spawn_stub(&dir);
    let mut requests = Box::pin(client.server_requests());
    start_turn(&client).await;
    let request = requests.next().await.expect("a server request");
    assert_eq!(request.id, serde_json::json!(41));
    assert_eq!(request.method, "item/tool/requestUserInput");
    client
        .respond(&request.id, serde_json::json!({"answers": {}}))
        .unwrap();
    let answer = reported_answer(&report).await;
    assert_eq!(answer, serde_json::json!({"id":41,"result":{"answers":{}}}));
    client.shutdown().await;
}

#[tokio::test]
async fn a_request_user_input_with_nobody_listening_is_refused() {
    let dir = contracts_with_before_turn(USER_INPUT_REQUEST);
    let (client, report) = spawn_stub(&dir);
    drop(client.server_requests());
    start_turn(&client).await;
    let answer = reported_answer(&report).await;
    assert_eq!(answer["error"]["code"], -32601);
    client.shutdown().await;
}

#[tokio::test]
async fn an_error_reply_becomes_an_rpc_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut responses: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/testdata/contracts/responses.json"
        ))
        .unwrap(),
    )
    .unwrap();
    responses["thread/start"] =
        serde_json::json!({"error": {"code": -32000, "message": "no model"}});
    std::fs::write(dir.path().join("responses.json"), responses.to_string()).unwrap();
    let command = sandbox::WrappedCommand {
        program: test_stubs::bin_path("codex_replay_stub"),
        args: vec![dir.path().into()],
        ..Default::default()
    };
    let client = CodexClient::spawn(&command, std::path::Path::new("."), &[]).unwrap();
    let _: serde_json::Value = client
        .request("initialize", params::initialize())
        .await
        .unwrap();
    client.notify("initialized", None).unwrap();
    let error = client
        .request::<_, serde_json::Value>("thread/start", serde_json::json!({}))
        .await
        .unwrap_err();
    let codex_app_server::RequestError::Rpc(rpc) = error else {
        panic!("an RpcError: {error}");
    };
    assert_eq!(
        (rpc.method.as_str(), rpc.code, rpc.message.as_str()),
        ("thread/start", -32000, "no model")
    );
    client.shutdown().await;
}

#[tokio::test]
async fn an_invalid_notification_is_dropped_and_reading_continues() {
    let dir = contracts_with_before_turn(
        "not json\n{\"method\":\"item/completed\",\"params\":{\"unexpected\":true}}",
    );
    let command = sandbox::WrappedCommand {
        program: test_stubs::bin_path("codex_replay_stub"),
        args: vec![dir.path().into(), "--exit-after-replay".into()],
        ..Default::default()
    };
    let client = CodexClient::spawn(&command, std::path::Path::new("."), &[]).unwrap();
    let mut notifications = client.notifications();
    start_turn(&client).await;
    let mut completed = false;
    while let Some(notification) = notifications.next().await {
        if let view::Event::TurnCompleted(_) = view::event(&notification) {
            completed = true;
            break;
        }
    }
    assert!(completed, "the turn's notifications still arrive");
    client.shutdown().await;
}
