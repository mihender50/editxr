//! AED-01..03: canonical policy is authority at execution, independent of readiness/recovery.
use std::path::PathBuf;

use editxr_core::autosave::{
    AutosaveDecision, AutosaveError, AutosaveEvaluator, AutosavePolicy, CanonicalAutosaveMode,
    CheckpointDecision, RecoveryCheckpointMode,
};
use editxr_core::state::{ConflictModal, DiskIdentity, DocumentKey, EditorState, PathKey};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRef, BufferRevision, ClientId, DocumentRope, DocumentState,
    EditOp, LogicalPosition, MutationOrigin, Transaction, TransactionId, TransactionMetadata,
};

fn named_dirty_state() -> EditorState {
    let mut state = EditorState {
        editor_instance_id: Some(73),
        last_open_generation: 11,
        last_path_generation: 19,
        document_key: Some(DocumentKey {
            editor_instance_id: 73,
            open_generation: 11,
        }),
        path_key: Some(PathKey {
            canonical_path: PathBuf::from("/fixture/notes/λ.md"),
            path_generation: 19,
        }),
        disk_identity: Some(DiskIdentity {
            len: 0,
            modified: None,
            unix_ids: None,
            content_sha256: None,
        }),
        path_verified: true,
        workspace_id: Some("workspace-policy-witness".into()),
        document: DocumentState::new(DocumentRope::from_bytes(b"").unwrap()),
        ..Default::default()
    };
    assert_eq!(
        state.anchors.insert_anchor(Anchor {
            id: AnchorId("root".into()),
            affinity: Affinity::After,
            position: LogicalPosition::ByteOffset(0)
        }),
        None
    );
    for (index, text) in ["saved source\n", "dirty Ω 👩‍💻\n"].into_iter().enumerate() {
        let tx = Transaction {
            id: TransactionId(format!("aed-{index}")),
            base_revision: state.document.revision(),
            metadata: TransactionMetadata::default(),
            origin: MutationOrigin::Agent {
                client_id: ClientId("fixture".into()),
            },
            ops: vec![EditOp::InsertText {
                at: AnchorRef {
                    anchor_id: AnchorId("root".into()),
                    affinity: Affinity::After,
                },
                text: text.into(),
            }],
        };
        let prepared = state
            .document
            .prepare_forward_publication(&tx, &state.anchors)
            .unwrap();
        state
            .document
            .finalize_publication(prepared, &mut state.anchors)
            .unwrap();
        if index == 0 {
            state
                .document
                .mark_saved(state.document.revision())
                .unwrap();
        }
    }
    assert!(!state.document.is_clean());
    state
}

// Independent canonical flags are captured verbatim, not modeled as a new state machine.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved: BufferRevision,
    clean: bool,
    document: Option<DocumentKey>,
    path: Option<PathKey>,
    workspace: Option<String>,
    disk: Option<DiskIdentity>,
    verified: bool,
    detached: bool,
    detached_path: Option<PathBuf>,
    read_only: bool,
    conflict: Option<ConflictModal>,
    instance: Option<u128>,
    open_generation: u64,
    path_generation: u64,
}
fn snapshot(s: &EditorState) -> Snapshot {
    Snapshot {
        bytes: s.document.rope().to_bytes(),
        revision: s.document.revision(),
        saved: s.document.saved_revision(),
        clean: s.document.is_clean(),
        document: s.document_key,
        path: s.path_key.clone(),
        workspace: s.workspace_id.clone(),
        disk: s.disk_identity,
        verified: s.path_verified,
        detached: s.is_detached(),
        detached_path: s.detached_path.clone(),
        read_only: s.is_read_only(),
        conflict: s.conflict_modal.clone(),
        instance: s.editor_instance_id,
        open_generation: s.last_open_generation,
        path_generation: s.last_path_generation,
    }
}
fn enabled() -> AutosaveEvaluator {
    AutosaveEvaluator::with_policy(AutosavePolicy {
        canonical_autosave: CanonicalAutosaveMode::Enabled,
        ..Default::default()
    })
}
fn checked(e: &AutosaveEvaluator, s: &EditorState) -> Result<PathBuf, AutosaveError> {
    let before = snapshot(s);
    let result = e.validate_execution_preconditions(s);
    assert_eq!(
        snapshot(s),
        before,
        "execution admission mutated canonical state"
    );
    result
}
fn assert_disabled(result: Result<PathBuf, AutosaveError>) {
    // Debug + Display assertions compile on the unchanged base; a missing enum variant is not our RED.
    let err = result.expect_err("Disabled canonical autosave must not grant a path");
    assert_eq!(format!("{err:?}"), "PolicyDisabled");
    assert_eq!(
        err.to_string(),
        "autosave denied: canonical autosave is disabled"
    );
}

// traceability: untraced - AED-01 execution-policy guard, no manifest/reach edit authorized (EX-253)
#[test]
fn aed_01_default_disabled_denies_dirty_and_clean_named_buffers() {
    let evaluator = AutosaveEvaluator::new();
    assert_eq!(
        evaluator.policy.canonical_autosave,
        CanonicalAutosaveMode::Disabled
    );
    let mut state = named_dirty_state();
    assert_disabled(checked(&evaluator, &state));
    state
        .document
        .mark_saved(state.document.revision())
        .unwrap();
    assert!(state.document.is_clean());
    assert_disabled(checked(&evaluator, &state));
}

// traceability: untraced - AED-01 stale readiness does not grant execution authority (EX-253)
#[test]
fn aed_01_enabled_then_disabled_revalidates_stale_readiness() {
    let state = named_dirty_state();
    let mut evaluator = enabled();
    let expected = state.path_key.as_ref().unwrap().canonical_path.clone();
    assert_eq!(
        evaluator.evaluate_autosave(&state),
        AutosaveDecision::ReadyToSave {
            path: expected.clone(),
            revision: state.document.revision()
        }
    );
    evaluator.policy.canonical_autosave = CanonicalAutosaveMode::Disabled;
    assert_disabled(checked(&evaluator, &state));
    evaluator.policy.canonical_autosave = CanonicalAutosaveMode::Enabled;
    assert_eq!(checked(&evaluator, &state), Ok(expected));
}

// traceability: untraced - AED-01 policy denial precedes state/path guards when disabled (EX-253)
#[test]
fn aed_01_disabled_policy_precedes_other_denials() {
    let mut state = named_dirty_state();
    state.set_read_only(true);
    state.conflict_modal = Some(ConflictModal {
        local_revision: state.document.revision(),
        disk_identity: state.disk_identity.unwrap(),
        path_key: state.path_key.clone().unwrap(),
    });
    state.detach_path();
    assert_disabled(checked(&AutosaveEvaluator::new(), &state));
    let mut untitled = named_dirty_state();
    untitled.path_key = None;
    assert_disabled(checked(&AutosaveEvaluator::new(), &untitled));
}

// traceability: untraced - AED-02 unchanged enabled path and denial ordering/variants (EX-253)
#[test]
fn aed_02_enabled_path_and_existing_denial_order_are_preserved() {
    let evaluator = enabled();
    let mut state = named_dirty_state();
    let path = state.path_key.as_ref().unwrap().canonical_path.clone();
    assert_eq!(checked(&evaluator, &state), Ok(path));
    state.set_read_only(true);
    state.conflict_modal = Some(ConflictModal {
        local_revision: state.document.revision(),
        disk_identity: state.disk_identity.unwrap(),
        path_key: state.path_key.clone().unwrap(),
    });
    state.detach_path();
    assert_eq!(
        checked(&evaluator, &state),
        Err(AutosaveError::ReadOnlyDenied)
    );
    state.set_read_only(false);
    assert_eq!(
        checked(&evaluator, &state),
        Err(AutosaveError::ConflictDenied)
    );
    state.conflict_modal = None;
    assert_eq!(
        checked(&evaluator, &state),
        Err(AutosaveError::DetachedDenied)
    );
    let mut untitled = named_dirty_state();
    untitled.path_key = None;
    assert_eq!(
        checked(&evaluator, &untitled),
        Err(AutosaveError::UntitledRequiresSaveAs)
    );
}

// traceability: untraced - AED-03 independent recovery and all canonical identity/state preserved (EX-253)
#[test]
fn aed_03_disabled_execution_preserves_recovery_checkpoint_and_canonical_state() {
    let state = named_dirty_state();
    let before = snapshot(&state);
    let mut evaluator = AutosaveEvaluator::new();
    let checkpoint = CheckpointDecision::ReadyToCheckpoint {
        revision: state.document.revision(),
    };
    assert_eq!(evaluator.evaluate_checkpoint(&state), checkpoint);
    assert_eq!(
        evaluator.evaluate_autosave(&state),
        AutosaveDecision::Disabled
    );
    assert_disabled(checked(&evaluator, &state));
    assert_eq!(evaluator.evaluate_checkpoint(&state), checkpoint);
    evaluator.policy.recovery_checkpoint = RecoveryCheckpointMode::Disabled;
    assert_eq!(
        evaluator.evaluate_checkpoint(&state),
        CheckpointDecision::Disabled
    );
    evaluator.policy.canonical_autosave = CanonicalAutosaveMode::Enabled;
    assert_eq!(
        checked(&evaluator, &state),
        Ok(state.path_key.as_ref().unwrap().canonical_path.clone())
    );
    assert_eq!(
        evaluator.evaluate_checkpoint(&state),
        CheckpointDecision::Disabled
    );
    assert_eq!(snapshot(&state), before);
}
