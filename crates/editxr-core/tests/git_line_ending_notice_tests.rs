//! B13-05-01..03: explain byte-only newline changes without changing HEAD diff operations.
use editxr_core::git::diff::{format_readonly_head_diff, MAX_DIFF_LINES_PER_SIDE};

const NOTICE: &str = "Line endings or final newline differ; logical line text is unchanged.";

fn notice_count(lines: &[String]) -> usize {
    lines.iter().filter(|line| line.as_str() == NOTICE).count()
}

// traceability: untraced - B13-05-01 postv1 #662 formatter notice, outside the v1 manifest
// mutant: drop the logical-line equality notice from the real formatter.
#[test]
fn byte_only_newline_changes_are_explained_once_without_claiming_clean() {
    let mut missing_notices = Vec::new();
    for (base, current) in [
        ("same", "same\n"),
        ("same\n", "same"),
        ("café 界🦀", "café 界🦀\n"),
        ("café\n界🦀\n", "café\r\n界🦀\r\n"),
        ("a\r\nb\n", "a\nb\r\n"),
        ("a\r\n", "a"),
        ("\r\n", "\n"),
    ] {
        let output = format_readonly_head_diff("file.md", "1234567890", base, current);
        if notice_count(&output) != 1 {
            missing_notices.push(format!("{base:?} -> {current:?}: {output:?}"));
        }
        assert!(output.iter().any(|line| line == "Lines: +0 -0"));
        assert!(!output
            .iter()
            .any(|line| line.contains("working buffer is clean")));
    }
    assert!(missing_notices.is_empty(), "{missing_notices:#?}");
}

// traceability: untraced - B13-05-02 postv1 #662 byte equality remains the clean criterion
// mutant: add the new notice to byte-identical clean buffers.
#[test]
fn byte_identical_inputs_keep_the_existing_clean_output() {
    for text in ["", "same", "same\n", "界\r\n", "literal\r"] {
        let output = format_readonly_head_diff("f.md", "abcdefghijk", text, text);
        assert_eq!(
            output,
            vec![
                "Read-only HEAD diff (f.md @ abcdefgh) — Up/Down scroll, Esc close",
                "--- a/f.md",
                "+++ b/f.md",
                "Lines: +0 -0",
                "No differences against HEAD (working buffer is clean)",
            ]
        );
    }
}

// traceability: untraced - B13-05-02/03 postv1 #662 literal CR, blank lines and changed text retain their existing operations
// mutant: emit the notice for every raw difference, including changed logical text.
#[test]
fn logical_changes_and_lone_carriage_returns_keep_their_existing_output() {
    for (base, current, summary, hunk, operations) in [
        (
            "old\n",
            "new\n",
            "Lines: +1 -1",
            "@@ -1,1 +1,1 @@",
            vec!["-old", "+new"],
        ),
        (
            "a\n",
            "a\n\n",
            "Lines: +1 -0",
            "@@ -1,1 +1,2 @@",
            vec![" a", "+"],
        ),
        ("", "\n", "Lines: +1 -0", "@@ -1,0 +1,1 @@", vec!["+"]),
        (
            "same\r",
            "same",
            "Lines: +1 -1",
            "@@ -1,1 +1,1 @@",
            vec!["-same\r", "+same"],
        ),
        (
            "a\rb",
            "a\nb",
            "Lines: +2 -1",
            "@@ -1,1 +1,2 @@",
            vec!["-a\rb", "+a", "+b"],
        ),
    ] {
        let output = format_readonly_head_diff("f.md", "123456789", base, current);
        assert_eq!(notice_count(&output), 0, "{output:?}");
        assert_eq!(output[3], summary);
        assert_eq!(output[4], hunk);
        assert_eq!(
            output[5..].iter().map(String::as_str).collect::<Vec<_>>(),
            operations
        );
    }
}

// traceability: untraced - B13-05-01/02 postv1 #662 bounded formatter applies at N and omits unchanged at N+1
// mutant: add the notice to the over-limit omission branch.
#[test]
fn newline_notice_preserves_the_bounded_omission_contract() {
    let base = "same\n".repeat(MAX_DIFF_LINES_PER_SIDE);
    let current = "same\r\n".repeat(MAX_DIFF_LINES_PER_SIDE);
    let output = format_readonly_head_diff("limit.md", "123456789", &base, &current);
    assert_eq!(notice_count(&output), 1);
    assert!(output.iter().any(|line| line == "Lines: +0 -0"));
    assert!(output.iter().any(|line| line == "@@ -1,2000 +1,2000 @@"));
    assert_eq!(
        output
            .iter()
            .filter(|line| line.as_str() == " same")
            .count(),
        MAX_DIFF_LINES_PER_SIDE
    );
    let large = "same\n".repeat(MAX_DIFF_LINES_PER_SIDE + 1);
    let large_crlf = "same\r\n".repeat(MAX_DIFF_LINES_PER_SIDE + 1);
    for (left, right, counts) in [
        (&large[..], &large_crlf[..], "2001 vs 2001"),
        (&large[..], "same", "2001 vs 1"),
        ("same", &large[..], "1 vs 2001"),
        (&large[..], &large[..], "2001 vs 2001"),
    ] {
        let omitted = format_readonly_head_diff("limit.md", "123456789", left, right);
        assert_eq!(omitted.len(), 4, "{omitted:?}");
        assert_eq!(notice_count(&omitted), 0);
        assert_eq!(
            omitted[3],
            format!(
                "Diff omitted: line count ({counts}) exceeds 2000-line limit (4000000 LCS cells)"
            )
        );
    }
}

// traceability: untraced - B13-05-03 postv1 #662 the read-only formatter preserves bytes, headers and unchanged hunk text
// mutant: use logical-line equality for the clean-buffer early return.
#[test]
fn newline_notice_preserves_headers_hunks_and_canonical_input_bytes() {
    let base = String::from("界\r\n🦀\r\n");
    let current = String::from("界\n🦀");
    let before = (base.clone(), current.clone());
    let output = format_readonly_head_diff("+++ 界.md", "123456789abcdef", &base, &current);
    assert_eq!(
        output,
        vec![
            "Read-only HEAD diff (+++ 界.md @ 12345678) — Up/Down scroll, Esc close",
            "--- a/+++ 界.md",
            "+++ b/+++ 界.md",
            "Lines: +0 -0",
            NOTICE,
            "@@ -1,2 +1,2 @@",
            " 界",
            " 🦀",
        ]
    );
    assert_eq!((base, current), before);
}
