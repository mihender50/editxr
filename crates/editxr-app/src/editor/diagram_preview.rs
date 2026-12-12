//! Editor wiring for F-012 diagram preview (issue #404): schedule bounded renders
//! and paint completed previews without blocking the input loop.
//!
//! # Row reservation (issue #493)
//!
//! A drawn flowchart no longer paints over the fence's own source rows. While the caret is
//! OUTSIDE the fence and the drawing fits the limits, the driver asks the projection to
//! reserve as many virtual rows after the CLOSING fence line as the drawing is tall (the way
//! an image block reserves its height), and the drawing is painted there; the fence source
//! stays visible and the document text is never changed. Decisions:
//!
//! * Caret inside the fence (opener through closer): the preview is HIDDEN, not collapsed.
//!   The controller already drops its state on focus (F-012-EVT-02), the reservation goes to
//!   zero, and the plain source is all there is to edit; it re-renders when the caret leaves.
//! * The virtual rows own no caret position. Up/Down move by source line so they skip them; a
//!   mouse press or drag end on them resolves to the closing fence line (the line they belong
//!   to), which focuses the fence and so collapses the preview. Selection and scroll offsets
//!   count source lines; row arithmetic counts the reserved rows through
//!   `MarkdownProjection::screen_rows`.
//! * A drawing that does not fit (over 120 x 60 cells, wider than the view, unsupported
//!   syntax) reserves nothing and keeps the #491 behaviour: compact chain plus a hint inside the
//!   fence rows. Word wrap is not involved.

use std::cell::Cell as StdCell;
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;

use editxr_core::theme::{rgb_to_color, ColorMode, Theme};
use editxr_core::{Cell, CellPosition, CellTarget, Frame};
use editxr_diagram::flowchart::{char_width, is_unsafe_char, scrub, CellRole};
use editxr_diagram::preview::{render_mermaid_view, DiagramConfig, MermaidView, PreviewState};
use editxr_document::BufferRevision;

use crate::diagram_controller::{
    DiagramController, RenderedPreviewInstall, ScreenRect, TrackedFence,
};
use crate::diagram_scheduler::{
    DiagramRenderCompletion, DiagramRenderJobId, DiagramRenderScheduler,
};

/// When set to `1`, the editor does not enable diagram preview (witness negative control).
fn wiring_enabled() -> bool {
    std::env::var("EDITXR_DISABLE_DIAGRAM_PREVIEW")
        .ok()
        .as_deref()
        != Some("1")
}

#[derive(Debug, Clone)]
struct FenceSpan {
    fence: TrackedFence,
    body_start_line: usize,
    body_end_line: usize,
    source: String,
}

/// Placement information for a rendered diagram preview image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagramImagePlacement {
    /// File path to the rendered image.
    pub path: PathBuf,
    /// Top-left cell position on screen.
    pub top_left: CellPosition,
    /// Height in terminal rows.
    pub rows: u16,
    /// Width in terminal columns.
    pub cols: u16,
}

#[derive(Debug)]
pub struct DiagramPreviewDriver {
    controller: DiagramController,
    scheduler: DiagramRenderScheduler,
    active: Option<FenceSpan>,
    body_screen_rows: RefCell<Vec<u16>>,
    /// Screen row the closing fence line was drawn at this frame (the drawing starts below it).
    closing_row: StdCell<Option<u16>>,
    /// The drawing painted in the reserved rows. It is STICKY: it survives the revisions that
    /// retire the controller's installed view (every keystroke) until a new render result
    /// replaces it or the fence goes, so the rows below never jump while a re-render is pending.
    drawing: Option<Arc<MermaidView>>,
    /// What `drawing` was computed from: `(source, columns, text rows)`.
    drawing_key: Option<(String, u16, u16)>,
    /// `(closing fence line, drawing rows, revision it is valid for)`.
    reserved: Option<(usize, usize, BufferRevision)>,
    seen_generation: u64,
    painted_rect: Option<ScreenRect>,
    last_submit_key: Option<(BufferRevision, usize, String)>,
    tracked_fence_key: Option<(u64, BufferRevision)>,
    pending_completion: Option<DiagramRenderCompletion>,
    active_job_id: Option<DiagramRenderJobId>,
    has_active_image: StdCell<bool>,
    /// Last drawn flowchart for `(source, view width)`; `None` inside when it cannot be drawn.
    view_cache: RefCell<Option<ViewCacheEntry>>,
}

type ViewCacheEntry = (String, (u16, u16), Option<MermaidView>);

impl DiagramPreviewDriver {
    #[must_use]
    pub fn new() -> Self {
        Self {
            controller: DiagramController::new(),
            scheduler: DiagramRenderScheduler::new(),
            active: None,
            body_screen_rows: RefCell::new(Vec::new()),
            closing_row: StdCell::new(None),
            drawing: None,
            drawing_key: None,
            reserved: None,
            seen_generation: 0,
            painted_rect: None,
            last_submit_key: None,
            tracked_fence_key: None,
            pending_completion: None,
            active_job_id: None,
            has_active_image: StdCell::new(false),
            view_cache: RefCell::new(None),
        }
    }

    /// If preview is in `RenderedImage` state, returns image placement parameters.
    pub fn image_placement(&self) -> Option<DiagramImagePlacement> {
        let rect = self.painted_rect?;
        let PreviewState::RenderedImage { path, .. } = self.controller.latest_preview_state()?
        else {
            return None;
        };
        // The path lives in a directory the renderer could write: re-check it
        // at hand-off so a swapped-in symlink/non-PNG is never displayed.
        if editxr_diagram::preview::validate_rendered_image(path).is_err() {
            return None;
        }
        let rows = rect
            .end_row
            .saturating_sub(rect.start_row)
            .saturating_add(1);
        let cols = rect
            .end_col
            .saturating_sub(rect.start_col)
            .saturating_add(1);
        if rows == 0 || cols == 0 {
            return None;
        }
        self.has_active_image.set(true);
        Some(DiagramImagePlacement {
            path: path.clone(),
            top_left: CellPosition {
                row: rect.start_row,
                col: rect.start_col,
            },
            rows,
            cols,
        })
    }

    fn apply_completion(&mut self, completion: DiagramRenderCompletion, columns: u16) {
        let Some(mut install) = self.install_template(columns) else {
            self.pending_completion = Some(completion);
            return;
        };
        let rect = install.screen_rect;
        install.preview_state = completion.preview_state;
        self.controller
            .apply_async_render_completion(completion.result, install);
        if matches!(
            self.controller.latest_preview_state(),
            Some(
                PreviewState::Rendered(_)
                    | PreviewState::RenderedImage { .. }
                    | PreviewState::SourceWithHint { .. }
            )
        ) {
            self.painted_rect = Some(rect);
            self.pending_completion = None;
        }
    }

    /// Forget the rows recorded by the previous frame; called when a frame starts.
    pub fn begin_frame(&self) {
        self.body_screen_rows.borrow_mut().clear();
        self.closing_row.set(None);
    }

    /// Whether the diagram preview driver currently holds active fence, render, or painted state.
    #[must_use]
    pub fn has_active_state(&self) -> bool {
        self.controller.is_enabled()
            || self.controller.latest_preview_state().is_some()
            || self.active.is_some()
            || self.drawing.is_some()
            || self.reserved.is_some()
            || self.painted_rect.is_some()
            || self.pending_completion.is_some()
            || self.active_job_id.is_some()
            || self.scheduler.has_in_flight()
    }

    /// `(closing fence line, rows)` to reserve in the projection, if a drawing is installed.
    #[cfg(test)]
    #[must_use]
    pub fn reserved_rows(&self) -> Option<(usize, usize)> {
        self.reserved.map(|(line, rows, _)| (line, rows))
    }

    /// The reservation, only while it was computed for `revision`: after an edit the cached
    /// line index may name a different source line until the next poll recomputes it.
    #[must_use]
    pub fn reserved_rows_at(&self, revision: BufferRevision) -> Option<(usize, usize)> {
        self.reserved
            .filter(|(_, _, at)| *at == revision)
            .map(|(line, rows, _)| (line, rows))
    }

    /// Test hook: replace the sticky drawing with blank text of the same height.
    #[cfg(test)]
    pub(super) fn blank_drawing_for_test(&mut self) {
        if let Some(drawing) = &self.drawing {
            let text = "\n".repeat(drawing.text.lines().count());
            self.drawing = Some(Arc::new(MermaidView { text, roles: None }));
        }
    }

    pub fn record_body_row(&self, doc_line_idx: usize, screen_row: u16) {
        let Some(span) = &self.active else {
            return;
        };
        if doc_line_idx == span.body_end_line {
            self.closing_row.set(Some(screen_row));
        }
        if doc_line_idx > span.body_start_line && doc_line_idx < span.body_end_line {
            self.body_screen_rows.borrow_mut().push(screen_row);
        }
    }

    pub fn poll(
        &mut self,
        revision: BufferRevision,
        doc_bytes_len: usize,
        columns: u16,
        rows: u16,
        caret_row: usize,
        lines: &[String],
    ) {
        self.poll_inner(revision, doc_bytes_len, columns, rows, caret_row, lines);
        self.update_drawing(revision, columns, rows);
    }

    /// Keep `drawing` / `reserved` in step with the controller (see the module note).
    fn update_drawing(&mut self, revision: BufferRevision, columns: u16, text_rows: u16) {
        let Some(span) = self.active.as_ref().filter(|_| wiring_enabled()) else {
            self.drawing = None;
            self.drawing_key = None;
            self.reserved = None;
            return;
        };
        if self.controller.is_focused() {
            self.drawing = None;
            self.drawing_key = None;
            self.reserved = None;
            return;
        }
        let rendered = matches!(
            self.controller.latest_preview_state(),
            Some(PreviewState::Rendered(_))
        );
        let key = (span.source.clone(), columns, text_rows);
        if rendered && self.drawing_key.as_ref() != Some(&key) {
            let view = render_mermaid_view(
                &span.source,
                usize::from(columns),
                usize::MAX,
                &DiagramConfig::default(),
            )
            .ok()
            .filter(|view| view.roles.is_some());
            // A drawing that would not fit the view even when scrolled to the fence cannot be
            // viewed (scroll counts source lines): do not reserve, fall back to the compact chain.
            let limit = usize::from(text_rows).saturating_sub(2);
            self.drawing = view
                .filter(|view| view.text.lines().count() <= limit)
                .map(Arc::new);
            self.drawing_key = Some(key);
        }
        self.reserved = self
            .drawing
            .as_ref()
            .map(|drawing| (span.body_end_line, drawing.text.lines().count(), revision))
            .filter(|(_, rows, _)| *rows > 0);
    }

    fn poll_inner(
        &mut self,
        revision: BufferRevision,
        doc_bytes_len: usize,
        columns: u16,
        rows: u16,
        caret_row: usize,
        lines: &[String],
    ) {
        self.has_active_image.set(false);
        if !wiring_enabled() {
            let _ = self.scheduler.drain_completions();
            self.controller.set_enabled(false);
            self.active = None;
            self.active_job_id = None;
            self.pending_completion = None;
            self.last_submit_key = None;
            self.tracked_fence_key = None;
            self.painted_rect = None;
            self.body_screen_rows.borrow_mut().clear();
            return;
        }

        let Some(span) = scan_first_mermaid_fence(lines, revision) else {
            let _ = self.scheduler.drain_completions();
            self.controller.set_enabled(false);
            self.active = None;
            self.active_job_id = None;
            self.pending_completion = None;
            self.last_submit_key = None;
            self.tracked_fence_key = None;
            self.painted_rect = None;
            self.body_screen_rows.borrow_mut().clear();
            return;
        };

        self.controller.set_enabled(true);
        self.controller.update_geometry(columns, rows);

        let caret_in_fence = {
            let start = span.fence.start_line.saturating_sub(1);
            let end = span.fence.end_line.saturating_sub(1);
            // The closing fence line keeps the drawing: it is drawn right below it, and a
            // click on the reserved rows lands there (#493).
            caret_row >= start && caret_row < end
        };
        self.controller.set_focus(caret_in_fence);

        // Focus changes and resizes retire the controller's resolution and installed view
        // (DCR02). Without a re-resolve the preview would never come back after the caret
        // leaves the fence, so treat a new generation like a new fence.
        let generation = self.controller.projection_generation();
        if self.seen_generation != generation {
            self.seen_generation = generation;
            self.tracked_fence_key = None;
        }

        let fence_key = (span.fence.block_id, span.fence.revision);
        if self.tracked_fence_key != Some(fence_key) {
            let _ = self.controller.resolve(span.fence, "", doc_bytes_len);
            self.tracked_fence_key = Some(fence_key);
            self.last_submit_key = None;
            self.painted_rect = None;
            self.active_job_id = None;
            self.pending_completion = None;
        }
        self.active = Some(span.clone());

        if let Some(completion) = self.pending_completion.take() {
            self.apply_completion(completion, columns);
        }
        for completion in self.scheduler.drain_completions() {
            if self.active_job_id == Some(completion.job_id) {
                self.active_job_id = None;
                self.apply_completion(completion, columns);
            }
        }

        if caret_in_fence || !self.controller.is_eligible(doc_bytes_len, "mermaid") {
            return;
        }

        let submit_key = (revision, span.body_start_line, span.source.clone());
        if self.last_submit_key.as_ref() == Some(&submit_key) {
            if self.scheduler.has_in_flight() {
                return;
            }
            if matches!(
                self.controller.latest_preview_state(),
                Some(
                    PreviewState::Rendered(_)
                        | PreviewState::RenderedImage { .. }
                        | PreviewState::SourceWithHint { .. }
                )
            ) {
                return;
            }
        }

        self.controller.mark_render_pending(None);
        if let Some(job_id) = self
            .scheduler
            .try_submit("mermaid".to_string(), span.source.clone())
        {
            self.last_submit_key = Some(submit_key);
            self.active_job_id = Some(job_id);
        }
    }

    fn install_template(&self, columns: u16) -> Option<RenderedPreviewInstall> {
        let span = self.active.as_ref()?;
        let rows = self.body_screen_rows.borrow();
        let start_row = rows.iter().copied().min()?;
        let end_row = rows.iter().copied().max()?;
        Some(RenderedPreviewInstall {
            block_id: span.fence.block_id,
            revision: span.fence.revision,
            projection_generation: self.controller.projection_generation(),
            columns,
            rendered: String::new(),
            screen_rect: ScreenRect {
                start_row,
                end_row,
                start_col: 0,
                end_col: columns.saturating_sub(1),
            },
            preview_state: None,
        })
    }

    pub fn paint_row(
        &self,
        frame: &mut Frame,
        screen_row: u16,
        width: u16,
        theme: &Theme,
        mode: ColorMode,
    ) {
        if self.drawing.is_some() {
            self.paint_reserved_row(frame, screen_row, width, theme, mode);
            return;
        }
        let Some(state) = self.controller.latest_preview_state() else {
            return;
        };
        let Some(rect) = self.painted_rect else {
            return;
        };
        if screen_row < rect.start_row || screen_row > rect.end_row {
            return;
        }

        match state {
            PreviewState::Rendered(text) => {
                // Flowcharts are redrawn for the live view width so they fit (or fall back to
                // the compact chain) and carry per-cell theme roles; anything else paints the
                // worker's text as is.
                if let Some(view) = self.view_for_width(width, rect.end_row - rect.start_row + 1) {
                    let index = usize::from(screen_row - rect.start_row);
                    Self::paint_view_line(frame, &view, index, screen_row, width, theme, mode);
                } else {
                    Self::paint_text_line(frame, text, screen_row, rect.start_row, width);
                }
            }
            PreviewState::RenderedImage { fallback_text, .. } => {
                if !self.has_active_image.get() && !fallback_text.is_empty() {
                    Self::paint_text_line(frame, fallback_text, screen_row, rect.start_row, width);
                }
            }
            PreviewState::SourceWithHint { hint } if screen_row == rect.start_row => {
                Self::paint_hint_line(frame, hint, screen_row, width);
            }
            _ => {}
        }
    }

    /// Paint one row of the drawing into the rows reserved below the closing fence.
    fn paint_reserved_row(
        &self,
        frame: &mut Frame,
        screen_row: u16,
        width: u16,
        theme: &Theme,
        mode: ColorMode,
    ) {
        let (Some(closing), Some(view)) = (self.closing_row.get(), self.drawing.as_ref()) else {
            return;
        };
        if screen_row <= closing {
            return;
        }
        let index = usize::from(screen_row - closing - 1);
        if index < view.text.lines().count() {
            Self::paint_view_line(frame, view, index, screen_row, width, theme, mode);
        }
    }

    fn view_for_width(&self, width: u16, rows: u16) -> Option<MermaidView> {
        let source = &self.active.as_ref()?.source;
        let mut cache = self.view_cache.borrow_mut();
        if let Some((cached_source, cached_width, view)) = cache.as_ref() {
            if cached_source == source && *cached_width == (width, rows) {
                return view.clone();
            }
        }
        let view = render_mermaid_view(
            source,
            usize::from(width),
            usize::from(rows),
            &DiagramConfig::default(),
        )
        .ok();
        *cache = Some((source.clone(), (width, rows), view.clone()));
        view
    }

    fn role_color(role: CellRole, theme: &Theme, mode: ColorMode) -> editxr_core::Color {
        let rgb = match role {
            CellRole::NodeBorder => theme.diagram_node_border_fg,
            CellRole::NodeText => theme.diagram_node_text_fg,
            CellRole::Edge => theme.diagram_edge_fg,
            CellRole::EdgeLabel => theme.diagram_edge_label_fg,
            CellRole::SubgraphBorder => theme.diagram_subgraph_border_fg,
            CellRole::SubgraphTitle => theme.diagram_subgraph_title_fg,
            CellRole::Arrowhead => theme.diagram_arrow_fg,
        };
        rgb_to_color(rgb, mode)
    }

    fn paint_view_line(
        frame: &mut Frame,
        view: &MermaidView,
        line_index: usize,
        screen_row: u16,
        width: u16,
        theme: &Theme,
        mode: ColorMode,
    ) {
        // The drawing replaces the fence's source rows, so blank the whole row first or
        // the source text would show through between the boxes.
        for col in 0..width {
            let _ = frame.set_cell(
                CellPosition {
                    row: screen_row,
                    col,
                },
                Cell {
                    target: CellTarget::Synthetic,
                    ..Cell::blank()
                },
            );
        }
        let Some(line) = view.text.lines().nth(line_index) else {
            return;
        };
        let roles = view.roles.as_ref().and_then(|rows| rows.get(line_index));
        let mut col = 0_usize;
        let mut buf = [0u8; 4];
        for ch in line.chars() {
            let cell_width = char_width(ch);
            if cell_width == 0 || is_unsafe_char(ch) {
                continue;
            }
            if col + cell_width > usize::from(width) {
                break;
            }
            let fg = roles
                .and_then(|row| row.get(col).copied().flatten())
                .map_or(editxr_core::Color::Default, |role| {
                    Self::role_color(role, theme, mode)
                });
            #[allow(clippy::cast_possible_truncation)]
            let position = CellPosition {
                row: screen_row,
                col: col as u16,
            };
            let mut cell = Cell::source(
                ch.encode_utf8(&mut buf),
                if cell_width == 2 { 2 } else { 1 },
            );
            cell.fg = fg;
            cell.target = CellTarget::Synthetic;
            let _ = frame.set_cell(position, cell);
            if cell_width == 2 {
                let mut continuation = Cell::blank();
                continuation.width = 0;
                let _ = frame.set_cell(
                    CellPosition {
                        row: screen_row,
                        col: position.col + 1,
                    },
                    continuation,
                );
            }
            col += cell_width;
        }
    }

    fn paint_text_line(frame: &mut Frame, text: &str, screen_row: u16, start_row: u16, width: u16) {
        let line_index = usize::from(screen_row - start_row);
        let Some(line) = text.lines().nth(line_index) else {
            return;
        };
        // Preview text derives from document text: never let a control or bidi character
        // reach a cell, whichever renderer produced it.
        let line = scrub(line);
        let mut buf = [0u8; 4];
        for (col, ch) in line.chars().enumerate() {
            if col >= usize::from(width) {
                break;
            }
            #[allow(clippy::cast_possible_truncation)]
            let col_u16 = col as u16;
            let mut cell = Cell::source(ch.encode_utf8(&mut buf), 1);
            cell.target = CellTarget::Synthetic;
            let _ = frame.set_cell(
                CellPosition {
                    row: screen_row,
                    col: col_u16,
                },
                cell,
            );
        }
    }

    fn paint_hint_line(frame: &mut Frame, hint: &str, screen_row: u16, width: u16) {
        let text = scrub(&format!("ℹ {hint}"));
        let mut buf = [0u8; 4];
        for (col, ch) in text.chars().enumerate() {
            if col >= usize::from(width) {
                break;
            }
            #[allow(clippy::cast_possible_truncation)]
            let col_u16 = col as u16;
            let mut cell = Cell::source(ch.encode_utf8(&mut buf), 1);
            cell.target = CellTarget::Synthetic;
            let _ = frame.set_cell(
                CellPosition {
                    row: screen_row,
                    col: col_u16,
                },
                cell,
            );
        }
    }
}

impl Default for DiagramPreviewDriver {
    fn default() -> Self {
        Self::new()
    }
}

fn scan_first_mermaid_fence(lines: &[String], revision: BufferRevision) -> Option<FenceSpan> {
    let mut open: Option<(usize, usize)> = None;
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if let Some((len, info)) = fence_opener(trimmed) {
            if info.eq_ignore_ascii_case("mermaid") {
                open = Some((idx, len));
            }
            continue;
        }
        if let Some((open_idx, tick_len)) = open {
            if is_fence_close(trimmed, tick_len) {
                let start_line = open_idx + 1;
                let end_line = idx + 1;
                let mut body = String::new();
                for line in &lines[(open_idx + 1)..idx] {
                    body.push_str(line);
                    body.push('\n');
                }
                let block_id = u64::try_from(start_line).unwrap_or(1);
                return Some(FenceSpan {
                    fence: TrackedFence::new(block_id, start_line, end_line, "mermaid", revision),
                    body_start_line: open_idx,
                    body_end_line: idx,
                    source: body,
                });
            }
        }
    }
    None
}

fn fence_opener(line: &str) -> Option<(usize, &str)> {
    for ch in ['`', '~'] {
        let len = line.chars().take_while(|&c| c == ch).count();
        if len < 3 {
            continue;
        }
        let rest = line[len..].trim();
        if rest.is_empty() {
            continue;
        }
        let info = rest.split_whitespace().next()?;
        return Some((len, info));
    }
    None
}

fn is_fence_close(line: &str, open_len: usize) -> bool {
    let trimmed = line.trim_start();
    let Some(ch) = trimmed.chars().next() else {
        return false;
    };
    if ch != '`' && ch != '~' {
        return false;
    }
    let len = trimmed.chars().take_while(|&c| c == ch).count();
    len >= open_len && trimmed[len..].trim().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Duration;

    fn sample_lines() -> Vec<String> {
        vec![
            "# Diagram probe".into(),
            String::new(),
            "```mermaid".into(),
            "graph TD".into(),
            "Start --> Finish".into(),
            "```".into(),
            "Below the fence.".into(),
        ]
    }

    // traceability: untraced - scan helper for editor wiring; covered by editor_diagram_driver_reaches_rendered_preview
    #[test]
    fn scan_finds_first_mermaid_fence_in_document_lines() {
        assert!(scan_first_mermaid_fence(&sample_lines(), BufferRevision::from_u64(1)).is_some());
    }

    // traceability: F-012 - non-diagram documents do not activate the diagram controller
    #[test]
    fn diagram_preview_stays_disabled_when_document_has_no_mermaid_fence() {
        let mut driver = DiagramPreviewDriver::new();
        let lines = vec![
            "before".to_string(),
            "![a](x.png)".to_string(),
            "after".to_string(),
        ];
        driver.poll(
            BufferRevision::from_u64(1),
            lines.join("\n").len(),
            40,
            10,
            0,
            &lines,
        );
        assert!(
            !driver.controller.is_enabled(),
            "a document without a Mermaid fence must not activate diagram preview"
        );
    }

    // traceability: F-012 - editor diagram driver installs async preview with body rows
    #[test]
    fn editor_diagram_driver_reaches_rendered_preview() {
        let _serial_lock = crate::diagram_scheduler::serial_diagram_worker_for_tests();
        let mut driver = DiagramPreviewDriver::new();
        let lines = sample_lines();
        let revision = BufferRevision::from_u64(1);
        driver.poll(revision, lines.join("\n").len(), 80, 24, 0, &lines);
        assert!(
            driver.scheduler.has_in_flight(),
            "expected scheduler submit on first poll"
        );
        driver.record_body_row(3, 3);
        driver.record_body_row(4, 4);
        assert!(!driver.body_screen_rows.borrow().is_empty());
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut rendered = false;
        while std::time::Instant::now() < deadline {
            driver.poll(revision, lines.join("\n").len(), 80, 24, 0, &lines);
            if matches!(
                driver.controller.latest_preview_state(),
                Some(PreviewState::Rendered(_))
            ) {
                rendered = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        if let Some(PreviewState::Error(err)) = driver.controller.latest_preview_state() {
            panic!("diagram preview error: {err:?}");
        }
        assert!(
            rendered,
            "expected Rendered preview after scheduler completion"
        );
        let Some(PreviewState::Rendered(text)) = driver.controller.latest_preview_state() else {
            panic!("missing rendered text");
        };
        assert!(text.contains("│ Start │"), "{text}");
        assert!(!text.contains("Mermaid Preview"));
    }

    // traceability: untraced - issue #474 image placement when rendered image active
    #[test]
    fn test_image_placement_when_rendered_image_active() {
        let mut driver = DiagramPreviewDriver::new();
        driver.painted_rect = Some(ScreenRect {
            start_row: 5,
            end_row: 10,
            start_col: 0,
            end_col: 40,
        });

        // Write a temporary PNG file with valid PNG header
        let temp_png =
            crate::test_tmp::temp_dir().join(format!("test-kitty-{}.png", std::process::id()));
        // Standard PNG header: 89 50 4E 47 0D 0A 1A 0A
        let png_bytes = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00];
        std::fs::write(&temp_png, png_bytes).unwrap();

        driver.controller.set_enabled(true);
        driver.controller.update_geometry(80, 24);
        let fence = TrackedFence::new(1, 5, 12, "mermaid", BufferRevision::from_u64(1));
        driver.controller.resolve(fence, "graph TD\nA-->B", 100);

        let install = RenderedPreviewInstall {
            block_id: 1,
            revision: BufferRevision::from_u64(1),
            projection_generation: driver.controller.projection_generation(),
            columns: 80,
            rendered: String::new(),
            screen_rect: ScreenRect {
                start_row: 5,
                end_row: 10,
                start_col: 0,
                end_col: 40,
            },
            preview_state: Some(PreviewState::RenderedImage {
                path: temp_png.clone(),
                fallback_text: "fallback".to_string(),
            }),
        };
        assert!(driver.controller.install_rendered_preview(install).is_ok());

        let placement = driver.image_placement();
        assert!(placement.is_some());
        let p = placement.unwrap();
        assert_eq!(p.top_left.row, 5);
        assert_eq!(p.top_left.col, 0);
        assert_eq!(p.rows, 6);
        assert_eq!(p.cols, 41);

        let _ = std::fs::remove_file(temp_png);
    }

    // traceability: untraced - issue #474 paint hint line for source with hint
    #[test]
    fn test_paint_hint_line_for_source_with_hint() {
        let mut driver = DiagramPreviewDriver::new();
        driver.painted_rect = Some(ScreenRect {
            start_row: 2,
            end_row: 4,
            start_col: 0,
            end_col: 40,
        });

        driver.controller.set_enabled(true);
        driver.controller.update_geometry(80, 24);
        let fence = TrackedFence::new(1, 2, 5, "mermaid", BufferRevision::from_u64(1));
        driver.controller.resolve(fence, "graph TD\nA-->B", 100);

        let install = RenderedPreviewInstall {
            block_id: 1,
            revision: BufferRevision::from_u64(1),
            projection_generation: driver.controller.projection_generation(),
            columns: 80,
            rendered: String::new(),
            screen_rect: ScreenRect {
                start_row: 2,
                end_row: 4,
                start_col: 0,
                end_col: 40,
            },
            preview_state: Some(PreviewState::SourceWithHint {
                hint: "Missing renderer".to_string(),
            }),
        };
        assert!(driver.controller.install_rendered_preview(install).is_ok());

        let mut frame = Frame::blank(80, 10, editxr_core::AmbiguousWidth::Narrow);
        driver.paint_row(
            &mut frame,
            2,
            80,
            &Theme::charmtone_pantera(),
            ColorMode::Disabled,
        );

        // Verify cell on row 2 contains 'ℹ'
        let cell = frame.cell(CellPosition { row: 2, col: 0 });
        assert_eq!(cell.unwrap().glyph, "ℹ");
    }

    fn flowchart_driver(source: &str) -> DiagramPreviewDriver {
        let mut driver = DiagramPreviewDriver::new();
        let rect = ScreenRect {
            start_row: 2,
            end_row: 12,
            start_col: 0,
            end_col: 79,
        };
        driver.painted_rect = Some(rect);
        driver.controller.set_enabled(true);
        driver.controller.update_geometry(80, 24);
        let fence = TrackedFence::new(1, 2, 12, "mermaid", BufferRevision::from_u64(1));
        driver.controller.resolve(fence, source, 100);
        driver.active = Some(FenceSpan {
            fence,
            body_start_line: 2,
            body_end_line: 12,
            source: source.to_string(),
        });
        let install = RenderedPreviewInstall {
            block_id: 1,
            revision: BufferRevision::from_u64(1),
            projection_generation: driver.controller.projection_generation(),
            columns: 80,
            rendered: String::new(),
            screen_rect: rect,
            preview_state: Some(PreviewState::Rendered("placeholder".to_string())),
        };
        assert!(driver.controller.install_rendered_preview(install).is_ok());
        driver
    }

    fn row_text(frame: &Frame, row: u16, width: u16) -> String {
        (0..width)
            .filter_map(|col| frame.cell(CellPosition { row, col }))
            .filter(|cell| cell.width > 0)
            .map(|cell| cell.glyph.as_str())
            .collect()
    }

    // traceability: F-012-UBI-02 - flowchart cells take Charmtone theme role colours, plain under NO_COLOR
    #[test]
    fn flowchart_preview_cells_use_theme_role_colours_and_stay_plain_without_colour() {
        let driver = flowchart_driver("graph TD\nA[Start] --> B[End]");
        let theme = Theme::charmtone_pantera();
        let mut frame = Frame::blank(80, 24, editxr_core::AmbiguousWidth::Narrow);
        let source_text = frame.set_cell(CellPosition { row: 3, col: 40 }, Cell::source("X", 1));
        assert!(source_text.is_ok());
        for row in 2..13 {
            driver.paint_row(&mut frame, row, 80, &theme, ColorMode::TrueColor);
        }
        assert_eq!(
            frame.cell(CellPosition { row: 3, col: 40 }).unwrap().glyph,
            " ",
            "source text must not show through the drawing"
        );
        // Row 2 is the top border of the first node box; row 3 holds its text.
        let border = frame.cell(CellPosition { row: 2, col: 0 }).unwrap();
        assert_eq!(border.glyph, "┌");
        assert_eq!(
            border.fg,
            rgb_to_color(theme.diagram_node_border_fg, ColorMode::TrueColor)
        );
        let text = frame.cell(CellPosition { row: 3, col: 2 }).unwrap();
        assert_eq!(text.glyph, "S");
        assert_eq!(
            text.fg,
            rgb_to_color(theme.diagram_node_text_fg, ColorMode::TrueColor)
        );
        let arrow = (2..13)
            .filter_map(|row| frame.cell(CellPosition { row, col: 4 }))
            .find(|cell| cell.glyph == "▼")
            .expect("arrowhead painted");
        assert_eq!(
            arrow.fg,
            rgb_to_color(theme.diagram_arrow_fg, ColorMode::TrueColor)
        );

        let mut plain = Frame::blank(80, 24, editxr_core::AmbiguousWidth::Narrow);
        for row in 2..13 {
            driver.paint_row(&mut plain, row, 80, &theme, ColorMode::Disabled);
        }
        assert_eq!(row_text(&plain, 3, 20).trim_end(), "│ Start │");
        for col in 0..20 {
            let cell = plain.cell(CellPosition { row: 3, col }).unwrap();
            assert_eq!(cell.fg, editxr_core::Color::Default);
        }
    }

    // traceability: F-012-UBI-02 - a flowchart wider than the view falls back to the compact chain with a hint
    #[test]
    fn flowchart_wider_than_the_view_paints_the_compact_chain_with_a_hint() {
        let driver = flowchart_driver(
            "flowchart LR\nfirstnode[first node] --> secondnode[second node] --> thirdnode[third node]",
        );
        let theme = Theme::charmtone_pantera();
        let mut frame = Frame::blank(40, 24, editxr_core::AmbiguousWidth::Narrow);
        for row in 2..13 {
            driver.paint_row(&mut frame, row, 40, &theme, ColorMode::Disabled);
        }
        let all: String = (2..13)
            .map(|row| row_text(&frame, row, 40))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all.contains("[first node] ──▶"), "{all}");
        assert!(all.contains("compact chain"), "{all}");
    }

    // traceability: F-012-UNW-01 - a drawing taller than the fence shows the compact chain with a hint, not a clipped drawing
    #[test]
    fn flowchart_taller_than_the_fence_paints_a_hint_instead_of_clipping() {
        let driver = flowchart_driver("graph TD\nA --> B --> C --> D --> E --> F");
        let mut frame = Frame::blank(80, 24, editxr_core::AmbiguousWidth::Narrow);
        for row in 2..13 {
            driver.paint_row(
                &mut frame,
                row,
                80,
                &Theme::charmtone_pantera(),
                ColorMode::Disabled,
            );
        }
        let first = row_text(&frame, 2, 80);
        assert!(first.contains("compact chain"), "{first:?}");
    }

    // traceability: F-012-UNW-01 - no unsafe character from preview or hint text reaches a frame cell
    #[test]
    fn painted_preview_and_hint_cells_never_hold_control_or_bidi_characters() {
        let mut driver = flowchart_driver("graph TD\nA --> B");
        driver.active = None;
        let rect = driver.painted_rect.unwrap();
        for state in [
            PreviewState::Rendered("\x1b]0;pwned\x07ok\u{202e}\u{9b}31m".to_string()),
            PreviewState::SourceWithHint {
                hint: "\x1b[2Jhint\u{2066}\u{200b}".to_string(),
            },
        ] {
            let install = RenderedPreviewInstall {
                block_id: 1,
                revision: BufferRevision::from_u64(1),
                projection_generation: driver.controller.projection_generation(),
                columns: 80,
                rendered: String::new(),
                screen_rect: rect,
                preview_state: Some(state),
            };
            assert!(driver.controller.install_rendered_preview(install).is_ok());
            let mut frame = Frame::blank(80, 24, editxr_core::AmbiguousWidth::Narrow);
            driver.paint_row(
                &mut frame,
                2,
                80,
                &Theme::charmtone_pantera(),
                ColorMode::Disabled,
            );
            let text = row_text(&frame, 2, 80);
            assert!(text.contains("ok") || text.contains("hint"), "{text:?}");
            assert!(
                !text.chars().any(editxr_diagram::flowchart::is_unsafe_char),
                "{text:?}"
            );
        }
    }
}
