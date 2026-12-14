//! Agreement and single-source-of-truth tests for display width (width-one1, #1322).

use editxr_core::frame::{AmbiguousWidth, CellPosition, CellTarget};
use editxr_core::state::EditorState;
use editxr_core::tables::{display_width, TableAlignment, TableModel};
use editxr_core::terminal_harness;
use editxr_document::{BufferRevision, DocumentRope, DocumentState};
use editxr_projection::reflow::{self, ChromePolicy, ReflowLayout};
use editxr_projection::width;
use editxr_projection::UnicodeSegmentation;

// traceability: untraced - width-one1 (#1322) R1 source scan ensuring only width.rs defines display-width ranges.
// mutant: reintroduce a range literal (0x1F300 or '\u{1F300}') into tables.rs, terminal_harness.rs, or reflow.rs.
#[test]
fn r1_single_width_table_lives_only_in_projection_width_rs() {
    let tables_src = include_str!("../src/tables.rs");
    let harness_src = include_str!("../src/terminal_harness.rs");
    let reflow_src = include_str!("../../editxr-projection/src/reflow.rs");
    let width_src = include_str!("../../editxr-projection/src/width.rs");

    for (name, src) in [
        ("tables.rs", tables_src),
        ("terminal_harness.rs", harness_src),
        ("reflow.rs", reflow_src),
    ] {
        for needle in ["'\\u{1F300}'", "'\\u{2E80}'", "0x1F300", "0x2E80"] {
            assert!(
                !src.contains(needle),
                "R1 violation: {name} still contains width range literal {needle}"
            );
        }
    }

    assert!(
        width_src.contains("'\\u{1F300}'"),
        "R1: width.rs must hold '\\u{{1F300}}'"
    );
    assert!(
        width_src.contains("'\\u{2E80}'"),
        "R1: width.rs must hold '\\u{{2E80}}'"
    );
}

// traceability: untraced - width-one1 (#1322) R2 table display_width and padding follow drawn frame width.
// mutant: revert tables::display_width to per-char summing instead of summing width::grapheme_width over extended graphemes.
#[test]
fn r2_table_padding_matches_drawn_width_for_combining_flag_and_zwj_emoji() {
    let combining = "e\u{0301}";
    let flag = "\u{1F1E9}\u{1F1EA}";
    let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";

    for sample in [
        "",
        "abc",
        combining,
        flag,
        family,
        "a\u{0301} \u{20000} \u{1F9D1} \u{1F1E9}\u{1F1EA} \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}",
    ] {
        let expected: usize = sample.graphemes(true).map(width::grapheme_width).sum();
        assert_eq!(
            display_width(sample),
            expected,
            "R2: display_width must sum width::grapheme_width over extended graphemes for {sample:?}"
        );
    }

    let model = TableModel::new(
        vec!["A".into(), "B".into(), "C".into()],
        vec![
            TableAlignment::Left,
            TableAlignment::Left,
            TableAlignment::Left,
        ],
        vec![vec![combining.into(), flag.into(), family.into()]],
    );

    assert_eq!(model.column_widths(0, 0), vec![1, 2, 2]);

    let serialized = model.serialize();
    let line_drawn_widths: Vec<usize> = serialized
        .lines()
        .map(|line| {
            line.graphemes(true)
                .map(|g| usize::from(terminal_harness::grapheme_width(g, AmbiguousWidth::Narrow)))
                .sum()
        })
        .collect();
    assert_eq!(line_drawn_widths.len(), 3);
    assert_eq!(
        line_drawn_widths[0], line_drawn_widths[2],
        "header and data rows must have equal drawn width:\n{serialized}"
    );
    assert_eq!(
        line_drawn_widths[1], line_drawn_widths[2],
        "delimiter and data rows must have equal drawn width:\n{serialized}"
    );

    // Also render the serialized table in the terminal harness frame and confirm all
    // three rows end at the same rightmost pipe column.
    let mut state = EditorState::default();
    state.terminal.columns = 40;
    state.terminal.rows = 6;
    state.document = DocumentState::new(DocumentRope::from_bytes(serialized.as_bytes()).unwrap());
    let frame = terminal_harness::render_frame(&state, &[]);
    let rightmost_pipe = |row: u16| -> u16 {
        (0..state.terminal.columns)
            .rev()
            .find(|&col| {
                frame
                    .cell(CellPosition { row, col })
                    .is_some_and(|cell| cell.target == CellTarget::Source && cell.glyph == "|")
            })
            .expect("row must contain a closing pipe")
    };
    assert_eq!(rightmost_pipe(0), rightmost_pipe(2));
    assert_eq!(rightmost_pipe(1), rightmost_pipe(2));
}

// traceability: untraced - width-one1 (#1322) R3 agreement table across width, reflow, terminal_harness, and tables.
// mutant: omit U+1F9D1, U+20000, or U+200B from width.rs or remove reflow's non-empty floor of 1.
#[test]
fn r3_tricky_clusters_agree_across_all_four_width_entry_points() {
    // (label, sample, expected_width, expected_reflow_width)
    let cases: &[(&str, &str, usize, usize)] = &[
        ("empty", "", 0, 0),
        ("ascii a", "a", 1, 1),
        ("precomposed e-acute", "\u{00E9}", 1, 1),
        ("decomposed e + combining acute", "e\u{0301}", 1, 1),
        ("lone combining acute", "\u{0301}", 0, 1),
        ("ZWSP", "\u{200B}", 0, 1),
        ("lone ZWJ", "\u{200D}", 0, 1),
        ("lone VS16", "\u{FE0F}", 0, 1),
        ("CJK ideograph", "\u{6F22}", 2, 2),
        ("CJK Extension B", "\u{20000}", 2, 2),
        ("halfwidth katakana", "\u{FF71}", 1, 1),
        ("fullwidth A", "\u{FF21}", 2, 2),
        ("grinning emoji", "\u{1F600}", 2, 2),
        ("person emoji U+1F9D1", "\u{1F9D1}", 2, 2),
        ("skin-tone thumbs up", "\u{1F44D}\u{1F3FD}", 2, 2),
        ("regional indicator flag DE", "\u{1F1E9}\u{1F1EA}", 2, 2),
        (
            "ZWJ family emoji",
            "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}",
            2,
            2,
        ),
        ("keycap 1", "1\u{FE0F}\u{20E3}", 2, 2),
        ("heavy black heart U+2764", "\u{2764}", 2, 2),
        ("left-pointing angle bracket U+2329", "\u{2329}", 2, 2),
        ("right-pointing angle bracket U+232A", "\u{232A}", 2, 2),
        ("CJK Plane 2 upper bound U+2FFFD", "\u{2FFFD}", 2, 2),
        ("CJK Extension H start U+31350", "\u{31350}", 2, 2),
        ("CJK Plane 3 upper bound U+3FFFD", "\u{3FFFD}", 2, 2),
        ("BEL control char", "\u{0007}", 0, 1),
    ];

    for &(label, sample, expected, expected_reflow) in cases {
        let shared_w = width::grapheme_width(sample);
        let harness_w = usize::from(terminal_harness::grapheme_width(
            sample,
            AmbiguousWidth::Narrow,
        ));
        let reflow_w = reflow::grapheme_column_width(sample);
        let table_w = display_width(sample);

        assert_eq!(
            shared_w, expected,
            "width::grapheme_width mismatch for {label} ({sample:?})"
        );
        assert_eq!(
            harness_w, expected,
            "terminal_harness mismatch for {label} ({sample:?})"
        );
        assert_eq!(
            reflow_w, expected_reflow,
            "reflow mismatch for {label} ({sample:?})"
        );
        assert_eq!(
            table_w, expected,
            "tables::display_width mismatch for {label} ({sample:?})"
        );
    }

    // Reflow char_column_width returns 0 for zero-width formatters and controls.
    for (label, ch) in [
        ("combining acute", '\u{0301}'),
        ("ZWSP", '\u{200B}'),
        ("ZWJ", '\u{200D}'),
        ("VS16", '\u{FE0F}'),
        ("BEL", '\u{0007}'),
    ] {
        assert_eq!(
            reflow::char_column_width(ch),
            0,
            "reflow::char_column_width must be 0 for {label}"
        );
    }
}

// traceability: untraced - width-one1 (#1322) R4 ambiguous width policy returns 1 for Narrow/shared and 2 for Wide.
// mutant: ignore AmbiguousWidth::Wide in terminal_harness::grapheme_width or return 2 from width::grapheme_width.
#[test]
fn r4_ambiguous_width_policy_applies_only_in_harness_wide_mode() {
    for sample in ["\u{00A1}", "\u{25A0}", "\u{00A1}\u{0301}"] {
        assert_eq!(
            terminal_harness::grapheme_width(sample, AmbiguousWidth::Narrow),
            1,
            "Narrow must be 1 for {sample:?}"
        );
        assert_eq!(
            terminal_harness::grapheme_width(sample, AmbiguousWidth::Wide),
            2,
            "Wide must be 2 for {sample:?}"
        );
        assert_eq!(
            width::grapheme_width(sample),
            1,
            "shared width::grapheme_width must be 1 for {sample:?}"
        );
        assert_eq!(display_width(sample), 1);
        assert_eq!(reflow::grapheme_column_width(sample), 1);
    }

    // Non-ambiguous controls stay unaffected by AmbiguousWidth::Wide.
    assert_eq!(
        terminal_harness::grapheme_width("a", AmbiguousWidth::Wide),
        1
    );
    assert_eq!(
        terminal_harness::grapheme_width("\u{6F22}", AmbiguousWidth::Narrow),
        2
    );
    assert_eq!(
        terminal_harness::grapheme_width("\u{6F22}", AmbiguousWidth::Wide),
        2
    );
    assert_eq!(
        terminal_harness::grapheme_width("\u{0301}", AmbiguousWidth::Wide),
        0
    );
}

// traceability: untraced - width-one1 (#1322) wide-glyph narrow-viewport (1..=3 cols) and resize stability check.
// mutant: return width 1 for CJK/ZWJ emoji in width::grapheme_width so narrow reflow fails to wrap a wide glyph at col 3.
#[test]
fn narrow_viewport_and_resize_with_wide_glyphs_stay_consistent() {
    let line_body = "a\u{6F22}\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}b";
    let rope = DocumentRope::from_bytes(line_body.as_bytes()).unwrap();
    let policy = ChromePolicy {
        show_gutter: false,
        ..ChromePolicy::default()
    };

    // At width 1, 2, 3 columns, every source byte is preserved without panicking, and
    // at width 3 ("a" + "漢" = 3 cols), the ZWJ family emoji wraps to the next visual row.
    for cols in [1u16, 2, 3] {
        let layout = ReflowLayout::compute(&rope, BufferRevision::INITIAL, cols, 6, &policy);
        let rejoined: String = layout
            .visual_lines
            .iter()
            .map(|l| l.text.as_str())
            .collect();
        assert_eq!(rejoined, line_body, "cols={cols} lost or altered bytes");
        if cols == 3 {
            assert_eq!(
                layout.visual_lines[0].text, "a\u{6F22}",
                "at width 3, 'a' (1) + '漢' (2) fills the row and wraps the ZWJ emoji"
            );
            assert_eq!(
                layout.visual_lines[1].text, "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}b",
                "at width 3, ZWJ emoji (2) + 'b' (1) fits on the second row"
            );
        }
    }

    // Resizing from 3 columns to 10 columns collapses back onto one visual row.
    let wide = ReflowLayout::compute(&rope, BufferRevision::INITIAL, 10, 6, &policy);
    assert_eq!(wide.visual_lines.len(), 1);
    assert_eq!(wide.visual_lines[0].text, line_body);

    // Frame rendering at 3 columns places 'a' at col 0 and '漢' at col 1..=2, clipping the
    // 2-column ZWJ emoji cleanly rather than writing a half-glyph.
    let mut state = EditorState::default();
    state.terminal.columns = 3;
    state.terminal.rows = 3;
    state.document = DocumentState::new(rope);
    let frame = terminal_harness::render_frame(&state, &[]);
    assert_eq!(
        frame.cell(CellPosition { row: 0, col: 0 }).unwrap().glyph,
        "a"
    );
    assert_eq!(
        frame.cell(CellPosition { row: 0, col: 1 }).unwrap().glyph,
        "\u{6F22}"
    );
    assert_eq!(
        frame.cell(CellPosition { row: 0, col: 1 }).unwrap().width,
        2
    );
    assert_eq!(
        frame.cell(CellPosition { row: 0, col: 2 }).unwrap().target,
        CellTarget::Padding
    );
}

// traceability: untraced - width-one1 (#1322) P2-1 regression pinning old reflow wide ranges (U+2329/232A, U+20000..=2FFFD, U+30000..=3FFFD).
// mutant: drop U+2329/232A or truncate CJK Plane 2/3 at U+2FA1F/U+3134F in width.rs::is_cjk.
#[test]
fn p2_1_preserved_reflow_wide_ranges_agree_across_all_four_entry_points() {
    let cases: &[(&str, &str)] = &[
        ("U+2329", "\u{2329}"),
        ("U+232A", "\u{232A}"),
        ("U+2FFFD", "\u{2FFFD}"),
        ("U+31350", "\u{31350}"),
        ("U+3FFFD", "\u{3FFFD}"),
    ];
    let mut mismatches = Vec::new();
    for &(name, sample) in cases {
        let got = (
            width::grapheme_width(sample),
            reflow::grapheme_column_width(sample),
            usize::from(terminal_harness::grapheme_width(
                sample,
                AmbiguousWidth::Narrow,
            )),
            display_width(sample),
        );
        if got != (2, 2, 2, 2) {
            mismatches.push(format!("{name}: got {got:?}, expected (2, 2, 2, 2)"));
        }
    }
    assert!(
        mismatches.is_empty(),
        "P2-1 preserved reflow wide scalars must measure 2 across all entry points:\n{}",
        mismatches.join("\n")
    );
}
