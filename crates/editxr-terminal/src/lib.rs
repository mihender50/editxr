//! `editxr-terminal`
//!
//! The disposable terminal edge of editxr: lifecycle restoration, input
//! normalization, and rendering of an already-projected [`editxr_core::Frame`].
//!
//! This crate does not parse Markdown or mutate the document. It translates OS
//! events into core input values and paints frame values with typed terminal commands
//! (spec sections 12-13). [`TerminalSession`] owns the state required by INV-012
//! and attempts restoration on explicit shutdown, partial setup failure, and
//! drop.

pub mod graphics;
mod input;
mod lifecycle;
mod render;
pub mod text_sizing;
mod zero_width_table;

#[cfg(test)]
mod tests;

pub use input::{decode_event, poll_input, read_input};
pub use lifecycle::TerminalSession;
pub use render::{
    apply_line_numbers, render_frame, styled_prompt, CrosstermRenderer, FramePainter, FrameRenderer,
};
pub use text_sizing::{
    format_heading_osc66, format_osc66, is_forbidden_osc66_char, probe_query, sanitize_osc66_text,
    sanitize_osc66_text_bounded, ScaledLine, MAX_OSC66_SEQUENCE_BYTES, MAX_TEXT_PAYLOAD_BYTES,
};

/// Current terminal dimensions as `(columns, rows)`.
///
/// # Errors
///
/// Returns an I/O error if crossterm fails to query the terminal size.
pub fn terminal_size() -> std::io::Result<(u16, u16)> {
    crossterm::terminal::size()
}

/// One terminal cell's size in pixels as `(width, height)`, from the window
/// size ioctl, or `None` when the terminal reports none.
///
/// Many terminals leave the pixel fields of the window size at zero, and zero
/// is "not reported", not "a zero-sized cell". Each axis is checked alone. No
/// query is written to the terminal, so there is no reply to wait for.
#[must_use]
pub fn cell_pixel_size() -> Option<(u16, u16)> {
    let size = crossterm::terminal::window_size().ok()?;
    cell_pixels_from_window(size.columns, size.rows, size.width, size.height)
}

/// The per-cell pixel size of a window `columns` x `rows` cells and
/// `width` x `height` pixels, if both axes are reported.
#[must_use]
pub fn cell_pixels_from_window(
    columns: u16,
    rows: u16,
    width: u16,
    height: u16,
) -> Option<(u16, u16)> {
    let cell_w = width.checked_div(columns)?;
    let cell_h = height.checked_div(rows)?;
    (cell_w > 0 && cell_h > 0).then_some((cell_w, cell_h))
}

/// Crate name, exposed so the workspace smoke test can confirm linkage.
pub const CRATE_NAME: &str = "editxr-terminal";
