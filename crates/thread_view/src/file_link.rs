/// A file path a reply mentions, with the 1-based line it points at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileLink {
    pub path: String,
    pub line: Option<u32>,
}

const KNOWN_EXTENSIONS: &[&str] = &[
    "ts", "tsx", "js", "jsx", "mjs", "cjs", "json", "md", "mdx", "go", "rs", "py", "lua", "swift",
    "kt", "sh", "css", "html", "yml", "yaml", "toml", "sql", "txt",
];

/// A URL scheme is letters, digits, `+`, `.` and `-` before a `:`, unless only a line number
/// (`a.ts:10`, `a.ts:10:4`) follows.
fn has_scheme(text: &str) -> bool {
    let Some((scheme, rest)) = text.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    let starts_with_letter = chars.next().is_some_and(|c| c.is_ascii_alphabetic());
    starts_with_letter
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
        && !is_line_suffix(rest)
}

/// `<digits>` or `<digits>:<digits>`.
fn is_line_suffix(text: &str) -> bool {
    let mut parts = text.split(':');
    let all_digits = |part: &str| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit());
    match (parts.next(), parts.next(), parts.next()) {
        (Some(line), None, _) => all_digits(line),
        (Some(line), Some(column), None) => all_digits(line) && all_digits(column),
        _ => false,
    }
}

/// The line of a trailing `:<line>` or `:<line>:<column>`, and the path before it.
fn split_line_suffix(path: &str) -> (&str, Option<u32>) {
    path.match_indices(':')
        .find(|(ix, _)| is_line_suffix(&path[ix + 1..]))
        .map_or((path, None), |(ix, _)| {
            let line = path[ix + 1..]
                .split(':')
                .next()
                .and_then(|n| n.parse().ok());
            (&path[..ix], line)
        })
}

pub(crate) fn find_file_link(text: &str) -> Option<FileLink> {
    let text = text.trim();
    if text.is_empty() || text.chars().any(char::is_whitespace) || has_scheme(text) {
        return None;
    }
    let (before_fragment, fragment) = match text.split_once('#') {
        Some((before, fragment)) => (before, Some(fragment)),
        None => (text, None),
    };
    let path_and_line = before_fragment
        .split_once('?')
        .map_or(before_fragment, |(path, _)| path);
    let (path, colon_line) = split_line_suffix(path_and_line);
    if path.is_empty() || !is_known_file(path) {
        return None;
    }
    let fragment_line = fragment
        .and_then(|fragment| fragment.strip_prefix('L'))
        .filter(|digits| !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()))
        .and_then(|digits| digits.parse().ok());
    Some(FileLink {
        path: path.to_string(),
        line: colon_line.or(fragment_line),
    })
}

fn is_known_file(path: &str) -> bool {
    path.contains('/') || KNOWN_EXTENSIONS.contains(&extension_of(path).as_str())
}

pub(crate) fn directory_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(directory, _)| directory)
}

/// The text after the last `.` of the file name, or the whole lowercased name without one.
pub(crate) fn extension_of(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.')
        .map_or(name, |(_, extension)| extension)
        .to_lowercase()
}

/// Makes a markdown link in the file at `file_directory` an absolute `/`-rooted path; links
/// with a scheme, an anchor or a leading `/` come back unchanged.
pub(crate) fn resolve_relative_link(url: &str, file_directory: &str) -> String {
    if url.is_empty() || url.starts_with('/') || url.starts_with('#') || has_scheme(url) {
        return url.to_string();
    }
    let suffix_start = url.find(['#', '?']).unwrap_or(url.len());
    let (link_path, suffix) = url.split_at(suffix_start);
    let mut segments: Vec<&str> = file_directory
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    for segment in link_path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    format!("/{}{suffix}", segments.join("/"))
}

/// The path to open for a link `resolve_relative_link` produced: worktree-relative when the open
/// file's path is, and untouched when the open file's path is absolute.
pub(crate) fn viewed_file_link_path(resolved: &str, open_path: &str) -> String {
    if resolved.starts_with('/') && !resolved.starts_with("//") && !open_path.starts_with('/') {
        resolved[1..].to_string()
    } else {
        resolved.to_string()
    }
}

/// One piece of Markdown text, in reading order; the pieces of a document join back into it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Segment<'a> {
    /// Text outside code, ending at a code span or the end of its line.
    Prose(&'a str),
    /// A fence line, or a line inside a fenced block, with its newline.
    Fence(&'a str),
    /// An inline code span: the text between its `ticks` backticks, and the whole span.
    Code {
        ticks: usize,
        text: &'a str,
        full: &'a str,
    },
}

/// Splits `markdown` at fenced blocks (``` or ~~~) and inline code spans. A span closes on the
/// next backtick run of exactly the length of the one that opened it; spans do not cross lines.
pub(crate) fn segments(markdown: &str) -> Vec<Segment<'_>> {
    let mut segments = Vec::new();
    let mut fence: Option<&str> = None;
    for line in markdown.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let marker = ["```", "~~~"]
            .into_iter()
            .find(|marker| trimmed.starts_with(marker));
        match (fence, marker) {
            (Some(open), Some(marker)) if open == marker => fence = None,
            (None, Some(marker)) => fence = Some(marker),
            _ => {}
        }
        if fence.is_some() || marker.is_some() {
            segments.push(Segment::Fence(line));
        } else {
            push_line_segments(line, &mut segments);
        }
    }
    segments
}

fn push_line_segments<'a>(line: &'a str, segments: &mut Vec<Segment<'a>>) {
    let mut prose_start = 0;
    let mut at = 0;
    while let Some(found) = line[at..].find('`') {
        let open = at + found;
        let ticks = backtick_run(&line[open..]);
        let after_open = open + ticks;
        match closing_run(&line[after_open..], ticks) {
            Some(close) => {
                let close = after_open + close;
                if prose_start < open {
                    segments.push(Segment::Prose(&line[prose_start..open]));
                }
                segments.push(Segment::Code {
                    ticks,
                    text: &line[after_open..close],
                    full: &line[open..close + ticks],
                });
                at = close + ticks;
                prose_start = at;
            }
            None => at = after_open,
        }
    }
    if prose_start < line.len() {
        segments.push(Segment::Prose(&line[prose_start..]));
    }
}

fn backtick_run(text: &str) -> usize {
    text.chars().take_while(|c| *c == '`').count()
}

/// The index of the first backtick run in `text` that is exactly `ticks` long.
fn closing_run(text: &str, ticks: usize) -> Option<usize> {
    let mut at = 0;
    while let Some(found) = text[at..].find('`') {
        let start = at + found;
        let length = backtick_run(&text[start..]);
        if length == ticks {
            return Some(start);
        }
        at = start + length;
    }
    None
}

/// Rewrites each inline code span (outside fenced blocks and link text) that holds a file path
/// into a link to that path, since a `TextView` has no click hook for inline code.
pub(crate) fn link_inline_file_paths(markdown: &str) -> String {
    let mut output = String::with_capacity(markdown.len());
    // `[` still open on the current line, so a span there is already inside link text.
    let mut open_brackets = 0usize;
    for segment in segments(markdown) {
        match segment {
            Segment::Fence(text) => output.push_str(text),
            Segment::Prose(text) => {
                output.push_str(text);
                for character in text.chars() {
                    match character {
                        '[' => open_brackets += 1,
                        ']' => open_brackets = open_brackets.saturating_sub(1),
                        '\n' => open_brackets = 0,
                        _ => {}
                    }
                }
            }
            Segment::Code { ticks, text, full } => {
                let linkable = ticks == 1
                    && open_brackets == 0
                    && !text.contains(['(', ')', '<', '>', '[', ']'])
                    && find_file_link(text).is_some();
                if linkable {
                    output.push_str(&format!("[`{text}`]({text})"));
                } else {
                    output.push_str(full);
                }
            }
        }
    }
    output
}

/// Opens web and mail links in the system's handler; any other scheme is ignored.
pub(crate) fn open_external_link(url: &str, cx: &mut gpui_kit::App) {
    if ["http:", "https:", "mailto:"]
        .iter()
        .any(|scheme| url.starts_with(scheme))
    {
        cx.open_url(url);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(path: &str, line: Option<u32>) -> Option<FileLink> {
        Some(FileLink {
            path: path.to_string(),
            line,
        })
    }

    #[test]
    fn finds_paths_with_lines() {
        let cases = [
            (
                "apps/web/src/components/code/code-thread.tsx:52",
                link("apps/web/src/components/code/code-thread.tsx", Some(52)),
            ),
            ("src/a.ts:10:4", link("src/a.ts", Some(10))),
            ("src/a.ts#L42", link("src/a.ts", Some(42))),
            ("docs/x.md#setup", link("docs/x.md", None)),
            ("docs/x.md?plain=1", link("docs/x.md", None)),
            ("docs/x.md?plain=1#setup", link("docs/x.md", None)),
            ("src/a.ts?plain=1#L42", link("src/a.ts", Some(42))),
            (
                ".agents/atlas/docs/specs/2026-12-02-x.md",
                link(".agents/atlas/docs/specs/2026-12-02-x.md", None),
            ),
            ("package.json", link("package.json", None)),
            ("/repo/src/a.ts", link("/repo/src/a.ts", None)),
            ("apps/web/Dockerfile", link("apps/web/Dockerfile", None)),
            ("src/LICENSE", link("src/LICENSE", None)),
            ("crates/foo/Cargo.lock", link("crates/foo/Cargo.lock", None)),
        ];
        for (text, expected) in cases {
            assert_eq!(find_file_link(text), expected, "{text}");
        }
    }

    #[test]
    fn rejects_text_that_is_not_a_file() {
        for text in [
            "https://github.com/x",
            "http://localhost:3000/a.ts",
            "mailto:a@b.com",
            "#section",
            "git status",
            "src/my file.ts",
            "useState",
            "v1.2",
            "",
            ":12",
        ] {
            assert_eq!(find_file_link(text), None, "{text}");
        }
    }

    #[test]
    fn inline_code_paths_become_links() {
        let markdown = "Edit `src/b.rs:9` and `git status`, not ``a.rs``.\n```\n`src/c.rs`\n```\nSee [`d.md`](d.md) and `e.md` too";
        assert_eq!(
            link_inline_file_paths(markdown),
            "Edit [`src/b.rs:9`](src/b.rs:9) and `git status`, not ``a.rs``.\n```\n`src/c.rs`\n```\nSee [`d.md`](d.md) and [`e.md`](e.md) too"
        );
    }

    #[test]
    fn code_inside_link_text_is_not_linked_again() {
        assert_eq!(
            link_inline_file_paths("[see `a.rs`](https://x.dev) and `b.rs`"),
            "[see `a.rs`](https://x.dev) and [`b.rs`](b.rs)"
        );
        assert_eq!(
            link_inline_file_paths("`a``b` `c.rs`\n~~~\n`d.rs`\n~~~\n`e.rs`"),
            "`a``b` [`c.rs`](c.rs)\n~~~\n`d.rs`\n~~~\n[`e.rs`](e.rs)"
        );
    }

    #[test]
    fn reads_extension_and_directory() {
        assert_eq!(extension_of("docs/README.MD"), "md");
        assert_eq!(extension_of("apps/v1.2/Makefile"), "makefile");
        assert_eq!(directory_of("apps/web/src/a.ts"), "apps/web/src");
        assert_eq!(directory_of("a.ts"), "");
    }

    #[test]
    fn resolves_relative_links() {
        let cases = [
            ("b.md", "docs/specs", "/docs/specs/b.md"),
            ("./b.md", "docs/specs", "/docs/specs/b.md"),
            ("../plans/x.md", "docs/specs", "/docs/plans/x.md"),
            ("../../x.md", "docs/specs", "/x.md"),
            ("sub/c.md", "docs/specs", "/docs/specs/sub/c.md"),
            ("a/./b/../c.md", "docs", "/docs/a/c.md"),
            ("b.md", "", "/b.md"),
            ("../x.md#L3", "docs/specs", "/docs/x.md#L3"),
            ("b.md#intro", "docs", "/docs/b.md#intro"),
            ("b.md:7", "docs", "/docs/b.md:7"),
            ("../../../x.md", "docs", "/x.md"),
            ("../x.md", "", "/x.md"),
            (
                "https://example.com/a.md",
                "docs",
                "https://example.com/a.md",
            ),
            ("mailto:a@b.com", "docs", "mailto:a@b.com"),
            ("#section", "docs", "#section"),
            ("/docs/x.md", "docs", "/docs/x.md"),
            ("//example.com/x", "docs", "//example.com/x"),
            ("", "docs", ""),
        ];
        for (url, directory, expected) in cases {
            assert_eq!(resolve_relative_link(url, directory), expected, "{url}");
        }
    }

    #[test]
    fn viewed_link_paths_follow_the_open_file() {
        assert_eq!(
            viewed_file_link_path("/docs/b.md", "docs/a.md"),
            "docs/b.md"
        );
        assert_eq!(
            viewed_file_link_path("/home/agent/wt/docs/b.md", "/home/agent/wt/docs/a.md"),
            "/home/agent/wt/docs/b.md"
        );
        assert_eq!(
            viewed_file_link_path("https://example.com/a.md", "docs/a.md"),
            "https://example.com/a.md"
        );
    }
}
