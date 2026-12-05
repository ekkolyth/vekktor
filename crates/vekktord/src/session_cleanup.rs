use std::fs::Metadata;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::bail;
use codex_app_server::{CodexClient, RpcError};
use laravel::time::ToSpan;
use serde_json::{Value, json};

const CODEX_DELETE_TIMEOUT_SECONDS: i64 = 20;
/// JSON-RPC "invalid request", which Codex answers for an unknown thread.
const CODEX_INVALID_REQUEST: i64 = -32600;

pub async fn delete_provider_session(
    provider: protocol::Provider,
    session_id: &str,
) -> anyhow::Result<()> {
    match provider {
        protocol::Provider::Claude => delete_claude_session(session_id),
        protocol::Provider::Codex => delete_codex_session(session_id).await,
    }
}

/// 8-4-4-4-12 hex digits.
pub fn is_provider_session_id(id: &str) -> bool {
    id.len() == 36
        && id.char_indices().all(|(index, character)| match index {
            8 | 13 | 18 | 23 => character == '-',
            _ => character.is_ascii_hexdigit(),
        })
}

fn user_home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

pub fn delete_claude_session(session_id: &str) -> anyhow::Result<()> {
    let config = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home().join(".claude"));
    delete_claude_session_in(&config, session_id)
}

/// Removes the session's transcript and sidecar folder from every Claude project, then checks
/// that none is left. Never follows a symlink: a linked project or entry is refused.
pub fn delete_claude_session_in(config: &Path, session_id: &str) -> anyhow::Result<()> {
    if !is_provider_session_id(session_id) {
        bail!("Invalid Claude session ID.");
    }
    if !config.is_absolute() {
        bail!("Unsafe Claude config directory.");
    }
    let projects = config.join("projects");
    match metadata_if_present(&projects)? {
        None => return Ok(()),
        Some(metadata) if !metadata.is_dir() => bail!("Unsafe Claude session directory."),
        Some(_) => {}
    }
    scan_projects(&projects, session_id, true)?;
    scan_projects(&projects, session_id, false)
}

fn metadata_if_present(path: &Path) -> anyhow::Result<Option<Metadata>> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// `remove`: delete what is found; otherwise anything found is an error.
fn scan_projects(projects: &Path, session_id: &str, remove: bool) -> anyhow::Result<()> {
    for entry in std::fs::read_dir(projects)? {
        let project = entry?.path();
        let Some(metadata) = metadata_if_present(&project)?.filter(|m| !m.is_symlink()) else {
            bail!("Unsafe or changed Claude project directory.");
        };
        if !metadata.is_dir() {
            continue;
        }
        let transcript = project.join(format!("{session_id}.jsonl"));
        let sidecar = project.join(session_id);
        let file = metadata_if_present(&transcript)?;
        let folder = metadata_if_present(&sidecar)?;
        if file.as_ref().is_some_and(|m| !m.is_file())
            || folder.as_ref().is_some_and(|m| !m.is_dir())
        {
            bail!("Unsafe Claude session path.");
        }
        if !remove {
            if file.is_some() || folder.is_some() {
                bail!("Claude left session files in place.");
            }
            continue;
        }
        if file.is_some() {
            std::fs::remove_file(&transcript)?;
        }
        if folder.is_some() {
            remove_sidecar(&sidecar)?;
        }
    }
    Ok(())
}

fn remove_sidecar(folder: &Path) -> anyhow::Result<()> {
    for entry in std::fs::read_dir(folder)? {
        let path = entry?.path();
        match metadata_if_present(&path)? {
            Some(metadata) if metadata.is_dir() => remove_sidecar(&path)?,
            Some(metadata) if metadata.is_file() => std::fs::remove_file(&path)?,
            _ => bail!("Unsafe or changed Claude sidecar entry."),
        }
    }
    std::fs::remove_dir(folder)?;
    Ok(())
}

/// Asks a short-lived, unsandboxed `codex app-server` to delete the thread. A thread Codex no
/// longer knows counts as deleted.
pub async fn delete_codex_session(session_id: &str) -> anyhow::Result<()> {
    if !is_provider_session_id(session_id) {
        bail!("Invalid Codex session ID.");
    }
    let command = sandbox::WrappedCommand {
        program: crate::providers_runtime::codex_binary(&crate::git::runner_home()),
        args: vec!["app-server".into()],
        ..Default::default()
    };
    let client = CodexClient::spawn(&command, &user_home(), &[])?;
    let confirmed = laravel::task::timeout(
        CODEX_DELETE_TIMEOUT_SECONDS.seconds(),
        confirm_codex_delete(&client, session_id),
    )
    .await;
    client.shutdown().await;
    match confirmed {
        Ok(Ok(())) => Ok(()),
        _ => bail!("Codex did not confirm thread deletion."),
    }
}

async fn confirm_codex_delete(client: &CodexClient, session_id: &str) -> anyhow::Result<()> {
    let initialized: Value = client
        .request(
            "initialize",
            json!({ "clientInfo": { "name": "vekktord", "version": env!("CARGO_PKG_VERSION") } }),
        )
        .await?;
    if !initialized["userAgent"].is_string() {
        bail!("Codex did not initialize.");
    }
    client.notify("initialized", None)?;
    match client
        .request::<_, Value>("thread/delete", json!({ "threadId": session_id }))
        .await
    {
        Ok(result) if result == json!({}) => Ok(()),
        Err(error)
            if error.downcast_ref::<RpcError>().is_some_and(|rpc| {
                rpc.code == CODEX_INVALID_REQUEST
                    && rpc
                        .message
                        .contains(&format!("thread not found: {session_id}"))
            }) =>
        {
            Ok(())
        }
        Ok(_) => bail!("Codex did not confirm thread deletion."),
        Err(error) => Err(error),
    }
}
