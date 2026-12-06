use std::sync::LazyLock;

use protocol::text::{last_chars, strip_terminal_codes};
use regex::Regex;

pub const DIAGNOSTIC_LIMIT: usize = 2_000;
pub const REDACTED: &str = "[redacted]";

static CREDENTIAL_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|_)(?:KEY|TOKEN|SECRET|PASSWORD|CREDENTIALS?)$").expect("valid pattern")
});
// `\w` in the JS originals is ASCII.
static WHOLE_TOKENS: LazyLock<[Regex; 3]> = LazyLock::new(|| {
    [
        r"\bsk-[A-Za-z0-9_-]+",
        r"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})",
        r"\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+",
    ]
    .map(|pattern| Regex::new(pattern).expect("valid pattern"))
});
static PREFIXED_TOKENS: LazyLock<[Regex; 2]> = LazyLock::new(|| {
    [
        r"(?i)(\bBearer\s+)[A-Za-z0-9_.~+/-]+=*",
        r"(?i)(\b(?:access_token|refresh_token|id_token)=|[?&]code=)[^\s&#]+",
    ]
    .map(|pattern| Regex::new(pattern).expect("valid pattern"))
});

/// Values of variables whose name says they hold a credential.
pub fn environment_credentials(vars: impl IntoIterator<Item = (String, String)>) -> Vec<String> {
    vars.into_iter()
        .filter(|(name, value)| !value.is_empty() && CREDENTIAL_NAME.is_match(name))
        .map(|(_, value)| value)
        .collect()
}

/// The credential step alone: each known value replaced, longest first. Turn output uses this,
/// because it must not lose token-shaped text the agent writes.
pub fn redact_values(text: &str, values: &[String]) -> String {
    let mut values: Vec<&str> = values
        .iter()
        .map(String::as_str)
        .filter(|value| !value.is_empty())
        .collect();
    values.sort_by_key(|value| std::cmp::Reverse(value.len()));
    values.dedup();
    let mut safe = text.to_owned();
    for value in values {
        safe = safe.replace(value, REDACTED);
    }
    safe
}

pub fn redact(message: &str, credentials: &[String]) -> String {
    let mut safe = redact_values(message, credentials);
    for pattern in WHOLE_TOKENS.iter() {
        safe = pattern.replace_all(&safe, REDACTED).into_owned();
    }
    for pattern in PREFIXED_TOKENS.iter() {
        safe = pattern
            .replace_all(&safe, format!("${{1}}{REDACTED}"))
            .into_owned();
    }
    safe
}

/// A failure message safe to store and show: formatting stripped, the process's credentials and
/// known token shapes redacted, the last 2,000 characters kept.
pub fn diagnostic(message: &str) -> String {
    let process = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)));
    let credentials = environment_credentials(process);
    last_chars(
        &redact(&strip_terminal_codes(message), &credentials),
        DIAGNOSTIC_LIMIT,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_token_shapes_are_redacted() {
        let cases = [
            ("key sk-proj_abc-123 here", "key [redacted] here"),
            (
                "push: ghp_ABCDEFGHIJKLMNOPQRSTuvwx denied",
                "push: [redacted] denied",
            ),
            ("jwt eyJhbGciOi.eyJzdWIiOi.c2lnbmF0dXJl", "jwt [redacted]"),
            (
                "Authorization: bearer abc.def~ghi==",
                "Authorization: bearer [redacted]",
            ),
            (
                "GET /cb?code=4/0AbC&state=x",
                "GET /cb?code=[redacted]&state=x",
            ),
            ("refresh_token=r1.r2 next", "refresh_token=[redacted] next"),
        ];
        for (input, expected) in cases {
            assert_eq!(redact(input, &[]), expected, "{input}");
        }
    }

    #[test]
    fn credential_values_are_replaced_longest_first() {
        let credentials = vec!["abc".to_owned(), "abcdef".to_owned(), String::new()];
        assert_eq!(
            redact_values("abcdef then abc", &credentials),
            "[redacted] then [redacted]"
        );
        assert_eq!(
            redact("abcdef then abc", &credentials),
            "[redacted] then [redacted]"
        );
    }

    #[test]
    fn redact_values_leaves_token_shapes_alone() {
        let text = "use sk-proj_abc-123 with Bearer abc.def and hunter2";
        assert_eq!(
            redact_values(text, &["hunter2".to_owned()]),
            "use sk-proj_abc-123 with Bearer abc.def and [redacted]"
        );
    }

    #[test]
    fn credentials_come_from_secret_looking_names() {
        let vars = [
            ("API_KEY", "k1"),
            ("GITHUB_TOKEN", "t1"),
            ("db_password", "p1"),
            ("KEYBOARD", "no"),
            ("PATH", "/bin"),
            ("EMPTY_SECRET", ""),
        ];
        let found =
            environment_credentials(vars.map(|(name, value)| (name.to_owned(), value.to_owned())));
        assert_eq!(found, vec!["k1", "t1", "p1"]);
    }

    #[test]
    fn a_diagnostic_strips_terminal_codes() {
        // Node's `stripVTControlCharacters` rules (`protocol::text`).
        assert_eq!(
            diagnostic("\u{1b}[31mvekktor-setup-failed\u{1b}[0m"),
            "vekktor-setup-failed"
        );
    }

    #[test]
    fn a_diagnostic_keeps_its_last_two_thousand_characters() {
        let long = format!("{}{}", "a".repeat(10), "é".repeat(DIAGNOSTIC_LIMIT));
        assert_eq!(diagnostic(&long), "é".repeat(DIAGNOSTIC_LIMIT));
        assert_eq!(diagnostic("short"), "short");
    }
}
