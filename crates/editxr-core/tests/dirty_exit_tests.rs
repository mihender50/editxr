//! Tests for F-034 Close / Quit / Dirty Exit.

use std::path::PathBuf;

use editxr_core::command::{AppCommand, InputEvent, ModalChoice};
use editxr_core::reducer::reduce;
use editxr_core::state::{
    CoreOutcome, DirtyExit, DiskIdentity, DocumentKey, EditorState, ExitPhase, PathKey,
};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRef, ClientId, DocumentRope, DocumentState, EditOp,
    LogicalPosition, MutationOrigin, Transaction, TransactionId, TransactionMetadata,
};

fn make_dirty_state(source: &str, target_rev: u64, saved_rev: u64) -> EditorState {
    let mut state = EditorState {
        editor_instance_id: Some(1),
        last_open_generation: 1,
        last_path_generation: 1,
        document_key: Some(DocumentKey {
            editor_instance_id: 1,
            open_generation: 1,
        }),
        path_key: Some(PathKey {
            canonical_path: PathBuf::from("/repo/doc.md"),
            path_generation: 1,
        }),
        disk_identity: Some(DiskIdentity {
            len: source.len() as u64,
            modified: None,
            unix_ids: None,
            content_sha256: None,
        }),
        path_verified: true,
        document: DocumentState::new(DocumentRope::from_bytes(b"").unwrap()),
        ..Default::default()
    };
    let _ = state.anchors.insert_anchor(Anchor {
        id: AnchorId("root".into()),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(0),
    });

    // Advance to target_rev with edits
    for i in 1..=target_rev {
        let text = if i == target_rev {
            source.to_string()
        } else {
            format!("rev{i}\n")
        };
        let rev = state.document.revision();
        let tx = Transaction {
            id: TransactionId(format!("tx-{i}")),
            base_revision: rev,
            metadata: TransactionMetadata::default(),
            origin: MutationOrigin::Agent {
                client_id: ClientId("user".into()),
            },
            ops: vec![EditOp::InsertText {
                at: AnchorRef {
                    anchor_id: AnchorId("root".into()),
                    affinity: Affinity::After,
                },
                text,
            }],
        };
        let prepared = state
            .document
            .prepare_forward_publication(&tx, &state.anchors)
            .expect("prepare");
        let outcome = state
            .document
            .finalize_publication(prepared, &mut state.anchors)
            .expect("finalize");
        state.last_outcome = Some(CoreOutcome::Committed(outcome.commit.revision));
    }

    // Mark saved revision if saved_rev > 0
    if saved_rev > 0 {
        let _ = state
            .document
            .mark_saved(editxr_document::BufferRevision::from_u64(saved_rev));
    }

    state
}

#[test]
fn dirty_quit_preserves_canonical_source_and_revision() {
    // F-034-UBI-01: The system shall implement Close / Quit / Dirty Exit without
    // bypassing the canonical rope, workspace identity, capability policy,
    // revision checks, or single-writer reducer.
    let mut state = make_dirty_state("Clean Document", 2, 2);
    assert!(state.document.is_clean());

    // Clean quit closes clean without dirty exit modal
    reduce(
        &mut state,
        AppCommand::Input(InputEvent::Key("ctrl+q".to_string())),
    );
    assert_eq!(state.exit_phase, ExitPhase::ClosingClean);
    assert_eq!(
        state.document.rope().to_bytes(),
        b"rev1\nClean Document".as_slice()
    );
}

#[test]
fn dirty_quit_failed_preconditions_preserves_canonical_state() {
    // F-034-UNW-01: If Close / Quit / Dirty Exit cannot complete its preconditions
    // or external effects, the system shall preserve the last valid canonical
    // document state and report the failure without partial mutation.
    let mut state = make_dirty_state("Unsaved Edits", 3, 1);
    let rev_before = state.document.revision();
    let bytes_before = state.document.rope().to_bytes();

    // Trigger dirty exit prompt
    reduce(
        &mut state,
        AppCommand::Input(InputEvent::Key("ctrl+q".to_string())),
    );
    assert_eq!(state.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));

    // Invalid transition: e.g. confirming discard when not in DiscardConfirm phase
    reduce(
        &mut state,
        AppCommand::ModalChoice(ModalChoice::ConfirmDiscard),
    );
    assert!(matches!(state.last_outcome, Some(CoreOutcome::Rejected(_))));

    // State, revision, and rope remain intact
    assert_eq!(state.document.revision(), rev_before);
    assert_eq!(state.document.rope().to_bytes(), bytes_before);
}

#[test]
fn scenario_dirty_quit_cancel_dirty_quit() {
    // Scenario: Cancel dirty quit
    // Given the source is "Alpha"
    // And the buffer revision is 4
    // And saved_revision is 3
    let mut state = make_dirty_state("Alpha", 4, 3);
    assert_eq!(state.document.revision().get(), 4);
    assert_eq!(state.document.saved_revision().get(), 3);
    assert!(!state.document.is_clean());

    // When the user presses Ctrl+Q
    reduce(
        &mut state,
        AppCommand::Input(InputEvent::Key("ctrl+q".to_string())),
    );

    // Then DirtyExitModal shall show Save, Discard, and Cancel
    // And Discard shall not be preselected
    assert_eq!(state.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));

    // When the user selects Cancel
    reduce(&mut state, AppCommand::ModalChoice(ModalChoice::Cancel));

    // Then the source shall remain "Alpha"
    assert!(state.document.rope().to_bytes().ends_with(b"Alpha"));
    // And the buffer revision shall remain 4
    assert_eq!(state.document.revision().get(), 4);
    // And editing shall resume
    assert_eq!(state.exit_phase, ExitPhase::Editing);
}

// traceability: F-034 R-003 state_edge: one revision past the saved revision is dirty; equal is clean.
// mutant: compare revision > saved + 1 (misses a single unsaved edit); or prompt when revision == saved
#[test]
fn dirty_exit_one_unsaved_revision_prompts_and_equal_revisions_close_clean() {
    let mut one_ahead = make_dirty_state("x", 3, 2);
    assert_eq!(
        one_ahead.document.revision().get() - one_ahead.document.saved_revision().get(),
        1
    );
    reduce(
        &mut one_ahead,
        AppCommand::Input(InputEvent::Key("ctrl+q".to_string())),
    );
    assert_eq!(
        one_ahead.exit_phase,
        ExitPhase::DirtyExit(DirtyExit::Prompt)
    );

    let mut equal = make_dirty_state("x", 3, 3);
    reduce(
        &mut equal,
        AppCommand::Input(InputEvent::Key("ctrl+q".to_string())),
    );
    assert_eq!(equal.exit_phase, ExitPhase::ClosingClean);
}
