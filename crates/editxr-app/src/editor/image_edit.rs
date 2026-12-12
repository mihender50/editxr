//! Insert an image block with a click, and resize it by key or drag (F-055).
//!
//! Three gestures, one rule: each change to the document is one semantic edit
//! committed through [`EditorApp::commit_semantic_edit`], so the reducer stays
//! the only writer (ADR-003) and Ctrl+Z undoes it like a typed character.
//!
//! * **Alt+click** (F-055-EVT-12) puts the reference
//!   `![image](image.png){width=40c height=4c}` on its own line before the
//!   clicked line. The block then draws, and is placed when the terminal
//!   confirmed Kitty graphics, through the same path as any other image block.
//! * **Alt+arrows** (F-055-EVT-13) change the footprint by one cell.
//! * **A drag from a block's corner** (F-055-EVT-14) sets the footprint to the
//!   cell under the pointer.
//!
//! # Why a block has its own selection
//!
//! The caret cannot select a block. A line the caret is on is *engaged* and
//! draws as its literal bytes, so a block with the caret on it is no longer a
//! block (F-055-UBI-03). Resizing a block that has just turned into text would
//! show no resize. So a block is selected by the gesture that made it or by a
//! press on its corner, neither of which moves the caret.
//!
//! The selection is bound to the document revision it was made at. Every other
//! way to change the document (typing, delete, undo, redo, reload, paste, an
//! RPC edit) advances the revision and so ends it, with no list of those paths
//! to keep complete.
//!
//! # What this does not touch
//!
//! The 8 MiB transmission cap and the Kitty placement rules of F-055-UBI-04 and
//! F-055-EVT-11 are not re-implemented here. A resize changes the footprint a
//! block *wants*; the placement set sees a different rectangle, deletes the old
//! placement and places the image again without sending its bytes. A file over
//! the cap keeps its placeholder at every footprint.

use editxr_core::image_ref::{
    attribute_edit, clamp_cells, inserted_reference, parse_image_line, step_cells, ImageRef,
    ResizeStep,
};
use editxr_document::BufferRevision;

use super::{
    Affinity, Anchor, AnchorId, AnchorRange, AnchorRef, EditOp, EditorApp, LogicalPosition,
    MutationOrigin, Transaction, TransactionId, TransactionMetadata,
};

/// The image block a resize key or the pointer acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SelectedImage {
    /// The source line the reference is on.
    pub(super) line: usize,
    /// The revision the selection was made at.
    pub(super) revision: BufferRevision,
    /// The left button went down on the block's corner and has not gone down
    /// again, so drag events resize the block.
    pub(super) dragging: bool,
}

/// The resize step a key asks for, if it is one of the four resize keys.
pub(super) fn resize_step_for_key(key: &str) -> Option<ResizeStep> {
    match key {
        "alt+right" => Some(ResizeStep::Wider),
        "alt+left" => Some(ResizeStep::Narrower),
        "alt+down" => Some(ResizeStep::Taller),
        "alt+up" => Some(ResizeStep::Shorter),
        _ => None,
    }
}

/// The painted corner of a block as `(column, row offset)` from its top-left
/// cell. The same clip `paint_image_block` applies: the requested footprint,
/// held to the viewport width and to the rows left below the block's top.
fn corner_offset(viewport_width: u16, rows_left: usize, cells: (u16, u16)) -> (usize, usize) {
    let width = usize::from(cells.0).min(usize::from(viewport_width)).max(2);
    let height = usize::from(cells.1).min(rows_left).max(1);
    (width - 1, height - 1)
}

impl EditorApp {
    /// Alt+click: put a new image reference on its own line before the clicked
    /// line, select it, and put the caret on the line it pushed down.
    pub(super) fn insert_image_at(&mut self, screen_row: usize) {
        self.selected_image = None;
        if self.readonly {
            self.notification = Some("Cannot edit: document is read-only".into());
            return;
        }
        let line = self.line_at_screen_row(screen_row);
        let offset = self.editor_state.document.rope().byte_of_row(line);
        let revision = self.editor_state.document.revision();
        let anchor_id = AnchorId("img_insert".to_owned());
        let anchors = vec![Anchor {
            id: anchor_id.clone(),
            affinity: Affinity::Before,
            position: LogicalPosition::ByteOffset(offset),
        }];
        let transaction = Transaction {
            id: TransactionId(format!("img-ins-{}", revision.get())),
            origin: MutationOrigin::HumanInput,
            base_revision: revision,
            ops: vec![EditOp::InsertText {
                at: AnchorRef {
                    anchor_id,
                    affinity: Affinity::After,
                },
                text: format!("{}\n", inserted_reference()),
            }],
            metadata: TransactionMetadata::default(),
        };
        if !self.commit_semantic_edit(transaction, anchors) {
            return;
        }
        self.cursor_row = line + 1;
        self.cursor_col = 0;
        self.goal_screen_col = None;
        self.selection_anchor_row = None;
        self.selection_anchor_col = None;
        self.engage_caret();
        self.selected_image = Some(SelectedImage {
            line,
            revision: self.editor_state.document.revision(),
            dragging: false,
        });
        self.notification = None;
    }

    /// A key arrived: end what it ends, before any handler takes it.
    ///
    /// Any key ends a corner drag. Any key but the four resize keys ends the
    /// selection. A resize key keeps the block selected (a second press of it
    /// resizes again) but not dragging.
    pub(super) fn end_image_gesture_for_key(&mut self, key: &str) {
        if resize_step_for_key(key).is_some() {
            if let Some(selected) = self.selected_image.as_mut() {
                selected.dragging = false;
            }
        } else {
            self.selected_image = None;
        }
    }

    /// Alt+arrow: change the target block's footprint by one cell.
    pub(super) fn resize_selected_image(&mut self, step: ResizeStep) {
        if self.readonly {
            self.notification = Some("Cannot edit: document is read-only".into());
            return;
        }
        let Some(line) = self.resize_target() else {
            self.notification =
                Some("No image to resize: Alt+click inserts one, or click a block's corner".into());
            return;
        };
        let Some((text, reference)) = self.image_at_line(line) else {
            return;
        };
        let current = self.image_footprint(line, &reference);
        let next = step_cells(current, step);
        if next == current {
            self.notification = Some("Image size limit reached".into());
            return;
        }
        self.write_image_cells(line, &text, next);
    }

    /// A left press at a screen position. True when it landed on the corner of
    /// a drawn block, which it selects and starts a resize from.
    pub(super) fn press_on_image_corner(&mut self, row: usize, col: usize) -> bool {
        let Some(line) = self.image_line_with_corner_at(row, col) else {
            return false;
        };
        self.selected_image = Some(SelectedImage {
            line,
            revision: self.editor_state.document.revision(),
            dragging: true,
        });
        true
    }

    /// A drag to a screen position. True when it belongs to a corner drag.
    pub(super) fn drag_image_corner(&mut self, row: usize, col: usize) -> bool {
        if !self
            .selected_image
            .is_some_and(|selected| selected.dragging)
        {
            return false;
        }
        let Some(line) = self.selected_image_line() else {
            self.selected_image = None;
            return false;
        };
        if self.readonly {
            self.notification = Some("Cannot edit: document is read-only".into());
            return true;
        }
        let Some((text, reference)) = self.image_at_line(line) else {
            return false;
        };
        let top = self.screen_row_for_line(line);
        let gutter = usize::from(self.gutter_width());
        let width = col.saturating_sub(gutter) + 1;
        let height = row.saturating_sub(top) + 1;
        let wanted = clamp_cells((
            u16::try_from(width).unwrap_or(u16::MAX),
            u16::try_from(height).unwrap_or(u16::MAX),
        ));
        if wanted != self.image_footprint(line, &reference) {
            self.write_image_cells(line, &text, wanted);
        }
        true
    }

    /// The selected block's footprint, for the status row.
    pub(super) fn selected_image_tag(&self) -> Option<String> {
        let line = self.selected_image_line()?;
        let (_, reference) = self.image_at_line(line)?;
        let (width, height) = self.image_footprint(line, &reference);
        Some(format!("IMG {width}x{height}"))
    }

    /// The selected block's line, if the selection is still about the document
    /// as it is: same revision, and that line is still an image reference.
    fn selected_image_line(&self) -> Option<usize> {
        let selected = self.selected_image?;
        if selected.revision != self.editor_state.document.revision() {
            return None;
        }
        self.image_at_line(selected.line)?;
        Some(selected.line)
    }

    /// The block a resize key acts on: the selected one, else the image line
    /// the caret is on.
    fn resize_target(&self) -> Option<usize> {
        self.selected_image_line()
            .or_else(|| self.image_at_line(self.cursor_row).map(|_| self.cursor_row))
    }

    /// `line` as text and as an image reference, if it is one.
    fn image_at_line(&self, line: usize) -> Option<(String, ImageRef)> {
        let raw = self.editor_state.document.rope().line_to_string(line)?;
        let text = raw.trim_end_matches(&['\r', '\n'][..]).to_owned();
        let reference = parse_image_line(&text)?;
        Some((text, reference))
    }

    /// The image line whose drawn corner is the cell `(row, col)`, if any.
    ///
    /// None in raw view, which draws no blocks, and for the engaged line,
    /// which draws its literal bytes instead of a block.
    fn image_line_with_corner_at(&mut self, row: usize, col: usize) -> Option<usize> {
        if self.raw_view {
            return None;
        }
        let line = self.line_at_screen_row(row);
        if self.caret_focus == Some(line) {
            return None;
        }
        let (_, reference) = self.image_at_line(line)?;
        let top = self.screen_row_for_line(line);
        let text_rows = usize::from(self.viewport.1).saturating_sub(1);
        let rows_left = text_rows.saturating_sub(top);
        let (corner_col, corner_row) = corner_offset(
            self.viewport.0,
            rows_left,
            self.image_footprint(line, &reference),
        );
        let gutter = usize::from(self.gutter_width());
        (col == gutter + corner_col && row == top + corner_row).then_some(line)
    }

    /// Rewrite the attribute block of `line` so it carries `cells`, as one
    /// semantic edit. Keeps the block selected at the new revision.
    fn write_image_cells(&mut self, line: usize, text: &str, cells: (u16, u16)) {
        let Some((start, end, replacement)) = attribute_edit(text, cells) else {
            return;
        };
        let line_start = self.editor_state.document.rope().byte_of_row(line);
        let revision = self.editor_state.document.revision();
        let start_id = AnchorId("img_attr_start".to_owned());
        let end_id = AnchorId("img_attr_end".to_owned());
        let at = |offset: usize, id: &AnchorId| Anchor {
            id: id.clone(),
            affinity: Affinity::Before,
            position: LogicalPosition::ByteOffset(line_start + offset),
        };
        let (anchors, op) = if start == end {
            (
                vec![at(start, &start_id)],
                EditOp::InsertText {
                    at: AnchorRef {
                        anchor_id: start_id,
                        affinity: Affinity::After,
                    },
                    text: replacement,
                },
            )
        } else {
            (
                vec![at(start, &start_id), at(end, &end_id)],
                EditOp::ReplaceRange {
                    range: AnchorRange {
                        start: AnchorRef {
                            anchor_id: start_id,
                            affinity: Affinity::Before,
                        },
                        end: AnchorRef {
                            anchor_id: end_id,
                            affinity: Affinity::After,
                        },
                    },
                    text: replacement,
                },
            )
        };
        let transaction = Transaction {
            id: TransactionId(format!("img-size-{}", revision.get())),
            origin: MutationOrigin::HumanInput,
            base_revision: revision,
            ops: vec![op],
            metadata: TransactionMetadata::default(),
        };
        let kept = self
            .selected_image
            .filter(|_| self.selected_image_line() == Some(line));
        if !self.commit_semantic_edit(transaction, anchors) {
            return;
        }
        if let Some(selected) = kept {
            self.selected_image = Some(SelectedImage {
                revision: self.editor_state.document.revision(),
                ..selected
            });
        }
        if self.cursor_row == line {
            self.clamp_cursor();
        }
        self.notification = None;
    }
}
