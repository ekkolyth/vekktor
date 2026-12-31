mod support;

use support::Client;

use app::models::{QueuedMessage, Secret, SecretStatus, SecretValue, Thread, Turn, TurnStatus};
use app::threads::TurnEnd;
use laravel::queue;
use laravel::str::Ulid;
use laravel::testing::prelude::*;
use protocol::{AnswerSecret, Provider, ThreadId, WorktreeChoice};

async fn pending_secret(app: &Application, token: &str) -> laravel::Result<(Thread, Secret)> {
    let id = ThreadId(laravel::str::Ulid::new());
    let body = protocol::CreateThread {
        model_options: Default::default(),
        interaction_mode: Default::default(),
        permission_mode: Default::default(),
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
        Secret::query()
            .filter(Secret::thread_id.eq(id.0))
            .first()
            .await?
            .unwrap(),
    ))
}

fn secrets_folder(thread_id: Ulid) -> std::path::PathBuf {
    app::secrets::folder(&app::git::runner_home(), thread_id)
}

fn is_empty_or_missing(folder: &std::path::Path) -> bool {
    std::fs::read_dir(folder).map_or(true, |mut entries| entries.next().is_none())
}

async fn answer(app: &Application, token: &str, secret: &Secret) {
    let body = AnswerSecret {
        command_id: support::command_id(),
        values: [("FLY_TOKEN".to_owned(), "fo1_live".to_owned())].into(),
    };
    app.post(&format!("/api/secrets/{}/answer", secret.id))
        .client(token)
        .json(&body)
        .await
        .assert_no_content();
}

async fn rows(secret_id: Ulid) -> laravel::Result<Vec<SecretValue>> {
    SecretValue::query()
        .filter(SecretValue::owner_id.eq(secret_id))
        .get()
        .await
}

/// A running thread whose reply ends, so the next message starts a turn.
async fn idle_thread(app: &Application, token: &str) -> laravel::Result<(Thread, Secret)> {
    let (thread, secret) = pending_secret(app, token).await?;
    let turn = app::threads::active_turn(thread.id).await?.unwrap();
    app::threads::finish_turn(turn, TurnEnd::Completed).await?;
    Ok((thread, secret))
}

#[laravel::test(app = support::in_temp_home)]
async fn a_saved_secret_writes_no_file(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (thread, secret) = pending_secret(&app, &token).await?;

    answer(&app, &token, &secret).await;

    assert_eq!(
        Secret::find(secret.id).await?.unwrap().status,
        SecretStatus::Saved
    );
    // a reply is running, so the follow-up waits in the queue
    let queued = QueuedMessage::query().first().await?.unwrap();
    let stored = rows(secret.id).await?;
    assert_eq!(stored.len(), 1);
    assert_eq!(
        (
            stored[0].thread_id,
            stored[0].field.as_str(),
            stored[0].value.as_str(),
            stored[0].turn_id,
            stored[0].queued_message_id,
        ),
        (thread.id, "FLY_TOKEN", "fo1_live", None, Some(queued.id))
    );
    assert!(is_empty_or_missing(&secrets_folder(thread.id)));
    assert_eq!(
        queued.content,
        format!(
            "Saved \"Fly token\". Call secret_file with these references, then read the file inside the command that needs it, without printing it:\nFLY_TOKEN: vekktor://{}/FLY_TOKEN",
            secret.id
        )
    );
    let changes = laravel::db::query!("SELECT payload FROM changes")
        .select()
        .await?;
    assert!(!format!("{changes:?}").contains("fo1_live"));

    let body = AnswerSecret {
        command_id: support::command_id(),
        values: [("FLY_TOKEN".to_owned(), "fo1_live".to_owned())].into(),
    };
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

#[laravel::test(app = support::in_temp_home)]
async fn a_value_is_usable_during_its_receiving_turn(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (thread, secret) = idle_thread(&app, &token).await?;

    answer(&app, &token, &secret).await;

    let turn = app::threads::active_turn(thread.id).await?.unwrap();
    assert_eq!(rows(secret.id).await?[0].turn_id, Some(turn.id));
    let path =
        app::secrets::secret_file(thread.id, &app::secrets::reference(secret.id, "FLY_TOKEN"))
            .await
            .expect("a file");
    assert_eq!(std::fs::read_to_string(path)?, "fo1_live");
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_queued_follow_up_binds_when_its_turn_starts(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (thread, secret) = pending_secret(&app, &token).await?;
    answer(&app, &token, &secret).await;
    let reference = app::secrets::reference(secret.id, "FLY_TOKEN");
    let queued_id = rows(secret.id).await?[0].queued_message_id.unwrap();

    assert_eq!(
        app::secrets::secret_file(thread.id, &reference).await,
        Err("That request isn't valid.".to_owned())
    );
    assert!(is_empty_or_missing(&secrets_folder(thread.id)));

    let turn_a = app::threads::active_turn(thread.id).await?.unwrap();
    app::threads::finish_turn(turn_a, TurnEnd::Completed).await?;

    let turn_b = app::threads::active_turn(thread.id).await?.unwrap();
    let stored = rows(secret.id).await?;
    assert_eq!(
        (stored[0].turn_id, stored[0].queued_message_id),
        (Some(turn_b.id), Some(queued_id))
    );
    let path = app::secrets::secret_file(thread.id, &reference)
        .await
        .expect("a file");
    assert_eq!(std::fs::read_to_string(path)?, "fo1_live");
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn removing_a_queued_follow_up_deletes_its_values(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (_thread, secret) = pending_secret(&app, &token).await?;
    answer(&app, &token, &secret).await;
    let queued = QueuedMessage::query().first().await?.unwrap();

    app::queued::remove(protocol::QueuedMessageId(queued.id), support::command_id()).await?;

    assert!(rows(secret.id).await?.is_empty());
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn rows_and_files_are_gone_after_the_turn_finishes(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let failed = TurnEnd::Failed {
        error: "boom".to_owned(),
        usage_resets_at: None,
        usage_limited: false,
    };
    for end in [TurnEnd::Completed, TurnEnd::Interrupted, failed] {
        let (thread, secret) = idle_thread(&app, &token).await?;
        answer(&app, &token, &secret).await;
        let turn = app::threads::active_turn(thread.id).await?.unwrap();
        let path =
            app::secrets::secret_file(thread.id, &app::secrets::reference(secret.id, "FLY_TOKEN"))
                .await
                .expect("a file");
        assert!(path.exists());

        app::threads::finish_turn(turn.clone(), end.clone()).await?;

        assert!(
            SecretValue::query()
                .filter(SecretValue::turn_id.eq(Some(turn.id)))
                .get()
                .await?
                .is_empty(),
            "{end:?}"
        );
        assert!(rows(secret.id).await?.is_empty(), "{end:?}");
        assert!(!path.exists(), "{end:?}");
        assert!(is_empty_or_missing(&secrets_folder(thread.id)), "{end:?}");
    }
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_turn_ended_inside_a_transaction_clears_its_files_when_that_commits(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (thread, secret) = idle_thread(&app, &token).await?;
    answer(&app, &token, &secret).await;
    let turn = app::threads::active_turn(thread.id).await?.unwrap();
    let path =
        app::secrets::secret_file(thread.id, &app::secrets::reference(secret.id, "FLY_TOKEN"))
            .await
            .expect("a file");

    laravel::db::transaction(async |_tx| {
        app::threads::finish_turn(turn, TurnEnd::Completed).await?;
        assert!(path.exists(), "the clear waits for the outer commit");
        Ok(())
    })
    .await?;

    assert!(!path.exists());
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn archiving_clears_the_files_when_the_outer_transaction_commits(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (thread, secret) = idle_thread(&app, &token).await?;
    answer(&app, &token, &secret).await;
    let path =
        app::secrets::secret_file(thread.id, &app::secrets::reference(secret.id, "FLY_TOKEN"))
            .await
            .expect("a file");

    laravel::db::transaction(async |_tx| {
        app::secrets::revoke_thread(thread.id).await?;
        assert!(path.exists(), "the clear waits for the outer commit");
        Ok(())
    })
    .await?;

    assert!(!path.exists());
    Ok(())
}

/// Documents SQLite's behavior only: `TRUNCATE` empties a log that holds deleted pages. The test
/// database runs inside one transaction that never commits, so `secrets::checkpoint_wal` can't
/// be observed through it, and nothing here proves the daemon calls it.
#[tokio::test]
async fn sqlite_truncate_checkpoint_empties_the_log() {
    use laravel::db::sqlx::{ConnectOptions as _, Connection as _, SqliteConnection, sqlite::*};
    let file =
        std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{}.sqlite", Ulid::new()));
    let mut connection: SqliteConnection = SqliteConnectOptions::new()
        .filename(&file)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .connect()
        .await
        .expect("connect");
    for statement in [
        "PRAGMA secure_delete = ON",
        "CREATE TABLE secret_values (value TEXT)",
        "INSERT INTO secret_values VALUES ('x')",
        "DELETE FROM secret_values",
    ] {
        laravel::db::sqlx::query(statement)
            .execute(&mut connection)
            .await
            .expect(statement);
    }
    let wal = file.with_extension("sqlite-wal");
    assert!(std::fs::metadata(&wal).expect("wal").len() > 0);

    laravel::db::sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
        .fetch_all(&mut connection)
        .await
        .expect("checkpoint");

    assert_eq!(std::fs::metadata(&wal).expect("wal").len(), 0);
    connection.close().await.expect("close");
}

#[laravel::test(app = support::in_temp_home)]
async fn a_later_turn_cannot_use_the_reference(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (thread, secret) = idle_thread(&app, &token).await?;
    answer(&app, &token, &secret).await;
    let reference = app::secrets::reference(secret.id, "FLY_TOKEN");
    let turn = app::threads::active_turn(thread.id).await?.unwrap();
    app::threads::finish_turn(turn, TurnEnd::Completed).await?;

    let mut thread = Thread::find(thread.id).await?.unwrap();
    let model = thread.model.clone();
    app::threads::send_thread_message(&mut thread, "next", &model, &[]).await?;

    assert_eq!(
        app::secrets::secret_file(thread.id, &reference).await,
        Err("That request isn't valid.".to_owned())
    );
    assert!(is_empty_or_missing(&secrets_folder(thread.id)));
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn starting_clears_every_secret_file(_app: Application) -> laravel::Result<()> {
    let home = app::git::runner_home();
    let threads = [Ulid::new(), Ulid::new()];
    for thread in threads {
        app::secrets::write_file(&home, thread, "FLY_TOKEN", "fo1_live")?;
    }

    app::secrets::clear_all_files(&home)?;

    for thread in threads {
        let folder = app::secrets::folder(&home, thread);
        assert!(folder.is_dir(), "the folder stays");
        assert!(is_empty_or_missing(&folder));
    }
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn starting_keeps_values_from_the_legacy_layout_redacted(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (thread, _) = idle_thread(&app, &token).await?;
    let home = app::git::runner_home();
    let legacy = app::secrets::folder(&home, thread.id).join(Ulid::new().to_string());
    std::fs::create_dir_all(&legacy)?;
    std::fs::write(legacy.join("FLY_TOKEN"), "fo1_legacy_value")?;
    std::fs::write(legacy.join("OTHER"), "second_legacy_value")?;
    // a folder that is no thread's, and one named for a thread that is gone
    let stray = home.join("secrets").join("not-a-thread").join("a");
    std::fs::create_dir_all(&stray)?;
    std::fs::write(stray.join("K"), "stray_value")?;
    let gone = Ulid::new();
    let gone_folder = app::secrets::folder(&home, gone).join(Ulid::new().to_string());
    std::fs::create_dir_all(&gone_folder)?;
    std::fs::write(gone_folder.join("K"), "gone_value")?;

    app::secrets::reset_files_at_start(&home).await?;
    // a second start finds nothing left and changes nothing
    app::secrets::reset_files_at_start(&home).await?;

    let mut values = app::secrets::redactions(thread.id).await?;
    values.sort();
    assert_eq!(values, ["fo1_legacy_value", "second_legacy_value"]);
    assert!(app::secrets::redactions(gone).await?.is_empty());
    assert!(is_empty_or_missing(&app::secrets::folder(&home, thread.id)));
    assert!(is_empty_or_missing(&app::secrets::folder(&home, gone)));
    Ok(())
}

#[laravel::test]
async fn secure_delete_is_on(_app: Application) -> laravel::Result<()> {
    let setting = laravel::db::query!("SELECT secure_delete FROM pragma_secure_delete")
        .scalar::<i64>()
        .await?;
    assert_eq!(setting, Some(1));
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
    assert!(rows(secret.id).await?.is_empty());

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
async fn declining_one_secret_keeps_the_files_of_an_answered_one_in_the_running_turn(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (thread, answered) = idle_thread(&app, &token).await?;
    answer(&app, &token, &answered).await;
    let path = app::secrets::secret_file(
        thread.id,
        &app::secrets::reference(answered.id, "FLY_TOKEN"),
    )
    .await
    .expect("a file");
    let open_id = app::secrets::request(
        thread.id,
        serde_json::from_value(serde_json::json!({
            "label": "Other token", "reason": "Deploy", "fields": [{ "name": "OTHER", "label": "Token" }]
        }))?,
    )
    .await
    .expect("request");

    app.post(&format!("/api/secrets/{open_id}/decline"))
        .client(&token)
        .json(&protocol::CommandOnly {
            command_id: support::command_id(),
        })
        .await
        .assert_no_content();

    assert!(
        path.exists(),
        "the answered secret's file stays for the running turn"
    );
    assert!(rows(open_id).await?.is_empty());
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
    assert!(rows(secret.id).await?.is_empty());
    assert!(is_empty_or_missing(&secrets_folder(thread.id)));
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn recovering_a_running_turn_at_start_keeps_legacy_values_redacted(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (thread, _) = pending_secret(&app, &token).await?;
    let home = app::git::runner_home();
    let legacy = app::secrets::folder(&home, thread.id).join(Ulid::new().to_string());
    std::fs::create_dir_all(&legacy)?;
    std::fs::write(legacy.join("FLY_TOKEN"), "fo1_legacy_value")?;

    app::daemon::start_up(&home).await?;

    assert_eq!(
        app::secrets::redactions(thread.id).await?,
        ["fo1_legacy_value"]
    );
    assert!(is_empty_or_missing(&app::secrets::folder(&home, thread.id)));
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn short_secrets_do_not_become_redaction_patterns(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (_, secret) = pending_secret(&app, &token).await?;
    for short in ["1", "us", "✓✓✓", "    "] {
        app.post(&format!("/api/secrets/{}/answer", secret.id))
            .client(&token)
            .json(&AnswerSecret {
                command_id: support::command_id(),
                values: [("FLY_TOKEN".to_owned(), short.to_owned())].into(),
            })
            .await
            .assert_unprocessable();
    }
    answer(&app, &token, &secret).await;
    Ok(())
}
