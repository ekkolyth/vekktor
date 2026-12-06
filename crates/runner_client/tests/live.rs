//! Live smoke tests: one real one-line turn per provider through the daemon, and the
//! live change stream resuming after a mid-reply reconnect.
//! Ignored by default. Run with
//! `VEKKTOR_LIVE=1 cargo test -p runner_client --test live -- --ignored` after
//! `cargo build -p vktr -p vekktord`: a local runner runs the
//! workspace's own `<target dir>/<profile>/vktr` by absolute path, so `<VKTR_HOME>/bin/vekktord`
//! must point at the workspace build; set VEKKTOR_LIVE_SSH=<target> to run against an SSH
//! runner's installed `vktr` instead.
use std::panic::AssertUnwindSafe;
use std::time::Duration;

use futures::{FutureExt as _, StreamExt as _};
use gpui_kit::{AppContext as _, Entity, TestAppContext};
use runner_client::launcher::Launcher;
use runner_client::{ConnectionState, Runner, RunnerConfig, RunnerKind, StoreEvent, commands};

/// An ignored test run without the variable fails rather than passing without running,
/// since these turns use real provider accounts.
fn require_live() {
    assert!(
        std::env::var("VEKKTOR_LIVE").as_deref() == Ok("1"),
        "set VEKKTOR_LIVE=1 to run the live smoke tests"
    );
}

/// A real thread that ticks every second until the receiver drops. The test scheduler
/// panics when one park lasts 15 s with no timer or wake; every tick is a cross-thread
/// wake, so a cold `vktr launch`, a slow provider start, or a model's first token can take
/// longer than 15 s without tripping it. The scheduler also advances the test clock by the
/// real time spent parked, so the runner's ping timeout and backoff run in real time here.
fn ticker() -> futures::channel::mpsc::UnboundedReceiver<()> {
    let (tx, rx) = futures::channel::mpsc::unbounded();
    std::thread::spawn(move || {
        while tx.unbounded_send(()).is_ok() {
            std::thread::sleep(Duration::from_secs(1));
        }
    });
    rx
}

async fn wait_until(
    runner: &Entity<Runner>,
    cx: &mut TestAppContext,
    limit: Duration,
    mut done: impl FnMut(&Runner, &gpui_kit::App) -> bool,
) {
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
    let store = runner.read_with(cx, |r, _| r.store());
    let _subscription = cx.update(|cx| {
        let tx = tx.clone();
        cx.subscribe(&store, move |_, _: &StoreEvent, _| {
            let _ = tx.unbounded_send(());
        })
    });
    let mut ticks = ticker();
    let started = std::time::Instant::now();
    loop {
        if runner.read_with(cx, |r, cx| done(r, cx)) {
            return;
        }
        assert!(
            started.elapsed() < limit,
            "timed out after {limit:?}; state {:?}",
            runner.read_with(cx, |r, _| r.state())
        );
        futures::select! {
            _ = rx.next() => {}
            _ = ticks.next() => {}
        }
    }
}

async fn connect_live(cx: &mut TestAppContext) -> Entity<Runner> {
    cx.update(runner_client::init);
    cx.executor().allow_parking();
    let kind = match std::env::var("VEKKTOR_LIVE_SSH") {
        Ok(target) => RunnerKind::Ssh { target },
        Err(_) => RunnerKind::Local,
    };
    let config = RunnerConfig {
        id: ulid::Ulid::new(),
        name: "live".into(),
        kind,
    };
    let connector = match &config.kind {
        // The repo's `build.build-dir` puts this test binary outside the target dir, so find
        // `vktr` from the target dir itself. An absolute path keeps the login shell's PATH
        // (macOS path_helper) from swapping in another installed `vktr`.
        RunnerKind::Local => {
            let profile = if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            };
            let vktr = std::env::var_os("CARGO_TARGET_DIR")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| {
                    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target")
                })
                .join(profile)
                .join("vktr");
            assert!(
                vktr.exists(),
                "{} is missing: run `cargo build -p vktr -p vekktord` first",
                vktr.display()
            );
            Launcher::with_vktr(config.clone(), vktr.display().to_string())
        }
        RunnerKind::Ssh { .. } => Launcher::new(config.clone()),
    };
    let http = cx.update(|cx| cx.http_client());
    let runner = cx.new(|cx| Runner::new(config, connector, http, cx));
    runner.update(cx, |r, cx| r.connect(cx));
    wait_until(&runner, cx, Duration::from_secs(120), |r, _| {
        matches!(r.state(), ConnectionState::Connected)
    })
    .await;
    runner
}

async fn create_chat(
    runner: &Entity<Runner>,
    provider: protocol::Provider,
    model: &str,
    content: &str,
    cx: &mut TestAppContext,
) -> protocol::ThreadId {
    let thread_id = protocol::ThreadId::new();
    // A chat has no project, so the daemon ignores the worktree choice.
    let create = commands::CreateThreadCmd::new(
        thread_id,
        None,
        protocol::WorktreeChoice::New,
        provider,
        model.into(),
        content.into(),
        Vec::new(),
    );
    runner
        .update(cx, |r, cx| r.send(create, cx))
        .await
        .expect("create the chat thread");
    thread_id
}

async fn wait_for_end(
    runner: &Entity<Runner>,
    thread_id: protocol::ThreadId,
    cx: &mut TestAppContext,
) -> protocol::Turn {
    wait_until(runner, cx, Duration::from_secs(300), |r, cx| {
        r.store().read(cx).latest_turn(thread_id).is_some_and(|t| {
            matches!(
                t.status,
                protocol::TurnStatus::Completed
                    | protocol::TurnStatus::Failed
                    | protocol::TurnStatus::Interrupted
            )
        })
    })
    .await;
    runner.read_with(cx, |r, cx| {
        r.store().read(cx).latest_turn(thread_id).unwrap().clone()
    })
}

fn assistant_text(messages: &[protocol::Message]) -> Option<String> {
    messages
        .iter()
        .rev()
        .find(|m| m.role == protocol::Role::Assistant)
        .map(|m| m.content.clone())
}

async fn clean_up(
    runner: &Entity<Runner>,
    thread_id: protocol::ThreadId,
    cx: &mut TestAppContext,
) -> Result<(), runner_client::ClientError> {
    runner
        .update(cx, |r, cx| {
            r.send(
                commands::UpdateThreadCmd::new(thread_id, protocol::ThreadAction::Archive),
                cx,
            )
        })
        .await?;
    runner
        .update(cx, |r, cx| {
            r.send(commands::DeleteThread::new(thread_id), cx)
        })
        .await?;
    Ok(())
}

/// Deletes the thread whether the checks passed or not, so a failed run leaves no chat
/// behind on the runner, then reports the checks' panic if there was one.
async fn delete_after_checks(
    runner: &Entity<Runner>,
    thread_id: protocol::ThreadId,
    cx: &mut TestAppContext,
    checks: std::thread::Result<()>,
) {
    let cleaned = clean_up(runner, thread_id, cx).await;
    if let Err(panic) = checks {
        if let Err(error) = cleaned {
            eprintln!("failed to delete live thread {}: {error}", thread_id.0);
        }
        std::panic::resume_unwind(panic);
    }
    cleaned.expect("archive and delete the thread");
}

async fn one_line_turn(provider: protocol::Provider, model: &str, cx: &mut TestAppContext) {
    let runner = connect_live(cx).await;
    let thread_id = create_chat(
        &runner,
        provider,
        model,
        "Reply with exactly one word: pong",
        cx,
    )
    .await;
    let checks = AssertUnwindSafe(async {
        let turn = wait_for_end(&runner, thread_id, cx).await;
        assert_eq!(
            turn.status,
            protocol::TurnStatus::Completed,
            "turn error: {:?}",
            turn.error
        );
        runner
            .update(cx, |r, cx| r.load_older(thread_id, cx))
            .await
            .expect("load the transcript");
        let reply = runner.read_with(cx, |r, cx| {
            assistant_text(&r.store().read(cx).transcript(thread_id).unwrap().messages)
        });
        assert!(
            reply
                .as_deref()
                .is_some_and(|text| text.to_lowercase().contains("pong")),
            "reply: {reply:?}"
        );
    })
    .catch_unwind()
    .await;
    delete_after_checks(&runner, thread_id, cx, checks).await;
}

/// Frames from the real stream reach the store while the reply streams, and restarting the
/// connection mid-reply resumes after the last applied sequence without losing a change.
async fn stream_resumes_mid_turn(
    provider: protocol::Provider,
    model: &str,
    cx: &mut TestAppContext,
) {
    let runner = connect_live(cx).await;
    let thread_id = create_chat(
        &runner,
        provider,
        model,
        "Count from 1 to 60, one number per line, nothing else.",
        cx,
    )
    .await;
    let checks = AssertUnwindSafe(async {
        runner
            .update(cx, |r, cx| r.load_older(thread_id, cx))
            .await
            .expect("load page one so message changes land in the transcript");
        wait_until(&runner, cx, Duration::from_secs(120), |r, cx| {
            r.store().read(cx).transcript(thread_id).is_some_and(|t| {
                t.messages.iter().any(|m| {
                    m.role == protocol::Role::Assistant && m.streaming && !m.content.is_empty()
                })
            })
        })
        .await;
        let before = runner.read_with(cx, |r, cx| r.store().read(cx).sequence());
        // Replaces the connection task: the old stream drops mid-reply, the loop relaunches
        // (`vktr launch` adopts the running daemon) and reopens with `after=<before or later>`.
        runner.update(cx, |r, cx| r.connect(cx));
        let turn = wait_for_end(&runner, thread_id, cx).await;
        assert_eq!(
            turn.status,
            protocol::TurnStatus::Completed,
            "turn error: {:?}",
            turn.error
        );
        wait_until(&runner, cx, Duration::from_secs(30), |r, cx| {
            r.store()
                .read(cx)
                .transcript(thread_id)
                .is_some_and(|t| t.messages.iter().all(|m| !m.streaming))
        })
        .await;
        assert!(
            runner.read_with(cx, |r, cx| r.store().read(cx).sequence()) > before,
            "changes arrived after the restart"
        );

        let live = runner.read_with(cx, |r, cx| {
            assistant_text(&r.store().read(cx).transcript(thread_id).unwrap().messages)
        });
        let fresh = runner
            .update(cx, |r, cx| {
                r.send(
                    commands::GetMessages {
                        thread_id,
                        before: None,
                    },
                    cx,
                )
            })
            .await
            .expect("fetch a fresh page");
        assert_eq!(
            live,
            assistant_text(&fresh.messages),
            "the resumed stream delivered every change of the reply"
        );
    })
    .catch_unwind()
    .await;
    delete_after_checks(&runner, thread_id, cx, checks).await;
}

#[gpui_kit::test]
#[ignore = "live smoke test: VEKKTOR_LIVE=1 cargo test -p runner_client --test live -- --ignored"]
async fn claude_answers_one_line(cx: &mut TestAppContext) {
    require_live();
    one_line_turn(protocol::Provider::Claude, "claude-haiku-5-5", cx).await;
}

#[gpui_kit::test]
#[ignore = "live smoke test: VEKKTOR_LIVE=1 cargo test -p runner_client --test live -- --ignored"]
async fn codex_answers_one_line(cx: &mut TestAppContext) {
    require_live();
    one_line_turn(protocol::Provider::Codex, "gpt-6-luna", cx).await;
}

#[gpui_kit::test]
#[ignore = "live smoke test: VEKKTOR_LIVE=1 cargo test -p runner_client --test live -- --ignored"]
async fn stream_delivers_and_resumes_mid_turn(cx: &mut TestAppContext) {
    require_live();
    stream_resumes_mid_turn(protocol::Provider::Claude, "claude-haiku-5-5", cx).await;
}
