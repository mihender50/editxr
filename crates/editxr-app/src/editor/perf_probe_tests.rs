//! perf-probe1 (#1329): a timing harness for the cost of one keystroke by
//! document size. It MEASURES and changes nothing: no product code is touched,
//! no threshold is enforced, and every test is `#[ignore]` so the default
//! `cargo test`, the preflight and the battery never run it.
//!
//! Run (release, the numbers are only meaningful there):
//! `cargo test --release -p editxr --lib perf_probe -- --ignored --nocapture`
//!
//! The harness drives the real editor object (`create_test_app`) through the
//! real key path (`EditorApp::handle_key`) and the real frame path
//! (`EditorApp::render_frame`). Every timed sample covers the key handling AND
//! the render that follows it, the way the user pays for it. After each timed
//! edit the document text is compared with the exact text that edit should
//! have produced, so a fast wrong result is never recorded.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use super::tests::create_test_app;
use super::{EditorApp, ProjectionBudgetEpisode};

/// Viewport of every rendered frame in the probe.
const VIEWPORT: (u16, u16) = (120, 40);

/// A sample that takes longer than this is a hang, not a measurement.
const SANITY_BOUND: Duration = Duration::from_secs(60);

/// p95 thresholds the baseline document reports crossings for (microseconds).
const BUDGET_5_MS: u64 = 5_000;
const BUDGET_16_MS: u64 = 16_000;

/// The key the probe types. One printable ASCII character.
const TYPED: &str = "x";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Prose,
    Table,
    LongLine,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Kind::Prose => "prose",
            Kind::Table => "table",
            Kind::LongLine => "long-line",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Op {
    TypeMiddle,
    TypeEnd,
    EnterMiddle,
    Backspace,
    Undo,
    CaretDown,
    RenderAfterEdit,
}

const OPS: [Op; 7] = [
    Op::TypeMiddle,
    Op::TypeEnd,
    Op::EnterMiddle,
    Op::Backspace,
    Op::Undo,
    Op::CaretDown,
    Op::RenderAfterEdit,
];

impl Op {
    fn label(self) -> &'static str {
        match self {
            Op::TypeMiddle => "a type mid",
            Op::TypeEnd => "b type end",
            Op::EnterMiddle => "c enter mid",
            Op::Backspace => "d backspace",
            Op::Undo => "e undo",
            Op::CaretDown => "f caret down",
            Op::RenderAfterEdit => "g render after edit",
        }
    }
}

/// One paragraph/list/heading/code-fence block of the prose fixture.
fn prose_block(i: usize) -> String {
    format!(
        "## Section {i}\n\
         \n\
         Paragraph {i} opens with a plain sentence that has some **bold** text, some _emphasis_ and a [link](https://example.com/{i}) in it.\n\
         Paragraph {i} continues on a second line with `inline code` and enough words to wrap in a narrow window.\n\
         \n\
         - list item {i}.1 with some text\n\
         - list item {i}.2 with some text\n\
         \x20\x20- nested item {i}.2.1\n\
         \n\
         ```rust\n\
         fn block_{i}() -> usize {{ {i} }}\n\
         ```\n\
         \n"
    )
}

/// One table-heavy block: a heading, a paragraph and a six-row table.
fn table_block(i: usize) -> String {
    let mut block = format!(
        "## Table {i}\n\
         \n\
         Paragraph {i} introduces the table below and says what its columns hold.\n\
         \n\
         | id | name | value | note |\n\
         |----|------|-------|------|\n"
    );
    for row in 1..=6 {
        let _ = writeln!(
            block,
            "| {i}.{row} | alpha | {} | row {row} of table {i} |",
            i * row
        );
    }
    block.push('\n');
    block
}

/// The document text, deterministic and in memory. Ends with one final
/// paragraph line and no trailing newline, so "type at the end" appends to a
/// plain paragraph.
fn build_document(kind: Kind, target_bytes: usize) -> String {
    let mut text = String::with_capacity(target_bytes + 4096);
    match kind {
        Kind::LongLine => {
            while text.len() < target_bytes {
                text.push_str("word ");
            }
            text.truncate(target_bytes);
        }
        Kind::Prose | Kind::Table => {
            let mut i = 0;
            while text.len() < target_bytes {
                text.push_str(&if kind == Kind::Prose {
                    prose_block(i)
                } else {
                    table_block(i)
                });
                i += 1;
            }
            text.push_str("Paragraph tail closes the document");
        }
    }
    text
}

/// Where the probe puts the caret, all in the ORIGINAL document.
#[derive(Debug)]
struct Layout {
    /// Line the middle operations use, and the byte offset of its start.
    mid_row: usize,
    mid_col: usize,
    mid_offset: usize,
    /// Last line, and the column at its end.
    end_row: usize,
    end_col: usize,
    lines: usize,
}

fn layout(kind: Kind, text: &str) -> Layout {
    let starts: Vec<usize> = std::iter::once(0)
        .chain(text.match_indices('\n').map(|(at, _)| at + 1))
        .collect();
    let lines = starts.len();
    let end_row = lines - 1;
    let end_col = text.len() - starts[end_row];
    if kind == Kind::LongLine {
        let mid_col = text.len() / 2;
        return Layout {
            mid_row: 0,
            mid_col,
            mid_offset: mid_col,
            end_row,
            end_col,
            lines,
        };
    }
    // The first paragraph line at or after the document's middle line, so the
    // middle operations always edit a plain paragraph (no list continuation,
    // no table cell, no fence).
    let mut mid_row = lines / 2;
    while !text[starts[mid_row]..].starts_with("Paragraph ") {
        mid_row += 1;
        assert!(mid_row < lines, "no paragraph line after the middle");
    }
    Layout {
        mid_row,
        mid_col: 0,
        mid_offset: starts[mid_row],
        end_row,
        end_col,
        lines,
    }
}

fn document_bytes(app: &EditorApp) -> Vec<u8> {
    app.editor_state().document.rope().to_bytes()
}

/// The text assertion of the probe (R4): the document must be exactly what the
/// timed edit should have produced.
fn assert_document_is(app: &EditorApp, expected: &str, what: &str) {
    let actual = document_bytes(app);
    assert!(
        actual == expected.as_bytes(),
        "{what}: the document is not what the edit should produce \
         (len {} vs expected {})",
        actual.len(),
        expected.len()
    );
}

fn place(app: &mut EditorApp, row: usize, col: usize) {
    app.cursor_row = row;
    app.cursor_col = col;
    app.selection_anchor_row = None;
    app.selection_anchor_col = None;
}

/// One timed step: the key (if any) and the render that follows it.
fn timed(app: &mut EditorApp, key: Option<&str>) -> Duration {
    let started = Instant::now();
    if let Some(key) = key {
        app.handle_key(key);
    }
    let frame = app.render_frame(VIEWPORT.0, VIEWPORT.1);
    // Keep the frame alive past the clock so the render cannot be elided.
    std::hint::black_box(&frame);
    let elapsed = started.elapsed();
    assert!(elapsed < SANITY_BOUND, "one sample took {elapsed:?}");
    elapsed
}

/// Samples per size: many at the small sizes, at least 30 at 5 MB.
fn samples_for(bytes: usize) -> usize {
    match bytes {
        0..=100_000 => 200,
        100_001..=1_000_000 => 100,
        _ => 30,
    }
}

fn warmup_for(samples: usize) -> usize {
    if samples >= 100 {
        10
    } else {
        3
    }
}

#[derive(Debug, Clone)]
struct Cell {
    fixture: Kind,
    bytes: usize,
    op: Op,
    samples: usize,
    p50: u64,
    p95: u64,
    p99: u64,
    max: u64,
    /// The projection cache refused the document's reservation at least once
    /// during the cell, so the editor drew a plain fallback projection.
    refused: bool,
}

/// Nearest-rank percentile over sorted nanosecond samples, in microseconds.
fn percentile_us(sorted_ns: &[u64], percent: usize) -> u64 {
    let rank = (percent * sorted_ns.len()).div_ceil(100).max(1);
    sorted_ns[rank - 1] / 1_000
}

fn summarize(fixture: Kind, bytes: usize, op: Op, mut ns: Vec<u64>, refused: bool) -> Cell {
    ns.sort_unstable();
    Cell {
        fixture,
        bytes,
        op,
        samples: ns.len(),
        p50: percentile_us(&ns, 50),
        p95: percentile_us(&ns, 95),
        p99: percentile_us(&ns, 99),
        max: ns[ns.len() - 1] / 1_000,
        refused,
    }
}

/// Run one (fixture, size, operation) cell on a fresh editor.
fn measure(kind: Kind, bytes: usize, op: Op, samples: usize) -> Cell {
    let original = build_document(kind, bytes);
    let at = layout(kind, &original);
    let (mut app, _dir) = create_test_app(&original);
    assert_document_is(&app, &original, "precondition");
    let _ = app.render_frame(VIEWPORT.0, VIEWPORT.1);

    let mut expected = original.clone();
    let mut end_col = at.end_col;
    let mut record = Vec::with_capacity(samples);
    let mut refused = false;

    for round in 0..(warmup_for(samples) + samples) {
        let elapsed = match op {
            Op::TypeMiddle | Op::RenderAfterEdit => {
                place(&mut app, at.mid_row, at.mid_col);
                let elapsed = if op == Op::TypeMiddle {
                    timed(&mut app, Some(TYPED))
                } else {
                    app.handle_key(TYPED);
                    timed(&mut app, None)
                };
                expected.insert_str(at.mid_offset, TYPED);
                assert_document_is(&app, &expected, op.label());
                elapsed
            }
            Op::TypeEnd => {
                place(&mut app, at.end_row, end_col);
                let elapsed = timed(&mut app, Some(TYPED));
                expected.push_str(TYPED);
                end_col += TYPED.len();
                assert_document_is(&app, &expected, op.label());
                elapsed
            }
            Op::EnterMiddle => {
                place(&mut app, at.mid_row, at.mid_col);
                let elapsed = timed(&mut app, Some("enter"));
                expected.insert(at.mid_offset, '\n');
                assert_document_is(&app, &expected, op.label());
                elapsed
            }
            Op::Backspace | Op::Undo => {
                // Untimed: type one character so the timed key undoes exactly
                // that character and the document returns to the original.
                place(&mut app, at.mid_row, at.mid_col);
                app.handle_key(TYPED);
                let key = if op == Op::Backspace {
                    "backspace"
                } else {
                    "ctrl+z"
                };
                let elapsed = timed(&mut app, Some(key));
                assert_document_is(&app, &original, op.label());
                elapsed
            }
            Op::CaretDown => {
                assert!(at.mid_row + 1 < at.lines, "caret-down needs a next line");
                place(&mut app, at.mid_row, at.mid_col);
                let elapsed = timed(&mut app, Some("down"));
                assert_eq!(app.cursor_row, at.mid_row + 1, "caret moved one line down");
                assert_document_is(&app, &original, op.label());
                elapsed
            }
        };
        refused |= matches!(
            app.projection_episode,
            ProjectionBudgetEpisode::RefusalNotified | ProjectionBudgetEpisode::RefusalSuppressed
        );
        if round >= warmup_for(samples) {
            record.push(u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX));
        }
    }
    summarize(kind, bytes, op, record, refused)
}

fn size_label(bytes: usize) -> String {
    if bytes >= 1_000_000 {
        format!("{} MB", bytes / 1_000_000)
    } else {
        format!("{} KB", bytes / 1_000)
    }
}

fn matrix() -> Vec<(Kind, Vec<usize>)> {
    let sizes = vec![10_000, 100_000, 1_000_000, 5_000_000];
    vec![
        (Kind::Prose, sizes.clone()),
        (Kind::Table, sizes),
        (Kind::LongLine, vec![100_000]),
    ]
}

fn applicable(kind: Kind, op: Op) -> bool {
    // A single-line document has no next line to move to.
    !(kind == Kind::LongLine && op == Op::CaretDown)
}

fn print_table(cells: &[Cell]) {
    println!();
    println!(
        "| fixture | size | operation | samples | p50 us | p95 us | p99 us | max us | projection |"
    );
    println!("|---|---|---|---|---|---|---|---|---|");
    for c in cells {
        println!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            c.fixture.label(),
            size_label(c.bytes),
            c.op.label(),
            c.samples,
            c.p50,
            c.p95,
            c.p99,
            c.max,
            if c.refused {
                "refused (plain fallback)"
            } else {
                "cached"
            }
        );
    }
}

/// First size (per fixture and operation) whose p95 exceeds `budget_us`.
fn print_crossings(cells: &[Cell]) {
    println!();
    println!("| fixture | operation | first size with p95 > 5 ms | first size with p95 > 16 ms |");
    println!("|---|---|---|---|");
    for (kind, sizes) in matrix() {
        let largest = size_label(*sizes.last().expect("a size"));
        for op in OPS.into_iter().filter(|op| applicable(kind, *op)) {
            let first = |budget: u64| {
                cells
                    .iter()
                    .filter(|c| c.fixture == kind && c.op == op && c.p95 > budget)
                    .map(|c| c.bytes)
                    .min()
                    .map_or_else(|| format!("none up to {largest}"), size_label)
            };
            println!(
                "| {} | {} | {} | {} |",
                kind.label(),
                op.label(),
                first(BUDGET_5_MS),
                first(BUDGET_16_MS)
            );
        }
    }
}

// traceability: untraced - perf-probe1 (#1329) measurement harness; no feature requirement is claimed.
// mutant: the typed key becomes a key the editor ignores (TYPED = "f24"), so the document text assertion of operation a fails.
#[test]
#[ignore = "perf probe: cargo test --release -p editxr --lib perf_probe -- --ignored --nocapture"]
fn perf_probe_matrix() {
    let mut cells = Vec::new();
    for (kind, sizes) in matrix() {
        for bytes in sizes {
            let samples = samples_for(bytes);
            for op in OPS.into_iter().filter(|op| applicable(kind, *op)) {
                let started = Instant::now();
                let cell = measure(kind, bytes, op, samples);
                println!(
                    "probe {} {} {}: p95 {} us ({} samples, cell took {:?})",
                    kind.label(),
                    size_label(bytes),
                    op.label(),
                    cell.p95,
                    cell.samples,
                    started.elapsed()
                );
                cells.push(cell);
            }
        }
    }
    print_table(&cells);
    print_crossings(&cells);
}

/// Small and quick enough to run in a debug build while the harness is written.
// traceability: untraced - perf-probe1 (#1329) measurement harness; no feature requirement is claimed.
// mutant: the typed key becomes a key the editor ignores (TYPED = "f24"), so measure() fails its document text assertion.
#[test]
#[ignore = "perf probe: cargo test --release -p editxr --lib perf_probe -- --ignored --nocapture"]
fn perf_probe_smoke() {
    let mut cells = Vec::new();
    for kind in [Kind::Prose, Kind::Table, Kind::LongLine] {
        for op in OPS.into_iter().filter(|op| applicable(kind, *op)) {
            cells.push(measure(kind, 10_000, op, 5));
        }
    }
    assert_eq!(cells.len(), 7 + 7 + 6);
    assert!(cells.iter().all(|c| c.samples == 5 && c.max >= c.p50));
}

/// The percentile helper on a known list (nearest rank).
// traceability: untraced - perf-probe1 (#1329) measurement harness; no feature requirement is claimed.
// mutant: percentile_us indexes sorted_ns[rank] instead of sorted_ns[rank - 1], so p50 of 1..=100 is 51 and the single-sample call is out of range.
#[test]
#[ignore = "perf probe: cargo test --release -p editxr --lib perf_probe -- --ignored --nocapture"]
fn perf_probe_percentiles_use_nearest_rank() {
    let ns: Vec<u64> = (1..=100).map(|n| n * 1_000).collect();
    assert_eq!(percentile_us(&ns, 50), 50);
    assert_eq!(percentile_us(&ns, 95), 95);
    assert_eq!(percentile_us(&ns, 99), 99);
    assert_eq!(percentile_us(&[7_000], 99), 7);
}

/// R3: fixtures are generated in memory and reach the requested size.
// traceability: untraced - perf-probe1 (#1329) measurement harness; no feature requirement is claimed.
// mutant: build_document(Kind::LongLine, ..) splits the long-line fixture into 1000-byte lines, so the one-line assertion fails.
#[test]
#[ignore = "perf probe: cargo test --release -p editxr --lib perf_probe -- --ignored --nocapture"]
fn perf_probe_fixtures_are_deterministic_and_sized() {
    for kind in [Kind::Prose, Kind::Table, Kind::LongLine] {
        let a = build_document(kind, 10_000);
        assert_eq!(a, build_document(kind, 10_000), "{kind:?} is deterministic");
        assert!(a.len() >= 10_000, "{kind:?} reaches its size");
        assert!(
            a.is_ascii(),
            "{kind:?} is ASCII so byte columns are characters"
        );
    }
    let long = build_document(Kind::LongLine, 100_000);
    assert_eq!(long.len(), 100_000);
    assert!(!long.contains('\n'), "the long-line fixture is one line");
    let at = layout(Kind::Prose, &build_document(Kind::Prose, 10_000));
    assert!(at.mid_row > 0 && at.mid_row < at.end_row);
}
