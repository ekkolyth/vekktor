mod support;

use support::Client;

use app::codex_install;
use app::models::ProviderStatus;
use app::provider_status::refresh;
use app::usage::{UsageRead, claude_windows, codex_windows};
use laravel::http::client;
use laravel::process;
use laravel::testing::prelude::*;
use protocol::Provider;
use protocol::cli::{CodexActive, CodexInstallComplete, CodexLayout};

#[cfg_attr(
    windows,
    ignore = "needs the OS sandbox, which Windows does not have yet"
)]
#[laravel::test]
async fn refresh_records_sign_in_version_and_latest(_app: Application) -> laravel::Result<()> {
    // the probes run sandboxed, so the program is the sandbox and the CLI comes later
    let _processes = process::fake()
        .with("* claude --version", "2.1.30 (Claude Code)\n")
        .with(
            "* claude auth status --json",
            r#"{"loggedIn":true,"email":"ekko@example.com"}"#,
        )
        .with("* --version", "codex-cli 0.166.0\n")
        .with("* login status", process::result().exit_code(1));
    let _http = client::fake()
        .with("downloads.claude.ai/claude-code-releases/*", "2.1.31\n")
        .with(
            "registry.npmjs.org/@openai/codex/latest",
            serde_json::json!({ "version": "0.167.0" }),
        );

    refresh().await?;

    let claude = ProviderStatus::find("claude".to_owned()).await?.unwrap();
    assert_eq!(
        (
            claude.signed_in,
            claude.account.as_deref(),
            claude.version.as_deref(),
            claude.latest_version.as_deref()
        ),
        (
            true,
            Some("ekko@example.com"),
            Some("2.1.30"),
            Some("2.1.31")
        )
    );
    let codex = ProviderStatus::find("codex".to_owned()).await?.unwrap();
    assert!(!codex.signed_in && codex.account.is_none());
    assert_eq!(codex.latest_version.as_deref(), Some("0.167.0"));
    assert!(support::changes("provider_status").await.len() >= 2);
    Ok(())
}

fn sample(path: &str) -> serde_json::Value {
    serde_json::from_str(
        &std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(path))
            .unwrap(),
    )
    .unwrap()
}

#[laravel::test]
fn claude_usage_maps_session_and_weekly_windows() {
    let UsageRead::Windows(windows) = claude_windows(&sample(
        "../claude_agent_sdk/testdata/contracts/get-usage.json",
    )) else {
        panic!("windows")
    };
    let session = windows.iter().find(|w| w.id == "five_hour").unwrap();
    assert_eq!(
        (
            session.label.as_str(),
            session.used_percent,
            session.window_duration_mins
        ),
        ("Session", 19.0, Some(300))
    );
    assert_eq!(
        windows.iter().find(|w| w.id == "seven_day").unwrap().label,
        "Weekly"
    );
    let scoped = windows.iter().find(|w| w.id == "seven_day_fable").unwrap();
    assert_eq!(
        (scoped.label.as_str(), scoped.used_percent),
        ("Weekly · Fable", 28.0)
    );
    // spend and extra usage are both disabled in the sample
    assert!(windows.iter().all(|w| w.id != "monthly_spend"));
    assert!(matches!(
        claude_windows(&sample(
            "../claude_agent_sdk/testdata/contracts/get-usage-unavailable.json"
        )),
        UsageRead::Unsupported
    ));
}

#[laravel::test]
fn codex_usage_maps_primary_and_secondary() {
    let responses = sample("../codex_app_server/testdata/contracts/responses.json");
    let UsageRead::Windows(windows) = codex_windows(&responses["account/rateLimits/read"]) else {
        panic!("windows")
    };
    // the recorded primary window is a week long, so it reads as weekly, not session
    let primary = windows.iter().find(|w| w.id == "primary").unwrap();
    assert_eq!(
        (
            primary.label.as_str(),
            primary.used_percent,
            primary.window_duration_mins
        ),
        ("Weekly", 45.0, Some(10080))
    );
    assert!(primary.resets_at.is_some());
    assert_eq!(windows.len(), 1);

    let paid = serde_json::json!({ "rateLimits": {
        "limitId": "codex", "planType": "pro",
        "primary": { "usedPercent": 120.0, "resetsAt": 0 },
        "secondary": { "usedPercent": 10.0 },
        "individualLimit": { "remainingPercent": 70.0 }
    }});
    let UsageRead::Windows(windows) = codex_windows(&paid) else {
        panic!("windows")
    };
    let labels: Vec<(&str, &str, f64)> = windows
        .iter()
        .map(|w| (w.id.as_str(), w.label.as_str(), w.used_percent))
        .collect();
    assert_eq!(
        labels,
        [
            ("primary", "Session", 100.0),
            ("secondary", "Weekly", 10.0),
            ("individual", "Monthly credit limit", 30.0)
        ]
    );
    assert!(windows[0].resets_at.is_none());
}

#[laravel::test]
async fn requesting_usage_queues_a_read(app: Application) -> laravel::Result<()> {
    let queue = laravel::queue::fake();
    app.post("/api/providers/codex/usage")
        .client(&support::token().await)
        .json(&protocol::CommandOnly {
            command_id: support::command_id(),
        })
        .await
        .assert_no_content();
    queue.assert_pushed_where::<app::jobs::ReadUsage>(|job| job.provider == Provider::Codex);
    Ok(())
}

#[laravel::test]
async fn an_unknown_provider_is_not_found(app: Application) -> laravel::Result<()> {
    app.post("/api/providers/gemini/usage")
        .client(&support::token().await)
        .json(&protocol::CommandOnly {
            command_id: support::command_id(),
        })
        .await
        .assert_not_found()
        .assert_json(
            serde_json::json!({ "code": "not_found", "message": "That provider isn't available." }),
        );
    Ok(())
}

/// Lays out a managed install the way `vktr provider install codex` does.
fn managed(home: &std::path::Path, version: &str) {
    let layout = CodexLayout::new(home);
    std::fs::create_dir_all(layout.binary(version).parent().unwrap()).unwrap();
    std::fs::write(layout.binary(version), "#!/bin/sh\n").unwrap();
    let mut complete: CodexInstallComplete = serde_json::from_str(include_str!(
        "../../protocol/testdata/contracts/cli-codex-install-complete.json"
    ))
    .unwrap();
    complete.version = version.to_owned();
    std::fs::write(
        layout.complete_file(version),
        serde_json::to_string(&complete).unwrap(),
    )
    .unwrap();
    std::fs::write(
        layout.active_file(),
        serde_json::to_string(&CodexActive {
            version: version.to_owned(),
        })
        .unwrap(),
    )
    .unwrap();
}

#[laravel::test]
fn the_active_record_names_the_managed_binary() {
    let home = tempfile::tempdir().unwrap();
    assert_eq!(codex_install::executable(home.path()), None);
    managed(home.path(), codex_app_server::CODEX_VERSION);
    assert_eq!(
        codex_install::executable(home.path()),
        Some(home.path().join(format!(
            "tools/codex/{}/bin/codex",
            codex_app_server::CODEX_VERSION
        )))
    );
    assert_eq!(
        codex_install::installed_version(home.path()).as_deref(),
        Some(codex_app_server::CODEX_VERSION)
    );
}

#[laravel::test]
fn a_half_installed_version_does_not_count() {
    let home = tempfile::tempdir().unwrap();
    managed(home.path(), "0.1.0");
    std::fs::remove_file(CodexLayout::new(home.path()).complete_file("0.1.0")).unwrap();
    assert_eq!(codex_install::executable(home.path()), None);
}

#[laravel::test]
async fn the_upstream_check_runs_at_most_hourly(app: Application) -> laravel::Result<()> {
    let http = client::fake().with(
        "registry.npmjs.org/@openai/codex/latest",
        serde_json::json!({ "version": "9.9.9" }),
    );
    assert_eq!(codex_install::latest().await.as_deref(), Some("9.9.9"));
    assert_eq!(codex_install::latest().await.as_deref(), Some("9.9.9"));
    http.assert_sent_count(1);
    app.travel(laravel::time::ToSpan::minutes(61));
    codex_install::latest().await;
    http.assert_sent_count(2);
    Ok(())
}

#[laravel::test]
async fn a_failed_upstream_check_keeps_the_last_version(app: Application) -> laravel::Result<()> {
    let _http = client::fake().with(
        "registry.npmjs.org/@openai/codex/latest",
        client::sequence()
            .push(serde_json::json!({ "version": "9.9.9" }))
            .push(503),
    );
    assert_eq!(codex_install::latest().await.as_deref(), Some("9.9.9"));
    app.travel(laravel::time::ToSpan::minutes(61));
    assert_eq!(codex_install::latest().await.as_deref(), Some("9.9.9"));
    Ok(())
}

#[laravel::test]
async fn a_runner_without_codex_queues_the_pinned_install(
    _app: Application,
) -> laravel::Result<()> {
    let queue = laravel::queue::fake();
    let home = tempfile::tempdir()?;
    let _processes = process::fake();
    app::daemon::run(
        home.path(),
        std::path::Path::new("/opt/vekktor/vekktord"),
        std::future::ready(()),
    )
    .await?;
    let task = app::models::ProviderTask::query().first().await?.unwrap();
    assert_eq!(
        (task.provider, task.kind),
        (
            app::models::Provider::Codex,
            app::models::ProviderTaskKind::Update
        )
    );
    queue.assert_pushed::<app::jobs::UpdateProvider>();
    Ok(())
}

#[laravel::test]
async fn codex_installs_the_pinned_version_through_vktr(_app: Application) -> laravel::Result<()> {
    let queue = laravel::queue::fake();
    let _http = client::fake();
    let installed = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../protocol/testdata/contracts/cli-provider-installed.json"),
    )?;
    let processes = process::fake().with(
        "vktr provider install codex --version *",
        format!("installing\n{installed}"),
    );
    app::provider_tasks::start(
        Provider::Codex,
        protocol::ProviderTaskKind::Update,
        support::command_id(),
    )
    .await
    .expect("start");
    let task = app::models::ProviderTask::query().first().await?.unwrap();

    // a faked queue records dispatch_sync too, so stop faking before running the job inline
    drop(queue);

    app::jobs::UpdateProvider { task_id: task.id }
        .dispatch_sync()
        .await?;
    let task = finished(task.id).await?;

    processes.assert_ran(&format!(
        "vktr provider install codex --version {}",
        codex_app_server::CODEX_VERSION
    ));
    assert_eq!(task.status, app::models::ProviderTaskStatus::Completed);
    Ok(())
}

#[cfg_attr(
    windows,
    ignore = "needs the OS sandbox, which Windows does not have yet"
)]
#[laravel::test]
async fn a_failed_update_keeps_the_last_error_line(_app: Application) -> laravel::Result<()> {
    let queue = laravel::queue::fake();
    let _processes = process::fake().with(
        "vktr provider update claude",
        process::result()
            .error_output("Error: permission denied\nTry running claude doctor\n")
            .exit_code(1),
    );
    app::provider_tasks::start(
        Provider::Claude,
        protocol::ProviderTaskKind::Update,
        support::command_id(),
    )
    .await
    .expect("start");
    let task = app::models::ProviderTask::query().first().await?.unwrap();

    // a faked queue records dispatch_sync too, so stop faking before running the job inline
    drop(queue);

    app::jobs::UpdateProvider { task_id: task.id }
        .dispatch_sync()
        .await?;

    let task = finished(task.id).await?;
    assert_eq!(
        (task.status, task.error.as_deref()),
        (
            app::models::ProviderTaskStatus::Failed,
            Some("Error: permission denied")
        )
    );
    Ok(())
}

#[laravel::test]
async fn a_successful_exit_without_the_result_line_fails(_app: Application) -> laravel::Result<()> {
    let queue = laravel::queue::fake();
    let _processes = process::fake().with("vktr provider update claude", "updated\n");
    app::provider_tasks::start(
        Provider::Claude,
        protocol::ProviderTaskKind::Update,
        support::command_id(),
    )
    .await
    .expect("start");
    let task = app::models::ProviderTask::query().first().await?.unwrap();

    // a faked queue records dispatch_sync too, so stop faking before running the job inline
    drop(queue);

    app::jobs::UpdateProvider { task_id: task.id }
        .dispatch_sync()
        .await?;

    let task = finished(task.id).await?;
    assert_eq!(
        (task.status, task.error.as_deref()),
        (
            app::models::ProviderTaskStatus::Failed,
            Some("claude update failed")
        )
    );
    Ok(())
}

#[laravel::test]
async fn codex_status_carries_the_pinned_version(_app: Application) -> laravel::Result<()> {
    let _processes = process::fake();
    let _http = client::fake();

    refresh().await?;

    assert_eq!(
        ProviderStatus::find("codex".to_owned())
            .await?
            .unwrap()
            .pinned_version
            .as_deref(),
        Some(codex_app_server::CODEX_VERSION)
    );
    assert_eq!(
        ProviderStatus::find("claude".to_owned())
            .await?
            .unwrap()
            .pinned_version,
        None
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn recovery_releases_turns_held_by_an_interrupted_update(
    app: Application,
) -> laravel::Result<()> {
    let queue = laravel::queue::fake();
    let thread = protocol::ThreadId(laravel::str::Ulid::new());
    app.post("/api/threads")
        .client(&support::token().await)
        .json(&protocol::CreateThread {
            model_options: Default::default(),
            interaction_mode: Default::default(),
            permission_mode: Default::default(),
            command_id: support::command_id(),
            id: thread,
            project_id: None,
            worktree: protocol::WorktreeChoice::New,
            provider: Provider::Codex,
            model: "gpt-6.2-sol".into(),
            content: "hello".into(),
            attachment_ids: vec![],
        })
        .await
        .assert_no_content();
    app::provider_tasks::start(
        Provider::Codex,
        protocol::ProviderTaskKind::Update,
        support::command_id(),
    )
    .await
    .expect("start");
    let task = app::models::ProviderTask::query().first().await?.unwrap();
    app::provider_tasks::set(task.id, protocol::ProviderTaskStatus::Running, None, None).await?;
    let turn = app::models::Turn::query()
        .filter(app::models::Turn::thread_id.eq(thread.0))
        .first()
        .await?
        .unwrap();
    drop(queue);

    let queue = laravel::queue::fake().only::<app::jobs::RunTurn>();
    app::turns::recover().await?;

    assert_eq!(
        app::models::ProviderTask::find(task.id)
            .await?
            .unwrap()
            .status,
        app::models::ProviderTaskStatus::Failed
    );
    queue.assert_pushed_where::<app::jobs::RunTurn>(|job| job.turn_id.0 == turn.id);
    Ok(())
}

// a claimed turn writes the capability key into the runner home
#[laravel::test(app = support::in_temp_home)]
async fn turns_wait_for_their_providers_update(app: Application) -> laravel::Result<()> {
    let queue = laravel::queue::fake();
    let thread = protocol::ThreadId(laravel::str::Ulid::new());
    app.post("/api/threads")
        .client(&support::token().await)
        .json(&protocol::CreateThread {
            model_options: Default::default(),
            interaction_mode: Default::default(),
            permission_mode: Default::default(),
            command_id: support::command_id(),
            id: thread,
            project_id: None,
            worktree: protocol::WorktreeChoice::New,
            provider: Provider::Codex,
            model: "gpt-6.2-sol".into(),
            content: "hello".into(),
            attachment_ids: vec![],
        })
        .await
        .assert_no_content();
    app::provider_tasks::start(
        Provider::Codex,
        protocol::ProviderTaskKind::Update,
        support::command_id(),
    )
    .await
    .expect("start");
    let task = app::models::ProviderTask::query().first().await?.unwrap();
    app::provider_tasks::set(task.id, protocol::ProviderTaskStatus::Running, None, None).await?;
    let turn = app::models::Turn::query()
        .filter(app::models::Turn::thread_id.eq(thread.0))
        .first()
        .await?
        .unwrap();
    drop(queue);

    app::jobs::RunTurn {
        turn_id: protocol::TurnId(turn.id),
    }
    .dispatch_sync()
    .await?;
    assert_eq!(
        app::models::Turn::find(turn.id).await?.unwrap().status,
        app::models::TurnStatus::Pending
    );

    let queue = laravel::queue::fake().only::<app::jobs::RunTurn>();
    let _http = client::fake();
    let _processes = process::fake().with(
        "vktr provider install codex --version *",
        process::result()
            .error_output("Error: offline\n")
            .exit_code(1),
    );
    app::jobs::UpdateProvider { task_id: task.id }
        .dispatch_sync()
        .await?;
    finished(task.id).await?;
    queue.assert_pushed_where::<app::jobs::RunTurn>(|job| job.turn_id.0 == turn.id);
    Ok(())
}

#[laravel::test]
async fn a_task_canceled_before_it_starts_stays_canceled(_app: Application) -> laravel::Result<()> {
    let _queue = laravel::queue::fake();
    app::provider_tasks::start(
        Provider::Claude,
        protocol::ProviderTaskKind::Update,
        support::command_id(),
    )
    .await
    .expect("start");
    let task = app::models::ProviderTask::query().first().await?.unwrap();
    app::provider_tasks::cancel(task.id, support::command_id())
        .await
        .expect("cancel");

    let applied =
        app::provider_tasks::set(task.id, protocol::ProviderTaskStatus::Running, None, None)
            .await?;

    assert!(!applied, "a canceled task must not start");
    assert_eq!(
        app::models::ProviderTask::find(task.id)
            .await?
            .unwrap()
            .status,
        app::models::ProviderTaskStatus::Canceled
    );
    Ok(())
}

async fn running_claude_turn() -> laravel::Result<app::models::Turn> {
    use app::models::{Message, Role, Thread, Turn, TurnStatus};
    use laravel::model::create;
    let now = laravel::now().timestamp();
    let thread = create!(Thread {
        title: "Busy",
        provider: app::models::Provider::Claude,
        model: "claude-sonnet-5-5",
        created_at: now,
        last_message_at: now,
    })
    .await?;
    let message = create!(Message {
        thread_id: thread.id,
        role: Role::User,
        content: "hello",
        created_at: now,
    })
    .await?;
    create!(Turn {
        thread_id: thread.id,
        status: TurnStatus::Running,
        model: "claude-sonnet-5-5",
        user_message_id: message.id,
        created_at: now,
        started_at: Some(now),
    })
    .await
}

/// The task once the update stops running.
async fn finished(task_id: laravel::str::Ulid) -> laravel::Result<app::models::ProviderTask> {
    loop {
        let task = app::models::ProviderTask::find(task_id).await?.unwrap();
        if task.status != app::models::ProviderTaskStatus::Running {
            return Ok(task);
        }
        laravel::task::sleep(std::time::Duration::from_millis(100)).await;
    }
}

// the worker kills a job at its timeout, and a reply can run longer than any timeout
#[cfg_attr(
    windows,
    ignore = "needs the OS sandbox, which Windows does not have yet"
)]
#[laravel::test]
async fn an_update_waiting_on_a_running_reply_frees_the_queue(
    _app: Application,
) -> laravel::Result<()> {
    let queue = laravel::queue::fake();
    let _processes = process::fake().with(
        "vktr provider update claude",
        process::result()
            .error_output("Error: offline\n")
            .exit_code(1),
    );
    let mut turn = running_claude_turn().await?;
    app::provider_tasks::start(
        Provider::Claude,
        protocol::ProviderTaskKind::Update,
        support::command_id(),
    )
    .await
    .expect("start");
    let task = app::models::ProviderTask::query().first().await?.unwrap();
    drop(queue);

    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        app::jobs::UpdateProvider { task_id: task.id }.dispatch_sync(),
    )
    .await
    .expect("the job waited on the reply")?;
    assert_eq!(
        app::models::ProviderTask::find(task.id)
            .await?
            .unwrap()
            .status,
        app::models::ProviderTaskStatus::Running
    );

    laravel::model::update!(turn {
        status: app::models::TurnStatus::Completed
    })
    .await?;
    let task = tokio::time::timeout(std::time::Duration::from_secs(30), finished(task.id))
        .await
        .expect("the update ran once the reply ended")?;
    assert_eq!(
        (task.status, task.error.as_deref()),
        (
            app::models::ProviderTaskStatus::Failed,
            Some("Error: offline")
        )
    );
    Ok(())
}
