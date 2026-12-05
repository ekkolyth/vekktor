use laravel::db::Json as JsonColumn;
use laravel::http::{NoContent, Request};
use laravel::model::{create, update};
use laravel::routing::Params;
use laravel::str::Ulid;
use protocol::{CommandOnly, CreateProject, Entity, UpdateProject};

use crate::changes;
use crate::commands;
use crate::errors::ApiError;
use crate::http::input;
use crate::models::Project;
use crate::projects::{self, KEY_TAKEN};
use crate::worktrees::stored_precision;

fn live(project: Project) -> Result<Project, ApiError> {
    if project.removed_at.is_some() {
        Err(ApiError::not_found::<Project>())
    } else {
        Ok(project)
    }
}

pub async fn store(request: Request) -> laravel::Result<NoContent> {
    let input: CreateProject = input::body(&request)?;
    let key = projects::project_key(&input.key)?;
    let name = projects::project_name(&input.name)?;
    let setup_commands = projects::setup_commands(&input.setup_commands)?;
    let env_globs = projects::env_globs(&input.env_globs)?;
    let repository = projects::repository(&input.path).await?;

    commands::once(input.command_id, async move {
        // Every row, removed ones included: a key is fixed once created.
        if Project::first_where(Project::key.eq(key.as_str()))
            .await?
            .is_some()
        {
            return Err(ApiError::Conflict(KEY_TAKEN.to_owned()).into());
        }
        let project = create!(Project {
            key,
            name,
            path: repository.path,
            default_branch: Some(repository.default_branch),
            setup_commands: JsonColumn(setup_commands),
            env_globs: JsonColumn(env_globs),
        })
        .await?;
        changes::record(Entity::Project((&project).into())).await?;
        Ok(())
    })
    .await?;
    Ok(NoContent)
}

pub async fn update(Params(id): Params<Ulid>, request: Request) -> laravel::Result<NoContent> {
    live(Project::find_or_fail(id).await?)?;
    let input: UpdateProject = input::body(&request)?;
    let name = input
        .name
        .as_deref()
        .map(projects::project_name)
        .transpose()?;
    let setup_commands = input
        .setup_commands
        .as_deref()
        .map(projects::setup_commands)
        .transpose()?;
    let env_globs = input
        .env_globs
        .as_deref()
        .map(projects::env_globs)
        .transpose()?;

    commands::once(input.command_id, async move {
        // read again inside the transaction, so a removal or another update that landed since
        // the check above isn't overwritten
        let mut project = live(Project::find_or_fail(id).await?)?;
        let name = name.unwrap_or_else(|| project.name.clone());
        let setup_commands = setup_commands.unwrap_or_else(|| project.setup_commands.0.clone());
        let env_globs = env_globs.unwrap_or_else(|| project.env_globs.0.clone());
        update!(project {
            name,
            setup_commands: JsonColumn(setup_commands),
            env_globs: JsonColumn(env_globs)
        })
        .await?;
        changes::record(Entity::Project((&project).into())).await?;
        Ok(())
    })
    .await?;
    Ok(NoContent)
}

pub async fn destroy(Params(id): Params<Ulid>, request: Request) -> laravel::Result<NoContent> {
    let project = Project::find_or_fail(id).await?;
    let input: CommandOnly = input::body(&request)?;
    if project.removed_at.is_some() {
        return Ok(NoContent);
    }
    commands::once(input.command_id, async move {
        let mut project = Project::find_or_fail(id).await?;
        if project.removed_at.is_some() {
            return Ok(());
        }
        update!(project {
            removed_at: Some(stored_precision(laravel::now().timestamp()))
        })
        .await?;
        changes::record(Entity::Project((&project).into())).await?;
        Ok(())
    })
    .await?;
    Ok(NoContent)
}
