use std::sync::Arc;

use futures::{FutureExt as _, StreamExt, future::BoxFuture};
use providers::fake::FakeProvider;
use providers::questions::{AskHandler, AskReply, AskRequest};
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
        thread_id: "01JF0000000000000000000003".parse().unwrap(),
        permission_revision: 0,
        model_options: Default::default(),
        interaction_mode: Default::default(),
        permission_mode: Default::default(),
        cwd: "/w".into(),
        sandbox: Arc::new(Open),
        policy: sandbox::Policy::default(),
        model: "m".into(),
        resume: None,
        fork: None,
        instructions: "i".into(),
        mcp: McpConfig {
            servers: vec![],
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

#[derive(Debug)]
struct Answers;

impl AskHandler for Answers {
    fn ask(&self, _request: AskRequest) -> BoxFuture<'static, AskReply> {
        async {
            AskReply::Answered(vec![protocol::QuestionAnswer {
                question_id: "q".into(),
                values: vec!["yes".into()],
            }])
        }
        .boxed()
    }
}

#[tokio::test]
async fn a_scripted_ask_goes_to_the_prompts_handler_and_records_the_reply() {
    let fake = FakeProvider::new(protocol::Provider::Claude);
    let request = AskRequest {
        tool_use_id: "toolu_q".into(),
        questions: Vec::new(),
    };
    fake.script_ask(
        vec![ProviderEvent::Text("a".into())],
        request.clone(),
        vec![ProviderEvent::Completed],
    );
    fake.script_ask(Vec::new(), request, vec![ProviderEvent::Completed]);
    let mut session = fake.open(config("b1")).await.unwrap();
    let events: Vec<_> = session
        .send(Prompt {
            questions: Some(Arc::new(Answers)),
            ..Default::default()
        })
        .await
        .unwrap()
        .collect()
        .await;
    assert_eq!(
        events,
        [ProviderEvent::Text("a".into()), ProviderEvent::Completed]
    );
    let _: Vec<_> = session
        .send(Prompt::default())
        .await
        .unwrap()
        .collect()
        .await;
    assert_eq!(
        fake.asks(),
        [
            AskReply::Answered(vec![protocol::QuestionAnswer {
                question_id: "q".into(),
                values: vec!["yes".into()],
            }]),
            AskReply::Expired,
        ]
    );
}
