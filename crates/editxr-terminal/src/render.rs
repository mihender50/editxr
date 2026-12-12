//! Crossterm rendering for the disposable core frame value.

use std::borrow::Cow;
use std::io::{self, stdout, Stdout, Write};

use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::queue;
use crossterm::style::{
    Attribute, Attributes, Color, Print, ResetColor, SetAttribute, SetAttributes,
    SetBackgroundColor, SetForegroundColor,
};
use crossterm::terminal::{self, BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate};
use editxr_core::terminal_harness::grapheme_width;
use editxr_core::{AmbiguousWidth, Color as CoreColor, Frame as CoreFrame};

use crate::text_sizing::ScaledLine;
use crate::zero_width_table::ZERO_WIDTH;

/// Render an already-projected core frame as Crossterm commands.
///
/// The frame is one synchronized update (`CSI ? 2026 h` ... `CSI ? 2026 l`),
/// so a terminal that supports it presents the frame whole, and the screen is
/// never cleared: every visible cell is overwritten in place. The generic
/// writer keeps this boundary headless-testable without opening a terminal.
///
/// The cursor is assumed hidden on entry, which is how [`crate::TerminalSession`]
/// leaves it; it is shown only if the frame places it.
///
/// # Errors
///
/// Returns the first error writing or flushing terminal commands.
pub fn render_frame<W: Write>(writer: &mut W, source: &CoreFrame) -> io::Result<()> {
    let frame = apply_line_numbers(source);
    render_frame_clipped(writer, &frame, frame.width(), frame.height(), false)?;
    Ok(())
}

/// Paint `source` into a `columns` x `rows` target and report whether the
/// terminal cursor is visible afterwards.
///
/// `cursor_shown` is what the previous frame left. The session hides the
/// cursor once on entry and shows it on restore, so a frame whose cursor
/// starts hidden emits no `Hide` at all (editxr #147: every frame used to hide
/// the cursor and, when the frame placed one, show it again). A cursor that is
/// shown is hidden for the paint and shown again at the end, both inside the
/// synchronized update, so a terminal that ignores `CSI ? 2026` does not show
/// it running through every cell (editxr #151 review F4).
///
/// Nothing is cleared before painting. Stale content can only survive where
/// this frame writes nothing, so exactly those areas are erased: the rest of
/// each row when the frame is narrower than the target, and the rows below
/// when it is shorter. The row erase is deliberately skipped when the frame
/// fills the row: after a glyph in the last column the cursor still sits on
/// that column, and `CSI K` there would erase the glyph just drawn. Every
/// cell inside the frame is written, because a glyph that would not advance
/// the cursor is painted as a blank; see [`printable`].
pub(crate) fn render_frame_clipped<W: Write>(
    writer: &mut W,
    source: &CoreFrame,
    columns: u16,
    rows: u16,
    cursor_shown: bool,
) -> io::Result<bool> {
    render_frame_clipped_scaled(writer, source, (columns, rows), cursor_shown, &[], &[])
}

fn render_frame_clipped_scaled<W: Write>(
    writer: &mut W,
    source: &CoreFrame,
    (columns, rows): (u16, u16),
    cursor_shown: bool,
    previous_scaled: &[ScaledLine],
    active_scaled: &[ScaledLine],
) -> io::Result<bool> {
    queue!(writer, BeginSynchronizedUpdate)?;
    if cursor_shown {
        queue!(writer, Hide)?;
    }

    for old in previous_scaled {
        for r in old.row_span(rows) {
            queue!(
                writer,
                MoveTo(0, r),
                SetAttribute(Attribute::Reset),
                ResetColor,
                Clear(ClearType::CurrentLine)
            )?;
        }
    }

    let visible_width = source.width().min(columns);
    let visible_height = source.height().min(rows);
    for row in 0..visible_height {
        for col in 0..visible_width {
            let position = editxr_core::CellPosition { row, col };
            let Some(cell) = source.cell(position) else {
                continue;
            };
            if cell.width == 0 {
                continue;
            }
            queue!(
                writer,
                MoveTo(col, row),
                SetAttribute(Attribute::Reset),
                ResetColor,
                SetForegroundColor(color(cell.fg)),
                SetBackgroundColor(color(cell.bg)),
                SetAttributes(attributes(cell.modifiers)),
                Print(printable(&cell.glyph, source.width_policy()))
            )?;
        }
        if visible_width < columns {
            queue!(
                writer,
                MoveTo(visible_width, row),
                SetAttribute(Attribute::Reset),
                ResetColor,
                Clear(ClearType::UntilNewLine)
            )?;
        }
    }

    queue!(writer, SetAttribute(Attribute::Reset), ResetColor)?;
    if visible_height < rows {
        queue!(
            writer,
            MoveTo(0, visible_height),
            Clear(ClearType::FromCursorDown)
        )?;
    }

    for sl in active_scaled {
        queue_scaled_line(writer, source, sl)?;
    }

    let cursor = source
        .cursor()
        .filter(|cursor| cursor.col < visible_width && cursor.row < visible_height);
    if let Some(cursor) = cursor {
        queue!(writer, MoveTo(cursor.col, cursor.row), Show)?;
    }
    queue!(writer, EndSynchronizedUpdate)?;
    writer.flush()?;
    Ok(cursor.is_some())
}

fn clip_scaled_to_viewport(scaled: &[ScaledLine], columns: u16, rows: u16) -> Vec<ScaledLine> {
    scaled
        .iter()
        .filter_map(|sl| ScaledLine::new(sl.row, sl.col, sl.scale, &sl.text, columns, rows))
        .collect()
}

fn queue_scaled_line<W: Write>(
    writer: &mut W,
    source: &CoreFrame,
    sl: &ScaledLine,
) -> io::Result<()> {
    queue!(
        writer,
        MoveTo(sl.col, sl.row),
        SetAttribute(Attribute::Reset),
        ResetColor
    )?;
    if let Some(cell) = source.cell(editxr_core::CellPosition {
        row: sl.row,
        col: sl.col,
    }) {
        let mut mods = cell.modifiers;
        if sl.scale > 1 {
            mods.underline = false;
        }
        queue!(
            writer,
            SetForegroundColor(color(cell.fg)),
            SetBackgroundColor(color(cell.bg)),
            SetAttributes(attributes(mods))
        )?;
    }
    queue!(
        writer,
        Print(sl.encode()),
        SetAttribute(Attribute::Reset),
        ResetColor
    )
}

/// [`render_frame_clipped`] for a live terminal: a paint that fails part-way
/// closes the synchronized update it opened before returning the error.
///
/// Without that, a write error between a frame's `CSI ? 2026 h` and its
/// `CSI ? 2026 l` leaves the terminal holding back its output after the
/// editor exits (editxr #151 review F5). The close is best effort, and only
/// on this path: a clean exit must leave exactly one `CSI ? 2026 l` per
/// `CSI ? 2026 h`, which is what `check_idle_redraw.py` checks.
fn paint_frame_scaled<W: Write>(
    writer: &mut W,
    source: &CoreFrame,
    viewport: (u16, u16),
    cursor_shown: bool,
    previous_scaled: &[ScaledLine],
    active_scaled: &[ScaledLine],
) -> io::Result<bool> {
    render_frame_clipped_scaled(
        writer,
        source,
        viewport,
        cursor_shown,
        previous_scaled,
        active_scaled,
    )
    .inspect_err(|_| {
        let _ = queue!(writer, EndSynchronizedUpdate).and_then(|()| writer.flush());
    })
}

/// One terminal cell as this renderer last painted it.
///
/// Equality here is EMISSION equality: two cells that would produce the same
/// bytes are equal. [`editxr_core::CellTarget`] is deliberately absent — it is
/// a semantic tag with no effect on what is written, so a target-only change
/// must not cost a repaint. `text` is already `printable`d for the same
/// reason: two cells whose glyphs differ but both paint as a blank are the
/// same cell to a terminal.
#[derive(Clone, PartialEq, Eq)]
struct Painted {
    text: String,
    width: u8,
    fg: CoreColor,
    bg: CoreColor,
    modifiers: editxr_core::Modifiers,
}

impl Painted {
    fn same_cells(
        left: &editxr_core::Cell,
        left_policy: AmbiguousWidth,
        right: &editxr_core::Cell,
        right_policy: AmbiguousWidth,
    ) -> bool {
        left.width == right.width
            && left.fg == right.fg
            && left.bg == right.bg
            && left.modifiers == right.modifiers
            && printable(&left.glyph, left_policy) == printable(&right.glyph, right_policy)
    }

    fn blank_matches(cell: &editxr_core::Cell, policy: AmbiguousWidth) -> bool {
        printable(&cell.glyph, policy) == " "
            && cell.width == 1
            && cell.fg == CoreColor::Default
            && cell.bg == CoreColor::Default
            && cell.modifiers == editxr_core::Modifiers::default()
    }
    fn blank() -> Self {
        let cell = editxr_core::Cell::blank();
        Self {
            text: " ".to_owned(),
            width: cell.width,
            fg: cell.fg,
            bg: cell.bg,
            modifiers: cell.modifiers,
        }
    }

    fn of(cell: &editxr_core::Cell, policy: AmbiguousWidth) -> Self {
        Self {
            text: printable(&cell.glyph, policy).to_owned(),
            width: cell.width,
            fg: cell.fg,
            bg: cell.bg,
            modifiers: cell.modifiers,
        }
    }

    /// Whether this cell would emit different bytes from `cell`.
    ///
    /// Takes the already-`printable`d text as a `&str` borrowed from the
    /// frame, so deciding that a cell is unchanged — which is the answer for
    /// almost every cell of almost every frame — allocates nothing.
    fn matches(&self, text: &str, cell: &editxr_core::Cell) -> bool {
        self.width == cell.width
            && self.fg == cell.fg
            && self.bg == cell.bg
            && self.modifiers == cell.modifiers
            && self.text == text
    }

    /// Overwrite with `cell`, reusing the existing `String` buffer.
    fn take(&mut self, text: &str, cell: &editxr_core::Cell) {
        self.text.clear();
        self.text.push_str(text);
        self.width = cell.width;
        self.fg = cell.fg;
        self.bg = cell.bg;
        self.modifiers = cell.modifiers;
    }

    /// Whether this is the cell a frame's unwritten area is left showing.
    fn is_blank(&self) -> bool {
        let blank = editxr_core::Cell::blank();
        self.text == " "
            && self.width == blank.width
            && self.fg == blank.fg
            && self.bg == blank.bg
            && self.modifiers == blank.modifiers
    }
}

/// A renderer that remembers the frame it last painted and emits only what
/// changed.
///
/// The guarantees from #151 and #170 are kept exactly: one synchronized-output
/// pair per frame, never a clear, zero-width and control glyphs painted as
/// blanks, a shown cursor hidden for the paint and shown again inside the
/// pair, and -- the one the first version of this painter dropped --
/// **nothing stale survives where the frame writes nothing**. The painter's
/// grid is the VIEWPORT, not the frame: a position the frame does not cover is
/// a blank cell like any other, so a frame that shrinks inside a fixed
/// viewport blanks what it no longer covers, exactly as the full paint's row
/// and below erases do.
///
/// A full paint — the first frame, and any frame at a size the painter has not
/// seen — is delegated to [`render_frame_clipped`] unchanged, which is what
/// keeps the goldens byte-identical.
pub struct FramePainter {
    /// Row-major, `cols * rows`, what the terminal is showing.
    painted: Vec<Painted>,
    // Nonowning: the editor/aliases own the charged backing, never a hidden painter lease.
    remembered: Option<editxr_core::frame_budget::WeakFrame>,
    // Stored after the Vec so the observation ends after owned mirror bytes drop.
    mirror: Option<editxr_core::frame::FrameAllocation>,
    cols: u16,
    rows: u16,
    cursor_shown: bool,
    cursor_at: Option<editxr_core::CellPosition>,
    /// Active Kitty OSC 66 scaled lines painted onto the terminal (#1271).
    scaled: Vec<ScaledLine>,
}

impl FramePainter {
    /// A painter that has not painted anything, so its first frame is full.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            painted: Vec::new(),
            remembered: None,
            mirror: None,
            cols: 0,
            rows: 0,
            cursor_shown: false,
            cursor_at: None,
            scaled: Vec::new(),
        }
    }

    /// Forget what the terminal is showing.
    ///
    /// The next paint is a full paint: every cell written, with an absolute
    /// cursor move and a full style prefix, at the size read at that moment.
    ///
    /// Called for every transition that can leave the terminal's buffer
    /// unknown to this painter. The buffer alone is not the model -- the two
    /// caches go with it:
    ///
    /// `cursor_shown` decides whether the next paint emits `Hide`, and a stale
    /// `true` makes it emit one the terminal does not need. That is the one
    /// piece of cache state this has to clear: `cursor_at` is re-established by
    /// the full paint that necessarily follows, so resetting it here was a line
    /// no mutation could kill, and it is gone.
    ///
    /// `cursor_shown` resets to `false` because that is what
    /// [`crate::TerminalSession`] guarantees: it hides the cursor on entry and
    /// shows it only on restore. A painter that has just been told the screen
    /// is unknown cannot do better than the session's own contract.
    pub fn invalidate(&mut self) {
        self.painted = Vec::new();
        self.mirror = None;
        self.remembered = None;
        self.cols = 0;
        self.rows = 0;
        self.cursor_shown = false;
        self.scaled.clear();
    }

    /// Paint `source` into a `columns` x `rows` terminal, emitting only the
    /// cells that changed since the last paint at this size.
    ///
    /// # Errors
    ///
    /// Returns the first error writing or flushing terminal commands.
    pub fn paint<W: Write>(
        &mut self,
        writer: &mut W,
        source: &CoreFrame,
        columns: u16,
        rows: u16,
    ) -> io::Result<bool> {
        self.paint_scaled(writer, source, columns, rows, &[])
    }

    /// Paint `source` along with any active Kitty OSC 66 `scaled` lines (#1271).
    ///
    /// # Errors
    ///
    /// Returns the first error writing or flushing terminal commands.
    pub fn paint_scaled<W: Write>(
        &mut self,
        writer: &mut W,
        source: &CoreFrame,
        columns: u16,
        rows: u16,
        scaled: &[ScaledLine],
    ) -> io::Result<bool> {
        let active_scaled = clip_scaled_to_viewport(scaled, columns, rows);
        let previous = self
            .remembered
            .as_ref()
            .and_then(editxr_core::frame_budget::WeakFrame::upgrade);
        if (self.painted.is_empty() && previous.is_none())
            || self.cols != columns
            || self.rows != rows
        {
            let shown = paint_frame_scaled(
                writer,
                source,
                (columns, rows),
                self.cursor_shown,
                &self.scaled,
                &active_scaled,
            )
            .inspect_err(|_| self.invalidate())?;
            self.remember(source, columns, rows);
            self.scaled = active_scaled;
            self.cursor_shown = shown;
            self.cursor_at = visible_cursor(source, columns, rows);
            return Ok(shown);
        }
        let result = self
            .paint_diff_scaled(
                writer,
                source,
                columns,
                rows,
                previous.as_deref(),
                &active_scaled,
            )
            .inspect_err(|_| {
                let _ = queue!(writer, EndSynchronizedUpdate).and_then(|()| writer.flush());
            });
        if result.is_ok() {
            if previous.is_some() || source.weak_backing().is_some() || source.observed_allocation()
            {
                self.remember(source, columns, rows);
            }
            self.scaled = active_scaled;
        } else {
            self.invalidate();
        }
        result
    }

    /// Record `source` as what the terminal is now showing.
    ///
    /// Cells outside the frame keep [`Painted::blank`], which is what the full
    /// paint's row and below erases leave there.
    fn remember(&mut self, source: &CoreFrame, columns: u16, rows: u16) {
        self.remembered = source.weak_backing();
        self.cols = columns;
        self.rows = rows;
        // Admitted frames have an immutable charged backing to compare. A
        // bounded emergency frame has no persistent painter mirror at all.
        if self.remembered.is_some() || source.observed_allocation() {
            self.painted = Vec::new();
            self.mirror = None;
            return;
        }
        let policy = source.width_policy();
        let visible_width = source.width().min(columns);
        let visible_height = source.height().min(rows);
        let mirror = source.observe_mirror();
        self.painted = vec![Painted::blank(); usize::from(columns) * usize::from(rows)];
        self.mirror = mirror;
        self.cols = columns;
        self.rows = rows;
        for row in 0..visible_height {
            for col in 0..visible_width {
                let position = editxr_core::CellPosition { row, col };
                if let Some(cell) = source.cell(position) {
                    self.painted[usize::from(row) * usize::from(columns) + usize::from(col)] =
                        Painted::of(cell, policy);
                }
            }
        }
    }

    /// The columns of `row` whose cells must be written.
    ///
    /// Three rules beyond "it differs", all of them about wide glyphs:
    ///
    /// * a continuation column (width 0) is never written on its own — the
    ///   glyph before it covers it — so its dirt moves to its owner;
    /// * a dirty width-2 cell covers the column after it, which therefore
    ///   needs no write of its own;
    /// * a column that WAS covered by a width-2 glyph and is not any more has
    ///   been exposed and must be repainted even if its own cell is unchanged.
    fn dirty_columns(
        &self,
        source: &CoreFrame,
        row: u16,
        visible_width: u16,
        dirty: &mut [bool],
        previous: Option<&CoreFrame>,
    ) {
        let policy = source.width_policy();
        let width = usize::from(visible_width);
        let base = usize::from(row) * usize::from(self.cols);
        for (col, slot) in dirty.iter_mut().enumerate().take(width) {
            #[allow(clippy::cast_possible_truncation)]
            let position = editxr_core::CellPosition {
                row,
                col: col as u16,
            };
            *slot = if let Some(previous) = previous {
                match (source.cell(position), previous.cell(position)) {
                    (Some(cell), Some(old)) => {
                        !Painted::same_cells(old, previous.width_policy(), cell, policy)
                    }
                    (Some(cell), None) => !Painted::blank_matches(cell, policy),
                    (None, Some(old)) => !Painted::blank_matches(old, previous.width_policy()),
                    (None, None) => false,
                }
            } else {
                match source.cell(position) {
                    Some(cell) => {
                        !self.painted[base + col].matches(printable(&cell.glyph, policy), cell)
                    }
                    None => !self.painted[base + col].is_blank(),
                }
            };
        }
        for col in 0..width {
            if dirty[col] && cell_width(source, row, col) == Some(0) && col > 0 {
                dirty[col] = false;
                dirty[col - 1] = true;
            }
        }
        for col in 0..width {
            let old_width = previous.map_or_else(
                || self.painted[base + col].width,
                |frame| {
                    frame
                        .cell(editxr_core::CellPosition {
                            row,
                            col: u16::try_from(col).expect("terminal column"),
                        })
                        .map_or(1, |cell| cell.width)
                },
            );
            if old_width == 2 && cell_width(source, row, col) != Some(2) && col + 1 < width {
                dirty[col + 1] = true;
            }
            if dirty[col] && cell_width(source, row, col) == Some(2) && col + 1 < width {
                dirty[col + 1] = false;
            }
        }
    }

    fn scaled_rows_to_clear(&self, active_scaled: &[ScaledLine], rows: u16) -> Vec<bool> {
        let mut clear_rows = vec![false; usize::from(rows)];
        for old in &self.scaled {
            if !active_scaled.contains(old) {
                for r in old.row_span(rows) {
                    clear_rows[usize::from(r)] = true;
                }
            }
        }
        for new in active_scaled {
            if !self.scaled.contains(new) {
                for r in new.row_span(rows) {
                    clear_rows[usize::from(r)] = true;
                }
            }
        }
        clear_rows
    }

    fn emit_changed_scaled<W: Write>(
        &self,
        writer: &mut W,
        source: &CoreFrame,
        rows: u16,
        active_scaled: &[ScaledLine],
        row_painted: &[bool],
        hidden: &mut bool,
    ) -> io::Result<bool> {
        let mut wrote_scaled = false;
        for sl in active_scaled {
            let needs_osc66 =
                !self.scaled.contains(sl) || sl.row_span(rows).any(|r| row_painted[usize::from(r)]);
            if needs_osc66 {
                if self.cursor_shown && !*hidden {
                    queue!(writer, Hide)?;
                    *hidden = true;
                }
                queue_scaled_line(writer, source, sl)?;
                wrote_scaled = true;
            }
        }
        Ok(wrote_scaled)
    }

    fn paint_diff_scaled<W: Write>(
        &mut self,
        writer: &mut W,
        source: &CoreFrame,
        columns: u16,
        rows: u16,
        previous: Option<&CoreFrame>,
        active_scaled: &[ScaledLine],
    ) -> io::Result<bool> {
        let policy = source.width_policy();
        let blank = editxr_core::Cell::blank();
        let clear_rows = self.scaled_rows_to_clear(active_scaled, rows);

        queue!(writer, BeginSynchronizedUpdate)?;
        let mut hidden = false;
        let mut style: Option<(CoreColor, CoreColor, editxr_core::Modifiers)> = None;
        let mut dirty = vec![false; usize::from(columns)];
        let mut row_painted = vec![false; usize::from(rows)];
        for row in 0..rows {
            self.dirty_columns(source, row, columns, &mut dirty, previous);
            if clear_rows[usize::from(row)] {
                if self.cursor_shown && !hidden {
                    queue!(writer, Hide)?;
                    hidden = true;
                }
                queue!(
                    writer,
                    MoveTo(0, row),
                    SetAttribute(Attribute::Reset),
                    ResetColor,
                    Clear(ClearType::CurrentLine)
                )?;
                style = None;
                dirty.fill(true);
            }
            let base = usize::from(row) * usize::from(self.cols);

            let mut col = 0u16;
            while col < columns {
                if !dirty[usize::from(col)] {
                    col += 1;
                    continue;
                }
                if self.cursor_shown && !hidden {
                    queue!(writer, Hide)?;
                    hidden = true;
                }
                row_painted[usize::from(row)] = true;
                queue!(writer, MoveTo(col, row))?;
                while col < columns && dirty[usize::from(col)] {
                    let index = base + usize::from(col);
                    let cell = source
                        .cell(editxr_core::CellPosition { row, col })
                        .unwrap_or(&blank);
                    if cell.width == 0 {
                        if previous.is_none() {
                            self.painted[index].take(printable(&cell.glyph, policy), cell);
                        }
                        col += 1;
                        continue;
                    }
                    let cell_style = (cell.fg, cell.bg, cell.modifiers);
                    if style != Some(cell_style) {
                        queue!(
                            writer,
                            SetAttribute(Attribute::Reset),
                            ResetColor,
                            SetForegroundColor(color(cell.fg)),
                            SetBackgroundColor(color(cell.bg)),
                            SetAttributes(attributes(cell.modifiers))
                        )?;
                        style = Some(cell_style);
                    }
                    let text = printable(&cell.glyph, policy);
                    queue!(writer, Print(text))?;
                    if previous.is_none() {
                        self.painted[index].take(text, cell);
                    }
                    col += 1;
                }
            }
        }

        let wrote_scaled = self.emit_changed_scaled(
            writer,
            source,
            rows,
            active_scaled,
            &row_painted,
            &mut hidden,
        )?;
        let cursor = visible_cursor(source, columns, rows);
        if let Some(position) = cursor {
            if hidden || wrote_scaled || !self.cursor_shown || self.cursor_at != Some(position) {
                queue!(writer, MoveTo(position.col, position.row), Show)?;
            }
        }
        queue!(writer, EndSynchronizedUpdate)?;
        writer.flush()?;

        self.cursor_shown = cursor.is_some();
        self.cursor_at = cursor;
        Ok(self.cursor_shown)
    }
}

impl Default for FramePainter {
    fn default() -> Self {
        Self::new()
    }
}

/// The width of the cell at `row`/`col`, or `None` if the frame has none there.
fn cell_width(source: &CoreFrame, row: u16, col: usize) -> Option<u8> {
    #[allow(clippy::cast_possible_truncation)]
    let position = editxr_core::CellPosition {
        row,
        col: col as u16,
    };
    source.cell(position).map(|cell| cell.width)
}

/// The frame's cursor, if it lands inside the painted area.
fn visible_cursor(
    source: &CoreFrame,
    columns: u16,
    rows: u16,
) -> Option<editxr_core::CellPosition> {
    let visible_width = source.width().min(columns);
    let visible_height = source.height().min(rows);
    source
        .cursor()
        .filter(|cursor| cursor.col < visible_width && cursor.row < visible_height)
}

/// The text to print for a cell whose glyph is `glyph`.
///
/// A glyph that would move the terminal cursor without writing its own cell
/// is painted as a blank: one holding a control character (TAB, CR, VT, FF,
/// ESC and the rest), an empty one, and one whose first character a terminal
/// draws at width 0 (a lone mark or format character, which attaches to the
/// cell before it). With no clear before a frame, a cell nothing writes keeps
/// what the previous frame left there (editxr #151 review F1: "x" typed
/// before "\tfoo" showed "xffoo"). It also keeps a raw ESC in a document from
/// reaching the terminal as a command.
///
/// "Width 0" is [`is_zero_width`] (every Mn, Me and Cf code point, and the
/// conjoining Hangul medials and finals) or the frame's own width model;
/// the second alone knew only two Latin combining blocks, so Thai, Devanagari,
/// Hebrew, Arabic, decomposed kana and Hangul marks left a stale glyph
/// (second review of #151, R1).
fn printable(glyph: &str, policy: AmbiguousWidth) -> &str {
    let mut first = [0; 4];
    let starts_zero_width = glyph
        .chars()
        .next()
        .is_none_or(|c| is_zero_width(c) || grapheme_width(c.encode_utf8(&mut first), policy) == 0);
    if starts_zero_width || glyph.chars().any(char::is_control) {
        " "
    } else {
        glyph
    }
}

/// Whether a terminal draws `c` at width 0, by the generated
/// [`ZERO_WIDTH`] table (`scripts/gen_zero_width_table.py`).
fn is_zero_width(c: char) -> bool {
    ZERO_WIDTH
        .binary_search_by(|&(first, last)| {
            if last < c {
                std::cmp::Ordering::Less
            } else if first > c {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

fn color(source: CoreColor) -> Color {
    match source {
        CoreColor::Default => Color::Reset,
        CoreColor::Indexed(index) => Color::AnsiValue(index),
        CoreColor::Rgb(red, green, blue) => Color::Rgb {
            r: red,
            g: green,
            b: blue,
        },
    }
}

/// Formats terminal prompt text with a core foreground and background style.
#[must_use]
pub fn styled_prompt(text: &str, foreground: CoreColor, background: CoreColor) -> String {
    if foreground == CoreColor::Default && background == CoreColor::Default {
        return text.to_owned();
    }
    format!(
        "{}{}{}{}",
        SetForegroundColor(color(foreground)),
        SetBackgroundColor(color(background)),
        text,
        ResetColor
    )
}

fn attributes(source: editxr_core::Modifiers) -> Attributes {
    let mut target = Attributes::default();
    if source.bold {
        target.set(Attribute::Bold);
    }
    if source.dim {
        target.set(Attribute::Dim);
    }
    if source.italic {
        target.set(Attribute::Italic);
    }
    if source.underline {
        target.set(Attribute::Underlined);
    }
    if source.blink {
        target.set(Attribute::SlowBlink);
    }
    if source.reverse {
        target.set(Attribute::Reverse);
    }
    if source.hidden {
        target.set(Attribute::Hidden);
    }
    if source.strikethrough {
        target.set(Attribute::CrossedOut);
    }
    target
}

/// Compose document cells and source labels once, before the painter sees them.
///
/// Delegates to the core frame oracle; the gutter-free path borrows without allocation.
#[must_use]
pub fn apply_line_numbers(source: &CoreFrame) -> Cow<'_, CoreFrame> {
    source.composed()
}

/// Testable terminal boundary: compose a gutter, then use the ordinary painter.
#[derive(Default)]
pub struct FrameRenderer {
    painter: FramePainter,
    gutter_width: u16,
}

impl FrameRenderer {
    /// Forget the terminal contents after an external writer or resume.
    pub fn invalidate(&mut self) {
        self.painter.invalidate();
    }

    /// Paint with one full invalidation when the document gutter width changes.
    ///
    /// # Errors
    /// Returns the first error writing or flushing terminal commands.
    pub fn paint<W: Write>(
        &mut self,
        writer: &mut W,
        source: &CoreFrame,
        columns: u16,
        rows: u16,
    ) -> io::Result<bool> {
        self.paint_scaled(writer, source, columns, rows, &[])
    }

    /// Paint `source` and any active Kitty OSC 66 `scaled` lines (#1271).
    ///
    /// # Errors
    /// Returns the first error writing or flushing terminal commands.
    pub fn paint_scaled<W: Write>(
        &mut self,
        writer: &mut W,
        source: &CoreFrame,
        columns: u16,
        rows: u16,
        scaled: &[ScaledLine],
    ) -> io::Result<bool> {
        let width = source.line_number_width();
        if width != self.gutter_width {
            let prior_scaled = std::mem::take(&mut self.painter.scaled);
            self.painter.invalidate();
            self.painter.scaled = prior_scaled;
            self.gutter_width = width;
        }
        let frame = apply_line_numbers(source);
        self.painter
            .paint_scaled(writer, &frame, columns, rows, scaled)
    }
}

/// Production renderer backed by the process standard output terminal.
pub struct CrosstermRenderer {
    output: Stdout,
    /// The previous frame, and the cursor state that goes with it. The painter
    /// starts empty, so the first frame is a full paint.
    painter: FrameRenderer,
}

impl CrosstermRenderer {
    /// Attach a renderer to standard output after verifying terminal access.
    ///
    /// # Errors
    ///
    /// Returns an error when Crossterm cannot query the terminal dimensions.
    pub fn new() -> io::Result<Self> {
        terminal::size().map(|_| Self {
            output: stdout(),
            painter: FrameRenderer::default(),
        })
    }

    /// Render one core frame clipped to the current terminal dimensions.
    ///
    /// # Errors
    ///
    /// Returns an error when the terminal size cannot be queried or a command
    /// cannot be written.
    pub fn render(&mut self, frame: &CoreFrame) -> io::Result<()> {
        self.render_scaled(frame, &[])
    }

    /// Render one core frame along with Kitty OSC 66 `scaled` lines (#1271).
    ///
    /// # Errors
    ///
    /// Returns an error when the terminal size cannot be queried or a command
    /// cannot be written.
    pub fn render_scaled(&mut self, frame: &CoreFrame, scaled: &[ScaledLine]) -> io::Result<()> {
        let (columns, rows) = self.viewport_size()?;
        self.painter
            .paint_scaled(&mut self.output, frame, columns, rows, scaled)?;
        Ok(())
    }

    /// Tell the renderer that the terminal's contents are no longer what it
    /// painted, so the next frame is painted in full.
    ///
    /// Call this around anything that writes to the terminal outside this
    /// renderer: leaving and re-entering the alternate screen, a resume after
    /// a suspend, a deliberate raw write, or a message printed while the
    /// alternate screen is up. A resize needs no call -- the size is read at
    /// paint time and a size that differs from the buffer's is already a full
    /// paint.
    ///
    /// It is always safe to call: the cost of a needless invalidation is one
    /// full frame, and the cost of a missing one is a screen the reader cannot
    /// trust.
    pub fn invalidate(&mut self) {
        self.painter.invalidate();
    }

    /// Write bytes that are not cells, after a frame has been painted.
    ///
    /// A graphics placement is painted by the terminal, not by the cell model,
    /// so it cannot go through a `Frame`. It is written here, after the frame's
    /// own bytes and outside its synchronized update: a synchronized update
    /// batches CELL changes, and holding a multi-megabyte image transfer inside
    /// one would delay the frame it belongs to rather than smooth it.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the write or the flush fails.
    pub fn write_raw(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        self.output.write_all(bytes)?;
        self.output.flush()
    }

    /// Current terminal dimensions as `(columns, rows)`.
    ///
    /// # Errors
    ///
    /// Returns an error when Crossterm cannot query its viewport.
    pub fn viewport_size(&self) -> io::Result<(u16, u16)> {
        terminal::size()
    }
}

#[cfg(test)]
pub(crate) fn paint_frame<W: Write>(
    writer: &mut W,
    source: &CoreFrame,
    columns: u16,
    rows: u16,
    cursor_shown: bool,
) -> io::Result<bool> {
    paint_frame_scaled(writer, source, (columns, rows), cursor_shown, &[], &[])
}

#[cfg(test)]
mod backing_tests {
    use super::*;
    use editxr_core::frame_budget::{
        AllocationCharge, ChargeKind, FrameCapacity, FrameSlotOwner, FrameView,
    };
    use editxr_core::runtime_budget::ByteBudget;

    // traceability: untraced - R815386-01/03 shipping-path regression for F-056-EVT-03; manifest is protected outside this fix scope (EX-386).
    // mutant: derive renderer width only from the consumed line_numbers payload.
    #[test]
    fn admitted_composed_gutter_transitions_invalidate_once_and_typing_diffs() {
        let owner = FrameSlotOwner::new(ByteBudget::default());
        let capacity =
            FrameCapacity::checked(&[AllocationCharge::new(ChargeKind::Container, 1024 * 1024)])
                .unwrap();
        let build = |width: u16, glyph: &str| {
            let permit = owner
                .try_reserve(
                    FrameView {
                        view_id: 0,
                        projection_generation: 0,
                    },
                    capacity,
                )
                .unwrap();
            let frame = permit.build(|| {
                let mut frame = CoreFrame::blank(16, 24, AmbiguousWidth::Narrow);
                for row in 0..10 {
                    frame
                        .set_cell(
                            editxr_core::CellPosition { row, col: 0 },
                            editxr_core::Cell::source(if row == 2 { glyph } else { "x" }, 1),
                        )
                        .unwrap();
                }
                if width != 0 {
                    let lines = if width == 2 { 9 } else { 10 };
                    frame.set_line_numbers(width, (1..=lines).map(Some).collect());
                }
                frame.compose_in_place();
                // Recomposition must be a no-op, not a second gutter shift.
                frame.compose_in_place();
                frame
            });
            owner.try_install(permit.complete(frame).unwrap()).unwrap()
        };
        let mut renderer = FrameRenderer::default();
        let mut previous = None;
        for width in [2, 3, 2, 0, 2] {
            let frame = build(width, "a");
            assert!(frame.line_numbers().is_none());
            let mut actual = Vec::new();
            renderer.paint(&mut actual, &frame, 16, 24).unwrap();
            let mut expected = Vec::new();
            FramePainter::new()
                .paint(&mut expected, &frame, 16, 24)
                .unwrap();
            assert_eq!(
                actual, expected,
                "composed width transition to {width} must paint fully"
            );
            actual.clear();
            renderer.paint(&mut actual, &frame, 16, 24).unwrap();
            assert!(
                !String::from_utf8_lossy(&actual).contains('H'),
                "idle repaint: {actual:?}"
            );
            drop(previous.take());
            previous = Some(frame);
            let edited = build(width, "b");
            actual.clear();
            renderer.paint(&mut actual, &edited, 16, 24).unwrap();
            let text = String::from_utf8_lossy(&actual);
            assert_eq!(
                text.matches('H').count(),
                1,
                "same-width typing must diff: {text:?}"
            );
            assert!(text.contains("\u{1b}[3;"));
            drop(previous.replace(edited));
            assert!(owner.observer().peak() <= 2, "no third physical backing");
        }
        drop(previous);
        assert_eq!(
            owner.observer().live(),
            0,
            "renderer must not retain a grid"
        );
    }

    // traceability: untraced - R815386-01 clone/composition compatibility for F-056-EVT-03; protected manifest excluded (EX-386).
    // mutant: omit logical width when producing or cloning an already composed frame.
    #[test]
    fn composed_frame_clone_retains_gutter_invalidation_identity() {
        let mut renderer = FrameRenderer::default();
        for width in [2, 3, 2, 0] {
            let mut source = CoreFrame::blank(16, 24, AmbiguousWidth::Narrow);
            if width != 0 {
                source.set_line_numbers(width, vec![Some(1); 9]);
            }
            let mut frame = source.composed().into_owned().clone();
            frame.compose_in_place();
            let mut actual = Vec::new();
            renderer.paint(&mut actual, &frame, 16, 24).unwrap();
            let mut expected = Vec::new();
            FramePainter::new()
                .paint(&mut expected, &frame, 16, 24)
                .unwrap();
            assert_eq!(
                actual, expected,
                "owned composed clone width {width} must invalidate fully"
            );
        }
    }

    // traceability: F-054-STA-01 - the painter must borrow a charged frame rather than copy a second cell/string grid.
    // mutant: keep the legacy owned Painted cache for an admitted runtime frame.
    #[test]
    fn charged_painter_borrows_backing_without_a_cell_mirror_or_slot_leak() {
        let owner = FrameSlotOwner::new(ByteBudget::default());
        let observer = owner.observer();
        let capacity =
            FrameCapacity::checked(&[AllocationCharge::new(ChargeKind::Container, 1024 * 1024)])
                .unwrap();
        let build = |glyph: &str| {
            let permit = owner
                .try_reserve(
                    FrameView {
                        view_id: 0,
                        projection_generation: 0,
                    },
                    capacity,
                )
                .unwrap();
            let frame = permit.build(|| {
                let mut frame = CoreFrame::blank(4, 2, AmbiguousWidth::Narrow);
                frame
                    .set_cell(
                        editxr_core::CellPosition { row: 0, col: 0 },
                        editxr_core::Cell::source(glyph, 1),
                    )
                    .unwrap();
                frame
            });
            owner.try_install(permit.complete(frame).unwrap()).unwrap()
        };
        let first = build("a");
        let alias = first.clone();
        let mut painter = FrameRenderer::default();
        let mut output = Vec::new();
        painter.paint(&mut output, &first, 4, 2).unwrap();
        assert!(
            painter.painter.painted.is_empty(),
            "a charged frame must not have an owned renderer cell mirror"
        );
        drop(first);
        let second = build("b");
        painter.paint(&mut output, &second, 4, 2).unwrap();
        assert!(
            observer.peak() <= 2,
            "actual physical backings must fit the two slots"
        );
        assert_eq!(
            alias
                .cell(editxr_core::CellPosition { row: 0, col: 0 })
                .unwrap()
                .glyph,
            "a"
        );
        drop(second);
        assert_eq!(
            observer.live(),
            1,
            "painter cache must not retain the latest slot"
        );
        drop(alias);
        assert_eq!(observer.live(), 0);
    }
    // traceability: F-054-STA-01 - charged weak-frame diffs preserve the existing renderer output at Unicode and resize edges.
    // mutant: treat changed borrowed cells as emission-equal and omit repaint.
    #[test]
    fn charged_borrowed_diffs_match_unicode_and_resize_reference() {
        let owner = FrameSlotOwner::new(ByteBudget::default());
        let capacity =
            FrameCapacity::checked(&[AllocationCharge::new(ChargeKind::Container, 8192)]).unwrap();
        let mut borrowed = FramePainter::new();
        let mut reference = FramePainter::new();
        let mut previous = None;
        for width in [1, 2, 3] {
            for (glyph, glyph_width) in [
                ("e\u{301}", 1),
                ("界", 2),
                ("a", 1),
                ("\t", 1),
                ("👨‍👩‍👧‍👦", 2),
                ("z", 1),
            ] {
                let make = || {
                    let mut frame = CoreFrame::blank(width, 2, AmbiguousWidth::Narrow);
                    if glyph_width <= width {
                        frame
                            .set_cell(
                                editxr_core::CellPosition { row: 0, col: 0 },
                                editxr_core::Cell::source(
                                    glyph,
                                    u8::try_from(glyph_width).unwrap(),
                                ),
                            )
                            .unwrap();
                        if glyph_width == 2 {
                            let mut continuation = editxr_core::Cell::blank();
                            continuation.width = 0;
                            frame
                                .set_cell(
                                    editxr_core::CellPosition { row: 0, col: 1 },
                                    continuation,
                                )
                                .unwrap();
                        }
                    }
                    frame.set_cursor(Some(editxr_core::CellPosition {
                        row: 0,
                        col: width - 1,
                    }));
                    frame
                };
                // The unobserved reference is test machinery, not a shipping cache.
                let expected = make();
                let permit = owner
                    .try_reserve(
                        FrameView {
                            view_id: 0,
                            projection_generation: 0,
                        },
                        capacity,
                    )
                    .unwrap();
                let frame = permit.build(make);
                let displayed = owner.try_install(permit.complete(frame).unwrap()).unwrap();
                let (mut actual_bytes, mut expected_bytes) = (Vec::new(), Vec::new());
                borrowed
                    .paint(&mut actual_bytes, &displayed, width, 2)
                    .unwrap();
                reference
                    .paint(&mut expected_bytes, &expected, width, 2)
                    .unwrap();
                assert_eq!(
                    actual_bytes, expected_bytes,
                    "width={width}, glyph={glyph:?}"
                );
                previous = Some(displayed);
            }
        }
        drop(previous);
        assert_eq!(
            owner.observer().live(),
            0,
            "weak diff cache cannot leak a slot after resize"
        );
        assert_eq!(owner.observer().peak(), 2);
    }
}
