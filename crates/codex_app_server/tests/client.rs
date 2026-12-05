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
