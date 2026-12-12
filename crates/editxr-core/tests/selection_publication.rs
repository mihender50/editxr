//! Source publication controls against document r13 and the worker component.

use std::path::PathBuf;

use editxr_core::command::{AppCommand, OpenLoaded, RpcEnvelope, RpcRequest, WorkerResult};
use editxr_core::effect::Effect;
use editxr_core::ingress::{Admission, IngressGate};
use editxr_core::reducer::reduce;
use editxr_core::state::{
    CoreOutcome, DiskIdentity, DocumentKey, EditorState, PathKey, SourceTarget,
};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRef, AnchorTable, BufferRevision, ClientId, DocumentRope,
    EditOp, LogicalPosition, MutationOrigin, SelectionMetadata, SelectionSnapshot, Transaction,
    TransactionId, TransactionMetadata,
};
use editxr_projection::selection_worker::{
    repair_staged_selection, ProgressDeliveryError, RepairError, RepairFailure,
};

fn target(state: &EditorState) -> SourceTarget {
    SourceTarget {
        document_key: state.document_key.expect("open document"),
        path_key: state.path_key.clone().expect("bound path"),
    }
}

fn open(source: &str, anchor_offset: usize, caret_offset: usize) -> EditorState {
    let mut anchors = AnchorTable::new();
    anchors.insert_anchor(Anchor {
        id: AnchorId("edit".into()),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(anchor_offset),
    });
    let mut state = EditorState::default();
    assert_eq!(
        reduce(
            &mut state,
            AppCommand::OpenInstalled(Box::new(OpenLoaded {
                document_key: DocumentKey {
                    editor_instance_id: 71,
                    open_generation: 1,
                },
                path_key: PathKey {
                    canonical_path: PathBuf::from("/canonical/selection.md"),
                    path_generation: 1,
                },
                identity: DiskIdentity {
                    len: source.len() as u64,
                    modified: None,
                    unix_ids: None,
                    content_sha256: None,
                },
                rope: DocumentRope::from_bytes(source.as_bytes()).expect("utf8 source"),
                anchors,
                read_only: false,
            })),
        ),
        [] as [Effect; 0]
    );
    state.installed_selection =
        SelectionMetadata::Present(SelectionSnapshot::caret_at(caret_offset, Affinity::After));
    state
}

fn insert(state: &EditorState, id: &str, text: &str) -> AppCommand {
    AppCommand::SemanticEdit {
        target: target(state),
        transaction: Transaction {
            id: TransactionId(id.into()),
            origin: MutationOrigin::Agent {
                client_id: ClientId("test-agent".into()),
            },
            base_revision: state.document.revision(),
            ops: vec![EditOp::InsertText {
                at: AnchorRef {
                    anchor_id: AnchorId("edit".into()),
                    affinity: Affinity::After,
                },
                text: text.into(),
            }],
            metadata: TransactionMetadata::default(),
        },
        anchors: Vec::new(),
    }
}

fn repair(state: &mut EditorState, effect: Effect) {
    let Effect::RepairSelection {
        target,
        job,
        staged,
        requested,
    } = effect
    else {
        panic!("selection repair effect required");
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

fn one_repair(effects: Vec<Effect>) -> Effect {
    let [effect] = effects
        .try_into()
        .unwrap_or_else(|_| panic!("one effect required"));
    assert!(matches!(&effect, Effect::RepairSelection { .. }));
    effect
}

fn caret(state: &EditorState) -> usize {
    let SelectionMetadata::Present(snapshot) = &state.installed_selection else {
        panic!("installed caret required");
    };
    assert_eq!(snapshot.anchor, snapshot.active);
    snapshot.active.byte_offset
}

#[test]
fn forward_repair_rebinds_journal_before_publication() {
    let mut state = open("\u{301}", 0, 0);
    let command = insert(&state, "prefix", "e");
    let effect = one_repair(reduce(&mut state, command));
    assert_eq!(
        state.document.rope().to_bytes().as_slice(),
        "\u{301}".as_bytes()
    );
    assert_eq!(state.document.revision(), BufferRevision::INITIAL);
    repair(&mut state, effect);
    assert_eq!(
        state.document.rope().to_bytes().as_slice(),
        "e\u{301}".as_bytes()
    );
    assert_eq!(caret(&state), 3);
    assert_eq!(state.selection_revision.get(), 1);

    let undo_target = target(&state);
    let effect = one_repair(reduce(
        &mut state,
        AppCommand::SemanticUndo {
            target: undo_target,
        },
    ));
    repair(&mut state, effect);
    assert_eq!(
        state.document.rope().to_bytes().as_slice(),
        "\u{301}".as_bytes()
    );
    assert_eq!(caret(&state), 0);

    let redo_target = target(&state);
    let effect = one_repair(reduce(
        &mut state,
        AppCommand::SemanticRedo {
            target: redo_target,
        },
    ));
    repair(&mut state, effect);
    assert_eq!(
        state.document.rope().to_bytes().as_slice(),
        "e\u{301}".as_bytes()
    );
    assert_eq!(caret(&state), 3, "redo reads the repaired journal side");
}

#[test]
fn replay_installs_stored_coordinates_without_second_delta() {
    let mut state = open("abcd", 0, 3);
    let command = insert(&state, "prefix", "XX");
    let effect = one_repair(reduce(&mut state, command));
    repair(&mut state, effect);
    assert_eq!(caret(&state), 5);
    let undo = AppCommand::SemanticUndo {
        target: target(&state),
    };
    let effect = one_repair(reduce(&mut state, undo));
    repair(&mut state, effect);
    assert_eq!(state.document.rope().to_bytes().as_slice(), b"abcd");
    assert_eq!(caret(&state), 3);
    let redo = AppCommand::SemanticRedo {
        target: target(&state),
    };
    let effect = one_repair(reduce(&mut state, redo));
    repair(&mut state, effect);
    assert_eq!(state.document.rope().to_bytes().as_slice(), b"XXabcd");
    assert_eq!(caret(&state), 5);
}

#[test]
fn wrong_job_and_wrong_target_cannot_consume_token() {
    let mut state = open("\u{301}", 0, 0);
    let command = insert(&state, "prefix", "e");
    let effect = one_repair(reduce(&mut state, command));
    let Effect::RepairSelection {
        target,
        job,
        staged,
        requested,
    } = effect
    else {
        unreachable!();
    };
    let result = repair_staged_selection(*staged, job, requested, |_| Ok(())).unwrap();
    let mut wrong_job = result.clone();
    wrong_job.job.proposal_id += 1;
    assert_eq!(
        reduce(
            &mut state,
            AppCommand::Worker(WorkerResult::SelectionRepaired {
                target: target.clone(),
                result: Ok(wrong_job),
            }),
        ),
        [] as [Effect; 0]
    );
    assert!(state.selection_publication.is_some());
    assert_eq!(state.document.revision(), BufferRevision::INITIAL);
    let mut wrong_target = target.clone();
    wrong_target.path_key.path_generation += 1;
    reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::SelectionRepaired {
            target: wrong_target,
            result: Ok(result.clone()),
        }),
    );
    assert!(state.selection_publication.is_some());
    assert_eq!(state.document.revision(), BufferRevision::INITIAL);
    assert_eq!(state.last_outcome, Some(CoreOutcome::StaleCompletion));
    reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::SelectionRepaired {
            target,
            result: Ok(result),
        }),
    );
    assert!(state.selection_publication.is_none());
    assert_eq!(state.document.revision().get(), 1);
}

#[test]
fn anchor_rebind_after_prepare_rejects_before_source_mutation() {
    let mut state = open("\u{301}", 0, 0);
    let command = insert(&state, "prefix", "e");
    let effect = one_repair(reduce(&mut state, command));
    state.anchors.insert_byte_offset("edit", 0);
    repair(&mut state, effect);
    assert_eq!(
        state.document.rope().to_bytes().as_slice(),
        "\u{301}".as_bytes()
    );
    assert_eq!(state.document.revision(), BufferRevision::INITIAL);
    assert!(state.selection_publication.is_none());
    assert!(matches!(state.last_outcome, Some(CoreOutcome::Rejected(_))));
}

// traceability: untraced - F-017 a first IPC block read cannot stale a prepared selection publication (EX-409)
#[test]
fn first_block_read_during_selection_repair_does_not_stale_publication() {
    let mut state = open("intro\n# H\n", 0, 0);
    let command = insert(&state, "prefix", "P");
    let effect = one_repair(reduce(&mut state, command));
    let reply = reduce(
        &mut state,
        AppCommand::Rpc(RpcEnvelope {
            client_id: ClientId("reader".into()),
            request_id: "block-during-repair".into(),
            request: RpcRequest::DocumentGetBlock {
                block_id: "blk_head_1".into(),
            },
        }),
    );
    let [Effect::SendRpc { body, .. }] = reply.as_slice() else {
        panic!("one RPC reply required: {reply:?}");
    };
    assert!(body.contains("\"code\":1005"), "{body}");
    assert_eq!(state.anchors.len(), 1, "read did not register an anchor");
    repair(&mut state, effect);
    assert_eq!(state.document.rope().to_bytes(), b"Pintro\n# H\n");
    assert_eq!(state.document.revision().get(), 1);
}

#[test]
fn accepted_later_source_waits_for_first_completion() {
    let mut state = open("\u{301}", 0, 0);
    let mut gate = IngressGate::with_capacity(3);
    let first = insert(&state, "prefix", "e");
    let second = AppCommand::SemanticUndo {
        target: target(&state),
    };
    assert_eq!(
        gate.offer(&state, Box::new(first)).unwrap(),
        Admission::Accepted
    );
    assert_eq!(
        gate.offer(&state, Box::new(second)).unwrap(),
        Admission::Accepted
    );
    let effects = gate.reduce_next(&mut state).expect("accepted head");
    let first_effect = one_repair(effects);
    assert!(matches!(
        &first_effect,
        Effect::RepairSelection { job, .. } if job.admission_seq == 1
    ));
    assert!(gate.reduce_next(&mut state).is_none());
    assert_eq!(gate.accepted_len(), 1);
    assert_eq!(state.document.revision(), BufferRevision::INITIAL);
    repair(&mut state, first_effect);
    assert_eq!(
        state.document.rope().to_bytes().as_slice(),
        "e\u{301}".as_bytes()
    );
    let effects = gate.reduce_next(&mut state).expect("later accepted source");
    let second_effect = one_repair(effects);
    assert!(matches!(
        &second_effect,
        Effect::RepairSelection { job, .. } if job.admission_seq == 2
    ));
    assert_eq!(
        state.document.rope().to_bytes().as_slice(),
        "e\u{301}".as_bytes()
    );
    repair(&mut state, second_effect);
    assert_eq!(
        state.document.rope().to_bytes().as_slice(),
        "\u{301}".as_bytes()
    );
    assert_eq!(state.document.revision().get(), 2);
    assert_eq!(gate.accepted_len(), 0);
}

#[test]
fn typed_worker_failure_releases_head_and_exposes_later_source() {
    let mut state = open("\u{301}", 0, 0);
    let mut gate = IngressGate::with_capacity(3);
    let first = insert(&state, "prefix", "e");
    let later = AppCommand::SemanticUndo {
        target: target(&state),
    };
    gate.offer(&state, Box::new(first)).unwrap();
    gate.offer(&state, Box::new(later)).unwrap();
    let effect = one_repair(gate.reduce_next(&mut state).unwrap());
    let Effect::RepairSelection { target, job, .. } = effect else {
        unreachable!();
    };
    assert!(gate.reduce_next(&mut state).is_none());
    reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::SelectionRepaired {
            target,
            result: Err(RepairFailure {
                job,
                slices_done: 0,
                reason: RepairError::ProgressDelivery(ProgressDeliveryError::Unavailable),
            }),
        }),
    );
    assert!(matches!(
        &state.last_outcome,
        Some(CoreOutcome::SelectionRepairFailed(
            RepairError::ProgressDelivery(ProgressDeliveryError::Unavailable)
        ))
    ));
    assert_eq!(state.document.revision(), BufferRevision::INITIAL);
    assert_eq!(gate.accepted_len(), 1);
    assert_eq!(gate.reduce_next(&mut state).unwrap(), [] as [Effect; 0]);
    assert_eq!(state.last_outcome, Some(CoreOutcome::NothingToUndoOrRedo));
    assert_eq!(gate.accepted_len(), 0);
}

#[test]
fn negative_sel_deleted_range_collapses_without_direction_mismatch() {
    let source = "Hello Beautiful World";
    let mut anchors = AnchorTable::new();
    anchors.insert_anchor(Anchor {
        id: AnchorId("start".into()),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(6),
    });
    anchors.insert_anchor(Anchor {
        id: AnchorId("end".into()),
        affinity: Affinity::Before,
        position: LogicalPosition::ByteOffset(16),
    });
    let mut state = EditorState::default();
    reduce(
        &mut state,
        AppCommand::OpenInstalled(Box::new(OpenLoaded {
            document_key: DocumentKey {
                editor_instance_id: 71,
                open_generation: 1,
            },
            path_key: PathKey {
                canonical_path: PathBuf::from("/canonical/selection.md"),
                path_generation: 1,
            },
            identity: DiskIdentity {
                len: source.len() as u64,
                modified: None,
                unix_ids: None,
                content_sha256: None,
            },
            rope: DocumentRope::from_bytes(source.as_bytes()).expect("utf8 source"),
            anchors,
            read_only: false,
        })),
    );
    // Forward selection covering "Beautiful " (6..16)
    state.installed_selection = SelectionMetadata::Present(SelectionSnapshot {
        anchor: editxr_document::SelectionEndpoint {
            byte_offset: 6,
            affinity: Affinity::Before,
        },
        active: editxr_document::SelectionEndpoint {
            byte_offset: 16,
            affinity: Affinity::After,
        },
        direction: editxr_document::SelectionDirection::Forward,
    });

    let delete_command = AppCommand::SemanticEdit {
        target: target(&state),
        transaction: Transaction {
            id: TransactionId("del-test".into()),
            origin: MutationOrigin::Agent {
                client_id: ClientId("test-agent".into()),
            },
            base_revision: state.document.revision(),
            ops: vec![EditOp::DeleteRange {
                range: editxr_document::AnchorRange {
                    start: AnchorRef {
                        anchor_id: AnchorId("start".into()),
                        affinity: Affinity::After,
                    },
                    end: AnchorRef {
                        anchor_id: AnchorId("end".into()),
                        affinity: Affinity::Before,
                    },
                },
            }],
            metadata: TransactionMetadata::default(),
        },
        anchors: Vec::new(),
    };

    let effects = reduce(&mut state, delete_command);
    let effect = one_repair(effects);
    let Effect::RepairSelection {
        target,
        job,
        staged,
        requested,
    } = effect
    else {
        unreachable!();
    };

    // Staged selection repair must succeed without DirectionMismatch
    let repair_res = repair_staged_selection(*staged, job, requested, |_| Ok(()));
    assert!(
        repair_res.is_ok(),
        "Collapsing an edited range must not fail with DirectionMismatch: {:?}",
        repair_res.err()
    );

    let completed = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::SelectionRepaired {
            target,
            result: repair_res,
        }),
    );
    assert_eq!(completed, [] as [Effect; 0]);
    assert_eq!(state.document.rope().to_bytes().as_slice(), b"Hello World");
    assert_eq!(caret(&state), 6);
    assert!(state.selection_publication.is_none());
    assert_eq!(state.document.revision().get(), 1);
}

#[test]
fn negative_sel_stale_completion_does_not_wedge_reducer() {
    let mut state = open("sample text", 0, 0);
    let command = insert(&state, "ins-1", "A");
    let effects = reduce(&mut state, command);
    let effect = one_repair(effects);
    let Effect::RepairSelection {
        target,
        job,
        staged,
        requested,
    } = effect
    else {
        unreachable!();
    };

    assert!(state.selection_publication.is_some());

    // Adversarial: deliver a WorkerResult with a mismatched proposal_id
    let mut stale_job = job;
    stale_job.proposal_id = 9999;
    let stale_result = WorkerResult::SelectionRepaired {
        target: target.clone(),
        result: Ok(editxr_projection::selection_worker::RepairCompletion {
            job: stale_job,
            slices_done: 1,
            selection: SelectionMetadata::Absent,
        }),
    };
    reduce(&mut state, AppCommand::Worker(stale_result));
    assert_eq!(state.last_outcome, Some(CoreOutcome::StaleCompletion));

    // The genuine worker completion is still accepted cleanly and does not deadlock
    let genuine_res = repair_staged_selection(*staged, job, requested, |_| Ok(()));
    assert!(genuine_res.is_ok());
    let complete_effects = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::SelectionRepaired {
            target,
            result: genuine_res,
        }),
    );
    assert_eq!(complete_effects, [] as [Effect; 0]);
    assert!(state.selection_publication.is_none());
    assert_eq!(state.document.revision().get(), 1);
}
