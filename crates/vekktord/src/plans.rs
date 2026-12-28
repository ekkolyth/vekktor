use crate::{
    changes, commands,
    errors::ApiError,
    models::{Thread, Turn, TurnStatus, Worktree},
    threads,
};
use laravel::db::Json;
use laravel::model::{create, update};
use laravel::str::Ulid;
use protocol::{
    Entity, ImplementPlan, InteractionMode, PlanStatus, ProposedPlan, SavePlan, TurnId,
};
use std::{io::Write, path::Path};

async fn set_status(id: TurnId, status: PlanStatus) -> laravel::Result<()> {
    let mut turn = Turn::find_or_fail(id.0).await?;
    let Some(mut plan) = turn.plan.clone() else {
        return Err(stale().into());
    };
    plan.0.status = status;
    update!(turn { plan: Some(plan) }).await?;
    changes::record(Entity::Turn((&turn).into())).await?;
    Ok(())
}

pub async fn finish(turn: &mut Turn, status: TurnStatus) -> laravel::Result<()> {
    let Some(mut plan) = turn.plan.clone() else {
        return Ok(());
    };
    if status != TurnStatus::Completed || plan.0.markdown.trim().is_empty() {
        plan.0.status = PlanStatus::Superseded;
    } else {
        let mut thread = Thread::find_or_fail(turn.thread_id).await?;
        if let Some(previous) = &thread.active_plan {
            set_status(previous.0.turn_id, PlanStatus::Superseded).await?;
        }
        plan.0.status = PlanStatus::Active;
        update!(thread {
            active_plan: Some(plan.clone())
        })
        .await?;
        changes::record(Entity::Thread((&thread).into())).await?;
    }
    update!(turn { plan: Some(plan) }).await?;
    Ok(())
}

fn stale() -> ApiError {
    ApiError::Conflict("This plan is no longer active.".into())
}

fn active(thread: &Thread, id: TurnId) -> Result<ProposedPlan, ApiError> {
    thread
        .active_plan
        .as_ref()
        .map(|p| p.0.clone())
        .filter(|p| p.turn_id == id && p.status == PlanStatus::Active)
        .ok_or_else(stale)
}

pub async fn implement(id: Ulid, input: ImplementPlan) -> laravel::Result<()> {
    commands::once(input.command_id, async move {
        let mut source = threads::live_thread(id).await?;
        let plan = active(&source, input.turn_id)?;
        if threads::active_turn(id).await?.is_some() {
            return Err(ApiError::TurnRunning("Wait for the reply to finish.".into()).into());
        }
        set_status(input.turn_id, PlanStatus::Completed).await?;
        update!(source { active_plan: None }).await?;
        changes::record(Entity::Thread((&source).into())).await?;
        let mut destination = if let Some(new_id) = input.new_thread_id {
            let now = crate::worktrees::stored_precision(laravel::now().timestamp());
            create!(Thread {
                id: new_id.0,
                project_id: source.project_id,
                worktree_id: source.worktree_id,
                title: source.title.as_str(),
                provider: source.provider,
                permission_mode: source.permission_mode,
                model: source.model.as_str(),
                model_options: source.model_options.clone(),
                created_at: now,
                last_message_at: now,
                read_at: Some(now),
            })
            .await?
        } else {
            update!(source {
                interaction_mode: Json(InteractionMode::Default)
            })
            .await?;
            source
        };
        let model = destination.model.clone();
        let prompt = format!("PLEASE IMPLEMENT THIS PLAN:\n\n{}", plan.markdown);
        threads::start_thread_turn(&mut destination, &prompt, &model, &[], None, false).await?;
        Ok(())
    })
    .await?;
    Ok(())
}

pub async fn save(id: Ulid, input: SavePlan) -> laravel::Result<()> {
    commands::once(input.command_id, async move {
        let thread = threads::live_thread(id).await?;
        let plan = active(&thread, input.turn_id)?;
        let missing = || ApiError::Invalid("This thread has no workspace.".into());
        let tree = Worktree::find_or_fail(thread.worktree_id.ok_or_else(missing)?).await?;
        let root = Path::new(tree.path.as_deref().ok_or_else(missing)?);
        if tree.removed_at.is_some() || platform::canonicalize(root)? != root {
            return Err(missing().into());
        }
        let path = root.join(format!("plan-{}.md", plan.turn_id.0));
        let mut file = std::fs::File::create_new(&path)
            .map_err(|_| ApiError::Conflict("Could not create a new plan file.".into()))?;
        file.write_all(plan.markdown.as_bytes())?;
        Ok(())
    })
    .await?;
    Ok(())
}
