//! Optional projection margins around the visible viewport (ADR-007 VP2-01).
//!
//! A caller may request extra rows and columns around the editable viewport so
//! that optional projection work can run ahead of scrolling. This module only
//! decides how much of that request is admitted. Vertical units are wrapped
//! visual rows and horizontal units are display columns. Each side is limited
//! to `0..=128` on its own, and nothing is admitted past a document edge.
//!
//! The plan never describes the visible region itself, so admitting a margin
//! cannot widen the editable viewport or change its source mapping.

use std::ops::Range;

/// Largest margin, in visual rows or display columns, admitted on one side.
pub const MAX_OVERSCAN_MARGIN: usize = 128;

/// Margins as requested by a caller; any value is accepted and clamped later.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OverscanRequest {
    /// Visual rows requested above the viewport.
    pub top: i64,
    /// Visual rows requested below the viewport.
    pub bottom: i64,
    /// Display columns requested left of the viewport.
    pub left: i64,
    /// Display columns requested right of the viewport.
    pub right: i64,
}

/// Admitted margins, each `0..=MAX_OVERSCAN_MARGIN`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OverscanMargins {
    /// Visual rows above the viewport.
    pub top: usize,
    /// Visual rows below the viewport.
    pub bottom: usize,
    /// Display columns left of the viewport.
    pub left: usize,
    /// Display columns right of the viewport.
    pub right: usize,
}

/// A rectangle of visual rows and display columns.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Region {
    /// Visual rows, zero-based, end exclusive.
    pub rows: Range<usize>,
    /// Display columns, zero-based, end exclusive.
    pub cols: Range<usize>,
}

/// Total size of the projected document in visual rows and display columns.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DocumentExtent {
    /// Number of wrapped visual rows.
    pub rows: usize,
    /// Width of the widest visual row in display columns.
    pub cols: usize,
}

/// The four disjoint optional regions around a viewport.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OverscanPlan {
    /// The margins this plan was built from.
    pub margins: OverscanMargins,
    /// Rows above the viewport, spanning the widened column range.
    pub top: Region,
    /// Rows below the viewport, spanning the widened column range.
    pub bottom: Region,
    /// Columns left of the viewport, on the visible rows only.
    pub left: Region,
    /// Columns right of the viewport, on the visible rows only.
    pub right: Region,
}

/// Clamps one requested margin to `0..=MAX_OVERSCAN_MARGIN`.
#[must_use]
pub fn clamp_margin(requested: i64) -> usize {
    if requested <= 0 {
        0
    } else {
        usize::try_from(requested).map_or(MAX_OVERSCAN_MARGIN, |margin| {
            margin.min(MAX_OVERSCAN_MARGIN)
        })
    }
}

impl OverscanRequest {
    /// Clamps every side independently.
    #[must_use]
    pub fn clamp(self) -> OverscanMargins {
        OverscanMargins {
            top: clamp_margin(self.top),
            bottom: clamp_margin(self.bottom),
            left: clamp_margin(self.left),
            right: clamp_margin(self.right),
        }
    }
}

/// Plans the optional regions around `visible` inside `document`.
///
/// The visible region is first limited to the document, so a viewport that
/// reaches past an edge admits nothing beyond it. The top and bottom regions
/// span the widened column range; the left and right regions cover only the
/// visible rows, so no cell is admitted twice and none lies inside `visible`.
#[must_use]
pub fn plan_overscan(
    visible: &Region,
    document: DocumentExtent,
    margins: OverscanMargins,
) -> OverscanPlan {
    let first_row = visible.rows.start.min(document.rows);
    let end_row = visible.rows.end.clamp(first_row, document.rows);
    let first_col = visible.cols.start.min(document.cols);
    let end_col = visible.cols.end.clamp(first_col, document.cols);

    let top_start = first_row.saturating_sub(margins.top);
    let bottom_end = end_row.saturating_add(margins.bottom).min(document.rows);
    let left_start = first_col.saturating_sub(margins.left);
    let right_end = end_col.saturating_add(margins.right).min(document.cols);

    OverscanPlan {
        margins,
        top: Region {
            rows: top_start..first_row,
            cols: left_start..right_end,
        },
        bottom: Region {
            rows: end_row..bottom_end,
            cols: left_start..right_end,
        },
        left: Region {
            rows: first_row..end_row,
            cols: left_start..first_col,
        },
        right: Region {
            rows: first_row..end_row,
            cols: end_col..right_end,
        },
    }
}

#[cfg(test)]
#[path = "viewport_cache_tests.rs"]
mod tests;
