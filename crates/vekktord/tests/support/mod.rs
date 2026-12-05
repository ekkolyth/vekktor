#![allow(dead_code)]

use std::path::Path;

use app::changes;
use app::models::*;
use laravel::db::{self, Json};
use laravel::model::{create, update};
use protocol::Entity;
use serde_json::Value;

pub fn sample(file: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../protocol/testdata/contracts")
        .join(file);
    let bytes = std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_slice(&bytes).unwrap_or_else(|error| panic!("{file}: {error}"))
}

fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Same keys at every level and the same JSON type wherever both sides hold a value; a null
/// on either side matches anything, since optional fields may legitimately be empty.
pub fn assert_same_shape(actual: &Value, expected: &Value, path: &str) {
    match (actual, expected) {
        (Value::Null, _) | (_, Value::Null) => {}
        (Value::Object(actual), Value::Object(expected)) => {
            let mut actual_keys: Vec<&String> = actual.keys().collect();
            let mut expected_keys: Vec<&String> = expected.keys().collect();
            actual_keys.sort();
            expected_keys.sort();
            assert_eq!(actual_keys, expected_keys, "keys differ at {path}");
            for (key, value) in expected {
                assert_same_shape(&actual[key], value, &format!("{path}.{key}"));
            }
        }
        (Value::Array(actual), Value::Array(expected)) => {
            if let (Some(actual), Some(expected)) = (actual.first(), expected.first()) {
                assert_same_shape(actual, expected, &format!("{path}[0]"));
            }
        }
        (actual, expected) => assert_eq!(kind(actual), kind(expected), "type differs at {path}"),
    }
}

pub struct Seeded {
    pub project: Project,
    pub worktree: Worktree,
    pub thread: Thread,
    pub user_message: Message,
    pub turn: Turn,
    pub assistant_message: Message,
    pub task: Task,
    pub tool_event: ToolEvent,
    pub queued_message: QueuedMessage,
    pub attachment: Attachment,
    pub secret: Secret,
    pub provider_status: ProviderStatus,
    pub provider_task: ProviderTask,
}

/// One row of every non-checklist table, each with its change row, in one transaction.
pub async fn seed() -> laravel::Result<Seeded> {
    db::transaction(async |_tx| {
        let now = laravel::now().timestamp();

        let project = create!(Project {
            key: "EKK",
            name: "EkkoOS",
            path: "/home/ekko/Development/ekko-os",
            default_branch: Some("main".to_owned()),
            setup_commands: Json(vec!["bun install".to_owned()]),
            env_globs: Json(vec!["apps/*/.env.local".to_owned()]),
        })
        .await?;
        changes::record(Entity::Project((&project).into())).await?;

        let worktree = create!(Worktree {
            project_id: project.id,
            name: "EKK-T/01jf0000",
            folder: "EKK-T-01jf0000",
            branch: "EKK-T/01jf0000",
            path: Some("/tmp/EKK-T-01jf0000".to_owned()),
            setup_status: SetupStatus::Failed,
            setup_error: Some("bun install exited with 1".to_owned()),
            created_at: now,
            last_used_at: now,
        })
        .await?;
        changes::record(Entity::Worktree((&worktree).into())).await?;

        let thread = create!(Thread {
            project_id: Some(project.id),
            worktree_id: Some(worktree.id),
            title: "Fix the login redirect",
            provider: Provider::Claude,
            model: "claude-opus-5-5",
            provider_session_id: Some("3f2b9c4e-1a7d-4c2e-9b8f-6d5e4c3b2a10".to_owned()),
            renamed_at: Some(now),
            read_at: Some(now),
            created_at: now,
            last_message_at: now,
        })
        .await?;
        changes::record(Entity::Thread((&thread).into())).await?;

        let user_message = create!(Message {
            thread_id: thread.id,
            role: Role::User,
            content: "Fix the login redirect.",
            created_at: now,
        })
        .await?;
        changes::record(Entity::Message((&user_message).into())).await?;

        let mut turn = create!(Turn {
            thread_id: thread.id,
            status: TurnStatus::Running,
            model: "claude-opus-5-5",
            user_message_id: user_message.id,
            secret_capability_hash: Some(
                "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08".to_owned()
            ),
            usage_resets_at: Some(now),
            error: Some("Usage limit reached.".to_owned()),
            created_at: now,
            started_at: Some(now),
        })
        .await?;

        let assistant_message = create!(Message {
            thread_id: thread.id,
            turn_id: Some(turn.id),
            role: Role::Assistant,
            content: "The redirect now keeps the original path.",
            thinking: Some("Check the middleware first.".to_owned()),
            error: Some("Usage limit reached.".to_owned()),
            created_at: now,
        })
        .await?;
        changes::record(Entity::Message((&assistant_message).into())).await?;

        update!(turn {
            assistant_message_id: Some(assistant_message.id),
            completed_at: Some(now)
        })
        .await?;
        changes::record(Entity::Turn((&turn).into())).await?;

        let parent_task = create!(Task {
            message_id: assistant_message.id,
            native_task_id: "task_0",
            description: "Plan the fix",
            status: TaskStatus::Running,
            started_at: now,
        })
        .await?;
        let task = create!(Task {
            message_id: assistant_message.id,
            native_task_id: "task_1",
            tool_id: Some("toolu_00".to_owned()),
            parent_task_id: Some(parent_task.id),
            subagent_type: Some("general-purpose".to_owned()),
            description: "Find the redirect handler",
            status: TaskStatus::Completed,
            last_tool: Some("Grep".to_owned()),
            summary: Some("Found it in middleware.ts".to_owned()),
            tool_uses: Some(4),
            tokens: Some(1200),
            started_at: now,
            completed_at: Some(now),
        })
        .await?;
        changes::record(Entity::Task((&task).into())).await?;

        let tool_event = create!(ToolEvent {
            message_id: assistant_message.id,
            task_id: Some(task.id),
            tool_id: "toolu_01",
            name: "Bash",
            preview: Some("bun test apps/web".to_owned()),
            status: ToolStatus::Complete,
            progress: Some("12/42".to_owned()),
            output: Some("42 pass".to_owned()),
            started_at: now,
            completed_at: Some(now),
        })
        .await?;
        changes::record(Entity::ToolEvent((&tool_event).into())).await?;

        let queued_message = create!(QueuedMessage {
            thread_id: thread.id,
            content: "Also update the tests.",
            model: "claude-opus-5-5",
            created_at: now,
        })
        .await?;
        changes::record(Entity::QueuedMessage((&queued_message).into())).await?;

        let attachment = create!(Attachment {
            thread_id: thread.id,
            message_id: Some(user_message.id),
            name: "screenshot.png",
            mime: "image/png",
            size_bytes: 48213,
            storage_path: "attachments/screenshot.png",
            created_at: now,
            expires_at: Some(now),
        })
        .await?;
        changes::record(Entity::Attachment((&attachment).into())).await?;

        let secret = create!(Secret {
            thread_id: thread.id,
            label: "Stripe test key",
            reason: "The webhook test needs a Stripe key.",
            url: Some("https://dashboard.stripe.com/test/apikeys".to_owned()),
            fields: Json(vec![protocol::SecretField {
                name: "STRIPE_KEY".to_owned(),
                label: "Secret key".to_owned(),
                placeholder: Some("sk_test_...".to_owned()),
            }]),
            status: SecretStatus::Pending,
            created_at: now,
        })
        .await?;
        changes::record(Entity::Secret((&secret).into())).await?;

        let provider_status = create!(ProviderStatus {
            provider: "claude",
            signed_in: true,
            account: Some("ekko@example.com".to_owned()),
            version: Some("2.1.333".to_owned()),
            latest_version: Some("2.1.340".to_owned()),
            skills: Json(vec![protocol::Skill {
                name: "commit".to_owned(),
                description: Some("lint, format, stage, commit".to_owned()),
            }]),
            usage: Some(Json(protocol::ProviderUsage {
                checked_at: now,
                windows: vec![protocol::UsageWindow {
                    id: "five_hour".to_owned(),
                    kind: protocol::UsageWindowKind::Session,
                    label: "Session".to_owned(),
                    used_percent: 19.0,
                    resets_at: Some(now),
                    window_duration_mins: Some(300),
                }],
                unavailable: Some(protocol::UsageUnavailable {
                    reason: protocol::UsageUnavailableReason::ProbeFailed,
                    message: Some("Could not read limits.".to_owned()),
                }),
            })),
            checked_at: now,
        })
        .await?;
        changes::record(Entity::ProviderStatus((&provider_status).try_into()?)).await?;

        let provider_task = create!(ProviderTask {
            provider: Provider::Codex,
            kind: ProviderTaskKind::SignIn,
            status: ProviderTaskStatus::Waiting,
            url: Some("https://auth.openai.com/oauth/authorize?client_id=app".to_owned()),
            error: Some("The runner restarted. Start again.".to_owned()),
            created_at: now,
            started_at: Some(now),
        })
        .await?;
        changes::record(Entity::ProviderTask((&provider_task).into())).await?;

        Ok(Seeded {
            project,
            worktree,
            thread,
            user_message,
            turn,
            assistant_message,
            task,
            tool_event,
            queued_message,
            attachment,
            secret,
            provider_status,
            provider_task,
        })
    })
    .await
}
