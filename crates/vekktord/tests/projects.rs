mod support;

use app::models::{ChangeRow, Project};
use app::projects::{KEY_LENGTH, KEY_TAKEN, LETTERS_ONLY, NOT_A_REPOSITORY};
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use protocol::{
    CommandError, CommandId, CommandOnly, CreateProject, EntityKind, ErrorCode, UpdateProject,
};

fn create_body(key: &str, path: &str) -> CreateProject {
    CreateProject {
        clone_url: None,
        command_id: CommandId::new(),
        key: key.into(),
        name: "  EkkoOS  ".into(),
        path: path.into(),
        setup_commands: vec!["bun install".into()],
        env_globs: vec![".env.local".into()],
    }
}

fn assert_error(response: &TestResponse, code: ErrorCode, message: &str) {
    let error: CommandError = serde_json::from_value(response.json()).expect("CommandError");
    assert_eq!(error.code, code);
    assert_eq!(error.message, message);
}

async fn project_changes(id: &str) -> usize {
    ChangeRow::query()
        .filter(ChangeRow::entity.eq(EntityKind::Project.as_str()) & ChangeRow::entity_id.eq(id))
        .get()
        .await
        .expect("query")
        .len()
}

async fn project_by_key(key: &str) -> protocol::Project {
    let project = Project::first_where(Project::key.eq(key))
        .await
        .expect("query")
        .expect("project created");
    (&project).into()
}

#[laravel::test(app = support::in_temp_home)]
async fn a_project_is_created_with_its_default_branch(app: Application) -> laravel::Result<()> {
    let repository = support::git_repository().await;
    let token = app::auth::issue_session("tests").await?;

    let response = app
        .post("/api/projects")
        .token(&token)
        .json(create_body("ekk", &repository.to_string_lossy()))
        .await;
    response.assert_no_content();
    let project = project_by_key("EKK").await;
    assert_eq!(project.key, "EKK");
    assert_eq!(project.name, "EkkoOS");
    assert_eq!(project.default_branch.as_deref(), Some("trunk"));
    assert_eq!(
        project.path,
        platform::canonicalize(&repository)?.to_string_lossy()
    );

    let change = ChangeRow::query()
        .latest(ChangeRow::sequence)
        .first()
        .await?
        .expect("change")
        .to_protocol()?;
    assert_eq!(change.row, Some(protocol::Entity::Project(project.clone())));
    support::assert_same_shape(
        &serde_json::to_value(&change)?,
        &support::sample("change-project.json"),
        "change",
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_replayed_create_returns_the_project_once(app: Application) -> laravel::Result<()> {
    let repository = support::git_repository().await;
    let token = app::auth::issue_session("tests").await?;
    let body = create_body("EKK", &repository.to_string_lossy());

    app.post("/api/projects")
        .token(&token)
        .json(&body)
        .await
        .assert_no_content();
    app.post("/api/projects")
        .token(&token)
        .json(&body)
        .await
        .assert_no_content();
    let project = project_by_key("EKK").await;
    assert_eq!(project_changes(&project.id.to_string()).await, 1);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn keys_are_checked(app: Application) -> laravel::Result<()> {
    let repository = support::git_repository().await;
    let path = repository.to_string_lossy().into_owned();
    let token = app::auth::issue_session("tests").await?;

    let digits = app
        .post("/api/projects")
        .token(&token)
        .json(create_body("EK1", &path))
        .await;
    digits.assert_unprocessable();
    assert_error(&digits, ErrorCode::Invalid, LETTERS_ONLY);

    let short = app
        .post("/api/projects")
        .token(&token)
        .json(create_body("E", &path))
        .await;
    assert_error(&short, ErrorCode::Invalid, KEY_LENGTH);
    let long = app
        .post("/api/projects")
        .token(&token)
        .json(create_body("EKKOOSVEKKT", &path))
        .await;
    assert_error(&long, ErrorCode::Invalid, KEY_LENGTH);
    app.post("/api/projects")
        .token(&token)
        .json(create_body("EKKOOSVEKK", &path))
        .await
        .assert_no_content();

    app.post("/api/projects")
        .token(&token)
        .json(create_body("EKK", &path))
        .await
        .assert_no_content();
    let taken = app
        .post("/api/projects")
        .token(&token)
        .json(create_body("ekk", &path))
        .await;
    taken.assert_conflict();
    assert_error(&taken, ErrorCode::Conflict, KEY_TAKEN);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_folder_that_is_not_a_repository_is_refused(app: Application) -> laravel::Result<()> {
    let folder = laravel::config().app.base_path.join("plain");
    std::fs::create_dir_all(&folder)?;
    let token = app::auth::issue_session("tests").await?;
    let response = app
        .post("/api/projects")
        .token(&token)
        .json(create_body("EKK", &folder.to_string_lossy()))
        .await;
    assert_error(&response, ErrorCode::Invalid, NOT_A_REPOSITORY);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_project_is_updated_and_removed(app: Application) -> laravel::Result<()> {
    let repository = support::git_repository().await;
    let token = app::auth::issue_session("tests").await?;
    app.post("/api/projects")
        .token(&token)
        .json(create_body("EKK", &repository.to_string_lossy()))
        .await
        .assert_no_content();
    let project = project_by_key("EKK").await;
    let uri = format!("/api/projects/{}", project.id);

    app.patch(&uri)
        .token(&token)
        .json(UpdateProject {
            command_id: CommandId::new(),
            name: None,
            setup_commands: Some(vec!["bun install".into(), "bun run build".into()]),
            env_globs: Some(vec![]),
        })
        .await
        .assert_no_content();
    let updated = project_by_key("EKK").await;
    assert_eq!(updated.name, "EkkoOS");
    assert_eq!(updated.setup_commands, vec!["bun install", "bun run build"]);
    assert!(updated.env_globs.is_empty());

    let blank = app
        .patch(&uri)
        .token(&token)
        .json(UpdateProject {
            command_id: CommandId::new(),
            name: None,
            setup_commands: Some(vec!["  ".into()]),
            env_globs: None,
        })
        .await;
    blank.assert_unprocessable();
    assert_error(
        &blank,
        ErrorCode::Invalid,
        app::projects::BLANK_SETUP_COMMAND,
    );
    assert_eq!(project_by_key("EKK").await, updated);

    app.delete(&uri)
        .token(&token)
        .json(CommandOnly {
            command_id: CommandId::new(),
        })
        .await
        .assert_no_content();
    assert!(
        Project::find_or_fail(project.id.0)
            .await?
            .removed_at
            .is_some()
    );
    assert!(
        app::http::handlers::snapshot::build()
            .await?
            .projects
            .is_empty()
    );
    let removed: protocol::Project = (&Project::find_or_fail(project.id.0).await?).into();
    assert_eq!(
        support::changes("project").await.last().unwrap().1,
        Some(protocol::Entity::Project(removed)),
        "the change row carries the removal time a later read returns"
    );

    let gone = app
        .patch(&uri)
        .token(&token)
        .json(UpdateProject {
            command_id: CommandId::new(),
            name: Some("x".into()),
            setup_commands: None,
            env_globs: None,
        })
        .await;
    gone.assert_not_found();
    assert_error(
        &gone,
        ErrorCode::NotFound,
        <Project as app::errors::NotFound>::NOT_FOUND,
    );

    // A removed project's key stays taken (EkkoOS keys are fixed once created).
    let again = app
        .post("/api/projects")
        .token(&token)
        .json(create_body("EKK", &repository.to_string_lossy()))
        .await;
    again.assert_conflict();
    assert_error(&again, ErrorCode::Conflict, KEY_TAKEN);
    assert_eq!(project_changes(&project.id.to_string()).await, 3);
    Ok(())
}

#[laravel::test]
async fn project_routes_need_a_session(app: Application) {
    app.post("/api/projects")
        .json(create_body("EKK", "/tmp"))
        .await
        .assert_unauthorized();
}

#[laravel::test(app = support::in_temp_home)]
async fn main_checkout_is_shared_and_protected_without_origin(
    app: Application,
) -> laravel::Result<()> {
    let repository = support::git_repository().await;
    support::fixture_git(&repository, &["remote", "remove", "origin"]).await;
    let token = app::auth::issue_session("tests").await?;
    app.post("/api/projects")
        .token(&token)
        .json(create_body("EKK", &repository.to_string_lossy()))
        .await
        .assert_no_content();
    let project = Project::first_where(Project::key.eq("EKK")).await?.unwrap();
    assert_eq!(project.default_branch.as_deref(), Some("trunk"));
    let branches = app
        .get(&format!("/api/projects/{}/branches", project.id))
        .token(&token)
        .await;
    assert_eq!(branches.json(), serde_json::json!(["trunk"]));
    let main = app::worktrees::main_checkout(&project).await?;
    assert!(main.is_main);
    assert_eq!(main.path.as_deref(), Some(project.path.as_str()));
    assert_eq!(main.setup_status, app::models::SetupStatus::Ready);
    assert_eq!(main.id, app::worktrees::main_checkout(&project).await?.id);
    assert!(app::worktrees::remove(main).await.is_err());
    assert!(repository.join("README.md").exists());
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_clone_never_overwrites_a_folder(app: Application) -> laravel::Result<()> {
    let folder = support::git_repository().await;
    let mut input = create_body("EKK", &folder.to_string_lossy());
    input.clone_url = Some("https://example.com/example.git".into());
    let token = app::auth::issue_session("tests").await?;
    app.post("/api/projects")
        .token(&token)
        .json(&input)
        .await
        .assert_unprocessable();
    assert!(folder.join("README.md").exists());
    Ok(())
}
