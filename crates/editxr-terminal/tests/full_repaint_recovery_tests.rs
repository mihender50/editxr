//! Public painter recovery after a failed full repaint (EX-253).

use std::fmt;
use std::io::{self, Write};

use editxr_core::{AmbiguousWidth, Cell, CellPosition, Frame};
use editxr_terminal::FramePainter;

const BEGIN: &[u8] = b"\x1b[?2026h";
const END: &[u8] = b"\x1b[?2026l";

#[derive(Debug)]
struct InjectedFailure;

impl fmt::Display for InjectedFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("original full-paint failure")
    }
}

impl std::error::Error for InjectedFailure {}

struct FailsOnce {
    bytes: Vec<u8>,
    write_limit: Option<usize>,
    fail_flush: bool,
}

impl FailsOnce {
    fn write_failure() -> Self {
        Self {
            bytes: Vec::new(),
            write_limit: Some(40),
            fail_flush: false,
        }
    }

    fn flush_failure() -> Self {
        Self {
            bytes: Vec::new(),
            write_limit: None,
            fail_flush: true,
        }
    }

    fn error() -> io::Error {
        io::Error::new(io::ErrorKind::BrokenPipe, InjectedFailure)
    }
}

impl Write for FailsOnce {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(limit) = self.write_limit {
            if self.bytes.len() >= limit {
                self.write_limit = None;
                return Err(Self::error());
            }
            let written = buf.len().min(limit - self.bytes.len());
            self.bytes.extend_from_slice(&buf[..written]);
            return Ok(written);
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if std::mem::take(&mut self.fail_flush) {
            return Err(Self::error());
        }
        Ok(())
    }
}

fn frame(columns: u16, glyph: &str, glyph_width: u8) -> Frame {
    let mut frame = Frame::blank(columns, 1, AmbiguousWidth::Narrow);
    for col in 0..columns {
        frame
            .set_cell(CellPosition { row: 0, col }, Cell::source(".", 1))
            .unwrap();
    }
    frame
        .set_cell(
            CellPosition { row: 0, col: 0 },
            Cell::source(glyph, glyph_width),
        )
        .unwrap();
    if glyph_width == 2 {
        frame
            .set_cell(CellPosition { row: 0, col: 1 }, Cell::source("", 0))
            .unwrap();
    }
    frame
}

fn paint(painter: &mut FramePainter, frame: &Frame, columns: u16) -> Vec<u8> {
    let mut bytes = Vec::new();
    painter.paint(&mut bytes, frame, columns, 1).unwrap();
    bytes
}

fn assert_original_error(error: &io::Error) {
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    assert!(error
        .get_ref()
        .unwrap()
        .downcast_ref::<InjectedFailure>()
        .is_some());
    assert_eq!(error.to_string(), "original full-paint failure");
}

fn assert_one_sync_pair(bytes: &[u8]) {
    assert!(bytes.starts_with(BEGIN));
    assert!(bytes.ends_with(END));
    assert_eq!(
        bytes.windows(BEGIN.len()).filter(|w| *w == BEGIN).count(),
        1
    );
    assert_eq!(bytes.windows(END.len()).filter(|w| *w == END).count(), 1);
}

fn assert_fresh_retry(painter: &mut FramePainter, source: &Frame, columns: u16) {
    let expected = paint(&mut FramePainter::new(), source, columns);
    let actual = paint(painter, source, columns);
    assert_eq!(
        actual, expected,
        "unknown terminal state needs a full repaint"
    );
    assert_one_sync_pair(&actual);
    assert_eq!(
        paint(painter, source, columns),
        [BEGIN, END].concat(),
        "the successful retry must restore idle differential painting"
    );
}

fn failed_resize(flush_failure: bool) {
    for (columns, glyph, glyph_width) in [(1, "e\u{301}", 1), (2, "界", 2), (3, "👩‍🔬", 2)]
    {
        for (next_columns, next_rows) in [(columns + 1, 1), (columns, 2)] {
            let mut writer = if flush_failure {
                FailsOnce::flush_failure()
            } else {
                FailsOnce::write_failure()
            };
            let source = frame(columns, glyph, glyph_width);
            let before: Vec<_> = source
                .positions()
                .map(|p| source.cell(p).cloned())
                .collect();
            let resized = frame(next_columns, "B", 1);
            let mut painter = FramePainter::new();
            paint(&mut painter, &source, columns);
            let error = painter
                .paint(&mut writer, &resized, next_columns, next_rows)
                .expect_err("the injected full repaint failure must propagate");
            assert_original_error(&error);
            assert!(writer.bytes.starts_with(BEGIN));
            assert!(
                writer.bytes.contains(&b'B'),
                "the failed resize wrote a replacement cell"
            );
            assert!(
                writer.bytes.ends_with(END),
                "best-effort sync cleanup stays intact"
            );
            assert_fresh_retry(&mut painter, &source, columns);
            assert_eq!(
                source
                    .positions()
                    .map(|p| source.cell(p).cloned())
                    .collect::<Vec<_>>(),
                before,
                "painting must not mutate source cells"
            );
        }
    }
}

// traceability: untraced - B13-02-01/02 public renderer I/O recovery, EX-253.
// mutant: omit full-error invalidation; returning to the old viewport reuses stale cells.
#[test]
fn partial_resize_write_failure_forces_fresh_old_viewport_repaint() {
    failed_resize(false);
}

// traceability: untraced - B13-02-01/02 full-render flush failure recovery, EX-253.
// mutant: omit full-error invalidation; a flush failure must also discard old viewport state.
#[test]
fn resize_flush_failure_forces_fresh_old_viewport_repaint() {
    failed_resize(true);
}

// traceability: untraced - B13-02-01 first-paint error identity and cleanup, EX-253.
// mutant: swallow the original full-paint error; expect_err must fail.
#[test]
fn first_full_paint_preserves_write_and_flush_error_identity_and_recovers() {
    for mut writer in [FailsOnce::write_failure(), FailsOnce::flush_failure()] {
        let source = frame(3, "A", 1);
        let mut painter = FramePainter::new();
        let error = painter.paint(&mut writer, &source, 3, 1).unwrap_err();
        assert_original_error(&error);
        assert!(writer.bytes.ends_with(END));
        assert_fresh_retry(&mut painter, &source, 3);
    }
}

// traceability: untraced - B13-02-03 successful cache/cursor/sync controls, EX-253.
// mutant: invalidate after every success; idle painting must not become a full repaint.
#[test]
fn successful_paints_keep_idle_diff_cursor_and_sync_behavior() {
    let mut source = frame(3, "A", 1);
    source.set_cursor(Some(CellPosition { row: 0, col: 0 }));
    let mut painter = FramePainter::new();
    let mut first = Vec::new();
    assert!(painter.paint(&mut first, &source, 3, 1).unwrap());
    assert_one_sync_pair(&first);
    assert!(first.windows(6).any(|w| w == b"\x1b[?25h"));
    assert_eq!(paint(&mut painter, &source, 3), [BEGIN, END].concat());

    source
        .set_cell(CellPosition { row: 0, col: 2 }, Cell::source("Z", 1))
        .unwrap();
    source.set_cursor(Some(CellPosition { row: 0, col: 2 }));
    let diff = paint(&mut painter, &source, 3);
    assert_one_sync_pair(&diff);
    assert!(diff.windows(6).any(|w| w == b"\x1b[?25l"));
    assert!(diff.windows(6).any(|w| w == b"\x1b[?25h"));
    assert!(diff.len() < paint(&mut FramePainter::new(), &source, 3).len());
    assert_eq!(paint(&mut painter, &source, 3), [BEGIN, END].concat());
}
