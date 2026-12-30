mod support;

use std::collections::HashSet;

use laravel::testing::prelude::*;
use protocol::{
    MessageId, PROTOCOL_HEADER, PROTOCOL_VERSION, PrLinkId, ProjectId, Provider, ProviderTaskId,
    QuestionId, QueuedMessageId, SecretId, ThreadAction, ThreadId, WorktreeId,
};
use runner_client::commands::*;

fn route<C: Command>(command: C) -> (axum::http::Method, String) {
    (C::METHOD, format!("/api{}", command.path()))
}

#[laravel::test]
async fn every_client_command_reaches_its_own_daemon_route(app: Application) {
    let thread_id = ThreadId::new();
    let project = ProjectId::new();
    let worktree = WorktreeId::new();
    let queued = QueuedMessageId::new();
    let question = QuestionId::new();
    let secret = SecretId::new();
    let task = ProviderTaskId::new();
    let provider = Provider::Codex;

    let routes = [
        route(PairWith {
            body: serde_json::from_value(support::sample("pair.json")).unwrap(),
        }),
        route(GetSnapshot),
        route(GetBranches { project }),
        route(GetMcp),
        route(McpLoginCmd {
            name: "docs".into(),
        }),
        route(ChangeMcpCmd {
            body: serde_json::from_value(support::sample("mcp-change.json")).unwrap(),
        }),
        route(CreateProjectCmd {
            body: serde_json::from_value(support::sample("create-project.json")).unwrap(),
        }),
        route(UpdateProjectCmd::new(project, None, None, None)),
        route(DeleteProject::new(project)),
        route(RemoveWorktree::new(worktree)),
        route(RetrySetup::new(worktree)),
        route(CreateThreadCmd {
            body: serde_json::from_value(support::sample("create-thread.json")).unwrap(),
        }),
        route(UpdateThreadCmd::new(thread_id, ThreadAction::Archive)),
        route(DeleteThread::new(thread_id)),
        route(GetMessages {
            thread_id,
            before: Some(MessageId::new()),
        }),
        route(ReadFile {
            thread_id,
            path: "src/main.rs".into(),
        }),
        route(SendMessage::new(
            thread_id,
            String::new(),
            String::new(),
            vec![],
        )),
        route(Terminal {
            thread_id,
            tab: 0,
            action: protocol::TerminalAction::Open,
        }),
        route(StopCanvas::new(thread_id)),
        route(Interrupt::new(thread_id)),
        route(StopBackground::new(thread_id)),
        route(FindFiles {
            thread_id,
            body: protocol::Search {
                query: "src".into(),
            },
        }),
        route(FindMessages {
            thread_id,
            body: protocol::Search { query: "x".into() },
        }),
        route(GetGit { thread_id }),
        route(DraftGit {
            thread_id,
            body: protocol::GitDraft {
                files: vec![],
                for_pr: true,
            },
        }),
        route(RunGit {
            thread_id,
            body: protocol::GitRequest {
                command_id: protocol::CommandId::new(),
                action: protocol::GitAction::Pull,
                branch: "topic".into(),
                confirm_default: false,
            },
        }),
        route(ReadDiff {
            thread_id,
            scope: "working",
            turn_id: None,
        }),
        route(SearchMessages(protocol::Search {
            query: "redirect".into(),
        })),
        route(ForkCmd(protocol::Fork {
            command_id: protocol::CommandId::new(),
            thread_id,
            message_id: MessageId::new(),
        })),
        route(RewindCmd {
            thread_id,
            body: protocol::Rewind {
                command_id: protocol::CommandId::new(),
                message_id: MessageId::new(),
                restore_files: false,
            },
        }),
        route(ImplementPlanCmd {
            thread_id,
            body: protocol::ImplementPlan {
                command_id: protocol::CommandId::new(),
                turn_id: protocol::TurnId::new(),
                new_thread_id: None,
            },
        }),
        route(SavePlanCmd {
            thread_id,
            body: protocol::SavePlan {
                command_id: protocol::CommandId::new(),
                turn_id: protocol::TurnId::new(),
            },
        }),
        route(UpdateQueuedCmd::new(queued, String::new(), String::new())),
        route(RemoveQueued::new(queued)),
        route(SendQueuedNow::new(queued)),
        route(SteerQueued::new(queued)),
        route(StartEditQueued::new(queued)),
        route(CancelEditQueued::new(queued)),
        route(AddPrLinkCmd::new(thread_id, String::new())),
        route(RemovePrLink::new(PrLinkId::new())),
        route(AnswerApprovalCmd::new(
            protocol::ApprovalId::new(),
            protocol::ApprovalDecision::Accept,
            None,
        )),
        route(AnswerQuestionCmd::new(question, vec![])),
        route(DismissQuestion::new(question)),
        route(ResumeQuestion::new(question)),
        route(AnswerSecretCmd::new(secret, Default::default())),
        route(DeclineSecret::new(secret)),
        route(SignOut::new(provider)),
        route(ProviderKey {
            provider,
            body: serde_json::from_value(support::sample("provider-api-key.json")).unwrap(),
        }),
        route(StartSignIn::new(provider)),
        route(StartUpdate::new(provider)),
        route(RefreshUsage::new(provider)),
        route(RespondProviderTaskCmd::new(task, String::new())),
        route(CancelProviderTask::new(task)),
    ];

    // a mismatched version reaches route middleware without running the handler
    let other = (PROTOCOL_VERSION + 1).to_string();
    let mut seen = HashSet::new();
    for (method, uri) in routes {
        let path = uri.split('?').next().unwrap();
        assert!(
            seen.insert((method.clone(), path.to_owned())),
            "duplicate {method} {path}"
        );
        let response = app
            .request(method.clone(), &uri)
            .header(PROTOCOL_HEADER, &other)
            .await;
        assert_eq!(response.status(), 409, "{method} {uri}");
    }
}

#[laravel::test(app = support::in_temp_home)]
async fn search_includes_archived_replies_but_skips_hidden_messages(
    _app: Application,
) -> laravel::Result<()> {
    use laravel::model::update;
    let seed = support::seed().await?;
    let mut thread = seed.thread;
    let mut reply = seed.assistant_message;
    update!(thread {
        archived_at: Some(laravel::now().timestamp())
    })
    .await?;
    assert_eq!(
        app::threads::search_messages("ORIGINAL path").await?,
        vec![ThreadId(thread.id)]
    );
    assert!(app::threads::search_messages("%").await?.is_empty());
    update!(reply { hidden: true }).await?;
    assert!(
        app::threads::search_messages("original path")
            .await?
            .is_empty()
    );
    Ok(())
}
