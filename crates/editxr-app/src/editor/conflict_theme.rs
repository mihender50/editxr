//! Conflict modal renderer: a bordered box whose rows take their colours from
//! the shared prompt roles in `editxr_core::modal_theme` (#470).
use super::{Cell, CellPosition, Frame};
use editxr_core::markdown_projection::{display_clusters, text_columns};
use editxr_core::modal_theme::{
    classify_modal_lines, gradient_span, modal_cell_style, modal_style, ModalHints, ModalRole,
    ModalStyle,
};
use editxr_core::theme::{ColorMode, Theme};

pub(super) fn render(
    frame: &mut Frame,
    lines: &[String],
    size: (u16, u16),
    scroll: usize,
    theme: &Theme,
    mode: ColorMode,
    destructive_keys: Option<Vec<String>>,
) {
    let (width, height) = size;
    if width < 10 || height < 5 || lines.is_empty() {
        return;
    }
    let hints = ModalHints {
        title_row: Some(0),
        destructive_keys,
        ..ModalHints::default()
    };
    let classes = classify_modal_lines(lines, &hints);
    let edge_style = modal_style(theme, mode, ModalRole::Border);
    let cols = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
    let capacity = usize::from(height) - 4;
    let start = scroll.min(lines.len().saturating_sub(capacity));
    let shown = &lines[start..(start + capacity).min(lines.len())];
    let inner = lines
        .iter()
        .map(|line| text_columns(line))
        .max()
        .unwrap_or(0)
        .min(usize::from(width) - 6);
    let left = (usize::from(width) - inner - 2) / 2;
    let top = (usize::from(height) - shown.len() - 2) / 2;
    for row in 0..shown.len() + 2 {
        let class = row
            .checked_sub(1)
            .and_then(|i| classes.get(start + i))
            .filter(|_| row <= shown.len());
        let pad = modal_style(theme, mode, class.map_or(ModalRole::Body, |c| c.pad));
        for col in 0..inner + 2 {
            let edge = row == 0 || row == shown.len() + 1 || col == 0 || col == inner + 1;
            let glyph = match (row, col) {
                (0, 0) => "┌",
                (0, c) if c == inner + 1 => "┐",
                (r, 0) if r == shown.len() + 1 => "└",
                (r, c) if r == shown.len() + 1 && c == inner + 1 => "┘",
                (_, 0) => "│",
                (_, c) if c == inner + 1 => "│",
                _ if edge => "─",
                _ => " ",
            };
            let style = if row == 0 {
                // The top edge runs the pink-to-purple gradient (#490).
                modal_cell_style(
                    theme,
                    mode,
                    ModalRole::BorderTop,
                    cols(col),
                    cols(inner + 2),
                )
            } else if edge {
                edge_style
            } else {
                pad
            };
            paint(frame, (top + row, left + col), glyph, 1, style);
        }
        let Some(class) = class else { continue };
        let mut used = 0;
        let (from, run) = gradient_span(
            &shown[row - 1],
            &class.roles,
            ModalRole::Title,
            inner,
            false,
        );
        for (offset, glyph, columns) in display_clusters(&shown[row - 1]) {
            if used + usize::from(columns) > inner {
                break;
            }
            let role = class.roles.get(offset).copied().unwrap_or(ModalRole::Body);
            let style = modal_cell_style(theme, mode, role, cols(used).saturating_sub(from), run);
            paint(frame, (top + row, left + 1 + used), glyph, columns, style);
            if columns == 2 {
                paint(frame, (top + row, left + 2 + used), " ", 0, style);
            }
            used += usize::from(columns);
        }
    }
}

fn paint(frame: &mut Frame, position: (usize, usize), glyph: &str, width: u8, style: ModalStyle) {
    let mut cell = Cell::source(glyph, width);
    cell.fg = style.fg;
    cell.bg = style.bg;
    cell.modifiers = style.modifiers;
    #[allow(clippy::cast_possible_truncation)]
    let _ = frame.set_overlay_cell(
        CellPosition {
            row: position.0 as u16,
            col: position.1 as u16,
        },
        cell,
    );
}
