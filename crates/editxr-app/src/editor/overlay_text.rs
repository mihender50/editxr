//! Text that has to line up on the screen: the overlay boxes, the horizontal
//! offset of the body, the painted selection and the scrolling of a report
//! overlay (EX-253, findings 4d, 6, 8 and 9).
//!
//! # One rule for width
//!
//! A screen column is not a character. A CJK cluster takes two columns, a base
//! letter with its combining mark takes one, and a tab or other control
//! character takes one blank column. Everything here measures by extended
//! grapheme cluster through `editxr_core::markdown_projection`, which is the
//! rule a table cell already uses (F-009-STA-04), so a box, a padded row and a
//! caret agree with the glyph run the body draws (F-003-STA-02, F-031-STA-02).
//!
//! # What this does not do
//!
//! The status row is still cut by character. A document path with CJK in it
//! can misalign the status bar, which is outside findings 4d, 6, 8 and 9.

use super::{Cell, CellPosition, Color, EditorApp, Frame, Modifiers};
use editxr_core::markdown_projection::{
    display_clusters, fit_columns, prefix_within_columns, text_columns, ProjectedGlyph,
};
use editxr_core::modal_theme::{
    classify_modal_lines, gradient_span, modal_cell_style, modal_style, ModalHints, ModalRole,
    ModalStyle,
};
use editxr_core::theme::ColorMode;
use editxr_core::theme::{self, Theme};

/// The offsets this lane adds to the render state. Both are presentation
/// state: neither moves the caret, the selection or a byte of the document
/// (F-057-UBI-01).
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct ViewOffsets {
    /// Screen columns the body is scrolled left by. One offset for every
    /// text row; an image block's rows are not scrolled, so a Kitty placement
    /// and the corner hit-test (F-055) stay where they were.
    pub(super) hscroll: usize,
    /// First line of the doctor or audit report shown in its box.
    pub(super) overlay_scroll: usize,
}

/// `text` cut to at most `max_columns` screen columns, ending in up to three
/// dots when cut (editxr #252, #253 finding 9).
///
/// Counts screen columns by grapheme cluster, never characters or bytes. The
/// consent preview shows document and prompt text: a byte offset can land
/// inside a character (#252), a character count puts 65 CJK characters in 130
/// columns, and a cut between a base and its combining mark leaves a bare mark.
/// A cluster that would straddle the limit is dropped whole.
pub(super) fn truncate_with_ellipsis(text: &str, max_columns: usize) -> String {
    if text_columns(text) <= max_columns {
        return text.to_string();
    }
    if max_columns < 3 {
        return ".".repeat(max_columns);
    }
    let kept = prefix_within_columns(text, max_columns.saturating_sub(3));
    format!("{kept}...")
}

/// The caret's screen column on a line drawn as its bytes: the columns of the
/// clusters that start before byte `byte`.
///
/// A caret inside a cluster (between a base and its combining mark) sits after
/// that cluster, which is where [`caret_screen_col`] puts it on a glyph run.
pub(super) fn column_of_byte(line: &str, byte: usize) -> usize {
    display_clusters(line)
        .take_while(|(start, _, _)| *start < byte)
        .map(|(_, _, columns)| usize::from(columns))
        .sum()
}

/// Cell width of the cluster at a byte caret; a line-end insertion cell is one wide.
pub(super) fn cluster_width_at_byte(line: &str, byte: usize) -> usize {
    display_clusters(line)
        .find(|(start, cluster, _)| *start <= byte && byte < *start + cluster.len())
        .map_or(1, |(_, _, columns)| usize::from(columns))
}

/// The byte offset of the cluster drawn at screen column `column` of a line
/// drawn as its bytes; the line's length past its end. The second column of a
/// wide cluster belongs to that cluster.
pub(super) fn byte_of_column(line: &str, column: usize) -> usize {
    let mut at = 0usize;
    for (start, _, columns) in display_clusters(line) {
        let next = at + usize::from(columns);
        if column < next {
            return start;
        }
        at = next;
    }
    line.len()
}

/// The horizontal offset that keeps the caret on screen (F-005-STA-02).
///
/// Zero while the caret fits in the first `text_width` columns, so a short
/// line is never scrolled; otherwise the least shift that shows the caret,
/// which needs a cell of its own at the end of a line.
pub(super) fn follow_hscroll(current: usize, caret_col: usize, text_width: usize) -> usize {
    let text_width = text_width.max(1);
    if caret_col < text_width {
        0
    } else if caret_col < current {
        caret_col
    } else if caret_col >= current + text_width {
        caret_col + 1 - text_width
    } else {
        current
    }
}

/// A cell holding one cluster, painted with the style of its prompt role.
fn overlay_cell(glyph: &str, columns: u8, style: ModalStyle) -> Cell {
    let mut cell = Cell::source(glyph, columns);
    cell.fg = style.fg;
    cell.bg = style.bg;
    cell.modifiers = style.modifiers;
    cell
}

/// The column a wide cluster spills into: a cell of its own, 0 columns wide,
/// so the cell grid keeps one cell per screen column.
fn continuation_cell() -> Cell {
    let mut cell = Cell::blank();
    cell.width = 0;
    cell
}

/// What a report overlay shows of `total` lines in `capacity` rows.
///
/// Returns the first line shown, one past the last, and whether the last row
/// of the box carries the scroll hint. A report that fits is shown whole with
/// no hint. One that does not gives its last row to the hint and the rest to
/// the lines, so the hint costs one line of the window and no line is
/// unreachable.
pub(super) fn overlay_window(total: usize, capacity: usize, scroll: usize) -> (usize, usize, bool) {
    if total <= capacity {
        return (0, total, false);
    }
    let rows = capacity.saturating_sub(1).max(1);
    let start = scroll.min(total - rows);
    (start, start + rows, capacity >= 2)
}

/// Draws `lines` in a bordered-by-the-caller box centred on the frame, one
/// cluster per cell and two cells for a wide one, clipped to the frame.
///
/// A report taller than the frame is clipped to its first rows. The doctor and
/// audit overlays use [`render_scrolling_dialog`] instead.
pub(super) fn render_overlay_dialog(
    frame: &mut Frame,
    lines: &[String],
    width: u16,
    height: u16,
    theme: &Theme,
    mode: ColorMode,
    title_row: Option<usize>,
) {
    let hints = ModalHints {
        title_row,
        ..ModalHints::default()
    };
    draw_dialog(frame, lines, lines, width, height, theme, mode, &hints);
}

/// Like [`render_overlay_dialog`], with what the caller knows about the lines:
/// which row is the title, which is chosen, whether they are a palette, and
/// which options are destructive.
pub(super) fn render_hinted_dialog(
    frame: &mut Frame,
    lines: &[String],
    width: u16,
    height: u16,
    theme: &Theme,
    mode: ColorMode,
    hints: &ModalHints,
) {
    draw_dialog(frame, lines, lines, width, height, theme, mode, hints);
}

/// Like [`render_overlay_dialog`] for a menu: the row at `selected` is drawn in
/// the selected role.
pub(super) fn render_menu_dialog(
    frame: &mut Frame,
    lines: &[String],
    selected: usize,
    width: u16,
    height: u16,
    theme: &Theme,
    mode: ColorMode,
) {
    let hints = ModalHints {
        selected: Some(selected),
        ..ModalHints::default()
    };
    draw_dialog(frame, lines, lines, width, height, theme, mode, &hints);
}

/// Like [`render_overlay_dialog`], for a report that can be taller than the
/// frame: shows the window starting at `scroll` and a last row saying which
/// lines and how to move (F-030-STA-02).
pub(super) fn render_scrolling_dialog(
    frame: &mut Frame,
    lines: &[String],
    width: u16,
    height: u16,
    scroll: usize,
    theme: &Theme,
    mode: ColorMode,
) {
    if lines.is_empty() || height < 3 || width < 10 {
        return;
    }
    let capacity = (height as usize).saturating_sub(2);
    let (start, end, hint) = overlay_window(lines.len(), capacity, scroll);
    let mut shown: Vec<String> = lines[start..end].to_vec();
    let mut basis: Vec<String> = lines.to_vec();
    if hint {
        let line = format!(
            "[{}-{} of {}: Up Down PgUp PgDn, Esc closes]",
            start + 1,
            end,
            lines.len()
        );
        basis.push(line.clone());
        shown.push(line);
    }
    draw_dialog(
        frame,
        &shown,
        &basis,
        width,
        height,
        theme,
        mode,
        &ModalHints::default(),
    );
}

/// Whether an overlay can draw anything in a frame this size. Below it
/// `draw_dialog` paints nothing, so an overlay must not own the keyboard
/// there (AUD-SURFACE-04).
pub(super) fn overlay_fits(width: u16, height: u16) -> bool {
    height >= 3 && width >= 10
}

/// The palette needs the query line, the separator and at least one command row. Height only:
/// existing soft-wrap fixtures drive the palette at 3 columns, so width stays a residual.
pub(super) fn palette_fits(_width: u16, height: u16) -> bool {
    height >= 5
}

/// Boxed overlays put the decorative border on row 0 and the title on row 1.
fn boxed_dialog_title_row(shown: &[String]) -> Option<usize> {
    if shown
        .first()
        .is_some_and(|line| line.starts_with('╔') || line.starts_with('┌'))
    {
        Some(1)
    } else {
        None
    }
}

fn effective_title_row(shown: &[String], title_row: Option<usize>) -> Option<usize> {
    title_row.or_else(|| boxed_dialog_title_row(shown))
}

/// The shared drawing: the box is as wide as the widest of `basis`, so a
/// scrolled report keeps its width, and no wider than the frame leaves room for.
#[allow(clippy::too_many_arguments)]
fn draw_dialog(
    frame: &mut Frame,
    shown: &[String],
    basis: &[String],
    width: u16,
    height: u16,
    theme: &Theme,
    mode: ColorMode,
    hints: &ModalHints,
) {
    if shown.is_empty() || !overlay_fits(width, height) {
        return;
    }
    let box_height = shown.len().min((height as usize).saturating_sub(2));
    let box_width = basis
        .iter()
        .map(|line| text_columns(line))
        .max()
        .unwrap_or(0)
        .min((width as usize).saturating_sub(4))
        .max(20);
    let start_row = (height as usize).saturating_sub(box_height) / 2;
    let start_col = (width as usize).saturating_sub(box_width) / 2;
    let title_row_idx = effective_title_row(shown, hints.title_row);
    let hints = ModalHints {
        title_row: title_row_idx,
        ..hints.clone()
    };
    let classes = classify_modal_lines(shown, &hints);

    for (r_idx, line) in shown.iter().take(box_height).enumerate() {
        #[allow(clippy::cast_possible_truncation)]
        let screen_r = (start_row + r_idx) as u16;

        // Pad the entire row with overlay blank cells before painting clusters
        let pad_style = modal_style(theme, mode, classes[r_idx].pad);
        for col in 0..box_width {
            #[allow(clippy::cast_possible_truncation)]
            let screen_c = (start_col + col) as u16;
            let _ = frame.set_overlay_cell(
                CellPosition {
                    row: screen_r,
                    col: screen_c,
                },
                overlay_cell(" ", 1, pad_style),
            );
        }

        let mut used = 0usize;
        // The gradient runs over the visible glyphs of its role (not the box
        // glyphs or padding), so a title goes from pink to purple within itself.
        let roles = &classes[r_idx].roles;
        let palette_header = hints.palette && r_idx == 0;
        let title_span = gradient_span(line, roles, ModalRole::Title, box_width, palette_header);
        let top_span = gradient_span(line, roles, ModalRole::BorderTop, box_width, false);
        for (offset, cluster, columns) in display_clusters(line) {
            if used + usize::from(columns) > box_width {
                break;
            }
            #[allow(clippy::cast_possible_truncation)]
            let screen_c = (start_col + used) as u16;
            let role = classes[r_idx]
                .roles
                .get(offset)
                .copied()
                .unwrap_or(ModalRole::Body);
            let (from, run) = if role == ModalRole::BorderTop {
                top_span
            } else {
                title_span
            };
            let column = u16::try_from(used).unwrap_or(u16::MAX).saturating_sub(from);
            let lead = overlay_cell(
                cluster,
                columns,
                modal_cell_style(theme, mode, role, column, run),
            );
            let _ = frame.set_overlay_cell(
                CellPosition {
                    row: screen_r,
                    col: screen_c,
                },
                lead.clone(),
            );
            if columns == 2 {
                let mut tail = continuation_cell();
                tail.fg = lead.fg;
                tail.bg = lead.bg;
                tail.modifiers = lead.modifiers;
                let _ = frame.set_overlay_cell(
                    CellPosition {
                        row: screen_r,
                        col: screen_c + 1,
                    },
                    tail,
                );
            }
            used += usize::from(columns);
        }
    }
}

/// Paints a line as its literal clusters, scrolled left by `hscroll` columns,
/// offset horizontally by `col_offset` columns.
pub(super) fn paint_raw_line_at(
    frame: &mut Frame,
    line: &str,
    row: u16,
    width: u16,
    col_offset: u16,
    hscroll: usize,
) {
    let mut column = 0usize;
    let offset = usize::from(col_offset);
    for (_, cluster, columns) in display_clusters(line) {
        let next = column + usize::from(columns);
        if next <= hscroll {
            column = next;
            continue;
        }
        let screen = column.saturating_sub(hscroll);
        if screen >= usize::from(width) {
            break;
        }
        let cell = if column < hscroll || screen + usize::from(columns) > usize::from(width) {
            Cell::blank()
        } else {
            Cell::source(cluster, columns)
        };
        #[allow(clippy::cast_possible_truncation)]
        let col = (offset + screen) as u16;
        let _ = frame.set_cell(CellPosition { row, col }, cell);
        if columns == 2 && column >= hscroll && screen + 1 < usize::from(width) {
            let _ = frame.set_cell(CellPosition { row, col: col + 1 }, continuation_cell());
        }
        column = next;
    }
}

/// Paints a line as its literal clusters, scrolled left by `hscroll` columns.
///
/// The raw view has no projection, so there are no markers to hide and no
/// blocks to draw: what the rope holds is what the reader asked to see. A wide
/// cluster the left edge cuts, or the right edge would cut, is a blank cell.
pub(super) fn paint_raw_line(frame: &mut Frame, line: &str, row: u16, width: u16, hscroll: usize) {
    paint_raw_line_at(frame, line, row, width, 0, hscroll);
}

/// Paints a reflowed visual line with selection highlighting spanning wrapped lines.
#[allow(clippy::too_many_arguments, clippy::similar_names)]
pub(super) fn paint_soft_wrap_line(
    frame: &mut Frame,
    line: &str,
    source_col_start: usize,
    source_line_idx: usize,
    row: u16,
    width: u16,
    col_offset: u16,
    hscroll: usize,
    selection: Option<((usize, usize), (usize, usize))>,
    is_last_chunk: bool,
    theme: &Theme,
    mode: ColorMode,
) {
    let mut column = 0usize;
    let offset = usize::from(col_offset);

    let sel_range = selection.and_then(|((first_l, first_c), (last_l, last_c))| {
        if source_line_idx < first_l || source_line_idx > last_l {
            None
        } else {
            let start = if source_line_idx == first_l {
                first_c
            } else {
                0
            };
            let end = if source_line_idx == last_l {
                last_c
            } else {
                usize::MAX
            };
            Some((start, end, source_line_idx < last_l))
        }
    });

    let sel_fg = editxr_core::theme::rgb_to_color(theme.selection_fg, mode);
    let sel_bg = editxr_core::theme::rgb_to_color(theme.selection_bg, mode);

    for (byte_offset, cluster, columns) in display_clusters(line) {
        let next = column + usize::from(columns);
        if next <= hscroll {
            column = next;
            continue;
        }
        let screen = column.saturating_sub(hscroll);
        if screen >= usize::from(width) {
            break;
        }
        let cluster_start = source_col_start + byte_offset;
        let cluster_end = cluster_start + cluster.len();
        let is_selected =
            sel_range.is_some_and(|(s_lo, s_hi, _)| cluster_start < s_hi && cluster_end > s_lo);

        let mut cell = if column < hscroll || screen + usize::from(columns) > usize::from(width) {
            Cell::blank()
        } else {
            Cell::source(cluster, columns)
        };
        if is_selected {
            cell.fg = sel_fg;
            cell.bg = sel_bg;
        }

        #[allow(clippy::cast_possible_truncation)]
        let col = (offset + screen) as u16;
        let _ = frame.set_cell(CellPosition { row, col }, cell);
        if columns == 2 && column >= hscroll && screen + 1 < usize::from(width) {
            let mut cont_cell = continuation_cell();
            if is_selected {
                cont_cell.fg = sel_fg;
                cont_cell.bg = sel_bg;
            }
            let _ = frame.set_cell(CellPosition { row, col: col + 1 }, cont_cell);
        }
        column = next;
    }

    if let Some((_, _, true)) = sel_range {
        if is_last_chunk && column >= hscroll && column - hscroll < usize::from(width) {
            let mut tail_cell = Cell::blank();
            tail_cell.fg = sel_fg;
            tail_cell.bg = sel_bg;
            #[allow(clippy::cast_possible_truncation)]
            let col = (offset + column - hscroll) as u16;
            let _ = frame.set_cell(CellPosition { row, col }, tail_cell);
        }
    }
}

impl EditorApp {
    /// Scrolls the body sideways so the caret is on screen (F-005-STA-02).
    ///
    /// Run after the projection is fresh and before any row is painted, from
    /// the same glyph run the caret is drawn from. An image block under the
    /// caret has no caret column of its own and counts as column 0.
    pub(super) fn follow_caret_horizontal(&mut self, width: u16) {
        let gutter_width = if self.gutter_visible(width) {
            self.gutter_width()
        } else {
            0
        };
        let text_width = usize::from(width)
            .saturating_sub(usize::from(gutter_width))
            .max(1);
        let on_block = !self.raw_view
            && self.caret_focus != Some(self.cursor_row)
            && self.projection_ref().is_some_and(|projection| {
                matches!(
                    projection.kind(self.cursor_row),
                    editxr_core::markdown_projection::LineKind::Image { .. }
                )
            });
        let caret = if on_block {
            0
        } else {
            self.caret_column(self.projection_ref())
        };
        let wide_raw_caret = self.raw_view && text_width >= 2 && {
            let line = self
                .editor_state
                .document
                .rope()
                .line_to_string(self.cursor_row)
                .unwrap_or_default();
            cluster_width_at_byte(line.trim_end_matches(&['\r', '\n'][..]), self.cursor_col) == 2
        };
        if wide_raw_caret {
            let current = self.view_offsets.hscroll;
            if caret < current {
                self.view_offsets.hscroll = caret;
            } else if caret.saturating_add(2) > current.saturating_add(text_width) {
                self.view_offsets.hscroll = caret.saturating_add(2).saturating_sub(text_width);
            }
        } else {
            self.view_offsets.hscroll =
                follow_hscroll(self.view_offsets.hscroll, caret, text_width);
        }
    }

    /// The selection as two ordered `(line, byte)` points, or `None` when
    /// there is no anchor or it sits on the caret.
    pub(super) fn selection_span(&self) -> Option<((usize, usize), (usize, usize))> {
        let anchor = (self.selection_anchor_row?, self.selection_anchor_col?);
        let caret = (self.cursor_row, self.cursor_col);
        if anchor == caret || anchor.0 >= self.line_count() {
            return None;
        }
        Some(if anchor < caret {
            (anchor, caret)
        } else {
            (caret, anchor)
        })
    }

    /// Marks the glyphs of line `line_idx` that the selection covers, in
    /// reverse video (F-006-STA-02).
    ///
    /// A glyph is covered when the bytes it stands for overlap the selected
    /// byte range of the line. A continuation glyph (0 columns) follows its
    /// wide glyph, so a selected CJK character is highlighted in both of its
    /// columns. When the selection goes on past the end of the line, one
    /// selected blank cell stands for the line break, so a selected empty line
    /// still shows.
    pub(super) fn paint_selection(
        &self,
        line_idx: usize,
        line_len: usize,
        glyphs: &mut Vec<ProjectedGlyph>,
        theme: &Theme,
        mode: ColorMode,
    ) {
        let Some(((first_line, first_col), (last_line, last_col))) = self.selection_span() else {
            return;
        };
        if line_idx < first_line || line_idx > last_line {
            return;
        }
        let lo = if line_idx == first_line { first_col } else { 0 };
        let hi = if line_idx == last_line {
            last_col
        } else {
            usize::MAX
        };
        let mut previous = false;
        for glyph in glyphs.iter_mut() {
            let covered = if glyph.columns == 0 {
                previous
            } else {
                glyph.source_col < hi && glyph.source_col + glyph.source_len.max(1) > lo
            };
            if covered {
                theme::apply_selection_style(glyph, theme, mode);
            }
            previous = covered;
        }
        if line_idx < last_line {
            let mut tail = ProjectedGlyph {
                ch: ' ',
                source_col: line_len,
                source_len: 0,
                fg: Color::Default,
                bg: Color::Default,
                modifiers: Modifiers::default(),
                tail: None,
                columns: 1,
            };
            theme::apply_selection_style(&mut tail, theme, mode);
            glyphs.push(tail);
        }
    }

    /// Highlights the Find needle on the caret line (F-058 S2 / Malibu accent).
    pub(super) fn paint_find_match(
        &self,
        line: &str,
        line_idx: usize,
        glyphs: &mut [ProjectedGlyph],
        theme: &Theme,
        mode: ColorMode,
    ) {
        let Some(query) = self.find_query.as_ref() else {
            return;
        };
        if query.is_empty() || line_idx != self.cursor_row {
            return;
        }
        let lo = self.cursor_col;
        let hi = lo.saturating_add(query.len());
        if hi > line.len() || !line.is_char_boundary(lo) || !line.is_char_boundary(hi) {
            return;
        }
        if &line[lo..hi] != query.as_str() {
            return;
        }
        let mut previous = false;
        for glyph in glyphs.iter_mut() {
            let covered = if glyph.columns == 0 {
                previous
            } else {
                let start = glyph.source_col;
                let end = start.saturating_add(glyph.source_len.max(1));
                start < hi && end > lo
            };
            if covered {
                theme::apply_find_match_style(glyph, theme, mode);
            }
            if glyph.columns != 0 {
                previous = covered;
            }
        }
    }

    /// The glyphs of a line as the row paints them: the selection marked, then
    /// the first `hscroll` columns scrolled off (F-006-STA-02, F-005-STA-02).
    ///
    /// A glyph's index in the run is its screen column, so scrolling is
    /// dropping that many glyphs. When the cut falls between a wide glyph and
    /// its continuation, the continuation becomes a blank of its own style,
    /// so no half of a wide cluster is drawn.
    pub(super) fn visible_glyphs(
        &self,
        line: &str,
        line_idx: usize,
        line_len: usize,
        mut glyphs: Vec<ProjectedGlyph>,
        theme: &Theme,
        mode: ColorMode,
    ) -> Vec<ProjectedGlyph> {
        self.paint_selection(line_idx, line_len, &mut glyphs, theme, mode);
        self.paint_find_match(line, line_idx, &mut glyphs, theme, mode);
        let skip = self.view_offsets.hscroll.min(glyphs.len());
        if skip == 0 {
            return glyphs;
        }
        glyphs.drain(..skip);
        if let Some(first) = glyphs.first_mut() {
            if first.columns == 0 {
                first.columns = 1;
            }
        }
        glyphs
    }

    /// Moves the doctor or audit report by `key` when it is taller than its
    /// box. Up and Down move a line, `PgUp` and `PgDn` a window, Home and End the
    /// ends. Any other key does nothing; Esc is the caller's.
    pub(super) fn scroll_overlay(&mut self, key: &str, total: usize) {
        let capacity = usize::from(self.viewport.1).saturating_sub(2);
        if total <= capacity {
            self.view_offsets.overlay_scroll = 0;
            return;
        }
        let rows = capacity.saturating_sub(1).max(1);
        let last = total - rows;
        let at = self.view_offsets.overlay_scroll.min(last);
        let report_owner = self.doctor_report.is_some()
            || self.audit_report.is_some()
            || self.proposal_review.is_some();
        self.view_offsets.overlay_scroll = match key {
            "down" => (at + 1).min(last),
            "j" if report_owner => (at + 1).min(last),
            "up" => at.saturating_sub(1),
            "k" if report_owner => at.saturating_sub(1),
            "page-down" | "pagedown" => (at + rows).min(last),
            "page-up" | "pageup" => at.saturating_sub(rows),
            "home" | "ctrl+home" => 0,
            "end" | "ctrl+end" => last,
            _ => at,
        };
    }
}

/// The text of a consent-preview row: `content` between the borders, padded
/// with spaces to `inner` screen columns.
pub(super) fn boxed_row(content: &str, inner: usize) -> String {
    format!("║  {}  ║", fit_columns(content, inner))
}

#[cfg(test)]
#[path = "report_overlay_ctrl_home_end_tests.rs"]
mod report_overlay_ctrl_home_end_tests;

#[cfg(test)]
#[path = "report_overlay_j_k_tests.rs"]
mod report_overlay_j_k_tests;
