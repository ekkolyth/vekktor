mod support;

use support::Client;

use app::jobs::GenerateTitle;
use app::models::Thread;
use laravel::process;
use laravel::testing::prelude::*;
use protocol::{Provider, ThreadAction, ThreadId, UpdateThread, WorktreeChoice};

async fn thread(app: &Application) -> ThreadId {
    let id = ThreadId(laravel::str::Ulid::new());
    let body = protocol::CreateThread {
        model_options: Default::default(),
        interaction_mode: Default::default(),
        permission_mode: Default::default(),
        command_id: support::command_id(),
        id,
        project_id: None,
        worktree: WorktreeChoice::New,
        provider: Provider::Codex,
        model: "gpt-6.2-sol".into(),
        content: "the flaky ci job keeps timing out on main".into(),
        attachment_ids: vec![],
    };
    app.post("/api/threads")
        .client(&support::token().await)
        .json(&body)
        .await
        .assert_no_content();
    id
}

#[cfg_attr(
    windows,
    ignore = "needs the OS sandbox, which Windows does not have yet"
)]
#[laravel::test]
async fn the_first_turn_gets_a_generated_title(app: Application) -> laravel::Result<()> {
    let queue = laravel::queue::fake();
    let processes = process::fake().with("* claude --print *", "\"Fix flaky CI timeouts.\"\n");
    let id = thread(&app).await;

    // a faked queue records dispatch_sync too, so stop faking before running the job inline
    drop(queue);

    GenerateTitle {
        thread_id: id.0,
        message: "the flaky ci job keeps timing out on main".into(),
    }
    .dispatch_sync()
    .await?;

    // assert_ran compares the quoted command string exactly; compare the argument list instead.
    // The call runs sandboxed, so the CLI and its arguments end the sandbox's own.
    let claude = [
        "claude",
        "--print",
        "--model",
        "claude-sonnet-5-5",
        "--output-format",
        "text",
        "--no-session-persistence",
        "--strict-mcp-config",
        "--system-prompt",
        "Reply with only a short title, at most six words, for the coding request you are given. No quotes and no trailing punctuation.",
        "--tools",
        "",
        "--",
        "the flaky ci job keeps timing out on main",
    ];
    processes.assert_ran_where(|process| {
        let arguments = process.arguments();
        arguments.len() >= claude.len() && arguments[arguments.len() - claude.len()..] == claude
    });
    assert_eq!(
        Thread::find(id.0).await?.unwrap().title,
        "Fix flaky CI timeouts"
    );
    Ok(())
}

#[laravel::test]
async fn a_user_rename_wins(app: Application) -> laravel::Result<()> {
    let queue = laravel::queue::fake();
    let _processes = process::fake().with("* claude --print *", "Generated\n");
    let token = support::token().await;
    let id = thread(&app).await;
    app.patch(&format!("/api/threads/{}", id.0))
        .client(&token)
        .json(&UpdateThread {
            command_id: support::command_id(),
            action: ThreadAction::Rename("Mine".into()),
        })
        .await
        .assert_no_content();

    // a faked queue records dispatch_sync too, so stop faking before running the job inline
    drop(queue);

    GenerateTitle {
        thread_id: id.0,
        message: "x".into(),
    }
    .dispatch_sync()
    .await?;

    assert_eq!(Thread::find(id.0).await?.unwrap().title, "Mine");
    Ok(())
}

#[laravel::test]
async fn a_failed_title_run_leaves_the_title(app: Application) -> laravel::Result<()> {
    let queue = laravel::queue::fake();
    let _processes = process::fake().with(
        "* claude --print *",
        process::result().output("Generated\n").exit_code(1),
    );
    let id = thread(&app).await;
    let before = Thread::find(id.0).await?.unwrap().title;

    // a faked queue records dispatch_sync too, so stop faking before running the job inline
    drop(queue);

    GenerateTitle {
        thread_id: id.0,
        message: "x".into(),
    }
    .dispatch_sync()
    .await?;

    assert_eq!(Thread::find(id.0).await?.unwrap().title, before);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn claiming_the_first_turn_queues_a_title(app: Application) -> laravel::Result<()> {
    let queue = laravel::queue::fake().only::<GenerateTitle>();
    // RunTurn is not faked, so it runs on the sync queue against the fake provider
    let fake = providers::fake::FakeProvider::new(protocol::Provider::Claude);
    fake.script(vec![providers::ProviderEvent::Completed]);
    app.swap(app::providers_runtime::ProviderFactory::new(
        fake.clone(),
        fake,
    ));
    let id = thread(&app).await;
    queue.assert_pushed_where::<GenerateTitle>(|job| job.thread_id == id.0);
    Ok(())
}
