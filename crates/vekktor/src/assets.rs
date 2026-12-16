use std::borrow::Cow;

use gpui_kit::assets::AllAssets;
use gpui_kit::{AssetSource, Result, SharedString};

const CLAUDE_LOGO: &[u8] = include_bytes!("../assets/icons/claude.svg");
const CODEX_LOGO: &[u8] = include_bytes!("../assets/icons/codex.svg");

/// The harness logos, then the full Lucide catalog the views use.
pub struct VekktorAssets;

impl AssetSource for VekktorAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match path {
            "icons/claude.svg" => Ok(Some(Cow::Borrowed(CLAUDE_LOGO))),
            "icons/codex.svg" => Ok(Some(Cow::Borrowed(CODEX_LOGO))),
            _ => AllAssets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = AllAssets.list(path)?;
        paths.extend(
            ["icons/claude.svg", "icons/codex.svg"]
                .into_iter()
                .filter(|logo| logo.starts_with(path))
                .map(SharedString::from),
        );
        Ok(paths)
    }
}
