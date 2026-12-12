//! Integration tests for F-011 Code Fence Editing (P4 Structured Editing).
//!
//! Enforces:
//! - F-011-UBI-01: Canonical source, revision monotonicity, and single-writer invariants.
//! - F-011-UBI-02: Consistent user-visible state with current buffer revision.
//! - F-011-EVT-01: When focus enters fence, show raw code buffer.
//! - F-011-EVT-02: When language changes, invalidate syntax highlighter cache.
//! - F-011-STA-01: While highlighter is unavailable or slow, render plain code without blocking.
//! - F-011-UNW-01: If highlighting fails, keep the source and editing intact.
//! - Scenarios:
//!   - Edit Rust fence
//!   - Unknown language
//!   - Very large fence
//!   - Change language tag
//!   - Malformed closing fence

use editxr_document::{BufferRevision, DocumentRope, DocumentState};
use editxr_projection::code_fence::{tokenize_line, CodeFenceBlock, HighlighterCache, TokenKind};

/// F-011-EVT-01 & Scenario: Edit Rust fence
///
/// When focus enters fence, shows raw code buffer.
/// Editing Rust code identifies keywords, string literals, numbers, and comments.
#[test]
fn edit_rust_fence() {
    let source = "```rust\nfn main() {\n    let mut count = 42;\n    // Log output\n    println!(\"value: {}\", count);\n}\n```\n";
    let block = CodeFenceBlock::parse(source, true).expect("valid code fence parsed");

    assert_eq!(block.language.as_deref(), Some("rust"));
    assert!(block.is_closed);
    assert!(block.is_focused);

    // F-011-EVT-01: Focused fence exposes raw code buffer
    let mut cache = HighlighterCache::new();
    let raw_view = block.render_view(&mut cache, BufferRevision::INITIAL, None);
    assert_eq!(raw_view[0], "```rust");
    assert_eq!(raw_view[1], "fn main() {");
    assert_eq!(raw_view[raw_view.len() - 1], "```");

    // Syntax highlighting tokenization
    let line1_tokens = tokenize_line(Some("rust"), "fn main() {");
    assert_eq!(line1_tokens[0].kind, TokenKind::Keyword); // "fn"
    assert_eq!(line1_tokens[0].text, "fn");

    let line2_tokens = tokenize_line(Some("rust"), "    let mut count = 42;");
    let kinds: Vec<TokenKind> = line2_tokens.iter().map(|t| t.kind).collect();
    assert!(kinds.contains(&TokenKind::Keyword)); // "let", "mut"
    assert!(kinds.contains(&TokenKind::Number)); // "42"

    let line3_tokens = tokenize_line(Some("rust"), "    // Log output");
    assert_eq!(line3_tokens[1].kind, TokenKind::Comment);

    let line4_tokens = tokenize_line(Some("rust"), "    println!(\"value: {}\", count);");
    let has_string = line4_tokens
        .iter()
        .any(|t| t.kind == TokenKind::StringLiteral);
    assert!(has_string);
}

/// F-011-STA-01 & Scenario: Unknown language
///
/// While syntax highlighter is unavailable for an unknown language,
/// the system gracefully degrades to rendering plain code without blocking input.
#[test]
fn unknown_language() {
    let source = "```custom-unknown-lang-123\nENTITY Alpha -> Beta;\nTRANSITION 500ms;\n```\n";
    let block = CodeFenceBlock::parse(source, false).expect("valid code fence");

    assert_eq!(block.language.as_deref(), Some("custom-unknown-lang-123"));

    let tokens = tokenize_line(block.language.as_deref(), "ENTITY Alpha -> Beta;");
    assert_eq!(tokens.len(), 1);
    assert_eq!(tokens[0].kind, TokenKind::Plain);
    assert_eq!(tokens[0].text, "ENTITY Alpha -> Beta;");

    // Renders cleanly without panic or degradation failure
    let mut cache = HighlighterCache::new();
    let view = block.render_view(&mut cache, BufferRevision::INITIAL, None);
    assert_eq!(view[0], "ENTITY Alpha -> Beta;");
    assert_eq!(view[1], "TRANSITION 500ms;");
}

/// Scenario: Very large fence
///
/// Bounded execution ensures highlighting very large code blocks respects line budgets
/// without blocking editor responsiveness.
#[test]
fn very_large_fence() {
    use std::fmt::Write as _;

    // Generate a 10,000 line code fence
    let mut source = String::from("```rust\n");
    for i in 0..10_000 {
        let _ = writeln!(source, "    let var_{i} = {i};");
    }
    source.push_str("```\n");

    let block = CodeFenceBlock::parse(&source, false).expect("valid large fence");
    assert_eq!(block.lines.len(), 10_000);

    let mut cache = HighlighterCache::new();
    // Bounded budget: only highlight viewport visible lines (e.g. 100 lines)
    let budget = Some(100);
    let view = block.render_view(&mut cache, BufferRevision::INITIAL, budget);

    assert_eq!(
        view.len(),
        100,
        "Rendered view must be bounded by configured budget"
    );
    assert_eq!(cache.cached_lines.len(), 100);
}

/// F-011-EVT-02 & Scenario: Change language tag
///
/// When the language tag changes, syntax highlighter cache is invalidated and tokens reparsed.
#[test]
fn change_language_tag() {
    let mut cache = HighlighterCache::new();
    let code_line = "def process():\n    # python comment\n    return 42";
    let lines: Vec<String> = code_line.lines().map(ToString::to_string).collect();

    // 1. Initial tag: "rust"
    let tokens_rust = cache.get_or_compute(Some("rust"), &lines, BufferRevision::INITIAL, None);
    // In Rust, "def" is not a keyword
    assert_eq!(tokens_rust[0][0].kind, TokenKind::Plain);
    assert_eq!(tokens_rust[0][0].text, "def");

    // 2. Language changed to "python" with same revision: cache is invalidated!
    let tokens_python = cache.get_or_compute(Some("python"), &lines, BufferRevision::INITIAL, None);
    // In Python, "def" is recognized as a Keyword
    assert_eq!(tokens_python[0][0].kind, TokenKind::Keyword);
    assert_eq!(tokens_python[0][0].text, "def");

    // In Python, line 2 comment with # is a comment token
    assert_eq!(tokens_python[1][1].kind, TokenKind::Comment);

    assert_eq!(cache.cached_language.as_deref(), Some("python"));
}

/// Scenario: Malformed closing fence
///
/// When closing fence is missing or malformed, parser isolates the block safely
/// without document corruption.
#[test]
fn malformed_closing_fence() {
    // Missing closing backticks entirely
    let unclosed = "```rust\nfn unclosed() {}\nlet x = 10;\n";
    let block = CodeFenceBlock::parse(unclosed, false).expect("parses gracefully");

    assert_eq!(block.language.as_deref(), Some("rust"));
    assert!(!block.is_closed, "Must record unclosed status");
    assert_eq!(block.lines.len(), 2);
    assert_eq!(block.lines[0], "fn unclosed() {}");

    // Canonical source reconstruction preserves original source fidelity
    let reconstructed = block.raw_source();
    assert_eq!(reconstructed, "```rust\nfn unclosed() {}\nlet x = 10;\n");
}

/// F-011-UNW-01: Highlighting failure keeps source intact
///
/// If syntax highlighting encounters any invalid syntax, the canonical source
/// and editing capability remain completely intact.
#[test]
fn highlighting_failure_keeps_source_intact() {
    let raw_source = "```rust\nfn ??? invalid syntax !!! {{{ \"unclosed string\n```\n";
    let block = CodeFenceBlock::parse(raw_source, false).expect("parsed block");

    let mut cache = HighlighterCache::new();
    let view = block.render_view(&mut cache, BufferRevision::INITIAL, None);

    // Source characters are preserved verbatim in display
    assert_eq!(view[0], "fn ??? invalid syntax !!! {{{ \"unclosed string");
    assert_eq!(block.raw_source(), raw_source);
}

/// F-011-UBI-01 & F-011-UBI-02: Preserves single-writer invariants and revision monotonicity
#[test]
fn code_fence_preserves_single_writer_invariants() {
    let raw_text = "```rust\nfn run() {}\n```\n";
    let doc = DocumentState::new(DocumentRope::from_bytes(raw_text.as_bytes()).unwrap());
    assert_eq!(doc.revision(), BufferRevision::INITIAL);

    // Parse fence block
    let block = CodeFenceBlock::parse(raw_text, false).expect("valid block");
    assert_eq!(block.raw_source(), raw_text);

    // Mutate line 0
    let mut updated_lines = block.lines;
    updated_lines[0] = "fn run() -> bool { true }".to_string();

    let updated_block = CodeFenceBlock {
        lines: updated_lines,
        ..block
    };
    let updated_source = updated_block.raw_source();

    // Replace canonical document
    let new_doc = DocumentState::new(DocumentRope::from_bytes(updated_source.as_bytes()).unwrap());
    assert_eq!(
        new_doc.rope().to_bytes(),
        b"```rust\nfn run() -> bool { true }\n```\n"
    );
    assert_eq!(doc.revision(), BufferRevision::INITIAL);
}

/// F-011-UBI-01: `CommonMark` §4.5 — Four spaces of indent is an indented code block, not a fence (editxr #256, #260, #442).
#[test]
fn code_fence_indented_four_spaces_does_not_open_a_block() {
    let source = "    ```rust\n    fn indented() {}\n    ```\n";
    assert!(CodeFenceBlock::parse(source, false).is_none());

    let tab_source = "\t```rust\n\tfn indented() {}\n\t```\n";
    assert!(CodeFenceBlock::parse(tab_source, false).is_none());
}

/// F-011-UBI-01: `CommonMark` §4.5 — Up to three spaces of indentation opens a valid fence block.
#[test]
fn code_fence_indented_up_to_three_spaces_opens_valid_block() {
    let source = "   ```rust\nfn main() {}\n```\n";
    let block = CodeFenceBlock::parse(source, false).expect("up to 3 spaces opens fence");
    assert_eq!(block.language.as_deref(), Some("rust"));
    assert!(block.is_closed);
}

/// F-011-UBI-02: `CommonMark` §4.5 — Closing fence indentation and info string rules.
#[test]
fn code_fence_closing_fence_commonmark_rules() {
    // A closing fence indented 4 spaces does NOT close the fence.
    let unclosed_by_indent = "```rust\nfn main() {}\n    ```\n";
    let block = CodeFenceBlock::parse(unclosed_by_indent, false).expect("valid open fence");
    assert!(!block.is_closed);
    assert_eq!(block.lines.len(), 2);

    // A closing fence with an info string does NOT close the fence.
    let unclosed_by_info = "```rust\nfn main() {}\n```js\n";
    let block2 = CodeFenceBlock::parse(unclosed_by_info, false).expect("valid open fence");
    assert!(!block2.is_closed);
    assert_eq!(block2.lines.len(), 2);

    // A closing fence with trailing spaces/tabs IS accepted.
    let closed_with_spaces = "```rust\nfn main() {}\n```   \t  \n";
    let block3 = CodeFenceBlock::parse(closed_with_spaces, false).expect("valid open fence");
    assert!(block3.is_closed);
    assert_eq!(block3.lines.len(), 1);
}

/// F-011-UBI-01: tilde parity with core `fence_delimiter` (editxr #260, #442), deviates from
/// `CommonMark` (which allows tildes in a tilde fence's info string). Direct cross-crate parity
/// with `editxr_core::markdown_projection` is asserted in
/// `crates/editxr-core/src/markdown_projection_tests.rs::code_fence_parse_agrees_with_core_fence_delimiter`
/// because `editxr-core` depends on `editxr-projection` (`dependency-direction.toml`).
// traceability: untraced - #442 F-011-UBI-01 features.yaml row blocked (spec/** protected)
#[test]
fn code_fence_run_closed_on_its_own_line_does_not_open_a_block() {
    // Exact limit (delim_len = 3, closing tilde run = 3): rejected to match core fence_delimiter.
    assert!(CodeFenceBlock::parse("~~~rust~~~\n", false).is_none());
    // Limit + 1 (delim_len = 3, closing tilde run = 4): rejected.
    assert!(CodeFenceBlock::parse("~~~foo~~~~\n", false).is_none());
    // Separated closer inside the info string: rejected.
    assert!(CodeFenceBlock::parse("~~~ a ~~~ b\n", false).is_none());
    // A later closing-looking line never rescues a same-line closed tilde run into a block.
    assert!(CodeFenceBlock::parse("~~~rust~~~\nnot code\n~~~\n", false).is_none());
    assert!(CodeFenceBlock::parse("~~~foo~~~~\nnot code\n~~~\n", false).is_none());
    assert!(CodeFenceBlock::parse("~~~ a ~~~ b\nnot code\n~~~\n", false).is_none());
}

/// F-011-UBI-01 control: an opener whose line has no closing tilde run of length `>= delim_len`
/// still opens a block (limit - 1 and zero-tilde info strings).
// traceability: untraced - #442 F-011-UBI-01 features.yaml row blocked (spec/** protected)
#[test]
fn code_fence_opener_that_ends_its_line_still_opens_a_block() {
    let block =
        CodeFenceBlock::parse("~~~rust\nfn main() {}\n~~~\n", false).expect("open tilde fence");
    assert_eq!(block.language.as_deref(), Some("rust"));
    assert!(block.is_closed);
    // Limit - 1 (delim_len = 3, tilde run = 2 in info string) still opens; core fence_delimiter agrees.
    let short_run =
        CodeFenceBlock::parse("~~~foo~~\nbody\n~~~\n", false).expect("short run in info");
    assert_eq!(short_run.language.as_deref(), Some("foo~~"));
    assert!(short_run.is_closed);
    // Limit - 1 for a 4-tilde opener (delim_len = 4, tilde run = 3 in info string) still opens.
    let four_tilde_short = CodeFenceBlock::parse("~~~~foo~~~\nbody\n~~~~\n", false)
        .expect("3-tilde run in 4-tilde fence");
    assert_eq!(four_tilde_short.language.as_deref(), Some("foo~~~"));
    assert!(four_tilde_short.is_closed);
}
