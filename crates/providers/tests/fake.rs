use std::sync::Arc;

use futures::StreamExt;
use providers::fake::FakeProvider;
use providers::{McpConfig, Prompt, Provider, ProviderEvent, SessionConfig};

struct Open;

impl sandbox::Sandbox for Open {
    fn wrap(
        &self,
        p: &std::path::Path,
        a: &[std::ffi::OsString],
        _cwd: &std::path::Path,
        _: &sandbox::Policy,
    ) -> anyhow::Result<sandbox::WrappedCommand> {
        Ok(sandbox::WrappedCommand {
            program: p.into(),
            args: a.to_vec(),
            ..Default::default()
        })
    }
}

fn config(bearer: &str) -> SessionConfig {
    SessionConfig {
        cwd: "/w".into(),
        sandbox: Arc::new(Open),
        policy: sandbox::Policy::default(),
        model: "m".into(),
        resume: None,
        instructions: "i".into(),
        mcp: McpConfig {
            url: "http://127.0.0.1:1/api/mcp".into(),
            bearer: bearer.into(),
        },
    }
}

#[tokio::test]
async fn the_fake_holds_until_interrupted_records_and_can_refuse() {
    let fake = FakeProvider::new(protocol::Provider::Claude);
    fake.script_until_interrupt(
        vec![ProviderEvent::Text("working".into())],
        vec![ProviderEvent::Interrupted],
    );
    let mut session = fake.open(config("b1")).await.unwrap();
    let mut events = session
        .send(Prompt {
            text: "go".into(),
            ..Default::default()
        })
        .await
        .unwrap();

    assert_eq!(
        events.next().await,
        Some(ProviderEvent::Text("working".into()))
    );
    session.interrupt().await.unwrap();
    assert_eq!(events.next().await, Some(ProviderEvent::Interrupted));
    assert_eq!(events.next().await, None);
    assert_eq!(
        (
            fake.sends()[0].text.as_str(),
            fake.opened()[0].mcp.bearer.as_str(),
            fake.interrupts()
        ),
        ("go", "b1", 1)
    );

    fake.fail_open("sandbox refused");
    assert_eq!(
        fake.open(config("b2")).await.err().unwrap().to_string(),
        "sandbox refused"
    );
}

#[tokio::test]
async fn a_steer_is_recorded_and_releases_an_until_steer_script() {
    let fake = FakeProvider::new(protocol::Provider::Claude);
    fake.script_until_steer(
        vec![ProviderEvent::Text("a".into())],
        vec![ProviderEvent::Completed],
    );
    let mut session = fake.open(config("b1")).await.unwrap();
    let mut events = session.send(Prompt::default()).await.unwrap();
    assert_eq!(events.next().await, Some(ProviderEvent::Text("a".into())));
    session
        .steer(Prompt {
            text: "more".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(events.next().await, Some(ProviderEvent::Completed));
    assert_eq!(
        fake.steers()
            .iter()
            .map(|prompt| prompt.text.as_str())
            .collect::<Vec<_>>(),
        ["more"]
    );
}
