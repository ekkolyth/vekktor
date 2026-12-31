use crate::{
    changes, commands,
    diagnostics::redact_values,
    errors::ApiError,
    models::{Approval, Provider, Turn, TurnStatus},
    secrets,
    threads::live_thread,
    worktrees::stored_precision,
};
use laravel::db::{self, Json};
use laravel::model::{create, update};
use laravel::str::Ulid;
use protocol::{AnswerApproval, ApprovalDecision, Entity};
use providers::questions::ApprovalRequest;

pub async fn open(
    thread_id: Ulid,
    turn_id: Ulid,
    request: &ApprovalRequest,
) -> laravel::Result<Ulid> {
    let values = secrets::redactions(thread_id).await?;
    let cut = |text: &str| redact_values(text, &values);
    db::transaction_with_attempts(commands::WRITE_ATTEMPTS, async |_tx| {
        let row = create!(Approval {
            thread_id,
            turn_id,
            tool_use_id: cut(&request.tool_use_id),
            subagent: request.subagent.as_deref().map(cut),
            kind: Json(request.kind),
            prompt: cut(&request.prompt),
            details: request.details.as_deref().map(cut),
            choices: Json(request.choices.clone()),
            created_at: stored_precision(laravel::now().timestamp()),
        })
        .await?;
        changes::record(Entity::Approval((&row).into())).await?;
        Ok(row.id)
    })
    .await
}

async fn close(
    mut row: Approval,
    decision: ApprovalDecision,
    feedback: Option<String>,
) -> laravel::Result<()> {
    update!(row {
        decision: Some(Json(decision)),
        feedback,
        answered_at: Some(stored_precision(laravel::now().timestamp())),
    })
    .await?;
    changes::record(Entity::Approval((&row).into())).await?;
    Ok(())
}

pub async fn answer(id: Ulid, input: AnswerApproval) -> laravel::Result<()> {
    commands::once(input.command_id, async move {
        let row = Approval::find(id)
            .await?
            .ok_or_else(ApiError::not_found::<Approval>)?;
        let thread = live_thread(row.thread_id).await?;
        let turn = Turn::find_or_fail(row.turn_id).await?;
        if row.answered_at.is_some()
            || turn.status != TurnStatus::Running
            || turn.interrupt_requested
            || !row.choices.0.contains(&input.decision)
            || (input.feedback.is_some()
                && (thread.provider != Provider::Claude
                    || input.decision != ApprovalDecision::Decline))
        {
            return Err(
                ApiError::Invalid("That approval choice is unavailable.".to_owned()).into(),
            );
        }
        let values = secrets::redactions(row.thread_id).await?;
        close(
            row,
            input.decision,
            input.feedback.map(|text| redact_values(&text, &values)),
        )
        .await
    })
    .await?;
    Ok(())
}

pub async fn cancel(turn_id: Ulid) -> laravel::Result<()> {
    for row in Approval::query()
        .filter(Approval::turn_id.eq(turn_id) & Approval::answered_at.is_null())
        .get()
        .await?
    {
        close(row, ApprovalDecision::Cancel, None).await?;
    }
    Ok(())
}
