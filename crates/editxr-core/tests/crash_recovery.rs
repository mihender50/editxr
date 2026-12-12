//! Integration tests for F-015 Crash Recovery (P6 Filesystem, spec §17).
//!
//! Enforces:
//! - `F-015-UBI-01`: Canonical source, revision monotonicity, capability, and single-writer invariants.
//! - `F-015-UBI-02`: User-visible state consistency with current buffer revision and workspace identity.
//! - `F-015-EVT-01`: When startup finds valid recovery record, present recovery decision.
//! - `F-015-STA-01`: While recovery schema is incompatible, preserve record and show diagnostic; do not load blindly.
//! - `F-015-UNW-01`: If recovery file is corrupt, ignore as editable source and preserve diagnostic evidence.
//! - Acceptance Scenarios:
//!   - Recover unsaved edits
//!   - Disk unchanged
//!   - Disk changed since crash
//!   - Corrupt recovery record
//!   - Discard recovery
//!   - Restart never invents successful persistence

use std::path::PathBuf;

use editxr_core::command::{
    AppCommand, OpenLoaded, RecoveryChoice, RecoveryDiscovery, RpcEnvelope, RpcRequest,
};
use editxr_core::effect::Effect;
use editxr_core::ingress::{IngressGate, OfferError};
use editxr_core::reducer::reduce;
use editxr_core::state::{
    CoreOutcome, DiskIdentity, DocumentKey, EditorState, PathKey, RecoveryDiskMatch,
    RecoveryResolution, SignedUnixTime, SourceTarget,
};
use editxr_document::{
    AnchorTable, BufferRevision, ClientId, DocumentRope, MutationOrigin, Transaction,
    TransactionId, TransactionMetadata,
};

fn sample_identity(len: u64, secs: i64) -> DiskIdentity {
    DiskIdentity {
        len,
        modified: Some(SignedUnixTime {
            unix_nanoseconds: i128::from(secs) * 1_000_000_000,
        }),
        unix_ids: Some((1, 100)),
        content_sha256: None,
    }
}

fn open_doc(state: &mut EditorState, path_str: &str, content: &str, open_gen: u64) {
    let rope = DocumentRope::from_bytes(content.as_bytes()).unwrap();
    let doc_k = DocumentKey {
        editor_instance_id: 1,
        open_generation: open_gen,
    };
    let path_k = PathKey {
        canonical_path: PathBuf::from(path_str),
        path_generation: open_gen,
    };
    let _ = reduce(
        state,
        AppCommand::OpenInstalled(Box::new(OpenLoaded {
            document_key: doc_k,
            path_key: path_k,
            identity: sample_identity(content.len() as u64, 1000),
            rope,
            anchors: AnchorTable::default(),
            read_only: false,
        })),
    );
}

/// Scenario: Recover unsaved edits (F-015-UBI-01, F-015-UBI-02, F-015-EVT-01)
///
/// When startup finds a valid recovery record and disk is unchanged, the system
/// presents a recovery decision. Choosing Recover restores the unsaved edits into
/// the document buffer with the recovered revision, and leaves the buffer dirty.
#[test]
fn recover_unsaved_edits() {
    let mut state = EditorState::default();
    let path = PathBuf::from("/canonical/notes.md");
    open_doc(&mut state, "/canonical/notes.md", "Base disk content\n", 1);
    let base_disk_id = sample_identity(18, 1000);

    let discovery = RecoveryDiscovery {
        record_path: PathBuf::from("/recovery/00000001.checkpoint"),
        canonical_path: path.clone(),
        recovered_revision: BufferRevision::INITIAL.next().next(),
        base_disk_identity: base_disk_id,
        current_disk_identity: Some(base_disk_id),
        recovered_content: "Base disk content\nUnsaved local work\n".into(),
        disk_content: Some("Base disk content\n".into()),
    };

    // 1. Startup discovers recovery record
    let effects = reduce(&mut state, AppCommand::RecoveryFound(discovery));
    assert_eq!(effects, [] as [Effect; 0]);
    assert!(state.is_recovery_modal_active());
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::RecoveryPromptPresented(
            RecoveryDiskMatch::DiskUnchanged
        ))
    );

    // 2. User chooses Recover (R)
    let recover_effects = reduce(
        &mut state,
        AppCommand::RecoveryChoice(RecoveryChoice::Recover),
    );
    assert_eq!(recover_effects, [] as [Effect; 0]);
    assert!(!state.is_recovery_modal_active());
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::RecoveryResolved(
            RecoveryResolution::Recovered(BufferRevision::INITIAL.next().next())
        ))
    );

    // 3. Buffer content is restored and dirty
    let current_text = String::from_utf8(state.document.rope().to_bytes()).unwrap();
    assert_eq!(current_text, "Base disk content\nUnsaved local work\n");
    assert!(
        !state.document.is_clean(),
        "recovered document must start dirty without claiming persistence"
    );
    assert_eq!(
        state.document.revision(),
        BufferRevision::INITIAL.next().next()
    );
}

/// Scenario: Disk unchanged (F-015-UBI-02, F-015-EVT-01)
///
/// When the target disk fingerprint matches the base fingerprint at snapshot time,
/// the recovery prompt indicates `DiskUnchanged`.
#[test]
fn disk_unchanged() {
    let mut state = EditorState::default();
    let path = PathBuf::from("/canonical/unchanged.md");
    open_doc(&mut state, "/canonical/unchanged.md", "Original\n", 1);
    let base_id = sample_identity(9, 2000);

    let discovery = RecoveryDiscovery {
        record_path: PathBuf::from("/recovery/unchanged.checkpoint"),
        canonical_path: path,
        recovered_revision: BufferRevision::INITIAL.next(),
        base_disk_identity: base_id,
        current_disk_identity: Some(base_id),
        recovered_content: "Original\nEdits\n".into(),
        disk_content: Some("Original\n".into()),
    };

    reduce(&mut state, AppCommand::RecoveryFound(discovery));
    assert!(state.is_recovery_modal_active());
    let modal = state.recovery_modal.as_ref().unwrap();
    assert_eq!(modal.disk_status, RecoveryDiskMatch::DiskUnchanged);
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::RecoveryPromptPresented(
            RecoveryDiskMatch::DiskUnchanged
        ))
    );
}

/// Scenario: Disk changed since crash (F-015-UBI-01, F-015-EVT-01)
///
/// When the target disk fingerprint differs from base disk identity, the system
/// flags `DiskChangedSinceCrash` and NEVER silently overwrites disk content.
#[test]
fn disk_changed_since_crash() {
    let mut state = EditorState::default();
    let path = PathBuf::from("/canonical/changed.md");
    open_doc(&mut state, "/canonical/changed.md", "Original text\n", 1);
    let base_id = sample_identity(14, 1000);
    let newer_disk_id = sample_identity(32, 2000); // changed on disk

    let discovery = RecoveryDiscovery {
        record_path: PathBuf::from("/recovery/changed.checkpoint"),
        canonical_path: path,
        recovered_revision: BufferRevision::INITIAL.next(),
        base_disk_identity: base_id,
        current_disk_identity: Some(newer_disk_id),
        recovered_content: "Original text\nUnsaved crash edits\n".into(),
        disk_content: Some("External concurrent disk writer\n".into()),
    };

    reduce(&mut state, AppCommand::RecoveryFound(discovery));
    assert!(state.is_recovery_modal_active());
    let modal = state.recovery_modal.as_ref().unwrap();
    assert_eq!(modal.disk_status, RecoveryDiskMatch::DiskChangedSinceCrash);
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::RecoveryPromptPresented(
            RecoveryDiskMatch::DiskChangedSinceCrash
        ))
    );

    // View diff inspects difference without dismissing modal or mutating disk
    let diff_effects = reduce(
        &mut state,
        AppCommand::RecoveryChoice(RecoveryChoice::ViewDiff),
    );
    assert_eq!(diff_effects, [] as [Effect; 0]);
    assert!(
        state.is_recovery_modal_active(),
        "modal remains active after viewing diff"
    );
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::RecoveryResolved(
            RecoveryResolution::DiffViewed
        ))
    );
}

// traceability: F-015-UBI-01 - cryptographic SHA-256 digest detects same-size same-tick rewrite (#448)
#[test]
fn recovery_cryptographic_digest_detects_same_size_same_tick_change() {
    let mut state = EditorState::default();
    let path = PathBuf::from("/canonical/samesize.md");
    open_doc(&mut state, "/canonical/samesize.md", "Original text\n", 1);
    let mut base_id = sample_identity(14, 1000);
    base_id.content_sha256 = Some([1; 32]);
    let mut current_id = sample_identity(14, 1000); // same length, same timestamp!
    current_id.content_sha256 = Some([2; 32]); // different cryptographic hash!

    let discovery = RecoveryDiscovery {
        record_path: PathBuf::from("/recovery/samesize.checkpoint"),
        canonical_path: path,
        recovered_revision: BufferRevision::INITIAL.next(),
        base_disk_identity: base_id,
        current_disk_identity: Some(current_id),
        recovered_content: "Original text\nUnsaved crash edits\n".into(),
        disk_content: Some("Rewritten text\n".into()),
    };

    reduce(&mut state, AppCommand::RecoveryFound(discovery));
    assert!(state.is_recovery_modal_active());
    let modal = state.recovery_modal.as_ref().unwrap();
    assert_eq!(modal.disk_status, RecoveryDiskMatch::DiskChangedSinceCrash);
}

/// Scenario: Corrupt recovery record (F-015-UNW-01)
///
/// If a recovery record is corrupt, the system ignores it as an editable source,
/// preserves diagnostic evidence, and does not crash or replace the clean document.
#[test]
fn corrupt_recovery_record() {
    let mut state = EditorState::default();
    open_doc(&mut state, "/canonical/corrupt.md", "Clean disk file\n", 1);

    let corrupt_path = PathBuf::from("/recovery/corrupt.checkpoint");
    let effects = reduce(
        &mut state,
        AppCommand::RecoveryCorrupted {
            record_path: corrupt_path.clone(),
            reason: "magic mismatch: expected EXRREC01".into(),
        },
    );

    assert_eq!(effects, [] as [Effect; 0]);
    assert!(!state.is_recovery_modal_active());
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::RecoveryDiagnostic {
            record_path: corrupt_path,
            reason: "magic mismatch: expected EXRREC01".into(),
        })
    );
    assert!(
        state.document.is_clean(),
        "clean disk content must remain untouched when recovery is corrupt"
    );
}

/// Scenario: Discard recovery (F-015-UBI-02)
///
/// Choosing Discard emits an effect to remove the recovery record and leaves the
/// clean disk document active.
#[test]
fn discard_recovery() {
    let mut state = EditorState::default();
    let path = PathBuf::from("/canonical/discard.md");
    open_doc(
        &mut state,
        "/canonical/discard.md",
        "Pristine disk text\n",
        1,
    );
    let base_id = sample_identity(19, 1000);
    let record_file = PathBuf::from("/recovery/discard.checkpoint");

    let discovery = RecoveryDiscovery {
        record_path: record_file.clone(),
        canonical_path: path,
        recovered_revision: BufferRevision::INITIAL.next().next(),
        base_disk_identity: base_id,
        current_disk_identity: Some(base_id),
        recovered_content: "Pristine disk text\nUnwanted crash draft\n".into(),
        disk_content: Some("Pristine disk text\n".into()),
    };

    reduce(&mut state, AppCommand::RecoveryFound(discovery));
    assert!(state.is_recovery_modal_active());

    // Discard recovery choice
    let effects = reduce(
        &mut state,
        AppCommand::RecoveryChoice(RecoveryChoice::Discard),
    );
    assert_eq!(effects, vec![Effect::DeleteRecoveryRecord(record_file)]);
    assert!(!state.is_recovery_modal_active());
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::RecoveryResolved(RecoveryResolution::Discarded))
    );
    assert!(
        state.document.is_clean(),
        "discarding recovery leaves document clean matching disk"
    );
}

/// Scenario: Restart never invents successful persistence (Normative Gherkin annex)
///
/// Given the buffer is dirty, and a save has started.
/// When the process terminates before save completion is verified.
/// Then restart shall determine disk fingerprint independently.
/// And recovery state shall not mark the unverified revision as saved.
#[test]
fn restart_never_invents_successful_persistence() {
    let mut state = EditorState::default();
    let path = PathBuf::from("/canonical/in_flight_crash.md");
    open_doc(
        &mut state,
        "/canonical/in_flight_crash.md",
        "Base text\n",
        1,
    );
    let base_disk_id = sample_identity(10, 1000);
    let unverified_revision = BufferRevision::INITIAL.next().next().next();

    let discovery = RecoveryDiscovery {
        record_path: PathBuf::from("/recovery/in_flight.checkpoint"),
        canonical_path: path,
        recovered_revision: unverified_revision,
        base_disk_identity: base_disk_id,
        current_disk_identity: Some(base_disk_id),
        recovered_content: "Base text\nIn-flight unverified save data\n".into(),
        disk_content: Some("Base text\n".into()),
    };

    reduce(&mut state, AppCommand::RecoveryFound(discovery));
    let _ = reduce(
        &mut state,
        AppCommand::RecoveryChoice(RecoveryChoice::Recover),
    );

    // Assert: restart never marks the unverified revision as saved
    assert_eq!(state.document.revision(), unverified_revision);
    assert!(
        !state.document.is_clean(),
        "unverified revision must not be marked saved"
    );
    assert!(
        state.document.saved_revision() < unverified_revision,
        "saved_revision must strictly lag unverified revision"
    );
}

/// Incompatible schema diagnostic (F-015-STA-01)
///
/// When the recovery record has a schema version unsupported by this editor version,
/// the system preserves the record and emits a diagnostic without loading it blindly.
#[test]
fn incompatible_schema_diagnostic() {
    let mut state = EditorState::default();
    open_doc(&mut state, "/canonical/schema.md", "Base\n", 1);

    let path = PathBuf::from("/recovery/future_v99.checkpoint");
    let effects = reduce(
        &mut state,
        AppCommand::RecoverySchemaIncompatible {
            record_path: path.clone(),
            schema_version: 99,
            reason: "schema version unsupported".into(),
        },
    );

    assert_eq!(effects, [] as [Effect; 0]);
    assert!(!state.is_recovery_modal_active());
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::RecoveryDiagnostic {
            record_path: path,
            reason: "schema version 99: schema version unsupported".into(),
        })
    );
}

/// Agent mutation during recovery (F-015-STA-01)
///
/// While the recovery modal is active, mutating agent RPC requests are refused
/// with structured error code 1005 (`recovery modal active`).
#[test]
fn agent_mutation_during_recovery() {
    let mut state = EditorState::default();
    let path = PathBuf::from("/canonical/agent_block.md");
    open_doc(&mut state, "/canonical/agent_block.md", "Base\n", 1);
    let base_id = sample_identity(5, 1000);

    reduce(
        &mut state,
        AppCommand::RecoveryFound(RecoveryDiscovery {
            record_path: PathBuf::from("/recovery/rec.checkpoint"),
            canonical_path: path.clone(),
            recovered_revision: BufferRevision::INITIAL.next(),
            base_disk_identity: base_id,
            current_disk_identity: Some(base_id),
            recovered_content: "Base\nDraft\n".into(),
            disk_content: Some("Base\n".into()),
        }),
    );
    assert!(state.is_recovery_modal_active());

    // 1. Mutating RPC request fails with structured error code 1005
    let rev = state.document.revision();
    let rpc_effects = reduce(
        &mut state,
        AppCommand::Rpc(RpcEnvelope {
            client_id: ClientId("agent-1".into()),
            request_id: "req-rec-1".into(),
            request: RpcRequest::apply_tx(Transaction {
                id: TransactionId("tx-rec".into()),
                base_revision: rev,
                metadata: TransactionMetadata::default(),
                origin: MutationOrigin::Agent {
                    client_id: ClientId("agent-1".into()),
                },
                ops: vec![],
            }),
        }),
    );
    assert_eq!(state.last_outcome, Some(CoreOutcome::RecoveryModalActive));
    let [Effect::SendRpc {
        client_id,
        request_id,
        body,
    }] = rpc_effects.as_slice()
    else {
        panic!("expected SendRpc effect");
    };
    assert_eq!(client_id.0, "agent-1");
    assert_eq!(request_id, "req-rec-1");
    assert!(body.contains("\"code\":1005"), "body: {body}");

    // 2. Ingress gate rejects mutating source command
    let mut gate = IngressGate::default();
    let doc_k = state.document_key.unwrap();
    let path_k = state.path_key.clone().unwrap();
    let offer_res = gate.offer(
        &state,
        Box::new(AppCommand::SemanticEdit {
            target: SourceTarget {
                document_key: doc_k,
                path_key: path_k,
            },
            transaction: Transaction {
                id: TransactionId("tx-gated".into()),
                base_revision: rev,
                metadata: TransactionMetadata::default(),
                origin: MutationOrigin::Agent {
                    client_id: ClientId("agent-1".into()),
                },
                ops: vec![],
            },
            anchors: Vec::new(),
        }),
    );
    assert!(
        matches!(offer_res, Err(OfferError::ModalPolicyPending(_))),
        "ingress gate must refuse mutation during recovery modal"
    );
}

/// Keyboard routing resolves recovery modal (F-015-UBI-02)
///
/// Keyboard shortcuts 'r'/'R', 'd'/'D', 'v'/'V' route to recovery decisions.
#[test]
fn keyboard_routing_resolves_recovery() {
    let mut state = EditorState::default();
    let path = PathBuf::from("/canonical/keys.md");
    open_doc(&mut state, "/canonical/keys.md", "Base text\n", 1);
    let base_id = sample_identity(10, 1000);

    reduce(
        &mut state,
        AppCommand::RecoveryFound(RecoveryDiscovery {
            record_path: PathBuf::from("/recovery/k.checkpoint"),
            canonical_path: path,
            recovered_revision: BufferRevision::INITIAL.next(),
            base_disk_identity: base_id,
            current_disk_identity: Some(base_id),
            recovered_content: "Base text\nKey recovered\n".into(),
            disk_content: Some("Base text\n".into()),
        }),
    );
    assert!(state.is_recovery_modal_active());

    // Press 'r' to recover
    let _ = reduce(
        &mut state,
        AppCommand::Input(editxr_core::command::InputEvent::Key("r".into())),
    );
    assert!(!state.is_recovery_modal_active());
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::RecoveryResolved(
            RecoveryResolution::Recovered(BufferRevision::INITIAL.next())
        ))
    );
}
