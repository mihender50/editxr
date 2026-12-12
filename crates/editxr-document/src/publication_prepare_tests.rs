//! DOCUMENT-PREPARE-SOURCE tests: prepare/finalize token binding, staged inspection,
//! atomic failure, journal preservation, history directions, absent vs present restore.

use super::*;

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

fn caret(offset: usize) -> SelectionSnapshot {
    SelectionSnapshot::caret_at(offset, Affinity::After)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PublicationSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    publication_epoch: u64,
    applied_len: usize,
    redo_len: usize,
    applied_entries: Vec<HistoryEntry>,
    redo_entries: Vec<HistoryEntry>,
    anchor_offsets: Vec<(String, usize)>,
}

fn snapshot_publication(
    state: &DocumentState,
    anchors: &AnchorTable,
    anchor_ids: &[&str],
) -> PublicationSnapshot {
    PublicationSnapshot {
        bytes: state.rope().to_bytes(),
        revision: state.revision(),
        saved_revision: state.saved_revision(),
        publication_epoch: state.test_publication_epoch(),
        applied_len: state.history().applied().len(),
        redo_len: state.history().redoable().len(),
        applied_entries: state.history().applied().to_vec(),
        redo_entries: state.history().redoable().to_vec(),
        anchor_offsets: anchor_ids
            .iter()
            .map(|id| {
                let pos = anchors
                    .resolve(&AnchorId(id.to_string()))
                    .expect("anchor must exist");
                let offset = match pos {
                    LogicalPosition::ByteOffset(o) => o,
                    LogicalPosition::BlockRelative { .. } => {
                        panic!("expected byte offset anchor")
                    }
                };
                (id.to_string(), offset)
            })
            .collect(),
    }
}

fn assert_publication_unchanged(before: &PublicationSnapshot, after: &PublicationSnapshot) {
    assert_eq!(
        before, after,
        "publication rejection must leave state unchanged"
    );
}

/// Prepare leaves canonical rope and revision unchanged (atomic pre-mutation gate).
#[test]
fn prepare_forward_does_not_mutate_canonical_state() {
    let (state, anchors) = doc("Hello");
    let before_bytes = state.rope().to_bytes();
    let revision = state.revision();
    let transaction = tx("t1", revision, vec![insert_at("a2", "X")]);

    let prepared = state
        .prepare_forward_publication(&transaction, &anchors)
        .expect("prepare succeeds");

    assert_eq!(state.rope().to_bytes(), before_bytes);
    assert_eq!(state.revision(), revision);
    assert_eq!(
        prepared.staged_source().before_len_bytes(),
        before_bytes.len()
    );
    assert!(
        prepared.staged_source().after_len_bytes() > before_bytes.len(),
        "staged after must reflect insert"
    );
    assert_eq!(
        prepared.staged_source().after_byte_at(2).expect("byte"),
        b'X'
    );
}

/// Stale token finalize rejects before rope or journal mutation.
#[test]
fn stale_publication_token_rejects_without_mutation() {
    let (mut state, mut anchors) = doc("Hello");
    let revision = state.revision();
    let transaction = tx("t1", revision, vec![insert_at("a2", "X")]);
    let prepared = state
        .prepare_forward_publication(&transaction, &anchors)
        .expect("prepare");

    state
        .commit(
            &tx("t2", revision, vec![insert_at("a3", "Y")]),
            &mut anchors,
        )
        .expect("intervening commit advances binding");

    let before = state.rope().to_bytes();
    let applied = state.history().applied().len();
    let err = state
        .finalize_publication(prepared, &mut anchors)
        .expect_err("stale token");
    assert!(
        matches!(err, CommitRejection::StalePublicationToken { .. }),
        "got {err:?}"
    );
    assert_eq!(state.rope().to_bytes(), before);
    assert_eq!(state.history().applied().len(), applied);
}

/// Two fresh documents with identical bytes/counters reject on instance alone.
#[test]
fn foreign_document_rejects_mixed_source_token() {
    let (state_a, anchors_a) = doc("Hello");
    let (mut state_b, mut anchors_b) = doc("Hello");
    let revision = state_a.revision();
    assert_eq!(revision, state_b.revision());
    assert_eq!(
        state_a.history().applied().len(),
        state_b.history().applied().len()
    );
    let transaction = tx("t1", revision, vec![insert_at("a2", "X")]);
    let prepared = state_a
        .prepare_forward_publication(&transaction, &anchors_a)
        .expect("prepare on A");

    let before_b = state_b.rope().to_bytes();
    let err = state_b
        .finalize_publication(prepared, &mut anchors_b)
        .expect_err("foreign document");
    assert!(
        matches!(err, CommitRejection::ForeignPublicationToken),
        "same counters must reject solely on instance, got {err:?}"
    );
    assert_eq!(state_b.rope().to_bytes(), before_b);
}

/// Clone preserves value equality but mints fresh instance identity.
#[test]
fn cloned_document_rejects_token_with_equal_counters() {
    let (state, anchors) = doc("Hello");
    let mut cloned = state.clone();
    assert_eq!(state, cloned);
    assert_eq!(state.revision(), cloned.revision());
    let revision = state.revision();
    let transaction = tx("t1", revision, vec![insert_at("a2", "X")]);
    let prepared = state
        .prepare_forward_publication(&transaction, &anchors)
        .expect("prepare on original");

    let before = cloned.rope().to_bytes();
    let err = cloned
        .finalize_publication(prepared, &mut AnchorTable::new())
        .expect_err("clone is a distinct instance");
    assert!(
        matches!(err, CommitRejection::ForeignPublicationToken),
        "got {err:?}"
    );
    assert_eq!(cloned.rope().to_bytes(), before);
}

/// Delegating commit path preserves journal shape vs direct prepare+finalize.
#[test]
fn delegate_commit_preserves_journal_and_anchors() {
    let (mut direct, mut direct_anchors) = doc("Hello, world");
    let (mut delegate, mut delegate_anchors) = doc("Hello, world");
    let revision = direct.revision();
    let transaction = tx(
        "t1",
        revision,
        vec![insert_at("a2", "xxx"), insert_at("a8", "yy")],
    );

    let direct_result = direct
        .commit(&transaction, &mut direct_anchors)
        .expect("direct commit");

    let prepared = delegate
        .prepare_forward_publication(&transaction, &delegate_anchors)
        .expect("prepare");
    let outcome = delegate
        .finalize_publication(prepared, &mut delegate_anchors)
        .expect("finalize");
    let delegate_result = outcome.commit;

    assert_eq!(direct.rope().to_bytes(), delegate.rope().to_bytes());
    assert_eq!(direct.revision(), delegate.revision());
    assert_eq!(
        direct.history().applied().len(),
        delegate.history().applied().len()
    );
    assert_eq!(direct_result.revision, delegate_result.revision);
    assert_eq!(
        direct_result.edit_descriptors.len(),
        delegate_result.edit_descriptors.len()
    );
    assert_eq!(outcome.restored_selection, SelectionRestore::Absent);
}

/// Two-edit commit produces exact descriptor count and byte spans.
#[test]
fn two_edit_forward_produces_exact_descriptors() {
    let (mut state, mut anchors) = doc("Hello, world");
    let revision = state.revision();
    let transaction = tx(
        "t1",
        revision,
        vec![insert_at("a2", "xxx"), insert_at("a8", "yy")],
    );

    let prepared = state
        .prepare_forward_publication(&transaction, &anchors)
        .expect("prepare");
    let outcome = state
        .finalize_publication(prepared, &mut anchors)
        .expect("finalize");

    assert_eq!(outcome.commit.edit_descriptors.len(), 2);
    assert_eq!(outcome.commit.source_edits.len(), 2);
    let bytes = state.rope().to_bytes();
    assert_eq!(&bytes[2..5], b"xxx");
    assert_eq!(&bytes[11..13], b"yy");
}

/// Forward absent metadata stays Absent; undo/redo restore stored sides without collapsing.
#[test]
fn history_directions_and_absent_snapshot_distinction() {
    let (mut absent_state, mut absent_anchors) = doc("Hi");
    let revision = absent_state.revision();
    let transaction = tx("t0", revision, vec![insert_at("a1", "X")]);
    let prepared = absent_state
        .prepare_forward_publication(&transaction, &absent_anchors)
        .expect("prepare");
    let outcome = absent_state
        .finalize_publication(prepared, &mut absent_anchors)
        .expect("finalize");
    assert_eq!(outcome.restored_selection, SelectionRestore::Absent);

    let undo_absent = absent_state.undo(&mut absent_anchors).expect("undo");
    let HistoryOutcome::Committed {
        restored_selection, ..
    } = undo_absent
    else {
        panic!("expected committed undo");
    };
    assert_eq!(restored_selection, SelectionRestore::Absent);

    let (mut meta_state, mut meta_anchors) = doc("ab");
    let meta_revision = meta_state.revision();
    let meta_tx = Transaction {
        metadata: TransactionMetadata {
            selection: SelectionMetadataPair {
                before: SelectionMetadata::Present(caret(0)),
                after: SelectionMetadata::Present(caret(2)),
            },
            ..TransactionMetadata::default()
        },
        ..tx("t1", meta_revision, vec![insert_at("a1", "X")])
    };
    meta_state
        .commit(&meta_tx, &mut meta_anchors)
        .expect("commit");

    let undo_meta = meta_state.undo(&mut meta_anchors).expect("undo");
    let HistoryOutcome::Committed {
        restored_selection: undo_restore,
        ..
    } = undo_meta
    else {
        panic!("expected committed undo with metadata");
    };
    assert!(
        matches!(undo_restore, SelectionRestore::Snapshot(_)),
        "undo installs stored before side"
    );

    let redo_meta = meta_state.redo(&mut meta_anchors).expect("redo");
    let HistoryOutcome::Committed {
        restored_selection: redo_restore,
        ..
    } = redo_meta
    else {
        panic!("expected committed redo with metadata");
    };
    assert!(
        matches!(redo_restore, SelectionRestore::Snapshot(_)),
        "redo installs stored after side"
    );
    assert_ne!(undo_restore, redo_restore, "directions must not collapse");
}

/// Prepare undo on empty journal is `NothingToDo` without mutation.
#[test]
fn prepare_undo_on_empty_is_nothing_to_do() {
    let (state, anchors) = doc("Hello");
    let outcome = state
        .prepare_undo_publication(&anchors)
        .expect("prepare undo");
    assert!(matches!(outcome, PrepareHistoryOutcome::NothingToDo));
}

/// Forward finalize at `u64::MAX` rejects before rope/journal compaction or anchor mutation.
#[test]
fn forward_max_epoch_rejects_before_redo_compaction() {
    let (mut state, mut anchors) = doc("Hello");
    let ids = ["a0", "a1", "a2", "a3", "a4", "a5"];
    state
        .commit(
            &tx("t1", state.revision(), vec![insert_at("a2", "X")]),
            &mut anchors,
        )
        .expect("forward commit");
    state.undo(&mut anchors).expect("undo for redo branch");
    assert_eq!(state.history().redoable().len(), 1);

    let revision = state.revision();
    let transaction = tx("t2", revision, vec![insert_at("a3", "Y")]);

    state.test_set_publication_epoch(u64::MAX);
    let before = snapshot_publication(&state, &anchors, &ids);
    let prepare_err = state
        .prepare_forward_publication(&transaction, &anchors)
        .expect_err("prepare must reject exhausted epoch");
    assert!(
        matches!(prepare_err, CommitRejection::PublicationEpochExhausted),
        "got {prepare_err:?}"
    );
    assert_publication_unchanged(&before, &snapshot_publication(&state, &anchors, &ids));
    assert_eq!(
        state.history().redoable().len(),
        1,
        "redo branch must survive rejection"
    );

    // Finalize path reserves epoch before mutation: success at MAX-1 advances once.
    state.test_set_publication_epoch(u64::MAX - 1);
    let prepared = state
        .prepare_forward_publication(&transaction, &anchors)
        .expect("prepare at MAX-1");
    let before_finalize = snapshot_publication(&state, &anchors, &ids);
    state
        .finalize_publication(prepared, &mut anchors)
        .expect("finalize consumes reserved epoch");
    assert_eq!(state.test_publication_epoch(), u64::MAX);
    assert_ne!(
        snapshot_publication(&state, &anchors, &ids).bytes,
        before_finalize.bytes,
        "successful finalize must mutate source"
    );
}

/// Undo finalize at `u64::MAX` rejects before replay mutation.
#[test]
fn undo_max_epoch_rejects_without_mutation() {
    let (mut state, mut anchors) = doc("Hello");
    let ids = ["a0", "a1", "a2", "a3", "a4", "a5"];
    state
        .commit(
            &tx("t1", state.revision(), vec![insert_at("a2", "X")]),
            &mut anchors,
        )
        .expect("forward commit");

    state.test_set_publication_epoch(u64::MAX);
    let before = snapshot_publication(&state, &anchors, &ids);
    let err = state
        .prepare_undo_publication(&anchors)
        .expect_err("undo prepare at MAX");
    assert!(
        matches!(err, CommitRejection::PublicationEpochExhausted),
        "got {err:?}"
    );
    assert_publication_unchanged(&before, &snapshot_publication(&state, &anchors, &ids));
}

/// Redo finalize at `u64::MAX` rejects before replay mutation.
#[test]
fn redo_max_epoch_rejects_without_mutation() {
    let (mut state, mut anchors) = doc("Hello");
    let ids = ["a0", "a1", "a2", "a3", "a4", "a5"];
    state
        .commit(
            &tx("t1", state.revision(), vec![insert_at("a2", "X")]),
            &mut anchors,
        )
        .expect("forward commit");
    state.undo(&mut anchors).expect("undo");

    state.test_set_publication_epoch(u64::MAX);
    let before = snapshot_publication(&state, &anchors, &ids);
    let err = state
        .prepare_redo_publication(&anchors)
        .expect_err("redo prepare at MAX");
    assert!(
        matches!(err, CommitRejection::PublicationEpochExhausted),
        "got {err:?}"
    );
    assert_publication_unchanged(&before, &snapshot_publication(&state, &anchors, &ids));
}

/// Staged view is owned clones — canonical mutation after prepare does not alias staged bytes.
#[test]
fn staged_view_immune_to_later_canonical_mutation() {
    let (mut state, mut anchors) = doc("Hello");
    let revision = state.revision();
    let transaction = tx("t1", revision, vec![insert_at("a2", "Z")]);
    let prepared = state
        .prepare_forward_publication(&transaction, &anchors)
        .expect("prepare");
    let staged_after_len = prepared.staged_source().after_len_bytes();

    state
        .commit(
            &tx("t0", revision, vec![insert_at("a1", "!")]),
            &mut anchors,
        )
        .expect("other commit");

    assert_eq!(
        prepared.staged_source().after_len_bytes(),
        staged_after_len,
        "token staged rope must remain immutable"
    );
}

/// The same document cannot publish prepared edits through another anchor owner.
#[test]
fn foreign_anchor_store_rejects_before_publication() {
    let (mut state, anchors_a) = doc("Hello");
    let transaction = tx(
        "foreign-anchor-store",
        state.revision(),
        vec![insert_at("a2", "X")],
    );
    let token = state
        .prepare_forward_publication(&transaction, &anchors_a)
        .unwrap();
    let mut anchors_b = AnchorTable::new();
    anchors_b.insert_byte_offset("a2", 4);
    let before_state = state.clone();
    let before_a = anchors_a.clone();
    let before_b = anchors_b.clone();

    let error = state
        .finalize_publication(token, &mut anchors_b)
        .unwrap_err();
    assert!(matches!(error, CommitRejection::ForeignAnchorStore));
    assert_eq!(state, before_state);
    assert_eq!(anchors_a, before_a);
    assert_eq!(anchors_b, before_b);
}

/// Rebinding in the same table invalidates the token even when document counters agree.
#[test]
fn anchor_rebind_between_prepare_and_finalize_rejects() {
    let (mut state, mut anchors) = doc("Hello");
    let transaction = tx(
        "anchor-rebind",
        state.revision(),
        vec![insert_at("a2", "X")],
    );
    let token = state
        .prepare_forward_publication(&transaction, &anchors)
        .unwrap();
    anchors.insert_byte_offset("a2", 4);
    let before_state = state.clone();
    let before_anchors = anchors.clone();

    let error = state.finalize_publication(token, &mut anchors).unwrap_err();
    assert!(matches!(error, CommitRejection::StaleAnchorStore));
    assert_eq!(state, before_state);
    assert_eq!(anchors, before_anchors);
}

/// Value clones are independent owners; committed-edit handling advances a generation.
#[test]
fn cloned_and_mutated_anchor_stores_invalidate_forward_tokens() {
    let (mut state, mut anchors) = doc("Hello");
    let transaction = tx("anchor-clone", state.revision(), vec![insert_at("a2", "X")]);
    let clone_token = state
        .prepare_forward_publication(&transaction, &anchors)
        .unwrap();
    let mut cloned = anchors.clone();
    assert_eq!(anchors, cloned);
    assert!(matches!(
        state.finalize_publication(clone_token, &mut cloned),
        Err(CommitRejection::ForeignAnchorStore)
    ));

    let mutation_token = state
        .prepare_forward_publication(&transaction, &anchors)
        .unwrap();
    // Even an empty committed-edit pass is a mutable store operation.
    let _ = anchors.apply_committed_edits_reporting(&[]);
    assert!(matches!(
        state.finalize_publication(mutation_token, &mut anchors),
        Err(CommitRejection::StaleAnchorStore)
    ));

    let reinsert_token = state
        .prepare_forward_publication(&transaction, &anchors)
        .unwrap();
    // Replacing an anchor with its current value is still a table mutation.
    anchors.insert(AnchorId("a2".to_owned()), LogicalPosition::ByteOffset(2));
    assert!(matches!(
        state.finalize_publication(reinsert_token, &mut anchors),
        Err(CommitRejection::StaleAnchorStore)
    ));
}

/// Undo and redo prepare tokens also bind the anchor owner and generation.
#[test]
fn replay_tokens_reject_anchor_substitution_and_rebind() {
    let (mut state, mut anchors) = doc("Hello");
    state
        .commit(
            &tx("t1", state.revision(), vec![insert_at("a2", "X")]),
            &mut anchors,
        )
        .unwrap();
    let PrepareHistoryOutcome::Ready(undo) = state.prepare_undo_publication(&anchors).unwrap()
    else {
        panic!("undo should be ready");
    };
    let mut foreign = anchors.clone();
    assert!(matches!(
        state.finalize_publication(*undo, &mut foreign),
        Err(CommitRejection::ForeignAnchorStore)
    ));

    state.undo(&mut anchors).unwrap();
    let PrepareHistoryOutcome::Ready(redo) = state.prepare_redo_publication(&anchors).unwrap()
    else {
        panic!("redo should be ready");
    };
    anchors.insert_byte_offset("a2", 4);
    assert!(matches!(
        state.finalize_publication(*redo, &mut anchors),
        Err(CommitRejection::StaleAnchorStore)
    ));
}

/// Repair from scalar offset 1 to grapheme boundary 3 must reach both journal copies.
#[test]
fn repaired_forward_selection_rebind_updates_journal_and_redo() {
    let (mut state, mut anchors) = doc("\u{301}");
    let mut transaction = tx("combining", state.revision(), vec![insert_at("a0", "e")]);
    transaction.metadata.selection = SelectionMetadataPair {
        before: SelectionMetadata::Present(caret(0)),
        after: SelectionMetadata::Present(caret(1)),
    };
    let mut token = state
        .prepare_forward_publication(&transaction, &anchors)
        .unwrap();
    assert_eq!(token.staged_source().after_len_bytes(), 3);
    token
        .rebind_forward_selection(SelectionMetadataPair {
            before: SelectionMetadata::Present(caret(0)),
            after: SelectionMetadata::Present(caret(3)),
        })
        .unwrap();
    state.finalize_publication(token, &mut anchors).unwrap();

    let entry = &state.history().applied()[0];
    assert_eq!(entry.selection_after, SelectionMetadata::Present(caret(3)));
    assert_eq!(
        entry.forward.metadata.selection.after,
        SelectionMetadata::Present(caret(3))
    );
    assert_eq!(entry.selection_before, SelectionMetadata::Present(caret(0)));
    assert_eq!(
        entry.forward.metadata.selection.before,
        SelectionMetadata::Present(caret(0))
    );
    state.undo(&mut anchors).unwrap();
    let HistoryOutcome::Committed {
        restored_selection, ..
    } = state.redo(&mut anchors).unwrap()
    else {
        panic!("redo should commit");
    };
    assert_eq!(restored_selection, SelectionRestore::Snapshot(caret(3)));
}

/// A failed rebind cannot change either captured selection copy.
#[test]
fn invalid_rebind_preserves_previous_selection_pair() {
    let (mut state, mut anchors) = doc("\u{301}");
    let mut transaction = tx("combining", state.revision(), vec![insert_at("a0", "e")]);
    transaction.metadata.selection = SelectionMetadataPair {
        before: SelectionMetadata::Present(caret(0)),
        after: SelectionMetadata::Present(caret(1)),
    };
    let mut token = state
        .prepare_forward_publication(&transaction, &anchors)
        .unwrap();
    let error = token
        .rebind_forward_selection(SelectionMetadataPair {
            before: SelectionMetadata::Present(caret(0)),
            after: SelectionMetadata::Present(caret(2)),
        })
        .unwrap_err();
    assert!(matches!(
        error,
        CommitRejection::SelectionMetadataInvalid { .. }
    ));
    state.finalize_publication(token, &mut anchors).unwrap();
    let entry = &state.history().applied()[0];
    assert_eq!(entry.selection_after, SelectionMetadata::Present(caret(1)));
    assert_eq!(
        entry.forward.metadata.selection.after,
        SelectionMetadata::Present(caret(1))
    );
}

#[test]
fn rebind_to_absent_keeps_journal_and_transaction_absent() {
    let (mut state, mut anchors) = doc("Hi");
    let mut transaction = tx("absent", state.revision(), vec![insert_at("a1", "X")]);
    transaction.metadata.selection = SelectionMetadataPair {
        before: SelectionMetadata::Present(caret(1)),
        after: SelectionMetadata::Present(caret(2)),
    };
    let mut token = state
        .prepare_forward_publication(&transaction, &anchors)
        .unwrap();
    token
        .rebind_forward_selection(SelectionMetadataPair::default())
        .unwrap();
    state.finalize_publication(token, &mut anchors).unwrap();
    let entry = &state.history().applied()[0];
    assert_eq!(entry.selection_before, SelectionMetadata::Absent);
    assert_eq!(entry.selection_after, SelectionMetadata::Absent);
    assert_eq!(
        entry.forward.metadata.selection,
        SelectionMetadataPair::default()
    );
    state.undo(&mut anchors).unwrap();
    let HistoryOutcome::Committed {
        restored_selection, ..
    } = state.redo(&mut anchors).unwrap()
    else {
        panic!("redo should commit");
    };
    assert_eq!(restored_selection, SelectionRestore::Absent);
}

#[test]
fn replay_rejects_selection_rebind_without_changing_restore() {
    let (mut state, mut anchors) = doc("Hi");
    state
        .commit(
            &tx("t1", state.revision(), vec![insert_at("a1", "X")]),
            &mut anchors,
        )
        .unwrap();
    let PrepareHistoryOutcome::Ready(mut token) = state.prepare_undo_publication(&anchors).unwrap()
    else {
        panic!("undo should be ready");
    };
    assert!(matches!(
        token.rebind_forward_selection(SelectionMetadataPair::default()),
        Err(CommitRejection::SelectionRebindRequiresForward)
    ));
    assert_eq!(
        token.restore_plan().restored_selection_after_finalize(),
        SelectionRestore::Absent
    );
    state.finalize_publication(*token, &mut anchors).unwrap();
}

// Bind both token and document to MAX so the stale-token gate cannot mask
// reservation ordering. A delayed reservation must fail the state comparison.
fn root_assert_finalize_epoch_atomicity(kind: &str) {
    let (mut state, mut anchors) = doc("Hello");
    state
        .commit(
            &tx("seed", state.revision(), vec![insert_at("a2", "X")]),
            &mut anchors,
        )
        .unwrap();
    if kind != "undo" {
        state.undo(&mut anchors).unwrap();
    }
    state.test_set_publication_epoch(u64::MAX - 1);
    let mut token = match kind {
        "forward" => state
            .prepare_forward_publication(
                &tx("next", state.revision(), vec![insert_at("a1", "Z")]),
                &anchors,
            )
            .unwrap(),
        "undo" => {
            let PrepareHistoryOutcome::Ready(token) =
                state.prepare_undo_publication(&anchors).unwrap()
            else {
                panic!("undo ready");
            };
            *token
        }
        "redo" => {
            let PrepareHistoryOutcome::Ready(token) =
                state.prepare_redo_publication(&anchors).unwrap()
            else {
                panic!("redo ready");
            };
            *token
        }
        _ => panic!("unknown test case"),
    };
    state.test_set_publication_epoch(u64::MAX);
    token.test_set_binding_epoch(u64::MAX);
    let ids = ["a0", "a1", "a2", "a3", "a4", "a5"];
    let before = snapshot_publication(&state, &anchors, &ids);
    let error = state.finalize_publication(token, &mut anchors).unwrap_err();
    assert!(matches!(error, CommitRejection::PublicationEpochExhausted));
    assert_publication_unchanged(&before, &snapshot_publication(&state, &anchors, &ids));
}

#[test]
fn root_finalize_exhaustion_forward_preserves_redo() {
    root_assert_finalize_epoch_atomicity("forward");
}

#[test]
fn root_finalize_exhaustion_undo_preserves_state() {
    root_assert_finalize_epoch_atomicity("undo");
}

#[test]
fn root_finalize_exhaustion_redo_preserves_state() {
    root_assert_finalize_epoch_atomicity("redo");
}
