use std::collections::BTreeMap;
use std::io::{ErrorKind, Write as _};
use std::path::{Component, Path, PathBuf};

use laravel::db::{self, Json};
use laravel::model::{create, update};
use laravel::str::Ulid;
use protocol::{AnswerSecret, CommandId, Entity, SecretField, SecretId};
use sha2::{Digest, Sha256};

use crate::changes;
use crate::commands::{self, WRITE_ATTEMPTS};
use crate::errors::ApiError;
use crate::mcp::RequestSecretArgs;
use crate::models::{Secret, SecretStatus, Thread};
use crate::threads::{self, live_thread};
use crate::worktrees::stored_precision;

const INVALID_REQUEST: &str = "That request isn't valid.";
const FIELD_NAMES_UNIQUE: &str = "Field names must be unique";
const THREAD_ARCHIVED: &str = "This thread is archived.";
const NO_RUNNING_REPLY: &str = "This thread has no running reply.";
const NO_LONGER_OPEN: &str = "This request is no longer open.";
const FILL_EVERY_FIELD: &str = "Fill in every field.";
pub(crate) const TOO_LARGE: &str = "That's too large to send. Shorten it and try again.";
pub(crate) const SAVE_FAILED: &str = "The runner couldn't save this. Enter it again.";
pub(crate) const MAX_VALUE_BYTES: usize = 65_536;

const KEY_FILE: &str = "secret-capability-key";
const KEY_BYTES: usize = 32;
const BLOCK_BYTES: usize = 64;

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

/// The daemon's vault, under the runner home the turn sandbox is built from.
pub fn vault() -> Vault {
    Vault::new(crate::git::runner_home())
}

/// The answered values, one file per field under `<home>/secrets/<thread>/<secret>/`, which the
/// thread's sandbox may read.
pub struct Vault {
    home: PathBuf,
}

impl Vault {
    pub fn new(home: PathBuf) -> Self {
        Self { home }
    }

    pub fn folder(&self, thread_id: Ulid) -> PathBuf {
        self.home.join("secrets").join(thread_id.to_string())
    }

    /// The sandbox drops a readable path that doesn't exist, so a turn creates it before the
    /// provider starts.
    pub fn create_folder(&self, thread_id: Ulid) -> std::io::Result<PathBuf> {
        let folder = self.folder(thread_id);
        private_dir().recursive(true).create(&folder)?;
        Ok(folder)
    }

    /// Replaces the request's files. Values are written as given, never trimmed.
    pub fn write(
        &self,
        thread_id: Ulid,
        secret_id: Ulid,
        values: &BTreeMap<String, String>,
    ) -> std::io::Result<Vec<(String, PathBuf)>> {
        if let Some(name) = values.keys().find(|name| !is_file_name(name)) {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                format!("{name:?} is not a file name"),
            ));
        }
        let folder = self.create_folder(thread_id)?.join(secret_id.to_string());
        remove_folder(&folder)?;
        let written = write_files(&folder, values);
        if written.is_err() {
            // a half-written answer must not be mistaken for a saved one
            let _ = remove_folder(&folder);
        }
        written
    }

    pub fn revoke(&self, thread_id: Ulid) -> std::io::Result<()> {
        remove_folder(&self.folder(thread_id))
    }

    /// Every value delivered to the thread, to be cut from what its turns store.
    pub fn redactions(&self, thread_id: Ulid) -> std::io::Result<Vec<String>> {
        let mut values = Vec::new();
        for request in read_dir(&self.folder(thread_id))? {
            for file in read_dir(&request)? {
                values.push(std::fs::read_to_string(file)?);
            }
        }
        Ok(values)
    }
}

fn write_files(
    folder: &Path,
    values: &BTreeMap<String, String>,
) -> std::io::Result<Vec<(String, PathBuf)>> {
    private_dir().create(folder)?;
    let mut files = Vec::with_capacity(values.len());
    for (name, value) in values {
        let path = folder.join(name);
        let mut file = platform::private_file()
            .write(true)
            .create_new(true)
            .open(&path)?;
        file.write_all(value.as_bytes())?;
        files.push((name.clone(), path));
    }
    Ok(files)
}

/// Folders only this user can read on Unix; on Windows they inherit the runner home's ACL.
fn private_dir() -> std::fs::DirBuilder {
    #[allow(unused_mut)]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
}

fn is_file_name(name: &str) -> bool {
    let mut components = Path::new(name).components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    ) && !name.contains('/')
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

/// Values travel over the paired, authenticated connection and are only ever written to the
/// vault: never to a log, an error, or a change row.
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
        if values.values().any(|value| value.len() > MAX_VALUE_BYTES) {
            return Err(ApiError::Invalid(TOO_LARGE.to_owned()).into());
        }
        let files = match vault().write(thread.id, secret.id, &values) {
            Ok(files) => files,
            Err(error) => {
                tracing::error!(secret_id = %secret.id, error = %error, "failed to save secret");
                return Err(ApiError::Conflict(SAVE_FAILED.to_owned()).into());
            }
        };
        let lines: String = fields
            .iter()
            .filter_map(|field| files.iter().find(|(name, _)| *name == field.name))
            .map(|(name, path)| format!("\n{name}: {}", path.display()))
            .collect();
        let content = format!(
            "Saved \"{}\". Read it from these files, without printing it:{lines}",
            secret.label
        );
        update!(secret {
            status: SecretStatus::Saved
        })
        .await?;
        changes::record(Entity::Secret((&secret).into())).await?;
        let model = thread.model.clone();
        threads::send_thread_message(&mut thread, &content, &model, &[]).await?;
        Ok(())
    })
    .await?;
    Ok(())
}

pub async fn decline(secret_id: SecretId, command_id: CommandId) -> laravel::Result<()> {
    require_open(secret_id).await?;
    commands::once(command_id, async move {
        let (mut secret, mut thread) = require_open(secret_id).await?;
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

/// Closes every request of the thread and deletes its delivered values. Rows stay, marked
/// removed.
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
        Ok(())
    }))
    .await?;
    vault().revoke(thread_id)?;
    Ok(())
}
