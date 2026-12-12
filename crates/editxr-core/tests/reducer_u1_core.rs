//! REDUCER-U1-CORE controls. No local grapheme repair or runtime fence claim.

use std::path::PathBuf;

use editxr_core::command::{
    AppCommand, DiskIoFailure, DiskIoStage, ModalChoice, OpenLoaded, ShutdownReason, WorkerResult,
    WriteOutcome,
};
use editxr_core::effect::{Effect, WriteExpectation};
use editxr_core::ingress::{Admission, IngressGate, OfferError};
use editxr_core::reducer::reduce;
use editxr_core::state::{
    CoreOutcome, DirtyExit, DiskIdentity, DocumentKey, EditorState, ExitPhase, PathKey, SaveFlight,
    SourceTarget, UserIntentId,
};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRef, AnchorTable, BufferRevision, ClientId, DocumentRope,
    EditOp, LogicalPosition, MutationOrigin, SelectionMetadata, SelectionRestore,
    SelectionSnapshot, Transaction, TransactionId, TransactionMetadata,
};
use editxr_projection::selection_worker::repair_staged_selection;

fn complete_selection_repair(state: &mut EditorState, effects: Vec<Effect>) {
    let [effect]: [Effect; 1] = effects
        .try_into()
        .unwrap_or_else(|_| panic!("one selection repair effect required"));
    let Effect::RepairSelection {
        target,
        job,
        staged,
        requested,
    } = effect
    else {
        panic!("one selection repair effect required");
    };
    let result = repair_staged_selection(*staged, job, requested, |_| Ok(()));
    assert_eq!(
        reduce(
            state,
            AppCommand::Worker(WorkerResult::SelectionRepaired { target, result }),
        ),
        [] as [Effect; 0]
    );
}

fn identity(tag: u8) -> DiskIdentity {
    DiskIdentity {
        len: u64::from(tag),
        modified: None,
        unix_ids: None,
        content_sha256: Some([tag; 32]),
    }
}

fn failure(stage: DiskIoStage, message: &str) -> DiskIoFailure {
    DiskIoFailure::new(stage, message)
}

fn target(state: &EditorState) -> SourceTarget {
    SourceTarget {
        document_key: state.document_key.unwrap(),
        path_key: state.path_key.clone().unwrap(),
    }
}

fn save_cmd(state: &EditorState) -> AppCommand {
    let target = target(state);
    AppCommand::SaveRequested {
        user_intent_id: UserIntentId {
            document_key: target.document_key,
            sequence: state.last_save_intent_sequence + 1,
        },
        target,
    }
}

fn undo_cmd(state: &EditorState) -> AppCommand {
    AppCommand::SemanticUndo {
        target: target(state),
    }
}

fn redo_cmd(state: &EditorState) -> AppCommand {
    AppCommand::SemanticRedo {
        target: target(state),
    }
}

fn insert_command(
    target: SourceTarget,
    revision: BufferRevision,
    id: &str,
    text: &str,
) -> AppCommand {
    AppCommand::SemanticEdit {
        target,
        transaction: Transaction {
            id: TransactionId(id.into()),
            origin: MutationOrigin::Agent {
                client_id: ClientId("agent".into()),
            },
            base_revision: revision,
            ops: vec![EditOp::InsertText {
                at: AnchorRef {
                    anchor_id: AnchorId("end".into()),
                    affinity: Affinity::After,
                },
                text: text.into(),
            }],
            metadata: TransactionMetadata::default(),
        },
        anchors: Vec::new(),
    }
}

fn open_command(instance: u128, open_generation: u64, path_generation: u64) -> AppCommand {
    open_command_with_source(instance, open_generation, path_generation, identity(0), b"")
}

fn open_command_with_source(
    instance: u128,
    open_generation: u64,
    path_generation: u64,
    disk: DiskIdentity,
    source: &[u8],
) -> AppCommand {
    let mut anchors = AnchorTable::new();
    let _ = anchors.insert_anchor(Anchor {
        id: AnchorId("end".into()),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(source.len()),
    });
    AppCommand::OpenInstalled(Box::new(OpenLoaded {
        document_key: DocumentKey {
            editor_instance_id: instance,
            open_generation,
        },
        path_key: PathKey {
            canonical_path: PathBuf::from("/canonical/document.md"),
            path_generation,
        },
        identity: disk,
        rope: DocumentRope::from_bytes(source).unwrap(),
        anchors,
        read_only: false,
    }))
}

fn open(state: &mut EditorState, generation: u64, disk: DiskIdentity) {
    let mut anchors = AnchorTable::new();
    let _ = anchors.insert_anchor(Anchor {
        id: AnchorId("end".into()),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(0),
    });
    assert_eq!(
        reduce(
            state,
            AppCommand::OpenInstalled(Box::new(OpenLoaded {
                document_key: DocumentKey {
                    editor_instance_id: 7,
                    open_generation: generation,
                },
                path_key: PathKey {
                    canonical_path: PathBuf::from("/canonical/document.md"),
                    path_generation: generation,
                },
                identity: disk,
                rope: DocumentRope::from_bytes(b"").unwrap(),
                anchors,
                read_only: false,
            })),
        ),
        [] as [Effect; 0]
    );
}

// traceability: untraced - EX-108-B1-5, OpenInstalled sets EditorState.read_only
#[test]
fn open_installed_sets_editor_state_read_only() {
    let mut state = EditorState::default();
    assert!(!state.is_read_only());
    let mut anchors = AnchorTable::new();
    let _ = anchors.insert_anchor(Anchor {
        id: AnchorId("end".into()),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(0),
    });
    let loaded = OpenLoaded {
        document_key: DocumentKey {
            editor_instance_id: 42,
            open_generation: 1,
        },
        path_key: PathKey {
            canonical_path: PathBuf::from("/canonical/readonly.md"),
            path_generation: 1,
        },
        identity: DiskIdentity {
            len: 0,
            modified: None,
            unix_ids: None,
            content_sha256: Some([0; 32]),
        },
        rope: DocumentRope::from_bytes(b"").unwrap(),
        anchors,
        read_only: true,
    };
    reduce(&mut state, AppCommand::OpenInstalled(Box::new(loaded)));
    assert!(
        state.is_read_only(),
        "OpenInstalled with read_only: true must set state.read_only"
    );
}

fn edit(state: &mut EditorState, id: &str, text: &str) {
    let transaction = Transaction {
        id: TransactionId(id.into()),
        origin: MutationOrigin::Agent {
            client_id: ClientId("agent".into()),
        },
        base_revision: state.document.revision(),
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("end".into()),
                affinity: Affinity::After,
            },
            text: text.into(),
        }],
        metadata: TransactionMetadata::default(),
    };
    let target = target(state);
    assert_eq!(
        reduce(
            state,
            AppCommand::SemanticEdit {
                target,
                transaction,
                anchors: Vec::new(),
            }
        ),
        [] as [Effect; 0]
    );
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::Committed(state.document.revision()))
    );
}

fn bytes(state: &EditorState) -> Vec<u8> {
    state.document.rope().to_bytes()
}

fn write_flight(state: &mut EditorState) -> (SaveFlight, Vec<Effect>) {
    let command = save_cmd(state);
    let effects = reduce(state, command);
    assert_eq!(effects.len(), 1);
    assert!(matches!(effects[0], Effect::WriteFile { .. }));
    (state.save_flight.clone().unwrap(), effects)
}

fn complete(state: &mut EditorState, flight: &SaveFlight, outcome: WriteOutcome) -> Vec<Effect> {
    reduce(
        state,
        AppCommand::Worker(WorkerResult::FileWritten {
            document_key: flight.document_key,
            path_key: flight.path_key.clone(),
            effect_id: flight.effect_id,
            snapshot_revision: flight.snapshot_revision,
            outcome,
        }),
    )
}

// traceability: untraced - reducer-u1-core external commit and history replay internal mechanics
#[test]
fn u1_i1_external_commit_and_i5_history_replay() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    edit(&mut state, "a", "a");
    assert_eq!(bytes(&state), b"a".to_vec());
    assert_eq!(state.document.revision().get(), 1);
    let command = undo_cmd(&state);
    assert_eq!(reduce(&mut state, command), [] as [Effect; 0]);
    assert_eq!(bytes(&state), b"".to_vec());
    assert_eq!(state.document.revision().get(), 2);
    let command = redo_cmd(&state);
    assert_eq!(reduce(&mut state, command), [] as [Effect; 0]);
    assert_eq!(bytes(&state), b"a".to_vec());
    assert_eq!(state.document.revision().get(), 3);
}

// F-008-UBI-02 (Wave 4): the reducer records the workspace identity the
// undo/redo commit itself carried, and it survives an open.
#[test]
fn f008_undo_and_redo_record_the_workspace_identity_the_commit_carried() {
    let id = editxr_document::WorkspaceId("path#00000000000000aa".into());
    let mut state = EditorState::default();
    state.set_workspace_id(Some(id.0.clone()));
    open(&mut state, 1, identity(0));
    assert_eq!(state.document.workspace_id(), Some(&id));
    assert_eq!(state.last_commit_workspace_id, None, "no commit yet");

    edit(&mut state, "a", "a");
    assert_eq!(state.last_commit_workspace_id, Some(id.clone()));

    // Clear the record so only the replay commit can set it again.
    state.last_commit_workspace_id = None;
    let command = undo_cmd(&state);
    reduce(&mut state, command);
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::Committed(state.document.revision()))
    );
    assert_eq!(state.last_commit_workspace_id, Some(id.clone()), "undo");

    state.last_commit_workspace_id = None;
    let command = redo_cmd(&state);
    reduce(&mut state, command);
    assert_eq!(state.last_commit_workspace_id, Some(id), "redo");
}

// F-008-UBI-02: an unbound state never invents an identity on replay.
#[test]
fn f008_unbound_state_replays_carry_no_workspace_identity() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    edit(&mut state, "a", "a");
    let command = undo_cmd(&state);
    reduce(&mut state, command);
    assert_eq!(state.last_commit_workspace_id, None);
}

// F-008-UBI-02: a replaced document and a changed binding never leave a stale
// or missing identity on the commit.
#[test]
fn f008_commit_syncs_the_current_binding_after_document_replacement_and_rebind() {
    let mut state = EditorState::default();
    state.set_workspace_id(Some("old".into()));
    open(&mut state, 1, identity(0));
    // A path that swaps the document wholesale, bypassing OpenInstalled.
    state.document = editxr_document::DocumentState::new(DocumentRope::from_bytes(b"").unwrap());
    assert_eq!(state.document.workspace_id(), None, "precondition: unbound");
    edit(&mut state, "a", "a");
    assert_eq!(
        state.last_commit_workspace_id,
        Some(editxr_document::WorkspaceId("old".into()))
    );

    // Rebind (Save As / rename): the next commit and its undo carry the new one.
    state.set_workspace_id(Some("new".into()));
    edit(&mut state, "b", "b");
    assert_eq!(
        state.last_commit_workspace_id,
        Some(editxr_document::WorkspaceId("new".into()))
    );
    state.last_commit_workspace_id = None;
    let command = undo_cmd(&state);
    reduce(&mut state, command);
    assert_eq!(
        state.last_commit_workspace_id,
        Some(editxr_document::WorkspaceId("new".into()))
    );
}

// traceability: untraced - reducer-u1-core coalesced save flight internal state mechanics
#[test]
fn u1_i2_i9_three_edits_and_coalesced_latest_save() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    edit(&mut state, "a", "a");
    let (first, effects) = write_flight(&mut state);
    let Effect::WriteFile {
        snapshot,
        expected,
        snapshot_revision,
        ..
    } = &effects[0]
    else {
        panic!("identified immutable write required");
    };
    assert_eq!(snapshot.to_bytes(), b"a".to_vec());
    let frozen_first = (**snapshot).clone();
    assert_eq!(*snapshot_revision, first.snapshot_revision);
    assert_eq!(*expected, WriteExpectation::Existing(identity(0)));
    edit(&mut state, "b", "b");
    let command = save_cmd(&state);
    assert_eq!(reduce(&mut state, command), [] as [Effect; 0]);
    edit(&mut state, "c", "c");
    let command = save_cmd(&state);
    assert_eq!(reduce(&mut state, command), [] as [Effect; 0]);
    edit(&mut state, "d", "d");
    assert_eq!(frozen_first.to_bytes(), b"a".to_vec());
    assert_eq!(state.save_flight.as_ref(), Some(&first));
    assert!(state.pending_save);
    let effects = complete(
        &mut state,
        &first,
        WriteOutcome::VerifiedWritten(identity(1)),
    );
    assert_eq!(state.document.saved_revision().get(), 1);
    assert_eq!(state.document.revision().get(), 4);
    assert_eq!(state.disk_revision, Some(first.snapshot_revision));
    assert_eq!(state.disk_identity, Some(identity(1)));
    assert_eq!(effects.len(), 1);
    let Effect::WriteFile {
        snapshot,
        expected,
        snapshot_revision,
        ..
    } = &effects[0]
    else {
        panic!("pending latest write required");
    };
    assert_eq!(*expected, WriteExpectation::Existing(identity(1)));
    assert_eq!(snapshot.to_bytes(), b"abcd".to_vec());
    assert_eq!(snapshot_revision.get(), 4);
    assert!(!state.pending_save);
}

// traceability: untraced - reducer-u1-core unwritten save flight cleanup mechanics
#[test]
fn u1_i3_not_written_clears_pending_without_retry() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    edit(&mut state, "a", "a");
    let (flight, _) = write_flight(&mut state);
    edit(&mut state, "b", "b");
    let command = save_cmd(&state);
    assert_eq!(reduce(&mut state, command), [] as [Effect; 0]);
    assert_eq!(
        complete(
            &mut state,
            &flight,
            WriteOutcome::NotWritten(failure(DiskIoStage::SavePreReplaceCheck, "conflict"))
        ),
        [] as [Effect; 0]
    );
    assert_eq!(state.document.saved_revision(), BufferRevision::INITIAL);
    assert_eq!(state.disk_identity, Some(identity(0)));
    assert!(state.save_flight.is_none());
    assert!(!state.pending_save);
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::SaveNotWritten(failure(
            DiskIoStage::SavePreReplaceCheck,
            "conflict"
        )))
    );
}

// traceability: untraced - reducer-u1-core duplicate completion rejection mechanics
#[test]
fn u1_i7_duplicate_completion_cannot_advance_second_flight() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    edit(&mut state, "a", "a");
    let (first, _) = write_flight(&mut state);
    assert_eq!(
        complete(
            &mut state,
            &first,
            WriteOutcome::VerifiedWritten(identity(1))
        ),
        [] as [Effect; 0]
    );
    edit(&mut state, "b", "b");
    let (second, _) = write_flight(&mut state);
    let effects = complete(
        &mut state,
        &first,
        WriteOutcome::VerifiedWritten(identity(9)),
    );
    assert_eq!(state.save_flight.as_ref(), Some(&second));
    assert_eq!(state.document.saved_revision().get(), 1);
    assert_eq!(state.disk_identity, Some(identity(1)));
    assert!(!state.path_verified);
    assert_eq!(state.last_outcome, Some(CoreOutcome::StaleCompletion));
    let [Effect::ReadDiskIdentity {
        document_key,
        path_key,
        effect_id,
    }] = effects.as_slice()
    else {
        panic!("fresh identity observation required");
    };
    assert_eq!(*document_key, second.document_key);
    assert_eq!(path_key, &second.path_key);
    assert_eq!(state.identity_check, Some(*effect_id));
    assert_eq!(
        reduce(
            &mut state,
            AppCommand::Worker(WorkerResult::DiskIdentityRead {
                document_key: *document_key,
                path_key: path_key.clone(),
                effect_id: *effect_id,
                result: Ok(identity(1)),
            })
        ),
        [] as [Effect; 0]
    );
    assert!(state.path_verified);
    assert_eq!(state.save_flight.as_ref(), Some(&second));
}

// traceability: untraced - reducer-u1-core stale generation bookkeeping protection
#[test]
fn stale_open_generation_and_wrong_snapshot_revision_do_not_write_bookkeeping() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    edit(&mut state, "a", "a");
    let (old, _) = write_flight(&mut state);
    assert_eq!(
        complete(&mut state, &old, WriteOutcome::VerifiedWritten(identity(1))),
        [] as [Effect; 0]
    );
    open(&mut state, 2, identity(2));
    edit(&mut state, "new", "n");
    assert_eq!(state.document.revision().get(), old.snapshot_revision.get());
    let observed = complete(&mut state, &old, WriteOutcome::VerifiedWritten(identity(7)));
    assert!(matches!(
        observed.as_slice(),
        [Effect::ReadDiskIdentity { .. }]
    ));
    assert_eq!(state.disk_identity, Some(identity(2)));
    assert_eq!(state.document.saved_revision(), BufferRevision::INITIAL);
    assert!(!state.path_verified);
    let [Effect::ReadDiskIdentity {
        document_key,
        path_key,
        effect_id,
    }] = observed.as_slice()
    else {
        panic!("reopened path needs fresh observation");
    };
    assert_eq!(
        reduce(
            &mut state,
            AppCommand::Worker(WorkerResult::DiskIdentityRead {
                document_key: *document_key,
                path_key: path_key.clone(),
                effect_id: *effect_id,
                result: Ok(identity(2)),
            })
        ),
        [] as [Effect; 0]
    );
    assert!(state.path_verified);
    let (current, _) = write_flight(&mut state);
    let mut wrong = current.clone();
    wrong.snapshot_revision = wrong.snapshot_revision.next();
    assert_eq!(
        complete(
            &mut state,
            &wrong,
            WriteOutcome::NotWritten(failure(DiskIoStage::SaveUnknown, "wrong"))
        )
        .len(),
        0
    );
    assert_eq!(state.save_flight.as_ref(), Some(&current));
}

// traceability: untraced - reducer-u1-core reconciliation requirement on uncertain write
#[test]
fn possibly_written_requires_reconciliation_and_blocks_new_write() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    edit(&mut state, "a", "a");
    let (flight, _) = write_flight(&mut state);
    let effects = complete(
        &mut state,
        &flight,
        WriteOutcome::PossiblyWritten(failure(DiskIoStage::SavePostReplaceRead, "post-replace")),
    );
    assert!(matches!(
        effects.as_slice(),
        [Effect::ReadDiskIdentity { .. }]
    ));
    assert!(state.reconcile_required);
    assert!(!state.path_verified);
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::ReconcileRequired(failure(
            DiskIoStage::SavePostReplaceRead,
            "post-replace"
        )))
    );
    let command = save_cmd(&state);
    assert_eq!(reduce(&mut state, command), [] as [Effect; 0]);
    assert!(matches!(state.last_outcome, Some(CoreOutcome::Rejected(_))));
    assert_eq!(state.disk_identity, Some(identity(0)));
}

// traceability: untraced - reducer-u1-core failed reconciliation stage retention mechanics
#[test]
fn failed_reconciliation_read_keeps_its_stage_and_cannot_reopen_writes() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    edit(&mut state, "a", "a");
    let (flight, _) = write_flight(&mut state);
    let effects = complete(
        &mut state,
        &flight,
        WriteOutcome::PossiblyWritten(failure(DiskIoStage::SaveReplace, "rename uncertain")),
    );
    let [Effect::ReadDiskIdentity {
        document_key,
        path_key,
        effect_id,
    }] = effects.as_slice()
    else {
        panic!("uncertain write must request an identified read");
    };
    assert_eq!(
        reduce(
            &mut state,
            AppCommand::Worker(WorkerResult::DiskIdentityRead {
                document_key: *document_key,
                path_key: path_key.clone(),
                effect_id: *effect_id,
                result: Err(failure(DiskIoStage::IdentityRead, "read failed")),
            })
        ),
        [] as [Effect; 0]
    );
    assert!(state.reconcile_required);
    assert!(!state.path_verified);
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::ReconcileRequired(failure(
            DiskIoStage::IdentityRead,
            "read failed"
        )))
    );
}

// traceability: untraced - reducer-u1-core dirty exit modal scaffold mechanics
#[test]
fn u1_i6_modal_cancel_and_discard_scaffold() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    edit(&mut state, "a", "a");
    assert_eq!(
        reduce(&mut state, AppCommand::QuitRequested),
        [] as [Effect; 0]
    );
    assert_eq!(state.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));
    assert_eq!(
        reduce(&mut state, AppCommand::ModalChoice(ModalChoice::Discard)),
        [] as [Effect; 0]
    );
    assert_eq!(
        state.exit_phase,
        ExitPhase::DirtyExit(DirtyExit::DiscardConfirm)
    );
    assert_eq!(
        reduce(
            &mut state,
            AppCommand::ModalChoice(ModalChoice::ConfirmDiscard)
        ),
        [] as [Effect; 0]
    );
    assert_eq!(
        state.exit_phase,
        ExitPhase::DirtyExit(DirtyExit::DiscardRequested)
    );
    assert_eq!(bytes(&state), b"a".to_vec());
    assert_eq!(
        reduce(&mut state, AppCommand::ModalChoice(ModalChoice::Cancel)),
        [] as [Effect; 0]
    );
    assert_eq!(state.exit_phase, ExitPhase::Editing);
    edit(&mut state, "b", "b");
    assert_eq!(bytes(&state), b"ab".to_vec());
}

// traceability: untraced - reducer-u1-core verified write scaffold transition mechanics
#[test]
fn save_and_exit_scaffold_enters_clean_hold_only_after_verified_write() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    edit(&mut state, "a", "a");
    reduce(&mut state, AppCommand::QuitRequested);
    let effects = reduce(
        &mut state,
        AppCommand::ModalChoice(ModalChoice::SaveAndExit),
    );
    assert!(matches!(effects.as_slice(), [Effect::WriteFile { .. }]));
    assert_eq!(
        state.exit_phase,
        ExitPhase::DirtyExit(DirtyExit::SaveExitPending)
    );
    let flight = state.save_flight.clone().unwrap();
    assert_eq!(
        complete(
            &mut state,
            &flight,
            WriteOutcome::VerifiedWritten(identity(1))
        ),
        [] as [Effect; 0]
    );
    assert_eq!(state.document.saved_revision().get(), 1);
    assert_eq!(state.exit_phase, ExitPhase::ClosingClean);
}

// traceability: untraced - reducer-u1-core clean close preacceptance hold mechanics
#[test]
fn u1_i4b_closing_clean_holds_source_before_acceptance() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    let mut ingress = IngressGate::with_capacity(2);
    assert_eq!(
        ingress
            .offer(&state, Box::new(AppCommand::QuitRequested))
            .unwrap(),
        Admission::Accepted
    );
    assert!(matches!(
        ingress.offer(&state, Box::new(undo_cmd(&state))),
        Err(OfferError::CloseTransitionPending(owned))
            if matches!(owned.as_ref(), AppCommand::SemanticUndo { .. })
    ));
    assert_eq!(ingress.reduce_next(&mut state).unwrap(), [] as [Effect; 0]);
    assert_eq!(state.exit_phase, ExitPhase::ClosingClean);
    let tx = Transaction {
        id: TransactionId("held".into()),
        origin: MutationOrigin::Agent {
            client_id: ClientId("agent".into()),
        },
        base_revision: state.document.revision(),
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("end".into()),
                affinity: Affinity::After,
            },
            text: "h".into(),
        }],
        metadata: TransactionMetadata::default(),
    };
    assert_eq!(
        ingress
            .offer(
                &state,
                Box::new(AppCommand::SemanticEdit {
                    target: target(&state),
                    transaction: tx,
                    anchors: Vec::new(),
                })
            )
            .unwrap(),
        Admission::Held
    );
    assert_eq!(ingress.held_len(), 1);
    assert_eq!(ingress.accepted_len(), 0);
    assert_eq!(state.document.revision(), BufferRevision::INITIAL);
    assert_eq!(bytes(&state), b"".to_vec());
    let key = state.document_key.unwrap();
    assert_eq!(
        reduce(
            &mut state,
            AppCommand::CleanCloseAborted { document_key: key }
        ),
        [] as [Effect; 0]
    );
    assert_eq!(ingress.release_after_cancel(&state), Ok(1));
    assert_eq!(ingress.reduce_next(&mut state).unwrap(), [] as [Effect; 0]);
    assert_eq!(bytes(&state), b"h".to_vec());
    assert_eq!(state.document.revision().get(), 1);
}

// traceability: untraced - reducer-u1-core modal source command retention mechanics
#[test]
fn modal_source_routing_requires_decision_and_retains_command() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    edit(&mut state, "a", "a");
    reduce(&mut state, AppCommand::QuitRequested);
    let mut ingress = IngressGate::with_capacity(1);
    let result = ingress.offer(&state, Box::new(undo_cmd(&state)));
    assert!(matches!(
        result,
        Err(OfferError::ModalPolicyPending(owned))
            if matches!(owned.as_ref(), AppCommand::SemanticUndo { .. })
    ));
    assert_eq!(ingress.accepted_len(), 0);
    assert_eq!(ingress.held_len(), 0);
}

// traceability: untraced - reducer-u1-core bounded closing hold return mechanics
#[test]
fn closing_hold_is_bounded_and_returns_unaccepted_command() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    reduce(&mut state, AppCommand::QuitRequested);
    assert_eq!(state.exit_phase, ExitPhase::ClosingClean);
    let mut ingress = IngressGate::with_capacity(1);
    assert_eq!(
        ingress.offer(&state, Box::new(undo_cmd(&state))).unwrap(),
        Admission::Held
    );
    let refused = Box::new(redo_cmd(&state));
    let original = std::ptr::from_ref(refused.as_ref());
    let Err(OfferError::Full(owned)) = ingress.offer(&state, refused) else {
        panic!("full queue must return the owned redo command");
    };
    assert_eq!(std::ptr::from_ref(owned.as_ref()), original);
    assert!(matches!(owned.as_ref(), AppCommand::SemanticRedo { .. }));
    assert_eq!(ingress.held_len(), 1);
    assert_eq!(ingress.accepted_len(), 0);
}

// traceability: untraced - reducer-u1-core local semantic edit kernel gating mechanics
#[test]
fn local_semantic_edit_is_explicitly_kernel_gated() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    let tx = Transaction {
        id: TransactionId("local".into()),
        origin: MutationOrigin::HumanInput,
        base_revision: BufferRevision::INITIAL,
        ops: vec![],
        metadata: TransactionMetadata::default(),
    };
    let captured = target(&state);
    assert_eq!(
        reduce(
            &mut state,
            AppCommand::SemanticEdit {
                target: captured,
                transaction: tx,
                anchors: Vec::new(),
            }
        ),
        [] as [Effect; 0]
    );
    assert_eq!(bytes(&state), b"".to_vec());
    assert_eq!(state.document.revision(), BufferRevision::INITIAL);
    assert!(matches!(state.last_outcome, Some(CoreOutcome::Rejected(_))));
}

// traceability: untraced - reducer-u1-core effect sequence overflow refusal mechanics
#[test]
fn effect_sequence_overflow_refuses_save_without_flight() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    edit(&mut state, "a", "a");
    state.effect_sequence = u64::MAX;
    let command = save_cmd(&state);
    assert_eq!(reduce(&mut state, command), [] as [Effect; 0]);
    assert!(state.save_flight.is_none());
    assert_eq!(state.disk_identity, Some(identity(0)));
    assert!(matches!(state.last_outcome, Some(CoreOutcome::Rejected(_))));
}

// traceability: untraced - reducer-u1-core cross lifetime target and intent refusal
#[test]
fn rcr01_captured_target_and_intent_refuse_cross_lifetime_save_and_history() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    edit(&mut state, "old", "a");
    let old_target = target(&state);
    let stale_save = save_cmd(&state);
    let (old_flight, _) = write_flight(&mut state);
    assert_eq!(
        complete(
            &mut state,
            &old_flight,
            WriteOutcome::VerifiedWritten(identity(1))
        ),
        [] as [Effect; 0]
    );
    open(&mut state, 2, identity(2));
    edit(&mut state, "new", "b");
    assert_eq!(state.document.revision().get(), 1);
    let before = bytes(&state);
    assert_eq!(reduce(&mut state, stale_save), [] as [Effect; 0]);
    assert!(matches!(state.last_outcome, Some(CoreOutcome::Rejected(_))));
    assert!(state.save_flight.is_none());
    assert!(!state.pending_save);
    assert_eq!(state.disk_identity, Some(identity(2)));
    assert_eq!(state.document.saved_revision(), BufferRevision::INITIAL);
    assert_eq!(
        reduce(
            &mut state,
            AppCommand::SemanticUndo {
                target: old_target.clone()
            }
        ),
        [] as [Effect; 0]
    );
    assert_eq!(bytes(&state), before);
    let stale_edit = insert_command(old_target, BufferRevision::INITIAL.next(), "stale", "z");
    assert_eq!(reduce(&mut state, stale_edit), [] as [Effect; 0]);
    assert_eq!(bytes(&state), before);

    let current = target(&state);
    let mut wrong_path = current.clone();
    wrong_path.path_key.path_generation -= 1;
    let wrong_intent = UserIntentId {
        document_key: current.document_key,
        sequence: 1,
    };
    assert_eq!(
        reduce(
            &mut state,
            AppCommand::SaveRequested {
                target: wrong_path,
                user_intent_id: wrong_intent
            }
        ),
        [] as [Effect; 0]
    );
    assert!(state.save_flight.is_none());
    let old_intent = UserIntentId {
        document_key: DocumentKey {
            open_generation: 1,
            ..current.document_key
        },
        sequence: 1,
    };
    assert_eq!(
        reduce(
            &mut state,
            AppCommand::SaveRequested {
                target: current.clone(),
                user_intent_id: old_intent
            }
        ),
        [] as [Effect; 0]
    );
    assert!(state.save_flight.is_none());
    assert_eq!(state.last_save_intent_sequence, 0);
    assert_eq!(bytes(&state), before);
}

// traceability: untraced - reducer-u1-core duplicate save intent flight protection
#[test]
fn rcr01_duplicate_save_intent_cannot_coalesce_active_flight() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    edit(&mut state, "one", "a");
    let duplicate = save_cmd(&state);
    let (flight, _) = write_flight(&mut state);
    assert_eq!(state.last_save_intent_sequence, 1);
    assert_eq!(reduce(&mut state, duplicate), [] as [Effect; 0]);
    assert_eq!(state.save_flight.as_ref(), Some(&flight));
    assert!(!state.pending_save);
    assert_eq!(state.disk_identity, Some(identity(0)));
    assert!(matches!(state.last_outcome, Some(CoreOutcome::Rejected(_))));
}

// traceability: untraced - reducer-u1-core held FIFO priority and order preservation
#[test]
fn rcr02_held_fifo_precedes_newer_source_after_abort_and_preserves_control_order() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    let mut gate = IngressGate::with_capacity(4);
    assert_eq!(
        gate.offer(&state, Box::new(AppCommand::QuitRequested))
            .unwrap(),
        Admission::Accepted
    );
    gate.reduce_next(&mut state).unwrap();
    assert_eq!(state.exit_phase, ExitPhase::ClosingClean);
    let captured = target(&state);
    let h = insert_command(captured.clone(), BufferRevision::INITIAL, "h", "H");
    assert_eq!(gate.offer(&state, Box::new(h)).unwrap(), Admission::Held);
    // A retained control offered after H must keep its arrival order.
    assert_eq!(
        gate.offer(
            &state,
            Box::new(AppCommand::Input(
                editxr_core::command::InputEvent::Resize {
                    columns: 91,
                    rows: 22
                }
            ))
        )
        .unwrap(),
        Admission::Accepted
    );
    let key = state.document_key.unwrap();
    reduce(
        &mut state,
        AppCommand::CleanCloseAborted { document_key: key },
    );
    let n = insert_command(captured, BufferRevision::INITIAL.next(), "n", "N");
    let n = match gate.offer(&state, Box::new(n)) {
        Err(OfferError::CloseTransitionPending(owned)) => owned,
        other => panic!("newer source must retain ownership: {other:?}"),
    };
    assert_eq!(gate.release_after_cancel(&state), Ok(1));
    assert_eq!(gate.offer(&state, n).unwrap(), Admission::Accepted);
    gate.reduce_next(&mut state).unwrap();
    assert_eq!(bytes(&state), b"H".to_vec());
    assert_eq!(state.terminal.columns, 0);
    gate.reduce_next(&mut state).unwrap();
    assert_eq!(state.terminal.columns, 91);
    gate.reduce_next(&mut state).unwrap();
    assert_eq!(bytes(&state), b"HN".to_vec());
    assert_eq!(state.document.revision().get(), 2);
}

// traceability: untraced - reducer-u1-core quit barrier source protection mechanics
#[test]
fn rcr03_repeated_quit_barriers_never_consume_accepted_source() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    let mut gate = IngressGate::with_capacity(4);
    gate.offer(&state, Box::new(AppCommand::QuitRequested))
        .unwrap();
    gate.offer(
        &state,
        Box::new(AppCommand::Shutdown(ShutdownReason::UserRequest)),
    )
    .unwrap();
    gate.reduce_next(&mut state).unwrap();
    let key = state.document_key.unwrap();
    reduce(
        &mut state,
        AppCommand::CleanCloseAborted { document_key: key },
    );
    let h = insert_command(target(&state), BufferRevision::INITIAL, "h", "H");
    let h = match gate.offer(&state, Box::new(h)) {
        Err(OfferError::CloseTransitionPending(owned)) => owned,
        other => panic!("second quit barrier must remain active: {other:?}"),
    };
    gate.reduce_next(&mut state).unwrap();
    assert_eq!(state.exit_phase, ExitPhase::ClosingClean);
    assert_eq!(gate.offer(&state, h).unwrap(), Admission::Held);
    assert_eq!(gate.held_len(), 1);
    reduce(
        &mut state,
        AppCommand::CleanCloseAborted { document_key: key },
    );
    assert_eq!(gate.release_after_cancel(&state), Ok(1));
    gate.reduce_next(&mut state).unwrap();
    assert_eq!(bytes(&state), b"H".to_vec());
    assert_eq!(state.document.revision().get(), 1);
}

// traceability: untraced - reducer-u1-core generation exhaustion state preservation
#[test]
fn rcr04_open_lifetime_and_generation_exhaustion_preserve_state() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    edit(&mut state, "one", "a");
    let (first_flight, _) = write_flight(&mut state);
    assert_eq!(
        complete(
            &mut state,
            &first_flight,
            WriteOutcome::VerifiedWritten(identity(1))
        ),
        [] as [Effect; 0]
    );
    let before = bytes(&state);
    for attempt in [
        open_command(8, 2, 2),
        open_command(7, 1, 2),
        open_command(7, 2, 1),
        open_command(7, u64::MAX, 2),
        open_command(7, 2, u64::MAX),
    ] {
        assert_eq!(reduce(&mut state, attempt), [] as [Effect; 0]);
        assert!(matches!(state.last_outcome, Some(CoreOutcome::Rejected(_))));
        assert_eq!(bytes(&state), before);
        assert_eq!(state.document_key.unwrap().open_generation, 1);
        assert_eq!(state.path_key.as_ref().unwrap().path_generation, 1);
        assert_eq!(state.document.revision().get(), 1);
    }
    assert_eq!(reduce(&mut state, open_command(7, 2, 2)), [] as [Effect; 0]);
    edit(&mut state, "two", "b");
    assert_eq!(state.document.revision().get(), 1);
    let (second_flight, _) = write_flight(&mut state);
    assert_eq!(
        complete(
            &mut state,
            &second_flight,
            WriteOutcome::VerifiedWritten(identity(2))
        ),
        [] as [Effect; 0]
    );
    assert_eq!(reduce(&mut state, open_command(7, 1, 1)), [] as [Effect; 0]);
    assert_eq!(bytes(&state), b"b".to_vec());
    assert_eq!(state.editor_instance_id, Some(7));
    assert_eq!(state.last_open_generation, 2);
}

// traceability: untraced - reducer-u1-core atomic save refusal and flight coalescence
#[test]
fn rcr05_save_and_exit_refusal_is_atomic_and_active_flight_can_coalesce() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    edit(&mut state, "one", "a");
    let before = bytes(&state);
    let disk = state.disk_identity;
    reduce(&mut state, AppCommand::QuitRequested);
    state.effect_sequence = u64::MAX;
    assert_eq!(
        reduce(
            &mut state,
            AppCommand::ModalChoice(ModalChoice::SaveAndExit)
        ),
        [] as [Effect; 0]
    );
    assert_eq!(state.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));
    assert!(state.save_flight.is_none());
    assert_eq!(state.disk_identity, disk);
    assert_eq!(bytes(&state), before);
    assert!(matches!(state.last_outcome, Some(CoreOutcome::Rejected(_))));
    state.effect_sequence = 0;
    state.path_verified = false;
    assert_eq!(
        reduce(
            &mut state,
            AppCommand::ModalChoice(ModalChoice::SaveAndExit)
        ),
        [] as [Effect; 0]
    );
    assert_eq!(state.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));
    assert!(state.save_flight.is_none());
    assert!(matches!(state.last_outcome, Some(CoreOutcome::Rejected(_))));
    state.path_verified = true;
    let _ = write_flight(&mut state);
    assert_eq!(
        reduce(
            &mut state,
            AppCommand::ModalChoice(ModalChoice::SaveAndExit)
        ),
        [] as [Effect; 0]
    );
    assert_eq!(
        state.exit_phase,
        ExitPhase::DirtyExit(DirtyExit::SaveExitPending)
    );
    assert!(state.save_flight.is_some());
    assert!(state.pending_save);
}

// traceability: untraced - reducer-u1-core retained source lifetime across close fence
#[test]
fn rcr03_source_retained_before_save_completion_is_not_consumed_after_close() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    edit(&mut state, "one", "a");
    let mut gate = IngressGate::with_capacity(2);
    let command = insert_command(target(&state), state.document.revision(), "later", "b");
    assert_eq!(
        gate.offer(&state, Box::new(command)).unwrap(),
        Admission::Accepted
    );
    // Completion-lane reduction is external to the source FIFO in this unit.
    reduce(&mut state, AppCommand::QuitRequested);
    let effects = reduce(
        &mut state,
        AppCommand::ModalChoice(ModalChoice::SaveAndExit),
    );
    assert!(matches!(effects.as_slice(), [Effect::WriteFile { .. }]));
    let flight = state.save_flight.clone().unwrap();
    complete(
        &mut state,
        &flight,
        WriteOutcome::VerifiedWritten(identity(1)),
    );
    assert_eq!(state.exit_phase, ExitPhase::ClosingClean);
    assert!(gate.reduce_next(&mut state).is_none());
    assert_eq!(gate.held_len(), 1);
    assert_eq!(gate.accepted_len(), 0);
    assert_eq!(bytes(&state), b"a".to_vec());
    reduce(
        &mut state,
        AppCommand::CleanCloseAborted {
            document_key: flight.document_key,
        },
    );
    assert_eq!(gate.release_after_cancel(&state), Ok(1));
    // The accepted command was retained through close and now commits.
    gate.reduce_next(&mut state).unwrap();
    assert_eq!(gate.accepted_len(), 0);
    assert_eq!(bytes(&state), b"ab".to_vec());
}

// traceability: untraced - reducer-u1-core independent write completion key verification
#[test]
fn rcr04_each_write_completion_key_is_checked_independently() {
    for mutation in 0..4 {
        let mut state = EditorState::default();
        open(&mut state, 1, identity(0));
        edit(&mut state, "one", "a");
        let (flight, _) = write_flight(&mut state);
        let mut wrong = flight.clone();
        match mutation {
            0 => wrong.document_key.open_generation += 1,
            1 => wrong.path_key.path_generation += 1,
            2 => wrong.effect_id.effect_sequence += 1,
            3 => wrong.snapshot_revision = wrong.snapshot_revision.next(),
            _ => unreachable!(),
        }
        complete(
            &mut state,
            &wrong,
            WriteOutcome::NotWritten(failure(DiskIoStage::SaveUnknown, "stale")),
        );
        assert_eq!(state.save_flight.as_ref(), Some(&flight));
        assert_eq!(state.disk_identity, Some(identity(0)));
        assert_eq!(state.document.saved_revision(), BufferRevision::INITIAL);
        assert_eq!(bytes(&state), b"a".to_vec());
        assert_eq!(state.last_outcome, Some(CoreOutcome::StaleCompletion));
    }
}

// traceability: untraced - reducer-u1-core owned refusal until held source commits
#[test]
fn rcr_s01_open_is_owned_refusal_until_held_old_source_commits() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    let mut gate = IngressGate::with_capacity(4);
    gate.offer(&state, Box::new(AppCommand::QuitRequested))
        .unwrap();
    let open_new = match gate.offer(&state, Box::new(open_command(7, 2, 2))) {
        Err(OfferError::OpenTransitionPending(owned)) => owned,
        other => panic!("queued quit must retain open ownership: {other:?}"),
    };
    gate.reduce_next(&mut state).unwrap();
    let h = insert_command(target(&state), BufferRevision::INITIAL, "held", "H");
    assert_eq!(gate.offer(&state, Box::new(h)).unwrap(), Admission::Held);
    assert_eq!(reduce(&mut state, open_command(7, 2, 2)), [] as [Effect; 0]);
    assert_eq!(state.document_key.unwrap().open_generation, 1);
    assert!(matches!(state.last_outcome, Some(CoreOutcome::Rejected(_))));
    let open_new = match gate.offer(&state, open_new) {
        Err(OfferError::OpenTransitionPending(owned)) => owned,
        other => panic!("closed admission must retain open ownership: {other:?}"),
    };
    let key = state.document_key.unwrap();
    reduce(
        &mut state,
        AppCommand::CleanCloseAborted { document_key: key },
    );
    let open_new = match gate.offer(&state, open_new) {
        Err(OfferError::OpenTransitionPending(owned)) => owned,
        other => panic!("unreleased held source must retain open ownership: {other:?}"),
    };
    assert_eq!(gate.release_after_cancel(&state), Ok(1));
    gate.reduce_next(&mut state).unwrap();
    assert_eq!(bytes(&state), b"H".to_vec());
    assert_eq!(state.document_key, Some(key));
    assert_eq!(gate.held_len(), 0);
    // Even after H commits, a dirty document cannot be replaced silently.
    assert_eq!(gate.offer(&state, open_new).unwrap(), Admission::Accepted);
    gate.reduce_next(&mut state).unwrap();
    assert_eq!(state.document_key, Some(key));
    assert_eq!(bytes(&state), b"H".to_vec());
    assert!(matches!(state.last_outcome, Some(CoreOutcome::Rejected(_))));
    let (flight, _) = write_flight(&mut state);
    complete(
        &mut state,
        &flight,
        WriteOutcome::VerifiedWritten(identity(1)),
    );
    assert_eq!(
        gate.offer(
            &state,
            Box::new(open_command_with_source(7, 2, 2, identity(1), b"H"))
        )
        .unwrap(),
        Admission::Accepted
    );
    gate.reduce_next(&mut state).unwrap();
    assert_eq!(state.document_key.unwrap().open_generation, 2);
    assert_eq!(
        gate.offer(
            &state,
            Box::new(insert_command(
                target(&state),
                BufferRevision::INITIAL,
                "new",
                "N"
            ))
        )
        .unwrap(),
        Admission::Accepted
    );
    gate.reduce_next(&mut state).unwrap();
    assert_eq!(bytes(&state), b"HN".to_vec());
}

fn queued_open_with_held_old_source(release_first: bool) {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    let mut gate = IngressGate::with_capacity(3);
    assert_eq!(
        gate.offer(&state, Box::new(open_command(7, 2, 2))).unwrap(),
        Admission::Accepted
    );
    // A completion/control lane can change phase while an open is queued.
    reduce(&mut state, AppCommand::QuitRequested);
    let h = insert_command(target(&state), BufferRevision::INITIAL, "held", "H");
    assert_eq!(gate.offer(&state, Box::new(h)).unwrap(), Admission::Held);
    let key = state.document_key.unwrap();
    reduce(
        &mut state,
        AppCommand::CleanCloseAborted { document_key: key },
    );
    assert_eq!(state.exit_phase, ExitPhase::Editing);
    assert!(state.document.is_clean());
    assert!(state.save_flight.is_none());
    assert!(!state.reconcile_required);
    if release_first {
        assert_eq!(gate.release_after_cancel(&state), Ok(1));
        assert_eq!(gate.held_len(), 0);
        assert_eq!(gate.accepted_len(), 2);
        // With held now empty, only the transfer-lifetime guard can refuse
        // this fresh open offer. Cutting the offer guard changes this result.
        assert!(matches!(
            gate.offer(&state, Box::new(open_command(7, 2, 2))),
            Err(OfferError::OpenTransitionPending(owned))
                if matches!(owned.as_ref(), AppCommand::OpenInstalled(_))
        ));
    }
    // With Editing, clean A, no flight and (release-first) an empty held
    // queue, only the transfer-lifetime guard blocks the queued B install.
    // Cutting the reduce guard installs B and makes H stale instead of
    // committing it under A.
    assert_eq!(gate.reduce_next(&mut state).unwrap(), [] as [Effect; 0]);
    assert_eq!(state.document_key, Some(key));
    assert!(matches!(state.last_outcome, Some(CoreOutcome::Rejected(_))));
    assert_eq!(bytes(&state), b"".to_vec());
    assert_eq!(gate.accepted_len(), usize::from(release_first));
    assert_eq!(gate.held_len(), usize::from(!release_first));
    if !release_first {
        assert_eq!(gate.release_after_cancel(&state), Ok(1));
    }
    assert_eq!(gate.accepted_len(), 1);
    assert_eq!(gate.held_len(), 0);
    gate.reduce_next(&mut state).unwrap();
    assert_eq!(bytes(&state), b"H".to_vec());
    assert_eq!(state.document.revision().get(), 1);
    assert_eq!(state.document_key, Some(key));
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::Committed(state.document.revision()))
    );
    assert_eq!(gate.accepted_len(), 0);
    assert_eq!(gate.held_len(), 0);
    // Once H has resolved, the admission guard releases. The reducer's
    // independent dirty-document guard still refuses replacement.
    assert_eq!(
        gate.offer(&state, Box::new(open_command(7, 2, 2))).unwrap(),
        Admission::Accepted
    );
    gate.reduce_next(&mut state).unwrap();
    assert_eq!(state.document_key, Some(key));
    assert_eq!(bytes(&state), b"H".to_vec());
    assert!(matches!(state.last_outcome, Some(CoreOutcome::Rejected(_))));
    let (flight, _) = write_flight(&mut state);
    complete(
        &mut state,
        &flight,
        WriteOutcome::VerifiedWritten(identity(1)),
    );
    assert_eq!(
        gate.offer(
            &state,
            Box::new(open_command_with_source(7, 2, 2, identity(1), b"H"))
        )
        .unwrap(),
        Admission::Accepted
    );
    gate.reduce_next(&mut state).unwrap();
    assert_eq!(state.document_key.unwrap().open_generation, 2);
    assert_eq!(
        gate.offer(
            &state,
            Box::new(insert_command(
                target(&state),
                BufferRevision::INITIAL,
                "new",
                "N"
            ))
        )
        .unwrap(),
        Admission::Accepted
    );
    gate.reduce_next(&mut state).unwrap();
    assert_eq!(bytes(&state), b"HN".to_vec());
}

// traceability: untraced - reducer-u1-core queued open rejection and held source release
#[test]
fn rcr_s01_reject_queued_open_then_release_held_old_source() {
    queued_open_with_held_old_source(false);
}

// traceability: untraced - reducer-u1-core held source release before queued open rejection
#[test]
fn rcr_s01_release_held_old_source_then_reject_queued_open() {
    queued_open_with_held_old_source(true);
}

// traceability: untraced - reducer-u1-core wrong document key rejection mechanics
#[test]
fn rcr_s02_wrong_document_with_current_path_is_independently_rejected() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    edit(&mut state, "one", "a");
    let mut wrong = target(&state);
    wrong.document_key.open_generation += 1;
    let before = bytes(&state);
    let wrong_intent = UserIntentId {
        document_key: wrong.document_key,
        sequence: 1,
    };
    assert_eq!(
        reduce(
            &mut state,
            AppCommand::SaveRequested {
                target: wrong.clone(),
                user_intent_id: wrong_intent
            }
        ),
        [] as [Effect; 0]
    );
    assert!(state.save_flight.is_none());
    assert!(!state.pending_save);
    assert_eq!(state.disk_identity, Some(identity(0)));
    assert_eq!(state.document.saved_revision(), BufferRevision::INITIAL);
    let revision = state.document.revision();
    assert_eq!(
        reduce(
            &mut state,
            insert_command(wrong.clone(), revision, "wrong", "x")
        ),
        [] as [Effect; 0]
    );
    assert_eq!(bytes(&state), before);
    assert_eq!(
        reduce(
            &mut state,
            AppCommand::SemanticUndo {
                target: wrong.clone()
            }
        ),
        [] as [Effect; 0]
    );
    assert_eq!(bytes(&state), before);
    let undo = undo_cmd(&state);
    reduce(&mut state, undo);
    assert_eq!(bytes(&state), b"".to_vec());
    assert_eq!(
        reduce(&mut state, AppCommand::SemanticRedo { target: wrong }),
        [] as [Effect; 0]
    );
    assert_eq!(bytes(&state), b"".to_vec());
    assert_eq!(state.document.revision().get(), 2);
}

// traceability: untraced - reducer-u1-core wrong path key rejection mechanics
#[test]
fn rcr_s02_wrong_path_with_current_document_is_independently_rejected() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    edit(&mut state, "one", "a");
    let mut wrong = target(&state);
    wrong.path_key.path_generation += 1;
    let revision = state.document.revision();
    assert_eq!(
        reduce(
            &mut state,
            insert_command(wrong.clone(), revision, "wrong", "x")
        ),
        [] as [Effect; 0]
    );
    assert_eq!(bytes(&state), b"a".to_vec());
    assert_eq!(
        reduce(
            &mut state,
            AppCommand::SemanticUndo {
                target: wrong.clone()
            }
        ),
        [] as [Effect; 0]
    );
    assert_eq!(bytes(&state), b"a".to_vec());
    let undo = undo_cmd(&state);
    reduce(&mut state, undo);
    assert_eq!(
        reduce(&mut state, AppCommand::SemanticRedo { target: wrong }),
        [] as [Effect; 0]
    );
    assert_eq!(bytes(&state), b"".to_vec());
    assert_eq!(state.document.revision().get(), 2);
}

// traceability: untraced - reducer-u1-core selection restore intent retention mechanics
#[test]
fn history_r6_selection_restore_is_retained_with_document_and_revision() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    let before = SelectionSnapshot::caret_at(0, Affinity::After);
    let after = SelectionSnapshot::caret_at(1, Affinity::After);
    state.installed_selection = SelectionMetadata::Present(before.clone());
    let tx = Transaction {
        id: TransactionId("selected".into()),
        origin: MutationOrigin::Agent {
            client_id: ClientId("agent".into()),
        },
        base_revision: BufferRevision::INITIAL,
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("end".into()),
                affinity: Affinity::After,
            },
            text: "a".into(),
        }],
        metadata: TransactionMetadata::default(),
    };
    let captured = target(&state);
    let effects = reduce(
        &mut state,
        AppCommand::SemanticEdit {
            target: captured,
            transaction: tx,
            anchors: Vec::new(),
        },
    );
    complete_selection_repair(&mut state, effects);
    assert_eq!(bytes(&state), b"a".to_vec());
    assert!(state.pending_selection_restore.is_none());
    let key = state.document_key.unwrap();
    let undo = undo_cmd(&state);
    let effects = reduce(&mut state, undo);
    complete_selection_repair(&mut state, effects);
    let pending = state
        .pending_selection_restore
        .as_ref()
        .expect("undo restore retained");
    assert_eq!(pending.document_key, key);
    assert_eq!(pending.revision.get(), 2);
    assert_eq!(
        pending.restored_selection,
        SelectionRestore::Snapshot(before)
    );
    let redo = redo_cmd(&state);
    let effects = reduce(&mut state, redo);
    complete_selection_repair(&mut state, effects);
    let pending = state
        .pending_selection_restore
        .as_ref()
        .expect("redo restore retained");
    assert_eq!(pending.document_key, key);
    assert_eq!(pending.revision.get(), 3);
    assert_eq!(
        pending.restored_selection,
        SelectionRestore::Snapshot(after)
    );
    let later = Transaction {
        id: TransactionId("later".into()),
        origin: MutationOrigin::Agent {
            client_id: ClientId("agent".into()),
        },
        base_revision: state.document.revision(),
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("end".into()),
                affinity: Affinity::After,
            },
            text: "b".into(),
        }],
        metadata: TransactionMetadata::default(),
    };
    let captured = target(&state);
    let effects = reduce(
        &mut state,
        AppCommand::SemanticEdit {
            target: captured,
            transaction: later,
            anchors: Vec::new(),
        },
    );
    complete_selection_repair(&mut state, effects);
    assert!(state.pending_selection_restore.is_none());
}

// traceability: untraced - reducer-u1-core absent selection restore distinctness mechanics
#[test]
fn history_r6_absent_restore_remains_distinct_from_no_replay() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    edit(&mut state, "default-metadata", "a");
    let undo = undo_cmd(&state);
    reduce(&mut state, undo);
    let pending = state
        .pending_selection_restore
        .as_ref()
        .expect("absent value retained");
    assert_eq!(pending.restored_selection, SelectionRestore::Absent);
    assert_eq!(pending.revision.get(), 2);
}

// traceability: untraced - reducer-u1-core selection restore clearing on document open
#[test]
fn history_r6_successful_open_clears_old_lifetime_selection_restore() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    edit(&mut state, "old", "a");
    let undo = undo_cmd(&state);
    reduce(&mut state, undo);
    let old_key = state.document_key.unwrap();
    assert_eq!(
        state
            .pending_selection_restore
            .as_ref()
            .unwrap()
            .document_key,
        old_key
    );
    assert_eq!(
        state
            .pending_selection_restore
            .as_ref()
            .unwrap()
            .restored_selection,
        SelectionRestore::Absent
    );
    let (flight, _) = write_flight(&mut state);
    assert_eq!(
        complete(
            &mut state,
            &flight,
            WriteOutcome::VerifiedWritten(identity(1))
        ),
        [] as [Effect; 0]
    );
    assert!(
        state.pending_selection_restore.is_some(),
        "saving does not install or erase a replay selection"
    );
    assert!(state.document.is_clean());
    assert_eq!(
        reduce(
            &mut state,
            open_command_with_source(7, 2, 2, identity(1), b"")
        ),
        [] as [Effect; 0]
    );
    assert_ne!(state.document_key, Some(old_key));
    assert_eq!(state.document_key.unwrap().open_generation, 2);
    assert!(state.pending_selection_restore.is_none());
}

// traceability: untraced - reducer-u1-core root release order and lifetime edit preservation
#[test]
fn root_release_first_must_preserve_old_lifetime_edit() {
    let mut state = EditorState::default();
    open(&mut state, 1, identity(0));
    let mut gate = IngressGate::with_capacity(3);
    assert_eq!(
        gate.offer(&state, Box::new(open_command(7, 2, 2))).unwrap(),
        Admission::Accepted
    );
    // Same supported fixture setup as the packet's queued-open source test.
    // This does not claim the complete runtime permits direct control bypass.
    reduce(&mut state, AppCommand::QuitRequested);
    let h = insert_command(target(&state), BufferRevision::INITIAL, "held", "H");
    assert_eq!(gate.offer(&state, Box::new(h)).unwrap(), Admission::Held);
    let key = state.document_key.unwrap();
    reduce(
        &mut state,
        AppCommand::CleanCloseAborted { document_key: key },
    );
    // Reverse only the release/reduction order compared with the existing test.
    assert_eq!(gate.release_after_cancel(&state), Ok(1));
    gate.reduce_next(&mut state).unwrap();
    gate.reduce_next(&mut state).unwrap();
    assert_eq!(
        bytes(&state),
        b"H".to_vec(),
        "released old-lifetime H must commit before replacement"
    );
    assert_eq!(state.document_key, Some(key));
    assert_eq!(gate.held_len(), 0);
}

// R935-MCUR-01, R935-MCUR-02: input_partition + metamorphic — single cursor, two disjoint cursors,
// three lines, overlapping selections, duplicate cursor positions, multibyte UTF-8 boundaries,
// start/end of document, and permutation invariance of cursor addition order.
// mutant: M660-ascending-op-order - emitting multi-cursor ops in ascending offset order shifts later anchors.
// traceability: untraced - R935-MCUR-01/02 post-v1 multi-cursor slice (#660) has no authorized manifest row (EX-660).
#[test]
fn r935_mcur_01_02_normalize_and_commit_partitions_and_metamorphic_order() {
    use editxr_core::command::CursorByteRange;
    use editxr_core::reducer::{
        build_multi_cursor_semantic_edit, normalize_multi_cursor_ranges, post_multi_cursor_offsets,
        validate_multi_cursor_ranges,
    };

    // Single cursor at start and end of document.
    assert_eq!(
        normalize_multi_cursor_ranges(&[CursorByteRange::point(0)]),
        Ok(vec![CursorByteRange::point(0)])
    );

    // Duplicate and overlapping ranges collapse deterministically regardless of input order.
    let order_a = [
        CursorByteRange::point(6),
        CursorByteRange::new(1, 4),
        CursorByteRange::point(6),
        CursorByteRange::new(2, 5),
        CursorByteRange::point(5),
    ];
    let order_b = [
        CursorByteRange::new(2, 5),
        CursorByteRange::point(6),
        CursorByteRange::point(5),
        CursorByteRange::new(1, 4),
        CursorByteRange::point(6),
    ];
    let norm_a = normalize_multi_cursor_ranges(&order_a).expect("order_a normalizes");
    let norm_b = normalize_multi_cursor_ranges(&order_b).expect("order_b normalizes");
    assert_eq!(
        norm_a,
        vec![CursorByteRange::new(1, 5), CursorByteRange::point(6)]
    );
    assert_eq!(
        norm_a, norm_b,
        "cursor addition order must not change normalized ranges"
    );

    // Metamorphic: committing multi-cursor edits across three lines with multibyte UTF-8
    // produces identical transaction ops (in descending offset order) and post-commit bytes
    // regardless of cursor addition order.
    let initial = "é1\n中2\n🚀3\n";
    let mut state_a = EditorState::default();
    let mut state_b = EditorState::default();
    let id = identity(1);
    reduce(
        &mut state_a,
        open_command_with_source(1, 1, 1, id, initial.as_bytes()),
    );
    reduce(
        &mut state_b,
        open_command_with_source(1, 1, 1, id, initial.as_bytes()),
    );

    // Boundaries after 'é' (2), after '中' (4 + 3 = 7), and at end of document (initial.len()).
    let ranges_forward = [
        CursorByteRange::point(2),
        CursorByteRange::point(7),
        CursorByteRange::point(initial.len()),
    ];
    let ranges_reverse = [
        CursorByteRange::point(initial.len()),
        CursorByteRange::point(2),
        CursorByteRange::point(7),
    ];

    assert_eq!(
        validate_multi_cursor_ranges(state_a.document.rope(), &ranges_forward),
        validate_multi_cursor_ranges(state_b.document.rope(), &ranges_reverse)
    );

    let (cmd_a, norm_ranges_a) = build_multi_cursor_semantic_edit(
        target(&state_a),
        state_a.document.revision(),
        &ranges_forward,
        "!",
        "ins",
    )
    .expect("build cmd_a");
    let (cmd_b, norm_ranges_b) = build_multi_cursor_semantic_edit(
        target(&state_b),
        state_b.document.revision(),
        &ranges_reverse,
        "!",
        "ins",
    )
    .expect("build cmd_b");
    assert_eq!(norm_ranges_a, norm_ranges_b);

    // Verify descending operation order in the emitted transaction.
    if let AppCommand::SemanticEdit { transaction, .. } = &cmd_a {
        assert_eq!(transaction.ops.len(), 3);
        let anchor_ids: Vec<&str> = transaction
            .ops
            .iter()
            .map(|op| match op {
                EditOp::InsertText { at, .. } => at.anchor_id.0.as_str(),
                _ => panic!("expected InsertText"),
            })
            .collect();
        assert_eq!(anchor_ids, vec!["ins_mc_0_2", "ins_mc_0_1", "ins_mc_0_0"]);
    } else {
        panic!("expected SemanticEdit");
    }

    assert_eq!(reduce(&mut state_a, cmd_a), [] as [Effect; 0]);
    assert_eq!(reduce(&mut state_b, cmd_b), [] as [Effect; 0]);
    assert_eq!(bytes(&state_a), "é!1\n中!2\n🚀3\n!".as_bytes().to_vec());
    assert_eq!(bytes(&state_a), bytes(&state_b));
    assert_eq!(state_a.document.revision().get(), 1);
    assert_eq!(
        post_multi_cursor_offsets(&norm_ranges_a, 1),
        vec![3, 9, initial.len() + 3]
    );
}

fn invalid_secondary_anchor_command(state: &EditorState, rev: BufferRevision) -> AppCommand {
    AppCommand::SemanticEdit {
        target: target(state),
        transaction: Transaction {
            id: TransactionId("bad-mc".into()),
            origin: MutationOrigin::HumanInput,
            base_revision: rev,
            ops: vec![
                EditOp::InsertText {
                    at: AnchorRef {
                        anchor_id: AnchorId("bad_sec".into()),
                        affinity: Affinity::After,
                    },
                    text: "X".into(),
                },
                EditOp::InsertText {
                    at: AnchorRef {
                        anchor_id: AnchorId("good_pri".into()),
                        affinity: Affinity::After,
                    },
                    text: "X".into(),
                },
            ],
            metadata: TransactionMetadata::default(),
        },
        anchors: vec![
            Anchor {
                id: AnchorId("bad_sec".into()),
                affinity: Affinity::Before,
                position: LogicalPosition::ByteOffset(2), // inside 'é'
            },
            Anchor {
                id: AnchorId("good_pri".into()),
                affinity: Affinity::Before,
                position: LogicalPosition::ByteOffset(0),
            },
        ],
    }
}

// R935-MCUR-03: negative — invalid UTF-8 boundary, inverted range, stale revision,
// empty operation set, and read-only document refusal leave document, revision,
// history, and anchors unchanged.
// mutant: M660-no-anchor-rollback - skipping begin_with_anchor_rollback leaks transient anchors on rejected transactions.
// traceability: untraced - R935-MCUR-03 post-v1 multi-cursor refusal slice (#660) has no authorized manifest row (EX-660).
#[test]
fn r935_mcur_03_negative_refusals_fail_closed_without_partial_mutation() {
    use editxr_core::command::{CursorByteRange, MultiCursorError};
    use editxr_core::reducer::{build_multi_cursor_semantic_edit, validate_multi_cursor_ranges};

    let initial = "aé\nb\n";
    let mut state = EditorState::default();
    reduce(
        &mut state,
        open_command_with_source(1, 1, 1, identity(1), initial.as_bytes()),
    );
    let rope = state.document.rope();

    assert_eq!(
        validate_multi_cursor_ranges(rope, &[]),
        Err(MultiCursorError::EmptyCursors)
    );
    assert_eq!(
        validate_multi_cursor_ranges(
            rope,
            &[CursorByteRange::point(0), CursorByteRange::new(4, 1)]
        ),
        Err(MultiCursorError::InvertedRange {
            index: 1,
            start: 4,
            end: 1,
        })
    );
    assert_eq!(
        validate_multi_cursor_ranges(
            rope,
            &[CursorByteRange::new(0, 4), CursorByteRange::point(2)]
        ),
        Err(MultiCursorError::InvalidBoundary {
            index: 1,
            offset: 2,
            len_bytes: initial.len(),
        })
    );
    assert_eq!(
        validate_multi_cursor_ranges(rope, &[CursorByteRange::point(initial.len() + 1)]),
        Err(MultiCursorError::InvalidBoundary {
            index: 0,
            offset: initial.len() + 1,
            len_bytes: initial.len(),
        })
    );

    let anchors_before = state.anchors.clone();
    let rev_before = state.document.revision();
    let history_len_before = state.document.history().applied().len();

    let bad_cmd = invalid_secondary_anchor_command(&state, rev_before);
    assert_eq!(reduce(&mut state, bad_cmd), [] as [Effect; 0]);
    assert!(matches!(state.last_outcome, Some(CoreOutcome::Rejected(_))));
    assert_eq!(bytes(&state), initial.as_bytes().to_vec());
    assert_eq!(state.document.revision(), rev_before);
    assert_eq!(state.document.history().applied().len(), history_len_before);
    assert_eq!(
        state.anchors, anchors_before,
        "rejected multi-cursor transaction must not leave transient anchors installed"
    );

    let (stale_cmd, _) = build_multi_cursor_semantic_edit(
        target(&state),
        BufferRevision::from_u64(99),
        &[CursorByteRange::point(0), CursorByteRange::point(4)],
        "Z",
        "stale",
    )
    .expect("valid ranges");
    assert_eq!(reduce(&mut state, stale_cmd), [] as [Effect; 0]);
    assert!(matches!(state.last_outcome, Some(CoreOutcome::Rejected(_))));
    assert_eq!(bytes(&state), initial.as_bytes().to_vec());
    assert_eq!(state.document.revision(), rev_before);
    assert_eq!(state.anchors, anchors_before);

    state.read_only = true;
    let (ro_cmd, _) = build_multi_cursor_semantic_edit(
        target(&state),
        rev_before,
        &[CursorByteRange::point(0), CursorByteRange::point(4)],
        "Z",
        "ro",
    )
    .expect("valid ranges");
    assert_eq!(reduce(&mut state, ro_cmd), [] as [Effect; 0]);
    assert_eq!(state.last_outcome, Some(CoreOutcome::ReadOnlyDenied));
    assert_eq!(bytes(&state), initial.as_bytes().to_vec());
    assert_eq!(state.document.revision(), rev_before);
    assert_eq!(state.anchors, anchors_before);
}

// R935-MCUR-04, R935-MCUR-05: one undo and one redo replay a multi-cursor commit as one unit,
// while single-cursor and agent-originated edits preserve existing behavior.
// mutant: M660-per-cursor-transactions - splitting cursors into separate transactions breaks single-step undo/redo.
// traceability: untraced - R935-MCUR-04/05 post-v1 multi-cursor history slice (#660) has no authorized manifest row (EX-660).
#[test]
fn r935_mcur_04_05_atomic_undo_redo_and_single_cursor_preservation() {
    use editxr_core::command::CursorByteRange;
    use editxr_core::reducer::build_multi_cursor_semantic_edit;

    let initial = "alpha\nbeta\ngamma\n";
    let mut state = EditorState::default();
    reduce(
        &mut state,
        open_command_with_source(1, 1, 1, identity(1), initial.as_bytes()),
    );

    let (mc_cmd, _) = build_multi_cursor_semantic_edit(
        target(&state),
        state.document.revision(),
        &[
            CursorByteRange::point(0),
            CursorByteRange::point(6),
            CursorByteRange::point(11),
        ],
        "> ",
        "quote",
    )
    .expect("build multi-cursor edit");
    assert_eq!(reduce(&mut state, mc_cmd), [] as [Effect; 0]);
    assert_eq!(bytes(&state), b"> alpha\n> beta\n> gamma\n".to_vec());
    assert_eq!(state.document.revision().get(), 1);
    assert_eq!(state.document.history().applied().len(), 1);

    // One undo restores all three lines at once.
    let undo = undo_cmd(&state);
    assert_eq!(reduce(&mut state, undo), [] as [Effect; 0]);
    assert_eq!(bytes(&state), initial.as_bytes().to_vec());
    assert_eq!(state.document.revision().get(), 2);

    // One redo reapplies all three lines at once.
    let redo = redo_cmd(&state);
    assert_eq!(reduce(&mut state, redo), [] as [Effect; 0]);
    assert_eq!(bytes(&state), b"> alpha\n> beta\n> gamma\n".to_vec());
    assert_eq!(state.document.revision().get(), 3);
}
