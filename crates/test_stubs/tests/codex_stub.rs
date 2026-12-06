use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::test]
async fn answers_the_handshake_and_replays_the_turn_on_the_response_ids() {
    let dir = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../codex_app_server/testdata/contracts"
    );
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_codex_replay_stub"))
        .arg(dir)
        .arg("--exit-after-replay")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for line in [
        r#"{"id":1,"method":"initialize","params":{"clientInfo":{"name":"t","version":"0"}}}"#,
        r#"{"method":"initialized"}"#,
        r#"{"id":2,"method":"thread/start","params":{}}"#,
        r#"{"id":3,"method":"turn/start","params":{"threadId":"x","input":[]}}"#,
    ] {
        stdin
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
    }
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut frames: Vec<serde_json::Value> = Vec::new();
    while let Some(line) = lines.next_line().await.unwrap() {
        frames.push(serde_json::from_str(&line).unwrap());
    }
    assert_eq!(frames[0]["id"], 1);
    assert_eq!(
        frames[1]["result"]["thread"]["id"],
        "01a2297f-e098-7830-a318-45151fe96024"
    );
    let completed = frames
        .iter()
        .find(|f| f["method"] == "turn/completed")
        .unwrap();
    assert_eq!(
        completed["params"]["threadId"],
        "01a2297f-e098-7830-a318-45151fe96024"
    );
    assert_eq!(
        completed["params"]["turn"]["id"],
        "01a2297f-e667-74f3-9ef2-a112cfe7fceb"
    );
    drop(stdin);
    child.wait().await.unwrap();
}
