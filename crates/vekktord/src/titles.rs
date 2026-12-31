use laravel::db;
use laravel::model::update;
use laravel::str::Ulid;
use protocol::Entity;

use crate::changes;
use crate::commands::WRITE_ATTEMPTS;
use crate::models::Thread;
use crate::provider_sandbox;
use crate::threads::normalize_title;

const TITLE_MODEL: &str = "claude-sonnet-5-5";
const TITLE_TIMEOUT_SECONDS: i64 = 60;
const TITLE_MAX_OUTPUT_BYTES: usize = 4096;
const TITLE_INSTRUCTIONS: &str = "Reply with only a short title, at most six words, for the coding request you are given. No quotes and no trailing punctuation.";

/// `claude --print`'s title for the message, for either provider's thread. A failure is no title.
pub async fn suggest(message: &str) -> Option<String> {
    generate(message, TITLE_INSTRUCTIONS).await
}

pub async fn generate(message: &str, instructions: &str) -> Option<String> {
    let result = provider_sandbox::run(
        protocol::Provider::Claude,
        [
            "claude",
            "--print",
            "--model",
            TITLE_MODEL,
            "--output-format",
            "text",
            "--no-session-persistence",
            "--strict-mcp-config",
            "--system-prompt",
            instructions,
            "--tools",
            "",
            // ends the variadic --tools list, and keeps a message starting with - from reading as a flag
            "--",
            message,
        ],
        // away from any repository, so no project instructions load
        &std::env::temp_dir(),
        TITLE_TIMEOUT_SECONDS,
    )
    .await;
    let result = match result {
        Ok(result) => result,
        Err(error) => {
            tracing::warn!(error = %error, "failed to run claude title");
            return None;
        }
    };
    if !result.successful() || result.output().len() > TITLE_MAX_OUTPUT_BYTES {
        return None;
    }
    Some(result.output().trim().to_owned()).filter(|title| !title.is_empty())
}

/// A title the user chose is never overwritten by a suggestion.
pub async fn apply(thread_id: Ulid, title: &str) -> laravel::Result<()> {
    let title = normalize_title(title);
    if title.is_empty() {
        return Ok(());
    }
    db::transaction_with_attempts(WRITE_ATTEMPTS, async |_tx| {
        let Some(mut thread) = Thread::find(thread_id).await? else {
            return Ok(());
        };
        if thread.deleted_at.is_some() || thread.renamed_at.is_some() {
            return Ok(());
        }
        update!(thread {
            title: title.clone()
        })
        .await?;
        changes::record(Entity::Thread((&thread).into())).await?;
        Ok(())
    })
    .await
}
