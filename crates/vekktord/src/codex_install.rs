use std::path::{Path, PathBuf};

use laravel::cache;
use laravel::http::client;
use laravel::time::ToSpan;
use protocol::cli::{CodexActive, CodexInstallComplete, CodexLayout};
use serde::Deserialize;

const LATEST_URL: &str = "https://registry.npmjs.org/@openai/codex/latest";
const LATEST_KEY: &str = "codex-latest";
// a failed lookup keeps showing the last version it found
const LATEST_KNOWN_KEY: &str = "codex-latest-known";

/// The managed Codex the runner runs: the active version, finished installing, with its binary
/// in place.
pub fn executable(home: &Path) -> Option<PathBuf> {
    let layout = CodexLayout::new(home);
    let version = installed_version(home)?;
    let complete: CodexInstallComplete =
        serde_json::from_slice(&std::fs::read(layout.complete_file(&version)).ok()?).ok()?;
    let binary = layout.binary(&version);
    (complete.version == version && binary.is_file()).then_some(binary)
}

pub fn installed_version(home: &Path) -> Option<String> {
    let active = std::fs::read(CodexLayout::new(home).active_file()).ok()?;
    serde_json::from_slice::<CodexActive>(&active)
        .ok()
        .map(|active| active.version)
}

/// The newest upstream release, looked up at most once an hour.
pub async fn latest() -> Option<String> {
    let cached = cache::remember(LATEST_KEY, 1.hour(), async || {
        let fetched = fetch().await;
        if let Some(version) = &fetched {
            cache::put(LATEST_KNOWN_KEY, version, 30.days()).await?;
            return Ok(fetched);
        }
        cache::get::<String>(LATEST_KNOWN_KEY).await
    })
    .await;
    match cached {
        Ok(version) => version,
        Err(error) => {
            tracing::warn!(error = %error, "failed to read codex latest version");
            None
        }
    }
}

#[derive(Deserialize)]
struct Release {
    version: String,
}

async fn fetch() -> Option<String> {
    let response = client::get(LATEST_URL).timeout(20.seconds()).await;
    let release = match response {
        Ok(response) if response.successful() => response.json::<Release>().ok(),
        Ok(_) | Err(_) => None,
    };
    if release.is_none() {
        tracing::warn!("failed to fetch codex latest version");
    }
    release.map(|release| release.version)
}
