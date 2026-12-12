//! Tests for EX-253 lane B: grapheme-width overlays (F9a-c), horizontal scroll
//! (F6), the painted selection (F4d), the report overlay's notification and
//! scroll (F8a, F8b). Each test names the clause it witnesses in
//! `features.yaml`.
//!
//! Enumeration sources, where a test states an invariant:
//!
//! * boxes: every row that starts with a box-drawing border is read from the
//!   frame cells, so the check covers the rows the dialog really drew and not
//!   the ones the test expected;
//! * scroll keys: the set `try_doctor_key` handles (`up`, `down`, `page-up`,
//!   `page-down`, `home`, `end`, `esc`), one assertion each.

use super::overlay_text::{follow_hscroll, overlay_window};
use super::tests::create_test_app;
use super::*;
use editxr_core::markdown_projection::{fit_columns, text_columns};

/// The glyphs of one frame row, skipping the second column of a wide cell.
fn row_text(frame: &Frame, row: u16) -> String {
    (0..frame.width())
        .filter_map(|col| frame.cell(CellPosition { row, col }))
        .filter(|cell| cell.width != 0)
        .map(|cell| cell.glyph.as_str())
        .collect()
}

fn frame_text(frame: &Frame) -> String {
    (0..frame.height())
        .map(|row| row_text(frame, row))
        .collect::<Vec<_>>()
        .join("\n")
}

fn glyph_at(frame: &Frame, row: u16, col: u16) -> String {
    frame
        .cell(CellPosition { row, col })
        .map(|cell| cell.glyph.clone())
        .unwrap_or_default()
}

fn selection_themed(frame: &Frame, row: u16, col: u16) -> bool {
    let theme = editxr_core::theme::Theme::charmtone_pantera();
    let mode = editxr_core::theme::ColorMode::Indexed256;
    let painted = (
        editxr_core::theme::rgb_to_color(theme.selection_fg, mode),
        editxr_core::theme::rgb_to_color(theme.selection_bg, mode),
    );
    frame.cell(CellPosition { row, col }).is_some_and(|cell| {
        if cell.modifiers.reverse {
            return cell.fg == Color::Default && cell.bg == Color::Default;
        }
        cell.fg == painted.0 && cell.bg == painted.1
    })
}

fn find_match_themed(frame: &Frame, row: u16, col: u16) -> bool {
    let theme = editxr_core::theme::Theme::charmtone_pantera();
    let expect = editxr_core::theme::rgb_to_color(
        theme.notice_info,
        editxr_core::theme::ColorMode::Indexed256,
    );
    frame
        .cell(CellPosition { row, col })
        .is_some_and(|cell| cell.fg == expect)
}

fn stage_preview(app: &mut EditorApp, prompt: &str, original: &str, transformed: &str) {
    app.consent_preview = Some(IntentConsentPreview {
        prompt: prompt.to_string(),
        original_text: original.to_string(),
        transformed_text: transformed.to_string(),
        start_offset: 0,
        end_offset: 0,
        target_operation: TargetOperation::TableConvert,
        confidence: 0.9,
    });
}

/// The glyph at each terminal column of a row, as a terminal places them: a
/// cluster advances by its real width in columns, whatever width the cell
/// declares, and a 0-width continuation cell advances nothing. This is the
/// model a CJK row broke in #253 F9a: the cells said 1 column and the terminal
/// drew 2.
fn terminal_row(frame: &Frame, row: u16) -> Vec<(usize, String)> {
    let mut at = 0usize;
    let mut out = Vec::new();
    for col in 0..frame.width() {
        let Some(cell) = frame.cell(CellPosition { row, col }) else {
            continue;
        };
        if cell.width == 0 {
            continue;
        }
        out.push((at, cell.glyph.clone()));
        at += text_columns(&cell.glyph).max(1);
    }
    out
}

fn glyph_at_terminal_column(frame: &Frame, row: u16, column: usize) -> String {
    terminal_row(frame, row)
        .into_iter()
        .find(|(at, _)| *at == column)
        .map(|(_, glyph)| glyph)
        .unwrap_or_default()
}

/// Every cell declares the columns its glyph takes, and a wide glyph is
/// followed by its 0-width continuation cell.
fn assert_cells_declare_their_width(frame: &Frame, what: &str) {
    for row in 0..frame.height() {
        for col in 0..frame.width() {
            let cell = frame.cell(CellPosition { row, col }).unwrap();
            if cell.width != 0 {
                assert_eq!(
                    usize::from(cell.width),
                    text_columns(&cell.glyph),
                    "{what}: ({row},{col}) {:?} declares the wrong width",
                    cell.glyph
                );
            }
        }
    }
}

/// For every frame row whose terminal column `left` holds a box border, the
/// border glyphs found at terminal column `right`. A box is a box when the
/// pairs match.
fn border_pairs(frame: &Frame, left: usize, right: usize) -> Vec<(String, String)> {
    (0..frame.height())
        .map(|row| {
            (
                glyph_at_terminal_column(frame, row, left),
                glyph_at_terminal_column(frame, row, right),
            )
        })
        .filter(|(l, _)| ["║", "╔", "╠", "╚"].contains(&l.as_str()))
        .collect()
}

fn assert_box_closed(frame: &Frame, what: &str) {
    let pairs = border_pairs(frame, 3, 76);
    assert!(pairs.len() >= 8, "{what}: the box was not drawn: {pairs:?}");
    for (l, r) in &pairs {
        let want = match l.as_str() {
            "╔" => "╗",
            "╠" => "╣",
            "╚" => "╝",
            _ => "║",
        };
        assert_eq!(r, want, "{what}: right border of a {l} row in {pairs:?}");
    }
    assert_cells_declare_their_width(frame, what);
}

// traceability: F-031-STA-02
#[test]
fn a_cjk_row_in_the_consent_preview_keeps_the_box_closed() {
    // 65 CJK characters are 130 columns; the box is 68 wide (#253 F9a).
    let (mut app, _dir) = create_test_app("hello\n");
    stage_preview(&mut app, "p", &"漢".repeat(65), "x");
    let frame = app.render_frame(80, 24);
    assert_box_closed(&frame, "65 x CJK");
}

// traceability: F-031-STA-02 - issue 288 opaque Find and Save As rows
#[test]
fn short_prompt_rows_cover_the_document_with_overlay_blanks() {
    // Widths are the independently counted ASCII footer lengths, not a result
    // from draw_dialog or its padding helper. Five rows at height 24 start at 9.
    for gutter in [false, true] {
        for (key, box_width) in [("ctrl+f", 35_u16), ("ctrl+shift+s", 29_u16)] {
            let source = format!("{}\n", "B".repeat(80)).repeat(24);
            let (mut app, _dir) = create_test_app(&source);
            if gutter {
                app.handle_key("ctrl+t");
            }
            app.render_frame(80, 24);
            let before = (
                app.editor_state().document.rope().to_bytes(),
                app.editor_state().document.revision(),
            );
            app.handle_key(key);
            let frame = app.render_frame(80, 24);
            // Read the composited frame: with the line-number gutter on, overlay cells live in
            // the gutter until editxr_terminal::apply_line_numbers composes them, so the raw
            // Frame::cell would show the document underneath (supervisor adjustment, #288).
            let frame = editxr_terminal::apply_line_numbers(&frame);
            let left = (80 - box_width) / 2;
            for row in 9..14 {
                for col in left..left + box_width {
                    let cell = frame.cell(CellPosition { row, col }).unwrap();
                    assert_ne!(
                        cell.glyph, "B",
                        "{key}: underlying document leaks through prompt ({row},{col})"
                    );
                }
                for col in [left - 1, left + box_width] {
                    assert_eq!(
                        frame.cell(CellPosition { row, col }).unwrap().glyph,
                        "B",
                        "{key}: padding escaped the prompt rectangle"
                    );
                }
            }
            // These are wholly empty prompt rows, not just a whitespace tail.
            for row in [10, 12] {
                for col in left..left + box_width {
                    assert_eq!(frame.cell(CellPosition { row, col }).unwrap().glyph, " ");
                }
            }
            assert_eq!(app.editor_state().document.rope().to_bytes(), before.0);
            assert_eq!(app.editor_state().document.revision(), before.1);
            app.handle_key("esc");
            let restored = app.render_frame(80, 24);
            let restored = editxr_terminal::apply_line_numbers(&restored);
            for row in 9..14 {
                for col in left..left + box_width {
                    assert_eq!(restored.cell(CellPosition { row, col }).unwrap().glyph, "B");
                }
            }
            assert_eq!(app.editor_state().document.rope().to_bytes(), before.0);
            assert_eq!(app.editor_state().document.revision(), before.1);
        }
    }
}

// traceability: F-031-STA-02
#[test]
fn a_truncated_cjk_row_stays_inside_the_box_and_ends_in_an_ellipsis() {
    // 100 CJK characters cut to 65 + "..." were 133 columns (#253 F9b).
    let (mut app, _dir) = create_test_app("hello\n");
    stage_preview(&mut app, "p", &"漢".repeat(100), &"漢".repeat(100));
    let frame = app.render_frame(80, 24);
    assert_box_closed(&frame, "100 x CJK");
    let text = frame_text(&frame);
    assert!(text.contains(&format!("{}...", "漢".repeat(32))), "{text}");
    assert!(!text.contains(&"漢".repeat(33)), "{text}");
}

// traceability: F-031-STA-02
#[test]
fn truncation_counts_columns_and_never_parts_a_mark_from_its_base() {
    let e = "e\u{301}";
    // 40 clusters are 40 columns: fits a 68-column row whole (#253 F9c).
    let fits = e.repeat(40);
    assert_eq!(truncate_with_ellipsis(&fits, 68), fits);
    // 70 clusters are cut to 65 whole clusters and the marker.
    let cut = truncate_with_ellipsis(&e.repeat(70), 68);
    assert_eq!(cut, format!("{}...", e.repeat(65)));
    assert_eq!(text_columns(&cut), 68);
    // A wide cluster that would straddle the limit is left out whole.
    let cjk = truncate_with_ellipsis(&"漢".repeat(40), 10);
    assert_eq!(cjk, format!("{}...", "漢".repeat(3)));
    assert!(text_columns(&cjk) <= 10);
    // ASCII keeps the limit it always had.
    assert_eq!(
        truncate_with_ellipsis(&"a".repeat(70), 68),
        format!("{}...", "a".repeat(65))
    );
    // Narrow markers fit the requested display columns, including zero.
    for (width, marker) in [(0, ""), (1, "."), (2, ".."), (3, "...")] {
        for input in ["abcdef", "漢字x", "e\u{301}abcd"] {
            let got = truncate_with_ellipsis(input, width);
            assert_eq!(got, marker, "input={input:?}, width={width}");
            assert!(text_columns(&got) <= width);
        }
    }
    assert_eq!(truncate_with_ellipsis("", 0), "");
    assert_eq!(truncate_with_ellipsis("a", 1), "a");
    assert_eq!(truncate_with_ellipsis("漢", 2), "漢");
    assert_eq!(truncate_with_ellipsis("e\u{301}", 1), "e\u{301}");
    assert_eq!(truncate_with_ellipsis("e\u{301}abcd", 4), "e\u{301}...");
    assert_eq!(truncate_with_ellipsis("漢abcd", 4), "...");
}

// traceability: F-031-STA-02
#[test]
fn a_40_cluster_combining_row_is_not_cut() {
    let (mut app, _dir) = create_test_app("hello\n");
    stage_preview(&mut app, "p", &"e\u{301}".repeat(40), "x");
    let frame = app.render_frame(80, 24);
    assert_box_closed(&frame, "40 x e+U+0301");
    assert!(
        !frame_text(&frame).contains("..."),
        "40 columns fit a 68-column row"
    );
}

// traceability: F-031-STA-02
#[test]
fn an_overlay_writes_a_wide_cluster_as_two_cells() {
    let mut frame = Frame::blank(40, 6, AmbiguousWidth::Narrow);
    let theme = editxr_core::theme::Theme::charmtone_pantera();
    render_overlay_dialog(
        &mut frame,
        &["漢字 abc".to_string(), "e\u{301}x".to_string()],
        40,
        6,
        &theme,
        editxr_core::theme::ColorMode::TrueColor,
        None,
    );
    let first = (0..40u16)
        .find(|col| {
            frame
                .cell(CellPosition { row: 2, col: *col })
                .unwrap()
                .glyph
                == "漢"
        })
        .expect("the wide glyph is drawn");
    let wide = frame.cell(CellPosition { row: 2, col: first }).unwrap();
    assert_eq!(wide.width, 2);
    let after = frame
        .cell(CellPosition {
            row: 2,
            col: first + 1,
        })
        .unwrap();
    assert_eq!(after.width, 0, "the second column is a continuation cell");
    assert_eq!(
        after.bg, wide.bg,
        "wide continuation cell carries the same themed background as the lead"
    );
    // `字` starts two columns after `漢`.
    assert_eq!(glyph_at(&frame, 2, first + 2), "字");
    // The combining mark shares its base's cell.
    let mark_row = (0..6u16)
        .find(|row| glyph_at(&frame, *row, 0) != " " || row_text(&frame, *row).contains("e\u{301}"))
        .expect("a row holds the cluster");
    assert!(row_text(&frame, mark_row).contains("e\u{301}x"));
}

// traceability: F-031-STA-02
#[test]
fn the_palette_dialog_pads_to_columns_for_a_cjk_query() {
    let (mut app, _dir) = create_test_app("hello\n");
    app.handle_key("ctrl+p");
    for key in ["漢", "字", "e\u{301}"] {
        app.handle_key(key);
    }
    let lines = app.command_palette.render_dialog(40, 8);
    assert!(lines.len() >= 2);
    for line in &lines {
        assert_eq!(text_columns(line), 40, "{line:?}");
    }
    assert_eq!(fit_columns("漢", 3), "漢 ");
}

// traceability: F-005-STA-02
#[test]
fn follow_hscroll_shows_the_caret_with_the_least_shift() {
    // Fits: no scroll, whatever the previous offset was.
    assert_eq!(follow_hscroll(0, 79, 80), 0);
    assert_eq!(follow_hscroll(40, 10, 80), 0);
    // Past the right edge: the caret takes the last column.
    assert_eq!(follow_hscroll(0, 80, 80), 1);
    assert_eq!(follow_hscroll(0, 203, 80), 124);
    // Inside the window: unchanged.
    assert_eq!(follow_hscroll(124, 150, 80), 124);
    // Left of the window but not near the start: the caret takes the first column.
    assert_eq!(follow_hscroll(124, 100, 80), 100);
}

fn long_line() -> String {
    (0..200u8).map(|i| char::from(b'a' + i % 26)).collect()
}

// traceability: F-005-STA-02
#[test]
fn the_tail_of_a_long_line_and_the_typed_text_are_on_screen() {
    let (mut app, _dir) = create_test_app(&format!("{}\nshort\n", long_line()));
    app.render_frame(80, 24);
    app.handle_key("end");
    for key in ["X", "Y", "Z"] {
        app.handle_key(key);
    }
    let frame = app.render_frame(80, 24);
    let row = row_text(&frame, 0);
    let row = row.trim_end();
    assert!(row.ends_with("XYZ"), "{row:?}");
    let cursor = frame.cursor().expect("the caret is shown");
    assert_eq!(cursor.row, 0);
    assert_eq!(usize::from(cursor.col), row.chars().count());
    assert!(app.view_offsets.hscroll > 0);

    // A wide grapheme at the right edge needs one more visible column.
    let (mut wide, _dir) = create_test_app("abcd漢x\n");
    wide.raw_view = true;
    wide.cursor_col = 4;
    wide.selection_anchor_row = Some(0);
    wide.selection_anchor_col = Some(1);
    let before = (
        wide.document_bytes(),
        wide.editor_state.document.revision(),
        wide.editor_state.document.history().clone(),
        wide.cursor_row,
        wide.cursor_col,
        wide.selection_anchor_row,
        wide.selection_anchor_col,
    );
    let edge = wide.render_frame(5, 4);
    assert_eq!(wide.view_offsets.hscroll, 1);
    assert_eq!(glyph_at(&edge, 0, 3), "漢");
    assert_eq!(edge.cell(CellPosition { row: 0, col: 3 }).unwrap().width, 2);
    assert_eq!(edge.cell(CellPosition { row: 0, col: 4 }).unwrap().width, 0);
    assert_eq!(edge.cursor().map(|c| c.col), Some(3));

    // Widening keeps an already visible glyph at its nonzero offset.
    let fitting = wide.render_frame(6, 4);
    assert_eq!(wide.view_offsets.hscroll, 1);
    assert_eq!(glyph_at(&fitting, 0, 3), "漢");
    wide.view_offsets.hscroll = 3;
    let already = wide.render_frame(3, 4);
    assert_eq!(wide.view_offsets.hscroll, 3);
    assert_eq!(glyph_at(&already, 0, 1), "漢");
    assert_eq!(
        already.cell(CellPosition { row: 0, col: 2 }).unwrap().width,
        0
    );
    assert_eq!(already.cursor().map(|c| c.col), Some(1));

    // The gutter hides at width two and is visible at width five.
    wide.handle_key("ctrl+t");
    assert_eq!(wide.gutter_width(), 2);
    let hidden = wide.render_frame(2, 4);
    assert!(hidden.line_numbers().is_none());
    assert_eq!(wide.view_offsets.hscroll, 4);
    assert_eq!(glyph_at(&hidden, 0, 0), "漢");
    assert_eq!(
        hidden.cell(CellPosition { row: 0, col: 1 }).unwrap().width,
        0
    );
    wide.view_offsets.hscroll = 2;
    let gutter = wide.render_frame(5, 4);
    assert_eq!(gutter.line_numbers().unwrap().width, 2);
    assert_eq!(wide.view_offsets.hscroll, 3);
    let gutter = editxr_terminal::apply_line_numbers(&gutter);
    assert_eq!(glyph_at(&gutter, 0, 3), "漢");
    assert_eq!(
        gutter.cell(CellPosition { row: 0, col: 4 }).unwrap().width,
        0
    );
    assert_eq!(gutter.cursor().map(|c| c.col), Some(3));

    // A one-column viewport cannot hold the wide glyph and still clips it.
    let narrow = wide.render_frame(1, 4);
    assert!(narrow.line_numbers().is_none());
    assert_eq!(wide.view_offsets.hscroll, 4);
    assert_eq!(glyph_at(&narrow, 0, 0), " ");
    assert_eq!(narrow.cursor().map(|c| c.col), Some(0));
    assert_eq!(
        (
            wide.document_bytes(),
            wide.editor_state.document.revision(),
            wide.editor_state.document.history().clone(),
            wide.cursor_row,
            wide.cursor_col,
            wide.selection_anchor_row,
            wide.selection_anchor_col,
        ),
        before
    );

    // Combining bytes before the glyph are one column; line end is one cell.
    let (mut combining, _dir2) = create_test_app("ae\u{301}漢x\n");
    combining.raw_view = true;
    combining.cursor_col = 4;
    let frame = combining.render_frame(3, 4);
    assert_eq!(combining.view_offsets.hscroll, 1);
    assert_eq!(glyph_at(&frame, 0, 1), "漢");
    assert_eq!(
        frame.cell(CellPosition { row: 0, col: 2 }).unwrap().width,
        0
    );
    assert_eq!(frame.cursor().map(|c| c.col), Some(1));
    combining.cursor_col = "ae\u{301}漢x".len();
    let end = combining.render_frame(6, 4);
    assert_eq!(combining.view_offsets.hscroll, 0);
    assert_eq!(end.cursor().map(|c| c.col), Some(5));
}

// traceability: F-005-STA-02
#[test]
fn a_line_that_fits_is_never_scrolled_and_home_restores_column_zero() {
    let (mut app, _dir) = create_test_app("short line\n");
    app.handle_key("end");
    for key in ["X", "Y", "Z"] {
        app.handle_key(key);
    }
    let frame = app.render_frame(80, 24);
    assert_eq!(row_text(&frame, 0).trim_end(), "short lineXYZ");
    assert_eq!(app.view_offsets.hscroll, 0);

    let (mut app, _dir) = create_test_app(&format!("{}\n", long_line()));
    app.handle_key("end");
    app.render_frame(80, 24);
    assert!(app.view_offsets.hscroll > 0);
    app.handle_key("home");
    let frame = app.render_frame(80, 24);
    assert_eq!(app.view_offsets.hscroll, 0);
    assert!(row_text(&frame, 0).starts_with("abcdefg"));

    // At the exact gutter boundary it is hidden, so both content cells remain.
    let (mut narrow, _dir) = create_test_app("ab\n");
    narrow.handle_key("ctrl+t");
    assert_eq!(narrow.gutter_width(), 2);
    narrow.cursor_col = 1;
    narrow.selection_anchor_row = Some(0);
    narrow.selection_anchor_col = Some(0);
    let before = (
        narrow.document_bytes(),
        narrow.editor_state.document.revision(),
        narrow.editor_state.document.history().clone(),
        narrow.cursor_row,
        narrow.cursor_col,
        narrow.selection_anchor_row,
        narrow.selection_anchor_col,
    );
    let hidden = narrow.render_frame(2, 4);
    assert!(hidden.line_numbers().is_none());
    assert_eq!(narrow.view_offsets.hscroll, 0);
    assert_eq!(row_text(&hidden, 0), "ab");

    // One column wider displays the gutter and leaves one content column.
    let visible = narrow.render_frame(3, 4);
    assert_eq!(visible.line_numbers().unwrap().width, 2);
    assert_eq!(narrow.view_offsets.hscroll, 1);
    let visible = editxr_terminal::apply_line_numbers(&visible);
    assert_eq!(glyph_at(&visible, 0, 2), "b");

    // Shrinking back hides it; disabling line numbers also uses the full width.
    let resized = narrow.render_frame(2, 4);
    assert!(resized.line_numbers().is_none());
    assert_eq!(narrow.view_offsets.hscroll, 0);
    assert_eq!(row_text(&resized, 0), "ab");
    narrow.handle_key("ctrl+t");
    let disabled = narrow.render_frame(2, 4);
    assert!(disabled.line_numbers().is_none());
    assert_eq!(narrow.view_offsets.hscroll, 0);
    assert_eq!(row_text(&disabled, 0), "ab");
    assert_eq!(
        (
            narrow.document_bytes(),
            narrow.editor_state.document.revision(),
            narrow.editor_state.document.history().clone(),
            narrow.cursor_row,
            narrow.cursor_col,
            narrow.selection_anchor_row,
            narrow.selection_anchor_col
        ),
        before
    );
}

// traceability: F-005-EVT-02
#[test]
fn a_click_on_a_scrolled_row_lands_on_the_byte_under_the_pointer() {
    let (mut app, _dir) = create_test_app(&format!("{}\n", long_line()));
    app.render_frame(80, 24);
    app.handle_key("end");
    let frame = app.render_frame(80, 24);
    let shown = row_text(&frame, 0);
    let offset = app.view_offsets.hscroll;
    assert!(offset > 0);
    app.handle_mouse(&MouseInput::CursorPosition { row: 0, col: 10 });
    assert_eq!(app.cursor_col, offset + 10);
    // The glyph under the pointer is the character at that byte.
    let want = long_line().chars().nth(offset + 10).unwrap().to_string();
    assert_eq!(shown.chars().nth(10).unwrap().to_string(), want);
}

// traceability: F-005-EVT-02
#[test]
fn a_click_on_a_scrolled_cjk_line_maps_through_columns_not_characters() {
    // 100 CJK characters: 200 columns, 300 bytes.
    let (mut app, _dir) = create_test_app(&format!("{}\n", "漢".repeat(100)));
    app.render_frame(80, 24);
    app.handle_key("end");
    app.render_frame(80, 24);
    let offset = app.view_offsets.hscroll;
    assert!(offset > 0);
    app.handle_mouse(&MouseInput::CursorPosition { row: 0, col: 11 });
    // Column 11 of the screen is column offset + 11 of the line: the
    // (offset + 11) / 2-th character, three bytes each.
    assert_eq!(app.cursor_col, usize::midpoint(offset, 11) * 3);
}

// traceability: F-005-STA-02
#[test]
fn a_wide_cluster_cut_by_the_left_edge_leaves_no_orphan_continuation_cell() {
    let (mut app, _dir) = create_test_app(&format!("{}\n", "漢".repeat(100)));
    app.render_frame(80, 24);
    app.handle_key("end");
    let frame = app.render_frame(80, 24);
    let offset = app.view_offsets.hscroll;
    let first = frame.cell(CellPosition { row: 0, col: 0 }).unwrap();
    if offset % 2 == 1 {
        assert_eq!(first.glyph, " ");
        assert_eq!(first.width, 1, "a cut cluster is a blank cell");
    } else {
        assert_eq!(first.glyph, "漢");
    }
}

// traceability: F-005-STA-02
#[test]
fn horizontal_scroll_does_not_move_an_image_block() {
    let doc = format!(
        "{}\n![a](x.png){{width=10c height=4c}}\nafter\n",
        long_line()
    );
    let (mut app, _dir) = create_test_app(&doc);
    let before = app.render_frame(80, 24);
    app.handle_key("end");
    let after = app.render_frame(80, 24);
    assert!(app.view_offsets.hscroll > 0);
    // The block occupies rows 1..=4: identical, cell for cell.
    for row in 1..=4u16 {
        assert_eq!(
            row_text(&before, row),
            row_text(&after, row),
            "image block row {row} moved with the text"
        );
    }
    // A press on the block's top-left still reaches the block, not a column
    // shifted by the offset.
    app.handle_mouse(&MouseInput::CursorPosition { row: 2, col: 1 });
    assert_eq!(app.cursor_row, 1);
    assert_eq!(app.cursor_col, 0);
}

fn drag(app: &mut EditorApp, from: (usize, usize), to: (usize, usize)) {
    app.handle_mouse(&MouseInput::SelectionRange {
        start_row: from.0,
        start_col: from.1,
        end_row: to.0,
        end_col: to.1,
    });
}

fn modal_title_fg(frame: &Frame, row: u16, col: u16) -> Option<Color> {
    frame.cell(CellPosition { row, col }).map(|c| c.fg)
}

// traceability: F-058-UBI-03 / #303
#[test]
fn context_menu_first_entry_is_not_styled_as_dialog_title() {
    let (mut app, _dir) = create_test_app("hello\n");
    app.handle_mouse(&MouseInput::RightClick { row: 0, col: 1 });
    let frame = app.render_frame(80, 24);
    let malibu = editxr_core::theme::rgb_to_color(
        editxr_core::theme::Theme::charmtone_pantera().notice_info,
        editxr_core::theme::ColorMode::TrueColor,
    );
    let menu_row = (0..24u16)
        .find(|row| row_text(&frame, *row).contains("Copy"))
        .expect("context menu row");
    let first_col = (0..80u16)
        .find(|col| {
            frame
                .cell(CellPosition {
                    row: menu_row,
                    col: *col,
                })
                .is_some_and(|c| c.glyph != " ")
        })
        .expect("first menu label column");
    assert_ne!(
        modal_title_fg(&frame, menu_row, first_col),
        Some(malibu),
        "first menu entry must not use the modal title accent"
    );
}

// traceability: F-058-UBI-03
#[test]
fn find_highlight_skipped_when_caret_is_not_on_the_query() {
    let (mut app, _dir) = create_test_app("foo bar\n");
    app.handle_mouse(&MouseInput::CursorPosition { row: 0, col: 4 });
    app.handle_key("ctrl+f");
    for key in ["f", "o", "o"] {
        app.handle_key(key);
    }
    let frame = app.render_frame(80, 24);
    assert!(
        (0..8).all(|col| !find_match_themed(&frame, 0, col)),
        "caret on `bar` must not paint a `foo` highlight"
    );
}

// traceability: F-006-STA-02
#[test]
fn a_dragged_selection_is_drawn_in_reverse_video_up_to_its_last_byte() {
    let (mut app, _dir) = create_test_app("hello world\nsecond\n");
    drag(&mut app, (0, 1), (0, 5));
    let frame = app.render_frame(80, 24);
    let marked: Vec<u16> = (0..11)
        .filter(|col| selection_themed(&frame, 0, *col))
        .collect();
    assert_eq!(marked, vec![1, 2, 3, 4], "bytes 1..5 are `ello`");
    assert!(
        !selection_themed(&frame, 1, 0),
        "the next line is not selected"
    );
}

// traceability: F-006-STA-02
#[test]
fn a_backwards_drag_selects_the_same_cells() {
    let (mut app, _dir) = create_test_app("hello world\n");
    drag(&mut app, (0, 5), (0, 1));
    let frame = app.render_frame(80, 24);
    let marked: Vec<u16> = (0..11)
        .filter(|col| selection_themed(&frame, 0, *col))
        .collect();
    assert_eq!(marked, vec![1, 2, 3, 4]);
}

// traceability: F-006-STA-02
#[test]
fn a_selection_over_several_lines_marks_the_middle_line_and_each_break() {
    let (mut app, _dir) = create_test_app("alpha\n\nomega\n");
    drag(&mut app, (0, 2), (2, 3));
    let frame = app.render_frame(80, 24);
    let row0: Vec<u16> = (0..10)
        .filter(|col| selection_themed(&frame, 0, *col))
        .collect();
    assert_eq!(row0, vec![2, 3, 4, 5], "`pha` and the line break after it");
    let row1: Vec<u16> = (0..10)
        .filter(|col| selection_themed(&frame, 1, *col))
        .collect();
    assert_eq!(row1, vec![0], "the empty middle line is one selected cell");
    let row2: Vec<u16> = (0..10)
        .filter(|col| selection_themed(&frame, 2, *col))
        .collect();
    assert_eq!(row2, vec![0, 1, 2], "`ome`");
}

// traceability: F-006-STA-02
#[test]
fn a_selected_wide_cluster_is_reversed_in_both_of_its_columns() {
    let (mut app, _dir) = create_test_app("漢漢a\n");
    drag(&mut app, (0, 0), (0, 2));
    let frame = app.render_frame(80, 24);
    let marked: Vec<u16> = (0..6)
        .filter(|col| selection_themed(&frame, 0, *col))
        .collect();
    assert_eq!(marked, vec![0, 1], "the first 漢 and its continuation");
}

// traceability: F-006-STA-02
#[test]
fn a_click_or_an_empty_range_draws_no_selection() {
    let (mut app, _dir) = create_test_app("hello\n");
    app.handle_mouse(&MouseInput::CursorPosition { row: 0, col: 2 });
    drag(&mut app, (0, 2), (0, 2));
    let frame = app.render_frame(80, 24);
    assert!(
        (0..80).all(|col| !selection_themed(&frame, 0, col)),
        "nothing is selected"
    );
}

// traceability: F-006-STA-02
#[test]
fn the_selection_is_drawn_in_the_raw_view_too() {
    let (mut app, _dir) = create_test_app("# Title\n");
    app.handle_key("ctrl+r");
    drag(&mut app, (0, 0), (0, 3));
    let frame = app.render_frame(80, 24);
    let marked: Vec<u16> = (0..8)
        .filter(|col| selection_themed(&frame, 0, *col))
        .collect();
    assert_eq!(marked, vec![0, 1, 2], "`# T` in raw view is three cells");
}

// traceability: F-006-STA-02
#[test]
fn a_selection_scrolls_with_the_text() {
    let (mut app, _dir) = create_test_app(&format!("{}\n", long_line()));
    app.render_frame(80, 24);
    app.handle_key("end");
    app.render_frame(80, 24);
    let offset = app.view_offsets.hscroll;
    drag(&mut app, (0, 10), (0, 14));
    let frame = app.render_frame(80, 24);
    // The pointer columns were taken after scrolling, so the selection is
    // bytes offset+10 .. offset+14, drawn at screen columns 10..14.
    let marked: Vec<u16> = (0..80)
        .filter(|col| selection_themed(&frame, 0, *col))
        .collect();
    assert_eq!(marked, vec![10, 11, 12, 13]);
    assert_eq!(app.selection_anchor_col, Some(offset + 10));
}

fn type_palette(app: &mut EditorApp, query: &str) {
    app.handle_key("ctrl+p");
    for ch in query.chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
}

// traceability: F-028-EVT-03
#[test]
fn closing_the_doctor_overlay_clears_the_status_notification() {
    let (mut app, _dir) = create_test_app("hello\n");
    type_palette(&mut app, "doctor");
    assert!(
        app.doctor_report.is_some(),
        "precondition: the report is up"
    );
    assert_eq!(
        app.notification, None,
        "the palette's hint does not outlive the palette"
    );
    app.handle_key("esc");
    assert!(app.doctor_report.is_none());
    assert_eq!(app.notification, None);
    let frame = app.render_frame(80, 24);
    assert!(
        !row_text(&frame, 23).contains("Command Palette"),
        "{:?}",
        row_text(&frame, 23)
    );
}

// traceability: F-028-EVT-03
#[test]
fn closing_the_audit_overlay_clears_the_status_notification() {
    let (mut app, _dir) = create_test_app("hello\n");
    type_palette(&mut app, "audit");
    assert!(app.audit_report.is_some(), "precondition: the report is up");
    assert_eq!(app.notification, None);
    app.handle_key("esc");
    assert!(app.audit_report.is_none());
    assert_eq!(app.notification, None);
}

// Control test: the palette's own Esc path clears its hint; it witnesses no
// F-028-EVT-03 overlay-close behaviour (editxr #253).
// traceability: untraced - control test for the palette's own Esc path; no requirement governs it (editxr #253)
#[test]
fn a_palette_that_is_closed_without_running_anything_still_clears_its_hint() {
    // Control: the pre-existing Esc path of the palette itself.
    let (mut app, _dir) = create_test_app("hello\n");
    app.handle_key("ctrl+p");
    assert!(app.notification.is_some(), "the palette shows its hint");
    app.handle_key("esc");
    assert_eq!(app.notification, None);
}

fn doctor_summary_on_screen(app: &mut EditorApp, width: u16, height: u16) -> bool {
    frame_text(&app.render_frame(width, height)).contains("Doctor:")
}

// traceability: F-030-STA-02
#[test]
fn the_doctor_summary_is_reachable_by_page_down_on_a_small_screen() {
    let (mut app, _dir) = create_test_app("hello\n");
    app.render_frame(60, 12);
    type_palette(&mut app, "doctor");
    assert!(
        !doctor_summary_on_screen(&mut app, 60, 12),
        "precondition: the summary is the last line and is clipped at first"
    );
    app.handle_key("page-down");
    app.handle_key("page-down");
    assert!(doctor_summary_on_screen(&mut app, 60, 12));
    // Esc closes it and the next report starts from the top again.
    app.handle_key("esc");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    type_palette(&mut app, "doctor");
    assert!(!doctor_summary_on_screen(&mut app, 60, 12));
}

// traceability: F-030-STA-02
#[test]
fn every_scroll_key_moves_the_window_and_none_moves_the_document() {
    let (mut app, _dir) = create_test_app("hello\n");
    app.render_frame(60, 12);
    type_palette(&mut app, "doctor");
    let revision = app.editor_state.document.revision();
    let cursor = (app.cursor_row, app.cursor_col);
    let total = app.doctor_report_lines().len();
    let rows = 12 - 2 - 1;
    assert!(
        total > rows,
        "precondition: the report is taller than the box"
    );
    let last = total - rows;
    app.handle_key("down");
    assert_eq!(app.view_offsets.overlay_scroll, 1);
    app.handle_key("up");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    app.handle_key("up");
    assert_eq!(app.view_offsets.overlay_scroll, 0, "clamped at the top");
    app.handle_key("end");
    assert_eq!(app.view_offsets.overlay_scroll, last);
    app.handle_key("down");
    assert_eq!(app.view_offsets.overlay_scroll, last, "clamped at the end");
    app.handle_key("home");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    app.handle_key("page-down");
    assert_eq!(app.view_offsets.overlay_scroll, rows.min(last));
    app.handle_key("page-up");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    app.handle_key("x");
    assert_eq!(
        app.view_offsets.overlay_scroll, 0,
        "any other key is swallowed"
    );
    assert_eq!(app.editor_state.document.revision(), revision);
    assert_eq!((app.cursor_row, app.cursor_col), cursor);
}

// traceability: F-030-STA-02
#[test]
fn a_report_that_fits_the_box_is_shown_whole_with_no_hint() {
    let (mut app, _dir) = create_test_app("hello\n");
    app.render_frame(80, 24);
    type_palette(&mut app, "doctor");
    let text = frame_text(&app.render_frame(80, 24));
    assert!(text.contains("Doctor:"));
    assert!(!text.contains("PgDn"), "no hint when nothing is clipped");
    app.handle_key("page-down");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
}

// traceability: F-030-STA-02
#[test]
fn the_audit_report_scrolls_the_same_way() {
    let (mut app, _dir) = create_test_app("hello\n");
    app.render_frame(60, 12);
    app.audit_report = Some(
        (0..18)
            .map(|i| format!("[Approved] line {i:02}"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let first = frame_text(&app.render_frame(60, 12));
    assert!(first.contains("line 00"));
    assert!(!first.contains("line 17"));
    app.handle_key("end");
    let last = frame_text(&app.render_frame(60, 12));
    assert!(last.contains("line 17"), "{last}");
    assert!(!last.contains("line 00"));
    assert!(last.contains("of 18"), "{last}");
}

// traceability: F-030-STA-02
#[test]
fn the_overlay_window_always_reaches_the_last_line() {
    // Enumeration source: every (total, capacity) pair around the boundary.
    for capacity in 1..=6usize {
        for total in 1..=12usize {
            let mut seen_last = false;
            for scroll in 0..=total {
                let (start, end, hint) = overlay_window(total, capacity, scroll);
                assert!(start <= end && end <= total);
                let rows = (end - start) + usize::from(hint);
                assert!(rows <= capacity.max(1), "{total} {capacity} {scroll}");
                if total <= capacity {
                    assert_eq!((start, end, hint), (0, total, false));
                }
                seen_last |= end == total;
            }
            assert!(seen_last, "line {total} unreachable at capacity {capacity}");
        }
    }
}

// traceability: F-006-EVT-03
#[test]
fn a_click_and_a_drag_press_after_a_wide_character_land_on_the_byte_after_it() {
    // 中 is two columns and three bytes: `a` is in column 2 at byte 3, `b` in
    // column 3 at byte 4, and column 4 is the end of the line at byte 5. A
    // mapping that counts characters puts column 2 at the end of the line
    // and column 1 (the right half of 中) after it, one cell late.
    let (mut app, _dir) = create_test_app("中ab\n");
    app.render_frame(80, 24);
    // The first click is on a line that is not engaged yet; the later ones
    // are on the raw line it engaged. Both reach the same bytes.
    for (col, byte) in [(2usize, 3usize), (1, 0), (2, 3), (3, 4), (4, 5)] {
        app.handle_mouse(&MouseInput::CursorPosition { row: 0, col });
        assert_eq!(app.cursor_col, byte, "a click in column {col}");
    }
    // A press after 中 anchors the selection on `a`, and the drag to column 3
    // selects exactly `a` (F-006-EVT-03 with the cluster mapping).
    app.handle_mouse(&MouseInput::CursorPosition { row: 0, col: 2 });
    app.handle_mouse(&MouseInput::SelectionRange {
        start_row: 0,
        start_col: 3,
        end_row: 0,
        end_col: 3,
    });
    assert_eq!(app.selection_anchor_col, Some(3), "the anchor is on `a`");
    assert_eq!(app.cursor_col, 4, "the caret is on `b`");
    let frame = app.render_frame(80, 24);
    let marked: Vec<u16> = (0..5)
        .filter(|col| selection_themed(&frame, 0, *col))
        .collect();
    assert_eq!(marked, vec![2], "only `a` is reversed, not 中");
}

// traceability: F-003-STA-02
#[test]
fn the_caret_and_the_click_agree_with_the_cells_on_a_line_with_wide_and_combining_text() {
    // Columns: é 1, 漢 2, x 1. The line is engaged by the click, so it is
    // drawn as its bytes, which is the path `caret_column` and
    // `source_col_for_screen` map by columns (F-003-STA-02).
    let (mut app, _dir) = create_test_app("e\u{301}漢x\n");
    app.handle_mouse(&MouseInput::CursorPosition { row: 0, col: 0 });
    app.handle_key("end");
    let frame = app.render_frame(80, 24);
    assert_eq!(frame.cursor().map(|c| c.col), Some(4));
    // Column 2 and 3 are the two halves of 漢: both land before it.
    for col in [1usize, 2] {
        app.handle_mouse(&MouseInput::CursorPosition { row: 0, col });
        assert_eq!(app.cursor_col, 3, "column {col} is inside 漢");
    }
    app.handle_mouse(&MouseInput::CursorPosition { row: 0, col: 3 });
    assert_eq!(app.cursor_col, 6, "column 3 is the x");
}

// traceability: F-003-STA-02
#[test]
fn a_cjk_body_line_declares_two_columns_per_wide_cell() {
    let (mut app, _dir) = create_test_app("漢字a\n");
    let frame = app.render_frame(80, 24);
    let widths: Vec<u8> = (0..5)
        .map(|col| frame.cell(CellPosition { row: 0, col }).unwrap().width)
        .collect();
    assert_eq!(widths, vec![2, 0, 2, 0, 1]);
    assert_eq!(glyph_at(&frame, 0, 4), "a");
    assert_cells_declare_their_width(&frame, "CJK body");
}

// traceability: F-003-STA-02
#[test]
fn a_combining_mark_in_the_body_is_sent_to_the_terminal() {
    let (mut app, _dir) = create_test_app("e\u{301}e\u{301}e\u{301} abc\n");
    let frame = app.render_frame(80, 24);
    assert_eq!(
        row_text(&frame, 0).trim_end(),
        "e\u{301}e\u{301}e\u{301} abc"
    );
    let mut bytes = Vec::new();
    editxr_terminal::render_frame(&mut bytes, &frame).expect("memory render");
    let sent = String::from_utf8(bytes).expect("UTF-8");
    assert_eq!(sent.matches('\u{301}').count(), 3);
}

// traceability: F-005-EVT-01 - issue 277 cluster arrow regression
#[test]
fn arrow_keys_cross_whole_graphemes() {
    let (mut app, _dir) = create_test_app("ae\u{301}b\n");
    let revision = app.editor_state.document.revision();
    app.handle_key("home");
    app.handle_key("right");
    app.handle_key("right");
    assert_eq!(app.cursor_col, 4, "arrow must cross combining cluster");
    let frame = app.render_frame(80, 24);
    assert_eq!(frame.cursor().map(|c| c.col), Some(2));
    // Motion is not an edit: the document revision is unchanged.
    assert_eq!(app.editor_state.document.revision(), revision);
}

// traceability: F-005-EVT-01 - issue 277 reverse motion, joined emoji, line edges
#[test]
fn arrow_keys_never_land_inside_a_cluster_or_off_the_line() {
    // a + é (e + U+0301) + joined family emoji (man ZWJ woman ZWJ girl) + b: the
    // clusters start at bytes 0, 1, 4 and 22; the line ends at byte 23.
    let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
    let line = format!("ae\u{301}{family}b");
    let (mut app, _dir) = create_test_app(&format!("{line}\n"));
    let revision = app.editor_state.document.revision();
    app.handle_key("end");
    assert_eq!(app.cursor_col, line.len());
    // Reverse: one Left per cluster, never an intermediate scalar.
    app.handle_key("left");
    assert_eq!(app.cursor_col, 22, "left lands before b");
    app.handle_key("left");
    assert_eq!(app.cursor_col, 4, "left crosses the whole joined emoji");
    app.handle_key("left");
    assert_eq!(app.cursor_col, 1, "left crosses the combining cluster");
    app.handle_key("left");
    assert_eq!(app.cursor_col, 0, "left lands on the line start");
    // Line edge: Left at the document start does not move.
    app.handle_key("left");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, 0),
        "left at the start stays"
    );
    // Forward: Right visits the same boundaries and stops at the line end.
    for want in [1, 4, 22, line.len()] {
        app.handle_key("right");
        assert_eq!(
            (app.cursor_row, app.cursor_col),
            (0, want),
            "right lands on a cluster boundary"
        );
    }
    // Motion is not an edit: the source and its revision are untouched.
    assert_eq!(app.current_line_content(), line);
    assert_eq!(app.editor_state.document.revision(), revision);
}

// mutant: crates/editxr-app/src/editor/overlay_text.rs::scroll_overlay (swapping "pagedown" and "pageup" directions, stepping "pagedown" by 1 instead of rows, or ignoring "pagedown"/"pageup" fails r1065_253_ovpg_01_02_pagedown_and_pageup_scroll_and_clamp).
// traceability: untraced - R1065-253-OVPG-01, R1065-253-OVPG-02 (#253) pagedown and pageup scroll the report window by rows and clamp like page-down and page-up
#[test]
fn r1065_253_ovpg_01_02_pagedown_and_pageup_scroll_and_clamp() {
    let (mut app, _dir) = create_test_app("hello\n");
    app.render_frame(60, 12);
    type_palette(&mut app, "doctor");
    let total = app.doctor_report_lines().len();
    let rows = 12 - 2 - 1;
    assert!(total > rows, "precondition: report is taller than viewport");
    let last = total - rows;

    app.handle_key("pagedown");
    assert_eq!(app.view_offsets.overlay_scroll, rows.min(last));
    app.handle_key("pagedown");
    assert_eq!(app.view_offsets.overlay_scroll, last);
    app.handle_key("pagedown");
    assert_eq!(app.view_offsets.overlay_scroll, last);

    app.handle_key("pageup");
    assert_eq!(app.view_offsets.overlay_scroll, last.saturating_sub(rows));
    app.handle_key("pageup");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    app.handle_key("pageup");
    assert_eq!(app.view_offsets.overlay_scroll, 0);

    // Hyphenated spellings remain identical.
    app.handle_key("page-down");
    assert_eq!(app.view_offsets.overlay_scroll, rows.min(last));
    app.handle_key("page-up");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
}

// mutant: crates/editxr-app/src/editor/overlay_text.rs::scroll_overlay (bypassing the total <= capacity guard for "pagedown" or mutating document state fails r1065_253_ovpg_03_pagedown_and_pageup_noop_when_fitting_and_preserve_document).
// traceability: untraced - R1065-253-OVPG-03 (#253) pagedown and pageup stay at zero when the report fits and never alter the document
#[test]
fn r1065_253_ovpg_03_pagedown_and_pageup_noop_when_fitting_and_preserve_document() {
    let (mut app, _dir) = create_test_app("hello\n");
    app.render_frame(80, 24);
    type_palette(&mut app, "doctor");
    let bytes_before = app.document_bytes();
    let revision_before = app.editor_state.document.revision();
    let cursor_before = (app.cursor_row, app.cursor_col);
    let total = app.doctor_report_lines().len();
    assert!(total <= 22, "precondition: report fits inside 80x24 box");

    app.handle_key("pagedown");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    app.handle_key("pageup");
    assert_eq!(app.view_offsets.overlay_scroll, 0);

    // Exact boundary capacity == total (viewport height == total + 2).
    app.render_frame(80, u16::try_from(total + 2).unwrap());
    app.handle_key("pagedown");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    app.handle_key("pageup");
    assert_eq!(app.view_offsets.overlay_scroll, 0);

    // Adjacent boundary capacity == total - 1 (viewport height == total + 1) scrolls on "pagedown".
    app.render_frame(80, u16::try_from(total + 1).unwrap());
    app.handle_key("pagedown");
    assert_eq!(app.view_offsets.overlay_scroll, 2);
    app.handle_key("pageup");
    assert_eq!(app.view_offsets.overlay_scroll, 0);

    assert_eq!(app.document_bytes(), bytes_before);
    assert_eq!(app.editor_state.document.revision(), revision_before);
    assert_eq!((app.cursor_row, app.cursor_col), cursor_before);
}
