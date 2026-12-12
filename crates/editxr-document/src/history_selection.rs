//! Journal capture and undo/redo retrieval for selection metadata (HISTORY-META-U0).

use crate::selection_snapshot::{
    validate_commit_selection_pair, SelectionMetadata, SelectionMetadataPair,
    SelectionPairValidationError, SelectionSnapshot,
};
use crate::{ByteRangeError, DocumentRope, SourceEdit};

/// What undo/redo exposes to the reducer for optional installation.
///
/// `Absent` when the journal entry stored no selection metadata on the relevant
/// side; `Snapshot` carries the stored coordinates without a second transform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionRestore {
    /// No stored selection to install for this undo/redo outcome.
    Absent,
    /// Stored before (undo) or after (redo) coordinates in the resulting source space.
    Snapshot(SelectionSnapshot),
}

impl SelectionRestore {
    /// Builds restore data from the stored `selection_before` on an undo target entry.
    #[must_use]
    pub fn from_undo_entry(selection_before: &SelectionMetadata) -> Self {
        match selection_before {
            SelectionMetadata::Absent => Self::Absent,
            SelectionMetadata::Present(snapshot) => Self::Snapshot(snapshot.clone()),
        }
    }

    /// Builds restore data from the stored `selection_after` on a redo target entry.
    #[must_use]
    pub fn from_redo_entry(selection_after: &SelectionMetadata) -> Self {
        match selection_after {
            SelectionMetadata::Absent => Self::Absent,
            SelectionMetadata::Present(snapshot) => Self::Snapshot(snapshot.clone()),
        }
    }
}

/// Selection metadata fields persisted on [`crate::HistoryEntry`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HistoryEntrySelection {
    /// Caret/range before the forward commit, in before-source coordinates.
    pub selection_before: SelectionMetadata,
    /// Caret/range after the forward commit, in after-source coordinates.
    pub selection_after: SelectionMetadata,
}

/// Applies `edits` to a clone of `before` without mutating the canonical rope.
///
/// Mirrors commit step 4 ordering so the staged after-source matches publication.
pub fn apply_edits_to_staged_rope(
    before: &DocumentRope,
    edits: &[SourceEdit],
) -> Result<DocumentRope, ByteRangeError> {
    let mut staged = before.clone();
    for edit in edits.iter().rev() {
        match (edit.byte_range.is_empty(), edit.inserted.is_empty()) {
            (true, true) => {}
            (true, false) => staged.insert(edit.byte_range.start, &edit.inserted)?,
            (false, true) => staged.remove(edit.byte_range.clone())?,
            (false, false) => staged.replace(edit.byte_range.clone(), &edit.inserted)?,
        }
    }
    Ok(staged)
}

/// Prepublication validation: before snapshots against `before_rope`, after snapshots
/// against `staged_after_rope`. Must run before canonical rope, anchors, revision,
/// or journal mutation (HM-01 / HM-02).
pub fn validate_commit_selection_prepublication(
    pair: &SelectionMetadataPair,
    before_rope: &DocumentRope,
    staged_after_rope: &DocumentRope,
) -> Result<HistoryEntrySelection, SelectionPairValidationError> {
    let (selection_before, selection_after) = validate_commit_selection_pair(
        pair,
        before_rope.len_bytes(),
        staged_after_rope.len_bytes(),
        |offset| before_rope.is_char_boundary(offset),
        |offset| staged_after_rope.is_char_boundary(offset),
    )?;
    Ok(HistoryEntrySelection {
        selection_before,
        selection_after,
    })
}
