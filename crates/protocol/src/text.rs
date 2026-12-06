const ESC: char = '\u{1b}';
const CSI: char = '\u{9b}';
const BEL: char = '\u{7}';
const ST: char = '\u{9c}';

/// Removes terminal control sequences the way Node's `util.stripVTControlCharacters` does.
pub fn strip_terminal_codes(text: &str) -> String {
    if !text.contains([ESC, CSI]) {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut kept = String::with_capacity(text.len());
    let mut unterminated_from = None;
    let mut index = 0;
    while index < chars.len() {
        match sequence_end(&chars, index, &mut unterminated_from) {
            Some(end) => index = end,
            None => {
                kept.push(chars[index]);
                index += 1;
            }
        }
    }
    kept
}

/// The last `limit` characters of `text`.
pub fn last_chars(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    text.chars().skip(count.saturating_sub(limit)).collect()
}

/// Where the sequence starting at `start` ends, tried in the pattern's order: an OSC up to its
/// first terminator, else a CSI-style sequence.
fn sequence_end(
    chars: &[char],
    start: usize,
    unterminated_from: &mut Option<usize>,
) -> Option<usize> {
    let introducer = *chars.get(start)?;
    if introducer != ESC && introducer != CSI {
        return None;
    }
    if introducer == ESC
        && chars.get(start + 1) == Some(&']')
        && let Some(end) = string_terminator_end(chars, start + 2, unterminated_from)
    {
        return Some(end);
    }
    let mut position = start + 1;
    while chars
        .get(position)
        .is_some_and(|c| matches!(c, '[' | ']' | '(' | ')' | '#' | ';' | '?'))
    {
        position += 1;
    }
    for first in (1..=4).rev() {
        if digits(chars, position, first)
            && let Some(end) = parameters_end(chars, position + first)
        {
            return Some(end);
        }
    }
    final_end(chars, position)
}

// once a search finds no terminator, no later start can find one either, so a run of
// unterminated OSC introducers stays linear instead of rescanning to the end each time
fn string_terminator_end(
    chars: &[char],
    from: usize,
    unterminated_from: &mut Option<usize>,
) -> Option<usize> {
    if unterminated_from.is_some_and(|known| from >= known) {
        return None;
    }
    let end = (from..chars.len()).find_map(|index| match chars[index] {
        BEL | ST => Some(index + 1),
        ESC if chars.get(index + 1) == Some(&'\\') => Some(index + 2),
        _ => None,
    });
    if end.is_none() {
        *unterminated_from = Some(from);
    }
    end
}

/// `(?:[;:]\d{0,4})*` then the final character, longest first like the regex's greedy loop.
/// Backtracking uses an explicit stack because the input length, and so the depth, is unbounded.
fn parameters_end(chars: &[char], start: usize) -> Option<usize> {
    // Each frame is a separator position and how many digit counts (4 down to 0) are still untried.
    let mut frames: Vec<(usize, usize)> = Vec::new();
    let mut entering = Some(start);
    loop {
        if let Some(position) = entering.take() {
            if chars.get(position).is_some_and(|c| matches!(c, ';' | ':')) {
                frames.push((position, 5));
            } else if let Some(end) = final_end(chars, position) {
                return Some(end);
            }
        }
        let (position, untried) = frames.last_mut()?;
        if *untried > 0 {
            *untried -= 1;
            let count = *untried;
            if digits(chars, *position + 1, count) {
                entering = Some(*position + 1 + count);
            }
        } else {
            let position = *position;
            frames.pop();
            if let Some(end) = final_end(chars, position) {
                return Some(end);
            }
        }
    }
}

fn digits(chars: &[char], from: usize, count: usize) -> bool {
    chars
        .get(from..from + count)
        .is_some_and(|run| run.iter().all(char::is_ascii_digit))
}

/// `[\dA-PR-TZcf-nq-uy=><~]`
fn final_end(chars: &[char], position: usize) -> Option<usize> {
    let c = *chars.get(position)?;
    let is_final = c.is_ascii_digit()
        || matches!(c, 'A'..='P' | 'R'..='T' | 'Z' | 'c' | 'f'..='n' | 'q'..='u' | 'y' | '=' | '>' | '<' | '~');
    is_final.then_some(position + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_codes_are_stripped_as_node_strips_them() {
        // Each expected value is Node's `util.stripVTControlCharacters` output for the input.
        let cases = [
            ("\u{1b}[31mred\u{1b}[0m \u{1b}]0;title\u{7}done", "red done"),
            (
                "\u{1b}]8;;https://example.com\u{1b}\\link\u{1b}]8;;\u{1b}\\",
                "link",
            ),
            ("\u{9b}31mred", "red"),
            ("\u{1b}]0;unterminated", "nterminated"),
            ("\u{1b}[1;2", ""),
            ("\u{1b}[12345x", "x"),
            ("a\u{1b}Zb", "ab"),
            ("\u{1b}(Bok", "ok"),
            ("\u{1b}[?25lok", "ok"),
            ("\u{1b}]0;t\u{9c}x", "x"),
            ("lone \u{1b}", "lone \u{1b}"),
            ("\u{1b}[38:2:255:0:0mrgb", "rgb"),
            ("plain text", "plain text"),
        ];
        for (input, expected) in cases {
            assert_eq!(strip_terminal_codes(input), expected, "{input:?}");
        }
    }

    #[test]
    fn a_long_parameter_list_does_not_overflow_the_stack() {
        let input = format!("\u{1b}[{}x", "1;".repeat(200_000));
        let stripped = std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(move || strip_terminal_codes(&input))
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(stripped, ";x");
    }

    #[test]
    fn many_unterminated_osc_introducers_strip_in_linear_time() {
        let input = "\u{1b}]".repeat(100_000);
        let started = std::time::Instant::now();
        assert_eq!(strip_terminal_codes(&input), input);
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "took {elapsed:?}"
        );
    }

    #[test]
    fn last_chars_counts_characters_not_bytes() {
        let long = format!("{}{}", "a".repeat(10), "é".repeat(2_000));
        assert_eq!(last_chars(&long, 2_000), "é".repeat(2_000));
        assert_eq!(last_chars("short", 2_000), "short");
    }
}
