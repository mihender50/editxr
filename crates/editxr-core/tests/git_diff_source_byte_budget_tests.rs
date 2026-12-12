//! Source byte admission for the read-only HEAD diff formatter (DDB-01..03, editxr#662).

use editxr_core::git::{format_readonly_head_diff, MAX_DIFF_LINES_PER_SIDE};

const CAP: usize = 4_194_304;
const PATH: &str = "notes.md";
const OID: &str = "123456789abcdef";

fn diff(base: &str, current: &str) -> Vec<String> {
    format_readonly_head_diff(PATH, OID, base, current)
}

fn assert_omitted(lines: &[String], base_bytes: usize, current_bytes: usize) {
    assert_eq!(
        lines.len(),
        4,
        "byte omission must contain only three headers and its reason"
    );
    assert_eq!(
        lines[0],
        "Read-only HEAD diff (notes.md @ 12345678) — Up/Down scroll, Esc close"
    );
    assert_eq!(lines[1], "--- a/notes.md");
    assert_eq!(lines[2], "+++ b/notes.md");
    assert_eq!(
        lines[3],
        format!("Diff omitted: source byte count ({base_bytes} vs {current_bytes}) exceeds {CAP}-byte per-side limit")
    );
    assert!(!lines.iter().any(|line| line.starts_with("Lines:")
        || line.starts_with("@@")
        || line.contains("working buffer is clean")));
}

fn summary(lines: &[String]) -> Vec<&str> {
    lines
        .iter()
        .filter(|line| line.starts_with("Lines:"))
        .map(String::as_str)
        .collect()
}

// traceability: untraced - DDB-01 per-side HEAD diff source byte admission is a post-v1 issue #662 increment (EX-662)
#[test]
fn ddb_01_each_side_and_clean_oversize_are_omitted() {
    for len in [CAP - 1, CAP, CAP + 1] {
        let text = "x".repeat(len);
        for (base, current) in [(&text[..], ""), ("", &text[..]), (&text[..], &text[..])] {
            let lines = diff(base, current);
            if len > CAP {
                assert_omitted(&lines, base.len(), current.len());
            } else {
                let expected = if base == current {
                    "Lines: +0 -0"
                } else if base.is_empty() {
                    "Lines: +1 -0"
                } else {
                    "Lines: +0 -1"
                };
                assert_eq!(summary(&lines), vec![expected]);
                assert!(!lines.iter().any(|line| line.starts_with("Diff omitted:")));
            }
        }
    }
}

// traceability: untraced - DDB-02 exact UTF-8 byte boundaries coexist with retained logical-line and byte-equality rules (EX-662)
#[test]
fn ddb_02_utf8_and_line_caps_coexist() {
    for glyph in ["é", "界", "👩"] {
        for len in [CAP - 1, CAP, CAP + 1] {
            let mut text = glyph.repeat(len / glyph.len());
            text.push_str(&"x".repeat(len % glyph.len()));
            assert_eq!(text.len(), len);
            for (base, current) in [("", &text[..]), (&text[..], "")] {
                let lines = diff(base, current);
                if len > CAP {
                    assert_omitted(&lines, base.len(), current.len());
                } else {
                    assert_eq!(
                        summary(&lines),
                        vec![if base.is_empty() {
                            "Lines: +1 -0"
                        } else {
                            "Lines: +0 -1"
                        }]
                    );
                    assert!(!lines.iter().any(|line| line.starts_with("Diff omitted:")));
                }
            }
        }
    }
    let at_line_cap = "same\n".repeat(MAX_DIFF_LINES_PER_SIDE);
    assert_eq!(
        summary(&diff(&at_line_cap, &at_line_cap)),
        vec!["Lines: +0 -0"]
    );
    let over_line_cap = format!("{at_line_cap}same\n");
    for (base, current) in [
        (&over_line_cap[..], ""),
        ("", &over_line_cap[..]),
        (&over_line_cap[..], &over_line_cap[..]),
    ] {
        let lines = diff(base, current);
        assert_eq!(lines.len(), 4);
        assert!(lines[3].starts_with("Diff omitted: line count"));
        assert!(summary(&lines).is_empty());
        assert!(!lines
            .iter()
            .any(|line| line.contains("working buffer is clean")));
    }
    for (base, current) in [("same\r\n", "same\n"), ("same", "same\n")] {
        let lines = diff(base, current);
        assert_eq!(summary(&lines), vec!["Lines: +0 -0"]);
        assert!(lines
            .iter()
            .any(|line| line
                == "Line endings or final newline differ; logical line text is unchanged."));
        assert!(!lines
            .iter()
            .any(|line| line.contains("working buffer is clean")));
    }
    let bytes_before = (at_line_cap.clone(), over_line_cap.clone());
    let _ = diff(&at_line_cap, &over_line_cap);
    assert_eq!((at_line_cap, over_line_cap), bytes_before);
}

// traceability: untraced - DDB-03 oversized source payload is omitted with a stable bounded diagnostic, never a zero-change claim (EX-662)
#[test]
fn ddb_03_omission_does_not_copy_payload() {
    let sentinel = "SOURCE_PAYLOAD_MUST_NOT_BE_FORMATTED";
    let source = format!("{sentinel}{}", "x".repeat(CAP + 1 - sentinel.len()));
    let before = source.clone();
    for (base, current) in [
        (&source[..], ""),
        ("", &source[..]),
        (&source[..], &source[..]),
    ] {
        let lines = diff(base, current);
        assert_omitted(&lines, base.len(), current.len());
        assert!(lines.iter().all(|line| !line.contains(sentinel)));
        assert!(lines.iter().map(String::len).sum::<usize>() < 256);
        assert_eq!(diff(base, current), lines, "omission is deterministic");
    }
    assert_eq!(source, before);
}
