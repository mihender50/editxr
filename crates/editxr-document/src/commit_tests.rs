//! TASK-001b tests: the commit path — revision sequencing, validate-before-
//! apply atomicity, revision conflict, and inverse derivation.
//!
//! Spec refs: EARS-UBI-003, EARS-UBI-004, EARS-ACP-005, EARS-UNW-003,
//! F-043-UNW-01.
//! Scenarios: S-W1-02 (partial), S-W1-03 (partial), S-W1-PROP-01,
//! S-W1-PROP-02, S-W1-PROP-03.
//! Design refs: spec §8.3 l. 607-623 (steps 1, 2, 3, 4, 6, 13 and l. 623);
//! §4 INV-004 l. 285, INV-005 l. 289, INV-006 l. 293-297, INV-011 l. 317;
//! §7.1 l. 484-494; §16.1 l. 941-942; §32.2 l. 3375, l. 3378, l. 3379;
//! annex R-002 l. 8381; annex application errors l. 8033, l. 8036;
//! annex success payload l. 8020-8026; annex save concurrency l. 7619-7621;
//! ADR-004 Decision points 2, 3, 6, 7.
//!
//! Atomicity has no ARCH anchor of its own (constitution OQ-003, resolved by
//! founder ruling R4: tag provisionally to the nearest anchor with a note).
//! The atomicity tests here are `@anchor:ARCH-1 (prov.)`; the revision tests
//! are `@anchor:ARCH-5`, the conflict tests `@anchor:ARCH-6`, and the
//! single-writer surface test `@anchor:ARCH-4`.
//!
//! Spec line numbers are those on `main` at `62e471a`. The task contract's
//! annex citations are stale by +3 (plan §6/F1); these are the current ones.

use super::*;
use proptest::prelude::*;

/// A document plus a table binding `a0..aN` to every `char` boundary in it,
/// so a test can address any position by anchor without an anchor store.
fn doc(text: &str) -> (DocumentState, AnchorTable) {
    let state = DocumentState::new(DocumentRope::from_bytes(text.as_bytes()).expect("utf-8"));
    let mut anchors = AnchorTable::new();
    for (i, offset) in boundaries(text).into_iter().enumerate() {
        anchors.insert_byte_offset(&format!("a{i}"), offset);
    }
    (state, anchors)
}

/// Every `char` boundary of `text`, ascending, including 0 and `len()`.
fn boundaries(text: &str) -> Vec<usize> {
    let mut v: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    v.push(text.len());
    v
}

fn anchor(id: &str) -> AnchorRef {
    AnchorRef {
        anchor_id: AnchorId(id.to_owned()),
        affinity: Affinity::After,
    }
}

fn range(start: &str, end: &str) -> AnchorRange {
    AnchorRange {
        start: anchor(start),
        end: anchor(end),
    }
}

fn insert_at(id: &str, text: &str) -> EditOp {
    EditOp::InsertText {
        at: anchor(id),
        text: text.to_owned(),
    }
}

fn tx(base: BufferRevision, ops: Vec<EditOp>) -> Transaction {
    Transaction {
        id: TransactionId("tx-1".into()),
        origin: MutationOrigin::HumanInput,
        base_revision: base,
        ops,
        metadata: TransactionMetadata::default(),
    }
}

/// Applies `edits` to `rope` the way `commit` does — descending, so pre-edit
/// offsets stay valid. In-crate because the three mutators are `pub(crate)`
/// (INV-004 l. 285): there is deliberately no public way to do this.
fn apply_all(rope: &mut DocumentRope, edits: &[SourceEdit]) {
    for edit in edits.iter().rev() {
        rope.replace(edit.byte_range.clone(), &edit.inserted)
            .expect("edits were computed against this document");
    }
}

// --- Revision sequencing (INV-005 l. 289, EARS-UBI-004) -------------------

/// @anchor:ARCH-5. INV-005 l. 289 / §8.3 step 6 l. 614 / §32.2 l. 3378.
#[test]
fn commit_increments_revision_exactly_once() {
    let (mut state, mut anchors) = doc("AB");
    assert_eq!(state.revision(), BufferRevision::INITIAL);
    let result = state
        .commit(
            &tx(BufferRevision::INITIAL, vec![insert_at("a1", "X")]),
            &mut anchors,
        )
        .expect("valid transaction");
    assert_eq!(result.previous_revision, BufferRevision::INITIAL);
    assert_eq!(result.revision, BufferRevision::INITIAL.next());
    assert_eq!(state.revision(), BufferRevision::INITIAL.next());
    assert_eq!(state.rope().to_bytes(), b"AXB");
}

/// @anchor:ARCH-5. §16.1 steps 6-7 l. 941-942; spec l. 494.
#[test]
fn a_new_document_is_clean_at_revision_zero() {
    let (state, _) = doc("A");
    assert_eq!(state.revision(), BufferRevision::INITIAL);
    assert_eq!(state.saved_revision(), BufferRevision::INITIAL);
    assert!(state.is_clean());
}

/// @anchor:ARCH-5. Spec l. 494: `revision == saved_revision` means clean, so a
/// commit makes the buffer dirty and never advances `saved_revision`
/// (annex l. 7619-7621).
#[test]
fn a_commit_makes_the_document_dirty_and_leaves_saved_revision_alone() {
    let (mut state, mut anchors) = doc("A");
    state
        .commit(
            &tx(BufferRevision::INITIAL, vec![insert_at("a0", "Z")]),
            &mut anchors,
        )
        .expect("valid transaction");
    assert_eq!(state.saved_revision(), BufferRevision::INITIAL);
    assert!(!state.is_clean());
}

/// @anchor:ARCH-5. A rejected transaction is not a committed mutation, so
/// INV-005 l. 289 gives it no increment.
#[test]
fn a_rejected_transaction_leaves_the_revision_unchanged() {
    let (mut state, mut anchors) = doc("AB");
    let before = state.revision();
    let err = state
        .commit(
            &tx(BufferRevision::INITIAL.next(), vec![insert_at("a1", "X")]),
            &mut anchors,
        )
        .expect_err("stale base revision");
    assert!(matches!(err, CommitRejection::RevisionConflict { .. }));
    assert_eq!(state.revision(), before);
    assert_eq!(state.rope().to_bytes(), b"AB");
}

// --- Revision conflict (INV-006 l. 293-297, EARS-ACP-005, EARS-UNW-003) ---

/// @anchor:ARCH-6. INV-006 l. 293-297; the rejection carries both revisions so
/// Wave 7 can build §19.5 l. 1173-1178's `1001` payload (annex l. 8033).
#[test]
fn a_stale_base_revision_is_rejected_carrying_the_actual_revision() {
    let (mut state, mut anchors) = doc("AB");
    state
        .commit(
            &tx(BufferRevision::INITIAL, vec![insert_at("a1", "X")]),
            &mut anchors,
        )
        .expect("first commit");
    let err = state
        .commit(
            &tx(BufferRevision::INITIAL, vec![insert_at("a1", "Y")]),
            &mut anchors,
        )
        .expect_err("base revision is now stale");
    assert_eq!(
        err,
        CommitRejection::RevisionConflict {
            expected_revision: BufferRevision::INITIAL,
            actual_revision: BufferRevision::INITIAL.next(),
        }
    );
    assert_eq!(state.rope().to_bytes(), b"AXB");
    assert_eq!(state.revision(), BufferRevision::INITIAL.next());
}

/// @anchor:ARCH-6. INV-006 l. 297 forbids a silent rebase; a base revision
/// ahead of the document is just as much a conflict as one behind it.
#[test]
fn a_base_revision_ahead_of_the_document_is_also_a_conflict() {
    let (mut state, mut anchors) = doc("AB");
    let err = state
        .commit(
            &tx(BufferRevision::INITIAL.next(), vec![insert_at("a1", "X")]),
            &mut anchors,
        )
        .expect_err("base revision is in the future");
    assert_eq!(
        err,
        CommitRejection::RevisionConflict {
            expected_revision: BufferRevision::INITIAL.next(),
            actual_revision: BufferRevision::INITIAL,
        }
    );
}

/// @anchor:ARCH-6. The revision check is step 1 (l. 609): it runs before
/// operation validation, so a conflicting transaction full of nonsense
/// operations still reports the conflict.
#[test]
fn the_revision_check_precedes_operation_validation() {
    let (mut state, mut anchors) = doc("AB");
    let err = state
        .commit(
            &tx(
                BufferRevision::INITIAL.next(),
                vec![insert_at("no-such-anchor", "X")],
            ),
            &mut anchors,
        )
        .expect_err("conflict");
    assert!(matches!(err, CommitRejection::RevisionConflict { .. }));
}

// --- Atomicity (annex R-002 l. 8381, §8.3 l. 623) -------------------------

/// @anchor:ARCH-1 (prov.), constitution OQ-003 (founder ruling R4).
/// The negative test the contract names: a transaction whose *second*
/// operation is invalid after a valid first one leaves the rope
/// byte-identical. F-043-UNW-01, and later F-008-UNW-01.
#[test]
fn a_second_invalid_op_leaves_the_rope_byte_identical() {
    let (mut state, mut anchors) = doc("AB");
    let before = state.rope().to_bytes();
    let err = state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![insert_at("a0", "X"), insert_at("ghost", "Y")],
            ),
            &mut anchors,
        )
        .expect_err("second op is invalid");
    assert_eq!(
        err,
        CommitRejection::InvalidOperation {
            index: 1,
            reason: OpRejection::UnknownAnchor {
                anchor_id: AnchorId("ghost".into())
            },
        }
    );
    assert_eq!(state.rope().to_bytes(), before);
    assert_eq!(state.revision(), BufferRevision::INITIAL);
}

/// @anchor:ARCH-1 (prov.). The same, with the invalid operation last of many.
#[test]
fn a_late_invalid_op_leaves_a_long_transaction_unapplied() {
    let (mut state, mut anchors) = doc("Hello, world");
    let before = state.rope().to_bytes();
    let mut ops: Vec<EditOp> = (0..5).map(|i| insert_at(&format!("a{i}"), "!")).collect();
    ops.push(EditOp::DeleteRange {
        range: range("a0", "nope"),
    });
    let err = state
        .commit(&tx(BufferRevision::INITIAL, ops), &mut anchors)
        .expect_err("last op is invalid");
    assert!(matches!(
        err,
        CommitRejection::InvalidOperation { index: 5, .. }
    ));
    assert_eq!(state.rope().to_bytes(), before);
    assert_eq!(state.revision(), BufferRevision::INITIAL);
}

/// @anchor:ARCH-1 (prov.). Atomicity of a step-3 *range* failure, not a
/// step-2 resolution failure (PR #20 Sentinel F-01). Edits are applied
/// descending, so if range validation migrated from step 3 into step 4 the
/// valid high-offset op would apply first and the bad low-offset op would
/// fail afterwards, leaving `"éZZZZY"` behind an `Err`. The two atomicity
/// tests above cannot see that: an unknown anchor fails before any edit is
/// computed, so nothing can precede it. Annex R-002 l. 8381, §8.3 l. 623.
#[test]
fn a_bad_low_offset_op_does_not_let_a_valid_high_offset_op_apply() {
    let (mut state, mut anchors) = doc("éZZZZ");
    anchors.insert_byte_offset("mid", 1); // inside U+00E9
    let before = state.rope().to_bytes();
    let err = state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![insert_at("mid", "X"), insert_at("a5", "Y")],
            ),
            &mut anchors,
        )
        .expect_err("offset 1 splits U+00E9");
    assert_eq!(state.rope().to_bytes(), before, "half-applied transaction");
    assert_eq!(state.revision(), BufferRevision::INITIAL);
    assert_eq!(
        err,
        CommitRejection::InvalidOperation {
            index: 0,
            reason: OpRejection::BadRange(ByteRangeError {
                offset: 1,
                len_bytes: 6
            }),
        }
    );
}

/// @anchor:ARCH-1 (prov.). The same shape for the range operations, whose
/// bounds check lives in `range_edit` rather than `compute_edit`: a delete
/// whose start splits a `char`, followed by a valid insertion at the end.
#[test]
fn a_bad_low_range_op_does_not_let_a_valid_high_offset_op_apply() {
    let (mut state, mut anchors) = doc("éZZZZ");
    anchors.insert_byte_offset("mid", 1); // inside U+00E9
    let before = state.rope().to_bytes();
    let err = state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![
                    EditOp::DeleteRange {
                        range: range("mid", "a1"),
                    },
                    insert_at("a5", "Y"),
                ],
            ),
            &mut anchors,
        )
        .expect_err("range 1..2 starts inside U+00E9");
    assert!(matches!(
        err,
        CommitRejection::InvalidOperation {
            index: 0,
            reason: OpRejection::BadRange(_)
        }
    ));
    assert_eq!(state.rope().to_bytes(), before);
    assert_eq!(state.revision(), BufferRevision::INITIAL);
}

// --- Operation validation (§8.3 step 2 l. 610) ----------------------------

/// Annex l. 8359: an id that is not live is `1004 INVALID_ANCHOR` (l. 8036).
#[test]
fn an_unknown_anchor_is_rejected_without_mutation() {
    let (mut state, mut anchors) = doc("AB");
    let err = state
        .commit(
            &tx(BufferRevision::INITIAL, vec![insert_at("ghost", "X")]),
            &mut anchors,
        )
        .expect_err("unknown anchor");
    assert!(matches!(
        err,
        CommitRejection::InvalidOperation {
            index: 0,
            reason: OpRejection::UnknownAnchor { .. }
        }
    ));
    assert_eq!(state.rope().to_bytes(), b"AB");
}

/// Contract: this wave accepts `LogicalPosition::ByteOffset` only and rejects
/// `BlockRelative` rather than translating it (spec §7.2 l. 509-513, l. 516).
#[test]
fn a_block_relative_anchor_is_still_rejected_not_translated() {
    let (mut state, mut anchors) = doc("AB");
    anchors.insert(
        AnchorId("blk".into()),
        LogicalPosition::BlockRelative {
            block: StableBlockId("blk-1".into()),
            grapheme_offset: 0,
        },
    );
    let err = state
        .commit(
            &tx(BufferRevision::INITIAL, vec![insert_at("blk", "X")]),
            &mut anchors,
        )
        .expect_err("block-relative position");
    assert!(matches!(
        err,
        CommitRejection::InvalidOperation {
            index: 0,
            reason: OpRejection::BlockRelativePosition { .. }
        }
    ));
    assert_eq!(state.rope().to_bytes(), b"AB");
}

/// Spec §8.2 l. 603: structural operations compile to source edits — but only
/// once there is a semantic layer to compile them. TASK-003 and Wave 2.
#[test]
fn structural_and_table_ops_are_rejected_as_unsupported() {
    let unsupported = vec![
        EditOp::SetBlockKind {
            block: StableBlockId("b".into()),
            kind: BlockKind::Heading(1),
        },
        EditOp::InsertBlock {
            relation: BlockRelation::After(StableBlockId("b".into())),
            block: NewBlock {
                markdown: "## New\n".into(),
            },
        },
        EditOp::DeleteBlock {
            block: StableBlockId("b".into()),
        },
        EditOp::TableInsertRow {
            table: StableBlockId("t".into()),
            after_row: 0,
        },
        EditOp::TableDeleteRow {
            table: StableBlockId("t".into()),
            row: 0,
        },
        EditOp::TableInsertColumn {
            table: StableBlockId("t".into()),
            after_column: 0,
        },
        EditOp::TableDeleteColumn {
            table: StableBlockId("t".into()),
            column: 0,
        },
        EditOp::TableSetCell {
            table: StableBlockId("t".into()),
            row: 0,
            column: 0,
            content: "x".into(),
        },
    ];
    assert_eq!(unsupported.len(), 8, "all eight non-source ops are covered");
    for op in unsupported {
        let (mut state, mut anchors) = doc("AB");
        let err = state
            .commit(&tx(BufferRevision::INITIAL, vec![op]), &mut anchors)
            .expect_err("structural op");
        assert!(matches!(
            err,
            CommitRejection::InvalidOperation {
                index: 0,
                reason: OpRejection::UnsupportedOperation { .. }
            }
        ));
        assert_eq!(state.rope().to_bytes(), b"AB");
    }
}

/// An anchor resolving inside a multi-byte scalar is reported, never snapped.
#[test]
fn a_non_boundary_offset_is_rejected_without_mutation() {
    let (mut state, mut anchors) = doc("é");
    anchors.insert_byte_offset("mid", 1);
    let err = state
        .commit(
            &tx(BufferRevision::INITIAL, vec![insert_at("mid", "X")]),
            &mut anchors,
        )
        .expect_err("offset 1 splits U+00E9");
    assert!(matches!(
        err,
        CommitRejection::InvalidOperation {
            index: 0,
            reason: OpRejection::BadRange(_)
        }
    ));
    assert_eq!(state.rope().to_bytes(), "é".as_bytes());
}

/// An offset past the end of the document is reported (INV-011 spirit).
#[test]
fn an_out_of_bounds_offset_is_rejected_without_mutation() {
    let (mut state, mut anchors) = doc("AB");
    anchors.insert_byte_offset("far", 99);
    let err = state
        .commit(
            &tx(BufferRevision::INITIAL, vec![insert_at("far", "X")]),
            &mut anchors,
        )
        .expect_err("offset past the end");
    assert!(matches!(
        err,
        CommitRejection::InvalidOperation {
            reason: OpRejection::BadRange(_),
            ..
        }
    ));
    assert_eq!(state.rope().to_bytes(), b"AB");
}

/// A range whose end precedes its start has no meaning; it is reported, and
/// nothing is removed (F-043-UNW-01).
#[test]
fn an_inverted_anchor_range_is_rejected_without_mutation() {
    let (mut state, mut anchors) = doc("Hello");
    let err = state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![EditOp::DeleteRange {
                    range: range("a3", "a1"),
                }],
            ),
            &mut anchors,
        )
        .expect_err("inverted range");
    assert!(matches!(
        err,
        CommitRejection::InvalidOperation {
            reason: OpRejection::BadRange(_),
            ..
        }
    ));
    assert_eq!(state.rope().to_bytes(), b"Hello");
}

/// INV-005 l. 289 gives an increment to a *committed mutation*; a transaction
/// with no operations mutates nothing, so it is rejected rather than given a
/// revision that changes no bytes. Recorded as an open question in the plan.
#[test]
fn an_empty_transaction_is_rejected() {
    let (mut state, mut anchors) = doc("AB");
    let err = state
        .commit(&tx(BufferRevision::INITIAL, Vec::new()), &mut anchors)
        .expect_err("no operations");
    assert_eq!(err, CommitRejection::EmptyTransaction);
    assert_eq!(state.revision(), BufferRevision::INITIAL);
}

/// INV-011 l. 317 / annex checkpoint 3: `MAX_OPS_PER_TRANSACTION` bounds the
/// transaction, and the bound is checked before any operation is resolved.
#[test]
fn more_ops_than_the_transaction_bound_is_rejected() {
    let (mut state, mut anchors) = doc("AB");
    let ops = vec![insert_at("a0", "x"); MAX_OPS_PER_TRANSACTION + 1];
    let err = state
        .commit(&tx(BufferRevision::INITIAL, ops), &mut anchors)
        .expect_err("over the bound");
    assert_eq!(
        err,
        CommitRejection::TooManyOps {
            count: MAX_OPS_PER_TRANSACTION + 1,
            max: MAX_OPS_PER_TRANSACTION,
        }
    );
    assert_eq!(state.rope().to_bytes(), b"AB");
}

/// Exactly at the bound is accepted: the limit is inclusive.
#[test]
fn exactly_the_transaction_bound_is_accepted() {
    let (mut state, mut anchors) = doc("AB");
    let ops = vec![insert_at("a0", "x"); MAX_OPS_PER_TRANSACTION];
    let result = state
        .commit(&tx(BufferRevision::INITIAL, ops), &mut anchors)
        .expect("at the bound");
    assert_eq!(result.source_edits.len(), MAX_OPS_PER_TRANSACTION);
    assert_eq!(state.rope().len_bytes(), 2 + MAX_OPS_PER_TRANSACTION);
}

// --- Multi-operation ordering and overlap ---------------------------------

/// Every operation is resolved against the base revision (§8.3 steps 2-3
/// precede step 4), so an earlier edit never shifts a later one's offsets.
#[test]
fn every_op_addresses_the_document_at_the_base_revision() {
    let (mut state, mut anchors) = doc("ABC");
    state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![insert_at("a0", "<"), insert_at("a3", ">")],
            ),
            &mut anchors,
        )
        .expect("both ops are valid at the base revision");
    assert_eq!(state.rope().to_bytes(), b"<ABC>");
}

/// Two insertions at one position keep the order the transaction lists them
/// in. Determinism here is what makes replay reproducible (§26.1).
#[test]
fn insertions_at_one_offset_keep_transaction_order() {
    let (mut state, mut anchors) = doc("AB");
    state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![insert_at("a1", "X"), insert_at("a1", "Y")],
            ),
            &mut anchors,
        )
        .expect("valid");
    assert_eq!(state.rope().to_bytes(), b"AXYB");
}

/// Overlapping deletions have no well-defined result, so the transaction is
/// rejected whole rather than applied in some order.
#[test]
fn overlapping_ranges_are_rejected_without_mutation() {
    let (mut state, mut anchors) = doc("abcdef");
    let err = state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![
                    EditOp::DeleteRange {
                        range: range("a1", "a4"),
                    },
                    EditOp::DeleteRange {
                        range: range("a3", "a5"),
                    },
                ],
            ),
            &mut anchors,
        )
        .expect_err("ranges overlap");
    assert_eq!(
        err,
        CommitRejection::OverlappingEdits {
            first: 0,
            second: 1
        }
    );
    assert_eq!(state.rope().to_bytes(), b"abcdef");
}

/// An insertion point strictly inside a deleted range is an overlap: the
/// inserted text would have no defined fate.
#[test]
fn an_insert_inside_a_deleted_range_is_rejected() {
    let (mut state, mut anchors) = doc("abcdef");
    let err = state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![
                    EditOp::DeleteRange {
                        range: range("a1", "a4"),
                    },
                    insert_at("a2", "X"),
                ],
            ),
            &mut anchors,
        )
        .expect_err("insert falls inside the deletion");
    assert!(matches!(err, CommitRejection::OverlappingEdits { .. }));
    assert_eq!(state.rope().to_bytes(), b"abcdef");
}

/// Touching at an endpoint is not overlapping: the insert lands where the
/// deleted text used to begin.
#[test]
fn an_insert_at_a_deleted_range_endpoint_is_allowed() {
    let (mut state, mut anchors) = doc("abcdef");
    state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![
                    EditOp::DeleteRange {
                        range: range("a1", "a4"),
                    },
                    insert_at("a1", "X"),
                ],
            ),
            &mut anchors,
        )
        .expect("endpoint touch is not an overlap");
    assert_eq!(state.rope().to_bytes(), b"aXef");
}

// --- Source edits and the commit result (§8.3 steps 3 and 13) -------------

/// The result carries the annex success payload's document fields
/// (l. 8022-8024) and nothing it cannot compute in this wave.
#[test]
fn the_commit_result_carries_the_annex_success_fields() {
    let (mut state, mut anchors) = doc("abcdef");
    let result = state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![EditOp::ReplaceRange {
                    range: range("a1", "a3"),
                    text: "ZZZ".into(),
                }],
            ),
            &mut anchors,
        )
        .expect("valid");
    assert_eq!(result.transaction_id, TransactionId("tx-1".into()));
    assert_eq!(result.previous_revision, BufferRevision::INITIAL);
    assert_eq!(result.revision, BufferRevision::INITIAL.next());
    assert_eq!(
        result.source_edits,
        vec![SourceEdit {
            byte_range: 1..3,
            removed: "bc".into(),
            inserted: "ZZZ".into(),
        }]
    );
    assert_eq!(state.rope().to_bytes(), b"aZZZdef");
}

/// Reported edits are ascending by start offset and never overlap, whatever
/// order the transaction listed them in.
#[test]
fn reported_source_edits_are_ascending_and_disjoint() {
    let (mut state, mut anchors) = doc("abcdef");
    let result = state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![
                    EditOp::DeleteRange {
                        range: range("a4", "a5"),
                    },
                    insert_at("a1", "X"),
                ],
            ),
            &mut anchors,
        )
        .expect("valid");
    let starts: Vec<usize> = result
        .source_edits
        .iter()
        .map(|e| e.byte_range.start)
        .collect();
    assert_eq!(starts, vec![1, 4]);
    for pair in result.source_edits.windows(2) {
        assert!(pair[0].byte_range.end <= pair[1].byte_range.start);
    }
    assert_eq!(state.rope().to_bytes(), b"aXbcdf");
}

/// A delete's `removed` text is read from the document *before* the edit, so
/// the inverse has something to restore (§8.4 l. 629).
#[test]
fn a_delete_reports_the_text_it_removed() {
    let (mut state, mut anchors) = doc("Hello, world");
    let result = state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![EditOp::DeleteRange {
                    range: range("a5", "a7"),
                }],
            ),
            &mut anchors,
        )
        .expect("valid");
    assert_eq!(result.source_edits[0].removed, ", ");
    assert_eq!(state.rope().to_bytes(), b"Helloworld");
}

// --- Inverse derivation (§32.2 l. 3375, §8.4 l. 629) ----------------------

/// §32.2 l. 3375: applying a transaction then its inverse restores the
/// original source. Multi-edit, so the cumulative offset shift is exercised.
#[test]
fn the_inverse_of_a_multi_edit_commit_restores_the_bytes() {
    let (mut state, mut anchors) = doc("abcdef");
    let before = state.rope().to_bytes();
    let result = state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![
                    insert_at("a0", "<<<"),
                    EditOp::DeleteRange {
                        range: range("a2", "a4"),
                    },
                    EditOp::ReplaceRange {
                        range: range("a5", "a6"),
                        text: "F".into(),
                    },
                ],
            ),
            &mut anchors,
        )
        .expect("valid");
    assert_eq!(state.rope().to_bytes(), b"<<<abeF");
    let mut rope = state.rope().clone();
    apply_all(&mut rope, &SourceEdit::inverse_all(&result.source_edits));
    assert_eq!(rope.to_bytes(), before);
}

/// The inverse of the inverse is the forward edit set, addressed in the
/// document it started from.
#[test]
fn inverting_twice_returns_the_forward_edits() {
    let edits = vec![
        SourceEdit {
            byte_range: 0..0,
            removed: String::new(),
            inserted: "<<<".into(),
        },
        SourceEdit {
            byte_range: 2..4,
            removed: "cd".into(),
            inserted: String::new(),
        },
    ];
    let back = SourceEdit::inverse_all(&SourceEdit::inverse_all(&edits));
    assert_eq!(back, edits);
}

// --- Source fidelity across a commit (INV-007 l. 301) --------------------

/// A commit changes text, never the encoding or line-ending policy recorded
/// at open (annex l. 7612, l. 7615, l. 7616).
#[test]
fn a_commit_preserves_the_encoding_and_line_ending_policy() {
    let mut bytes = UTF8_BOM.to_vec();
    bytes.extend_from_slice(b"a\r\nb\r\n");
    let mut state = DocumentState::new(DocumentRope::from_bytes(&bytes).expect("utf-8 with bom"));
    let mut anchors = AnchorTable::new();
    anchors.insert_byte_offset("end", state.rope().len_bytes());
    state
        .commit(
            &tx(BufferRevision::INITIAL, vec![insert_at("end", "c")]),
            &mut anchors,
        )
        .expect("valid");
    assert!(state.rope().encoding().has_bom());
    assert_eq!(state.rope().line_endings().dominant(), LineEnding::CrLf);
    let mut expected = UTF8_BOM.to_vec();
    expected.extend_from_slice(b"a\r\nb\r\nc");
    assert_eq!(state.rope().to_bytes(), expected);
}

// --- Diagnostics and the single-writer surface ----------------------------

/// Every rejection renders a bounded, non-panicking diagnostic (§28 l. 3222-
/// 3224 error taxonomy; F-043-UNW-01 "report the failure").
#[test]
fn commit_rejections_render_bounded_diagnostics() {
    let cases: Vec<CommitRejection> = vec![
        CommitRejection::RevisionConflict {
            expected_revision: BufferRevision::INITIAL,
            actual_revision: BufferRevision::INITIAL.next(),
        },
        CommitRejection::EmptyTransaction,
        CommitRejection::TooManyOps {
            count: 300,
            max: MAX_OPS_PER_TRANSACTION,
        },
        CommitRejection::InvalidOperation {
            index: 2,
            reason: OpRejection::UnknownAnchor {
                anchor_id: AnchorId("a".into()),
            },
        },
        CommitRejection::InvalidOperation {
            index: 0,
            reason: OpRejection::BlockRelativePosition {
                anchor_id: AnchorId("b".into()),
            },
        },
        CommitRejection::InvalidOperation {
            index: 0,
            reason: OpRejection::BadRange(ByteRangeError {
                offset: 9,
                len_bytes: 2,
            }),
        },
        CommitRejection::InvalidOperation {
            index: 0,
            reason: OpRejection::UnsupportedOperation {
                op: "table_set_cell",
            },
        },
        CommitRejection::OverlappingEdits {
            first: 0,
            second: 1,
        },
    ];
    for case in cases {
        let rendered = case.to_string();
        assert!(!rendered.is_empty() && rendered.len() < 200, "{rendered}");
    }
}

/// @anchor:ARCH-4. The anchor table resolves and reports its size; it does
/// not move anchors — that is TASK-002 (spec §7.2 l. 518).
#[test]
fn the_anchor_table_resolves_ids_it_was_given() {
    let mut table = AnchorTable::new();
    assert!(table.is_empty());
    table.insert_byte_offset("a", 3);
    assert_eq!(table.len(), 1);
    assert_eq!(
        table.resolve(&AnchorId("a".into())),
        Some(LogicalPosition::ByteOffset(3))
    );
    assert_eq!(table.resolve(&AnchorId("b".into())), None);
}

// --- Property tests --------------------------------------------------------

/// A document and a transaction over it, or a transaction with one deliberately
/// invalid operation.
fn text_doc() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![
            4 => "[\\PC]{0,8}".prop_map(String::from),
            2 => Just("\n".to_string()),
            1 => Just("\u{1F600}\u{0301}".to_string()),
        ],
        0..16usize,
    )
    .prop_map(|parts| parts.concat())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// S-W1-PROP-03 / INV-005 l. 289 / §32.2 l. 3378. Over a mixed sequence of
    /// valid and stale transactions: an accepted commit increments by exactly
    /// one, a rejected one leaves the revision alone, and the sequence never
    /// decreases.
    #[test]
    fn prop_revision_increments_once_per_commit_and_never_decreases(
        text in text_doc(),
        stale in prop::collection::vec(any::<bool>(), 1..12),
    ) {
        let (mut state, mut anchors) = doc(&text);
        let mut last = state.revision();
        for make_stale in stale {
            let base = if make_stale { state.revision().next() } else { state.revision() };
            let before_bytes = state.rope().to_bytes();
            let outcome = state.commit(&tx(base, vec![insert_at("a0", "x")]), &mut anchors);
            prop_assert!(state.revision() >= last);
            match outcome {
                Ok(result) => {
                    prop_assert!(!make_stale);
                    prop_assert_eq!(result.previous_revision, last);
                    prop_assert_eq!(result.revision, last.next());
                    prop_assert_eq!(state.revision(), last.next());
                }
                Err(e) => {
                    let is_conflict = matches!(e, CommitRejection::RevisionConflict { .. });
                    prop_assert!(is_conflict);
                    prop_assert_eq!(state.revision(), last);
                    prop_assert_eq!(state.rope().to_bytes(), before_bytes);
                }
            }
            last = state.revision();
        }
    }

    /// S-W1-PROP-01 / §32.2 l. 3379 / annex R-002 l. 8381 /
    /// @anchor:ARCH-1 (prov.), OQ-003. A transaction with at least one invalid
    /// operation is rejected and leaves the rope bytes and the revision
    /// untouched, wherever the invalid operation sits in the list.
    #[test]
    fn prop_an_invalid_transaction_never_partially_applies(
        text in text_doc(),
        valid_count in 0usize..6,
        bad_at in 0usize..6,
    ) {
        let (mut state, mut anchors) = doc(&text);
        let before = state.rope().to_bytes();
        let mut ops: Vec<EditOp> = (0..valid_count).map(|_| insert_at("a0", "x")).collect();
        let index = bad_at.min(ops.len());
        ops.insert(index, insert_at("not-an-anchor", "y"));
        let err = state
            .commit(&tx(BufferRevision::INITIAL, ops), &mut anchors)
            .expect_err("one op is invalid");
        prop_assert_eq!(
            err,
            CommitRejection::InvalidOperation {
                index,
                reason: OpRejection::UnknownAnchor { anchor_id: AnchorId("not-an-anchor".into()) },
            }
        );
        prop_assert_eq!(state.rope().to_bytes(), before);
        prop_assert_eq!(state.revision(), BufferRevision::INITIAL);
    }

    /// S-W1-PROP-01 generalized / A9.
    #[test]
    fn prop_no_rejection_shape_ever_partially_applies(
        text in text_doc(),
        valid_count in 0usize..6,
        bad_at in 0usize..6,
        failure_shape in 0usize..6,
    ) {
        let (mut state, mut anchors) = doc(&text);
        let before = state.rope().to_bytes();
        let mut ops: Vec<EditOp> = (0..valid_count).map(|_| insert_at("a0", "x")).collect();
        let mut index = bad_at.min(ops.len());

        let mut is_overlap_shape = false;
        let bad_op = match failure_shape {
            0 => insert_at("not-an-anchor", "y"),
            1 => {
                anchors.insert_byte_offset("bad_bound", state.rope().len_bytes() + 10);
                insert_at("bad_bound", "y")
            }
            2 => {
                let non_char = (0..state.rope().len_bytes()).find(|&i| !state.rope().is_char_boundary(i));
                if let Some(off) = non_char {
                    anchors.insert_byte_offset("bad_char", off);
                    insert_at("bad_char", "y")
                } else {
                    insert_at("not-an-anchor", "y")
                }
            }
            3 => {
                let n = state.rope().len_bytes();
                if n > 0 {
                    anchors.insert_byte_offset("high", n);
                    anchors.insert_byte_offset("low", 0);
                    EditOp::DeleteRange { range: range("high", "low") }
                } else {
                    insert_at("not-an-anchor", "y")
                }
            }
            4 => {
                let n = state.rope().len_bytes();
                let mid = (1..n).find(|&i| state.rope().is_char_boundary(i));
                if let Some(m) = mid {
                    anchors.insert_byte_offset("start", 0);
                    anchors.insert_byte_offset("end", n);
                    anchors.insert_byte_offset("mid", m);
                    ops.insert(index, EditOp::DeleteRange { range: range("start", "end") });
                    index += 1; // place the second op right after
                    is_overlap_shape = true;
                    insert_at("mid", "y")
                } else {
                    insert_at("not-an-anchor", "y")
                }
            }
            _ => {
                let n = state.rope().len_bytes();
                let mid1 = (1..n).find(|&i| state.rope().is_char_boundary(i));
                let mid2 = mid1.and_then(|m1| ((m1 + 1)..n).find(|&i| state.rope().is_char_boundary(i)));
                if let (Some(m1), Some(m2)) = (mid1, mid2) {
                    anchors.insert_byte_offset("start", 0);
                    anchors.insert_byte_offset("mid2", m2);
                    anchors.insert_byte_offset("mid1", m1);
                    anchors.insert_byte_offset("end", n);
                    ops.insert(index, EditOp::DeleteRange { range: range("start", "mid2") });
                    index += 1;
                    is_overlap_shape = true;
                    EditOp::DeleteRange { range: range("mid1", "end") }
                } else {
                    insert_at("not-an-anchor", "y")
                }
            }
        };
        ops.insert(index, bad_op);

        let err = state
            .commit(&tx(BufferRevision::INITIAL, ops), &mut anchors)
            .expect_err("should reject");

        prop_assert_eq!(state.rope().to_bytes(), before);
        prop_assert_eq!(state.revision(), BufferRevision::INITIAL);
        if is_overlap_shape {
            let ok = matches!(err, CommitRejection::OverlappingEdits { .. }); prop_assert!(ok);
        } else {
            let ok = matches!(err, CommitRejection::InvalidOperation { .. }); prop_assert!(ok);
        }
    }

    /// S-W1-PROP-02 / §32.2 l. 3375 / §8.4 l. 629. Applying a committed
    /// transaction's derived inverse restores the original bytes exactly, for
    /// an arbitrary insert/delete/replace over arbitrary `char` boundaries.
    #[test]
    fn prop_a_commit_and_its_inverse_restore_the_source(
        text in text_doc(),
        a in 0usize..64,
        b in 0usize..64,
        insert in "[\\PC]{0,8}",
    ) {
        let (mut state, mut anchors) = doc(&text);
        let bounds = boundaries(&text);
        let (i, j) = (a % bounds.len(), b % bounds.len());
        let (lo, hi) = if i <= j { (i, j) } else { (j, i) };
        let before = state.rope().to_bytes();
        let op = match (a + b) % 3 {
            0 => insert_at(&format!("a{lo}"), &insert),
            1 => EditOp::DeleteRange { range: range(&format!("a{lo}"), &format!("a{hi}")) },
            _ => EditOp::ReplaceRange {
                range: range(&format!("a{lo}"), &format!("a{hi}")),
                text: insert.clone(),
            },
        };
        let result = state
            .commit(&tx(BufferRevision::INITIAL, vec![op]), &mut anchors)
            .expect("every generated op is valid at the base revision");
        let mut rope = state.rope().clone();
        apply_all(&mut rope, &SourceEdit::inverse_all(&result.source_edits));
        prop_assert_eq!(rope.to_bytes(), before);
    }

    /// The rope stays valid UTF-8 and byte-exact through a commit: the
    /// committed bytes are the base bytes with exactly the reported edits
    /// applied (INV-001 l. 267, INV-007 l. 301).
    #[test]
    fn prop_committed_bytes_are_the_base_bytes_with_the_reported_edits(
        text in text_doc(),
        a in 0usize..64,
        insert in "[\\PC]{0,6}",
    ) {
        let (mut state, mut anchors) = doc(&text);
        let bounds = boundaries(&text);
        let lo = a % bounds.len();
        let mut expected = DocumentRope::from_bytes(text.as_bytes()).expect("utf-8");
        let result = state
            .commit(&tx(BufferRevision::INITIAL, vec![insert_at(&format!("a{lo}"), &insert)]), &mut anchors)
            .expect("valid");
        apply_all(&mut expected, &result.source_edits);
        prop_assert_eq!(state.rope().to_bytes(), expected.to_bytes());
        prop_assert!(std::str::from_utf8(&state.rope().to_bytes()).is_ok());
    }
}

#[test]
fn an_agent_transaction_at_exactly_the_byte_bound_is_accepted() {
    let (mut state, mut anchors) = doc("AB");
    let mut t = tx(
        BufferRevision::INITIAL,
        vec![insert_at("a0", &"x".repeat(MAX_AGENT_TRANSACTION_BYTES))],
    );
    t.origin = MutationOrigin::Agent {
        client_id: ClientId("agent-1".into()),
    };
    state.commit(&t, &mut anchors).unwrap();
    assert_eq!(state.rope().len_bytes(), 2 + MAX_AGENT_TRANSACTION_BYTES);
}

#[test]
fn a_human_paste_over_the_agent_bound_still_commits() {
    let (mut state, mut anchors) = doc("AB");
    let mut t = tx(
        BufferRevision::INITIAL,
        vec![insert_at(
            "a0",
            &"x".repeat(MAX_AGENT_TRANSACTION_BYTES + 1),
        )],
    );
    t.origin = MutationOrigin::HumanInput; // paste is human input
    state.commit(&t, &mut anchors).unwrap();
}

#[test]
fn a_disk_reload_over_the_agent_bound_still_commits() {
    let (mut state, mut anchors) = doc("AB");
    let mut t = tx(
        BufferRevision::INITIAL,
        vec![insert_at(
            "a0",
            &"x".repeat(MAX_AGENT_TRANSACTION_BYTES + 1),
        )],
    );
    t.origin = MutationOrigin::DiskReload;
    state.commit(&t, &mut anchors).unwrap();
}

#[test]
fn an_undo_over_the_agent_bound_still_commits() {
    let (mut state, mut anchors) = doc("AB");
    let mut t = tx(
        BufferRevision::INITIAL,
        vec![insert_at(
            "a0",
            &"x".repeat(MAX_AGENT_TRANSACTION_BYTES + 1),
        )],
    );
    t.origin = MutationOrigin::Undo;
    state.commit(&t, &mut anchors).unwrap();
}

#[test]
fn a_recovery_replay_over_the_agent_bound_still_commits() {
    let (mut state, mut anchors) = doc("AB");
    let mut t = tx(
        BufferRevision::INITIAL,
        vec![insert_at(
            "a0",
            &"x".repeat(MAX_AGENT_TRANSACTION_BYTES + 1),
        )],
    );
    t.origin = MutationOrigin::Recovery;
    state.commit(&t, &mut anchors).unwrap();
}

#[test]
fn an_agent_transaction_one_byte_over_the_bound_is_rejected() {
    let (mut state, mut anchors) = doc("AB");
    let mut t = tx(
        BufferRevision::INITIAL,
        vec![insert_at(
            "a0",
            &"x".repeat(MAX_AGENT_TRANSACTION_BYTES + 1),
        )],
    );
    t.origin = MutationOrigin::Agent {
        client_id: ClientId("agent-1".into()),
    };
    let err = state.commit(&t, &mut anchors).unwrap_err();
    assert_eq!(
        err,
        CommitRejection::PayloadTooLarge {
            bytes: MAX_AGENT_TRANSACTION_BYTES + 1,
            limit: MAX_AGENT_TRANSACTION_BYTES,
        }
    );
}

#[test]
fn the_byte_bound_sums_inserted_text_across_ops_not_per_op() {
    let (mut state, mut anchors) = doc("AB");
    let part_size = (MAX_AGENT_TRANSACTION_BYTES / 200) + 1;
    let ops = vec![insert_at("a0", &"x".repeat(part_size)); 200];
    let mut t = tx(BufferRevision::INITIAL, ops);
    t.origin = MutationOrigin::Agent {
        client_id: ClientId("agent-1".into()),
    };

    let total = part_size * 200;
    assert!(total > MAX_AGENT_TRANSACTION_BYTES);

    let err = state.commit(&t, &mut anchors).unwrap_err();
    assert_eq!(
        err,
        CommitRejection::PayloadTooLarge {
            bytes: total,
            limit: MAX_AGENT_TRANSACTION_BYTES,
        }
    );
}

#[test]
fn an_oversized_agent_transaction_leaves_the_rope_byte_identical() {
    let (mut state, mut anchors) = doc("AB");
    let mut t = tx(
        BufferRevision::INITIAL,
        vec![insert_at(
            "a0",
            &"x".repeat(MAX_AGENT_TRANSACTION_BYTES + 1),
        )],
    );
    t.origin = MutationOrigin::Agent {
        client_id: ClientId("agent-1".into()),
    };

    let _err = state.commit(&t, &mut anchors).unwrap_err();
    assert_eq!(state.rope().to_bytes(), b"AB");
    assert_eq!(state.revision(), BufferRevision::INITIAL);
}

#[test]
fn a_stale_base_revision_is_reported_before_a_payload_violation() {
    let (mut state, mut anchors) = doc("AB");
    let mut t = tx(
        BufferRevision(99),
        vec![insert_at(
            "a0",
            &"x".repeat(MAX_AGENT_TRANSACTION_BYTES + 1),
        )],
    );
    t.origin = MutationOrigin::Agent {
        client_id: ClientId("agent-1".into()),
    };
    let err = state.commit(&t, &mut anchors).unwrap_err();
    assert!(matches!(err, CommitRejection::RevisionConflict { .. }));
}

#[test]
fn payload_rejection_renders_bounded_diagnostics() {
    let err = CommitRejection::PayloadTooLarge {
        bytes: MAX_AGENT_TRANSACTION_BYTES + 1,
        limit: MAX_AGENT_TRANSACTION_BYTES,
    };
    let msg = err.to_string();
    assert!(msg.contains("agent transaction payload exceeds limit"));
    assert!(msg.len() < 200);
}

proptest! {
    #[test]
    fn prop_no_agent_transaction_over_the_bound_ever_mutates_the_rope(
        op_count in 1usize..10,
        size_per_op in (MAX_AGENT_TRANSACTION_BYTES / 5)..(MAX_AGENT_TRANSACTION_BYTES)
    ) {
        let (mut state, mut anchors) = doc("AB");
        let ops = vec![insert_at("a0", &"x".repeat(size_per_op)); op_count];
        let mut t = tx(BufferRevision::INITIAL, ops);
        t.origin = MutationOrigin::Agent { client_id: ClientId("agent-1".into()) };

        let total = op_count * size_per_op;
        let res = state.commit(&t, &mut anchors);

        if total > MAX_AGENT_TRANSACTION_BYTES {
            prop_assert!(res.is_err());
            prop_assert_eq!(state.rope().to_bytes(), b"AB");
            prop_assert_eq!(state.revision(), BufferRevision::INITIAL);
        } else {
            prop_assert!(res.is_ok());
        }
    }
}

// ---------------------------------------------------------------------------
// TASK-003 / EX-001-u12: inserted newlines use the document's dominant style
// (annex l. 7612). Untouched line endings stay byte-preserved (annex l. 7611).
// ---------------------------------------------------------------------------

#[test]
fn an_inserted_newline_takes_the_crlf_dominant_style() {
    // Document is CRLF-dominant; the caller inserts a bare LF.
    let (mut state, mut anchors) = doc("a\r\nb\r\nc");
    assert_eq!(state.rope().line_endings().dominant(), LineEnding::CrLf);
    let at = boundaries("a\r\nb\r\nc").len() - 1;
    state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![insert_at(&format!("a{at}"), "X\nY")],
            ),
            &mut anchors,
        )
        .expect("commit");
    let bytes = state.rope().to_bytes();
    assert_eq!(
        String::from_utf8(bytes).expect("utf-8"),
        "a\r\nb\r\ncX\r\nY",
        "a bare LF inserted into a CRLF document must be stored as CRLF"
    );
}

#[test]
fn an_inserted_crlf_takes_the_lf_dominant_style() {
    // The mirror: LF-dominant document, caller inserts CRLF.
    let (mut state, mut anchors) = doc("a\nb\nc");
    assert_eq!(state.rope().line_endings().dominant(), LineEnding::Lf);
    let at = boundaries("a\nb\nc").len() - 1;
    state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![insert_at(&format!("a{at}"), "X\r\nY")],
            ),
            &mut anchors,
        )
        .expect("commit");
    assert_eq!(
        String::from_utf8(state.rope().to_bytes()).expect("utf-8"),
        "a\nb\ncX\nY",
        "a CRLF inserted into an LF document must be stored as LF"
    );
}

#[test]
fn replace_range_normalises_its_inserted_text_too() {
    // The discriminating case: normalising only the InsertText arm leaves this
    // one red while the two above stay green.
    let (mut state, mut anchors) = doc("a\r\nbb\r\nc");
    assert_eq!(state.rope().line_endings().dominant(), LineEnding::CrLf);
    let b = boundaries("a\r\nbb\r\nc");
    let start = b
        .iter()
        .position(|&o| o == 3)
        .expect("offset 3 is a boundary");
    let end = b
        .iter()
        .position(|&o| o == 5)
        .expect("offset 5 is a boundary");
    state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![EditOp::ReplaceRange {
                    range: range(&format!("a{start}"), &format!("a{end}")),
                    text: "P\nQ".to_owned(),
                }],
            ),
            &mut anchors,
        )
        .expect("commit");
    assert_eq!(
        String::from_utf8(state.rope().to_bytes()).expect("utf-8"),
        "a\r\nP\r\nQ\r\nc",
        "ReplaceRange's inserted text must be normalised, not only InsertText's"
    );
}

#[test]
fn the_removed_text_of_an_edit_is_never_normalised() {
    // `removed` records the bytes the rope actually held. Normalising it would
    // make TASK-004 inverse wrong.
    //
    // The fixture is chosen so the mutant is VISIBLE: the document is LF-dominant
    // (two LF against one CRLF) and the removed range is the lone CRLF, so
    // normalising `removed` would rewrite it and the assertion would fail.
    // An earlier version removed a CRLF from a CRLF-dominant document, where
    // normalising maps it to itself - the assertion held for both the correct
    // and the mutated implementation, so it could not fail. Mutant N3 exposed that.
    let source = "a\nb\nc\r\nd";
    let (mut state, mut anchors) = doc(source);
    assert_eq!(
        state.rope().line_endings().dominant(),
        LineEnding::Lf,
        "fixture must be LF-dominant for this test to discriminate"
    );
    let b = boundaries(source);
    let start = b
        .iter()
        .position(|&o| o == 5)
        .expect("offset 5 is a boundary");
    let end = b
        .iter()
        .position(|&o| o == 7)
        .expect("offset 7 is a boundary");
    let result = state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![EditOp::ReplaceRange {
                    range: range(&format!("a{start}"), &format!("a{end}")),
                    text: "Z".to_owned(),
                }],
            ),
            &mut anchors,
        )
        .expect("commit");
    let removed: Vec<&str> = result
        .source_edits
        .iter()
        .map(|e| e.removed.as_str())
        .collect();
    assert_eq!(
        removed,
        vec!["\r\n"],
        "removed must be the literal bytes the rope held, un-normalised"
    );
}

#[test]
fn untouched_line_endings_survive_a_commit_byte_identical() {
    // annex l. 7611. The edit is far from the terminators; every one of them
    // must come back byte-for-byte.
    let source = "one\r\ntwo\r\nthree";
    let (mut state, mut anchors) = doc(source);
    let at = boundaries(source).len() - 1;
    state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![insert_at(&format!("a{at}"), "!")],
            ),
            &mut anchors,
        )
        .expect("commit");
    let after = String::from_utf8(state.rope().to_bytes()).expect("utf-8");
    assert_eq!(after, "one\r\ntwo\r\nthree!");
    assert_eq!(
        after.matches("\r\n").count(),
        2,
        "both original CRLF terminators must survive unchanged"
    );
    assert_eq!(
        after.matches('\n').count(),
        2,
        "and no bare LF may have appeared"
    );
}

#[test]
fn a_lone_cr_in_inserted_text_is_left_alone_today_behaviour_not_rule() {
    // PINS BEHAVIOUR, NOT A RULE. The annex says nothing about a lone CR in
    // inserted text; OQ-u12-2 records the question, which is F-043's OQ-2
    // reaching the write path. This test exists so the behaviour cannot change
    // silently while the question is open - if the founder rules, change it.
    let (mut state, mut anchors) = doc("a\r\nb");
    let at = boundaries("a\r\nb").len() - 1;
    state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![insert_at(&format!("a{at}"), "X\rY")],
            ),
            &mut anchors,
        )
        .expect("commit");
    assert_eq!(
        String::from_utf8(state.rope().to_bytes()).expect("utf-8"),
        "a\r\nbX\rY",
        "today a lone CR is copied through untouched; this pins the behaviour, not a rule"
    );
}

#[test]
fn an_insert_can_create_a_crlf_by_juxtaposition_today_behaviour_not_rule() {
    // PINS BEHAVIOUR, NOT A RULE. OQ-u12-3: inserting "\n" immediately after an
    // existing lone CR produces a CRLF the document did not have, while every
    // pre-existing byte is untouched - so annex l. 7611 is satisfied literally
    // and the annex has no rule for the boundary effect. Recorded, not decided.
    let (mut state, mut anchors) = doc("a\rb");
    assert_eq!(
        state.rope().line_endings().dominant(),
        LineEnding::Lf,
        "no terminator in the source, so detect defaults to LF"
    );
    let b = boundaries("a\rb");
    let after_cr = b
        .iter()
        .position(|&o| o == 2)
        .expect("offset 2 is a boundary");
    state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![insert_at(&format!("a{after_cr}"), "\n")],
            ),
            &mut anchors,
        )
        .expect("commit");
    let after = String::from_utf8(state.rope().to_bytes()).expect("utf-8");
    assert_eq!(after, "a\r\nb");
    assert_eq!(
        after.matches("\r\n").count(),
        1,
        "a CRLF now exists that no byte rewrite created; OQ-u12-3"
    );
}
