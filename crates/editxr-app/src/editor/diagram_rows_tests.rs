//! Tests for #493: the flowchart preview reserves virtual rows below its fence instead of
//! painting over the fence source. Deterministic: the async render is pumped to completion.

use super::tests::create_test_app;
use super::*;
use std::fmt::Write as _;

const W: u16 = 80;
const H: u16 = 40;

/// Three-line fence: a TD chain that draws about eleven rows.
const DOC: &str = "intro\n```mermaid\ngraph TD\nA[Start] --> B[Middle] --> C[Finish]\n```\nafter one\nafter two\n";

fn text_of(frame: &Frame, row: impl TryInto<u16>) -> String {
    let row = row.try_into().unwrap_or(u16::MAX);
    (0..W)
        .map(|col| {
            frame
                .cell(CellPosition { row, col })
                .map_or(' ', |c| c.glyph.chars().next().unwrap_or(' '))
        })
        .collect::<String>()
        .trim_end()
        .to_string()
}

fn screen(frame: &Frame) -> Vec<String> {
    (0..H).map(|r| text_of(frame, r)).collect()
}

/// Run the poll/render loop until the driver's reservation matches `want_reserved`; PANICS on
/// timeout so a slow or broken render can never pass a test vacuously.
fn settle(app: &mut EditorApp, want_reserved: bool) -> Frame {
    settle_at(app, want_reserved, H)
}

fn settle_at(app: &mut EditorApp, want_reserved: bool, height: u16) -> Frame {
    for _ in 0..1000 {
        app.diagram_preview_poll(W, height);
        let _ = app.render_frame(W, height);
        app.diagram_preview_poll(W, height);
        if app.diagram_preview.reserved_rows().is_some() == want_reserved {
            return app.render_frame(W, height);
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("the reservation never became {want_reserved}");
}

/// Run the loop until some row of the frame contains `needle`; PANICS on timeout.
///
/// For the "no reservation" cases `settle(.., false)` is NOT enough: "nothing reserved" is already
/// true before the async render has finished, so it returned at once and the frame was checked
/// before the fallback had been painted (flaky on slower hosts, red on macOS CI).
fn settle_until_text(app: &mut EditorApp, height: u16, needle: &str) -> Frame {
    for _ in 0..1000 {
        app.diagram_preview_poll(W, height);
        let _ = app.render_frame(W, height);
        app.diagram_preview_poll(W, height);
        let frame = app.render_frame(W, height);
        if (0..height).any(|r| text_of(&frame, r).contains(needle)) {
            return frame;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("no row ever contained {needle:?}");
}

/// One loop iteration (poll, render, poll) without waiting for anything.
fn tick(app: &mut EditorApp) -> Frame {
    tick_at(app, H)
}

fn tick_at(app: &mut EditorApp, height: u16) -> Frame {
    app.diagram_preview_poll(W, height);
    let frame = app.render_frame(W, height);
    app.diagram_preview_poll(W, height);
    frame
}

fn app_with(doc: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(doc);
    // park the caret on the first line, outside the fence
    app.cursor_row = 0;
    app.cursor_col = 0;
    (app, dir)
}

// traceability: F-012 - a 3-line fence draws the whole diagram below it; source text is unchanged
#[test]
fn three_line_fence_draws_full_diagram_below_it_and_keeps_the_source() {
    let _lock = crate::diagram_scheduler::serial_diagram_worker_for_tests();
    let (mut app, _dir) = app_with(DOC);
    let before = app.document_bytes();
    let frame = settle(&mut app, true);
    let rows = screen(&frame);
    let (_, reserved) = app.diagram_preview.reserved_rows().expect("reserved");
    assert!(reserved >= 8, "the drawing is tall: {reserved}");
    // the fence source is still on screen
    assert!(rows[2].contains("graph TD"), "{rows:#?}");
    assert!(rows[3].contains("A[Start]"), "{rows:#?}");
    // the drawing starts below the closing fence (row 4 is the closer)
    let drawn: Vec<&String> = rows[5..5 + reserved].iter().collect();
    for want in ["│ Start │", "│ Middle │", "│ Finish │"] {
        assert!(
            drawn.iter().any(|r| r.contains(want)),
            "{want} in {drawn:#?}"
        );
    }
    assert!(
        !rows[..5].iter().any(|r| r.contains("│ Start │")),
        "nothing is painted over the fence rows"
    );
    // the text after the fence follows the reserved rows
    assert_eq!(rows[5 + reserved], "after one", "{rows:#?}");
    assert_eq!(
        app.document_bytes(),
        before,
        "the document text is untouched"
    );
}

// traceability: F-012 - caret inside the fence hides the preview and frees the rows
#[test]
fn caret_inside_the_fence_hides_the_preview_and_releases_the_rows() {
    let _lock = crate::diagram_scheduler::serial_diagram_worker_for_tests();
    let (mut app, _dir) = app_with(DOC);
    settle(&mut app, true);
    app.cursor_row = 2;
    let frame = settle(&mut app, false);
    let rows = screen(&frame);
    assert!(app.diagram_preview.reserved_rows().is_none());
    assert!(!rows.iter().any(|r| r.contains("│ Start │")), "{rows:#?}");
    assert_eq!(
        rows[5], "after one",
        "no reserved gap while editing: {rows:#?}"
    );
    // leaving the fence brings the drawing back
    app.cursor_row = 5;
    let frame = settle(&mut app, true);
    assert!(
        screen(&frame).iter().any(|r| r.contains("│ Finish │")),
        "{:#?} {:?}",
        screen(&frame),
        app.diagram_preview.reserved_rows()
    );
}

// traceability: F-012 - the caret below the reserved rows is drawn on its own row
#[test]
fn caret_row_below_reserved_rows_is_offset_by_them() {
    let _lock = crate::diagram_scheduler::serial_diagram_worker_for_tests();
    let (mut app, _dir) = app_with(DOC);
    settle(&mut app, true);
    let (_, reserved) = app.diagram_preview.reserved_rows().unwrap();
    app.cursor_row = 5;
    let frame = settle(&mut app, true);
    let want = u16::try_from(5 + reserved).unwrap();
    assert_eq!(frame.display_cursor().map(|p| p.row), Some(want));
}

// traceability: F-012 - a click on a reserved row lands on the closing fence line
#[test]
fn click_on_reserved_row_maps_to_the_closing_fence_line() {
    let _lock = crate::diagram_scheduler::serial_diagram_worker_for_tests();
    let (mut app, _dir) = app_with(DOC);
    settle(&mut app, true);
    // screen row 8 is a virtual row (closer is row 4)
    app.handle_mouse(&MouseInput::CursorPosition { row: 8, col: 0 });
    assert_eq!(app.cursor_row, 4, "closing fence is source line index 4");
}

// traceability: F-012 - drag selection ending on reserved rows counts source lines
#[test]
fn drag_selection_across_reserved_rows_selects_source_lines() {
    let _lock = crate::diagram_scheduler::serial_diagram_worker_for_tests();
    let (mut app, _dir) = app_with(DOC);
    settle(&mut app, true);
    let (_, reserved) = app.diagram_preview.reserved_rows().unwrap();
    let after_one = u16::try_from(4 + 1 + reserved).unwrap();
    app.handle_mouse(&MouseInput::SelectionRange {
        start_row: 1,
        start_col: 0,
        end_row: usize::from(after_one),
        end_col: 3,
    });
    assert_eq!(app.selection_anchor_row, Some(1));
    assert_eq!(app.cursor_row, 5, "'after one' is source line index 5");
}

// traceability: F-012 - a drawing over the canvas limits still falls back to the compact chain
#[test]
fn oversize_drawing_reserves_nothing_and_falls_back_to_the_compact_chain() {
    let _lock = crate::diagram_scheduler::serial_diagram_worker_for_tests();
    let mut doc = String::from("intro\n```mermaid\ngraph TD\n");
    for i in 0..40 {
        let _ = writeln!(doc, "N{i} --> N{}", i + 1);
    }
    doc.push_str("```\nafter\n");
    let (mut app, _dir) = app_with(&doc);
    let frame = settle_until_text(&mut app, H, "compact chain");
    assert!(app.diagram_preview.reserved_rows().is_none());
    let rows = screen(&frame);
    assert!(
        rows.iter().any(|r| r.contains("compact chain")),
        "{rows:#?}"
    );
}

// traceability: F-012 - virtual rows are not document lines
#[test]
fn reserved_rows_are_not_part_of_the_document_or_the_line_count() {
    let _lock = crate::diagram_scheduler::serial_diagram_worker_for_tests();
    let (mut app, _dir) = app_with(DOC);
    let lines = app.line_count();
    settle(&mut app, true);
    assert_eq!(app.line_count(), lines);
}

fn caret_screen_row(frame: &Frame) -> u16 {
    frame.display_cursor().expect("caret visible").row
}

// traceability: F-012 - Down from the closing fence reaches the next SOURCE line, a whole drawing lower on screen
#[test]
fn down_from_the_closing_fence_skips_the_reserved_rows() {
    let _lock = crate::diagram_scheduler::serial_diagram_worker_for_tests();
    let (mut app, _dir) = app_with(DOC);
    settle(&mut app, true);
    let (_, n) = app.diagram_preview.reserved_rows().unwrap();
    app.cursor_row = 4; // the closing fence keeps the drawing
    let frame = settle(&mut app, true);
    assert_eq!(caret_screen_row(&frame), 4);
    app.handle_key("down");
    assert_eq!(app.cursor_row, 5, "the next source line, not a virtual row");
    let frame = settle(&mut app, true);
    assert_eq!(
        usize::from(caret_screen_row(&frame)),
        5 + n,
        "screen advances by 1 + reserved"
    );
    app.handle_key("up");
    assert_eq!(app.cursor_row, 4);
    let frame = settle(&mut app, true);
    assert_eq!(caret_screen_row(&frame), 4);
}

// traceability: F-012 - scrolling counts the reserved rows
#[test]
fn scrolling_to_the_closing_fence_keeps_the_drawing_rows_after_it() {
    let _lock = crate::diagram_scheduler::serial_diagram_worker_for_tests();
    let (mut app, _dir) = app_with(DOC);
    settle(&mut app, true);
    let (_, n) = app.diagram_preview.reserved_rows().unwrap();
    app.scroll_offset = 4;
    app.cursor_row = 4;
    let frame = settle(&mut app, true);
    // The closing fence is hidden in the rendered view (#545; the caret has not
    // been engaged by a key), but its row is still there and the drawing follows it.
    assert_eq!(text_of(&frame, 0), "");
    assert_eq!(text_of(&frame, 1 + n), "after one");
    assert!(text_of(&frame, 2).contains('│') || text_of(&frame, 3).contains('│'));
    // a short terminal: the caret two lines below the fence needs scrolling past the rows
    let frame = {
        app.cursor_row = 6;
        settle_at(&mut app, true, 20)
    };
    assert!(app.scroll_offset > 0, "scrolled so the caret row fits");
    assert!(caret_screen_row(&frame) < 19);
}

// traceability: F-012 - typing outside the fence keeps the reservation constant while the re-render is pending
#[test]
fn typing_outside_the_fence_never_changes_the_reserved_rows() {
    let _lock = crate::diagram_scheduler::serial_diagram_worker_for_tests();
    let (mut app, _dir) = app_with(DOC);
    settle(&mut app, true);
    let (line, n) = app.diagram_preview.reserved_rows().unwrap();
    for key in ["x", "y", "z"] {
        app.handle_key(key);
        for _ in 0..40 {
            let frame = tick(&mut app);
            assert_eq!(app.diagram_preview.reserved_rows(), Some((line, n)));
            assert_eq!(
                text_of(&frame, 5 + n),
                "after one",
                "rows below must not jump"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
}

// traceability: F-012 - the reservation follows the fence when a line is inserted above it
#[test]
fn newline_above_the_fence_moves_the_reservation_with_it() {
    let _lock = crate::diagram_scheduler::serial_diagram_worker_for_tests();
    let (mut app, _dir) = app_with(DOC);
    settle(&mut app, true);
    let (_, n) = app.diagram_preview.reserved_rows().unwrap();
    app.handle_key("enter");
    // a render with no poll in between must not hang the rows on the old line index
    let _ = app.render_frame(W, H);
    let attached = app
        .projection_ref()
        .and_then(editxr_core::markdown_projection::MarkdownProjection::reserved_rows);
    assert!(
        attached.is_none() || attached == Some((5, n)),
        "{attached:?}"
    );
    let frame = tick(&mut app);
    assert_eq!(app.diagram_preview.reserved_rows(), Some((5, n)));
    assert_eq!(text_of(&frame, 6 + n), "after one", "{:#?}", screen(&frame));
}

// traceability: F-012 - only the opener line and the fence body hide the drawing
#[test]
fn drawing_is_hidden_on_the_opener_and_body_but_not_on_the_closing_fence() {
    let _lock = crate::diagram_scheduler::serial_diagram_worker_for_tests();
    let (mut app, _dir) = app_with(DOC);
    settle(&mut app, true);
    for row in [1, 2, 3] {
        app.cursor_row = row;
        settle(&mut app, false);
    }
    app.cursor_row = 4;
    settle(&mut app, true);
}

// traceability: F-012 - press and drag across the drawing never collapse it
#[test]
fn press_and_drag_over_the_drawing_keep_the_reservation_constant() {
    let _lock = crate::diagram_scheduler::serial_diagram_worker_for_tests();
    let (mut app, _dir) = app_with(DOC);
    settle(&mut app, true);
    let (line, n) = app.diagram_preview.reserved_rows().unwrap();
    let after_row = 5 + n;
    app.handle_mouse(&MouseInput::CursorPosition {
        row: after_row,
        col: 1,
    });
    assert_eq!(app.cursor_row, 5);
    tick(&mut app);
    // the terminal reports each drag step as the cell the pointer is on now
    for row in (5..after_row).rev() {
        app.handle_mouse(&MouseInput::SelectionRange {
            start_row: row,
            start_col: 2,
            end_row: row,
            end_col: 2,
        });
        let frame = tick(&mut app);
        assert_eq!(
            app.diagram_preview.reserved_rows(),
            Some((line, n)),
            "row {row}"
        );
        assert_eq!(text_of(&frame, after_row), "after one");
        assert_eq!(
            app.cursor_row, 4,
            "reserved rows map to the closing fence line"
        );
        assert_eq!(app.cursor_col, 3, "at its end");
    }
    // a plain click on the drawing
    app.handle_mouse(&MouseInput::CursorPosition { row: 7, col: 0 });
    let frame = tick(&mut app);
    assert_eq!(app.diagram_preview.reserved_rows(), Some((line, n)));
    assert_eq!(text_of(&frame, after_row), "after one");
}

fn tall_doc(nodes: usize) -> String {
    let mut doc = String::from("intro\n```mermaid\ngraph TD\n");
    for i in 0..nodes {
        let _ = writeln!(doc, "N{i} --> N{}", i + 1);
    }
    doc.push_str("```\nafter\n");
    doc
}

// traceability: F-012-UNW-01 - a drawing that cannot be viewed in the terminal is not reserved
#[test]
fn a_drawing_taller_than_the_view_falls_back_to_the_compact_chain() {
    let _lock = crate::diagram_scheduler::serial_diagram_worker_for_tests();
    for (nodes, height) in [(7, 10), (7, 24), (10, 10), (10, 24), (10, 40)] {
        let (mut app, _dir) = app_with(&tall_doc(nodes));
        let frame = settle_until_text(&mut app, height, "drawing taller than the view");
        let rows: Vec<String> = (0..height).map(|r| text_of(&frame, r)).collect();
        assert!(
            app.diagram_preview.reserved_rows().is_none(),
            "{nodes} nodes in {height} rows"
        );
        assert!(
            rows.iter()
                .any(|r| r.contains("drawing taller than the view")),
            "{nodes} nodes in {height} rows: {rows:#?}"
        );
        assert_eq!(rows[0], "intro");
    }
}

fn overlay_survives(height: u16, open: impl FnOnce(&mut EditorApp)) {
    let _lock = crate::diagram_scheduler::serial_diagram_worker_for_tests();
    let (mut app, _dir) = app_with(DOC);
    settle_at(&mut app, true, height);
    open(&mut app);
    let over = tick_at(&mut app, height);
    app.diagram_preview.blank_drawing_for_test();
    let plain = tick_at(&mut app, height);
    let mut checked = 0;
    for row in 5..16 {
        for col in 0..W {
            let pos = CellPosition { row, col };
            let want = plain.cell(pos).map(|c| c.glyph.clone()).unwrap_or_default();
            if want.trim().is_empty() {
                continue;
            }
            checked += 1;
            assert_eq!(
                over.cell(pos).map(|c| c.glyph.clone()).unwrap_or_default(),
                want,
                "({row},{col})"
            );
        }
    }
    assert!(
        checked > 0,
        "the overlay must overlap the reserved rows for this test to mean anything"
    );
}

// traceability: F-012 - the command palette stays on top of the drawing
#[test]
fn command_palette_is_drawn_over_the_preview() {
    overlay_survives(H, |app| app.handle_key("ctrl+p"));
}

// traceability: F-012 - the context menu stays on top of the drawing
#[test]
fn context_menu_is_drawn_over_the_preview() {
    overlay_survives(24, |app| {
        app.handle_mouse(&MouseInput::RightClick { row: 8, col: 10 });
        assert!(app.context_menu.is_some(), "precondition: the menu is open");
    });
}

// traceability: F-012 - raw view shows source only: no preview paint, no reservation
#[test]
fn raw_view_hides_the_preview_and_leaves_the_lines_below_intact() {
    let _lock = crate::diagram_scheduler::serial_diagram_worker_for_tests();
    let (mut app, _dir) = app_with(DOC);
    let rendered = settle(&mut app, true);
    let (_, n) = app.diagram_preview.reserved_rows().unwrap();
    assert!(screen(&rendered).iter().any(|r| r.contains("│ Finish │")));
    let (scroll, row, col) = (app.scroll_offset, app.cursor_row, app.cursor_col);

    app.handle_key("ctrl+r");
    assert!(app.raw_view, "precondition: raw view is on");
    let raw = tick(&mut app);
    let rows = screen(&raw);
    assert!(
        !rows.iter().any(|r| r.contains('│') && r.contains("Start")),
        "{rows:#?}"
    );
    assert_eq!(rows[5], "after one", "{rows:#?}");
    assert_eq!(rows[6], "after two", "{rows:#?}");
    assert_eq!(
        (app.scroll_offset, app.cursor_row, app.cursor_col),
        (scroll, row, col)
    );

    app.handle_key("ctrl+r");
    assert!(!app.raw_view);
    let back = settle(&mut app, true);
    assert_eq!(text_of(&back, 5 + n), "after one");
    assert!(screen(&back).iter().any(|r| r.contains("│ Finish │")));
}

// traceability: F-012-UNW-01 - the compact-chain fallback is not painted in raw view either
#[test]
fn raw_view_does_not_paint_the_compact_chain_fallback() {
    let _lock = crate::diagram_scheduler::serial_diagram_worker_for_tests();
    let (mut app, _dir) = app_with(&tall_doc(7));
    let frame = settle_until_text(&mut app, 24, "compact chain");
    assert!(
        (0..24).any(|r| text_of(&frame, r).contains("compact chain")),
        "precondition: the fallback is painted in the rendered view"
    );
    app.handle_key("ctrl+r");
    let _ = app.render_frame(W, 24);
    let raw = app.render_frame(W, 24);
    let rows: Vec<String> = (0..24).map(|r| text_of(&raw, r)).collect();
    assert!(
        !rows.iter().any(|r| r.contains("compact chain")),
        "{rows:#?}"
    );
    assert_eq!(rows[2], "graph TD");
}
