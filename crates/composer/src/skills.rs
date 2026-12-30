use gpui_kit::App;
use gpui_kit::Entity;
use gpui_kit::component::input::{InlineToken, InputContent};
use protocol::{Provider, Skill};
use runner_client::Runner;

use crate::models::PROVIDER_NAMES;

/// The runner's skills for the provider the thread runs on; `provider` is `None` on the
/// new-thread screen, where either can still be picked, and then both lists show, each
/// name once.
pub(crate) fn runner_skills(
    runner: &Entity<Runner>,
    provider: Option<Provider>,
    cx: &App,
) -> Vec<Skill> {
    let store = runner.read(cx).store();
    let store = store.read(cx);
    let providers: Vec<Provider> = match provider {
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

/// The skills a `$` mention under the caret offers.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SkillPicker {
    /// Byte offset of the `$`.
    pub start: usize,
    /// What was typed after the `$`.
    pub query: String,
    pub items: Vec<Skill>,
    pub selected: usize,
}

/// The picker for the mention ending at `caret`: `None` outside a mention, when no skill
/// starts with what was typed, or when `start` is the mention Escape dismissed.
pub(crate) fn picker_for(
    text: &str,
    caret: usize,
    skills: &[Skill],
    dismissed: Option<usize>,
) -> Option<SkillPicker> {
    let start = mention_start(text, caret)?;
    if dismissed == Some(start) {
        return None;
    }
    let query = &text[start + 1..caret];
    let items: Vec<Skill> = skills
        .iter()
        .filter(|skill| skill.name.starts_with(query))
        .cloned()
        .collect();
    (!items.is_empty()).then(|| SkillPicker {
        start,
        query: query.to_string(),
        items,
        selected: 0,
    })
}

/// `text` with a chip over every `$name` of a known skill, where the name runs to
/// whitespace or the end of the text.
pub(crate) fn skill_content(text: &str, known: &[Skill]) -> InputContent {
    let mut content = InputContent::new(text.to_string());
    for (start, _) in text.match_indices('$') {
        let name_len = text[start + 1..]
            .find(|c| !is_name_char(c))
            .unwrap_or(text.len() - start - 1);
        let end = start + 1 + name_len;
        let ends_at_word = text[end..].chars().next().is_none_or(char::is_whitespace);
        if name_len == 0
            || !ends_at_word
            || mention_start(text, end) != Some(start)
            || !known.iter().any(|skill| skill.name == text[start + 1..end])
        {
            continue;
        }
        let token = InlineToken::new(&text[start + 1..end], &text[start..end]);
        if let Ok(next) = content.clone().with_token(start..end, token) {
            content = next;
        }
    }
    content
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{Fixture, open_composer_with};
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext};
    use runner_client::test_support::sample_value;

    fn skill(name: &str, description: Option<&str>) -> Skill {
        Skill {
            name: name.into(),
            description: description.map(Into::into),
        }
    }

    /// snapshot.json's Claude provider lists the skill `commit`; this adds `compact`.
    fn open(cx: &mut TestAppContext) -> Fixture {
        let mut snapshot = sample_value("snapshot.json");
        snapshot["providers"][0]["skills"] = serde_json::json!([
            { "name": "commit", "description": "Commit the staged changes" },
            { "name": "compact", "description": "Shrink the context" },
        ]);
        open_composer_with(cx, Some(Provider::Claude), snapshot)
    }

    fn value(fixture: &Fixture, cx: &mut TestAppContext) -> String {
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            window
                .find(fixture.input.clone())
                .value()
                .unwrap_or_default()
                .to_string()
        })
        .unwrap()
    }

    fn picker_shown(fixture: &Fixture, cx: &mut TestAppContext) -> bool {
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            window.try_find("skill-picker-commit").is_some()
        })
        .unwrap()
    }

    /// The input's change events reach the composer on the next turn, so each step settles.
    fn type_text(fixture: &Fixture, cx: &mut TestAppContext, text: &str) {
        cx.update_window(fixture.window, |_, window, cx| window.input(text, cx))
            .unwrap();
        cx.run_until_parked();
    }

    fn press(fixture: &Fixture, cx: &mut TestAppContext, key: &str) {
        cx.update_window(fixture.window, |_, window, cx| window.press(key, cx))
            .unwrap();
        cx.run_until_parked();
    }

    fn focus(fixture: &Fixture, cx: &mut TestAppContext) {
        cx.update_window(fixture.window, |_, window, cx| {
            window.click(fixture.input.clone(), cx)
        })
        .unwrap();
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

    #[test]
    fn picker_opens_only_inside_a_mention() {
        let skills = [skill("commit", None), skill("compact", None)];
        let picker = picker_for("run $co", 7, &skills, None).unwrap();
        assert_eq!(
            (picker.start, picker.query.as_str(), picker.selected),
            (4, "co", 0)
        );
        assert_eq!(picker.items, skills);
        assert_eq!(
            picker_for("run $com", 8, &skills, None).unwrap().items,
            skills
        );
        assert_eq!(
            picker_for("run $comm", 9, &skills, None).unwrap().items,
            [skill("commit", None)]
        );
        assert_eq!(picker_for("costs $5", 8, &skills, None), None);
        assert_eq!(picker_for("run $zz", 7, &skills, None), None);
        assert_eq!(picker_for("run $co", 7, &skills, Some(4)), None);
    }

    #[test]
    fn skill_content_turns_known_mentions_into_chips() {
        let known = [skill("commit", None)];
        let content = skill_content("use $commit then $nope", &known);
        assert_eq!(content.text().as_ref(), "use $commit then $nope");
        let tokens: Vec<_> = content
            .tokens()
            .iter()
            .map(|span| (span.range(), span.token().text().to_string()))
            .collect();
        assert_eq!(tokens, [(4..11, "$commit".to_string())]);
        assert!(skill_content("pay $commit5", &known).tokens().is_empty());
        assert_eq!(skill_content("$commit", &known).tokens().len(), 1);
    }

    #[gpui_kit::test]
    fn dollar_opens_the_picker_and_enter_inserts_a_chip_without_sending(cx: &mut TestAppContext) {
        let fixture = open(cx);
        focus(&fixture, cx);
        type_text(&fixture, cx, "run $comm");
        assert!(picker_shown(&fixture, cx));
        press(&fixture, cx, "enter");
        assert_eq!(value(&fixture, cx), "run $commit ");
        fixture.composer.read_with(cx, |composer, cx| {
            let tokens = composer.input.read(cx).tokens();
            assert_eq!(tokens.len(), 1);
            assert_eq!(tokens[0].range(), 4..11);
        });
        assert!(!picker_shown(&fixture, cx));
        assert!(
            fixture.events.borrow().is_empty(),
            "Enter picks, it does not send"
        );
    }

    #[gpui_kit::test]
    fn the_picker_shows_names_and_descriptions(cx: &mut TestAppContext) {
        let fixture = open(cx);
        focus(&fixture, cx);
        type_text(&fixture, cx, "$co");
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            let painted = crate::tests::painted(window);
            for text in ["commit", "Commit the staged changes", "compact"] {
                assert!(painted.iter().any(|t| t == text), "{text}: {painted:?}");
            }
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn arrows_tab_and_mouse_pick_a_skill(cx: &mut TestAppContext) {
        let fixture = open(cx);
        focus(&fixture, cx);
        type_text(&fixture, cx, "$c");
        press(&fixture, cx, "down");
        press(&fixture, cx, "tab");
        assert_eq!(value(&fixture, cx), "$compact ");
        type_text(&fixture, cx, "and $c");
        assert!(picker_shown(&fixture, cx));
        cx.update_window(fixture.window, |_, window, cx| {
            window.click("skill-picker-commit", cx)
        })
        .unwrap();
        assert_eq!(value(&fixture, cx), "$compact and $commit ");
    }

    #[gpui_kit::test]
    fn escape_dismisses_the_picker_for_that_mention_only(cx: &mut TestAppContext) {
        let fixture = open(cx);
        focus(&fixture, cx);
        type_text(&fixture, cx, "$co");
        assert!(picker_shown(&fixture, cx));
        press(&fixture, cx, "escape");
        assert!(!picker_shown(&fixture, cx));
        type_text(&fixture, cx, "m");
        assert!(!picker_shown(&fixture, cx), "same mention stays closed");
        type_text(&fixture, cx, " $co");
        assert!(picker_shown(&fixture, cx), "a new mention opens it again");
    }

    #[gpui_kit::test]
    fn one_backspace_removes_a_chip(cx: &mut TestAppContext) {
        let fixture = open(cx);
        focus(&fixture, cx);
        type_text(&fixture, cx, "run $comm");
        press(&fixture, cx, "enter");
        press(&fixture, cx, "backspace"); // the space
        press(&fixture, cx, "backspace"); // the chip
        assert_eq!(value(&fixture, cx), "run ");
        fixture.composer.read_with(cx, |composer, cx| {
            assert!(composer.input.read(cx).tokens().is_empty());
        });
    }

    #[gpui_kit::test]
    fn model_command_stays_in_the_desktop(cx: &mut TestAppContext) {
        let f = open(cx);
        type_text(&f, cx, "/model ");
        press(&f, cx, "enter");
        assert_eq!(value(&f, cx), "");
        assert!(f.events.borrow().is_empty());
    }

    #[gpui_kit::test]
    fn slash_and_history_preserve_the_prompt(cx: &mut TestAppContext) {
        let f = open(cx);
        focus(&f, cx);
        type_text(&f, cx, "/compa");
        press(&f, cx, "enter");
        assert_eq!(value(&f, cx), "/compact ");
        press(&f, cx, "enter");
        press(&f, cx, "up");
        assert_eq!(value(&f, cx), "/compact");
        press(&f, cx, "down");
        assert_eq!(value(&f, cx), "");
    }

    #[gpui_kit::test]
    fn the_sent_text_contains_dollar_name(cx: &mut TestAppContext) {
        let fixture = open(cx);
        focus(&fixture, cx);
        type_text(&fixture, cx, "run $comm");
        press(&fixture, cx, "enter");
        type_text(&fixture, cx, "now");
        press(&fixture, cx, "enter");
        assert!(
            matches!(&fixture.events.borrow()[0], crate::ComposerEvent::Submit { content, .. } if content == "run $commit now")
        );
    }
}
