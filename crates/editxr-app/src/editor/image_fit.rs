//! Fit an inline image that carries no `cells` to its pixel size (editxr #1246).
//!
//! The Markdown scan is pure text, so a bare reference leaves it with the
//! documented 40x4 default and an image drawn into that box is squashed. Once
//! the terminal has confirmed graphics, this pass walks the image lines of a
//! fresh projection and replaces each bare reference's footprint with the box
//! [`editxr_core::image_ref::fit_cells`] computes from the file's pixel size,
//! the terminal's cell pixel size and the room the viewport leaves.
//!
//! * **Only an image that will really be drawn is fitted**: graphics confirmed,
//!   a readable PNG header. Everything else keeps the default placeholder, so
//!   no placeholder golden moves.
//! * **An explicit `{width=.. height=..}` is never touched** (IMF1-05).
//! * **Cell pixel size** comes from the window size ioctl (`TIOCGWINSZ`). A
//!   terminal that reports none (zero pixel fields) gets the 8x16 fallback
//!   ([`FALLBACK_CELL_PIXELS`]). No query goes to the terminal, so nothing can
//!   wait on an answer that never comes. This is the deliberate reading of
//!   IMF1-03: crossterm 0.29 has no decoder for the `CSI 16t` reply, which would
//!   arrive as keystrokes (see `graphics_reply`).
//! * **Stale state**: the fit depends on the viewport, the cell size, the
//!   graphics capability and each bare image's file identity. All of them are in
//!   [`ImageFit`], and a change to any rebuilds the projection.

use editxr_core::image_ref::{
    effective_cells, fit_cells, parse_image_line, ImageFormat, ImageRef, PixelSize,
    FALLBACK_CELL_PIXELS, MAX_FIT_ROWS,
};
use editxr_core::markdown_projection::{LineKind, MarkdownProjection};

use super::{EditorApp, ImageHeaderIdentity};

/// What a projection's image footprints were fitted for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ImageFit {
    /// Text columns available to a block (viewport minus the gutter).
    pub(super) max_cols: u16,
    /// The row bound: [`MAX_FIT_ROWS`] or what the viewport leaves, if less.
    pub(super) max_rows: u16,
    /// One cell's size in pixels.
    pub(super) cell_pixels: (u16, u16),
    /// Each bare image the pass looked at and the file identity it saw
    /// (`None`: no regular file). A file that appears, changes or goes
    /// invalidates the fit, so an image generated after the document was
    /// opened is fitted when it lands.
    pub(super) inputs: Vec<(std::path::PathBuf, Option<ImageHeaderIdentity>)>,
}

/// Files remembered as already announced (see `image_fit_noticed`).
/// One image scaled below its natural size: its file, the file identity the fit
/// was made for, and the status text that says so.
type FitNotice = (std::path::PathBuf, ImageHeaderIdentity, String);

const IMAGE_FIT_NOTICE_CAP: usize = 64;

/// The cell size the terminal reports, or the fallback when it reports none.
/// A terminal that gives one axis and not the other gets the fallback for both:
/// half a size would break the aspect it exists to keep.
fn terminal_cell_pixels() -> (u16, u16) {
    editxr_terminal::cell_pixel_size().unwrap_or(FALLBACK_CELL_PIXELS)
}

impl EditorApp {
    /// The limits a projection built now is fitted to, or `None` when images
    /// are not drawn (no confirmed graphics) and nothing is fitted.
    pub(super) fn image_fit_limits(&mut self) -> Option<(u16, u16, (u16, u16))> {
        if self.graphics.capability() != crate::graphics_reply::GraphicsCapability::Supported {
            return None;
        }
        let cell_pixels = *self.cell_pixels.get_or_insert_with(terminal_cell_pixels);
        let max_cols = self.viewport.0.saturating_sub(self.gutter_width());
        // The last row is the status row.
        let max_rows = MAX_FIT_ROWS.min(self.viewport.1.saturating_sub(1));
        Some((max_cols, max_rows, cell_pixels))
    }

    /// A resize may come with a different cell size (a font change, a move to
    /// another display): read it again on next use.
    pub(super) fn forget_cell_pixels(&mut self) {
        self.cell_pixels = None;
    }

    /// Whether the cached projection's fit no longer matches what a rebuild
    /// would compute: the limits moved, or a looked-at file changed.
    pub(super) fn image_fit_is_stale(&mut self) -> bool {
        let limits = self.image_fit_limits();
        match (&self.image_fit, limits) {
            (None, None) => false,
            (Some(fit), Some((cols, rows, cell))) => {
                fit.max_cols != cols
                    || fit.max_rows != rows
                    || fit.cell_pixels != cell
                    || fit
                        .inputs
                        .iter()
                        .any(|(path, seen)| editxr_core::image_ref::header_identity(path) != *seen)
            }
            _ => true,
        }
    }

    /// Remember what the projection just built was fitted for, and announce
    /// each image scaled below its natural size once per file version.
    pub(super) fn record_image_fit(&mut self, fitted: Option<(ImageFit, Vec<FitNotice>)>) {
        let Some((fit, notices)) = fitted else {
            self.image_fit = None;
            return;
        };
        self.image_fit = Some(fit);
        for (path, identity, message) in notices {
            if self
                .image_fit_noticed
                .iter()
                .any(|(seen_path, seen)| *seen_path == path && *seen == identity)
            {
                continue;
            }
            if self.image_fit_noticed.len() >= IMAGE_FIT_NOTICE_CAP {
                self.image_fit_noticed.clear();
            }
            self.image_fit_noticed.push((path, identity));
            self.notification = Some(message);
        }
    }

    /// The footprint the block at `line` is drawn at: the author's cells when
    /// the reference has them (they are the text, and the projection may lag a
    /// keystroke behind), else what the projection holds (the fitted box), else
    /// the documented default.
    /// Resize and the status tag start from this, not from the default, so the
    /// first Alt+arrow on a fitted image moves it one cell from what is on screen.
    pub(super) fn image_footprint(&self, line: usize, reference: &ImageRef) -> (u16, u16) {
        if let Some(cells) = reference.cells {
            return cells;
        }
        match self
            .projection_ref()
            .map(|projection| projection.kind(line))
        {
            Some(LineKind::Image { width, height }) => (width, height),
            _ => effective_cells(reference),
        }
    }

    /// The path a reference's `src` names, next to the open document.
    fn image_source_path(&self, src: &str) -> Option<std::path::PathBuf> {
        Some(self.session.path_opt()?.parent()?.join(src))
    }

    /// Fit every bare, readable PNG reference in `projection`. Returns what the
    /// fit depends on, and the one-line notices for images scaled below their
    /// natural size.
    pub(super) fn fit_image_footprints(
        &self,
        projection: &mut MarkdownProjection,
        limits: (u16, u16, (u16, u16)),
    ) -> (
        ImageFit,
        Vec<(std::path::PathBuf, ImageHeaderIdentity, String)>,
    ) {
        let (max_cols, max_rows, cell_pixels) = limits;
        let mut fit = ImageFit {
            max_cols,
            max_rows,
            cell_pixels,
            inputs: Vec::new(),
        };
        let mut notices = Vec::new();
        let rope = self.editor_state.document.rope();
        for index in 0..projection.len() {
            if !matches!(projection.kind(index), LineKind::Image { .. }) {
                continue;
            }
            let Some(raw) = rope.line_to_string(index) else {
                continue;
            };
            let Some(parsed) = parse_image_line(raw.trim_end_matches(&['\r', '\n'][..])) else {
                continue;
            };
            if parsed.cells.is_some() {
                continue; // IMF1-05: the author's cells stand.
            }
            let Some(path) = self.image_source_path(&parsed.src) else {
                continue;
            };
            let identity = editxr_core::image_ref::header_identity(&path);
            fit.inputs.push((path.clone(), identity));
            let Some(identity) = identity else {
                continue;
            };
            let (size, format) = self.cached_header(&path);
            let (PixelSize::Known(width, height), ImageFormat::Png) = (size, format) else {
                continue;
            };
            let Some(fitted) = fit_cells((width, height), cell_pixels, max_cols, max_rows) else {
                continue;
            };
            projection.set_image_footprint(index, fitted.cells.0, fitted.cells.1);
            if fitted.scaled_down {
                let name = path
                    .file_name()
                    .map_or_else(|| parsed.src.clone(), |n| n.to_string_lossy().into_owned());
                notices.push((
                    path,
                    identity,
                    format!(
                        "Image fitted: {name} {width}x{height} px shown at {}x{} cells",
                        fitted.cells.0, fitted.cells.1
                    ),
                ));
            }
        }
        (fit, notices)
    }
}
