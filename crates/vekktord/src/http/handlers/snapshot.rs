use std::collections::HashSet;

use laravel::db;
use laravel::http::Json;
use laravel::str::Ulid;
use protocol::{PROTOCOL_VERSION, Snapshot};

use crate::changes;
use crate::models::{
    Approval, Attachment, PrLink, Project, ProviderStatus, ProviderTask, Question, QuestionStatus,
    QueuedMessage, Secret, SecretStatus, Thread, Turn, Worktree,
};

pub async fn show() -> laravel::Result<Json<Snapshot>> {
    Ok(Json(build().await?))
}

/// Reads inside one transaction so every list and `sequence` come from the same snapshot.
pub async fn build() -> laravel::Result<Snapshot> {
    db::transaction(async |_tx| {
        let sequence = changes::latest_sequence().await?;
        let worktrees = Worktree::query()
            .filter(Worktree::removed_at.is_null())
            .order_by(Worktree::last_used_at.desc())
            .get()
            .await?;
        let threads = Thread::query()
            .filter(Thread::deleted_at.is_null())
            .order_by(Thread::last_message_at.desc())
            .get()
            .await?;
        // A removed project stays while a live thread still points at it, so a fresh client can
        // show that thread's project; the change stream sends the same row with `removed_at`.
        let referenced: HashSet<Ulid> = threads
            .iter()
            .filter_map(|thread| thread.project_id)
            .collect();
        let projects: Vec<Project> = Project::query()
            .order_by(Project::name.asc())
            .get()
            .await?
            .into_iter()
            .filter(|project| project.removed_at.is_none() || referenced.contains(&project.id))
            .collect();
        let mut turns = Vec::new();
        for thread in &threads {
            // One indexed lookup per thread (`turns (thread_id, created_at)`).
            if let Some(turn) = Turn::query()
                .filter(Turn::thread_id.eq(thread.id))
                .latest(Turn::created_at)
                .first()
                .await?
            {
                turns.push(turn);
            }
        }
        // A deleted thread's rows stay until its paged delete purges them; the snapshot carries
        // only rows whose thread it carries.
        let live_threads: HashSet<Ulid> = threads.iter().map(|thread| thread.id).collect();
        let queued: Vec<QueuedMessage> = QueuedMessage::query()
            .order_by(QueuedMessage::created_at.asc())
            .get()
            .await?
            .into_iter()
            .filter(|queued| !queued.hidden && live_threads.contains(&queued.thread_id))
            .collect();
        let secrets: Vec<Secret> = Secret::query()
            .filter(Secret::status.eq(SecretStatus::Pending) & Secret::removed_at.is_null())
            .order_by(Secret::created_at.asc())
            .get()
            .await?
            .into_iter()
            .filter(|secret| live_threads.contains(&secret.thread_id))
            .collect();
        let open_approvals: Vec<Approval> = Approval::query()
            .filter(Approval::answered_at.is_null())
            .order_by(Approval::created_at.asc())
            .get()
            .await?
            .into_iter()
            .filter(|question| live_threads.contains(&question.thread_id))
            .collect();
        let open_questions: Vec<Question> = Question::query()
            .filter(Question::status.eq(QuestionStatus::Open))
            .order_by(Question::created_at.asc())
            .get()
            .await?
            .into_iter()
            .filter(|question| live_threads.contains(&question.thread_id))
            .collect();
        let pr_links: Vec<PrLink> = PrLink::query()
            .order_by(PrLink::created_at.desc())
            .get()
            .await?
            .into_iter()
            .filter(|link| live_threads.contains(&link.thread_id))
            .collect();
        let queued_ids: Vec<Ulid> = queued.iter().map(|queued| queued.id).collect();
        let queued_attachments: Vec<Attachment> = Attachment::query()
            .filter(
                Attachment::queued_message_id.is_in(queued_ids.into_iter().map(Some))
                    & Attachment::message_id.is_null(),
            )
            .order_by(Attachment::created_at.asc())
            .get()
            .await?;
        let providers = ProviderStatus::all().await?;
        let tasks = ProviderTask::query()
            .order_by(ProviderTask::created_at.desc())
            .get()
            .await?;

        let mut latest_tasks: Vec<&ProviderTask> = Vec::new();
        for task in &tasks {
            if !latest_tasks
                .iter()
                .any(|kept| kept.provider == task.provider)
            {
                latest_tasks.push(task);
            }
        }

        use crate::models::{Task, TaskStatus};
        let background_tasks = Task::query()
            .filter(Task::background.eq(true) & Task::status.eq(TaskStatus::Running))
            .get()
            .await?;
        Ok(Snapshot {
            background_tasks: background_tasks
                .iter()
                .filter(|t| threads.iter().any(|r| r.id == t.thread_id))
                .map(Into::into)
                .collect(),
            protocol_version: PROTOCOL_VERSION,
            sequence,
            projects: projects.iter().map(Into::into).collect(),
            worktrees: worktrees.iter().map(Into::into).collect(),
            threads: threads.iter().map(Into::into).collect(),
            turns: turns.iter().map(Into::into).collect(),
            queued_messages: queued.iter().map(Into::into).collect(),
            pending_secrets: secrets.iter().map(Into::into).collect(),
            open_approvals: open_approvals.iter().map(Into::into).collect(),
            open_questions: open_questions.iter().map(Into::into).collect(),
            pr_links: pr_links.iter().map(Into::into).collect(),
            queued_attachments: queued_attachments.iter().map(Into::into).collect(),
            providers: providers
                .iter()
                .map(TryInto::try_into)
                .collect::<laravel::Result<_>>()?,
            provider_tasks: latest_tasks.into_iter().map(Into::into).collect(),
        })
    })
    .await
}
