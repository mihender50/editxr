//! Tests for F-042 Read-Only Mode.

use editxr_core::command::{AppCommand, InputEvent};
use editxr_core::reducer::reduce;
use editxr_core::state::{
    CoreOutcome, DiskIdentity, DocumentKey, EditorState, PathKey, SourceTarget,
};
use editxr_document::{
    Anchor, AnchorId, AnchorRef, AnchorTable, BufferRevision, ClientId, DocumentRope,
    DocumentState, EditOp, History, HistoryOutcome, LogicalPosition, MutationOrigin, Transaction,
    TransactionId, TransactionMetadata,
};
use std::path::PathBuf;

fn make_test_state(content: &str, readonly: bool) -> EditorState {
    let mut state = EditorState {
        editor_instance_id: Some(1),
        last_open_generation: 1,
        last_path_generation: 1,
        document_key: Some(DocumentKey {
            editor_instance_id: 1,
            open_generation: 1,
        }),
        path_key: Some(PathKey {
            canonical_path: PathBuf::from("spec.md"),
            path_generation: 1,
        }),
        disk_identity: Some(DiskIdentity {
            len: content.len() as u64,
            modified: None,
            unix_ids: None,
            content_sha256: None,
        }),
        path_verified: true,
        document: DocumentState::new(DocumentRope::from_bytes(content.as_bytes()).unwrap()),
        read_only: readonly,
        ..Default::default()
    };

    let _ = state.anchors.insert_anchor(Anchor {
        id: AnchorId("root".into()),
        affinity: editxr_document::Affinity::After,
        position: LogicalPosition::ByteOffset(0),
    });

    state
}

#[test]
fn read_only_preserves_canonical_source_and_revision() {
    // F-042-UBI-01: The system shall implement Read-Only Mode without bypassing
    // the canonical rope, workspace identity, capability policy, revision
    // checks, or single-writer reducer.
    let mut state = make_test_state("Alpha", true);
    assert!(state.is_read_only());
    assert_eq!(state.document.revision().get(), 0);
    assert_eq!(state.document.rope().to_bytes(), b"Alpha".as_slice());

    // Navigation commands are permitted
    reduce(
        &mut state,
        AppCommand::Input(InputEvent::Key("right".into())),
    );
    reduce(
        &mut state,
        AppCommand::Input(InputEvent::Key("shift+right".into())),
    );
    reduce(
        &mut state,
        AppCommand::Input(InputEvent::Key("down".into())),
    );
    reduce(
        &mut state,
        AppCommand::Input(InputEvent::Key("pageup".into())),
    );
    reduce(
        &mut state,
        AppCommand::Input(InputEvent::Key("pagedown".into())),
    );

    // State, revision, and rope remain clean and untouched
    assert_eq!(state.document.revision().get(), 0);
    assert_eq!(state.document.rope().to_bytes(), b"Alpha".as_slice());
    assert!(state.document.is_clean());
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PreservedStateSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    history: History,
    anchors: AnchorTable,
    document_key: Option<DocumentKey>,
    path_key: Option<PathKey>,
}

impl PreservedStateSnapshot {
    fn capture(state: &EditorState) -> Self {
        Self {
            bytes: state.document.rope().to_bytes(),
            revision: state.document.revision(),
            saved_revision: state.document.saved_revision(),
            history: state.document.history().clone(),
            anchors: state.anchors.clone(),
            document_key: state.document_key,
            path_key: state.path_key.clone(),
        }
    }
}

fn verify_preserved_snapshot(
    actual: &PreservedStateSnapshot,
    expected: &PreservedStateSnapshot,
) -> Result<(), String> {
    if actual.bytes != expected.bytes {
        return Err("canonical bytes changed across read-only denial".into());
    }
    if actual.revision != expected.revision {
        return Err("revision changed across read-only denial".into());
    }
    if actual.saved_revision != expected.saved_revision {
        return Err("saved revision changed across read-only denial".into());
    }
    if actual.anchors != expected.anchors {
        return Err("anchors changed across read-only denial".into());
    }
    if actual.document_key != expected.document_key || actual.path_key != expected.path_key {
        return Err("document or path identity changed across read-only denial".into());
    }
    if actual.history != expected.history
        || actual.history.applied() != expected.history.applied()
        || actual.history.redoable() != expected.history.redoable()
    {
        return Err(format!(
            "history changed across read-only denial: applied {} vs {}, redoable {} vs {}",
            actual.history.applied().len(),
            expected.history.applied().len(),
            actual.history.redoable().len(),
            expected.history.redoable().len(),
        ));
    }
    if actual.history.applied().is_empty() || actual.history.redoable().is_empty() {
        return Err("expected both applied and redoable history to remain non-empty".into());
    }
    Ok(())
}

fn make_insert_tx(
    id: &str,
    base_revision: BufferRevision,
    origin: MutationOrigin,
    text: &str,
) -> Transaction {
    Transaction {
        id: TransactionId(id.into()),
        base_revision,
        metadata: TransactionMetadata::default(),
        origin,
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("root".into()),
                affinity: editxr_document::Affinity::After,
            },
            text: text.into(),
        }],
    }
}

fn assert_read_only_snapshot_field_controls(before: &PreservedStateSnapshot) {
    // RPC-P3-01: passing populated history is the baseline for isolated controls.
    assert_eq!(verify_preserved_snapshot(before, before), Ok(()));

    let mut wrong_bytes = before.clone();
    wrong_bytes.bytes.push(b'!');
    assert_eq!(
        verify_preserved_snapshot(&wrong_bytes, before),
        Err("canonical bytes changed across read-only denial".into())
    );

    let mut wrong_revision = before.clone();
    wrong_revision.revision = before.revision.next();
    assert_eq!(
        verify_preserved_snapshot(&wrong_revision, before),
        Err("revision changed across read-only denial".into())
    );

    let mut wrong_saved_revision = before.clone();
    wrong_saved_revision.saved_revision = before.saved_revision.next();
    assert_eq!(
        verify_preserved_snapshot(&wrong_saved_revision, before),
        Err("saved revision changed across read-only denial".into())
    );

    let mut wrong_anchors = before.clone();
    let _ = wrong_anchors.anchors.insert_anchor(Anchor {
        id: AnchorId("oracle-control-extra".into()),
        affinity: editxr_document::Affinity::After,
        position: LogicalPosition::ByteOffset(0),
    });
    assert_eq!(
        verify_preserved_snapshot(&wrong_anchors, before),
        Err("anchors changed across read-only denial".into())
    );

    let mut wrong_document_key = before.clone();
    wrong_document_key.document_key = None;
    assert_eq!(
        verify_preserved_snapshot(&wrong_document_key, before),
        Err("document or path identity changed across read-only denial".into())
    );

    let mut wrong_path_key = before.clone();
    wrong_path_key.path_key = None;
    assert_eq!(
        verify_preserved_snapshot(&wrong_path_key, before),
        Err("document or path identity changed across read-only denial".into())
    );
}

fn assert_read_only_denial_preserves_populated_redo_branch() {
    let mut state = make_test_state("Alpha", false);
    let first_tx = make_insert_tx(
        "tx-seed-1",
        state.document.revision(),
        MutationOrigin::HumanInput,
        " One",
    );
    state
        .document
        .commit(&first_tx, &mut state.anchors)
        .expect("first writable commit succeeds");
    let history_without_redo = state.document.history().clone();

    let second_tx = make_insert_tx(
        "tx-seed-2",
        state.document.revision(),
        MutationOrigin::HumanInput,
        " Two",
    );
    state
        .document
        .commit(&second_tx, &mut state.anchors)
        .expect("second writable commit succeeds");
    let post_second_commit_bytes = state.document.rope().to_bytes();

    let undo_outcome = state
        .document
        .undo(&mut state.anchors)
        .expect("undo after two commits succeeds");
    assert!(matches!(undo_outcome, HistoryOutcome::Committed { .. }));
    assert_eq!(state.document.history().applied().len(), 1);
    assert_eq!(state.document.history().redoable().len(), 1);
    assert_ne!(state.document.rope().to_bytes(), post_second_commit_bytes);

    state.selection_revision = state.document.revision();
    state.read_only = true;
    let before = PreservedStateSnapshot::capture(&state);
    let target = SourceTarget {
        document_key: state.document_key.unwrap(),
        path_key: state.path_key.clone().unwrap(),
    };
    let denied_tx = make_insert_tx(
        "tx-readonly-agent",
        before.revision,
        MutationOrigin::Agent {
            client_id: ClientId("agent-2".into()),
        },
        " Blocked",
    );

    let effects = reduce(
        &mut state,
        AppCommand::SemanticEdit {
            target: target.clone(),
            transaction: denied_tx,
            anchors: Vec::new(),
        },
    );
    assert_eq!(state.last_outcome, Some(CoreOutcome::ReadOnlyDenied));
    assert!(
        effects.is_empty(),
        "denied read-only edit must produce no effects"
    );

    let after_denied = PreservedStateSnapshot::capture(&state);
    assert_eq!(
        verify_preserved_snapshot(&after_denied, &before),
        Ok(()),
        "read-only denial must preserve full state including redo history"
    );

    assert_read_only_snapshot_field_controls(&before);

    // Test-local negative control: clearing the redo branch while keeping bytes and
    // revision identical must be rejected by the same preservation oracle.
    let mut cleared_redo = before.clone();
    cleared_redo.history = history_without_redo;
    assert_eq!(cleared_redo.bytes, before.bytes);
    assert_eq!(cleared_redo.revision, before.revision);
    let error = verify_preserved_snapshot(&cleared_redo, &before)
        .expect_err("oracle must reject a snapshot whose redo branch was cleared");
    assert!(
        error.contains("history changed across read-only denial"),
        "cleared redo must report a history mismatch: {error}"
    );

    // Disabling read-only allows SemanticRedo through reduce to replay the preserved entry.
    state.read_only = false;
    let expected_redo_rev = before.revision.next();
    let _redo_effects = reduce(&mut state, AppCommand::SemanticRedo { target });
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::Committed(expected_redo_rev))
    );
    assert_eq!(state.document.revision(), expected_redo_rev);
    assert_eq!(state.document.rope().to_bytes(), post_second_commit_bytes);
    assert_eq!(state.document.history().applied().len(), 2);
    assert!(state.document.history().redoable().is_empty());
    assert!(!state.document.history().can_redo());
}

// traceability: F-042-UNW-01 - Read-only rejection preserves canonical bytes, revision, identity, anchors, and populated undo/redo history so redo succeeds after read-only is disabled.
// mutant: clear the redo branch on a denied read-only agent edit while keeping bytes and revision unchanged (rejected by verify_preserved_snapshot).
// mutant: replace each isolated snapshot control diagnostic (and passing baseline expectation) with a wrong marker; assertion-sensitivity evidence only.
#[test]
fn read_only_failed_preconditions_preserves_canonical_state() {
    // F-042-UNW-01: If Read-Only Mode cannot complete its preconditions or
    // external effects, the system shall preserve the last valid canonical
    // document state and report the failure without partial mutation.
    let mut state = make_test_state("Alpha", true);
    let rev_before = state.document.revision();
    let bytes_before = state.document.rope().to_bytes();

    let target = SourceTarget {
        document_key: state.document_key.unwrap(),
        path_key: state.path_key.clone().unwrap(),
    };

    let tx = Transaction {
        id: TransactionId("tx-mutate".into()),
        base_revision: rev_before,
        metadata: TransactionMetadata::default(),
        origin: MutationOrigin::Agent {
            client_id: ClientId("agent-1".into()),
        },
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("root".into()),
                affinity: editxr_document::Affinity::After,
            },
            text: " Mutation".into(),
        }],
    };

    reduce(
        &mut state,
        AppCommand::SemanticEdit {
            target,
            transaction: tx,
            anchors: Vec::new(),
        },
    );

    // Rejected with ReadOnlyDenied
    assert_eq!(state.last_outcome, Some(CoreOutcome::ReadOnlyDenied));
    assert_eq!(state.document.revision(), rev_before);
    assert_eq!(state.document.rope().to_bytes(), bytes_before);

    assert_read_only_denial_preserves_populated_redo_branch();
}

#[test]
fn scenario_read_only_human_mutation_is_denied() {
    // Scenario: Human mutation is denied
    // Given editxr opened "spec.md" with --readonly
    // And the source is "Alpha"
    // And the buffer revision is 0
    let mut state = make_test_state("Alpha", true);
    assert_eq!(state.document.revision().get(), 0);
    assert_eq!(state.document.rope().to_bytes(), b"Alpha".as_slice());

    // When the user types "X"
    reduce(&mut state, AppCommand::Input(InputEvent::Key("X".into())));

    // Then the source shall remain "Alpha"
    assert_eq!(state.document.rope().to_bytes(), b"Alpha".as_slice());
    // And the buffer revision shall remain 0
    assert_eq!(state.document.revision().get(), 0);
    // And the UI shall indicate that the document is read-only
    assert_eq!(state.last_outcome, Some(CoreOutcome::ReadOnlyDenied));
    assert!(state.status_label().contains("[Read-Only]"));
}
