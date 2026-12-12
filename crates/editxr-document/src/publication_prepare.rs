//! Prepare/finalize publication tokens — extracted from `DocumentState::commit`
//! without a second transaction engine. No projection dependency.

use std::ops::Range;
use std::sync::Arc;

use crate::{
    history_selection, AnchorStoreIdentity, BufferRevision, CommitRejection, CommitResult,
    DocumentRope, HistoryEntrySelection, MutationOrigin, SelectionMetadata, SelectionMetadataPair,
    SelectionRestore, SourceEdit, SourcePoint, Transaction, TransactionId,
};

/// Opaque per-`DocumentState` identity marker. Fresh on every `DocumentState::clone`;
/// excluded from value [`PartialEq`] on `DocumentState`.
#[derive(Debug, Clone)]
pub(crate) struct DocumentInstanceId(Arc<()>);

impl DocumentInstanceId {
    #[must_use]
    pub(crate) fn fresh() -> Self {
        Self(Arc::new(()))
    }

    #[must_use]
    pub(crate) fn same_instance(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Binds a token to one document instance and generation counters.
#[derive(Debug, Clone)]
pub struct PublicationBinding {
    instance_id: DocumentInstanceId,
    anchor_identity: AnchorStoreIdentity,
    revision: BufferRevision,
    history_applied: usize,
    publication_epoch: u64,
}

impl PublicationBinding {
    #[must_use]
    pub(crate) fn capture(
        instance_id: DocumentInstanceId,
        anchor_identity: AnchorStoreIdentity,
        revision: BufferRevision,
        history_applied: usize,
        epoch: u64,
    ) -> Self {
        Self {
            instance_id,
            anchor_identity,
            revision,
            history_applied,
            publication_epoch: epoch,
        }
    }

    pub(crate) fn verify(
        &self,
        instance_id: &DocumentInstanceId,
        anchor_identity: &AnchorStoreIdentity,
        revision: BufferRevision,
        history_applied: usize,
        epoch: u64,
    ) -> Result<(), CommitRejection> {
        if !self.instance_id.same_instance(instance_id) {
            return Err(CommitRejection::ForeignPublicationToken);
        }
        if self.revision != revision
            || self.history_applied != history_applied
            || self.publication_epoch != epoch
        {
            return Err(CommitRejection::StalePublicationToken {
                expected_revision: self.revision,
                actual_revision: revision,
                expected_history_applied: self.history_applied,
                actual_history_applied: history_applied,
                expected_epoch: self.publication_epoch,
                actual_epoch: epoch,
            });
        }
        if !self.anchor_identity.same_owner(anchor_identity) {
            return Err(CommitRejection::ForeignAnchorStore);
        }
        if !self.anchor_identity.same_generation(anchor_identity) {
            return Err(CommitRejection::StaleAnchorStore);
        }
        Ok(())
    }
}

/// Which publication path produced the token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublicationKind {
    /// Forward transaction commit.
    Forward,
    /// History inverse replay (undo).
    UndoReplay {
        /// Index in `History.entries` being undone.
        entry_index: usize,
    },
    /// History forward replay (redo).
    RedoReplay {
        /// Index in `History.entries` being redone.
        entry_index: usize,
    },
}

/// Owned staged ropes — safe worker inspection without borrowing canonical state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedSourceView {
    before: DocumentRope,
    after: DocumentRope,
}

impl StagedSourceView {
    #[must_use]
    pub(crate) fn new(before: DocumentRope, after: DocumentRope) -> Self {
        Self { before, after }
    }

    /// Before-source immutable rope at prepare time.
    #[must_use]
    pub fn before_rope(&self) -> &DocumentRope {
        &self.before
    }

    /// Staged after-source rope (edits applied to a clone, not canonical).
    #[must_use]
    pub fn after_rope(&self) -> &DocumentRope {
        &self.after
    }

    /// Byte length of the before-source rope at prepare time.
    #[must_use]
    pub fn before_len_bytes(&self) -> usize {
        self.before.len_bytes()
    }

    /// Byte length of the staged after-source rope.
    #[must_use]
    pub fn after_len_bytes(&self) -> usize {
        self.after.len_bytes()
    }

    /// Whether `offset` is a scalar boundary in the staged after-source.
    #[must_use]
    pub fn after_is_char_boundary(&self, offset: usize) -> bool {
        self.after.is_char_boundary(offset)
    }

    /// Bounded single-byte inspection for segmentation workers (borrowed, no alloc).
    ///
    /// # Errors
    ///
    /// [`CommitRejection::InvalidOperation`] when `offset` is out of range or not readable.
    pub fn after_byte_at(&self, offset: usize) -> Result<u8, CommitRejection> {
        let len_bytes = self.after.len_bytes();
        if offset >= len_bytes {
            return Err(CommitRejection::InvalidOperation {
                index: 0,
                reason: crate::OpRejection::BadRange(crate::ByteRangeError { offset, len_bytes }),
            });
        }
        let bytes =
            self.after
                .bytes_at(offset)
                .map_err(|error| CommitRejection::InvalidOperation {
                    index: 0,
                    reason: crate::OpRejection::BadRange(crate::ByteRangeError {
                        offset: error.offset,
                        len_bytes: error.len_bytes,
                    }),
                })?;
        bytes
            .first()
            .copied()
            .ok_or(CommitRejection::InvalidOperation {
                index: 0,
                reason: crate::OpRejection::BadRange(crate::ByteRangeError { offset, len_bytes }),
            })
    }
}

/// Selection side to install after finalize — preserves Absent vs Present.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryRestorePlan {
    /// Forward commit: journal carries validated pair; nothing to install on commit path.
    ForwardAbsent,
    /// Forward commit with Present metadata on both sides (journal only at finalize).
    ForwardJournal(HistoryEntrySelection),
    /// Undo installs stored before-side metadata in resulting source.
    Undo { selection_before: SelectionMetadata },
    /// Redo installs stored after-side metadata in resulting source.
    Redo { selection_after: SelectionMetadata },
}

impl HistoryRestorePlan {
    #[must_use]
    pub fn restored_selection_after_finalize(&self) -> SelectionRestore {
        match self {
            Self::ForwardAbsent | Self::ForwardJournal(_) => SelectionRestore::Absent,
            Self::Undo { selection_before } => SelectionRestore::from_undo_entry(selection_before),
            Self::Redo { selection_after } => SelectionRestore::from_redo_entry(selection_after),
        }
    }
}

/// Non-clone publication token. Fields are private; only crate prepare paths construct it.
#[derive(Debug)]
pub struct PreparedPublication {
    binding: PublicationBinding,
    kind: PublicationKind,
    ordered_edits: Vec<(usize, SourceEdit)>,
    source_edits: Vec<SourceEdit>,
    staged: StagedSourceView,
    restore_plan: HistoryRestorePlan,
    forward_transaction: Option<Transaction>,
    descriptor_before_rope: Option<DocumentRope>,
    single_edit_points: Option<(SourcePoint, SourcePoint)>,
    replay_of: Option<TransactionId>,
}

/// Consumed finalize payload — only from `PreparedPublication::into_finalize_parts`.
pub struct PreparedPublicationParts {
    pub(crate) kind: PublicationKind,
    pub(crate) ordered_edits: Vec<(usize, SourceEdit)>,
    pub(crate) source_edits: Vec<SourceEdit>,
    pub(crate) restore_plan: HistoryRestorePlan,
    pub(crate) forward_transaction: Option<Transaction>,
    pub(crate) descriptor_before_rope: Option<DocumentRope>,
    pub(crate) single_edit_points: Option<(SourcePoint, SourcePoint)>,
    pub(crate) replay_of: Option<TransactionId>,
}

impl PreparedPublication {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_forward(
        binding: PublicationBinding,
        ordered_edits: Vec<(usize, SourceEdit)>,
        source_edits: Vec<SourceEdit>,
        before_rope: DocumentRope,
        staged_after: DocumentRope,
        selection_journal: HistoryEntrySelection,
        transaction: Transaction,
        descriptor_before_rope: Option<DocumentRope>,
        single_edit_points: Option<(SourcePoint, SourcePoint)>,
    ) -> Self {
        let restore_plan = if selection_journal.selection_before == SelectionMetadata::Absent
            && selection_journal.selection_after == SelectionMetadata::Absent
        {
            HistoryRestorePlan::ForwardAbsent
        } else {
            HistoryRestorePlan::ForwardJournal(selection_journal)
        };
        Self {
            binding,
            kind: PublicationKind::Forward,
            ordered_edits,
            source_edits,
            staged: StagedSourceView::new(before_rope, staged_after),
            restore_plan,
            forward_transaction: Some(transaction),
            descriptor_before_rope,
            single_edit_points,
            replay_of: None,
        }
    }

    pub(crate) fn new_undo(
        binding: PublicationBinding,
        entry_index: usize,
        source_edits: Vec<SourceEdit>,
        before_rope: DocumentRope,
        staged_after: DocumentRope,
        selection_before: SelectionMetadata,
        of_transaction: TransactionId,
    ) -> Self {
        let ordered: Vec<(usize, SourceEdit)> = source_edits.iter().cloned().enumerate().collect();
        Self {
            binding,
            kind: PublicationKind::UndoReplay { entry_index },
            ordered_edits: ordered,
            source_edits,
            staged: StagedSourceView::new(before_rope, staged_after),
            restore_plan: HistoryRestorePlan::Undo { selection_before },
            forward_transaction: None,
            descriptor_before_rope: None,
            single_edit_points: None,
            replay_of: Some(of_transaction),
        }
    }

    pub(crate) fn new_redo(
        binding: PublicationBinding,
        entry_index: usize,
        source_edits: Vec<SourceEdit>,
        before_rope: DocumentRope,
        staged_after: DocumentRope,
        selection_after: SelectionMetadata,
        of_transaction: TransactionId,
    ) -> Self {
        let ordered: Vec<(usize, SourceEdit)> = source_edits.iter().cloned().enumerate().collect();
        Self {
            binding,
            kind: PublicationKind::RedoReplay { entry_index },
            ordered_edits: ordered,
            source_edits,
            staged: StagedSourceView::new(before_rope, staged_after),
            restore_plan: HistoryRestorePlan::Redo { selection_after },
            forward_transaction: None,
            descriptor_before_rope: None,
            single_edit_points: None,
            replay_of: Some(of_transaction),
        }
    }

    /// Which publication path produced this token.
    #[must_use]
    pub fn kind(&self) -> PublicationKind {
        self.kind
    }

    /// Owned staged before/after ropes for worker inspection.
    #[must_use]
    pub fn staged_source(&self) -> &StagedSourceView {
        &self.staged
    }

    /// Ordered edits in before-source coordinates. Core uses the same edits
    /// that finalize will commit to transform its owned UI selection.
    #[must_use]
    pub fn source_edits(&self) -> &[SourceEdit] {
        &self.source_edits
    }

    /// Selection metadata side to install after finalize (undo/redo paths).
    #[must_use]
    pub fn restore_plan(&self) -> &HistoryRestorePlan {
        &self.restore_plan
    }

    /// Replace a forward token's selection pair after inspecting its staged
    /// source. Validation runs against the owned before/after ropes and updates
    /// both the persisted journal and the forward transaction atomically.
    /// The caller supplies any grapheme repair; this document layer checks
    /// scalar boundaries and does not depend on projection.
    ///
    /// # Errors
    ///
    /// Rejects replay tokens or invalid selection pairs without changing the
    /// existing prepared token.
    ///
    /// # Panics
    /// Panics if an internal forward token lacks its transaction. Private
    /// constructors maintain this invariant.
    pub fn rebind_forward_selection(
        &mut self,
        pair: SelectionMetadataPair,
    ) -> Result<(), CommitRejection> {
        if self.kind != PublicationKind::Forward
            || self
                .forward_transaction
                .as_ref()
                .is_some_and(|tx| matches!(&tx.origin, MutationOrigin::Undo | MutationOrigin::Redo))
        {
            return Err(CommitRejection::SelectionRebindRequiresForward);
        }
        let journal = history_selection::validate_commit_selection_prepublication(
            &pair,
            self.staged.before_rope(),
            self.staged.after_rope(),
        )
        .map_err(|reason| CommitRejection::SelectionMetadataInvalid { reason })?;
        let restore_plan = if journal.selection_before == SelectionMetadata::Absent
            && journal.selection_after == SelectionMetadata::Absent
        {
            HistoryRestorePlan::ForwardAbsent
        } else {
            HistoryRestorePlan::ForwardJournal(journal)
        };
        self.forward_transaction
            .as_mut()
            .expect("forward publication carries transaction")
            .metadata
            .selection = pair;
        self.restore_plan = restore_plan;
        Ok(())
    }

    /// Test-only binding at an otherwise unreachable exhaustion boundary.
    #[cfg(test)]
    pub(crate) fn test_set_binding_epoch(&mut self, epoch: u64) {
        self.binding.publication_epoch = epoch;
    }

    pub(crate) fn verify_against(
        &self,
        instance_id: &DocumentInstanceId,
        anchor_identity: &AnchorStoreIdentity,
        revision: BufferRevision,
        history_applied: usize,
        epoch: u64,
    ) -> Result<(), CommitRejection> {
        self.binding.verify(
            instance_id,
            anchor_identity,
            revision,
            history_applied,
            epoch,
        )
    }

    pub(crate) fn into_finalize_parts(self) -> PreparedPublicationParts {
        PreparedPublicationParts {
            kind: self.kind,
            ordered_edits: self.ordered_edits,
            source_edits: self.source_edits,
            restore_plan: self.restore_plan,
            forward_transaction: self.forward_transaction,
            descriptor_before_rope: self.descriptor_before_rope,
            single_edit_points: self.single_edit_points,
            replay_of: self.replay_of,
        }
    }
}

/// Gate for history prepare paths (undo/redo) without conflating with commit errors.
#[derive(Debug)]
pub enum PrepareHistoryOutcome {
    /// Empty undo/redo branch.
    NothingToDo,
    /// Stored edits no longer fit current source (pre-anchor check).
    StaleEntry {
        /// Recorded range that no longer fits.
        byte_range: Range<usize>,
        /// Document length checked against.
        len_bytes: usize,
    },
    /// Token ready for worker inspection and finalize.
    Ready(Box<PreparedPublication>),
}

/// Document-layer finalize result — metadata for core; not UI `SelectionState`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicationOutcome {
    /// Commit metadata from the publication boundary.
    pub commit: CommitResult,
    /// Selection restore side for undo/redo; [`SelectionRestore::Absent`] on forward commits.
    pub restored_selection: SelectionRestore,
}

pub(crate) fn staged_after_rope(
    before: &DocumentRope,
    edits: &[SourceEdit],
) -> Result<DocumentRope, crate::ByteRangeError> {
    history_selection::apply_edits_to_staged_rope(before, edits)
}

pub(crate) fn clone_staged_view(
    before: &DocumentRope,
    edits: &[SourceEdit],
) -> Result<StagedSourceView, CommitRejection> {
    let after =
        staged_after_rope(before, edits).map_err(|error| CommitRejection::InvalidOperation {
            index: 0,
            reason: crate::OpRejection::BadRange(error),
        })?;
    Ok(StagedSourceView::new(before.clone(), after))
}

/// Stale-entry precheck shared by undo/redo prepare (no anchor minting).
pub(crate) fn stale_entry_range(rope: &DocumentRope, edits: &[SourceEdit]) -> Option<Range<usize>> {
    for edit in edits {
        let range = &edit.byte_range;
        if range.start > range.end
            || range.end > rope.len_bytes()
            || !rope.is_char_boundary(range.start)
            || !rope.is_char_boundary(range.end)
        {
            return Some(range.clone());
        }
    }
    None
}
