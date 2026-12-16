//! Enter inside a markdown list item starts the next item, as the harness composer does.

/// Replace `start..end` of the text with `text`; the caret goes to the end of `text`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ListEdit {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

/// The edit a newline at `caret` should become when the caret's line is a list item
/// (`- item` or `1. item`, any indent): the next item, or an emptied line when the
/// item has no text. `None` for any other line, or a caret inside the marker.
pub(crate) fn continue_list(value: &str, caret: usize) -> Option<ListEdit> {
    let line_start = value.get(..caret)?.rfind('\n').map_or(0, |at| at + 1);
    let line_end = value[caret..]
        .find('\n')
        .map_or(value.len(), |at| caret + at);
    let line = &value[line_start..line_end];

    let content_start = line.len() - line.trim_start().len();
    let indent = &line[..content_start];
    let rest = &line[content_start..];
    let (marker, after_marker) = if let Some(after) = rest.strip_prefix('-') {
        ("-".to_string(), after)
    } else {
        let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let after = rest[digits..].strip_prefix('.')?;
        let number: u64 = rest[..digits].parse().ok()?;
        (format!("{}.", number.checked_add(1)?), after)
    };
    let item = after_marker.strip_prefix(' ')?;
    let marker_end = line.len() - item.len();
    if caret - line_start < marker_end {
        return None;
    }
    if item.is_empty() {
        return Some(ListEdit {
            start: line_start,
            end: line_end,
            text: String::new(),
        });
    }
    Some(ListEdit {
        start: caret,
        end: caret,
        text: format!("\n{indent}{marker} "),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `input` has the caret marked `|`; the result marks where the caret ends up.
    fn apply(input: &str) -> Option<String> {
        let caret = input.find('|').unwrap();
        let value = input.replacen('|', "", 1);
        let edit = continue_list(&value, caret)?;
        let mut result = value;
        result.replace_range(edit.start..edit.end, &edit.text);
        result.insert(edit.start + edit.text.len(), '|');
        Some(result)
    }

    #[test]
    fn continues_lists() {
        for (input, output) in [
            ("- some text|", "- some text\n- |"),
            ("23. step|", "23. step\n24. |"),
            ("  - nested|", "  - nested\n  - |"),
            ("1. first\n2. second|", "1. first\n2. second\n3. |"),
            ("- split| here", "- split\n- | here"),
            ("- done\n- |", "- done\n|"),
            ("9. |", "|"),
        ] {
            assert_eq!(apply(input).as_deref(), Some(output), "{input:?}");
        }
    }

    #[test]
    fn leaves_non_list_lines_alone() {
        for input in ["plain text|", "-no space|", "2.no space|", "-| item"] {
            assert_eq!(apply(input), None, "{input:?}");
        }
    }
}
