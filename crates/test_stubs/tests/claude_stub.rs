use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::test]
async fn answers_control_requests_and_replays_on_user_messages() {
    let dir = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../claude_agent_sdk/testdata/contracts"
    );
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_claude_replay_stub"))
        .args([
            format!("{dir}/turn.jsonl"),
            format!("{dir}/interrupt.jsonl"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let input = concat!(
        r#"{"type":"control_request","request_id":"req_1_abcd","request":{"subtype":"initialize","hooks":null}}"#,
        "\n",
        r#"{"type":"user","session_id":"","message":{"role":"user","content":"hi"},"parent_tool_use_id":null}"#,
        "\n",
    );
    stdin.write_all(input.as_bytes()).await.unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap()).lines();
    let first: serde_json::Value =
        serde_json::from_str(&out.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(first["response"]["request_id"], "req_1_abcd");
    let mut replayed: Vec<serde_json::Value> = Vec::new();
    for _ in 0..10 {
        replayed.push(serde_json::from_str(&out.next_line().await.unwrap().unwrap()).unwrap());
    }
    assert_eq!(replayed.last().unwrap()["type"], "result");
    drop(stdin);
    child.wait().await.unwrap();
}
