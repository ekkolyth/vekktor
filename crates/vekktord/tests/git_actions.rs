mod support;
use app::git_actions::execute;
use laravel::model::update;
use laravel::testing::prelude::*;
use protocol::{CommandId, GitAction, GitRequest};

#[laravel::test(app = support::in_temp_home)]
async fn commit_checks_branch_and_only_includes_selected_files(
    _app: Application,
) -> laravel::Result<()> {
    let cwd = support::git_repository().await;
    let seed = support::seed().await?;
    let mut tree = seed.worktree;
    let mut turn = seed.turn;
    let mut project = seed.project;
    update!(project {
        default_branch: Some("trunk".to_owned())
    })
    .await?;
    update!(tree {
        path: Some(cwd.to_string_lossy().into_owned())
    })
    .await?;
    update!(turn {
        status: app::models::TurnStatus::Completed
    })
    .await?;
    support::fixture_git(&cwd, &["config", "user.email", "test@vekktor.invalid"]).await;
    support::fixture_git(&cwd, &["config", "user.name", "Tester"]).await;
    std::fs::write(cwd.join("README.md"), "unrelated").unwrap();
    support::fixture_git(&cwd, &["add", "README.md"]).await;
    std::fs::write(cwd.join("new file"), "selected").unwrap();
    let mut input = GitRequest {
        command_id: CommandId::new(),
        branch: "trunk".into(),
        confirm_default: false,
        action: GitAction::Commit {
            files: vec!["new file".into()],
            message: "add selection".into(),
        },
    };
    let id = seed.thread.id;
    assert!(execute(id, input.clone()).await.is_err());
    input.confirm_default = true;
    execute(id, input.clone()).await?;
    execute(id, input).await?;
    assert_eq!(
        app::git::git(&cwd, &["show", "HEAD:README.md"])
            .await
            .unwrap(),
        "fixture"
    );
    assert_eq!(
        app::git::git(&cwd, &["show", ":README.md"]).await.unwrap(),
        "unrelated"
    );
    assert_eq!(
        app::git::git(&cwd, &["show", "HEAD:new file"])
            .await
            .unwrap(),
        "selected"
    );
    Ok(())
}
