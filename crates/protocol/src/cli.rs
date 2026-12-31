//! What `vktr provider install|update` and the daemon agree on: the result line, the managed
//! Codex layout and its two JSON files, and the output rules both sides apply.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::Provider;
use crate::text::strip_terminal_codes;

/// The longest failure line either side stores.
pub const FAILURE_LINE_LIMIT: usize = 2_000;

/// The last stdout line of `vktr provider install|update`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderInstalled {
    pub provider: Provider,
    pub version: Option<String>,
    pub path: Option<PathBuf>,
}

/// The last stdout line of `vktr launch --json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchOutput {
    pub port: u16,
    pub adopted: bool,
}

/// The managed Codex under the runner home. `vktr provider install|update codex` writes it; the
/// daemon reads it.
pub struct CodexLayout {
    root: PathBuf,
}

impl CodexLayout {
    pub fn new(home: &Path) -> Self {
        Self {
            root: home.join("tools").join("codex"),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn active_file(&self) -> PathBuf {
        self.root.join("active.json")
    }

    pub fn version_dir(&self, version: &str) -> PathBuf {
        self.root.join(version)
    }

    pub fn complete_file(&self, version: &str) -> PathBuf {
        self.version_dir(version).join(".install-complete.json")
    }

    pub fn binary(&self, version: &str) -> PathBuf {
        self.version_dir(version)
            .join("bin")
            .join(platform::exe_name("codex"))
    }
}

/// `active.json`: which installed version the daemon runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexActive {
    pub version: String,
}

/// `<version>/.install-complete.json`, written last so a half-extracted folder never counts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexInstallComplete {
    pub version: String,
    pub target: String,
    pub sha256: String,
}

/// `2.1.30 (Claude Code)` → `2.1.30`.
pub fn parse_claude_version(out: &str) -> Option<String> {
    let (version, rest) = split_version(out.trim())?;
    let rest = rest.strip_suffix("(Claude Code)")?;
    (rest.len() > rest.trim_start().len() && rest.trim().is_empty()).then(|| version.to_owned())
}

/// `codex-cli 0.166.0` → `0.166.0`.
pub fn parse_codex_version(out: &str) -> Option<String> {
    let rest = out.trim().strip_prefix("codex-cli")?;
    let trimmed = rest.trim_start();
    if trimmed.len() == rest.len() {
        return None;
    }
    let (version, rest) = split_version(trimmed)?;
    rest.is_empty().then(|| version.to_owned())
}

/// A leading `<digits>.<digits>.<digits>` and what follows it.
fn split_version(text: &str) -> Option<(&str, &str)> {
    let mut end = 0;
    for part in 0..3 {
        if part > 0 {
            end += text[end..].strip_prefix('.').map(|_| 1)?;
        }
        let digits = text[end..]
            .find(|character: char| !character.is_ascii_digit())
            .unwrap_or(text.len() - end);
        if digits == 0 {
            return None;
        }
        end += digits;
    }
    Some((&text[..end], &text[end..]))
}

/// Mentions `error`, `failed`, `denied`, `cannot` or `not found`, in any case.
pub fn is_error_line(line: &str) -> bool {
    let line = line.to_lowercase();
    ["error", "failed", "denied", "cannot", "not found"]
        .iter()
        .any(|word| line.contains(word))
}

pub fn last_error_line(output: &str) -> Option<String> {
    clean_lines(output)
        .filter(|line| is_error_line(line))
        .last()
        .map(|line| cut(&line))
}

/// The last error line, else the last line.
pub fn failure_line(output: &str) -> Option<String> {
    last_error_line(output).or_else(|| clean_lines(output).last().map(|line| cut(&line)))
}

/// Lines split on `\r` and `\n`, terminal codes stripped, trimmed, empties skipped.
fn clean_lines(output: &str) -> impl Iterator<Item = String> + '_ {
    output
        .split(['\r', '\n'])
        .map(|line| strip_terminal_codes(line).trim().to_owned())
        .filter(|line| !line.is_empty())
}

fn cut(line: &str) -> String {
    line.chars().take(FAILURE_LINE_LIMIT).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_parse_like_ekkoos() {
        assert_eq!(
            parse_claude_version("2.1.30 (Claude Code)\n").as_deref(),
            Some("2.1.30")
        );
        assert_eq!(
            parse_codex_version("codex-cli 0.166.0").as_deref(),
            Some("0.166.0")
        );
        assert_eq!(parse_claude_version("garbage"), None);
        assert_eq!(parse_claude_version("2.1 (Claude Code)"), None);
    }

    #[test]
    fn version_parsing_needs_whitespace_and_nothing_after() {
        assert_eq!(parse_claude_version("2.1.30(Claude Code)"), None);
        assert_eq!(parse_claude_version("2.1.30 (Claude Code) extra"), None);
        assert_eq!(parse_claude_version("v2.1.30 (Claude Code)"), None);
        assert_eq!(parse_codex_version("codex-cli0.166.0"), None);
        assert_eq!(parse_codex_version("codex-cli 0.166.0-alpha"), None);
        assert_eq!(
            parse_codex_version("  codex-cli \t 10.0.1 \n").as_deref(),
            Some("10.0.1")
        );
    }

    #[test]
    fn the_failure_line_prefers_the_last_error_line() {
        assert_eq!(
            failure_line("installing\r\nError: permission denied\nTry running claude doctor\n")
                .as_deref(),
            Some("Error: permission denied")
        );
        assert_eq!(
            failure_line("\u{1b}[31mstill going\u{1b}[0m\n\n").as_deref(),
            Some("still going")
        );
        assert_eq!(last_error_line("still going\n"), None);
        assert_eq!(
            failure_line(&format!("error {}", "x".repeat(3000)))
                .unwrap()
                .chars()
                .count(),
            FAILURE_LINE_LIMIT
        );
        assert_eq!(failure_line("  \n"), None);
    }

    #[test]
    fn the_codex_layout_matches_the_samples() {
        let layout = CodexLayout::new(Path::new("/h"));
        assert_eq!(
            layout.active_file(),
            Path::new("/h/tools/codex/active.json")
        );
        assert_eq!(
            layout.complete_file("0.166.0"),
            Path::new("/h/tools/codex/0.166.0/.install-complete.json")
        );
        assert_eq!(
            layout.binary("0.166.0"),
            Path::new("/h/tools/codex/0.166.0/bin").join(platform::exe_name("codex"))
        );
        let active: CodexActive =
            serde_json::from_str(include_str!("../testdata/contracts/cli-codex-active.json"))
                .unwrap();
        assert_eq!(active.version, "0.166.0");
        let complete: CodexInstallComplete = serde_json::from_str(include_str!(
            "../testdata/contracts/cli-codex-install-complete.json"
        ))
        .unwrap();
        assert_eq!(
            (complete.version.as_str(), complete.sha256.len()),
            ("0.166.0", 64)
        );
    }
}
