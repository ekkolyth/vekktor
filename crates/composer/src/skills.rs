use gpui_kit::component::input::{CompletionProvider, Rope, RopeExt as _};
use gpui_kit::{App, Entity, Result, Task, Window};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionResponse, CompletionTextEdit, TextEdit,
};
use protocol::{Provider, Skill};
use runner_client::Runner;

use crate::models::PROVIDER_NAMES;

/// Lists the runner's skills after a `$`, for the provider the thread runs on.
pub struct SkillCompletions {
    runner: Entity<Runner>,
    /// `None` on the new-thread screen, where either provider can still be picked.
    provider: Option<Provider>,
}

impl SkillCompletions {
    pub fn new(runner: Entity<Runner>, provider: Option<Provider>) -> SkillCompletions {
        SkillCompletions { runner, provider }
    }

    /// Both providers' skills when unlocked, each name once.
    fn skills(&self, cx: &App) -> Vec<Skill> {
        let store = self.runner.read(cx).store();
        let store = store.read(cx);
        let providers: Vec<Provider> = match self.provider {
            Some(provider) => vec![provider],
            None => PROVIDER_NAMES
                .iter()
                .map(|(provider, _)| *provider)
                .collect(),
        };
        let mut skills: Vec<Skill> = Vec::new();
        for status in providers
            .into_iter()
            .filter_map(|provider| store.provider(provider))
        {
            for skill in &status.skills {
                if !skills.iter().any(|known| known.name == skill.name) {
                    skills.push(skill.clone());
                }
            }
        }
        skills
    }
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '-')
}

/// Byte offset of the `$` that opens a mention ending at `offset`: the `$` sits at the
/// text start or after whitespace, and only name characters follow it, the rule the
/// providers use when they rewrite `$name`.
pub(crate) fn mention_start(text: &str, offset: usize) -> Option<usize> {
    let before = text.get(..offset)?;
    let start = before.rfind('$')?;
    let name = &before[start + 1..];
    if !name.chars().all(is_name_char) {
        return None;
    }
    let after_whitespace = before[..start]
        .chars()
        .next_back()
        .is_none_or(char::is_whitespace);
    after_whitespace.then_some(start)
}

impl CompletionProvider for SkillCompletions {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let text = text.to_string();
        let Some(start) = mention_start(&text, offset) else {
            return Task::ready(Ok(CompletionResponse::Array(Vec::new())));
        };
        let prefix = &text[start + 1..offset];
        let rope = Rope::from(text.as_str());
        let range = lsp_types::Range::new(
            rope.offset_to_position(start),
            rope.offset_to_position(offset),
        );
        let items = self
            .skills(cx)
            .into_iter()
            .filter(|skill| skill.name.starts_with(prefix))
            .map(|skill| CompletionItem {
                label: skill.name.clone(),
                detail: skill.description.clone(),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                    range,
                    new_text: format!("${} ", skill.name),
                })),
                ..Default::default()
            })
            .collect();
        Task::ready(Ok(CompletionResponse::Array(items)))
    }

    /// `offset` is where `new_text` was inserted. Every name character asks again, and
    /// `completions` answers empty outside a mention, so ordinary typing opens no menu.
    fn is_completion_trigger(&self, offset: usize, new_text: &str, _: &mut App) -> bool {
        new_text == "$"
            || (!new_text.is_empty() && new_text.chars().all(is_name_char) && offset > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::open_composer;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext};

    #[gpui_kit::test]
    fn dollar_lists_the_runner_skills_and_enter_inserts_without_sending(cx: &mut TestAppContext) {
        // snapshot.json's Claude provider lists the skill "commit".
        let fixture = open_composer(cx, Some(Provider::Claude));
        cx.update_window(fixture.window, |_, window, cx| {
            window.click(fixture.input.clone(), cx);
            window.input("run $co", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            // the menu paints its rows as plain text, so the accepted edit shows which
            // skill it listed
            assert!(
                window.try_find("completion-menu").is_some(),
                "the completion menu opened"
            );
            window.press("enter", cx); // accepts the completion
        })
        .unwrap();
        // the menu inserts the accepted item on its next turn
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find(fixture.input.clone()).value(),
                Some("run $commit ")
            );
        })
        .unwrap();
        assert!(
            fixture.events.borrow().is_empty(),
            "Enter on an open menu accepts it and does not submit"
        );
    }

    #[test]
    fn a_dollar_starts_a_mention_only_at_a_word_start() {
        assert!(mention_start("run $co", 7) == Some(4));
        assert!(mention_start("$", 1) == Some(0));
        assert!(
            mention_start("costs 5$", 8).is_none(),
            "a currency suffix is not a mention"
        );
        assert!(mention_start("run co", 6).is_none());
    }
}
