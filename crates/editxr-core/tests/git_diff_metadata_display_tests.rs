//! Read-only HEAD diff metadata display escaping and 1,024-scalar label cap (`r1167-662-head-diff-metadata-display-escaping`, `DMD-01..03`).

use editxr_core::git::diff::format_readonly_head_diff;

const MAX_DISPLAY_LABEL_SCALARS: usize = 1_024;

// traceability: untraced - #662 DMD-01 C0/DEL/C1 and bidi controls in path and abbreviated OID are visibly escaped in all three headers
// mutant: use raw display_path in one of the three headers or leave unsafe abbreviated OID scalars unescaped
#[test]
fn dmd_01_controls_are_visible_header_data() {
    let raw_path = String::from(
        "docs/\nline\rcarriage\ttab\0nul\x1besc\x7fdel\u{0080}c1start\u{009f}c1end\u{202a}lre\u{202e}rlo\u{2066}lri\u{2069}pdi/note.md",
    );
    let raw_oid = String::from("a\nb\tc\x1bd\u{202e}ef9876543210");
    let base = String::from("alpha\n");
    let current = String::from("beta\n");

    let path_before = raw_path.clone();
    let oid_before = raw_oid.clone();
    let base_before = base.clone();
    let current_before = current.clone();

    let lines = format_readonly_head_diff(&raw_path, &raw_oid, &base, &current);

    let expected_path = "docs/\\nline\\rcarriage\\ttab\\u{0}nul\\u{1b}esc\\u{7f}del\\u{80}c1start\\u{9f}c1end\\u{202a}lre\\u{202e}rlo\\u{2066}lri\\u{2069}pdi/note.md";
    let expected_oid = "a\\nb\\tc\\u{1b}d\\u{202e}";

    assert_eq!(
        lines,
        vec![
            format!(
                "Read-only HEAD diff ({expected_path} @ {expected_oid}) — Up/Down scroll, Esc close"
            ),
            format!("--- a/{expected_path}"),
            format!("+++ b/{expected_path}"),
            String::from("Lines: +1 -1"),
            String::from("@@ -1,1 +1,1 @@"),
            String::from("-alpha"),
            String::from("+beta"),
        ],
        "DMD-01: all three metadata headers must use visible escape_default spellings"
    );

    let all_unsafe_codepoints = (0x00u32..=0x1f)
        .chain(0x7f..=0x9f)
        .chain(0x202a..=0x202e)
        .chain(0x2066..=0x2069);

    for codepoint in all_unsafe_codepoints {
        let ch = char::from_u32(codepoint).expect("valid control or bidi scalar");
        for header in &lines[..3] {
            assert!(
                !header.contains(ch),
                "DMD-01: header {header:?} must not contain raw scalar U+{codepoint:04X}"
            );
        }

        let single_path = format!("p{ch}q.md");
        let single_oid = format!("1234567{ch}9999");
        let expected_piece: String = ch.escape_default().collect();
        let single_lines = format_readonly_head_diff(&single_path, &single_oid, "x\n", "x\n");
        assert_eq!(
            single_lines[0],
            format!(
                "Read-only HEAD diff (p{expected_piece}q.md @ 1234567{expected_piece}) — Up/Down scroll, Esc close"
            ),
            "U+{codepoint:04X} title header"
        );
        assert_eq!(
            single_lines[1],
            format!("--- a/p{expected_piece}q.md"),
            "U+{codepoint:04X} --- header"
        );
        assert_eq!(
            single_lines[2],
            format!("+++ b/p{expected_piece}q.md"),
            "U+{codepoint:04X} +++ header"
        );
    }

    assert_eq!(
        raw_path, path_before,
        "input path string must not be mutated"
    );
    assert_eq!(raw_oid, oid_before, "input OID string must not be mutated");
    assert_eq!(base, base_before, "input base content must not be mutated");
    assert_eq!(
        current, current_before,
        "input current content must not be mutated"
    );
}

// traceability: untraced - #662 DMD-02 escaped path label scalar cap at 1,023 / 1,024 / 1,025 with ellipsis only on truncation
// mutant: remove the display-label cap or omit the trailing ellipsis on truncation
#[test]
fn dmd_02_escaped_scalar_budget() {
    // First exercise multibyte Unicode ('界', '🦀') and combining grapheme tails ("e\u{0301}") at 1,023, 1,024, and 1,025
    // scalars without controls so unchanged-source RED fails specifically on the missing 1,024-scalar cap at 1,025.
    let plain_1023 = format!("{}界🦀e\u{0301}", "a".repeat(1_019));
    assert_eq!(plain_1023.chars().count(), MAX_DISPLAY_LABEL_SCALARS - 1);
    let plain_1024 = format!("{}界🦀e\u{0301}", "a".repeat(1_020));
    assert_eq!(plain_1024.chars().count(), MAX_DISPLAY_LABEL_SCALARS);
    let plain_1025 = format!("{plain_1024}界");
    assert_eq!(plain_1025.chars().count(), MAX_DISPLAY_LABEL_SCALARS + 1);
    let expected_plain_1025 = format!("{plain_1024}…");

    // Next exercise control expansions (\n -> 2 scalars, \x1b -> 6 scalars, \u{202e} -> 8 scalars = 16 escaped scalars),
    // multibyte Unicode ('界', '🦀' = 2 scalars), and combining grapheme cluster ("e\u{0301}" = 2 scalars):
    // total prefix escaped length = 20 scalars.
    let prefix_raw = "\n\x1b\u{202e}界🦀e\u{0301}";
    let prefix_escaped = "\\n\\u{1b}\\u{202e}界🦀e\u{0301}";
    assert_eq!(prefix_escaped.chars().count(), 20);

    // 1,023 displayed scalars: 20 + 1,000 'a' + "e\u{0301}界" (3 scalars) = 1,023 scalars -> no ellipsis.
    let raw_1023 = format!("{prefix_raw}{}e\u{0301}界", "a".repeat(1_000));
    let expected_1023 = format!("{prefix_escaped}{}e\u{0301}界", "a".repeat(1_000));
    assert_eq!(expected_1023.chars().count(), MAX_DISPLAY_LABEL_SCALARS - 1);

    // 1,024 displayed scalars (exact cap): 20 + 1,001 'a' + "e\u{0301}界" (3 scalars) = 1,024 scalars -> no ellipsis.
    let raw_1024 = format!("{prefix_raw}{}e\u{0301}界", "a".repeat(1_001));
    let expected_1024 = format!("{prefix_escaped}{}e\u{0301}界", "a".repeat(1_001));
    assert_eq!(expected_1024.chars().count(), MAX_DISPLAY_LABEL_SCALARS);

    // 1,025 escaped scalars (+1 over cap): 1,024 scalars + '🦀' -> retains 1,024 label scalars + '…' (1,025 displayed scalars).
    let raw_1025 = format!("{raw_1024}🦀");
    let expected_1025 = format!("{expected_1024}…");
    assert_eq!(expected_1025.chars().count(), MAX_DISPLAY_LABEL_SCALARS + 1);

    // Control expansion crossing the 1,024 boundary: 1,023 'x' scalars + '\n' (expands to '\\', 'n' = 1,025 escaped scalars)
    // plus an oversized 65,536-scalar tail -> retains 1,023 'x' + '\\' + '…' without copying the tail.
    let raw_crossing = format!("{}\n{}", "x".repeat(1_023), "tail".repeat(16_384));
    let expected_crossing = format!("{}\\…", "x".repeat(1_023));
    assert_eq!(
        expected_crossing.chars().count(),
        MAX_DISPLAY_LABEL_SCALARS + 1
    );

    for (case_name, raw, expected, should_truncate) in [
        (
            "1023-plain-multibyte-grapheme",
            &plain_1023,
            &plain_1023,
            false,
        ),
        (
            "1024-plain-multibyte-grapheme-exact",
            &plain_1024,
            &plain_1024,
            false,
        ),
        (
            "1025-plain-multibyte-grapheme-plus-one",
            &plain_1025,
            &expected_plain_1025,
            true,
        ),
        ("1023-control-expanded", &raw_1023, &expected_1023, false),
        (
            "1024-control-expanded-exact",
            &raw_1024,
            &expected_1024,
            false,
        ),
        (
            "1025-control-expanded-plus-one",
            &raw_1025,
            &expected_1025,
            true,
        ),
        (
            "control-expansion-crossing-with-huge-tail",
            &raw_crossing,
            &expected_crossing,
            true,
        ),
    ] {
        let lines = format_readonly_head_diff(raw, "0123456789abcdef", "one\n", "one\n");
        assert_eq!(
            lines[0],
            format!("Read-only HEAD diff ({expected} @ 01234567) — Up/Down scroll, Esc close"),
            "{case_name} title header"
        );
        assert_eq!(
            lines[1],
            format!("--- a/{expected}"),
            "{case_name} --- header"
        );
        assert_eq!(
            lines[2],
            format!("+++ b/{expected}"),
            "{case_name} +++ header"
        );
        assert_eq!(
            lines[1].ends_with('…'),
            should_truncate,
            "{case_name} ellipsis presence"
        );
        let label_in_minus = lines[1].strip_prefix("--- a/").expect("--- a/ prefix");
        assert!(
            label_in_minus.chars().count()
                <= MAX_DISPLAY_LABEL_SCALARS + usize::from(should_truncate),
            "{case_name} label scalar count must stay bounded"
        );
    }
}

// traceability: untraced - #662 DMD-03 ordinary/nested/+++ metadata and source operation bytes remain unchanged
// mutant: sanitize source operation strings or escape non-control path characters such as quotes and backslashes
#[test]
fn dmd_03_content_and_plain_labels_unchanged() {
    let base_with_controls =
        "keep\twith\ttabs\nold\x1b[31mred\x7f\u{0085}\u{202e}bidi\n--- literal\n";
    let current_with_controls =
        "keep\twith\ttabs\nnew\x1b[32mgreen\x7f\u{0085}\u{202e}bidi\n+++ literal\n@@ literal\n";

    for path in [
        "README.md",
        "crates/editxr-core/src/git/diff.rs",
        "+++ source.md",
        "--- source.md",
        "@@ source.md",
        "docs/café/日本語/e\u{0301}_🦀.md",
        "dir/\"double\"_'single'_\\backslash.md",
    ] {
        let oid = "deadbeefcafebabe0123456789abcdef";
        let lines = format_readonly_head_diff(path, oid, base_with_controls, current_with_controls);

        assert_eq!(
            lines[0],
            format!("Read-only HEAD diff ({path} @ deadbeef) — Up/Down scroll, Esc close"),
            "path={path:?}"
        );
        assert_eq!(lines[1], format!("--- a/{path}"), "path={path:?}");
        assert_eq!(lines[2], format!("+++ b/{path}"), "path={path:?}");
        assert_eq!(lines[3], "Lines: +3 -2", "path={path:?}");
        assert_eq!(lines[4], "@@ -1,3 +1,4 @@", "path={path:?}");
        assert_eq!(
            &lines[5..],
            &[
                String::from(" keep\twith\ttabs"),
                String::from("-old\x1b[31mred\x7f\u{0085}\u{202e}bidi"),
                String::from("---- literal"),
                String::from("+new\x1b[32mgreen\x7f\u{0085}\u{202e}bidi"),
                String::from("++++ literal"),
                String::from("+@@ literal"),
            ],
            "DMD-03: source operation lines must preserve raw tabs and control scalars verbatim"
        );
    }
}
