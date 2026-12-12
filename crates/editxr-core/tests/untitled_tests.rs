//! Tests for F-033 New / Untitled Document.

use std::path::PathBuf;

use editxr_core::command::{AppCommand, InputEvent, SaveAsChoice};
use editxr_core::reducer::reduce;
use editxr_core::state::{CoreOutcome, EditorState};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRef, ClientId, EditOp, LogicalPosition, MutationOrigin,
    Transaction, TransactionId, TransactionMetadata,
};

fn commit_insert(state: &mut EditorState, text: &str) {
    let rev = state.document.revision();
    let _ = state.anchors.insert_anchor(Anchor {
        id: AnchorId("doc_start".into()),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(0),
    });
    let tx = Transaction {
        id: TransactionId("tx-insert".into()),
        base_revision: rev,
        metadata: TransactionMetadata::default(),
        origin: MutationOrigin::Agent {
            client_id: ClientId("test".into()),
        },
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("doc_start".into()),
                affinity: Affinity::After,
            },
            text: text.into(),
        }],
    };
    let prepared = state
        .document
        .prepare_forward_publication(&tx, &state.anchors)
        .expect("prepare tx");
    let outcome = state
        .document
        .finalize_publication(prepared, &mut state.anchors)
        .expect("finalize tx");
    state.last_outcome = Some(CoreOutcome::Committed(outcome.commit.revision));
}

#[test]
fn untitled_preserves_canonical_source_and_revision() {
    // F-033-UBI-01: The system shall implement New / Untitled Document without
    // bypassing the canonical rope, workspace identity, capability policy,
    // revision checks, or single-writer reducer.
    let mut state = EditorState::new_untitled();

    assert_eq!(state.document.revision().get(), 0);
    assert_eq!(state.document.rope().to_bytes(), Vec::<u8>::new());
    assert!(state.document.is_clean());
    assert!(state.path_key.is_none());
    assert_eq!(state.status_path(), "[Untitled]");

    commit_insert(&mut state, "# New Doc\n");
    assert_eq!(state.document.revision().get(), 1);
    assert_eq!(state.document.rope().to_bytes(), b"# New Doc\n".as_slice());
    assert!(!state.document.is_clean());
}

#[test]
fn untitled_failed_save_as_preserves_canonical_state() {
    // F-033-UNW-01: If New / Untitled Document cannot complete its preconditions
    // or external effects, the system shall preserve the last valid canonical
    // document state and report the failure without partial mutation.
    let mut state = EditorState::new_untitled();
    commit_insert(&mut state, "Permanent Content");

    let rev_before = state.document.revision();
    let bytes_before = state.document.rope().to_bytes();

    // Trigger save as modal via Ctrl+S
    reduce(
        &mut state,
        AppCommand::Input(InputEvent::Key("ctrl+s".to_string())),
    );
    assert!(state.is_save_as_modal_active());

    // Confirm with invalid empty path
    reduce(
        &mut state,
        AppCommand::SaveAsChoice(SaveAsChoice::Confirm(PathBuf::from(""))),
    );

    // Error reported and modal preserved
    assert!(matches!(state.last_outcome, Some(CoreOutcome::Rejected(_))));
    assert_eq!(state.document.revision(), rev_before);
    assert_eq!(state.document.rope().to_bytes(), bytes_before);

    // Cancel modal
    reduce(&mut state, AppCommand::SaveAsChoice(SaveAsChoice::Cancel));
    assert!(!state.is_save_as_modal_active());
    assert_eq!(state.document.revision(), rev_before);
    assert_eq!(state.document.rope().to_bytes(), bytes_before);
}

#[test]
fn scenario_untitled_launch_edit_save() {
    // Scenario: Launch, edit, and save an untitled document
    // Given editxr is launched with no file argument
    let mut state = EditorState::new_untitled();

    // Then the canonical source shall be ""
    assert_eq!(state.document.rope().to_bytes(), Vec::<u8>::new());
    // And the document path shall be absent
    assert!(state.path_key.is_none());
    // And the status path shall be "[Untitled]"
    assert_eq!(state.status_path(), "[Untitled]");
    // And the buffer revision shall be 0
    assert_eq!(state.document.revision().get(), 0);

    // When the user types "# Alpha"
    commit_insert(&mut state, "# Alpha");

    // Then the canonical source shall be "# Alpha"
    assert_eq!(state.document.rope().to_bytes(), b"# Alpha".as_slice());
    // And the buffer revision shall be 1
    assert_eq!(state.document.revision().get(), 1);
    // And the buffer shall be dirty
    assert!(!state.document.is_clean());

    // When the user presses Ctrl+S
    let effects = reduce(
        &mut state,
        AppCommand::Input(InputEvent::Key("ctrl+s".to_string())),
    );

    // Then SaveAsModal shall open
    assert!(state.is_save_as_modal_active());
    // And no disk file shall be created until a destination is confirmed
    assert_eq!(effects, [] as [editxr_core::effect::Effect; 0]);
    assert!(state.save_flight.is_none());

    // Destination confirmed
    let target_path = PathBuf::from("alpha.md");
    let save_effects = reduce(
        &mut state,
        AppCommand::SaveAsChoice(SaveAsChoice::Confirm(target_path)),
    );
    assert_eq!(state.status_path(), "alpha.md");
    assert_ne!(save_effects, [] as [editxr_core::effect::Effect; 0]);
}

// traceability: F-033 R-003 state_edge: a clean, empty untitled buffer at revision 0.
// mutant: Ctrl+S on an untitled buffer emits a write effect without a destination; or the empty buffer reports dirty
#[test]
fn untitled_clean_empty_buffer_ctrl_s_opens_save_as_and_changes_nothing() {
    let mut state = EditorState::new_untitled();
    assert!(state.document.is_clean());
    let effects = reduce(
        &mut state,
        AppCommand::Input(InputEvent::Key("ctrl+s".to_string())),
    );
    assert!(state.is_save_as_modal_active());
    assert_eq!(effects, [] as [editxr_core::effect::Effect; 0]);
    assert!(state.save_flight.is_none());
    assert!(state.path_key.is_none());
    assert_eq!(state.document.revision().get(), 0);
    assert!(state.document.rope().to_bytes().is_empty());
    // Cancel returns to an untitled buffer: still no path, still clean.
    reduce(&mut state, AppCommand::SaveAsChoice(SaveAsChoice::Cancel));
    assert!(!state.is_save_as_modal_active());
    assert!(state.path_key.is_none());
    assert!(state.document.is_clean());
}
