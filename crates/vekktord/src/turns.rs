use laravel::db;
use laravel::model::update;
use protocol::{Entity, TurnId};

use crate::changes;
use crate::commands::WRITE_ATTEMPTS;
use crate::models::{Turn, TurnStatus};
use crate::threads::{self, TurnEnd};
use crate::worktrees::stored_precision;

/// Claims the turn and fails it: no provider drives a turn yet.
pub async fn run(turn_id: TurnId) -> laravel::Result<()> {
    let claimed = db::transaction_with_attempts(WRITE_ATTEMPTS, async move |_tx| {
        let Some(mut turn) = Turn::find(turn_id.0).await? else {
            return Ok(None);
        };
        if turn.status != TurnStatus::Pending {
            return Ok(None);
        }
        update!(turn {
            status: TurnStatus::Running,
            started_at: Some(stored_precision(laravel::now().timestamp())),
        })
        .await?;
        changes::record(Entity::Turn((&turn).into())).await?;
        Ok(Some(turn))
    })
    .await?;
    match claimed {
        Some(turn) => threads::finish_turn(turn, failed("Failed to run provider.")).await,
        None => Ok(()),
    }
}

/// Finishes a pending or running turn as failed; a finished or missing turn is left alone.
pub async fn fail(turn_id: TurnId, message: &str) -> laravel::Result<()> {
    match Turn::find(turn_id.0).await? {
        Some(turn) => threads::finish_turn(turn, failed(message)).await,
        None => Ok(()),
    }
}

fn failed(message: &str) -> TurnEnd {
    TurnEnd::Failed {
        error: message.to_owned(),
        usage_resets_at: None,
        usage_limited: false,
    }
}
