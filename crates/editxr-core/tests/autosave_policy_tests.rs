//! Tests for F-052 Autosave Policy.

use std::path::PathBuf;

use editxr_core::autosave::{
    AutosaveDecision, AutosaveError, AutosaveEvaluator, AutosavePolicy, CanonicalAutosaveMode,
    CheckpointDecision, RecoveryCheckpointMode,
};
use editxr_core::state::{
    ConflictModal, CoreOutcome, DiskIdentity, DocumentKey, EditorState, PathKey,
};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRef, ClientId, DocumentRope, DocumentState, EditOp,
    LogicalPosition, MutationOrigin, Transaction, TransactionId, TransactionMetadata,
};

fn make_test_state(source: &str, target_rev: u64, saved_rev: u64) -> EditorState {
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
        workspace_id: Some("workspace-alpha".to_string()),
        ..Default::default()
    };
    let _ = state.anchors.insert_anchor(Anchor {
        id: AnchorId("root".into()),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(0),
    });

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

    if saved_rev > 0 {
        let _ = state
            .document
            .mark_saved(editxr_document::BufferRevision::from_u64(saved_rev));
    }

    state
}

#[test]
fn autosave_policy_preserves_canonical_source_and_revision() {
    // F-052-UBI-01: The system shall implement Autosave Policy without bypassing the canonical rope,
    // workspace identity, capability policy, revision checks, or single-writer reducer.
    let state = make_test_state("# Initial Content\n", 2, 2);
    assert!(state.document.is_clean());
    let initial_rev = state.document.revision();
    let initial_bytes = state.document.rope().to_bytes();

    let default_evaluator = AutosaveEvaluator::new();

    // 1. In v1, canonical autosave is disabled by default
    assert_eq!(
        default_evaluator.policy.canonical_autosave,
        CanonicalAutosaveMode::Disabled
    );
    assert_eq!(
        default_evaluator.evaluate_autosave(&state),
        AutosaveDecision::Disabled
    );

    // 2. Crash-recovery checkpoints remain enabled by default
    assert_eq!(
        default_evaluator.policy.recovery_checkpoint,
        RecoveryCheckpointMode::Enabled
    );
    assert_eq!(
        default_evaluator.evaluate_checkpoint(&state),
        CheckpointDecision::CleanNoop
    );

    // 3. When canonical autosave is enabled in policy:
    let enabled_evaluator = AutosaveEvaluator::with_policy(AutosavePolicy {
        canonical_autosave: CanonicalAutosaveMode::Enabled,
        recovery_checkpoint: RecoveryCheckpointMode::Enabled,
        interval_ms: 5000,
        dirty_threshold_ops: 3,
        debounce_ms: 500,
    });

    // Clean document returns CleanNoop
    assert_eq!(
        enabled_evaluator.evaluate_autosave(&state),
        AutosaveDecision::CleanNoop
    );

    // Make the document dirty by advancing revision
    let dirty_state = make_test_state("# Dirty Content\n", 3, 2);
    assert!(!dirty_state.document.is_clean());
    let dirty_rev = dirty_state.document.revision();

    // Evaluates to ReadyToSave with valid path and current revision
    match enabled_evaluator.evaluate_autosave(&dirty_state) {
        AutosaveDecision::ReadyToSave { path, revision } => {
            assert_eq!(path, PathBuf::from("/repo/doc.md"));
            assert_eq!(revision, dirty_rev);
        }
        other => panic!("expected ReadyToSave, got {other:?}"),
    }

    // Recovery checkpoint is also ready
    match enabled_evaluator.evaluate_checkpoint(&dirty_state) {
        CheckpointDecision::ReadyToCheckpoint { revision } => {
            assert_eq!(revision, dirty_rev);
        }
        other => panic!("expected ReadyToCheckpoint, got {other:?}"),
    }

    // Dirty threshold validation
    assert!(!enabled_evaluator.should_trigger_dirty_threshold(2));
    assert!(enabled_evaluator.should_trigger_dirty_threshold(3));
    assert!(enabled_evaluator.should_trigger_dirty_threshold(10));

    // Precondition validation passes
    let path = enabled_evaluator
        .validate_execution_preconditions(&dirty_state)
        .expect("preconditions must pass");
    assert_eq!(path, PathBuf::from("/repo/doc.md"));

    // Workspace identity and canonical rope invariant checks
    assert_eq!(state.workspace_id.as_deref(), Some("workspace-alpha"));
    assert_eq!(state.document.revision(), initial_rev);
    assert_eq!(state.document.rope().to_bytes(), initial_bytes);
}

#[test]
fn autosave_policy_failed_preconditions_preserves_canonical_state() {
    // F-052-UNW-01: If Autosave Policy cannot complete its preconditions or external
    // effects, the system shall preserve the last valid canonical document state and report
    // the failure without partial mutation.
    let mut state = make_test_state("# Dirty Buffer Content\n", 3, 2);
    assert!(!state.document.is_clean());
    let initial_rev = state.document.revision();
    let initial_bytes = state.document.rope().to_bytes();

    let evaluator = AutosaveEvaluator::with_policy(AutosavePolicy {
        canonical_autosave: CanonicalAutosaveMode::Enabled,
        ..Default::default()
    });

    // 1. Read-only mode denies canonical autosave
    state.set_read_only(true);
    assert_eq!(
        evaluator.evaluate_autosave(&state),
        AutosaveDecision::DeniedReadOnly
    );
    let err = evaluator
        .validate_execution_preconditions(&state)
        .expect_err("read only must fail");
    assert!(matches!(err, AutosaveError::ReadOnlyDenied));
    state.set_read_only(false);

    // 2. Active external conflict modal denies canonical autosave
    state.conflict_modal = Some(ConflictModal {
        local_revision: initial_rev,
        disk_identity: DiskIdentity {
            len: 123,
            modified: None,
            unix_ids: None,
            content_sha256: None,
        },
        path_key: state.path_key.clone().unwrap(),
    });
    assert_eq!(
        evaluator.evaluate_autosave(&state),
        AutosaveDecision::DeniedConflict
    );
    let err = evaluator
        .validate_execution_preconditions(&state)
        .expect_err("conflict modal must fail");
    assert!(matches!(err, AutosaveError::ConflictDenied));
    state.conflict_modal = None;

    // 3. Detached document denies canonical autosave
    state.detach_path();
    assert_eq!(
        evaluator.evaluate_autosave(&state),
        AutosaveDecision::DeniedDetached
    );
    let err = evaluator
        .validate_execution_preconditions(&state)
        .expect_err("detached state must fail");
    assert!(matches!(err, AutosaveError::DetachedDenied));

    // 4. Untitled document defers autosave to explicit Save As
    let untitled_state = EditorState {
        editor_instance_id: Some(1),
        last_open_generation: 1,
        document_key: Some(DocumentKey {
            editor_instance_id: 1,
            open_generation: 1,
        }),
        path_key: None,
        ..Default::default()
    };
    assert_eq!(
        evaluator.evaluate_autosave(&untitled_state),
        AutosaveDecision::CleanNoop
    );

    // In all negative / precondition checks, canonical document state is completely preserved
    assert_eq!(state.document.revision(), initial_rev);
    assert_eq!(state.document.rope().to_bytes(), initial_bytes);
}
