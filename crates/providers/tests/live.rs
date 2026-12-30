//! Smoke tests against the real CLIs, ignored by default. Each needs its variable set:
//! `VKTR_LIVE_CLAUDE=1` or `VKTR_LIVE_CODEX=1`, with
//! `cargo test -p providers --test live -- --ignored --nocapture <test name>`.
use futures::StreamExt;
use providers::{
    McpConfig, Prompt, Provider, ProviderEvent, SessionConfig, claude::ClaudeProvider,
    codex::CodexProvider,
};
use std::{
    ffi::OsString,
    net::TcpListener,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::process::Command;

struct PassThrough;
impl sandbox::Sandbox for PassThrough {
    fn wrap(
        &self,
        program: &Path,
        args: &[OsString],
        _cwd: &Path,
        _: &sandbox::Policy,
    ) -> anyhow::Result<sandbox::WrappedCommand> {
        Ok(sandbox::WrappedCommand {
            program: program.into(),
            args: args.to_vec(),
            ..Default::default()
        })
    }
}

fn require_live(variable: &str) {
    assert!(
        std::env::var(variable).is_ok_and(|value| value == "1"),
        "set {variable}=1 to run this live smoke test"
    );
}

async fn temp_repo() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap();
    assert!(
        Command::new("git")
            .arg("init")
            .current_dir(&path)
            .status()
            .await
            .unwrap()
            .success()
    );
    (dir, path)
}

fn config(cwd: PathBuf, model: &str, mcp_url: String) -> SessionConfig {
    SessionConfig {
        thread_id: "01JF0000000000000000000003".parse().unwrap(),
        permission_revision: 0,
        model_options: Default::default(),
        interaction_mode: Default::default(),
        permission_mode: Default::default(),
        cwd,
        sandbox: Arc::new(PassThrough),
        policy: sandbox::Policy::default(),
        model: model.into(),
        resume: None,
        fork: None,
        instructions: String::new(),
        mcp: McpConfig {
            servers: vec![],
            url: mcp_url,
            bearer: "live-test".into(),
        },
    }
}

async fn reply_with_pong(provider: &dyn Provider, config: SessionConfig) {
    let mut session = provider.open(config).await.unwrap();
    let events: Vec<ProviderEvent> = session
        .send(Prompt {
            text: "Reply with the word pong.".into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .collect()
        .await;
    session.close().await;
    assert_eq!(events.last(), Some(&ProviderEvent::Completed), "{events:?}");
    assert!(
        events
            .iter()
            .any(|event| matches!(event, ProviderEvent::Text(text) if text.contains("pong"))),
        "{events:?}"
    );
}

#[tokio::test]
#[ignore = "live smoke test: VKTR_LIVE_CLAUDE=1 cargo test -p providers --test live -- --ignored claude_replies_pong"]
async fn claude_replies_pong() {
    require_live("VKTR_LIVE_CLAUDE");
    let (_dir, cwd) = temp_repo().await;
    let provider = ClaudeProvider::new("claude".into());
    reply_with_pong(
        &provider,
        config(cwd, "claude-sonnet-5-5", "http://127.0.0.1:1/mcp".into()),
    )
    .await;
}

#[tokio::test]
#[ignore = "live smoke test: VKTR_LIVE_CODEX=1 cargo test -p providers --test live -- --ignored codex_replies_pong"]
async fn codex_replies_pong_and_reaches_its_mcp_server() {
    require_live("VKTR_LIVE_CODEX");
    let (_dir, cwd) = temp_repo().await;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!(
        "http://127.0.0.1:{}/mcp",
        listener.local_addr().unwrap().port()
    );
    let provider = CodexProvider::new(Arc::new(|| Some("codex".into())));
    reply_with_pong(&provider, config(cwd, "gpt-6-luna", url)).await;
    // proves Codex took the `mcp_servers.vekktor.*` settings from its command line
    assert!(
        listener.accept().is_ok(),
        "Codex never connected to the MCP url"
    );
}
