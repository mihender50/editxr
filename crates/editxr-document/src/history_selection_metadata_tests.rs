//! HISTORY-META-U0 v5 tests: prepublication validation, coordinate spaces, undo/redo retrieval.
//!
//! Spec refs: ADR-006 undo/redo coordinate-space rule; ADR-004 journal atomicity.
//! EARS: partial toward `F-008-UBI-02` — metadata capture/retrieval only; no grapheme
//! repair, cursor installation, or UI conformance claims.
//!
//! **Candidate tests** — merge into `editxr-document/src/` after `lib.patch` integration.
//! Not executed in this scratch packet.

use super::*;

use crate::history_selection::{
    apply_edits_to_staged_rope, validate_commit_selection_prepublication, SelectionRestore,
};
use crate::selection_snapshot::{
    validate_commit_selection_pair, validate_snapshot, SelectionDirection, SelectionEndpoint,
    SelectionMetadata, SelectionMetadataPair, SelectionPairValidationError, SelectionSnapshot,
    SelectionValidationError,
};

fn doc(text: &str) -> (DocumentState, AnchorTable) {
    let state = DocumentState::new(DocumentRope::from_bytes(text.as_bytes()).expect("utf-8"));
    let mut anchors = AnchorTable::new();
    let mut offsets: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    offsets.push(text.len());
    for (i, offset) in offsets.into_iter().enumerate() {
        anchors.insert_byte_offset(&format!("a{i}"), offset);
    }
    (state, anchors)
}

fn anchor(id: &str) -> AnchorRef {
    AnchorRef {
        anchor_id: AnchorId(id.to_owned()),
        affinity: Affinity::After,
    }
}

fn insert_at(id: &str, text: &str) -> EditOp {
    EditOp::InsertText {
        at: anchor(id),
        text: text.to_owned(),
    }
}

fn tx(id: &str, base: BufferRevision, ops: Vec<EditOp>) -> Transaction {
    Transaction {
        id: TransactionId(id.to_owned()),
        origin: MutationOrigin::HumanInput,
        base_revision: base,
        ops,
        metadata: TransactionMetadata::default(),
    }
}

fn tx_with_selection(
    id: &str,
    base: BufferRevision,
    ops: Vec<EditOp>,
    origin: MutationOrigin,
    selection: SelectionMetadataPair,
) -> Transaction {
    Transaction {
        id: TransactionId(id.to_owned()),
        origin,
        base_revision: base,
        ops,
        metadata: TransactionMetadata {
            label: None,
            selection,
        },
    }
}

fn caret(offset: usize) -> SelectionSnapshot {
    SelectionSnapshot::caret_at(offset, Affinity::After)
}

fn anchor_byte_offsets(anchors: &AnchorTable, ids: &[&str]) -> Vec<(String, usize)> {
    ids.iter()
        .map(|id| {
            let pos = anchors
                .resolve(&AnchorId(id.to_string()))
                .expect("anchor must exist");
            match pos {
                LogicalPosition::ByteOffset(offset) => (id.to_string(), offset),
                other @ LogicalPosition::BlockRelative { .. } => {
                    panic!("expected byte offset anchor, got {other:?}")
                }
            }
        })
        .collect()
}

#[derive(Clone)]
struct CommitSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    applied_count: usize,
    redo_len: usize,
    anchor_offsets: Vec<(String, usize)>,
    applied_entries: Vec<HistoryEntry>,
    redo_entries: Vec<HistoryEntry>,
}

fn snapshot_state(
    state: &DocumentState,
    anchors: &AnchorTable,
    anchor_ids: &[&str],
) -> CommitSnapshot {
    CommitSnapshot {
        bytes: state.rope().to_bytes(),
        revision: state.revision(),
        applied_count: state.history().applied().len(),
        redo_len: state.history().redoable().len(),
        anchor_offsets: anchor_byte_offsets(anchors, anchor_ids),
        applied_entries: state.history().applied().to_vec(),
        redo_entries: state.history().redoable().to_vec(),
    }
}

fn assert_state_unchanged(before: &CommitSnapshot, after: &CommitSnapshot) {
    assert_eq!(
        after.bytes, before.bytes,
        "canonical source must not change"
    );
    assert_eq!(after.revision, before.revision, "revision must not change");
    assert_eq!(
        after.applied_count, before.applied_count,
        "applied population must not change"
    );
    assert_eq!(
        after.redo_len, before.redo_len,
        "redo branch must not change"
    );
    assert_eq!(
        after.applied_entries, before.applied_entries,
        "applied journal entries must not change"
    );
    assert_eq!(
        after.redo_entries, before.redo_entries,
        "redo branch journal entries must not change"
    );
    assert_eq!(
        after.anchor_offsets, before.anchor_offsets,
        "anchor positions must not change"
    );
}

fn selection_pair(before_offset: usize, after_offset: usize) -> SelectionMetadataPair {
    SelectionMetadataPair {
        before: SelectionMetadata::Present(caret(before_offset)),
        after: SelectionMetadata::Present(caret(after_offset)),
    }
}

/// Valid Present pair from actual before-source length and staged after-source length
/// (single-byte insert). Offsets are scalar boundaries for ASCII seed inserts.
fn derived_present_pair(
    before_len: usize,
    after_len: usize,
    seed_index: usize,
) -> SelectionMetadataPair {
    assert!(before_len > 0, "empty document cannot seed metadata");
    assert!(
        after_len > before_len,
        "staged source must grow for insert seed"
    );
    let before_offset = match seed_index {
        0 => usize::from(before_len >= 2),
        _ => 0,
    };
    let after_offset = after_len
        .saturating_sub(1)
        .max(before_offset.saturating_add(1));
    assert!(
        before_offset <= before_len && after_offset <= after_len,
        "derived offsets must fit source spaces"
    );
    selection_pair(before_offset, after_offset)
}

/// Staged after-source length for the preservation rejection fixtures: single-byte
/// `insert_at("a0", "X")` on the current before-source.
fn single_byte_insert_at_start_staged_len(before_source_len: usize) -> usize {
    before_source_len + 1
}

/// Subject rejection control: invalid before offset; after offset valid in staged space.
fn invalid_before_subject_pair(
    before_source_len: usize,
    staged_after_len: usize,
) -> SelectionMetadataPair {
    SelectionMetadataPair {
        before: SelectionMetadata::Present(caret(before_source_len.saturating_add(100))),
        after: SelectionMetadata::Present(caret(staged_after_len)),
    }
}

/// Subject rejection control: before offset valid in before-source; invalid after offset.
fn invalid_after_subject_pair(
    before_source_len: usize,
    staged_after_len: usize,
) -> SelectionMetadataPair {
    assert!(before_source_len > 0, "before-source must be non-empty");
    SelectionMetadataPair {
        before: SelectionMetadata::Present(caret(0)),
        after: SelectionMetadata::Present(caret(staged_after_len.saturating_add(100))),
    }
}

/// Two forward commits with distinct Present metadata; undo the second so applied
/// and redo branches both retain populated selection snapshots.
fn seed_populated_redo_branch(state: &mut DocumentState, anchors: &mut AnchorTable) {
    let before_len_1 = state.rope().len_bytes();
    let after_len_1 = before_len_1 + 1;
    state
        .commit(
            &tx_with_selection(
                "seed1",
                state.revision(),
                vec![insert_at("a0", "X")],
                MutationOrigin::HumanInput,
                derived_present_pair(before_len_1, after_len_1, 0),
            ),
            anchors,
        )
        .expect("first seeded commit with metadata");
    let before_len_2 = state.rope().len_bytes();
    let after_len_2 = before_len_2 + 1;
    state
        .commit(
            &tx_with_selection(
                "seed2",
                state.revision(),
                vec![insert_at("a1", "Y")],
                MutationOrigin::HumanInput,
                derived_present_pair(before_len_2, after_len_2, 1),
            ),
            anchors,
        )
        .expect("second seeded commit with metadata");
    state.undo(anchors).expect("undo second seeded commit");
    assert_eq!(
        state.history().applied().len(),
        1,
        "applied branch holds first commit"
    );
    assert_eq!(
        state.history().redoable().len(),
        1,
        "redo branch holds second commit"
    );
    for (label, entry) in [
        ("applied", &state.history().applied()[0]),
        ("redo", &state.history().redoable()[0]),
    ] {
        assert!(
            matches!(entry.selection_before, SelectionMetadata::Present(_)),
            "{label} entry must retain Present selection_before"
        );
        assert!(
            matches!(entry.selection_after, SelectionMetadata::Present(_)),
            "{label} entry must retain Present selection_after"
        );
    }
}

/// Localized negative discriminator (unexecuted against product): proves preservation
/// assertions fail when redo metadata is cleared to Absent.
#[test]
fn preservation_discriminator_detects_cleared_redo_metadata() {
    let (mut state, mut anchors) = doc("abcd");
    seed_populated_redo_branch(&mut state, &mut anchors);
    let before = snapshot_state(&state, &anchors, &["a0", "a1", "a2", "a3", "a4"]);
    let mut cleared = before.clone();
    cleared.redo_entries[0].selection_before = SelectionMetadata::Absent;
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert_state_unchanged(&before, &cleared);
    }));
    assert!(
        failed.is_err(),
        "discriminator must fail when redo Present metadata is cleared to Absent"
    );
}

// --- ADR-006 coordinate-space oracle (external path, scalar-validated) --------

#[test]
fn undo_and_redo_restore_stored_coordinates_without_a_second_transform() {
    let (mut state, mut anchors) = doc("abcd");
    let revision = state.revision();

    let selection = SelectionMetadataPair {
        before: SelectionMetadata::Present(caret(3)),
        after: SelectionMetadata::Present(caret(5)),
    };

    state
        .commit(
            &tx_with_selection(
                "t1",
                revision,
                vec![insert_at("a0", "XX")],
                MutationOrigin::HumanInput,
                selection,
            ),
            &mut anchors,
        )
        .expect("forward commit with metadata");

    assert_eq!(state.rope().to_bytes(), b"XXabcd");

    let undo = state.undo(&mut anchors).expect("undo");
    let HistoryOutcome::Committed {
        result: _,
        restored_selection,
    } = undo
    else {
        panic!("expected committed undo, got {undo:?}");
    };
    assert_eq!(state.rope().to_bytes(), b"abcd");
    assert_eq!(
        restored_selection,
        SelectionRestore::Snapshot(caret(3)),
        "undo installs selection_before in resulting source — not inverse-transformed 1"
    );

    let redo = state.redo(&mut anchors).expect("redo");
    let HistoryOutcome::Committed {
        result: _,
        restored_selection,
    } = redo
    else {
        panic!("expected committed redo, got {redo:?}");
    };
    assert_eq!(state.rope().to_bytes(), b"XXabcd");
    assert_eq!(
        restored_selection,
        SelectionRestore::Snapshot(caret(5)),
        "redo installs selection_after in resulting source — not forward-transformed 7"
    );
}

#[test]
fn forward_commit_persists_before_and_after_snapshots_on_the_entry() {
    let (mut state, mut anchors) = doc("abcd");
    let revision = state.revision();
    let before = caret(2);
    let after = caret(6);

    state
        .commit(
            &tx_with_selection(
                "t1",
                revision,
                vec![insert_at("a0", "XX")],
                MutationOrigin::HumanInput,
                SelectionMetadataPair {
                    before: SelectionMetadata::Present(before.clone()),
                    after: SelectionMetadata::Present(after.clone()),
                },
            ),
            &mut anchors,
        )
        .expect("commit");

    let entry = &state.history().applied()[0];
    assert_eq!(entry.selection_before, SelectionMetadata::Present(before));
    assert_eq!(entry.selection_after, SelectionMetadata::Present(after));
}

// --- Absence contract ---------------------------------------------------------

#[test]
fn default_metadata_commits_with_explicit_absence_on_both_sides() {
    let (mut state, mut anchors) = doc("hi");
    let revision = state.revision();

    state
        .commit(
            &tx("t1", revision, vec![insert_at("a1", "X")]),
            &mut anchors,
        )
        .expect("commit without selection metadata");

    let entry = &state.history().applied()[0];
    assert_eq!(entry.selection_before, SelectionMetadata::Absent);
    assert_eq!(entry.selection_after, SelectionMetadata::Absent);

    let undo = state.undo(&mut anchors).expect("undo");
    let HistoryOutcome::Committed {
        restored_selection, ..
    } = undo
    else {
        panic!("expected committed undo");
    };
    assert_eq!(restored_selection, SelectionRestore::Absent);
}

// --- HM-01: prepublication rejection preserves canonical state ----------------

#[test]
fn incomplete_selection_metadata_rejects_before_any_mutation() {
    let (mut state, mut anchors) = doc("abcd");
    seed_populated_redo_branch(&mut state, &mut anchors);
    let revision = state.revision();
    let before = snapshot_state(&state, &anchors, &["a0", "a1", "a2", "a3", "a4"]);

    let err = state
        .commit(
            &tx_with_selection(
                "t1",
                revision,
                vec![insert_at("a0", "X")],
                MutationOrigin::HumanInput,
                SelectionMetadataPair {
                    before: SelectionMetadata::Present(caret(1)),
                    after: SelectionMetadata::Absent,
                },
            ),
            &mut anchors,
        )
        .expect_err("one-sided metadata must reject");

    assert!(matches!(
        err,
        CommitRejection::SelectionMetadataInvalid {
            reason: SelectionPairValidationError::Incomplete,
        }
    ));
    assert_state_unchanged(
        &before,
        &snapshot_state(&state, &anchors, &["a0", "a1", "a2", "a3", "a4"]),
    );
}

#[test]
fn invalid_before_metadata_rejects_before_any_mutation() {
    let text = "ab";
    let (mut state, mut anchors) = doc(text);
    seed_populated_redo_branch(&mut state, &mut anchors);
    let revision = state.revision();
    let before_source_len = state.rope().len_bytes();
    let staged_after_len = single_byte_insert_at_start_staged_len(before_source_len);
    let before = snapshot_state(&state, &anchors, &["a0", "a1", "a2"]);

    let err = state
        .commit(
            &tx_with_selection(
                "t1",
                revision,
                vec![insert_at("a0", "X")],
                MutationOrigin::HumanInput,
                invalid_before_subject_pair(before_source_len, staged_after_len),
            ),
            &mut anchors,
        )
        .expect_err("before offset out of bounds in before-source space");

    assert!(matches!(
        err,
        CommitRejection::SelectionMetadataInvalid {
            reason: SelectionPairValidationError::InvalidBefore { .. },
        }
    ));
    assert_state_unchanged(
        &before,
        &snapshot_state(&state, &anchors, &["a0", "a1", "a2"]),
    );
}

#[test]
fn invalid_after_metadata_rejects_before_any_mutation() {
    let (mut state, mut anchors) = doc("ab");
    seed_populated_redo_branch(&mut state, &mut anchors);
    let revision = state.revision();
    let before_source_len = state.rope().len_bytes();
    let staged_after_len = single_byte_insert_at_start_staged_len(before_source_len);
    let before = snapshot_state(&state, &anchors, &["a0", "a1", "a2"]);

    let err = state
        .commit(
            &tx_with_selection(
                "t1",
                revision,
                vec![insert_at("a0", "X")],
                MutationOrigin::HumanInput,
                invalid_after_subject_pair(before_source_len, staged_after_len),
            ),
            &mut anchors,
        )
        .expect_err("after offset beyond staged after-source length");

    assert!(matches!(
        err,
        CommitRejection::SelectionMetadataInvalid {
            reason: SelectionPairValidationError::InvalidAfter { .. },
        }
    ));
    assert_state_unchanged(
        &before,
        &snapshot_state(&state, &anchors, &["a0", "a1", "a2"]),
    );
}

// --- HM-02: separate before/after coordinate spaces ---------------------------

#[test]
fn multibyte_before_boundary_valid_in_before_source_accepts_pair() {
    let before_rope = DocumentRope::from_bytes(b"ab").expect("utf-8");
    let edits = vec![SourceEdit {
        byte_range: 0..0,
        removed: String::new(),
        inserted: "\u{00e9}".to_owned(),
    }];
    let staged = apply_edits_to_staged_rope(&before_rope, &edits).expect("stage insert");
    assert_eq!(staged.to_bytes(), b"\xc3\xa9ab");

    let pair = SelectionMetadataPair {
        before: SelectionMetadata::Present(caret(1)),
        after: SelectionMetadata::Present(caret(3)),
    };
    validate_commit_selection_prepublication(&pair, &before_rope, &staged)
        .expect("before caret at byte 1 is valid in ab; after caret valid in staged source");
}

#[test]
fn multibyte_invalid_before_boundary_rejects_even_when_valid_in_after_source() {
    let before_rope = DocumentRope::from_bytes("\u{00e9}a".as_bytes()).expect("utf-8");
    let edits = vec![SourceEdit {
        byte_range: 0..0,
        removed: String::new(),
        inserted: "x".to_owned(),
    }];
    let staged = apply_edits_to_staged_rope(&before_rope, &edits).expect("stage insert");
    assert!(
        staged.is_char_boundary(1),
        "byte 1 becomes a boundary only after insert"
    );

    let pair = SelectionMetadataPair {
        before: SelectionMetadata::Present(caret(1)),
        after: SelectionMetadata::Present(caret(3)),
    };
    let err = validate_commit_selection_prepublication(&pair, &before_rope, &staged).unwrap_err();
    assert!(matches!(
        err,
        SelectionPairValidationError::InvalidBefore {
            error: SelectionValidationError::NotScalarBoundary { .. },
        }
    ));
}

// --- HM-03: direction byte-order consistency ----------------------------------

#[test]
fn forward_direction_requires_anchor_before_active_byte() {
    let snapshot = SelectionSnapshot {
        anchor: SelectionEndpoint {
            byte_offset: 3,
            affinity: Affinity::After,
        },
        active: SelectionEndpoint {
            byte_offset: 1,
            affinity: Affinity::Before,
        },
        direction: SelectionDirection::Forward,
    };
    let err = validate_snapshot(&snapshot, 4, |_| true).unwrap_err();
    assert_eq!(err, SelectionValidationError::DirectionMismatch);
}

#[test]
fn backward_direction_requires_anchor_after_active_byte() {
    let snapshot = SelectionSnapshot {
        anchor: SelectionEndpoint {
            byte_offset: 1,
            affinity: Affinity::After,
        },
        active: SelectionEndpoint {
            byte_offset: 3,
            affinity: Affinity::Before,
        },
        direction: SelectionDirection::Backward,
    };
    let err = validate_snapshot(&snapshot, 4, |_| true).unwrap_err();
    assert_eq!(err, SelectionValidationError::DirectionMismatch);
}

#[test]
fn equal_byte_offsets_with_different_affinities_do_not_form_nonempty_forward_range() {
    let snapshot = SelectionSnapshot {
        anchor: SelectionEndpoint {
            byte_offset: 1,
            affinity: Affinity::After,
        },
        active: SelectionEndpoint {
            byte_offset: 1,
            affinity: Affinity::Before,
        },
        direction: SelectionDirection::Forward,
    };
    let err = validate_snapshot(&snapshot, 2, |_| true).unwrap_err();
    assert_eq!(err, SelectionValidationError::DirectionMismatch);
}

// --- HM-04: scalar-boundary negatives and positives ---------------------------

#[test]
fn interior_utf8_byte_in_multibyte_scalar_rejects_before_commit() {
    let text = "\u{00e9}z"; // C3 A9 7A
    let (mut state, mut anchors) = doc(text);
    let revision = state.revision();
    let interior = 1;

    let err = state
        .commit(
            &tx_with_selection(
                "t1",
                revision,
                vec![insert_at("a0", "X")],
                MutationOrigin::HumanInput,
                SelectionMetadataPair {
                    before: SelectionMetadata::Present(caret(interior)),
                    after: SelectionMetadata::Present(caret(3)),
                },
            ),
            &mut anchors,
        )
        .expect_err("interior UTF-8 byte is not a scalar boundary");

    assert!(matches!(
        err,
        CommitRejection::SelectionMetadataInvalid {
            reason: SelectionPairValidationError::InvalidBefore { .. },
        }
    ));
}

#[test]
fn combining_scalar_start_is_valid_scalar_boundary() {
    let text = "e\u{0301}nd";
    let rope = DocumentRope::from_bytes(text.as_bytes()).expect("utf-8");
    let combining_start = 1;
    assert!(rope.is_char_boundary(combining_start));
    validate_snapshot(&caret(combining_start), rope.len_bytes(), |o| {
        rope.is_char_boundary(o)
    })
    .expect("start of combining scalar is a valid caret");
}

#[test]
fn validate_snapshot_rejects_known_interior_multibyte_byte_unconditionally() {
    let rope = DocumentRope::from_bytes("\u{00e9}".as_bytes()).expect("utf-8");
    let interior = 1;
    assert!(!rope.is_char_boundary(interior));
    let err = validate_snapshot(&caret(interior), rope.len_bytes(), |o| {
        rope.is_char_boundary(o)
    })
    .unwrap_err();
    assert!(matches!(
        err,
        SelectionValidationError::NotScalarBoundary { .. }
    ));
}

#[test]
fn validate_commit_selection_pair_never_synthesizes_a_missing_side() {
    let pair = SelectionMetadataPair {
        before: SelectionMetadata::Present(caret(0)),
        after: SelectionMetadata::Absent,
    };
    let err = validate_commit_selection_pair(&pair, 4, 6, |_| true, |_| true).unwrap_err();
    assert_eq!(err, SelectionPairValidationError::Incomplete);
}

// --- Redo truncation preserves linearity --------------------------------------

#[test]
fn divergent_commit_truncates_redo_branch_and_its_selection_metadata() {
    let (mut state, mut anchors) = doc("abcd");
    let revision = state.revision();

    state
        .commit(
            &tx_with_selection(
                "t1",
                revision,
                vec![insert_at("a0", "XX")],
                MutationOrigin::HumanInput,
                SelectionMetadataPair {
                    before: SelectionMetadata::Present(caret(3)),
                    after: SelectionMetadata::Present(caret(5)),
                },
            ),
            &mut anchors,
        )
        .expect("first commit");

    state.undo(&mut anchors).expect("undo");
    assert!(state.history().can_redo());

    let revision = state.revision();
    state
        .commit(
            &tx("t2", revision, vec![insert_at("a1", "yy")]),
            &mut anchors,
        )
        .expect("divergent commit");

    assert!(!state.history().can_redo());
    assert_eq!(state.history().redoable().len(), 0);

    let redo = state.redo(&mut anchors).expect("redo after truncate");
    assert_eq!(redo, HistoryOutcome::NothingToDo);
}

// --- External / Agent-origin path ---------------------------------------------

#[test]
fn agent_origin_commit_stores_independent_before_and_after_coords() {
    let (mut state, mut anchors) = doc("abcd");
    let revision = state.revision();

    state
        .commit(
            &tx_with_selection(
                "remote",
                revision,
                vec![insert_at("a0", "Z")],
                MutationOrigin::Agent {
                    client_id: ClientId("mcp-test".to_owned()),
                },
                SelectionMetadataPair {
                    before: SelectionMetadata::Present(caret(3)),
                    after: SelectionMetadata::Present(caret(4)),
                },
            ),
            &mut anchors,
        )
        .expect("agent-origin commit");

    let undo = state.undo(&mut anchors).expect("undo");
    let HistoryOutcome::Committed {
        restored_selection, ..
    } = undo
    else {
        panic!("expected committed undo");
    };
    assert_eq!(restored_selection, SelectionRestore::Snapshot(caret(3)));
}

// --- Non-range selection snapshot shape ---------------------------------------

#[test]
fn non_collapsed_snapshot_round_trips_through_undo() {
    let (mut state, mut anchors) = doc("hello");
    let revision = state.revision();
    let range = SelectionSnapshot {
        anchor: SelectionEndpoint {
            byte_offset: 1,
            affinity: Affinity::After,
        },
        active: SelectionEndpoint {
            byte_offset: 4,
            affinity: Affinity::Before,
        },
        direction: SelectionDirection::Forward,
    };
    let after_range = SelectionSnapshot {
        anchor: SelectionEndpoint {
            byte_offset: 3,
            affinity: Affinity::After,
        },
        active: SelectionEndpoint {
            byte_offset: 6,
            affinity: Affinity::Before,
        },
        direction: SelectionDirection::Forward,
    };

    state
        .commit(
            &tx_with_selection(
                "t1",
                revision,
                vec![insert_at("a0", "XX")],
                MutationOrigin::HumanInput,
                SelectionMetadataPair {
                    before: SelectionMetadata::Present(range.clone()),
                    after: SelectionMetadata::Present(after_range.clone()),
                },
            ),
            &mut anchors,
        )
        .expect("commit");

    let undo = state.undo(&mut anchors).expect("undo");
    let HistoryOutcome::Committed {
        restored_selection, ..
    } = undo
    else {
        panic!("expected committed undo");
    };
    assert_eq!(restored_selection, SelectionRestore::Snapshot(range));
}
