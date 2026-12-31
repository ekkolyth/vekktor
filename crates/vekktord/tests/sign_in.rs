mod support;

use support::Client;

use app::models::ProviderTask;
use laravel::queue;
use laravel::testing::prelude::*;
#[cfg(target_os = "linux")]
use protocol::{Provider, ProviderTaskKind};
use protocol::{ProviderTaskStatus, RespondProviderTask};

#[laravel::test]
async fn one_sign_in_or_update_at_a_time(app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let token = support::token().await;
    let start = || protocol::CommandOnly {
        command_id: support::command_id(),
    };

    app.post("/api/providers/claude/sign-in")
        .client(&token)
        .json(&start())
        .await
        .assert_no_content();
    app.post("/api/providers/claude/update")
        .client(&token)
        .json(&start())
        .await
        .assert_status(409)
        .assert_json(serde_json::json!({ "code": "conflict", "message": "Wait for the current sign-in or update to finish." }));

    let task = ProviderTask::query().first().await?.unwrap();
    assert_eq!(
        (task.provider, task.kind, task.status),
        (
            app::models::Provider::Claude,
            app::models::ProviderTaskKind::SignIn,
            app::models::ProviderTaskStatus::Pending
        )
    );
    queue.assert_pushed::<app::jobs::SignIn>();
    Ok(())
}

#[laravel::test]
async fn a_paste_is_single_use_and_bounded(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    app.post("/api/providers/claude/sign-in")
        .client(&token)
        .json(&protocol::CommandOnly {
            command_id: support::command_id(),
        })
        .await
        .assert_no_content();
    let task = ProviderTask::query().first().await?.unwrap();
    app::provider_tasks::set(
        task.id,
        ProviderTaskStatus::Waiting,
        Some("https://claude.ai/oauth/authorize?x=1".into()),
        None,
    )
    .await?;
    let respond = |response: &str| RespondProviderTask {
        command_id: support::command_id(),
        response: response.into(),
    };

    app.post(&format!("/api/provider-tasks/{}/respond", task.id))
        .client(&token)
        .json(&respond("   "))
        .await
        .assert_unprocessable()
        .assert_json(serde_json::json!({ "message": "Paste the code first." }));
    app.post(&format!("/api/provider-tasks/{}/respond", task.id))
        .client(&token)
        .json(&respond(&"x".repeat(4097)))
        .await
        .assert_unprocessable()
        .assert_json(serde_json::json!({ "message": "That paste is too long." }));
    app.post(&format!("/api/provider-tasks/{}/respond", task.id))
        .client(&token)
        .json(&respond(" code-123 "))
        .await
        .assert_no_content();

    assert_eq!(
        app::provider_tasks::take_response(task.id)
            .await?
            .as_deref(),
        Some("code-123")
    );
    assert_eq!(app::provider_tasks::take_response(task.id).await?, None);
    for (_, row) in support::changes("provider_task").await {
        assert!(!serde_json::to_string(&row).unwrap().contains("code-123"));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[laravel::test]
async fn claude_sign_in_reads_the_link_and_submits_the_code(
    _app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let _processes = laravel::process::fake();
    let _http = laravel::http::client::fake();
    // not under /tmp: the sign-in runs sandboxed, with a private /tmp
    let bin = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR"))?;
    let stub = bin.path().join("claude");
    std::fs::write(
        &stub,
        "#!/bin/sh\n[ \"$1 $2\" = \"auth login\" ] || exit 2\necho \"Browser didn't open? Use the URL below to sign in\"\necho \"https://claude.ai/oauth/authorize?state=stub \"\necho 'Paste code here if prompted'\nread code\n[ \"$code\" = good ] && { echo 'Login successful.'; exit 0; }\necho 'Error: invalid code' >&2; exit 1\n",
    )?;
    std::fs::set_permissions(&stub, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    app::provider_tasks::start(
        Provider::Claude,
        ProviderTaskKind::SignIn,
        support::command_id(),
    )
    .await
    .expect("start");
    let task = ProviderTask::query().first().await?.unwrap();
    let id = task.id;
    let paste = laravel::task::spawn(async move {
        loop {
            if ProviderTask::find(id).await?.unwrap().status
                == app::models::ProviderTaskStatus::Waiting
            {
                break;
            }
            laravel::task::sleep(laravel::time::ToSpan::milliseconds(50)).await;
        }
        app::provider_tasks::respond(
            id,
            RespondProviderTask {
                command_id: support::command_id(),
                response: "good".into(),
            },
        )
        .await
        .expect("respond");
        Ok::<(), laravel::Error>(())
    });

    app::sign_in::claude(task.id, &stub).await?;
    paste.await??;

    let task = ProviderTask::find(task.id).await?.unwrap();
    assert_eq!(task.status, app::models::ProviderTaskStatus::Completed);
    assert_eq!(
        task.url.as_deref(),
        Some("https://claude.ai/oauth/authorize?state=stub")
    );
    Ok(())
}

#[cfg(target_os = "linux")]
#[laravel::test]
async fn a_rejected_claude_code_keeps_the_cli_error(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    // not under /tmp: the sign-in runs sandboxed, with a private /tmp
    let bin = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR"))?;
    let stub = bin.path().join("claude");
    std::fs::write(
        &stub,
        "#!/bin/sh\necho \"https://claude.ai/oauth/authorize?state=stub \"\nread code\necho \"Error: invalid code $code\" >&2; exit 1\n",
    )?;
    std::fs::set_permissions(&stub, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    app::provider_tasks::start(
        Provider::Claude,
        ProviderTaskKind::SignIn,
        support::command_id(),
    )
    .await
    .expect("start");
    let id = ProviderTask::query().first().await?.unwrap().id;
    let paste = laravel::task::spawn(async move {
        while ProviderTask::find(id).await?.unwrap().status
            != app::models::ProviderTaskStatus::Waiting
        {
            laravel::task::sleep(laravel::time::ToSpan::milliseconds(50)).await;
        }
        app::provider_tasks::respond(
            id,
            RespondProviderTask {
                command_id: support::command_id(),
                response: "bad-code".into(),
            },
        )
        .await
        .expect("respond");
        Ok::<(), laravel::Error>(())
    });

    app::sign_in::claude(id, &stub).await?;
    paste.await??;

    let task = ProviderTask::find(id).await?.unwrap();
    assert_eq!(
        (task.status, task.error.as_deref()),
        (
            app::models::ProviderTaskStatus::Failed,
            Some("Error: invalid code [redacted]")
        )
    );
    Ok(())
}

#[laravel::test]
async fn a_waiting_sign_in_can_be_canceled(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    app.post("/api/providers/codex/sign-in")
        .client(&token)
        .json(&protocol::CommandOnly {
            command_id: support::command_id(),
        })
        .await
        .assert_no_content();
    let task = ProviderTask::query().first().await?.unwrap();
    app::provider_tasks::set(
        task.id,
        ProviderTaskStatus::Waiting,
        Some("https://auth.openai.com/oauth/authorize?x=1".into()),
        None,
    )
    .await?;
    let paste = RespondProviderTask {
        command_id: support::command_id(),
        response: "http://localhost:1455/auth/callback?code=c".into(),
    };
    app.post(&format!("/api/provider-tasks/{}/respond", task.id))
        .client(&token)
        .json(&paste)
        .await
        .assert_no_content();

    app.post(&format!("/api/provider-tasks/{}/cancel", task.id))
        .client(&token)
        .json(&protocol::CommandOnly {
            command_id: support::command_id(),
        })
        .await
        .assert_no_content();

    let canceled = ProviderTask::find(task.id).await?.unwrap();
    assert_eq!(
        (
            canceled.status,
            canceled.response.is_none(),
            canceled.completed_at.is_some()
        ),
        (app::models::ProviderTaskStatus::Canceled, true, true)
    );
    assert!(app::provider_tasks::is_canceled(task.id).await?);
    // the flow's own later update changes nothing
    app::provider_tasks::set(task.id, ProviderTaskStatus::Completed, None, None).await?;
    assert_eq!(
        ProviderTask::find(task.id).await?.unwrap().status,
        app::models::ProviderTaskStatus::Canceled
    );
    Ok(())
}

#[laravel::test]
async fn an_unknown_provider_task_is_ignored_and_a_malformed_id_is_not_found(
    app: Application,
) -> laravel::Result<()> {
    let token = support::token().await;
    let unknown = laravel::str::ulid();
    let paste = || RespondProviderTask {
        command_id: support::command_id(),
        response: "code-123".into(),
    };
    let only = || protocol::CommandOnly {
        command_id: support::command_id(),
    };

    // EkkoOS ignores a task id with no row
    app.post(&format!("/api/provider-tasks/{unknown}/respond"))
        .client(&token)
        .json(&paste())
        .await
        .assert_no_content();
    app.post(&format!("/api/provider-tasks/{unknown}/cancel"))
        .client(&token)
        .json(&only())
        .await
        .assert_no_content();
    assert!(ProviderTask::query().first().await?.is_none());

    for route in ["respond", "cancel"] {
        let response = app
            .post(&format!("/api/provider-tasks/not-a-ulid/{route}"))
            .client(&token);
        let response = if route == "respond" {
            response.json(&paste())
        } else {
            response.json(&only())
        };
        response.await.assert_not_found().assert_json(serde_json::json!({ "code": "not_found", "message": <ProviderTask as app::errors::NotFound>::NOT_FOUND }));
    }
    Ok(())
}

#[laravel::test]
async fn invalid_key_stays_out_of_tasks_and_errors(app: Application) -> laravel::Result<()> {
    let token = support::token().await;
    app.post("/api/providers/claude/api-key")
        .client(&token)
        .json(&protocol::ProviderApiKey {
            command_id: support::command_id(),
            api_key: "fake credential".into(),
        })
        .await
        .assert_status(422)
        .assert_json(serde_json::json!({"code":"invalid","message":"Enter a valid API key."}));
    assert!(ProviderTask::query().first().await?.is_none());
    Ok(())
}
