//! Tests for F-033 New / Untitled Document.

use std::path::PathBuf;

use editxr_core::command::{AppCommand, InputEvent, SaveAsChoice};
use editxr_core::effect::{Effect, WriteExpectation};
use editxr_core::reducer::reduce;
use editxr_core::state::{
    CoreOutcome, DiskIdentity, DocumentKey, EditorState, EffectId, PathKey, SaveAsModal, SaveFlight,
};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRef, AnchorTable, BufferRevision, ClientId, DocumentRope,
    EditOp, History, LogicalPosition, MutationOrigin, Transaction, TransactionId,
    TransactionMetadata,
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

struct UntitledBaselineSnapshot {
    open_modal: SaveAsModal,
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    is_clean: bool,
    history: History,
    anchors: AnchorTable,
    document_key: Option<DocumentKey>,
    last_path_generation: u64,
    path_verified: bool,
}

impl UntitledBaselineSnapshot {
    fn capture(state: &EditorState) -> Self {
        let open_modal = state
            .save_as_modal
            .clone()
            .expect("SaveAsModal must be open when snapshotting baseline");
        Self {
            open_modal,
            bytes: state.document.rope().to_bytes(),
            revision: state.document.revision(),
            saved_revision: state.document.saved_revision(),
            is_clean: state.document.is_clean(),
            history: state.document.history().clone(),
            anchors: state.anchors.clone(),
            document_key: state.document_key,
            last_path_generation: state.last_path_generation,
            path_verified: state.path_verified,
        }
    }
}

#[derive(Clone)]
struct ObservedUntitledStep {
    effects: Vec<Effect>,
    last_outcome: Option<CoreOutcome>,
    is_modal_active: bool,
    save_as_modal: Option<SaveAsModal>,
    path_key: Option<PathKey>,
    disk_identity: Option<DiskIdentity>,
    save_flight: Option<SaveFlight>,
    status_path: String,
    document_key: Option<DocumentKey>,
    last_path_generation: u64,
    path_verified: bool,
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    is_clean: bool,
    history: History,
    anchors: AnchorTable,
}

impl ObservedUntitledStep {
    fn capture(effects: Vec<Effect>, state: &EditorState) -> Self {
        Self {
            effects,
            last_outcome: state.last_outcome.clone(),
            is_modal_active: state.is_save_as_modal_active(),
            save_as_modal: state.save_as_modal.clone(),
            path_key: state.path_key.clone(),
            disk_identity: state.disk_identity,
            save_flight: state.save_flight.clone(),
            status_path: state.status_path().to_string(),
            document_key: state.document_key,
            last_path_generation: state.last_path_generation,
            path_verified: state.path_verified,
            bytes: state.document.rope().to_bytes(),
            revision: state.document.revision(),
            saved_revision: state.document.saved_revision(),
            is_clean: state.document.is_clean(),
            history: state.document.history().clone(),
            anchors: state.anchors.clone(),
        }
    }
}

#[derive(Clone, Copy)]
enum ModalExpectation {
    OpenAfterEmptyDestinationRejection,
    ClosedAfterCancel,
    ReopenedOnCtrlS,
}

fn validate_untitled_save_as_step(
    observed: &ObservedUntitledStep,
    baseline: &UntitledBaselineSnapshot,
    modal_expectation: ModalExpectation,
) -> Result<(), &'static str> {
    if !observed.effects.is_empty() {
        return Err("unexpected reducer effects emitted");
    }
    match modal_expectation {
        ModalExpectation::OpenAfterEmptyDestinationRejection => {
            if observed.last_outcome
                != Some(CoreOutcome::Rejected(
                    "destination path cannot be empty".to_string(),
                ))
            {
                return Err("unexpected outcome for empty Save As destination");
            }
            if !observed.is_modal_active {
                return Err("SaveAsModal became inactive on empty destination");
            }
            let Some(modal) = &observed.save_as_modal else {
                return Err("SaveAsModal was consumed on empty destination");
            };
            if !modal.is_open
                || modal.destination != baseline.open_modal.destination
                || modal != &baseline.open_modal
            {
                return Err("SaveAsModal fields mutated on empty destination");
            }
        }
        ModalExpectation::ClosedAfterCancel => {
            if observed.is_modal_active || observed.save_as_modal.is_some() {
                return Err("SaveAsModal remained open after Cancel");
            }
        }
        ModalExpectation::ReopenedOnCtrlS => {
            if !observed.is_modal_active {
                return Err("SaveAsModal failed to reopen on Ctrl+S");
            }
            let Some(modal) = &observed.save_as_modal else {
                return Err("SaveAsModal missing after Ctrl+S reopen");
            };
            if !modal.is_open
                || modal.destination != baseline.open_modal.destination
                || modal != &baseline.open_modal
            {
                return Err("reopened SaveAsModal fields mismatch baseline");
            }
        }
    }
    if observed.path_key.is_some() {
        return Err("path_key installed without valid Save As destination");
    }
    if observed.disk_identity.is_some() {
        return Err("disk_identity installed on untitled document");
    }
    if observed.save_flight.is_some() {
        return Err("save_flight started without valid Save As destination");
    }
    if observed.status_path != "[Untitled]" {
        return Err("status_path drifted from [Untitled]");
    }
    if observed.document_key != baseline.document_key {
        return Err("document_key changed");
    }
    if observed.last_path_generation != baseline.last_path_generation {
        return Err("last_path_generation changed");
    }
    if observed.path_verified != baseline.path_verified {
        return Err("path_verified changed");
    }
    if observed.bytes != baseline.bytes {
        return Err("canonical rope bytes changed");
    }
    if observed.revision != baseline.revision {
        return Err("buffer revision changed");
    }
    if observed.saved_revision != baseline.saved_revision {
        return Err("saved_revision changed");
    }
    if observed.is_clean != baseline.is_clean {
        return Err("dirty/clean status changed");
    }
    if observed.history != baseline.history {
        return Err("canonical undo/redo history changed");
    }
    if observed.anchors != baseline.anchors {
        return Err("anchor table changed");
    }
    Ok(())
}

fn assert_validator_rejects_corrupted_untitled_outcomes(
    valid_rejected_step: &ObservedUntitledStep,
    baseline: &UntitledBaselineSnapshot,
    rope_snapshot: &DocumentRope,
) {
    let doc_key = baseline
        .document_key
        .expect("untitled document must hold a DocumentKey");
    let synthetic_path_key = PathKey {
        canonical_path: PathBuf::from("unexpected.md"),
        path_generation: 1,
    };
    let synthetic_effect_id = EffectId {
        editor_instance_id: doc_key.editor_instance_id,
        open_generation: doc_key.open_generation,
        effect_sequence: 1,
    };

    let mut with_write_effect = valid_rejected_step.clone();
    with_write_effect.effects.push(Effect::WriteFile {
        document_key: doc_key,
        path_key: synthetic_path_key.clone(),
        effect_id: synthetic_effect_id,
        snapshot_revision: baseline.revision,
        expected: WriteExpectation::New,
        snapshot: Box::new(rope_snapshot.clone()),
    });
    assert_eq!(
        validate_untitled_save_as_step(
            &with_write_effect,
            baseline,
            ModalExpectation::OpenAfterEmptyDestinationRejection,
        ),
        Err("unexpected reducer effects emitted")
    );

    let mut with_installed_path = valid_rejected_step.clone();
    with_installed_path.path_key = Some(synthetic_path_key.clone());
    assert_eq!(
        validate_untitled_save_as_step(
            &with_installed_path,
            baseline,
            ModalExpectation::OpenAfterEmptyDestinationRejection,
        ),
        Err("path_key installed without valid Save As destination")
    );

    let mut with_disk_identity = valid_rejected_step.clone();
    with_disk_identity.disk_identity = Some(DiskIdentity {
        len: u64::try_from(baseline.bytes.len()).expect("len fits u64"),
        modified: None,
        unix_ids: None,
        content_sha256: None,
    });
    assert_eq!(
        validate_untitled_save_as_step(
            &with_disk_identity,
            baseline,
            ModalExpectation::OpenAfterEmptyDestinationRejection,
        ),
        Err("disk_identity installed on untitled document")
    );

    let mut with_save_flight = valid_rejected_step.clone();
    with_save_flight.save_flight = Some(SaveFlight {
        document_key: doc_key,
        path_key: synthetic_path_key,
        effect_id: synthetic_effect_id,
        snapshot_revision: baseline.revision,
    });
    assert_eq!(
        validate_untitled_save_as_step(
            &with_save_flight,
            baseline,
            ModalExpectation::OpenAfterEmptyDestinationRejection,
        ),
        Err("save_flight started without valid Save As destination")
    );

    let mut with_closed_modal = valid_rejected_step.clone();
    with_closed_modal.is_modal_active = false;
    with_closed_modal.save_as_modal = None;
    assert_eq!(
        validate_untitled_save_as_step(
            &with_closed_modal,
            baseline,
            ModalExpectation::OpenAfterEmptyDestinationRejection,
        ),
        Err("SaveAsModal became inactive on empty destination")
    );

    let mut with_mutated_destination = valid_rejected_step.clone();
    with_mutated_destination.save_as_modal = Some(SaveAsModal {
        destination: Some(PathBuf::from("leaked.md")),
        is_open: true,
    });
    assert_eq!(
        validate_untitled_save_as_step(
            &with_mutated_destination,
            baseline,
            ModalExpectation::OpenAfterEmptyDestinationRejection,
        ),
        Err("SaveAsModal fields mutated on empty destination")
    );
}

// traceability: F-033-UNW-01 - repeated empty Save As confirmations on a dirty untitled buffer emit no effects, preserve the open SaveAsModal and untitled identity, and reopen cleanly after Cancel
// mutant: AppCommand::SaveAsChoice(SaveAsChoice::Confirm) fails to restore state.save_as_modal when rejecting an empty destination path
#[test]
fn untitled_failed_save_as_preserves_canonical_state() {
    // F-033-UNW-01: If New / Untitled Document cannot complete its preconditions
    // or external effects, the system shall preserve the last valid canonical
    // document state and report the failure without partial mutation.
    let mut state = EditorState::new_untitled();
    commit_insert(&mut state, "Permanent Content");

    let rev_before = state.document.revision();
    let bytes_before = state.document.rope().to_bytes();
    assert!(!state.document.is_clean());
    assert_eq!(state.path_key, None);
    assert_eq!(state.disk_identity, None);
    assert_eq!(state.save_flight, None);
    assert_eq!(state.status_path(), "[Untitled]");

    // Trigger save as modal via Ctrl+S
    let open_effects = reduce(
        &mut state,
        AppCommand::Input(InputEvent::Key("ctrl+s".to_string())),
    );
    assert!(state.is_save_as_modal_active());
    assert_eq!(open_effects, Vec::<Effect>::new());
    assert_eq!(state.path_key, None);
    assert_eq!(state.disk_identity, None);
    assert_eq!(state.save_flight, None);

    let baseline = UntitledBaselineSnapshot::capture(&state);
    assert!(baseline.open_modal.is_open);
    assert_eq!(baseline.open_modal.destination, None);
    assert!(baseline.document_key.is_some());
    assert_eq!(baseline.last_path_generation, 0);
    assert!(!baseline.path_verified);
    assert_eq!(baseline.saved_revision.get(), 0);
    assert!(!baseline.history.is_empty());

    // Confirm with invalid empty path twice
    let reject_effects_1 = reduce(
        &mut state,
        AppCommand::SaveAsChoice(SaveAsChoice::Confirm(PathBuf::from(""))),
    );

    // Error reported and modal preserved
    assert!(matches!(state.last_outcome, Some(CoreOutcome::Rejected(_))));
    assert_eq!(state.document.revision(), rev_before);
    assert_eq!(state.document.rope().to_bytes(), bytes_before);
    let observed_reject_1 = ObservedUntitledStep::capture(reject_effects_1, &state);
    assert_eq!(
        validate_untitled_save_as_step(
            &observed_reject_1,
            &baseline,
            ModalExpectation::OpenAfterEmptyDestinationRejection,
        ),
        Ok(())
    );

    let reject_effects_2 = reduce(
        &mut state,
        AppCommand::SaveAsChoice(SaveAsChoice::Confirm(PathBuf::new())),
    );
    let observed_reject_2 = ObservedUntitledStep::capture(reject_effects_2, &state);
    assert_eq!(
        validate_untitled_save_as_step(
            &observed_reject_2,
            &baseline,
            ModalExpectation::OpenAfterEmptyDestinationRejection,
        ),
        Ok(())
    );

    // Corrupted-result/snapshot negative controls through the exact same validator
    // with matching bytes and revision.
    assert_validator_rejects_corrupted_untitled_outcomes(
        &observed_reject_1,
        &baseline,
        state.document.rope(),
    );

    // Cancel modal
    let cancel_effects = reduce(&mut state, AppCommand::SaveAsChoice(SaveAsChoice::Cancel));
    assert!(!state.is_save_as_modal_active());
    assert_eq!(state.document.revision(), rev_before);
    assert_eq!(state.document.rope().to_bytes(), bytes_before);
    let observed_cancel = ObservedUntitledStep::capture(cancel_effects, &state);
    assert_eq!(
        validate_untitled_save_as_step(
            &observed_cancel,
            &baseline,
            ModalExpectation::ClosedAfterCancel,
        ),
        Ok(())
    );

    // Reopen with Ctrl+S to prove the route remains usable and side-effect free
    let reopen_effects = reduce(
        &mut state,
        AppCommand::Input(InputEvent::Key("ctrl+s".to_string())),
    );
    assert!(state.is_save_as_modal_active());
    let observed_reopen = ObservedUntitledStep::capture(reopen_effects, &state);
    assert_eq!(
        validate_untitled_save_as_step(
            &observed_reopen,
            &baseline,
            ModalExpectation::ReopenedOnCtrlS,
        ),
        Ok(())
    );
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
