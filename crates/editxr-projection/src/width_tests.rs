//! Unit tests for the shared display-width table (`width.rs`, width-one1, #1322).

use editxr_document::{BufferRevision, DocumentRope};

use crate::reflow::{char_column_width, grapheme_column_width, ChromePolicy, ReflowLayout};
use crate::width::{char_width, grapheme_width, is_east_asian_ambiguous};

// mutant: drop U+2329/U+232A or truncate CJK Plane 2/3 at U+2FA1F/U+3134F in width.rs::is_cjk.
// traceability: untraced - width-one1 (#1322) unit boundary tests for char_width ranges.
#[test]
fn char_width_range_boundaries() {
    // Controls and ASCII boundary: U+001F -> 0, U+0020 (space) -> 1, U+007E -> 1, U+007F -> 0, U+009F -> 0, U+00A0 -> 1.
    assert_eq!(char_width('\u{0000}'), 0);
    assert_eq!(char_width('\u{0007}'), 0);
    assert_eq!(char_width('\u{001F}'), 0);
    assert_eq!(char_width(' '), 1);
    assert_eq!(char_width('~'), 1);
    assert_eq!(char_width('\u{007F}'), 0);
    assert_eq!(char_width('\u{009F}'), 0);
    assert_eq!(char_width('\u{00A0}'), 1);

    // Zero-width combining and format scalars.
    for ch in [
        '\u{0300}',
        '\u{0301}',
        '\u{036F}',
        '\u{1DC0}',
        '\u{200B}',
        '\u{200D}',
        '\u{200F}',
        '\u{20D0}',
        '\u{20E3}',
        '\u{FE0F}',
        '\u{FE20}',
        '\u{FEFF}',
        '\u{E0100}',
    ] {
        assert_eq!(char_width(ch), 0, "expected 0 for {ch:?}");
    }
    assert_eq!(char_width('\u{02FF}'), 1);
    assert_eq!(char_width('\u{0370}'), 1);
    assert_eq!(char_width('\u{200A}'), 1);
    assert_eq!(char_width('\u{2010}'), 1);

    // Fullwidth vs halfwidth katakana boundaries.
    assert_eq!(char_width('\u{FF00}'), 1);
    assert_eq!(char_width('\u{FF01}'), 2);
    assert_eq!(char_width('\u{FF21}'), 2);
    assert_eq!(char_width('\u{FF60}'), 2);
    assert_eq!(char_width('\u{FF61}'), 1);
    assert_eq!(char_width('\u{FF71}'), 1);

    // Angle brackets preserved from reflow (U+2329..=U+232A) and neighbors.
    assert_eq!(char_width('\u{2328}'), 1);
    assert_eq!(char_width('\u{2329}'), 2);
    assert_eq!(char_width('\u{232A}'), 2);
    assert_eq!(char_width('\u{232B}'), 1);

    // CJK Planes 2 and 3 boundaries (union of reflow and harness: U+20000..=2FFFD, U+30000..=3FFFD).
    assert_eq!(char_width('\u{1FFFF}'), 1);
    assert_eq!(char_width('\u{20000}'), 2);
    assert_eq!(char_width('\u{2FA1F}'), 2);
    assert_eq!(char_width('\u{2FA20}'), 2);
    assert_eq!(char_width('\u{2FFFD}'), 2);
    assert_eq!(char_width('\u{2FFFE}'), 1);
    assert_eq!(char_width('\u{2FFFF}'), 1);
    assert_eq!(char_width('\u{30000}'), 2);
    assert_eq!(char_width('\u{3134F}'), 2);
    assert_eq!(char_width('\u{31350}'), 2);
    assert_eq!(char_width('\u{3FFFD}'), 2);
    assert_eq!(char_width('\u{3FFFE}'), 1);

    // Emoji and wide symbol boundaries.
    assert_eq!(char_width('\u{25FF}'), 1);
    assert_eq!(char_width('\u{2600}'), 2);
    assert_eq!(char_width('\u{2764}'), 2);
    assert_eq!(char_width('\u{27BF}'), 2);
    assert_eq!(char_width('\u{27C0}'), 1);
    assert_eq!(char_width('\u{1F1E6}'), 2);
    assert_eq!(char_width('\u{1F600}'), 2);
    assert_eq!(char_width('\u{1F9D1}'), 2);
    assert_eq!(char_width('\u{1FAFF}'), 2);
}

// mutant: ignore has_wide_combiner (U+FE0F / U+20E3) in width.rs::grapheme_width.
// traceability: untraced - width-one1 (#1322) unit tests for grapheme_width edge clusters and empty input.
#[test]
fn grapheme_width_empty_zero_width_and_wide_combiners() {
    assert_eq!(grapheme_width(""), 0);
    assert_eq!(grapheme_width("a"), 1);
    assert_eq!(grapheme_width("\u{00E9}"), 1);
    assert_eq!(grapheme_width("e\u{0301}"), 1);

    // Lone zero-width scalars and pure-zero-width sequences have width 0.
    for sample in [
        "\u{0301}",
        "\u{200B}",
        "\u{200D}",
        "\u{FE0F}",
        "\u{20E3}",
        "\u{0007}",
        "\u{FE0F}\u{200D}",
    ] {
        assert_eq!(grapheme_width(sample), 0, "expected 0 for {sample:?}");
    }

    // Wide clusters: CJK, emoji, modifiers, flags, ZWJ family, VS16/keycap with base.
    for sample in [
        "\u{6F22}",
        "\u{20000}",
        "\u{FF21}",
        "\u{1F600}",
        "\u{1F9D1}",
        "\u{1F44D}\u{1F3FD}",
        "\u{1F1E9}\u{1F1EA}",
        "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}",
        "1\u{FE0F}\u{20E3}",
        "1\u{20E3}",
        "\u{00A9}\u{FE0F}",
        "\u{2764}",
    ] {
        assert_eq!(grapheme_width(sample), 2, "expected 2 for {sample:?}");
    }
}

// mutant: return false from is_east_asian_ambiguous or return 2 for ambiguous scalars in char_width.
// traceability: untraced - width-one1 (#1322) unit tests for East Asian Ambiguous classification and narrow default.
#[test]
fn east_asian_ambiguous_predicate_and_default_width() {
    assert!(!is_east_asian_ambiguous('a'));
    assert!(!is_east_asian_ambiguous('\u{00A0}'));
    assert!(is_east_asian_ambiguous('\u{00A1}'));
    assert!(is_east_asian_ambiguous('\u{03B1}'));
    assert!(is_east_asian_ambiguous('\u{25A0}'));
    assert!(!is_east_asian_ambiguous('\u{2600}'));

    // Shared width defaults to narrow (1) for East Asian Ambiguous scalars.
    assert_eq!(char_width('\u{00A1}'), 1);
    assert_eq!(char_width('\u{25A0}'), 1);
    assert_eq!(grapheme_width("\u{00A1}"), 1);
    assert_eq!(grapheme_width("\u{25A0}"), 1);
}

// mutant: drop .max(1) floor in reflow::grapheme_column_width so zero-width clusters measure 0.
// traceability: untraced - width-one1 (#1322) reflow delegates to width.rs while preserving grapheme floor of 1.
#[test]
fn reflow_delegates_to_shared_width_with_non_empty_floor() {
    assert_eq!(grapheme_column_width(""), 0);
    for ch in ['\u{0301}', '\u{200B}', '\u{200D}', '\u{FE0F}', '\u{0007}'] {
        assert_eq!(char_column_width(ch), 0, "char_column_width({ch:?})");
        let s = ch.to_string();
        assert_eq!(
            grapheme_column_width(&s),
            1,
            "grapheme_column_width({s:?}) keeps floor of 1"
        );
    }
    assert_eq!(char_column_width('\u{6F22}'), 2);
    assert_eq!(grapheme_column_width("\u{6F22}"), 2);
}

// mutant: carve U+303F out of the CJK range in width.rs::is_cjk, so it measures 1 column in reflow and in the frame width.
// traceability: untraced - width-one1 (#1322) P3 WID-P3-01 pins U+303F (ideographic half fill space) at 2 columns.
#[test]
fn ideographic_half_fill_space_u303f_is_two_columns_in_reflow_and_frame_width() {
    let half_fill = '\u{303F}';
    // The shared classification: U+303F sits inside the CJK Symbols block range of `is_cjk`.
    assert_eq!(char_width(half_fill), 2);
    assert_eq!(grapheme_width("\u{303F}"), 2);
    // Reflow measures through the same table; the frame width sums `grapheme_width` over graphemes
    // (pinned in editxr-core width_agreement_tests), so both see 2 columns.
    assert_eq!(char_column_width(half_fill), 2);
    assert_eq!(grapheme_column_width("\u{303F}"), 2);
    // Its neighbours in the block keep their own widths: U+303E and U+3040 are wide as well.
    assert_eq!(char_width('\u{303E}'), 2);
    assert_eq!(char_width('\u{3040}'), 2);
    // In a line the half fill space adds 2 columns on top of its ASCII neighbours.
    let line = "a\u{303F}b";
    let total: usize = line.chars().map(char_column_width).sum();
    assert_eq!(total, 4);
}

// mutant: carve U+303F out of width.rs::is_cjk so the three-column layout incorrectly stays on one row.
// traceability: untraced - #1322 follow-up UWR-P3-01 pins actual U+303F wrapping without a feature manifest change.
#[test]
fn ideographic_half_fill_space_u303f_wraps_at_three_content_columns() {
    let source = "a\u{303F}b";
    let rope = DocumentRope::from_bytes(source.as_bytes()).expect("rope");
    let policy = ChromePolicy {
        show_gutter: false,
        ..Default::default()
    };

    let narrow = ReflowLayout::compute(&rope, BufferRevision::INITIAL, 3, 24, &policy);
    assert_eq!(narrow.content_width, 3);
    let rows: Vec<_> = narrow
        .visual_lines
        .iter()
        .map(|line| line.text.as_str())
        .collect();
    assert_eq!(rows, ["a\u{303F}", "b"]);
    assert_eq!(narrow.visual_lines[1].source_byte_start, 4);

    let wide = ReflowLayout::compute(&rope, BufferRevision::INITIAL, 4, 24, &policy);
    assert_eq!(wide.content_width, 4);
    let rows: Vec<_> = wide
        .visual_lines
        .iter()
        .map(|line| line.text.as_str())
        .collect();
    assert_eq!(rows, [source]);
}
