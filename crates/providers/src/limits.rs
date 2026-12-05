pub const MAX_OUTPUT_BYTES: usize = 32 * 1024;
pub const MAX_EVENTS_BYTES: usize = 256 * 1024;
/// The most bytes a subagent task's description, summary, type or last tool keeps.
pub const TASK_TEXT_LIMIT: usize = 2048;

const MARKER: &str = "\n… [truncated] …\n";

/// Keeps the head and the tail of `text` on character boundaries so the result fits `limit` bytes.
/// A limit too small for the marker leaves nothing.
pub fn truncate_middle(text: &str, limit: usize) -> (String, bool) {
    if text.len() <= limit {
        return (text.to_owned(), false);
    }
    if limit < MARKER.len() {
        return (String::new(), true);
    }
    let bytes = text.as_bytes();
    let keep = (limit - MARKER.len()) / 2;
    let mut head = keep;
    let mut tail = bytes.len() - keep;
    // a UTF-8 continuation byte cannot start either edge of a slice
    while head > 0 && bytes[head] & 0xc0 == 0x80 {
        head -= 1;
    }
    while tail < bytes.len() && bytes[tail] & 0xc0 == 0x80 {
        tail += 1;
    }
    (format!("{}{MARKER}{}", &text[..head], &text[tail..]), true)
}

pub fn cap_output(text: &str) -> (String, bool) {
    truncate_middle(
        &protocol::text::strip_terminal_codes(text),
        MAX_OUTPUT_BYTES,
    )
}

/// The bytes of tool output one message may still store. After the first cut nothing more fits.
pub struct EventsBudget {
    remaining: usize,
}

impl EventsBudget {
    pub fn new() -> Self {
        Self {
            remaining: MAX_EVENTS_BYTES,
        }
    }

    pub fn take(&mut self, text: &str) -> (String, bool) {
        let (kept, cut) = truncate_middle(text, self.remaining);
        self.remaining = if cut { 0 } else { self.remaining - kept.len() };
        (kept, cut)
    }
}

impl Default for EventsBudget {
    fn default() -> Self {
        Self::new()
    }
}

pub fn cap_task_text(text: &str) -> String {
    truncate_middle(text, TASK_TEXT_LIMIT).0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_unchanged() {
        assert_eq!(truncate_middle("hello", 5), ("hello".into(), false));
    }

    #[test]
    fn keeps_head_and_tail_on_utf8_boundaries() {
        let text = "é".repeat(40); // 80 bytes
        let (out, truncated) = truncate_middle(&text, 40);
        assert!(truncated);
        assert!(out.contains("\n… [truncated] …\n"));
        assert!(out.len() <= 40 + 2);
        assert!(out.starts_with('é') && out.ends_with('é'));
    }

    #[test]
    fn limit_below_marker_is_empty() {
        assert_eq!(
            truncate_middle("abcdefghijklmnopqrstuvwxyz", 4),
            (String::new(), true)
        );
    }

    #[test]
    fn cap_output_strips_ansi_then_caps_at_32k() {
        assert_eq!(cap_output("\u{1b}[31mred\u{1b}[0m"), ("red".into(), false));
        let (out, truncated) = cap_output(&"x".repeat(40 * 1024));
        assert!(truncated && out.len() <= MAX_OUTPUT_BYTES);
    }

    #[test]
    fn events_budget_zeroes_everything_after_the_first_budget_cut() {
        let mut budget = EventsBudget::new();
        let big = "y".repeat(200 * 1024);
        assert!(!budget.take(&big).1);
        let (second, cut) = budget.take(&big);
        assert!(cut && second.len() < 64 * 1024);
        assert_eq!(budget.take("small"), (String::new(), true));
    }
}
