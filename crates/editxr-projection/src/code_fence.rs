//! Code Fence Editing and bounded syntax highlighting (F-011, P4 Structured Editing).
//!
//! Provides source-faithful code fence representation with syntax highlighting,
//! focused raw-buffer editing, cache invalidation on language change, graceful
//! degradation on unknown languages or malformed closing delimiters, and bounded
//! execution on very large code blocks.

use editxr_document::BufferRevision;

/// Syntax token classification for code fence highlighting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenKind {
    /// Language keyword (e.g. `fn`, `let`, `def`, `class`).
    Keyword,
    /// String literal (e.g. `"hello"`).
    StringLiteral,
    /// Comment (e.g. `// comment` or `# comment`).
    Comment,
    /// Numeric literal (e.g. `42`, `3.14`).
    Number,
    /// Structural punctuation or operator (e.g. `{`, `}`, `(`, `)`, `;`).
    Punctuation,
    /// Plain unstyled code text or identifier.
    Plain,
}

/// A highlighted token within a line of code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HighlightedToken {
    /// The token string slice.
    pub text: String,
    /// Token syntax classification.
    pub kind: TokenKind,
    /// Column start index in bytes within the line.
    pub byte_offset: usize,
}

/// Parsed code fence block model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeFenceBlock {
    /// Opening delimiter string (sequence of backticks or tildes).
    pub delimiter: String,
    /// Language identifier tag (e.g. "rust", "python") if present.
    pub language: Option<String>,
    /// Raw code lines between opening and closing delimiters.
    pub lines: Vec<String>,
    /// Whether the code fence was closed with a matching closing delimiter.
    pub is_closed: bool,
    /// Whether the fence currently has editor cursor focus.
    pub is_focused: bool,
}

/// How many columns of leading whitespace `line` has. A tab advances to the
/// next multiple of four, matching `CommonMark` §4.5 and `editxr-core::markdown_projection`.
fn indent_columns(line: &str) -> usize {
    let mut cols = 0;
    for c in line.chars() {
        match c {
            ' ' => cols += 1,
            '\t' => cols += 4 - (cols % 4),
            _ => break,
        }
    }
    cols
}

// Each source character is examined at most once, including near-closing runs.
fn contains_delimiter_run(
    chars: impl Iterator<Item = char>,
    delimiter: char,
    length: usize,
) -> bool {
    let mut run = 0;
    for c in chars {
        if c == delimiter {
            run += 1;
            if run >= length {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

impl CodeFenceBlock {
    /// Parse a code fence block from Markdown source text.
    ///
    /// If the closing delimiter is missing or malformed, parsing recovers gracefully
    /// and isolates the code block with `is_closed: false` (Scenario: Malformed closing fence).
    #[must_use]
    pub fn parse(source: &str, is_focused: bool) -> Option<Self> {
        let raw_lines: Vec<&str> = source.lines().collect();
        if raw_lines.is_empty() {
            return None;
        }

        let first_line = raw_lines[0];
        // CommonMark §4.5: at most three spaces of indent. Four is an indented code block, not a fence (editxr #256, #260, #442).
        if indent_columns(first_line) >= 4 {
            return None;
        }

        let first = first_line.trim_start_matches([' ', '\t']);
        let delim_char = if first.starts_with("```") {
            '`'
        } else if first.starts_with("~~~") {
            '~'
        } else {
            return None;
        };

        let delim_len = first.chars().take_while(|&c| c == delim_char).count();
        if delim_len < 3 {
            return None;
        }

        let delimiter = delim_char.to_string().repeat(delim_len);
        let rest_after_delim = &first[delim_len..];
        let lang_part = rest_after_delim.trim();
        // Tilde parity with core fence_delimiter (editxr #260, #442), deviates from CommonMark
        // (which allows tildes in a tilde fence's info string): reject an opening line when
        // rest_after_delim contains a run of delim_char with length >= delim_len.
        let closes_here = delim_char == '~'
            && contains_delimiter_run(rest_after_delim.chars(), delim_char, delim_len);
        if closes_here {
            return None;
        }
        // CommonMark §4.5: backtick fences cannot contain backticks in the info string.
        if delim_char == '`' && lang_part.contains('`') {
            return None;
        }
        let language = if lang_part.is_empty() {
            None
        } else {
            Some(lang_part.to_string())
        };

        let mut lines = Vec::new();
        let mut is_closed = false;

        for line in &raw_lines[1..] {
            // CommonMark §4.5: closing fence can be indented up to three spaces.
            if indent_columns(line) < 4 {
                let trimmed_start = line.trim_start_matches([' ', '\t']);
                if trimmed_start.starts_with(&delimiter) {
                    let run_len = trimmed_start
                        .chars()
                        .take_while(|&c| c == delim_char)
                        .count();
                    let rest = &trimmed_start[run_len..];
                    // Closing fence may not contain an info string; only spaces or tabs.
                    if run_len >= delim_len && rest.trim_matches([' ', '\t']).is_empty() {
                        is_closed = true;
                        break;
                    }
                }
            }
            lines.push((*line).to_string());
        }

        Some(Self {
            delimiter,
            language,
            lines,
            is_closed,
            is_focused,
        })
    }

    /// Reconstructs the canonical raw Markdown source for this code fence.
    #[must_use]
    pub fn raw_source(&self) -> String {
        let mut out = String::new();
        out.push_str(&self.delimiter);
        if let Some(ref lang) = self.language {
            out.push_str(lang);
        }
        out.push('\n');
        for l in &self.lines {
            out.push_str(l);
            out.push('\n');
        }
        if self.is_closed {
            out.push_str(&self.delimiter);
            out.push('\n');
        }
        out
    }

    /// Renders the view lines for display.
    ///
    /// When focus enters fence, shows raw code buffer (F-011-EVT-01).
    /// When unfocused, renders projected formatted code.
    pub fn render_view(
        &self,
        cache: &mut HighlighterCache,
        revision: BufferRevision,
        budget: Option<usize>,
    ) -> Vec<String> {
        if self.is_focused {
            // F-011-EVT-01: When focus enters fence, show raw code buffer
            let mut raw_view = Vec::new();
            let mut header = self.delimiter.clone();
            if let Some(ref lang) = self.language {
                header.push_str(lang);
            }
            raw_view.push(header);
            raw_view.extend(self.lines.clone());
            if self.is_closed {
                raw_view.push(self.delimiter.clone());
            }
            raw_view
        } else {
            // Unfocused: render highlighted tokens into display lines
            let token_lines =
                cache.get_or_compute(self.language.as_deref(), &self.lines, revision, budget);
            token_lines
                .iter()
                .map(|line| {
                    let mut s = String::new();
                    for tok in line {
                        s.push_str(&tok.text);
                    }
                    s
                })
                .collect()
        }
    }
}

/// Tokenizer cache for syntax-highlighted code fences.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct HighlighterCache {
    /// Cached language tag.
    pub cached_language: Option<String>,
    /// Cached buffer revision.
    pub cached_revision: BufferRevision,
    /// Cached tokenized lines.
    pub cached_lines: Vec<Vec<HighlightedToken>>,
}

impl HighlighterCache {
    /// Create a new empty highlighter cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Retrieves cached tokens or recomputes them if language or revision has changed.
    ///
    /// F-011-EVT-02: When language changes, invalidates syntax highlighter cache.
    /// Scenario: Very large fence: limits tokenization to `budget` lines.
    pub fn get_or_compute(
        &mut self,
        language: Option<&str>,
        lines: &[String],
        revision: BufferRevision,
        budget: Option<usize>,
    ) -> &[Vec<HighlightedToken>] {
        let lang_opt = language.map(ToString::to_string);
        let cache_valid = self.cached_language == lang_opt && self.cached_revision == revision;

        if !cache_valid {
            // Cache invalidation (F-011-EVT-02)
            self.cached_language = lang_opt;
            self.cached_revision = revision;
            let line_limit = budget.map_or(lines.len(), |b| b.min(lines.len()));
            let mut tokenized = Vec::with_capacity(line_limit);

            for line in &lines[..line_limit] {
                tokenized.push(tokenize_line(language, line));
            }

            self.cached_lines = tokenized;
        }

        &self.cached_lines
    }
}

/// Tokenizes a single line of code according to language syntax rules.
///
/// Falls back gracefully to `TokenKind::Plain` for unknown languages or syntax failures
/// (F-011-STA-01, F-011-UNW-01, Scenario: Unknown language).
#[must_use]
pub fn tokenize_line(language: Option<&str>, line: &str) -> Vec<HighlightedToken> {
    match language {
        Some("rust" | "rs") => tokenize_rust_line(line),
        Some("python" | "py") => tokenize_python_line(line),
        _ => {
            // Unknown language or plain text: single unhighlighted token (Scenario: Unknown language)
            vec![HighlightedToken {
                text: line.to_string(),
                kind: TokenKind::Plain,
                byte_offset: 0,
            }]
        }
    }
}

fn tokenize_rust_line(line: &str) -> Vec<HighlightedToken> {
    const RUST_KEYWORDS: &[&str] = &[
        "as", "break", "const", "continue", "crate", "else", "enum", "extern", "false", "fn",
        "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref",
        "return", "self", "Self", "static", "struct", "super", "trait", "true", "type", "unsafe",
        "use", "where", "while",
    ];

    tokenize_c_family(line, RUST_KEYWORDS)
}

#[allow(clippy::too_many_lines)]
fn tokenize_python_line(line: &str) -> Vec<HighlightedToken> {
    const PYTHON_KEYWORDS: &[&str] = &[
        "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del",
        "elif", "else", "except", "False", "finally", "for", "from", "global", "if", "import",
        "in", "is", "lambda", "None", "nonlocal", "not", "or", "pass", "raise", "return", "True",
        "try", "while", "with", "yield",
    ];

    let mut tokens = Vec::new();
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    let mut byte_offset = 0;

    while i < chars.len() {
        let ch = chars[i];

        // Python comments starting with #
        if ch == '#' {
            let comment_text: String = chars[i..].iter().collect();
            tokens.push(HighlightedToken {
                text: comment_text,
                kind: TokenKind::Comment,
                byte_offset,
            });
            break;
        }

        // Strings
        if ch == '"' || ch == '\'' {
            let quote = ch;
            let mut j = i + 1;
            while j < chars.len() && chars[j] != quote {
                if chars[j] == '\\' && j + 1 < chars.len() {
                    j += 1;
                }
                j += 1;
            }
            if j < chars.len() {
                j += 1;
            }
            let text: String = chars[i..j].iter().collect();
            let len_bytes = text.len();
            tokens.push(HighlightedToken {
                text,
                kind: TokenKind::StringLiteral,
                byte_offset,
            });
            byte_offset += len_bytes;
            i = j;
            continue;
        }

        // Identifiers / keywords
        if ch.is_alphabetic() || ch == '_' {
            let mut j = i + 1;
            while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            let word: String = chars[i..j].iter().collect();
            let kind = if PYTHON_KEYWORDS.contains(&word.as_str()) {
                TokenKind::Keyword
            } else {
                TokenKind::Plain
            };
            let len_bytes = word.len();
            tokens.push(HighlightedToken {
                text: word,
                kind,
                byte_offset,
            });
            byte_offset += len_bytes;
            i = j;
            continue;
        }

        // Numbers
        if ch.is_ascii_digit() {
            let mut j = i + 1;
            while j < chars.len() && (chars[j].is_ascii_digit() || chars[j] == '.') {
                j += 1;
            }
            let num: String = chars[i..j].iter().collect();
            let len_bytes = num.len();
            tokens.push(HighlightedToken {
                text: num,
                kind: TokenKind::Number,
                byte_offset,
            });
            byte_offset += len_bytes;
            i = j;
            continue;
        }

        // Punctuation / Operators
        if "()[]{}:,;=+-*/%".contains(ch) {
            tokens.push(HighlightedToken {
                text: ch.to_string(),
                kind: TokenKind::Punctuation,
                byte_offset,
            });
            byte_offset += ch.len_utf8();
            i += 1;
            continue;
        }

        // Whitespace and other plain chars
        let mut j = i + 1;
        while j < chars.len()
            && !chars[j].is_alphanumeric()
            && chars[j] != '_'
            && chars[j] != '"'
            && chars[j] != '\''
            && chars[j] != '#'
            && !"()[]{}:,;=+-*/%".contains(chars[j])
        {
            j += 1;
        }
        let text: String = chars[i..j].iter().collect();
        let len_bytes = text.len();
        tokens.push(HighlightedToken {
            text,
            kind: TokenKind::Plain,
            byte_offset,
        });
        byte_offset += len_bytes;
        i = j;
    }

    tokens
}

#[allow(clippy::too_many_lines)]
fn tokenize_c_family(line: &str, keywords: &[&str]) -> Vec<HighlightedToken> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    let mut byte_offset = 0;

    while i < chars.len() {
        let ch = chars[i];

        // Line comment
        if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            let comment: String = chars[i..].iter().collect();
            tokens.push(HighlightedToken {
                text: comment,
                kind: TokenKind::Comment,
                byte_offset,
            });
            break;
        }

        // Strings
        if ch == '"' {
            let mut j = i + 1;
            while j < chars.len() && chars[j] != '"' {
                if chars[j] == '\\' && j + 1 < chars.len() {
                    j += 1;
                }
                j += 1;
            }
            if j < chars.len() {
                j += 1;
            }
            let text: String = chars[i..j].iter().collect();
            let len_bytes = text.len();
            tokens.push(HighlightedToken {
                text,
                kind: TokenKind::StringLiteral,
                byte_offset,
            });
            byte_offset += len_bytes;
            i = j;
            continue;
        }

        // Identifiers and keywords
        if ch.is_alphabetic() || ch == '_' {
            let mut j = i + 1;
            while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            let word: String = chars[i..j].iter().collect();
            let kind = if keywords.contains(&word.as_str()) {
                TokenKind::Keyword
            } else {
                TokenKind::Plain
            };
            let len_bytes = word.len();
            tokens.push(HighlightedToken {
                text: word,
                kind,
                byte_offset,
            });
            byte_offset += len_bytes;
            i = j;
            continue;
        }

        // Numbers
        if ch.is_ascii_digit() {
            let mut j = i + 1;
            while j < chars.len() && (chars[j].is_ascii_digit() || chars[j] == '.') {
                j += 1;
            }
            let num: String = chars[i..j].iter().collect();
            let len_bytes = num.len();
            tokens.push(HighlightedToken {
                text: num,
                kind: TokenKind::Number,
                byte_offset,
            });
            byte_offset += len_bytes;
            i = j;
            continue;
        }

        // Punctuation
        if "{}()[]:;,.<>+-*/&|=!%".contains(ch) {
            tokens.push(HighlightedToken {
                text: ch.to_string(),
                kind: TokenKind::Punctuation,
                byte_offset,
            });
            byte_offset += ch.len_utf8();
            i += 1;
            continue;
        }

        // Plain / whitespace
        let mut j = i + 1;
        while j < chars.len()
            && !chars[j].is_alphanumeric()
            && chars[j] != '_'
            && chars[j] != '"'
            && !(chars[j] == '/' && j + 1 < chars.len() && chars[j + 1] == '/')
            && !"{}()[]:;,.<>+-*/&|=!%".contains(chars[j])
        {
            j += 1;
        }
        let text: String = chars[i..j].iter().collect();
        let len_bytes = text.len();
        tokens.push(HighlightedToken {
            text,
            kind: TokenKind::Plain,
            byte_offset,
        });
        byte_offset += len_bytes;
        i = j;
    }

    tokens
}

#[cfg(test)]
mod fence_run_tests {
    use super::{contains_delimiter_run, CodeFenceBlock};
    use std::cell::Cell;

    // traceability: untraced - #442 duplicate-parser work bound; manifest protected outside slice authority
    #[test]
    fn code_fence_long_info_runs_are_scanned_once() {
        for length in [3, 4, 512, 100_000] {
            let short_run = "~".repeat(length - 1);
            let info = format!(" {short_run} 🦀 {short_run}");
            let visited = Cell::new(0);
            let chars = info.chars().inspect(|_| visited.set(visited.get() + 1));
            assert!(!contains_delimiter_run(chars, '~', length));
            assert_eq!(
                visited.get(),
                info.chars().count(),
                "suffixes must not be rescanned"
            );

            let opening = "~".repeat(length);
            let source = format!("{opening}{info}\nbody\n{opening}\n");
            let block = CodeFenceBlock::parse(&source, false).expect("short runs still open");
            assert!(block.is_closed);
            assert_eq!(block.delimiter.len(), length);
            assert!(CodeFenceBlock::parse(&format!("{opening} {opening}\n"), false).is_none());
            let ticks = "`".repeat(length);
            assert!(CodeFenceBlock::parse(&format!("{ticks} {ticks}\n"), false).is_none());
        }
    }
}
