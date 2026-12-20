//! r1248-386 (ADR-007 VP2-01): optional fragments are processed after the visible frame is
//! complete, nearest first, top/bottom/left/right on a tie, and stopping anywhere changes nothing
//! the reader can see or edit.
use super::tests::create_test_app;
use super::*;
use editxr_core::viewport_cache::{OverscanFragment, OverscanRequest, OverscanSide, Region};
use std::collections::HashSet;
use std::fmt::Write as _;

const WIDTH: u16 = 20;
const HEIGHT: u16 = 8;
const TEXT_ROWS: usize = HEIGHT as usize - 1;
const MARGIN: usize = 2;
const PARAGRAPHS: usize = 30;
/// The wide table row's source line: after the paragraphs, a blank line and the header rows.
const TABLE_ROW: usize = PARAGRAPHS + 3;
/// Caret byte inside the row's 60-column ASCII cell, so the table pans and both sides stay open.
const CARET_BYTE: usize = 40;

/// Paragraphs of wide glyphs and combining marks above and below a table whose data row is
/// 60 ASCII columns plus 240 columns of ideographs.
fn fixture() -> String {
    let paragraph = |acc: &mut String, n: usize| {
        let _ = writeln!(
            acc,
            "para{n} wörd 漢字 e\u{301}x zero\u{200d}width tail words that keep going until the line wraps again"
        );
    };
    let mut text = String::new();
    for n in 0..PARAGRAPHS {
        paragraph(&mut text, n);
    }
    let _ = write!(
        text,
        "\n| id | a |\n|---|---|\n| {} | {} |\n\n",
        "x".repeat(60),
        "漢字".repeat(60)
    );
    for n in PARAGRAPHS..2 * PARAGRAPHS {
        paragraph(&mut text, n);
    }
    text
}

/// Everything the reader can see or do, captured without looking at the observer.
#[derive(Debug, PartialEq)]
struct Observed {
    rows: Vec<String>,
    cursor: Option<CellPosition>,
    caret: (usize, usize),
    bytes: Vec<u8>,
    revision: BufferRevision,
    edited_rows: Vec<String>,
    undone_rows: Vec<String>,
    undone_bytes: Vec<u8>,
    hits: Vec<(usize, usize)>,
}

/// Where the first frame put the viewport, read from the reflow layout and not the plan.
#[derive(Debug)]
struct Geometry {
    scroll_row: usize,
    scroll_col: usize,
    content_width: usize,
    total_rows: usize,
    widest: usize,
}

struct Run {
    observed: Observed,
    processed: Vec<OverscanFragment>,
    visible_at_start: Option<u64>,
    first_frame_fingerprint: u64,
    geometry: Geometry,
}

/// Display columns counted here and not by the code under test.
fn width_of(text: &str) -> usize {
    text.chars()
        .map(|c| match u32::from(c) {
            0x0300..=0x036f | 0x200d => 0,
            0x4e00..=0x9fff => 2,
            _ => 1,
        })
        .sum()
}

/// The text rows of a frame, cell by cell; the status row is left out because it names the
/// scratch file, which differs between two runs for reasons that have nothing to do with margins.
fn text_rows(frame: &Frame, width: u16) -> Vec<String> {
    (0..TEXT_ROWS)
        .map(|row| {
            let mut line = String::new();
            for col in 0..width {
                let at = CellPosition {
                    row: u16::try_from(row).expect("small"),
                    col,
                };
                let _ = write!(line, "{:?}", frame.cell(at));
            }
            line
        })
        .collect()
}

fn run(request: Option<OverscanRequest>, allowance: Option<usize>) -> Run {
    let (mut app, _dir) = create_test_app(&fixture());
    app.set_soft_wrap(true);
    if let Some(request) = request {
        app.set_overscan_request(request);
    }
    app.set_overscan_allowance(allowance);
    let place = |app: &mut EditorApp| {
        app.cursor_row = TABLE_ROW;
        app.cursor_col = CARET_BYTE;
    };
    place(&mut app);
    let first = app.render_frame(WIDTH, HEIGHT);
    let processed = app.overscan_processed.clone();
    let visible_at_start = app.overscan_visible_at_start;
    let first_frame_fingerprint = visible_fingerprint(&first, TEXT_ROWS);
    let layout = app.reflow_layout(WIDTH, HEIGHT).clone();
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
    let rows = text_rows(&first, WIDTH);
    let cursor = first.cursor();
    let caret = (app.cursor_row, app.cursor_col);
    let bytes = app.document_bytes();
    let revision = app.editor_state.document.revision();

    app.handle_key("Z");
    let edited_rows = text_rows(&app.render_frame(WIDTH, HEIGHT), WIDTH);
    app.handle_key("ctrl+z");
    let undone_rows = text_rows(&app.render_frame(WIDTH, HEIGHT), WIDTH);
    let undone_bytes = app.document_bytes();

    place(&mut app);
    let _ = app.render_frame(WIDTH, HEIGHT);
    let mut hits = Vec::new();
    for row in 0..TEXT_ROWS {
        for col in 0..usize::from(WIDTH) {
            app.handle_mouse(&MouseInput::CursorPosition { row, col });
            hits.push((app.cursor_row, app.cursor_col));
        }
    }
    Run {
        observed: Observed {
            rows,
            cursor,
            caret,
            bytes,
            revision,
            edited_rows,
            undone_rows,
            undone_bytes,
            hits,
        },
        processed,
        visible_at_start,
        first_frame_fingerprint,
        geometry,
    }
}

fn request() -> OverscanRequest {
    let margin = i64::try_from(MARGIN).expect("small");
    OverscanRequest {
        top: margin,
        bottom: margin,
        left: margin,
        right: margin,
    }
}

/// Field by field, so a failure names what changed instead of dumping two grids.
fn assert_same(with: &Observed, zero: &Observed, label: &str) {
    assert_eq!(with.caret, zero.caret, "{label}: caret");
    assert_eq!(with.cursor, zero.cursor, "{label}: caret cell");
    assert_eq!(with.bytes, zero.bytes, "{label}: source bytes");
    assert_eq!(with.revision, zero.revision, "{label}: revision");
    assert_eq!(
        with.undone_bytes, zero.undone_bytes,
        "{label}: bytes after undo"
    );
    assert_eq!(with.hits, zero.hits, "{label}: hit tests");
    assert_eq!(with.rows, zero.rows, "{label}: visible rows");
    assert_eq!(
        with.edited_rows, zero.edited_rows,
        "{label}: rows after an edit"
    );
    assert_eq!(
        with.undone_rows, zero.undone_rows,
        "{label}: rows after undo"
    );
}

/// The expected order, built here from the geometry: distance 1.. then top, bottom, left, right,
/// each side present only while it has rows or columns left.
fn oracle(geo: &Geometry) -> Vec<(OverscanSide, usize, Region)> {
    let end = geo.scroll_row + TEXT_ROWS;
    let last = geo.scroll_col + geo.content_width;
    let have = [
        (OverscanSide::Top, MARGIN.min(geo.scroll_row)),
        (OverscanSide::Bottom, MARGIN.min(geo.total_rows - end)),
        (OverscanSide::Left, MARGIN.min(geo.scroll_col)),
        (OverscanSide::Right, MARGIN.min(geo.widest - last)),
    ];
    let wide = geo.scroll_col - MARGIN..(last + MARGIN).min(geo.widest);
    let mut out = Vec::new();
    for distance in 1..=MARGIN {
        for (side, count) in have {
            if distance > count {
                continue;
            }
            let region = match side {
                OverscanSide::Top => Region {
                    rows: geo.scroll_row - distance..geo.scroll_row - distance + 1,
                    cols: wide.clone(),
                },
                OverscanSide::Bottom => Region {
                    rows: end + distance - 1..end + distance,
                    cols: wide.clone(),
                },
                OverscanSide::Left => Region {
                    rows: geo.scroll_row..end,
                    cols: geo.scroll_col - distance..geo.scroll_col - distance + 1,
                },
                OverscanSide::Right => Region {
                    rows: geo.scroll_row..end,
                    cols: last + distance - 1..last + distance,
                },
            };
            out.push((side, distance, region));
        }
    }
    out
}

fn as_triples(fragments: &[OverscanFragment]) -> Vec<(OverscanSide, usize, Region)> {
    fragments
        .iter()
        .map(|f| (f.side, f.distance, f.region.clone()))
        .collect()
}

fn assert_all_four_sides_open(geo: &Geometry) {
    let end = geo.scroll_row + TEXT_ROWS;
    let last = geo.scroll_col + geo.content_width;
    assert!(geo.scroll_row >= MARGIN, "rows above: {geo:?}");
    assert!(geo.total_rows >= end + MARGIN, "rows below: {geo:?}");
    assert!(geo.scroll_col >= MARGIN, "columns left: {geo:?}");
    assert!(geo.widest >= last + MARGIN, "columns right: {geo:?}");
}

// traceability: untraced - OSO-02/OSO-03 with fragments on all four sides at distances one and two and room for four, the nearest four run in top, bottom, left, right order and the editable view equals zero-margin (EX-386).
// mutant: E4 let one more fragment run than the allowance; E5 reverse the processing order; core C9 swap Left and Right in the tie order.
#[test]
fn oso_gherkin_limited_allowance_takes_the_four_nearest_fragments() {
    let zero = run(None, None);
    let four = run(Some(request()), Some(4));
    assert_all_four_sides_open(&four.geometry);
    assert!(zero.processed.is_empty(), "no margins, no optional work");

    let sides: Vec<_> = four
        .processed
        .iter()
        .map(|f| (f.side, f.distance))
        .collect();
    assert_eq!(
        sides,
        vec![
            (OverscanSide::Top, 1),
            (OverscanSide::Bottom, 1),
            (OverscanSide::Left, 1),
            (OverscanSide::Right, 1),
        ]
    );
    assert_eq!(
        as_triples(&four.processed),
        oracle(&four.geometry)[..4].to_vec()
    );
    assert_same(&four.observed, &zero.observed, "allowance 4");
}

// traceability: untraced - OSO-03 stopping at every fragment boundary keeps the visible frame, caret, mapping, bytes, revision and undo, and processes exactly the prefix the allowance allows (EX-386).
// mutant: E2 ignore the allowance; E4 let one more fragment run than the allowance (fails at allowance 0).
#[test]
fn oso_stopping_at_any_fragment_boundary_changes_nothing_visible() {
    let zero = run(None, None);
    let all = run(Some(request()), None);
    let expected = oracle(&all.geometry);
    assert_eq!(expected.len(), 4 * MARGIN, "{:?}", all.geometry);
    assert_eq!(as_triples(&all.processed), expected);
    for allowance in 0..=expected.len() + 1 {
        let limited = run(Some(request()), Some(allowance));
        let take = allowance.min(expected.len());
        assert_eq!(
            as_triples(&limited.processed),
            expected[..take].to_vec(),
            "allowance {allowance}"
        );
        assert_same(
            &limited.observed,
            &zero.observed,
            &format!("allowance {allowance}"),
        );
    }
}

// traceability: untraced - OSO-01 optional work starts only after the visible frame is complete (EX-386).
// mutant: E1 call admit_overscan before the visible rows are painted.
#[test]
fn oso_optional_work_starts_after_the_visible_frame_is_complete() {
    let with = run(Some(request()), None);
    let started_with = with
        .visible_at_start
        .expect("optional work ran, so its start was observed");
    assert_eq!(
        started_with, with.first_frame_fingerprint,
        "the visible rows were not final when optional work started"
    );
    let blank = Frame::blank(WIDTH, HEIGHT, AmbiguousWidth::Narrow);
    assert_ne!(
        with.first_frame_fingerprint,
        visible_fingerprint(&blank, TEXT_ROWS),
        "the fixture's visible rows are not blank"
    );
    assert_eq!(
        run(None, None).visible_at_start,
        None,
        "no optional work, no start"
    );
}

// traceability: untraced - OSO-02 each optional cell is visited once, corners included, and a finished side does not stop the others (EX-386).
// mutant: core C12 leave the corners out of the top and bottom fragments; C13 visit the corners again from the left and right fragments.
#[test]
fn oso_every_optional_cell_is_processed_exactly_once() {
    let all = run(Some(request()), None);
    let mut seen = HashSet::new();
    for fragment in &all.processed {
        for row in fragment.region.rows.clone() {
            for col in fragment.region.cols.clone() {
                assert!(seen.insert((row, col)), "({row}, {col}) visited twice");
            }
        }
    }
    let geo = &all.geometry;
    let end = geo.scroll_row + TEXT_ROWS;
    let last = geo.scroll_col + geo.content_width;
    let wide = geo.scroll_col - MARGIN..(last + MARGIN).min(geo.widest);
    let optional_rows = geo.scroll_row - MARGIN..(end + MARGIN).min(geo.total_rows);
    let corner = (geo.scroll_row - 1, geo.scroll_col - 1);
    assert!(seen.contains(&corner), "the top-left corner is visited");
    let in_window = |row: usize, col: usize| {
        optional_rows.contains(&row)
            && wide.contains(&col)
            && !(geo.scroll_row..end).contains(&row) | !(geo.scroll_col..last).contains(&col)
    };
    let expected: HashSet<(usize, usize)> = optional_rows
        .clone()
        .flat_map(|row| wide.clone().map(move |col| (row, col)))
        .filter(|&(row, col)| in_window(row, col))
        .collect();
    assert_eq!(seen, expected);
}
