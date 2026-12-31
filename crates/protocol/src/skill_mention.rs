//! `$name` skill mentions in a prompt, shared by the composer and the providers.

pub fn requires_new_turn(text: &str, skills: &[crate::Skill]) -> bool {
    text.trim_start().starts_with('/')
        || !match_mentions(
            text,
            &skills.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
        )
        .is_empty()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mention {
    pub start: usize,
    pub end: usize,
    pub name: String,
}

/// Mentions of the skills in `names`, in text order. A mention is a currency symbol and a name,
/// set off by whitespace or the text edges; amounts like `$5` or `$10k` are not mentions.
pub fn match_mentions(text: &str, names: &[&str]) -> Vec<Mention> {
    let mut mentions = Vec::new();
    let mut previous: Option<char> = None;
    for (start, symbol) in text.char_indices() {
        let after_whitespace = previous.is_none_or(char::is_whitespace);
        previous = Some(symbol);
        if !after_whitespace || !is_currency_symbol(symbol) {
            continue;
        }
        let name_start = start + symbol.len_utf8();
        let Some(name) = mention_name(&text[name_start..]) else {
            continue;
        };
        if names.contains(&name) {
            mentions.push(Mention {
                start,
                end: name_start + name.len(),
                name: name.to_owned(),
            });
        }
    }
    mentions
}

pub fn is_skill_name(name: &str) -> bool {
    mention_name(name) == Some(name)
}

/// The name at the start of `rest`, when it ends at whitespace or the end of the text, contains a
/// letter and is not an amount of money.
fn mention_name(rest: &str) -> Option<&str> {
    let first = rest.chars().next()?;
    if !first.is_ascii_alphanumeric() {
        return None;
    }
    let run_end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '-')))
        .unwrap_or(rest.len());
    let name = &rest[..run_end];
    let followed_by_edge = rest[run_end..]
        .chars()
        .next()
        .is_none_or(char::is_whitespace);
    if !followed_by_edge || !name.chars().any(|c| c.is_ascii_alphabetic()) || is_money(rest) {
        return None;
    }
    Some(name)
}

/// `[0-9][0-9_]*([kKmMbBtT]|[eE][0-9]+)?` followed by whitespace or the end
fn is_money(rest: &str) -> bool {
    let bytes = rest.as_bytes();
    if !bytes.first().is_some_and(u8::is_ascii_digit) {
        return false;
    }
    let mut index = 1;
    while bytes
        .get(index)
        .is_some_and(|b| b.is_ascii_digit() || *b == b'_')
    {
        index += 1;
    }
    match bytes.get(index) {
        Some(b'k' | b'K' | b'm' | b'M' | b'b' | b'B' | b't' | b'T') => index += 1,
        Some(b'e' | b'E') => {
            let digits = bytes[index + 1..]
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .count();
            if digits > 0 {
                index += 1 + digits;
            }
        }
        _ => {}
    }
    rest[index..].chars().next().is_none_or(char::is_whitespace)
}

fn is_currency_symbol(c: char) -> bool {
    matches!(
        c,
        '$' | '¢'
            | '£'
            | '¤'
            | '¥'
            | '֏'
            | '؋'
            | '৲'
            | '৳'
            | '৻'
            | '૱'
            | '௹'
            | '฿'
            | '៛'
            | '\u{20a0}'..='\u{20c0}' | '꠸' | '﷼' | '﹩' | '＄' | '￠' | '￡' | '￥' | '￦'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_need_a_known_name_a_letter_and_whitespace_edges() {
        let names = ["atlas-recall", "commit"];
        let found: Vec<_> = match_mentions(
            "use $atlas-recall then $commit. $5 $10k $commit a$commit",
            &names,
        )
        .into_iter()
        .map(|m| m.name)
        .collect();
        // `$commit.` is followed by '.', `$5`/`$10k` are money, `a$commit` has no whitespace
        // before it; the bare `$commit` matches
        assert_eq!(found, ["atlas-recall", "commit"]);
        assert_eq!(
            match_mentions("$commit", &names)[0],
            Mention {
                start: 0,
                end: 7,
                name: "commit".into()
            }
        );
        assert!(is_skill_name("atlas:recall") && !is_skill_name("123") && !is_skill_name("-x"));
    }

    #[test]
    fn money_and_other_currency_symbols() {
        let names = ["x1", "e5", "a"];
        assert!(match_mentions("$1e5 $10_000k", &names).is_empty());
        assert!(is_skill_name("5a") && !is_skill_name("5k") && !is_skill_name("1e5"));
        let found = match_mentions("€ £x1 ¥a", &names);
        assert_eq!(
            found.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
            ["x1", "a"]
        );
        assert_eq!(found[0].start, "€ ".len());
    }
}

#[test]
fn commands_and_known_skills_wait_for_their_own_turn() {
    let skills = [crate::Skill {
        name: "review".into(),
        description: None,
    }];
    assert!(requires_new_turn(" /compact", &skills));
    assert!(requires_new_turn("run $review", &skills));
    assert!(!requires_new_turn("cost $5", &skills));
}
