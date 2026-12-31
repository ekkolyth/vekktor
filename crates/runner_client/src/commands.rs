//! One struct per daemon route. Path parameters are `#[serde(skip)]` and the body is
//! `#[serde(flatten)]`, so a serialized command is exactly its `protocol` body. Write
//! routes ignore their response (`IgnoredAny`): state arrives through the change log.

use std::collections::BTreeMap;

use http_client::Url;
use http_client::http::Method;
use protocol::{
    AddPrLink, AnswerQuestion, AnswerSecret, AttachmentId, CommandId, CommandOnly, CreateProject,
    CreateThread, FileContent, MessageId, MessagePage, Pair, PairResponse, PrLinkId, ProjectId,
    Provider, ProviderTaskId, QuestionAnswer, QuestionId, QueuedMessageId, RespondProviderTask,
    SecretId, Snapshot, ThreadAction, ThreadId, UpdateProject, UpdateQueued, UpdateThread,
    WorktreeChoice, WorktreeId,
};
use serde::{
    Serialize,
    de::{DeserializeOwned, IgnoredAny},
};

/// Paths are relative to `Endpoint::base_url()`.
pub trait Command: Serialize {
    type Response: DeserializeOwned;
    const METHOD: Method;
    fn path(&self) -> String;
}

fn command_only() -> CommandOnly {
    CommandOnly {
        command_id: CommandId::new(),
    }
}

#[derive(Serialize)]
pub struct GetSnapshot;

impl Command for GetSnapshot {
    type Response = Snapshot;
    const METHOD: Method = Method::GET;
    fn path(&self) -> String {
        "/snapshot".into()
    }
}

#[derive(Serialize)]
pub struct GetMessages {
    #[serde(skip)]
    pub thread_id: ThreadId,
    #[serde(skip)]
    pub before: Option<MessageId>,
}

impl Command for GetMessages {
    type Response = MessagePage;
    const METHOD: Method = Method::GET;
    fn path(&self) -> String {
        match self.before {
            Some(before) => format!("/threads/{}/messages?before={}", self.thread_id.0, before.0),
            None => format!("/threads/{}/messages", self.thread_id.0),
        }
    }
}

#[derive(Serialize)]
pub struct ReadFile {
    #[serde(skip)]
    pub thread_id: ThreadId,
    #[serde(skip)]
    pub path: String,
}

impl Command for ReadFile {
    type Response = FileContent;
    const METHOD: Method = Method::GET;
    fn path(&self) -> String {
        let mut url = Url::parse("http://runner/").expect("static base url");
        url.query_pairs_mut().append_pair("path", &self.path);
        format!(
            "/threads/{}/file?{}",
            self.thread_id.0,
            url.query().unwrap_or_default()
        )
    }
}

#[derive(Serialize)]
pub struct PairWith {
    #[serde(flatten)]
    pub body: Pair,
}

impl Command for PairWith {
    type Response = PairResponse;
    const METHOD: Method = Method::POST;
    fn path(&self) -> String {
        "/pair".into()
    }
}

/// A write route whose body is only its `CommandOnly` id.
macro_rules! command_only_route {
    ($name:ident, $id:ident: $id_type:ty, $method:ident, $path:expr) => {
        #[derive(Serialize)]
        pub struct $name {
            #[serde(skip)]
            pub $id: $id_type,
            #[serde(flatten)]
            pub body: CommandOnly,
        }

        impl $name {
            pub fn new($id: $id_type) -> Self {
                Self {
                    $id,
                    body: command_only(),
                }
            }
        }

        impl Command for $name {
            type Response = IgnoredAny;
            const METHOD: Method = Method::$method;
            fn path(&self) -> String {
                let render: fn(&$id_type) -> String = $path;
                render(&self.$id)
            }
        }
    };
}

command_only_route!(StopCanvas,thread_id:ThreadId,POST,|id|format!("/threads/{}/canvas/stop",id.0));
command_only_route!(Interrupt, thread_id: ThreadId, POST, |id| format!(
    "/threads/{}/interrupt",
    id.0
));
command_only_route!(StopBackground, thread_id: ThreadId, POST, |id| format!(
    "/threads/{}/background/stop",
    id.0
));
command_only_route!(DeleteThread, thread_id: ThreadId, DELETE, |id| format!(
    "/threads/{}",
    id.0
));
command_only_route!(RemoveQueued, queued_id: QueuedMessageId, DELETE, |id| {
    format!("/queued/{}", id.0)
});
command_only_route!(SendQueuedNow, queued_id: QueuedMessageId, POST, |id| {
    format!("/queued/{}/send-now", id.0)
});
command_only_route!(SteerQueued, queued_id: QueuedMessageId, POST, |id| {
    format!("/queued/{}/steer", id.0)
});
command_only_route!(StartEditQueued, queued_id: QueuedMessageId, POST, |id| {
    format!("/queued/{}/edit", id.0)
});
command_only_route!(CancelEditQueued, queued_id: QueuedMessageId, POST, |id| {
    format!("/queued/{}/edit/cancel", id.0)
});
command_only_route!(DeleteProject, project_id: ProjectId, DELETE, |id| format!(
    "/projects/{}",
    id.0
));
command_only_route!(RemoveWorktree, worktree_id: WorktreeId, DELETE, |id| {
    format!("/worktrees/{}", id.0)
});
command_only_route!(RetrySetup, worktree_id: WorktreeId, POST, |id| format!(
    "/worktrees/{}/setup",
    id.0
));
command_only_route!(DeclineSecret, secret_id: SecretId, POST, |id| format!(
    "/secrets/{}/decline",
    id.0
));
command_only_route!(DismissQuestion, question_id: QuestionId, POST, |id| {
    format!("/questions/{}/dismiss", id.0)
});
command_only_route!(ResumeQuestion, question_id: QuestionId, POST, |id| {
    format!("/questions/{}/resume", id.0)
});
#[derive(Serialize)]
pub struct ProviderKey {
    #[serde(skip)]
    pub provider: Provider,
    #[serde(flatten)]
    pub body: protocol::ProviderApiKey,
}

impl Command for ProviderKey {
    type Response = IgnoredAny;
    const METHOD: Method = Method::POST;
    fn path(&self) -> String {
        format!("/providers/{}/api-key", self.provider.as_str())
    }
}

command_only_route!(SignOut, provider: Provider, POST, |provider| format!(
    "/providers/{}/sign-out",
    provider.as_str()
));
command_only_route!(StartSignIn, provider: Provider, POST, |provider| format!(
    "/providers/{}/sign-in",
    provider.as_str()
));
command_only_route!(StartUpdate, provider: Provider, POST, |provider| format!(
    "/providers/{}/update",
    provider.as_str()
));
command_only_route!(RefreshUsage, provider: Provider, POST, |provider| format!(
    "/providers/{}/usage",
    provider.as_str()
));
command_only_route!(CancelProviderTask, task_id: ProviderTaskId, POST, |id| {
    format!("/provider-tasks/{}/cancel", id.0)
});
command_only_route!(RemovePrLink, pr_link_id: PrLinkId, DELETE, |id| format!(
    "/pr-links/{}",
    id.0
));

#[derive(Serialize)]
pub struct AddPrLinkCmd {
    #[serde(skip)]
    pub thread_id: ThreadId,
    #[serde(flatten)]
    pub body: AddPrLink,
}

impl AddPrLinkCmd {
    pub fn new(thread_id: ThreadId, url: String) -> Self {
        Self {
            thread_id,
            body: AddPrLink {
                command_id: CommandId::new(),
                url,
            },
        }
    }
}

impl Command for AddPrLinkCmd {
    type Response = IgnoredAny;
    const METHOD: Method = Method::POST;
    fn path(&self) -> String {
        format!("/threads/{}/pr-links", self.thread_id.0)
    }
}

#[derive(Serialize)]
pub struct CreateThreadCmd {
    #[serde(flatten)]
    pub body: CreateThread,
}

impl CreateThreadCmd {
    pub fn new(
        id: ThreadId,
        project_id: Option<ProjectId>,
        worktree: WorktreeChoice,
        provider: Provider,
        model: String,
        content: String,
        attachment_ids: Vec<AttachmentId>,
    ) -> Self {
        Self {
            body: CreateThread {
                model_options: Default::default(),
                interaction_mode: Default::default(),
                permission_mode: Default::default(),
                command_id: CommandId::new(),
                id,
                project_id,
                worktree,
                provider,
                model,
                content,
                attachment_ids,
            },
        }
    }
}

impl Command for CreateThreadCmd {
    type Response = IgnoredAny;
    const METHOD: Method = Method::POST;
    fn path(&self) -> String {
        "/threads".into()
    }
}

#[derive(Serialize)]
pub struct SendMessage {
    #[serde(skip)]
    pub thread_id: ThreadId,
    #[serde(flatten)]
    pub body: protocol::SendMessage,
}

impl SendMessage {
    pub fn new(
        thread_id: ThreadId,
        content: String,
        model: String,
        attachment_ids: Vec<AttachmentId>,
    ) -> Self {
        Self {
            thread_id,
            body: protocol::SendMessage {
                model_options: Default::default(),
                command_id: CommandId::new(),
                content,
                model,
                attachment_ids,
            },
        }
    }
}

impl Command for SendMessage {
    type Response = IgnoredAny;
    const METHOD: Method = Method::POST;
    fn path(&self) -> String {
        format!("/threads/{}/messages", self.thread_id.0)
    }
}

#[derive(Serialize)]
pub struct ImplementPlanCmd {
    #[serde(skip)]
    pub thread_id: ThreadId,
    #[serde(flatten)]
    pub body: protocol::ImplementPlan,
}
impl Command for ImplementPlanCmd {
    type Response = IgnoredAny;
    const METHOD: Method = Method::POST;
    fn path(&self) -> String {
        format!("/threads/{}/implement-plan", self.thread_id.0)
    }
}

#[derive(Serialize)]
pub struct SavePlanCmd {
    #[serde(skip)]
    pub thread_id: ThreadId,
    #[serde(flatten)]
    pub body: protocol::SavePlan,
}
impl Command for SavePlanCmd {
    type Response = IgnoredAny;
    const METHOD: Method = Method::POST;
    fn path(&self) -> String {
        format!("/threads/{}/save-plan", self.thread_id.0)
    }
}

#[derive(Serialize)]
pub struct UpdateThreadCmd {
    #[serde(skip)]
    pub thread_id: ThreadId,
    #[serde(flatten)]
    pub body: UpdateThread,
}

impl UpdateThreadCmd {
    pub fn new(thread_id: ThreadId, action: ThreadAction) -> Self {
        Self {
            thread_id,
            body: UpdateThread {
                command_id: CommandId::new(),
                action,
            },
        }
    }
}

impl Command for UpdateThreadCmd {
    type Response = IgnoredAny;
    const METHOD: Method = Method::PATCH;
    fn path(&self) -> String {
        format!("/threads/{}", self.thread_id.0)
    }
}

#[derive(Serialize)]
pub struct UpdateQueuedCmd {
    #[serde(skip)]
    pub queued_id: QueuedMessageId,
    #[serde(flatten)]
    pub body: UpdateQueued,
}

impl UpdateQueuedCmd {
    pub fn new(queued_id: QueuedMessageId, content: String, model: String) -> Self {
        Self {
            queued_id,
            body: UpdateQueued {
                model_options: Default::default(),
                command_id: CommandId::new(),
                content,
                model,
            },
        }
    }
}

impl Command for UpdateQueuedCmd {
    type Response = IgnoredAny;
    const METHOD: Method = Method::PATCH;
    fn path(&self) -> String {
        format!("/queued/{}", self.queued_id.0)
    }
}

#[derive(Serialize)]
pub struct CreateProjectCmd {
    #[serde(flatten)]
    pub body: CreateProject,
}

impl CreateProjectCmd {
    pub fn new(
        key: String,
        name: String,
        path: String,
        setup_commands: Vec<String>,
        env_globs: Vec<String>,
    ) -> Self {
        Self {
            body: CreateProject {
                clone_url: None,
                command_id: CommandId::new(),
                key,
                name,
                path,
                setup_commands,
                env_globs,
            },
        }
    }
}

impl Command for CreateProjectCmd {
    type Response = IgnoredAny;
    const METHOD: Method = Method::POST;
    fn path(&self) -> String {
        "/projects".into()
    }
}

#[derive(Serialize)]
pub struct UpdateProjectCmd {
    #[serde(skip)]
    pub project_id: ProjectId,
    #[serde(flatten)]
    pub body: UpdateProject,
}

impl UpdateProjectCmd {
    pub fn new(
        project_id: ProjectId,
        name: Option<String>,
        setup_commands: Option<Vec<String>>,
        env_globs: Option<Vec<String>>,
    ) -> Self {
        Self {
            project_id,
            body: UpdateProject {
                command_id: CommandId::new(),
                name,
                setup_commands,
                env_globs,
            },
        }
    }
}

impl Command for UpdateProjectCmd {
    type Response = IgnoredAny;
    const METHOD: Method = Method::PATCH;
    fn path(&self) -> String {
        format!("/projects/{}", self.project_id.0)
    }
}

#[derive(Serialize)]
pub struct AnswerSecretCmd {
    #[serde(skip)]
    pub secret_id: SecretId,
    #[serde(flatten)]
    pub body: AnswerSecret,
}

impl AnswerSecretCmd {
    pub fn new(secret_id: SecretId, values: BTreeMap<String, String>) -> Self {
        Self {
            secret_id,
            body: AnswerSecret {
                command_id: CommandId::new(),
                values,
            },
        }
    }
}

impl Command for AnswerSecretCmd {
    type Response = IgnoredAny;
    const METHOD: Method = Method::POST;
    fn path(&self) -> String {
        format!("/secrets/{}/answer", self.secret_id.0)
    }
}

#[derive(Serialize)]
pub struct AnswerApprovalCmd {
    #[serde(skip)]
    pub approval_id: protocol::ApprovalId,
    #[serde(flatten)]
    pub body: protocol::AnswerApproval,
}

impl AnswerApprovalCmd {
    pub fn new(
        approval_id: protocol::ApprovalId,
        decision: protocol::ApprovalDecision,
        feedback: Option<String>,
    ) -> Self {
        Self {
            approval_id,
            body: protocol::AnswerApproval {
                command_id: CommandId::new(),
                decision,
                feedback,
            },
        }
    }
}

impl Command for AnswerApprovalCmd {
    type Response = IgnoredAny;
    const METHOD: Method = Method::POST;
    fn path(&self) -> String {
        format!("/approvals/{}/answer", self.approval_id.0)
    }
}

#[derive(Serialize)]
pub struct AnswerQuestionCmd {
    #[serde(skip)]
    pub question_id: QuestionId,
    #[serde(flatten)]
    pub body: AnswerQuestion,
}

impl AnswerQuestionCmd {
    pub fn new(question_id: QuestionId, answers: Vec<QuestionAnswer>) -> Self {
        Self {
            question_id,
            body: AnswerQuestion {
                command_id: CommandId::new(),
                answers,
            },
        }
    }
}

impl Command for AnswerQuestionCmd {
    type Response = IgnoredAny;
    const METHOD: Method = Method::POST;
    fn path(&self) -> String {
        format!("/questions/{}/answer", self.question_id.0)
    }
}

#[derive(Serialize)]
pub struct RespondProviderTaskCmd {
    #[serde(skip)]
    pub task_id: ProviderTaskId,
    #[serde(flatten)]
    pub body: RespondProviderTask,
}

impl RespondProviderTaskCmd {
    pub fn new(task_id: ProviderTaskId, response: String) -> Self {
        Self {
            task_id,
            body: RespondProviderTask {
                command_id: CommandId::new(),
                response,
            },
        }
    }
}

impl Command for RespondProviderTaskCmd {
    type Response = IgnoredAny;
    const METHOD: Method = Method::POST;
    fn path(&self) -> String {
        format!("/provider-tasks/{}/respond", self.task_id.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{sample, sample_value};

    #[test]
    fn read_file_encodes_the_path_in_the_query() {
        let thread_id = protocol::ThreadId(ulid::Ulid::nil());
        let command = ReadFile {
            thread_id,
            path: "src/a b#?.rs".into(),
        };
        assert_eq!(ReadFile::METHOD, Method::GET);
        assert_eq!(
            command.path(),
            format!("/threads/{}/file?path=src%2Fa+b%23%3F.rs", thread_id.0)
        );
    }

    #[test]
    fn every_read_model_sample_decodes() {
        let _: protocol::Snapshot = sample("snapshot.json");
        let _: protocol::MessagePage = sample("message-page.json");
        let _: protocol::CommandError = sample("command-error.json");
        let _: protocol::FileContent = sample("file-content.json");
        let _: protocol::PairResponse = sample("pair-response.json");
        let _: protocol::StreamFrame = sample("stream-frame-change.json");
        let _: protocol::StreamFrame = sample("stream-frame-snapshot-required.json");
        let mut changes = 0;
        for entry in std::fs::read_dir(crate::test_support::contracts_dir()).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            if name.starts_with("change-") && name.ends_with(".json") {
                let _: protocol::Change = sample(&name);
                changes += 1;
            }
        }
        assert!(changes > 0, "no change-*.json samples found");
    }

    /// The fields the client reads are present in the samples, so a renamed field fails
    /// here instead of silently decoding as empty.
    #[test]
    fn snapshot_and_first_page_carry_the_approved_additions() {
        let snapshot = sample_value("snapshot.json");
        assert!(snapshot["turns"].is_array(), "snapshot.json has no turns");
        assert!(
            snapshot["providers"]
                .as_array()
                .unwrap()
                .iter()
                .all(|provider| provider.get("pinned_version").is_some())
        );
        for field in ["open_questions", "pr_links", "queued_attachments"] {
            assert!(snapshot[field].is_array(), "snapshot.json has no {field}");
        }
        let page = sample_value("message-page.json");
        for field in ["checklist", "checklist_tasks", "checklist_agent_runs"] {
            assert!(
                page.get(field).is_some(),
                "message-page.json has no {field}"
            );
        }
        for field in ["questions", "turns"] {
            assert!(page[field].is_array(), "message-page.json has no {field}");
        }
    }

    /// The client produces request bodies, so it is the producer side for them: each
    /// command struct (path ids skipped, body flattened) must serialize to exactly the
    /// frozen sample the daemon's tests parse. A wrong `#[serde(flatten)]` or a missing
    /// `#[serde(skip)]` on any struct fails here.
    #[test]
    fn request_bodies_match_their_samples() {
        let thread_id = protocol::ThreadId(ulid::Ulid::nil());
        let id = ulid::Ulid::nil();
        fn check<C: Command>(name: &str, command: &C) {
            assert_eq!(
                serde_json::to_value(command).unwrap(),
                sample_value(name),
                "{name}: the client command does not serialize to its sample"
            );
        }
        check(
            "send-message.json",
            &SendMessage {
                thread_id,
                body: sample("send-message.json"),
            },
        );
        check(
            "command-only.json",
            &Interrupt {
                thread_id,
                body: sample("command-only.json"),
            },
        );
        check(
            "create-thread.json",
            &CreateThreadCmd {
                body: sample("create-thread.json"),
            },
        );
        check(
            "create-thread-existing-worktree.json",
            &CreateThreadCmd {
                body: sample("create-thread-existing-worktree.json"),
            },
        );
        for name in [
            "update-thread-archive.json",
            "update-thread-rename.json",
            "update-thread-snooze.json",
        ] {
            check(
                name,
                &UpdateThreadCmd {
                    thread_id,
                    body: sample(name),
                },
            );
        }
        check(
            "update-queued.json",
            &UpdateQueuedCmd {
                queued_id: protocol::QueuedMessageId(id),
                body: sample("update-queued.json"),
            },
        );
        check(
            "create-project.json",
            &CreateProjectCmd {
                body: sample("create-project.json"),
            },
        );
        check(
            "update-project.json",
            &UpdateProjectCmd {
                project_id: protocol::ProjectId(id),
                body: sample("update-project.json"),
            },
        );
        check(
            "answer-secret.json",
            &AnswerSecretCmd {
                secret_id: protocol::SecretId(id),
                body: sample("answer-secret.json"),
            },
        );
        check(
            "answer-question.json",
            &AnswerQuestionCmd {
                question_id: protocol::QuestionId(id),
                body: sample("answer-question.json"),
            },
        );
        check(
            "respond-provider-task.json",
            &RespondProviderTaskCmd {
                task_id: protocol::ProviderTaskId(id),
                body: sample("respond-provider-task.json"),
            },
        );
        check(
            "add-pr-link.json",
            &AddPrLinkCmd {
                thread_id,
                body: sample("add-pr-link.json"),
            },
        );
        check(
            "pair.json",
            &PairWith {
                body: sample("pair.json"),
            },
        );
        // Every route whose body is `CommandOnly`.
        let only = || -> protocol::CommandOnly { sample("command-only.json") };
        check(
            "command-only.json",
            &DeleteThread {
                thread_id,
                body: only(),
            },
        );
        check(
            "command-only.json",
            &RemoveQueued {
                queued_id: protocol::QueuedMessageId(id),
                body: only(),
            },
        );
        check(
            "command-only.json",
            &SendQueuedNow {
                queued_id: protocol::QueuedMessageId(id),
                body: only(),
            },
        );
        check(
            "command-only.json",
            &SteerQueued {
                queued_id: protocol::QueuedMessageId(id),
                body: only(),
            },
        );
        check(
            "command-only.json",
            &StartEditQueued {
                queued_id: protocol::QueuedMessageId(id),
                body: only(),
            },
        );
        check(
            "command-only.json",
            &CancelEditQueued {
                queued_id: protocol::QueuedMessageId(id),
                body: only(),
            },
        );
        check(
            "command-only.json",
            &DeleteProject {
                project_id: protocol::ProjectId(id),
                body: only(),
            },
        );
        check(
            "command-only.json",
            &RemoveWorktree {
                worktree_id: protocol::WorktreeId(id),
                body: only(),
            },
        );
        check(
            "command-only.json",
            &RetrySetup {
                worktree_id: protocol::WorktreeId(id),
                body: only(),
            },
        );
        check(
            "command-only.json",
            &DeclineSecret {
                secret_id: protocol::SecretId(id),
                body: only(),
            },
        );
        check(
            "command-only.json",
            &DismissQuestion {
                question_id: protocol::QuestionId(id),
                body: only(),
            },
        );
        check(
            "command-only.json",
            &ResumeQuestion {
                question_id: protocol::QuestionId(id),
                body: only(),
            },
        );
        check(
            "command-only.json",
            &StartSignIn {
                provider: protocol::Provider::Codex,
                body: only(),
            },
        );
        check(
            "command-only.json",
            &StartUpdate {
                provider: protocol::Provider::Codex,
                body: only(),
            },
        );
        check(
            "command-only.json",
            &RefreshUsage {
                provider: protocol::Provider::Codex,
                body: only(),
            },
        );
        check(
            "command-only.json",
            &CancelProviderTask {
                task_id: protocol::ProviderTaskId(id),
                body: only(),
            },
        );
        check(
            "command-only.json",
            &RemovePrLink {
                pr_link_id: protocol::PrLinkId(id),
                body: only(),
            },
        );
        // GET commands send no body; their path ids are skipped too.
        assert_eq!(
            serde_json::to_value(GetMessages {
                thread_id,
                before: None
            })
            .unwrap(),
            serde_json::json!({})
        );
    }

    #[test]
    fn paths_render_ids_and_the_provider_slug() {
        let thread_id = protocol::ThreadId(ulid::Ulid::nil());
        assert_eq!(
            SendMessage {
                thread_id,
                body: sample("send-message.json")
            }
            .path(),
            format!("/threads/{}/messages", thread_id.0)
        );
        assert_eq!(
            StartSignIn {
                provider: protocol::Provider::Codex,
                body: sample("command-only.json")
            }
            .path(),
            "/providers/codex/sign-in"
        );
        assert_eq!(
            DeleteProject {
                project_id: protocol::ProjectId(ulid::Ulid::nil()),
                body: sample("command-only.json")
            }
            .path(),
            format!("/projects/{}", ulid::Ulid::nil())
        );
        assert_eq!(<DeleteProject as Command>::METHOD, Method::DELETE);
    }

    #[test]
    fn question_paths() {
        let question_id = protocol::QuestionId(ulid::Ulid::nil());
        let id = ulid::Ulid::nil();
        let answer = AnswerQuestionCmd::new(question_id, vec![]);
        assert_eq!(<AnswerQuestionCmd as Command>::METHOD, Method::POST);
        assert_eq!(answer.path(), format!("/questions/{id}/answer"));
        assert_eq!(
            DismissQuestion::new(question_id).path(),
            format!("/questions/{id}/dismiss")
        );
        assert_eq!(
            ResumeQuestion::new(question_id).path(),
            format!("/questions/{id}/resume")
        );
    }

    #[test]
    fn queued_steer_and_edit_paths() {
        let queued_id = protocol::QueuedMessageId(ulid::Ulid::nil());
        let id = ulid::Ulid::nil();
        assert_eq!(
            SteerQueued::new(queued_id).path(),
            format!("/queued/{id}/steer")
        );
        assert_eq!(
            StartEditQueued::new(queued_id).path(),
            format!("/queued/{id}/edit")
        );
        assert_eq!(
            CancelEditQueued::new(queued_id).path(),
            format!("/queued/{id}/edit/cancel")
        );
        assert_eq!(<SteerQueued as Command>::METHOD, Method::POST);
        assert_eq!(<StartEditQueued as Command>::METHOD, Method::POST);
        assert_eq!(<CancelEditQueued as Command>::METHOD, Method::POST);
    }

    #[test]
    fn pr_link_paths() {
        let id = ulid::Ulid::nil();
        assert_eq!(
            AddPrLinkCmd::new(protocol::ThreadId(id), String::new()).path(),
            format!("/threads/{id}/pr-links")
        );
        assert_eq!(
            RemovePrLink::new(protocol::PrLinkId(id)).path(),
            format!("/pr-links/{id}")
        );
        assert_eq!(<RemovePrLink as Command>::METHOD, Method::DELETE);
    }
}

#[derive(Serialize)]
pub struct GetMcp;
impl Command for GetMcp {
    type Response = Vec<protocol::McpStatus>;
    const METHOD: Method = Method::GET;
    fn path(&self) -> String {
        "/mcp-servers".into()
    }
}
#[derive(Serialize)]
pub struct ChangeMcpCmd {
    #[serde(flatten)]
    pub body: protocol::ChangeMcp,
}
impl Command for ChangeMcpCmd {
    type Response = IgnoredAny;
    const METHOD: Method = Method::POST;
    fn path(&self) -> String {
        "/mcp-servers".into()
    }
}
#[derive(Serialize)]
pub struct McpLoginCmd {
    #[serde(skip)]
    pub name: String,
}
impl Command for McpLoginCmd {
    type Response = protocol::McpLogin;
    const METHOD: Method = Method::POST;
    fn path(&self) -> String {
        format!("/mcp-servers/{}/login", self.name)
    }
}

#[derive(Serialize)]
pub struct GetBranches {
    #[serde(skip)]
    pub project: ProjectId,
}
impl Command for GetBranches {
    type Response = Vec<String>;
    const METHOD: Method = Method::GET;
    fn path(&self) -> String {
        format!("/projects/{}/branches", self.project.0)
    }
}

#[derive(Serialize)]
pub struct RewindCmd {
    #[serde(skip)]
    pub thread_id: ThreadId,
    #[serde(flatten)]
    pub body: protocol::Rewind,
}
impl Command for RewindCmd {
    type Response = IgnoredAny;
    const METHOD: Method = Method::POST;
    fn path(&self) -> String {
        format!("/threads/{}/rewind", self.thread_id.0)
    }
}

#[derive(Serialize)]
pub struct ReadDiff {
    #[serde(skip)]
    pub thread_id: ThreadId,
    #[serde(skip)]
    pub scope: &'static str,
    #[serde(skip)]
    pub turn_id: Option<protocol::TurnId>,
}
impl Command for ReadDiff {
    type Response = protocol::CheckoutDiff;
    const METHOD: Method = Method::GET;
    fn path(&self) -> String {
        let mut path = format!("/threads/{}/diff?scope={}", self.thread_id.0, self.scope);
        if let Some(turn) = self.turn_id {
            path.push_str(&format!("&turn_id={}", turn.0));
        }
        path
    }
}

#[derive(Serialize)]
pub struct GetGit {
    #[serde(skip)]
    pub thread_id: ThreadId,
}
impl Command for GetGit {
    type Response = protocol::GitStatus;
    const METHOD: Method = Method::GET;
    fn path(&self) -> String {
        format!("/threads/{}/git", self.thread_id.0)
    }
}

#[derive(Serialize)]
pub struct RunGit {
    #[serde(skip)]
    pub thread_id: ThreadId,
    #[serde(flatten)]
    pub body: protocol::GitRequest,
}
impl Command for RunGit {
    type Response = IgnoredAny;
    const METHOD: Method = Method::POST;
    fn path(&self) -> String {
        format!("/threads/{}/git", self.thread_id.0)
    }
}

#[derive(Serialize)]
pub struct DraftGit {
    #[serde(skip)]
    pub thread_id: ThreadId,
    #[serde(flatten)]
    pub body: protocol::GitDraft,
}
impl Command for DraftGit {
    type Response = protocol::SuggestedText;
    const METHOD: Method = Method::POST;
    fn path(&self) -> String {
        format!("/threads/{}/git/draft", self.thread_id.0)
    }
}

#[derive(Serialize)]
pub struct FindMessages {
    #[serde(skip)]
    pub thread_id: ThreadId,
    #[serde(flatten)]
    pub body: protocol::Search,
}
impl Command for FindMessages {
    type Response = Vec<MessageId>;
    const METHOD: Method = Method::POST;
    fn path(&self) -> String {
        format!("/threads/{}/find", self.thread_id.0)
    }
}
#[derive(Serialize)]
pub struct FindFiles {
    #[serde(skip)]
    pub thread_id: ThreadId,
    #[serde(flatten)]
    pub body: protocol::Search,
}
impl Command for FindFiles {
    type Response = Vec<String>;
    const METHOD: Method = Method::POST;
    fn path(&self) -> String {
        format!("/threads/{}/files", self.thread_id.0)
    }
}

pub struct Terminal {
    pub thread_id: ThreadId,
    pub tab: u8,
    pub action: protocol::TerminalAction,
}
impl Serialize for Terminal {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.action.serialize(serializer)
    }
}
impl Command for Terminal {
    type Response = protocol::TerminalOutput;
    const METHOD: Method = Method::POST;
    fn path(&self) -> String {
        format!("/threads/{}/terminal/{}", self.thread_id.0, self.tab)
    }
}

#[derive(Serialize)]
pub struct ForkCmd(pub protocol::Fork);
impl Command for ForkCmd {
    type Response = IgnoredAny;
    const METHOD: Method = Method::POST;
    fn path(&self) -> String {
        "/threads/fork".into()
    }
}

#[derive(Serialize)]
pub struct SearchMessages(pub protocol::Search);
impl Command for SearchMessages {
    type Response = Vec<ThreadId>;
    const METHOD: Method = Method::POST;
    fn path(&self) -> String {
        "/threads/search".into()
    }
}
