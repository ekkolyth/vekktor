mod support;

use support::Client;

use std::collections::BTreeMap;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use app::models::{QueuedMessage, Secret, SecretStatus, Thread, Turn, TurnStatus};
use app::secrets::Vault;
use laravel::queue;
use laravel::testing::prelude::*;
use protocol::{AnswerSecret, Provider, ThreadId, WorktreeChoice};

#[laravel::test]
fn the_vault_writes_private_files_and_revokes_them() {
    let home = tempfile::tempdir().unwrap();
    let vault = Vault::new(home.path().to_path_buf());
    let (thread, secret) = (laravel::str::Ulid::new(), laravel::str::Ulid::new());
    let values = BTreeMap::from([
        ("API_TOKEN".to_owned(), "s3cr3t-value".to_owned()),
        ("USER".to_owned(), "ekko".to_owned()),
    ]);

    let files = vault.write(thread, secret, &values).unwrap();

    assert_eq!(files[0].0, "API_TOKEN");
    assert_eq!(
        std::fs::read_to_string(&files[0].1).unwrap(),
        "s3cr3t-value"
    );
    #[cfg(unix)]
    {
        assert_eq!(
            std::fs::metadata(&files[0].1).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(vault.folder(thread))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }
    let mut seen = vault.redactions(thread).unwrap();
    seen.sort();
    assert_eq!(seen, ["ekko", "s3cr3t-value"]);

    vault.revoke(thread).unwrap();
    assert!(!vault.folder(thread).exists());
    assert!(vault.redactions(thread).unwrap().is_empty());
}

#[laravel::test]
fn the_vault_refuses_a_field_name_that_is_not_one_file_name() {
    let home = tempfile::tempdir().unwrap();
    let vault = Vault::new(home.path().to_path_buf());
    let (thread, secret) = (laravel::str::Ulid::new(), laravel::str::Ulid::new());

    for name in ["../escape", "a/b", "..", ""] {
        let values = BTreeMap::from([(name.to_owned(), "v".to_owned())]);
        let error = vault.write(thread, secret, &values).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{name:?}");
    }
    assert!(!home.path().join("secrets").join("escape").exists());
}

async fn pending_secret(app: &Application, token: &str) -> laravel::Result<(Thread, Secret)> {
    let id = ThreadId(laravel::str::Ulid::new());
    let body = protocol::CreateThread {
        command_id: support::command_id(),
        id,
        project_id: None,
        worktree: WorktreeChoice::New,
        provider: Provider::Claude,
        model: "claude-sonnet-5-5".into(),
        content: "deploy".into(),
        attachment_ids: vec![],
    };
    app.post("/api/threads")
        .client(token)
        .json(&body)
        .await
        .assert_no_content();
    let mut turn = Turn::query()
        .filter(Turn::thread_id.eq(id.0))
        .first()
        .await?
        .unwrap();
    laravel::model::update!(turn {
        status: TurnStatus::Running
    })
    .await?;
    app::secrets::request(
        id.0,
        serde_json::from_value(serde_json::json!({
            "label": "Fly token", "reason": "Deploy", "fields": [{ "name": "FLY_TOKEN", "label": "Token" }]
        }))?,
    )
    .await
    .expect("request");
    Ok((
        Thread::find(id.0).await?.unwrap(),
        Secret::query().first().await?.unwrap(),
    ))
}

#[laravel::test(app = support::in_temp_home)]
async fn an_answer_writes_files_and_tells_the_agent(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (thread, secret) = pending_secret(&app, &token).await?;

    let body = AnswerSecret {
        command_id: support::command_id(),
        values: [("FLY_TOKEN".to_owned(), "fo1_live".to_owned())].into(),
    };
    app.post(&format!("/api/secrets/{}/answer", secret.id))
        .client(&token)
        .json(&body)
        .await
        .assert_no_content();

    assert_eq!(
        Secret::find(secret.id).await?.unwrap().status,
        SecretStatus::Saved
    );
    // the sandbox only sees resolved paths, so that is what the agent is told
    let path = platform::canonicalize(&laravel::config().app.base_path)?
        .join("secrets")
        .join(thread.id.to_string())
        .join(secret.id.to_string())
        .join("FLY_TOKEN");
    assert_eq!(std::fs::read_to_string(&path)?, "fo1_live");
    // a reply is running, so the follow-up waits in the queue
    let queued = QueuedMessage::query().first().await?.unwrap();
    assert_eq!(
        queued.content,
        format!(
            "Saved \"Fly token\". Read it from these files, without printing it:\nFLY_TOKEN: {}",
            path.display()
        )
    );
    let rows = laravel::db::query!("SELECT payload FROM changes")
        .select()
        .await?;
    assert!(!format!("{rows:?}").contains("fo1_live"));

    app.post(&format!("/api/secrets/{}/answer", secret.id))
        .client(&token)
        .json(&body)
        .await
        .assert_status(409)
        .assert_json(
            serde_json::json!({ "code": "conflict", "message": "This request is no longer open." }),
        );
    Ok(())
}

#[laravel::test]
async fn an_answer_must_fill_exactly_the_fields(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (_thread, secret) = pending_secret(&app, &token).await?;
    let body = AnswerSecret {
        command_id: support::command_id(),
        values: [("OTHER".to_owned(), "x".to_owned())].into(),
    };
    app.post(&format!("/api/secrets/{}/answer", secret.id))
        .client(&token)
        .json(&body)
        .await
        .assert_unprocessable();
    Ok(())
}

#[laravel::test]
async fn declining_tells_the_agent_not_to_ask_again(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (_thread, secret) = pending_secret(&app, &token).await?;

    app.post(&format!("/api/secrets/{}/decline", secret.id))
        .client(&token)
        .json(&protocol::CommandOnly {
            command_id: support::command_id(),
        })
        .await
        .assert_no_content();

    assert_eq!(
        Secret::find(secret.id).await?.unwrap().status,
        SecretStatus::Declined
    );
    assert_eq!(
        QueuedMessage::query().first().await?.unwrap().content,
        "Declined \"Fly token\". Don't ask for it again in this thread unless I say so."
    );

    app.post(&format!("/api/secrets/{}/decline", secret.id))
        .client(&token)
        .json(&protocol::CommandOnly {
            command_id: support::command_id(),
        })
        .await
        .assert_status(409)
        .assert_json(
            serde_json::json!({ "code": "conflict", "message": "This request is no longer open." }),
        );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn an_oversized_answer_is_refused_without_echoing_it(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (thread, secret) = pending_secret(&app, &token).await?;
    let value = "x".repeat(65_537);
    let body = AnswerSecret {
        command_id: support::command_id(),
        values: [("FLY_TOKEN".to_owned(), value.clone())].into(),
    };

    let response = app
        .post(&format!("/api/secrets/{}/answer", secret.id))
        .client(&token)
        .json(&body)
        .await;

    response
        .assert_unprocessable()
        .assert_json(serde_json::json!({
            "code": "invalid",
            "message": "That's too large to send. Shorten it and try again."
        }));
    assert_eq!(
        Secret::find(secret.id).await?.unwrap().status,
        SecretStatus::Pending
    );
    assert!(
        !app::secrets::vault()
            .folder(thread.id)
            .join(secret.id.to_string())
            .exists()
    );
    Ok(())
}
