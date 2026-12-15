mod support;

use app::commands;
use app::errors::ApiError;
use app::models::ChangeRow;
use laravel::testing::prelude::*;
use protocol::{Change, ChangeOp, CommandId, Entity, EntityKind, ErrorCode};

async fn change_for(kind: EntityKind, id: &str) -> Change {
    ChangeRow::query()
        .filter(ChangeRow::entity.eq(kind.as_str()) & ChangeRow::entity_id.eq(id))
        .latest(ChangeRow::sequence)
        .first()
        .await
        .expect("query")
        .unwrap_or_else(|| panic!("no change row for {} {id}", kind.as_str()))
        .to_protocol()
        .expect("decodes as protocol::Change")
}

#[laravel::test]
async fn every_change_row_decodes_and_matches_its_sample(_app: Application) -> laravel::Result<()> {
    use app::models::*;

    let seeded = support::seed().await?;
    let mut turn = seeded.turn.clone();
    laravel::model::update!(turn {
        process_identity: Some(laravel::db::Json(providers::ProcessIdentity {
            pgid: 4242,
            started: "start".to_owned(),
        }))
    })
    .await?;
    // every row read back from its table, so the enum, JSON and key columns are decoded too
    let turn = Turn::find_or_fail(turn.id).await?;
    assert_eq!(
        turn.process_identity
            .as_ref()
            .map(|identity| identity.0.pgid),
        Some(4242)
    );
    let provider_status = ProviderStatus::find(protocol::Provider::Claude.as_str().to_owned())
        .await?
        .expect("the claude status row");
    let expected: Vec<(&str, Entity)> = vec![
        (
            "change-project.json",
            Entity::Project((&Project::find_or_fail(seeded.project.id).await?).into()),
        ),
        (
            "change-worktree.json",
            Entity::Worktree((&Worktree::find_or_fail(seeded.worktree.id).await?).into()),
        ),
        (
            "change-thread.json",
            Entity::Thread((&Thread::find_or_fail(seeded.thread.id).await?).into()),
        ),
        ("change-turn.json", Entity::Turn((&turn).into())),
        (
            "change-message.json",
            Entity::Message((&Message::find_or_fail(seeded.assistant_message.id).await?).into()),
        ),
        (
            "change-tool-event.json",
            Entity::ToolEvent((&ToolEvent::find_or_fail(seeded.tool_event.id).await?).into()),
        ),
        (
            "change-task.json",
            Entity::Task((&Task::find_or_fail(seeded.task.id).await?).into()),
        ),
        (
            "change-queued-message.json",
            Entity::QueuedMessage(
                (&QueuedMessage::find_or_fail(seeded.queued_message.id).await?).into(),
            ),
        ),
        (
            "change-attachment.json",
            Entity::Attachment((&Attachment::find_or_fail(seeded.attachment.id).await?).into()),
        ),
        (
            "change-secret.json",
            Entity::Secret((&Secret::find_or_fail(seeded.secret.id).await?).into()),
        ),
        (
            "change-question.json",
            Entity::Question((&Question::find_or_fail(seeded.question.id).await?).into()),
        ),
        (
            "change-pr-link.json",
            Entity::PrLink((&PrLink::find_or_fail(seeded.pr_link.id).await?).into()),
        ),
        (
            "change-provider-status.json",
            Entity::ProviderStatus((&provider_status).try_into()?),
        ),
        (
            "change-provider-task.json",
            Entity::ProviderTask(
                (&ProviderTask::find_or_fail(seeded.provider_task.id).await?).into(),
            ),
        ),
    ];
    for (file, entity) in expected {
        let change = change_for(entity.kind(), &entity.id()).await;
        assert_eq!(change.op, ChangeOp::Upsert, "{file}");
        assert_eq!(
            change.row.as_ref(),
            Some(&entity),
            "{file}: payload differs from the stored row"
        );
        support::assert_same_shape(
            &serde_json::to_value(&change)?,
            &support::sample(file),
            file,
        );
    }
    Ok(())
}

#[laravel::test]
async fn a_delete_change_has_no_row(_app: Application) -> laravel::Result<()> {
    let seeded = support::seed().await?;
    let id = seeded.queued_message.id.to_string();
    let sequence = laravel::db::transaction(async |_tx| {
        app::changes::record_delete(EntityKind::QueuedMessage, &id).await
    })
    .await?;
    let change = change_for(EntityKind::QueuedMessage, &id).await;
    assert_eq!(change.sequence, sequence);
    assert_eq!(change.op, ChangeOp::Delete);
    assert_eq!(change.row, None);
    support::assert_same_shape(
        &serde_json::to_value(&change)?,
        &support::sample("change-delete.json"),
        "delete",
    );
    Ok(())
}

#[laravel::test]
async fn sequences_increase(_app: Application) -> laravel::Result<()> {
    let first = app::changes::record_delete(EntityKind::Thread, "a").await?;
    let second = app::changes::record_delete(EntityKind::Thread, "b").await?;
    assert!(second > first);
    Ok(())
}

#[laravel::test]
async fn a_replayed_command_id_does_nothing(_app: Application) -> laravel::Result<()> {
    let command_id = CommandId::new();
    let first = commands::once(command_id, async { Ok(1) }).await?;
    let second = commands::once(command_id, async { Ok(2) }).await?;
    assert_eq!(first, Some(1));
    assert_eq!(second, None);
    Ok(())
}

/// The receipt write opens the transaction, so the command holds the write lock before it
/// reads. That order prevents `SQLITE_BUSY_SNAPSHOT`, and this test is the
/// check for the race. Limit: `#[laravel::test]` can't run two daemons against one database.
#[laravel::test]
async fn a_command_writes_its_receipt_before_it_reads(_app: Application) -> laravel::Result<()> {
    let statements = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let recorded = statements.clone();
    laravel::db::listen(move |query| recorded.lock().expect("lock").push(query.sql.clone()));

    commands::once(CommandId::new(), async {
        ChangeRow::query().first().await.map(drop)
    })
    .await?;

    let statements = statements.lock().expect("lock").clone();
    let begin = statements
        .iter()
        .position(|sql| {
            sql.to_uppercase().starts_with("BEGIN") || sql.to_uppercase().starts_with("SAVEPOINT")
        })
        .unwrap_or_else(|| panic!("no transaction: {statements:?}"));
    let first = &statements[begin + 1];
    let first = first.to_lowercase();
    assert!(
        first.starts_with("insert") && first.contains("command_receipts"),
        "first statement: {first}"
    );
    Ok(())
}

#[laravel::test]
async fn a_failed_command_can_be_retried_with_the_same_id(
    _app: Application,
) -> laravel::Result<()> {
    let command_id = CommandId::new();
    let failed = commands::once(command_id, async {
        app::changes::record_delete(EntityKind::Thread, "rolled-back").await?;
        Err::<(), _>(ApiError::Conflict("busy".into()).into())
    })
    .await;
    assert!(failed.is_err());
    assert!(
        ChangeRow::query()
            .filter(ChangeRow::entity_id.eq("rolled-back"))
            .first()
            .await?
            .is_none(),
        "writes made inside the failed command roll back with its receipt"
    );
    assert_eq!(
        commands::once(command_id, async { Ok(()) }).await?,
        Some(())
    );
    Ok(())
}

#[test]
fn a_routed_model_gets_its_own_not_found_copy() {
    use app::errors::{NOT_FOUND_FALLBACK, NotFound, not_found_message};
    use app::models::{Project, QueuedMessage};
    use laravel::model::Model;

    assert_eq!(
        not_found_message(<Project as Model>::META.name),
        Project::NOT_FOUND
    );
    assert_eq!(
        not_found_message(<QueuedMessage as Model>::META.name),
        QueuedMessage::NOT_FOUND
    );
    assert_eq!(not_found_message("Unrouted"), NOT_FOUND_FALLBACK);
}

#[test]
fn api_errors_carry_their_status_and_code() {
    let cases = [
        (ApiError::NotFound("x".into()), 404, ErrorCode::NotFound),
        (ApiError::Invalid("x".into()), 422, ErrorCode::Invalid),
        (ApiError::Conflict("x".into()), 409, ErrorCode::Conflict),
        (
            ApiError::TurnRunning("x".into()),
            409,
            ErrorCode::TurnRunning,
        ),
        (
            ApiError::Unauthorized("x".into()),
            401,
            ErrorCode::Unauthorized,
        ),
        (
            ApiError::SetupNotReady("x".into()),
            409,
            ErrorCode::SetupNotReady,
        ),
        (
            ApiError::VersionMismatch("x".into()),
            409,
            ErrorCode::VersionMismatch,
        ),
    ];
    for (error, status, code) in cases {
        assert_eq!(error.code(), code);
        assert_eq!(error.to_command_error().message, "x");
        assert_eq!(laravel::Error::from(error).status(), status);
    }
}
