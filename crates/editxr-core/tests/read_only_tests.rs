//! Tests for F-042 Read-Only Mode.

use editxr_core::command::{AppCommand, InputEvent};
use editxr_core::reducer::reduce;
use editxr_core::state::{
    CoreOutcome, DiskIdentity, DocumentKey, EditorState, PathKey, SourceTarget,
};
use editxr_document::{
    Anchor, AnchorId, AnchorRef, ClientId, DocumentRope, DocumentState, EditOp, LogicalPosition,
    MutationOrigin, Transaction, TransactionId, TransactionMetadata,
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
