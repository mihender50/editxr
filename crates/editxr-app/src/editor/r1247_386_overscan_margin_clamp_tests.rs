//! r1247-386 (ADR-007 VP2-01): optional projection margins are clamped, measured in
//! visual rows and display columns, and never change what the editor shows.
use super::tests::create_test_app;
use super::*;
use editxr_core::viewport_cache::{OverscanMargins, OverscanPlan, OverscanRequest};
use std::fmt::Write as _;

const WIDTH: u16 = 20;
const HEIGHT: u16 = 8;
const TEXT_ROWS: usize = HEIGHT as usize - 1;
const PARAGRAPHS: usize = 60;

/// Display columns of `text`, counted here and not by the code under test:
/// combining marks take none, CJK ideographs two, everything else one.
fn width_of(text: &str) -> usize {
    text.chars()
        .map(|c| match u32::from(c) {
            0x0300..=0x036f => 0,
            0x4e00..=0x9fff => 2,
            _ => 1,
        })
        .sum()
}

/// Ideograph pairs in the table's wide cell: 60 make a row of 252 columns, 30 one of 132.
const WIDE: usize = 60;
const NARROW: usize = 30;

/// A table whose last row holds `pairs` ideograph pairs, then sixty long
/// paragraphs holding wide glyphs and combining marks; each wraps to several
/// visual rows.
fn fixture(pairs: usize) -> (String, String) {
    let wide_cell = "漢字".repeat(pairs);
    let table_row = format!("| 1 | {wide_cell} | e\u{301}nd |");
    let paragraphs = (0..PARAGRAPHS).fold(String::new(), |mut acc, n| {
        let _ = writeln!(
            acc,
            "para{n} wörd 漢字 e\u{301}x zero\u{200d}width tail words that keep going until the line wraps again and again"
        );
        acc
    });
    let text = format!("| id | a | b |\n|---|---|---|\n{table_row}\n\n{paragraphs}");
    (text, table_row)
}

/// Everything the reader can see or do, captured without looking at the observer.
#[derive(Debug, PartialEq)]
struct Observed {
    frame: Viewport,
    caret: (usize, usize),
    bytes: Vec<u8>,
    revision: BufferRevision,
    edited_frame: Viewport,
    undone_frame: Viewport,
    undone_bytes: Vec<u8>,
    hits: Vec<(usize, usize)>,
}

/// What the layout says about the first frame, read from the layout and not the plan.
#[derive(Debug)]
struct Geometry {
    scroll_row: usize,
    scroll_col: usize,
    content_width: usize,
    total_rows: usize,
    widest: usize,
}

fn run(
    width: u16,
    caret_row: usize,
    caret_at_end: bool,
    pairs: usize,
    request: Option<OverscanRequest>,
) -> (Observed, OverscanPlan, Geometry) {
    let (text, _) = fixture(pairs);
    let (mut app, _dir) = create_test_app(&text);
    app.set_soft_wrap(true);
    if let Some(request) = request {
        app.set_overscan_request(request);
    }
    let place = |app: &mut EditorApp| {
        app.cursor_row = caret_row;
        app.cursor_col = if caret_at_end {
            app.editor_state
                .document
                .rope()
                .line_to_string(caret_row)
                .map_or(0, |line| line.trim_end_matches('\n').len())
        } else {
            0
        };
    };
    place(&mut app);
    let frame = viewport(&app.render_frame(width, HEIGHT), width);
    let plan = app.overscan_admitted.clone();
    let layout = app.reflow_layout(width, HEIGHT).clone();
    let geometry = Geometry {
        scroll_row: app.scroll_offset,
        scroll_col: layout.scroll_col,
        content_width: usize::from(layout.content_width),
        total_rows: layout.visual_lines.len(),
        widest: layout
            .visual_lines
            .iter()
            .map(|line| width_of(&line.text))
            .max()
            .unwrap_or(0),
    };
    let caret = (app.cursor_row, app.cursor_col);
    let bytes = app.document_bytes();
    let revision = app.editor_state.document.revision();

    app.handle_key("Z");
    let edited_frame = viewport(&app.render_frame(width, HEIGHT), width);
    app.handle_key("ctrl+z");
    let undone_frame = viewport(&app.render_frame(width, HEIGHT), width);
    let undone_bytes = app.document_bytes();

    place(&mut app);
    let _ = app.render_frame(width, HEIGHT);
    let mut hits = Vec::new();
    for row in 0..TEXT_ROWS {
        for col in 0..usize::from(width) {
            app.handle_mouse(&MouseInput::CursorPosition { row, col });
            hits.push((app.cursor_row, app.cursor_col));
        }
    }
    let observed = Observed {
        frame,
        caret,
        bytes,
        revision,
        edited_frame,
        undone_frame,
        undone_bytes,
        hits,
    };
    (observed, plan, geometry)
}

/// The editable viewport of a frame: every cell of the text rows plus the caret
/// cell. The status row is left out because it names the scratch file, which
/// differs between two runs for reasons that have nothing to do with margins.
#[derive(Debug, PartialEq)]
struct Viewport {
    cells: Vec<String>,
    cursor: Option<CellPosition>,
}

fn viewport(frame: &Frame, width: u16) -> Viewport {
    let rows = u16::try_from(TEXT_ROWS).expect("small");
    Viewport {
        cells: (0..rows)
            .flat_map(|row| (0..width).map(move |col| CellPosition { row, col }))
            .map(|at| format!("{:?}", frame.cell(at)))
            .collect(),
        cursor: frame.cursor(),
    }
}

/// Field by field, so a failure names what changed instead of dumping two frames.
fn assert_same(with: &Observed, zero: &Observed, label: &str) {
    assert_eq!(with.caret, zero.caret, "{label}: caret");
    assert_eq!(with.bytes, zero.bytes, "{label}: source bytes");
    assert_eq!(with.revision, zero.revision, "{label}: revision");
    assert_eq!(
        with.undone_bytes, zero.undone_bytes,
        "{label}: bytes after undo"
    );
    assert_eq!(with.hits, zero.hits, "{label}: hit tests");
    assert_eq!(with.frame, zero.frame, "{label}: visible frame");
    assert_eq!(
        with.edited_frame, zero.edited_frame,
        "{label}: frame after an edit"
    );
    assert_eq!(
        with.undone_frame, zero.undone_frame,
        "{label}: frame after undo"
    );
}

fn nothing_admitted(plan: &OverscanPlan) -> bool {
    [&plan.top, &plan.bottom, &plan.left, &plan.right]
        .iter()
        .all(|region| region.rows.is_empty() || region.cols.is_empty())
}

// traceability: untraced - OSC-01/OSC-02/OSC-03 margins -1, 129, 128, 0 admit 0, 128, 128, 0 visual rows and display columns and the editable view equals the zero-margin view (EX-386).
// mutant: A1 removes the upper clamp in clamp_margin (129 rows admitted); A2 counts source lines instead of visual rows (`rows: self.editor_state.document.rope().len_lines()` in admit_overscan); A4 makes admit_overscan advance scroll_offset by the bottom margin and set user_scrolled.
#[test]
fn osc_gherkin_margins_clamp_and_leave_the_editable_view_unchanged() {
    let (zero, zero_plan, _) = run(WIDTH, 2, true, WIDE, None);
    let request = OverscanRequest {
        top: -1,
        bottom: 129,
        left: 128,
        right: 0,
    };
    let (with, plan, geo) = run(WIDTH, 2, true, WIDE, Some(request));

    assert!(nothing_admitted(&zero_plan), "no request, no optional work");
    assert_eq!(
        plan.margins,
        OverscanMargins {
            top: 0,
            bottom: 128,
            left: 128,
            right: 0,
        }
    );
    assert_eq!(geo.scroll_row, 0, "the table row is on the first screen");
    assert!(
        geo.scroll_col >= 128,
        "the caret panned the wide row: {geo:?}"
    );
    assert!(
        geo.total_rows > 3 * (PARAGRAPHS + 4),
        "wrapped rows outnumber source lines: {geo:?}"
    );
    let end = geo.scroll_row + TEXT_ROWS;
    let (first, last) = (geo.scroll_col, geo.scroll_col + geo.content_width);
    assert_eq!(plan.top.rows, 0..0, "top stops at the first row");
    assert_eq!(plan.bottom.rows, end..end + 128);
    assert_eq!(plan.bottom.cols, first - 128..last);
    assert_eq!(plan.left.rows, geo.scroll_row..end);
    assert_eq!(plan.left.cols, first - 128..first);
    assert_eq!(
        plan.right.cols,
        last..last,
        "a zero right margin admits nothing"
    );

    assert_same(&with, &zero, "gherkin");
}

// traceability: untraced - OSC-02 top and right margins measured in visual rows and display columns from a mid-document viewport, clamped from 129 (EX-386).
// mutant: A1 removes the upper clamp (129 requested on top and right); A2 counts source lines instead of visual rows.
#[test]
fn osc_top_and_right_margins_are_visual_rows_and_display_columns() {
    let (zero, _, _) = run(WIDTH, 40, false, WIDE, None);
    let request = OverscanRequest {
        top: 129,
        bottom: -1,
        left: 0,
        right: 129,
    };
    let (with, plan, geo) = run(WIDTH, 40, false, WIDE, Some(request));
    let (_, table_row) = fixture(WIDE);

    assert_eq!(
        plan.margins,
        OverscanMargins {
            top: 128,
            bottom: 0,
            left: 0,
            right: 128,
        }
    );
    assert!(geo.scroll_row >= 128, "deep in the document: {geo:?}");
    assert_eq!(geo.scroll_col, 0);
    assert!(geo.widest >= geo.content_width + 128, "{geo:?}");
    assert_eq!(
        geo.widest,
        width_of(&table_row),
        "the widest row is the table row"
    );
    let end = geo.scroll_row + TEXT_ROWS;
    assert_eq!(plan.top.rows, geo.scroll_row - 128..geo.scroll_row);
    assert_eq!(plan.top.cols, 0..geo.content_width + 128);
    assert_eq!(plan.bottom.rows, end..end);
    assert_eq!(plan.left.cols, 0..0);
    assert_eq!(plan.right.rows, geo.scroll_row..end);
    assert_eq!(plan.right.cols, geo.content_width..geo.content_width + 128);

    assert_same(&with, &zero, "top and right");
}

// traceability: untraced - OSC-02 admission stops at the last visual row and the widest column without duplicating a fragment (EX-386).
// mutant: A3 measures the widest row in bytes (`line.text.len()`) instead of display columns, so the right region reaches past the widest row's last column.
#[test]
fn osc_margins_stop_at_document_edges() {
    let request = OverscanRequest {
        top: 0,
        bottom: 128,
        left: 0,
        right: 128,
    };
    let (zero, _, _) = run(WIDTH, PARAGRAPHS + 3, false, NARROW, None);
    let (with, plan, geo) = run(WIDTH, PARAGRAPHS + 3, false, NARROW, Some(request));
    let end = (geo.scroll_row + TEXT_ROWS).min(geo.total_rows);
    assert!(
        end > geo.total_rows.saturating_sub(128),
        "near the end: {geo:?}"
    );
    assert_eq!(plan.bottom.rows, end..geo.total_rows);
    assert!(plan.bottom.rows.len() < 128);
    let (_, table_row) = fixture(NARROW);
    assert_eq!(geo.widest, width_of(&table_row));
    assert!(
        geo.content_width < geo.widest && geo.widest < geo.content_width + 128,
        "the widest row ends inside the 128-column margin: {geo:?}"
    );
    assert_eq!(plan.right.cols, geo.content_width..geo.widest);
    assert_eq!(plan.top.rows.len(), 0);
    assert_same(&with, &zero, "edges");
}

// traceability: untraced - OSC-03 after a resize to 1-3 columns the margins stay within 128 and the editable view equals zero-margin (EX-386).
// mutant: A1 removes the upper clamp (500 admitted at widths 1-3); A4 makes admit_overscan advance scroll_offset by the bottom margin and set user_scrolled.
#[test]
fn osc_margins_survive_narrow_terminals_with_wide_glyphs() {
    let request = OverscanRequest {
        top: 500,
        bottom: 500,
        left: 500,
        right: 500,
    };
    for width in [1_u16, 2, 3] {
        let (zero, _, _) = run(width, 2, true, WIDE, None);
        let (with, plan, _) = run(width, 2, true, WIDE, Some(request));
        assert_eq!(plan.margins.top, 128, "width {width}");
        for rows in [&plan.top.rows, &plan.bottom.rows] {
            assert!(rows.len() <= 128, "width {width}: {rows:?}");
        }
        for cols in [&plan.left.cols, &plan.right.cols] {
            assert!(cols.len() <= 128, "width {width}: {cols:?}");
        }
        assert_same(&with, &zero, &format!("width {width}"));
    }
}
