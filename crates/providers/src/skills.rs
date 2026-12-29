use protocol::skill_mention::{is_skill_name, match_mentions};
use std::path::{Path, PathBuf};

pub const CLAUDE_ROOT: &str = ".claude/skills";
pub const CODEX_ROOT: &str = ".agents/skills";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillRef {
    pub name: String,
    pub description: Option<String>,
    pub path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeDispatch {
    /// the whole prompt with mentions as `/name`; `None` when nothing precedes the last mention
    pub leading_text: Option<String>,
    /// `/name` and the text after it
    pub command_text: String,
}

/// Claude expands one skill per message, and only when `/name` starts a text block, so the last
/// mention gets its own block and earlier ones stay inline as plain `/name`.
pub fn plan_claude_dispatch(prompt: &str, skills: &[SkillRef]) -> Option<ClaudeDispatch> {
    let mentions = match_mentions(prompt, &skill_names(skills));
    let last = mentions.last()?;
    let mut inline = String::new();
    let mut cursor = 0;
    for mention in &mentions {
        inline.push_str(&prompt[cursor..mention.start]);
        inline.push('/');
        inline.push_str(&mention.name);
        cursor = mention.end;
    }
    inline.push_str(&prompt[cursor..]);
    let has_leading_text = !prompt[..last.start].trim().is_empty();
    Some(ClaudeDispatch {
        leading_text: has_leading_text.then(|| inline.trim_end().to_owned()),
        command_text: format!("/{}{}", last.name, &prompt[last.end..])
            .trim_end()
            .to_owned(),
    })
}

/// The mentioned skills, each once, in order of first mention.
pub fn codex_skill_items(prompt: &str, skills: &[SkillRef]) -> Vec<SkillRef> {
    let mut items: Vec<SkillRef> = Vec::new();
    for mention in match_mentions(prompt, &skill_names(skills)) {
        let known = items.iter().any(|item| item.name == mention.name);
        if let Some(skill) = skills.iter().find(|skill| skill.name == mention.name)
            && !known
        {
            items.push(skill.clone());
        }
    }
    items
}

fn skill_names(skills: &[SkillRef]) -> Vec<&str> {
    skills.iter().map(|skill| skill.name.as_str()).collect()
}

/// The invocable skills under `root`: one folder (or link) each, holding a `SKILL.md`. A skill is
/// named by its frontmatter `name`, else its folder; the first of a name wins.
pub fn scan(root: &Path) -> Vec<SkillRef> {
    if root.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut folders: Vec<_> = entries
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_type()
                .is_ok_and(|kind| kind.is_dir() || kind.is_symlink())
        })
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    folders.sort();

    let mut skills: Vec<SkillRef> = Vec::new();
    for folder in folders {
        let path = root.join(&folder).join("SKILL.md");
        if !path.symlink_metadata().is_ok_and(|m| m.is_file())
            || !platform::canonicalize(&path).is_ok_and(|p| p.starts_with(root))
        {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let front = frontmatter(&text);
        let value = |key: &str| {
            front
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
        };
        let hidden = value("user-invocable").is_some_and(|v| {
            matches!(
                v.to_lowercase().as_str(),
                "false" | "no" | "off" | "n" | "0"
            )
        });
        let name = value("name").filter(|v| !v.is_empty()).unwrap_or(&folder);
        if hidden || !is_skill_name(name) || skills.iter().any(|skill| skill.name == name) {
            continue;
        }
        skills.push(SkillRef {
            name: name.to_owned(),
            description: value("description")
                .filter(|v| !v.is_empty())
                .map(str::to_owned),
            path,
        });
    }
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

/// Top-level single-line `key: value` pairs between the leading `---` lines, quotes stripped.
fn frontmatter(text: &str) -> Vec<(String, String)> {
    let mut lines = text.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return Vec::new();
    }
    let mut pairs = Vec::new();
    for line in lines {
        if line.trim_end() == "---" {
            break;
        }
        if line.starts_with([' ', '\t']) {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        let unquoted = ['"', '\'']
            .iter()
            .find_map(|quote| value.strip_prefix(*quote)?.strip_suffix(*quote))
            .unwrap_or(value);
        pairs.push((key.trim().to_owned(), unquoted.trim().to_owned()));
    }
    pairs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(name: &str) -> SkillRef {
        SkillRef {
            name: name.into(),
            description: None,
            path: PathBuf::from("/skills").join(name),
        }
    }

    #[test]
    fn claude_dispatch_gives_the_last_mention_its_own_block() {
        let skills = [skill("atlas"), skill("commit")];
        assert_eq!(
            plan_claude_dispatch("use $atlas then $commit now", &skills),
            Some(ClaudeDispatch {
                leading_text: Some("use /atlas then /commit now".into()),
                command_text: "/commit now".into()
            })
        );
        assert_eq!(
            plan_claude_dispatch("$commit fix it ", &skills),
            Some(ClaudeDispatch {
                leading_text: None,
                command_text: "/commit fix it".into()
            })
        );
        assert_eq!(plan_claude_dispatch("no skills here", &skills), None);
    }

    #[test]
    fn codex_items_are_unique_by_name() {
        let skills = [skill("atlas"), skill("commit")];
        let items = codex_skill_items("$commit and $atlas and $commit", &skills);
        assert_eq!(
            items.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["commit", "atlas"]
        );
    }

    #[test]
    fn scan_reads_frontmatter_and_skips_non_invocable() {
        let root = tempfile::tempdir().unwrap();
        for (dir, body) in [
            ("b-skill", "---\nname: beta\ndescription: \"Second\"\n---\n"),
            ("a-skill", "---\ndescription: First\n---\n"),
            ("hidden", "---\nuser-invocable: no\n---\n"),
            ("bad name!", ""),
        ] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
            std::fs::write(root.path().join(dir).join("SKILL.md"), body).unwrap();
        }
        let found: Vec<_> = scan(root.path())
            .into_iter()
            .map(|s| (s.name, s.description))
            .collect();
        assert_eq!(
            found,
            [
                ("a-skill".into(), Some("First".into())),
                ("beta".into(), Some("Second".into()))
            ]
        );
    }
}
