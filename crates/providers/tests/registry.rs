use futures::StreamExt;
use providers::{
    McpConfig, Prompt, Provider, ProviderEvent, SessionConfig, SessionRegistry, fake::FakeProvider,
};
use std::{sync::Arc, time::Duration};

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
fn config(model: &str) -> SessionConfig {
    SessionConfig {
        thread_id: "01JF0000000000000000000003".parse().unwrap(),
        permission_revision: 0,
        model_options: Default::default(),
        interaction_mode: Default::default(),
        permission_mode: Default::default(),
        cwd: "/w".into(),
        sandbox: Arc::new(Open),
        policy: sandbox::Policy::default(),
        model: model.into(),
        resume: None,
        fork: None,
        instructions: "i".into(),
        mcp: McpConfig {
            servers: vec![],
            url: "http://127.0.0.1:1/mcp".into(),
            bearer: "b".into(),
        },
    }
}
fn prompt(text: &str) -> Prompt {
    Prompt {
        text: text.into(),
        ..Default::default()
    }
}

#[tokio::test(start_paused = true)]
async fn reuses_reopens_and_idles_out() {
    let fake = FakeProvider::new(protocol::Provider::Claude);
    let registry = SessionRegistry::default();
    let thread = protocol::ThreadId::new();
    drop(
        registry
            .session(thread, config("a"), fake.clone())
            .await
            .unwrap(),
    );
    drop(
        registry
            .session(thread, config("a"), fake.clone())
            .await
            .unwrap(),
    );
    assert_eq!(fake.opened().len(), 1, "same key reuses");
    drop(
        registry
            .session(thread, config("b"), fake.clone())
            .await
            .unwrap(),
    );
    assert_eq!(
        (fake.opened().len(), fake.closed()),
        (2, 1),
        "model change reopens"
    );
    tokio::time::sleep(Duration::from_secs(121)).await;
    tokio::task::yield_now().await;
    assert_eq!(fake.closed(), 2, "idle for two minutes closes");
}

#[tokio::test]
async fn a_leased_or_retired_session_is_not_reused() {
    let fake = FakeProvider::new(protocol::Provider::Claude);
    let registry = SessionRegistry::default();
    let thread = protocol::ThreadId::new();
    let held = registry
        .session(thread, config("a"), fake.clone())
        .await
        .unwrap(); // session 1, leased
    drop(
        registry
            .session(thread, config("a"), fake.clone())
            .await
            .unwrap(),
    ); // session 2, stored on drop
    assert_eq!(
        fake.opened().len(),
        2,
        "a turn still attached forces a new session"
    );
    drop(held);
    assert_eq!(
        fake.closed(),
        1,
        "the superseded session closes when its lease ends"
    );
    fake.retire_next();
    fake.script(vec![ProviderEvent::Completed]);
    let mut lease = registry
        .session(thread, config("a"), fake.clone())
        .await
        .unwrap();
    assert_eq!(fake.opened().len(), 2, "the stored session 2 is reused");
    let _: Vec<_> = lease.send(prompt("x")).await.unwrap().collect().await; // retire_next: session 2 is no longer reusable
    drop(lease);
    assert_eq!(
        fake.closed(),
        2,
        "a session that is no longer reusable closes instead of returning"
    );
    drop(
        registry
            .session(thread, config("a"), fake.clone())
            .await
            .unwrap(),
    );
    assert_eq!(
        fake.opened().len(),
        3,
        "a session that is no longer reusable is replaced"
    );
}

#[tokio::test]
async fn close_ends_a_stored_session_and_supersedes_a_leased_one() {
    let fake = FakeProvider::new(protocol::Provider::Claude);
    let registry = SessionRegistry::default();
    let (stored, leased) = (protocol::ThreadId::new(), protocol::ThreadId::new());
    drop(
        registry
            .session(stored, config("a"), fake.clone())
            .await
            .unwrap(),
    );
    registry.close(stored).await;
    assert_eq!(fake.closed(), 1, "a stored session closes at once");

    let held = registry
        .session(leased, config("a"), fake.clone())
        .await
        .unwrap();
    registry.close(leased).await;
    assert_eq!(fake.closed(), 1, "the leased session runs on");
    drop(held);
    assert_eq!(fake.closed(), 2, "and closes when its lease ends");
    drop(
        registry
            .session(leased, config("a"), fake.clone())
            .await
            .unwrap(),
    );
    assert_eq!(
        fake.opened().len(),
        3,
        "a closed thread opens a new session"
    );
}

#[tokio::test]
async fn close_all_ends_every_stored_session() {
    let fake = FakeProvider::new(protocol::Provider::Claude);
    let registry = SessionRegistry::default();
    for _ in 0..2 {
        drop(
            registry
                .session(protocol::ThreadId::new(), config("a"), fake.clone())
                .await
                .unwrap(),
        );
    }
    registry.close_all().await;
    assert_eq!(fake.closed(), 2);
}

#[tokio::test]
async fn fake_provider_scripts_interrupts_and_open_failures() {
    let fake = FakeProvider::new(protocol::Provider::Codex);
    assert_eq!(fake.kind(), protocol::Provider::Codex);
    fake.script_until_interrupt(
        vec![ProviderEvent::Text("working".into())],
        vec![ProviderEvent::Interrupted],
    );
    let mut session = fake.open(config("a")).await.unwrap();
    assert_eq!(session.process_group_id(), None);
    fake.set_process_group_id(Some(providers::ProcessIdentity {
        pgid: 4242,
        started: "t".into(),
    }));
    assert_eq!(
        session.process_group_id(),
        Some(providers::ProcessIdentity {
            pgid: 4242,
            started: "t".into()
        })
    );
    let mut events = session.send(prompt("x")).await.unwrap();
    assert_eq!(
        events.next().await,
        Some(ProviderEvent::Text("working".into()))
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), events.next())
            .await
            .is_err(),
        "held open until interrupt"
    );
    session.interrupt().await.unwrap();
    assert_eq!(
        events.collect::<Vec<_>>().await,
        [ProviderEvent::Interrupted]
    );
    assert_eq!(
        (
            fake.interrupts(),
            fake.sends()[0].text.as_str(),
            fake.opened()[0].model.as_str()
        ),
        (1, "x", "a")
    );
    fake.fail_open("sandbox refused");
    assert_eq!(
        fake.open(config("a")).await.err().unwrap().to_string(),
        "sandbox refused"
    );
}

#[tokio::test]
async fn permission_changes_reopen_the_session() {
    let fake = FakeProvider::new(protocol::Provider::Claude);
    let registry = SessionRegistry::default();
    let thread = protocol::ThreadId::new();
    drop(
        registry
            .session(thread, config("a"), fake.clone())
            .await
            .unwrap(),
    );
    let mut next = config("a");
    next.permission_mode = protocol::PermissionMode::Supervised;
    drop(registry.session(thread, next, fake.clone()).await.unwrap());
    assert_eq!(fake.opened().len(), 2);
    assert_eq!(fake.closed(), 1);
}
