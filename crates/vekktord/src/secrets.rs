use std::collections::BTreeMap;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use laravel::db::{self, Json, values};
use laravel::model::{create, update};
use laravel::str::Ulid;
use protocol::{AnswerSecret, CommandId, Entity, SecretField, SecretId};
use sha2::{Digest, Sha256};

use crate::changes;
use crate::commands::{self, WRITE_ATTEMPTS};
use crate::errors::ApiError;
use crate::mcp::RequestSecretArgs;
use crate::models::{Redaction, Secret, SecretStatus, SecretValue, Thread};
use crate::questions;
use crate::threads::{self, Sent, live_thread};
use crate::worktrees::stored_precision;

const INVALID_REQUEST: &str = "That request isn't valid.";
const FIELD_NAMES_UNIQUE: &str = "Field names must be unique";
pub(crate) const THREAD_ARCHIVED: &str = "This thread is archived.";
const NO_RUNNING_REPLY: &str = "This thread has no running reply.";
const NO_LONGER_OPEN: &str = "This request is no longer open.";
const FILL_EVERY_FIELD: &str = "Fill in every field.";
pub(crate) const TOO_LARGE: &str = "That's too large to send. Shorten it and try again.";
pub(crate) const SAVE_FAILED: &str = "The runner couldn't save this. Enter it again.";
pub(crate) const MAX_VALUE_BYTES: usize = 65_536;

const KEY_FILE: &str = "secret-capability-key";
const KEY_BYTES: usize = 32;
const BLOCK_BYTES: usize = 64;
const REFERENCE_SCHEME: &str = "vekktor://";

/// RFC 2104 over SHA-256.
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block = [0u8; BLOCK_BYTES];
    if key.len() > BLOCK_BYTES {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let inner_pad = block.map(|byte| byte ^ 0x36);
    let outer_pad = block.map(|byte| byte ^ 0x5c);
    let inner = Sha256::new()
        .chain_update(inner_pad)
        .chain_update(message)
        .finalize();
    Sha256::new()
        .chain_update(outer_pad)
        .chain_update(inner)
        .finalize()
        .into()
}

/// The thread's MCP bearer. It stays the same across turns, so the provider session survives
/// between them.
pub fn capability(thread_id: Ulid) -> laravel::Result<String> {
    let key = key()?;
    Ok(hex::encode(hmac_sha256(
        &key,
        thread_id.to_string().as_bytes(),
    )))
}

pub fn capability_hash(capability: &str) -> String {
    hex::encode(Sha256::digest(capability.as_bytes()))
}

fn key_file() -> PathBuf {
    laravel::config().app.base_path.join(KEY_FILE)
}

fn key() -> laravel::Result<Vec<u8>> {
    let file = key_file();
    match std::fs::read_to_string(&file) {
        Ok(text) => parse_key(&file, &text),
        Err(error) if error.kind() == ErrorKind::NotFound => create_key(&file),
        Err(_) => Err(cannot_read(&file)),
    }
}

fn parse_key(file: &Path, text: &str) -> laravel::Result<Vec<u8>> {
    let text = text.trim();
    let valid = text.len() == KEY_BYTES * 2
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    match hex::decode(text) {
        Ok(key) if valid => Ok(key),
        _ => Err(laravel::Error::msg(format!(
            "The secret capability key at {} is not a valid key",
            file.display()
        ))),
    }
}

/// Published with a hard link so no reader ever sees a partly written key, and synced so a crash
/// can't leave an empty one.
fn create_key(file: &Path) -> laravel::Result<Vec<u8>> {
    let key: [u8; KEY_BYTES] = rand::random();
    let folder = file.parent().unwrap_or(Path::new("."));
    let draft = folder.join(format!("{KEY_FILE}.{}", laravel::str::ulid()));
    let mut handle = platform::private_file()
        .write(true)
        .create_new(true)
        .open(&draft)?;
    let written = handle
        .write_all(hex::encode(key).as_bytes())
        .and_then(|()| handle.sync_all())
        .and_then(|()| std::fs::hard_link(&draft, file));
    // closed first: Windows refuses to delete a file that is still open
    drop(handle);
    let _ = std::fs::remove_file(&draft);
    match written {
        Ok(()) => {
            platform::sync_dir(folder)?;
            Ok(key.to_vec())
        }
        // another process created it first; use theirs
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            let text = std::fs::read_to_string(file).map_err(|_| cannot_read(file))?;
            parse_key(file, &text)
        }
        Err(error) => Err(error.into()),
    }
}

fn cannot_read(file: &Path) -> laravel::Error {
    laravel::Error::msg(format!(
        "Cannot read the secret capability key at {}",
        file.display()
    ))
}

/// `vekktor://<owner id>/<field>`: what the agent gets in place of a value.
pub fn reference(owner_id: Ulid, field: &str) -> String {
    format!("{REFERENCE_SCHEME}{owner_id}/{field}")
}

/// `None` unless the scheme is `vekktor://`, the owner is a ULID and the field is
/// `[A-Za-z0-9_]{1,32}`. Looser than `is_field_name` on purpose: a question's fields are the
/// indexes `"0"`, `"1"`, and so on, which a name can't start with.
pub fn parse_reference(reference: &str) -> Option<(Ulid, &str)> {
    let (owner, field) = reference.strip_prefix(REFERENCE_SCHEME)?.split_once('/')?;
    let field_ok = (1..=32).contains(&field.len())
        && field
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    if !field_ok {
        return None;
    }
    Some((owner.parse().ok()?, field))
}

/// Replaces the owner's rows, in the caller's transaction, and records each value in `redactions`.
/// `turn_id` is `Some` when the receiving turn already exists.
pub async fn store_values(
    thread_id: Ulid,
    owner_id: Ulid,
    turn_id: Option<Ulid>,
    values: &BTreeMap<String, String>,
) -> laravel::Result<()> {
    SecretValue::query()
        .filter(SecretValue::owner_id.eq(owner_id))
        .delete()
        .await?;
    for (field, value) in values {
        record_redaction(thread_id, value).await?;
        create!(SecretValue {
            thread_id,
            owner_id,
            field: field.as_str(),
            value: value.as_str(),
            turn_id,
            queued_message_id: None,
            created_at: now(),
        })
        .await?;
    }
    Ok(())
}

/// Sets `turn_id` on the owner's rows.
pub async fn bind_owner(owner_id: Ulid, turn_id: Ulid) -> laravel::Result<()> {
    update!(SecretValue::query().filter(SecretValue::owner_id.eq(owner_id)) {
        turn_id: Some(turn_id),
    })
    .await?;
    Ok(())
}

/// Sets `queued_message_id` on the owner's rows.
pub async fn queue_owner(owner_id: Ulid, queued_message_id: Ulid) -> laravel::Result<()> {
    update!(SecretValue::query().filter(SecretValue::owner_id.eq(owner_id)) {
        queued_message_id: Some(queued_message_id),
    })
    .await?;
    Ok(())
}

/// Sets `turn_id` on every row waiting on that queued message.
pub async fn bind_queued(queued_message_id: Ulid, turn_id: Ulid) -> laravel::Result<()> {
    update!(
        SecretValue::query().filter(SecretValue::queued_message_id.eq(Some(queued_message_id))) {
            turn_id: Some(turn_id),
        }
    )
    .await?;
    Ok(())
}

pub async fn delete_queued(queued_message_id: Ulid) -> laravel::Result<()> {
    SecretValue::query()
        .filter(SecretValue::queued_message_id.eq(Some(queued_message_id)))
        .delete()
        .await?;
    Ok(())
}

pub async fn delete_for_turn(turn_id: Ulid) -> laravel::Result<()> {
    SecretValue::query()
        .filter(SecretValue::turn_id.eq(Some(turn_id)))
        .delete()
        .await?;
    Ok(())
}

/// Run after a turn's rows are deleted and committed: the WAL keeps the deleted values' pages until
/// a checkpoint, and `secure_delete` only scrubs the main file. Busy inside a write transaction.
async fn checkpoint_wal() -> laravel::Result<()> {
    // a checkpoint a reader blocks is reported in the row's `busy` column, not as an error
    let rows = laravel::db::query!("PRAGMA wal_checkpoint(TRUNCATE)")
        .select()
        .await?;
    match rows.first() {
        Some(row) if row.try_get::<i64>("busy")? != 0 => Err(laravel::Error::msg(
            "the checkpoint was blocked by a reader",
        )),
        _ => Ok(()),
    }
}

/// Checkpoints the log once the outermost transaction has committed, or now when none is open.
/// A checkpoint is refused inside a caller's transaction, where the rows are not yet gone.
async fn checkpoint_after_commit(thread_id: Ulid) -> laravel::Result<()> {
    laravel::db::after_commit(async move || {
        if let Err(error) = checkpoint_wal().await {
            tracing::error!(%thread_id, %error, "failed to checkpoint the database log");
        }
        Ok(())
    })
    .await
}

/// Clears the thread's secret files and checkpoints the log once the outermost transaction has
/// committed, or now when none is open. `finish` and `revoke_thread` can run inside a caller's
/// transaction, where a checkpoint is refused and the rows are not yet gone.
pub async fn scrub_after_commit(thread_id: Ulid) -> laravel::Result<()> {
    laravel::db::after_commit(async move || {
        if let Err(error) = clear_files(&crate::git::runner_home(), thread_id) {
            tracing::error!(%thread_id, %error, "failed to clear secret files");
        }
        if let Err(error) = checkpoint_wal().await {
            tracing::error!(%thread_id, %error, "failed to checkpoint the database log");
        }
        Ok(())
    })
    .await
}

/// Deletes the owner's rows, in the caller's transaction, then checkpoints after it commits. The
/// files stay: the turn may still be running and use other answered secrets' files, and `finish`
/// clears the folder.
pub async fn delete_owner(thread_id: Ulid, owner_id: Ulid) -> laravel::Result<()> {
    SecretValue::query()
        .filter(SecretValue::owner_id.eq(owner_id))
        .delete()
        .await?;
    checkpoint_after_commit(thread_id).await
}

/// The row, whatever its turn; callers check `turn_id`.
pub async fn read_value(
    thread_id: Ulid,
    owner_id: Ulid,
    field: &str,
) -> laravel::Result<Option<SecretValue>> {
    SecretValue::query()
        .filter(
            SecretValue::thread_id.eq(thread_id)
                & SecretValue::owner_id.eq(owner_id)
                & SecretValue::field.eq(field),
        )
        .first()
        .await
}

/// Every value the thread was given, to be cut from what its turns store. The model keeps a value
/// in its session after the `SecretValue` row is gone, so these outlive the turn and archiving;
/// only the thread's deletion removes them.
pub async fn redactions(thread_id: Ulid) -> laravel::Result<Vec<String>> {
    Ok(Redaction::query()
        .filter(Redaction::thread_id.eq(thread_id))
        .get()
        .await?
        .into_iter()
        .map(|row| row.value)
        .collect())
}

/// `<home>/secrets/<thread>`, which the thread's sandbox may read.
pub fn folder(home: &Path, thread_id: Ulid) -> PathBuf {
    home.join("secrets").join(thread_id.to_string())
}

/// The sandbox drops a readable path that doesn't exist, so a turn creates it before the provider
/// starts.
pub fn create_folder(home: &Path, thread_id: Ulid) -> std::io::Result<PathBuf> {
    let folder = folder(home, thread_id);
    private_dir().recursive(true).create(&folder)?;
    Ok(folder)
}

/// `<folder>/<field>.<16 hex chars>`, written as given and never trimmed.
pub fn write_file(
    home: &Path,
    thread_id: Ulid,
    field: &str,
    value: &str,
) -> std::io::Result<PathBuf> {
    let path = create_folder(home, thread_id)?.join(format!(
        "{field}.{}",
        hex::encode(rand::random::<[u8; 8]>())
    ));
    let mut file = platform::private_file()
        .write(true)
        .create_new(true)
        .open(&path)?;
    let written = file.write_all(value.as_bytes());
    drop(file);
    if written.is_err() {
        // a half-written value must not be mistaken for a whole one
        let _ = std::fs::remove_file(&path);
    }
    written.map(|()| path)
}

/// Deletes every entry in the thread's folder and keeps the folder. A missing folder is fine.
pub fn clear_files(home: &Path, thread_id: Ulid) -> std::io::Result<()> {
    clear_folder(&folder(home, thread_id))
}

/// `clear_files` for every folder under `<home>/secrets/`, at daemon start: files a crash left
/// between `finish` committing and its `clear_files`.
pub fn clear_all_files(home: &Path) -> std::io::Result<()> {
    for entry in read_dir(&home.join("secrets"))? {
        if entry.is_dir() {
            clear_folder(&entry)?;
        }
    }
    Ok(())
}

/// Daemon start: files a crash left, and the legacy files, go; the legacy values stay redacted.
pub async fn reset_files_at_start(home: &Path) -> laravel::Result<()> {
    import_legacy_redactions(home).await?;
    clear_all_files(home)?;
    Ok(())
}

/// v0.1.1 kept each answered value as `<home>/secrets/<thread>/<secret>/<field>` and read those
/// files as the thread's redaction list, so they must reach `redactions` before they are cleared.
/// The current layout puts files straight in the thread's folder, so only subfolders count.
async fn import_legacy_redactions(home: &Path) -> laravel::Result<()> {
    for thread_folder in read_dir(&home.join("secrets"))? {
        let thread_id = thread_folder
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.parse::<Ulid>().ok());
        let Some(thread_id) = thread_id.filter(|_| thread_folder.is_dir()) else {
            continue;
        };
        if Thread::find(thread_id).await?.is_none() {
            continue;
        }
        for request_folder in read_dir(&thread_folder)? {
            if !request_folder.is_dir() {
                continue;
            }
            for file in read_dir(&request_folder)? {
                match std::fs::read_to_string(&file) {
                    Ok(value) => record_redaction(thread_id, &value).await?,
                    Err(error) => {
                        tracing::warn!(%thread_id, %error, "failed to read legacy secret file");
                    }
                }
            }
        }
    }
    Ok(())
}

async fn record_redaction(thread_id: Ulid, value: &str) -> laravel::Result<()> {
    db::table("redactions")
        .insert_or_ignore(values! {
            id: laravel::str::ulid(),
            thread_id: thread_id,
            value: value,
            created_at: now(),
        })
        .await?;
    Ok(())
}

fn clear_folder(folder: &Path) -> std::io::Result<()> {
    for entry in read_dir(folder)? {
        if entry.is_dir() {
            remove_folder(&entry)?;
        } else {
            std::fs::remove_file(&entry)?;
        }
    }
    Ok(())
}

/// The `secret_file` tool's body. `Err` is the message the agent sees.
pub async fn secret_file(thread_id: Ulid, reference: &str) -> Result<PathBuf, String> {
    secret_file_between(thread_id, reference, async || {}).await
}

/// `secret_file` running `between` after the checks and before the write, so a test can end the
/// turn at the point the write races with.
#[doc(hidden)]
pub async fn secret_file_between(
    thread_id: Ulid,
    reference: &str,
    between: impl AsyncFnOnce(),
) -> Result<PathBuf, String> {
    match try_secret_file(thread_id, reference, between).await {
        Ok(outcome) => outcome.map_err(str::to_owned),
        Err(error) => Err(error.to_string()),
    }
}

/// Database failures stay apart from refusals, so the tool can keep their text from the agent.
/// `Ok(Err(message))` is a tool error the agent sees; the value
/// reaches only the file.
pub(crate) async fn try_secret_file(
    thread_id: Ulid,
    reference: &str,
    between: impl AsyncFnOnce(),
) -> laravel::Result<Result<PathBuf, &'static str>> {
    match Thread::find(thread_id).await? {
        Some(thread) if thread.deleted_at.is_none() => {
            if thread.archived_at.is_some() {
                return Ok(Err(THREAD_ARCHIVED));
            }
        }
        _ => return Ok(Err(<Thread as crate::errors::NotFound>::NOT_FOUND)),
    }
    // the same turn check as `try_request`, so no file outlives the turn that will clean it
    let Some(active) = threads::active_turn(thread_id).await? else {
        return Ok(Err(NO_RUNNING_REPLY));
    };
    let Some((owner_id, field)) = parse_reference(reference) else {
        return Ok(Err(INVALID_REQUEST));
    };
    // a row still waiting for its queued follow-up, or bound to another turn, is not usable yet
    let Some(row) = read_value(thread_id, owner_id, field)
        .await?
        .filter(|row| row.turn_id == Some(active.id))
    else {
        return Ok(Err(INVALID_REQUEST));
    };
    between().await;
    let home = crate::git::runner_home();
    let path = match write_file(&home, thread_id, field, &row.value) {
        Ok(path) => path,
        Err(error) => {
            tracing::error!(%thread_id, %error, "failed to write secret file");
            return Ok(Err(SAVE_FAILED));
        }
    };
    // `finish` clears the folder after it commits, so a turn that ended since the checks above may
    // have cleared before this write; the file would then outlive its turn
    let still_receiving = threads::active_turn(thread_id)
        .await?
        .is_some_and(|turn| turn.id == active.id)
        && read_value(thread_id, owner_id, field)
            .await?
            .is_some_and(|row| row.turn_id == Some(active.id));
    if !still_receiving {
        if let Err(error) = std::fs::remove_file(&path) {
            tracing::error!(%thread_id, %error, "failed to remove secret file");
        }
        return Ok(Err(INVALID_REQUEST));
    }
    Ok(Ok(path))
}

/// Folders only this user can read on Unix; on Windows they inherit the runner home's ACL.
fn private_dir() -> std::fs::DirBuilder {
    #[allow(unused_mut)]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
}

fn remove_folder(folder: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(folder) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Missing reads as empty.
fn read_dir(folder: &Path) -> std::io::Result<Vec<PathBuf>> {
    match std::fs::read_dir(folder) {
        Ok(entries) => entries
            .map(|entry| entry.map(|entry| entry.path()))
            .collect(),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

fn now() -> laravel::time::Timestamp {
    stored_precision(laravel::now().timestamp())
}

/// The `request_secret` tool's body. `Err` is the message the agent sees.
pub async fn request(thread_id: Ulid, args: RequestSecretArgs) -> Result<Ulid, String> {
    match try_request(thread_id, args).await {
        Ok(outcome) => outcome.map_err(str::to_owned),
        Err(error) => Err(error.to_string()),
    }
}

/// Database failures stay apart from refusals, so the tool can keep their text from the agent.
pub(crate) async fn try_request(
    thread_id: Ulid,
    args: RequestSecretArgs,
) -> laravel::Result<Result<Ulid, &'static str>> {
    if let Err(message) = validate(&args) {
        return Ok(Err(message));
    }
    let fields: Vec<SecretField> = args
        .fields
        .into_iter()
        .map(|field| SecretField {
            name: field.name,
            label: field.label,
            placeholder: field.placeholder,
        })
        .collect();
    let (label, reason, url) = (args.label, args.reason, args.url);
    db::transaction_with_attempts(WRITE_ATTEMPTS, async |_tx| {
        let thread = match Thread::find(thread_id).await? {
            Some(thread) if thread.deleted_at.is_none() => thread,
            _ => return Ok(Err(<Thread as crate::errors::NotFound>::NOT_FOUND)),
        };
        if thread.archived_at.is_some() {
            return Ok(Err(THREAD_ARCHIVED));
        }
        if threads::active_turn(thread.id).await?.is_none() {
            return Ok(Err(NO_RUNNING_REPLY));
        }
        let secret = create!(Secret {
            thread_id: thread.id,
            label: label.as_str(),
            reason: reason.as_str(),
            url: url.clone(),
            fields: Json(fields.clone()),
            status: SecretStatus::Pending,
            error: None,
            created_at: now(),
            removed_at: None,
        })
        .await?;
        changes::record(Entity::Secret((&secret).into())).await?;
        Ok(Ok(secret.id))
    })
    .await
}

/// Browsers read `\` as `/`, so a host label taken from such a URL names a different
/// host than the one that opens.
fn is_plain_authority(rest: &str) -> bool {
    rest.split(['/', '?', '#']).next().is_some_and(|authority| {
        !authority
            .chars()
            .any(|c| c == '\\' || c.is_whitespace() || c.is_control())
    })
}

fn validate(args: &RequestSecretArgs) -> Result<(), &'static str> {
    let length_within =
        |text: &str, min: usize, max: usize| (min..=max).contains(&text.chars().count());
    let url_ok = args.url.as_deref().is_none_or(|url| {
        url.len() <= 2048
            && ["http://", "https://"].iter().any(|scheme| {
                url.get(..scheme.len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(scheme))
                    && url.len() > scheme.len()
                    && is_plain_authority(&url[scheme.len()..])
            })
    });
    let fields_ok = (1..=8).contains(&args.fields.len())
        && args.fields.iter().all(|field| {
            is_field_name(&field.name)
                && length_within(&field.label, 1, 100)
                && field
                    .placeholder
                    .as_deref()
                    .is_none_or(|placeholder| length_within(placeholder, 0, 100))
        });
    if !(length_within(&args.label, 1, 100)
        && length_within(&args.reason, 1, 500)
        && url_ok
        && fields_ok)
    {
        return Err(INVALID_REQUEST);
    }
    let mut names: Vec<&str> = args
        .fields
        .iter()
        .map(|field| field.name.as_str())
        .collect();
    names.sort_unstable();
    if names.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(FIELD_NAMES_UNIQUE);
    }
    Ok(())
}

/// `^[A-Za-z][A-Za-z0-9_]{0,31}$`
fn is_field_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && name.len() <= 32
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// Callers check before `commands::once` too, so a gone request answers not found even when its
/// command id is replayed, then re-read inside the transaction.
async fn require_open(secret_id: SecretId) -> laravel::Result<(Secret, Thread)> {
    let secret = Secret::find(secret_id.0)
        .await?
        .ok_or_else(ApiError::not_found::<Secret>)?;
    let thread = live_thread(secret.thread_id).await?;
    if secret.status != SecretStatus::Pending || secret.removed_at.is_some() {
        return Err(ApiError::Conflict(NO_LONGER_OPEN.to_owned()).into());
    }
    Ok((secret, thread))
}

/// Values travel over the paired, authenticated connection and are only ever stored in
/// `secret_values`: never in a log, an error, or a change row.
pub async fn answer(secret_id: SecretId, input: AnswerSecret) -> laravel::Result<()> {
    require_open(secret_id).await?;
    let AnswerSecret { command_id, values } = input;
    commands::once(command_id, async move {
        let (mut secret, mut thread) = require_open(secret_id).await?;
        let fields = &secret.fields.0;
        let matches_fields = values.len() == fields.len()
            && fields.iter().all(|field| values.contains_key(&field.name));
        if !matches_fields || values.values().any(String::is_empty) {
            return Err(ApiError::Invalid(FILL_EVERY_FIELD.to_owned()).into());
        }
        if values.values().any(|value|value.trim().chars().count()<4){
            return Err(ApiError::Invalid("Use at least four characters for each secret.".into()).into());
        }
        if values.values().any(|value| value.len() > MAX_VALUE_BYTES) {
            return Err(ApiError::Invalid(TOO_LARGE.to_owned()).into());
        }
        if let Err(error) = store_values(thread.id, secret.id, None, &values).await {
            tracing::error!(secret_id = %secret.id, error = %error, "failed to save secret");
            return Err(ApiError::Conflict(SAVE_FAILED.to_owned()).into());
        }
        let lines: String = fields
            .iter()
            .map(|field| format!("\n{}: {}", field.name, reference(secret.id, &field.name)))
            .collect();
        let content = format!(
            "Saved \"{}\". Call secret_file with these references, then read the file inside the command that needs it, without printing it:{lines}",
            secret.label
        );
        update!(secret {
            status: SecretStatus::Saved
        })
        .await?;
        changes::record(Entity::Secret((&secret).into())).await?;
        let model = thread.model.clone();
        match threads::send_thread_message(&mut thread, &content, &model, &[]).await? {
            Sent::Started(turn) => bind_owner(secret.id, turn.id).await?,
            Sent::Queued(queued_id) => queue_owner(secret.id, queued_id).await?,
        }
        Ok(())
    })
    .await?;
    Ok(())
}

pub async fn decline(secret_id: SecretId, command_id: CommandId) -> laravel::Result<()> {
    require_open(secret_id).await?;
    commands::once(command_id, async move {
        let (mut secret, mut thread) = require_open(secret_id).await?;
        delete_owner(secret.thread_id, secret.id).await?;
        update!(secret {
            status: SecretStatus::Declined
        })
        .await?;
        changes::record(Entity::Secret((&secret).into())).await?;
        let content = format!(
            "Declined \"{}\". Don't ask for it again in this thread unless I say so.",
            secret.label
        );
        let model = thread.model.clone();
        threads::send_thread_message(&mut thread, &content, &model, &[]).await?;
        Ok(())
    })
    .await?;
    Ok(())
}

/// Closes every request of the thread and deletes its delivered values. Rows stay, marked removed.
/// The redactions stay too: the model keeps the values in its session, and sending a message
/// unarchives the thread.
pub async fn revoke_thread(thread_id: Ulid) -> laravel::Result<()> {
    Box::pin(db::transaction_with_attempts(WRITE_ATTEMPTS, async |_tx| {
        let open = Secret::query()
            .filter(Secret::thread_id.eq(thread_id) & Secret::removed_at.is_null())
            .get()
            .await?;
        let removed_at = now();
        for mut secret in open {
            update!(secret {
                removed_at: Some(removed_at)
            })
            .await?;
            changes::record(Entity::Secret((&secret).into())).await?;
        }
        SecretValue::query()
            .filter(SecretValue::thread_id.eq(thread_id))
            .delete()
            .await?;
        questions::forget_answered_secrets(thread_id).await?;
        Ok(())
    }))
    .await?;
    scrub_after_commit(thread_id).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner() -> Ulid {
        laravel::str::ulid()
    }

    #[test]
    fn a_reference_names_the_owner_and_field() {
        let id = owner();
        assert_eq!(
            reference(id, "FLY_TOKEN"),
            format!("vekktor://{id}/FLY_TOKEN")
        );
    }

    #[test]
    fn a_reference_parses_back_to_its_owner_and_field() {
        let id = owner();
        assert_eq!(
            parse_reference(&reference(id, "FLY_TOKEN")),
            Some((id, "FLY_TOKEN"))
        );
        assert_eq!(
            parse_reference(&format!("vekktor://{id}/0")),
            Some((id, "0"))
        );
    }

    #[test]
    fn a_malformed_reference_does_not_parse() {
        let id = owner();
        let too_long = format!("vekktor://{id}/{}", "a".repeat(33));
        for text in [
            "op://a/b".to_owned(),
            "vekktor://not-a-ulid/x".to_owned(),
            format!("vekktor://{id}/"),
            format!("vekktor://{id}/a/b"),
            format!("vekktor://{id}/a b"),
            too_long,
        ] {
            assert_eq!(parse_reference(&text), None, "{text:?} must not parse");
        }
    }
}
