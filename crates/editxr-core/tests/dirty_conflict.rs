//! Integration tests for F-014 Dirty File Conflict (P6 Filesystem, spec §16).
//!
//! Enforces:
//! - F-014-UBI-01: Canonical source, revision monotonicity, and single-writer invariants.
//! - F-014-UBI-02: User-visible state consistency with current buffer revision and workspace identity.
//! - F-014-EVT-01: When external change is verified while dirty, enter conflict modal.
//! - F-014-STA-01: While conflict modal is active, fail mutating agent requests with structured busy/conflict error (code 1005).
//! - F-014-UNW-01: If another disk change occurs during modal, refresh conflict metadata without discarding either version.
//! - Scenarios:
//!   - Overwrite disk
//!   - Reload discard local
//!   - Save as copy
//!   - Second external write during modal
//!   - Agent mutation during conflict
//!   - External write on dirty buffer
//!   - Dirty conflict outranks agent transaction

use std::path::{Path, PathBuf};

use editxr_core::command::{
    AppCommand, ConflictChoice, FsEvent, OpenLoaded, RpcEnvelope, RpcRequest, WorkerResult,
    WriteOutcome,
};
use editxr_core::effect::{Effect, WriteExpectation};
use editxr_core::ingress::{IngressGate, OfferError};
use editxr_core::reducer::reduce;
use editxr_core::state::{
    ConflictResolution, CoreOutcome, DiskIdentity, DocumentKey, EditorState, PathKey, SourceTarget,
};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRef, AnchorTable, BufferRevision, ClientId, DocumentRope,
    EditOp, LogicalPosition, MutationOrigin, Transaction, TransactionId, TransactionMetadata,
};

fn identity(tag: u8) -> DiskIdentity {
    DiskIdentity {
        len: u64::from(tag) * 10,
        modified: None,
        unix_ids: None,
        content_sha256: Some([tag; 32]),
    }
}

// traceability: F-014-UBI-02 - Keep explicitly dismisses the conflict without asserting that local dirty bytes match disk.
#[test]
fn conflict_keep_preserves_dirty_source_and_unverified_disk() {
    let mut state = EditorState::default();
    open_doc(&mut state, "/doc.md", "# source\n", 1);
    make_dirty_edit(&mut state, "local");
    state.path_verified = false;
    state.conflict_modal = Some(editxr_core::state::ConflictModal {
        local_revision: state.document.revision(),
        disk_identity: identity(2),
        path_key: state.path_key.clone().unwrap(),
    });
    let bytes = state.document.rope().to_bytes();
    let revision = state.document.revision();
    assert!(reduce(
        &mut state,
        AppCommand::Input(editxr_core::command::InputEvent::Key("k".into()))
    )
    .is_empty());
    assert!(state.conflict_modal.is_none());
    assert!(!state.path_verified);
    assert!(!state.document.is_clean());
    assert_eq!(state.document.rope().to_bytes(), bytes);
    assert_eq!(state.document.revision(), revision);
}

// traceability: F-014-UNW-01 - requesting Diff retains the modal and both version identities without writes or partial mutation.
#[test]
fn conflict_diff_keeps_modal_and_both_version_identities() {
    let mut state = EditorState::default();
    open_doc(&mut state, "/doc.md", "# source\n", 1);
    make_dirty_edit(&mut state, "local");
    state.path_verified = false;
    state.conflict_modal = Some(editxr_core::state::ConflictModal {
        local_revision: state.document.revision(),
        disk_identity: identity(2),
        path_key: state.path_key.clone().unwrap(),
    });
    let modal = state.conflict_modal.clone();
    let bytes = state.document.rope().to_bytes();
    let revision = state.document.revision();
    assert!(reduce(
        &mut state,
        AppCommand::Input(editxr_core::command::InputEvent::Key("d".into()))
    )
    .is_empty());
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::ConflictResolved(
            ConflictResolution::DiffViewed
        ))
    );
    assert_eq!(state.conflict_modal, modal);
    assert_eq!(state.document.rope().to_bytes(), bytes);
    assert_eq!(state.document.revision(), revision);
}

fn open_doc(state: &mut EditorState, path_str: &str, content: &str, disk_tag: u8) {
    let mut anchors = AnchorTable::new();
    let _ = anchors.insert_anchor(Anchor {
        id: AnchorId("heading_anchor".into()),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(0),
    });
    let loaded = OpenLoaded {
        document_key: DocumentKey {
            editor_instance_id: 42,
            open_generation: 1,
        },
        path_key: PathKey {
            canonical_path: PathBuf::from(path_str),
            path_generation: 1,
        },
        identity: identity(disk_tag),
        rope: DocumentRope::from_bytes(content.as_bytes()).unwrap(),
        anchors,
        read_only: false,
    };
    let effects = reduce(state, AppCommand::OpenInstalled(Box::new(loaded)));
    assert_eq!(effects, [] as [Effect; 0]);
    assert!(state.document.is_clean());
}

fn make_dirty_edit(state: &mut EditorState, text: &str) {
    let target = SourceTarget {
        document_key: state.document_key.unwrap(),
        path_key: state.path_key.clone().unwrap(),
    };
    let tx = Transaction {
        id: TransactionId("tx-dirty".into()),
        base_revision: state.document.revision(),
        metadata: TransactionMetadata::default(),
        origin: MutationOrigin::Agent {
            client_id: ClientId("test-agent".into()),
        },
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("heading_anchor".into()),
                affinity: Affinity::After,
            },
            text: text.into(),
        }],
    };
    let _ = reduce(
        state,
        AppCommand::SemanticEdit {
            target,
            transaction: tx,
            anchors: Vec::new(),
        },
    );
    assert!(!state.document.is_clean(), "buffer must be dirty");
}

/// Trigger an external modification and return the read effect arguments.
fn trigger_external_mod(
    state: &mut EditorState,
    path: &Path,
) -> (DocumentKey, PathKey, editxr_core::state::EffectId) {
    let effects = reduce(
        state,
        AppCommand::FileSystem(FsEvent::Modified(path.to_path_buf())),
    );
    let [Effect::ReadDiskIdentity {
        document_key,
        path_key,
        effect_id,
    }] = effects.as_slice()
    else {
        panic!("expected ReadDiskIdentity effect");
    };
    (*document_key, path_key.clone(), *effect_id)
}

/// Scenario: Overwrite disk (F-014-UBI-01, F-014-UBI-02, F-014-EVT-01)
///
/// When verified disk content changes on a dirty buffer, the editor enters `ConflictModal`.
/// Choosing Overwrite emits a `WriteFile` expecting the new disk identity, and upon write
/// verification, the buffer becomes clean.
#[test]
fn overwrite_disk() {
    let mut state = EditorState::default();
    let path = PathBuf::from("/canonical/overwrite.md");
    open_doc(&mut state, "/canonical/overwrite.md", "Base text\n", 1);
    let base_rev = state.document.revision();

    // Make local dirty edit
    make_dirty_edit(&mut state, "Local dirty line\n");
    let dirty_rev = state.document.revision();
    assert_ne!(dirty_rev, base_rev);
    assert!(!state.document.is_clean());

    // External process writes to disk
    let (doc_k, path_k, eff_id) = trigger_external_mod(&mut state, &path);
    let external_id = identity(2);

    let effects = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::DiskIdentityRead {
            document_key: doc_k,
            path_key: path_k,
            effect_id: eff_id,
            result: Ok(external_id),
        }),
    );

    // F-014-EVT-01: Editor enters conflict modal without emitting silent ReadFile
    assert_eq!(
        effects,
        [] as [Effect; 0],
        "dirty conflict must not emit ReadFile"
    );
    assert!(
        state.is_conflict_modal_active(),
        "conflict modal must be active"
    );
    let modal = state.conflict_modal.as_ref().unwrap();
    assert_eq!(modal.local_revision, dirty_rev);
    assert_eq!(modal.disk_identity, external_id);
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::ConflictDetected {
            local_revision: dirty_rev,
            disk_identity: external_id,
        })
    );

    // User chooses: Overwrite disk (O)
    let resolve_effects = reduce(
        &mut state,
        AppCommand::ConflictChoice(ConflictChoice::Overwrite),
    );
    assert!(
        !state.is_conflict_modal_active(),
        "conflict modal closed upon choice"
    );
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::ConflictResolved(ConflictResolution::Overwrite))
    );

    let [Effect::WriteFile {
        document_key,
        path_key,
        effect_id,
        snapshot_revision,
        expected,
        snapshot,
    }] = resolve_effects.as_slice()
    else {
        panic!("expected WriteFile effect for Overwrite");
    };

    assert_eq!(*snapshot_revision, dirty_rev);
    assert_eq!(*expected, WriteExpectation::Existing(external_id));
    assert!(String::from_utf8(snapshot.to_bytes())
        .unwrap()
        .contains("Local dirty line"));

    // Safe-save worker completes verified write
    let final_id = identity(3);
    let finish_effects = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::FileWritten {
            document_key: *document_key,
            path_key: path_key.clone(),
            effect_id: *effect_id,
            snapshot_revision: *snapshot_revision,
            outcome: WriteOutcome::VerifiedWritten(final_id),
        }),
    );
    assert_eq!(finish_effects, [] as [Effect; 0]);
    assert!(
        state.document.is_clean(),
        "document must be clean after verified overwrite"
    );
    assert_eq!(state.disk_identity, Some(final_id));
    assert_eq!(state.last_outcome, Some(CoreOutcome::Saved(dirty_rev)));
}

/// Scenario: Reload discard local (F-014-UBI-01, F-014-UBI-02)
///
/// When user chooses Reload, local dirty buffer is discarded and replaced with disk content.
/// Document revision advances monotonically and buffer becomes clean.
#[test]
fn reload_discard_local() {
    let mut state = EditorState::default();
    let path = PathBuf::from("/canonical/reload.md");
    open_doc(&mut state, "/canonical/reload.md", "Original\n", 1);
    make_dirty_edit(&mut state, "Local unsaved edits\n");
    let dirty_rev = state.document.revision();

    // External change detected
    let (doc_k, path_k, eff_id) = trigger_external_mod(&mut state, &path);
    let disk_id = identity(4);
    let _ = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::DiskIdentityRead {
            document_key: doc_k,
            path_key: path_k,
            effect_id: eff_id,
            result: Ok(disk_id),
        }),
    );
    assert!(state.is_conflict_modal_active());

    // User chooses: Reload discard local (R)
    let effects = reduce(
        &mut state,
        AppCommand::ConflictChoice(ConflictChoice::Reload),
    );
    assert!(!state.is_conflict_modal_active());
    assert_eq!(effects, vec![Effect::ReadFile(path.clone())]);
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::ConflictResolved(ConflictResolution::Reload))
    );

    // Worker returns disk content
    let finish_effects = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::FileRead {
            path,
            result: Ok("Updated content from external writer\n".into()),
        }),
    );
    assert_eq!(finish_effects, [] as [Effect; 0]);
    assert!(state.document.is_clean(), "reloaded document must be clean");
    assert_eq!(
        String::from_utf8(state.document.rope().to_bytes()).unwrap(),
        "Updated content from external writer\n"
    );
    assert!(
        state.document.revision() > dirty_rev,
        "revision must advance monotonically"
    );
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::Reloaded(state.document.revision()))
    );
}

/// Scenario: Save as copy (F-014-UBI-01, F-014-UBI-02)
///
/// When user chooses Save as copy, local dirty buffer is written to an alternate path,
/// preserving disk and local contents.
#[test]
fn save_as_copy() {
    let mut state = EditorState::default();
    let path = PathBuf::from("/canonical/original.md");
    open_doc(&mut state, "/canonical/original.md", "Base text\n", 1);
    make_dirty_edit(&mut state, "Dirty text\n");

    let (doc_k, path_k, eff_id) = trigger_external_mod(&mut state, &path);
    let _ = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::DiskIdentityRead {
            document_key: doc_k,
            path_key: path_k,
            effect_id: eff_id,
            result: Ok(identity(5)),
        }),
    );
    assert!(state.is_conflict_modal_active());

    let copy_path = PathBuf::from("/canonical/original.copy.md");
    let effects = reduce(
        &mut state,
        AppCommand::ConflictChoice(ConflictChoice::SaveAsCopy(copy_path.clone())),
    );
    assert!(!state.is_conflict_modal_active());

    let [Effect::WriteCopy {
        copy_path: target_path,
        snapshot,
    }] = effects.as_slice()
    else {
        panic!("expected WriteCopy effect");
    };
    assert_eq!(target_path, &copy_path);
    assert!(String::from_utf8(snapshot.to_bytes())
        .unwrap()
        .contains("Dirty text"));
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::ConflictResolved(
            ConflictResolution::SaveAsCopy(copy_path)
        ))
    );
}

/// Scenario: Second external write during modal (F-014-UNW-01)
///
/// If another disk change occurs during modal, the system refreshes conflict metadata
/// without discarding either version.
#[test]
fn second_external_write_during_modal() {
    let mut state = EditorState::default();
    let path = PathBuf::from("/canonical/second_write.md");
    open_doc(
        &mut state,
        "/canonical/second_write.md",
        "Base content\n",
        1,
    );
    make_dirty_edit(&mut state, "Local unsaved edits\n");
    let dirty_rev = state.document.revision();

    // First external write
    let (doc_k, path_k, eff_id) = trigger_external_mod(&mut state, &path);
    let first_external = identity(10);
    let _ = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::DiskIdentityRead {
            document_key: doc_k,
            path_key: path_k,
            effect_id: eff_id,
            result: Ok(first_external),
        }),
    );
    assert!(state.is_conflict_modal_active());
    assert_eq!(
        state.conflict_modal.as_ref().unwrap().disk_identity,
        first_external
    );

    // Second external write arrives while modal is active
    let (doc_k_2, path_k_2, eff_id_2) = trigger_external_mod(&mut state, &path);
    let second_external = identity(20);

    let effects2 = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::DiskIdentityRead {
            document_key: doc_k_2,
            path_key: path_k_2,
            effect_id: eff_id_2,
            result: Ok(second_external),
        }),
    );
    assert_eq!(effects2, [] as [Effect; 0]);

    // F-014-UNW-01: Metadata is refreshed with second identity
    assert!(state.is_conflict_modal_active());
    let modal = state.conflict_modal.as_ref().unwrap();
    assert_eq!(
        modal.disk_identity, second_external,
        "conflict metadata must refresh to newest identity"
    );

    // Local dirty buffer content and revision must NOT be discarded
    assert_eq!(
        state.document.revision(),
        dirty_rev,
        "local revision must be untouched"
    );
    assert!(
        String::from_utf8(state.document.rope().to_bytes())
            .unwrap()
            .contains("Local unsaved edits"),
        "local buffer content must not be discarded"
    );
}

/// One agent `SemanticEdit` carrying no operations, for the refusal paths in
/// `agent_mutation_during_conflict`.
///
/// Extracted rather than inlined twice: adding the `anchors` field to
/// `AppCommand::SemanticEdit` (editxr #108 B2) pushed that test to 101 lines,
/// and `clippy::too_many_lines` is a hard error here at 100 under
/// `-D warnings`. Extracting is the fix the limit is asking for; an
/// `#[allow]` would have silenced the only thing measuring the duplication.
fn agent_edit(
    document_key: DocumentKey,
    path_key: PathKey,
    transaction_id: &str,
    client: &str,
    base_revision: BufferRevision,
) -> AppCommand {
    AppCommand::SemanticEdit {
        target: SourceTarget {
            document_key,
            path_key,
        },
        transaction: Transaction {
            id: TransactionId(transaction_id.into()),
            base_revision,
            metadata: TransactionMetadata::default(),
            origin: MutationOrigin::Agent {
                client_id: ClientId(client.into()),
            },
            ops: vec![],
        },
        anchors: Vec::new(),
    }
}

/// Scenario: Agent mutation during conflict (F-014-STA-01)
///
/// While the conflict modal is active, the system fails mutating agent requests with a
/// structured busy/conflict error (code 1005 `CONFLICT_MODAL_ACTIVE`).
#[test]
fn agent_mutation_during_conflict() {
    let mut state = EditorState::default();
    let path = PathBuf::from("/canonical/agent_block.md");
    open_doc(&mut state, "/canonical/agent_block.md", "Base\n", 1);
    make_dirty_edit(&mut state, "Dirty text\n");

    let (doc_k, path_k, eff_id) = trigger_external_mod(&mut state, &path);
    let _ = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::DiskIdentityRead {
            document_key: doc_k,
            path_key: path_k.clone(),
            effect_id: eff_id,
            result: Ok(identity(30)),
        }),
    );
    assert!(state.is_conflict_modal_active());

    // 1. Mutating RPC request fails with structured error code 1005
    let rpc_rev = state.document.revision();
    let rpc_effects = reduce(
        &mut state,
        AppCommand::Rpc(RpcEnvelope {
            client_id: ClientId("agent-client".into()),
            request_id: "req-100".into(),
            request: RpcRequest::apply_tx(Transaction {
                id: TransactionId("tx-rpc".into()),
                base_revision: rpc_rev,
                metadata: TransactionMetadata::default(),
                origin: MutationOrigin::Agent {
                    client_id: ClientId("agent-client".into()),
                },
                ops: vec![],
            }),
        }),
    );
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::ConflictModalActive),
        "outcome must record ConflictModalActive"
    );
    let [Effect::SendRpc {
        client_id,
        request_id,
        body,
    }] = rpc_effects.as_slice()
    else {
        panic!("expected SendRpc effect");
    };
    assert_eq!(client_id.0, "agent-client");
    assert_eq!(request_id, "req-100");
    assert!(
        body.contains("\"code\":1005"),
        "must return structured error 1005 (CONFLICT_MODAL_ACTIVE): {body}"
    );

    // 2. Direct semantic edit rejected
    let direct_rev = state.document.revision();
    let direct_effects = reduce(
        &mut state,
        agent_edit(
            doc_k,
            path_k.clone(),
            "direct-tx",
            "direct-agent",
            direct_rev,
        ),
    );
    assert_eq!(direct_effects, [] as [Effect; 0]);
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::ConflictModalActive),
        "semantic edit must be rejected with ConflictModalActive"
    );

    // 3. Ingress gate rejects mutating source command
    let mut gate = IngressGate::default();
    let offer_res = gate.offer(
        &state,
        Box::new(agent_edit(
            doc_k,
            path_k,
            "gated-tx",
            "gated-agent",
            state.document.revision(),
        )),
    );
    assert!(
        matches!(offer_res, Err(OfferError::ModalPolicyPending(_))),
        "ingress gate must refuse mutation during conflict modal"
    );
}

/// Scenario: External write on dirty buffer (F-014-EVT-01)
///
/// Normative acceptance fixture matching `spec/gherkin/annex/dirty-external-conflict.feature`.
#[test]
fn external_write_on_dirty_buffer() {
    let mut state = EditorState::default();
    let path = PathBuf::from("specs/auth.md");
    open_doc(&mut state, "specs/auth.md", "# Authentication\n", 1);
    let base_rev = state.document.revision();

    // And revision does not equal saved_revision
    make_dirty_edit(&mut state, "Unsaved local modification\n");
    assert_ne!(state.document.revision(), state.document.saved_revision());

    // When verified disk content changes
    let (doc_k, path_k, eff_id) = trigger_external_mod(&mut state, &path);
    let _ = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::DiskIdentityRead {
            document_key: doc_k,
            path_key: path_k,
            effect_id: eff_id,
            result: Ok(identity(42)),
        }),
    );

    // Then the editor shall enter ConflictModal
    assert!(
        state.is_conflict_modal_active(),
        "editor must enter ConflictModal"
    );

    // And local buffer content shall remain unchanged
    let bytes = state.document.rope().to_bytes();
    assert!(
        String::from_utf8(bytes)
            .unwrap()
            .contains("Unsaved local modification"),
        "local buffer content shall remain unchanged"
    );

    // And mutating RPC commands shall return a conflict/busy error
    let rpc_effects = reduce(
        &mut state,
        AppCommand::Rpc(RpcEnvelope {
            client_id: ClientId("c1".into()),
            request_id: "r1".into(),
            request: RpcRequest::apply_tx(Transaction {
                id: TransactionId("tx".into()),
                base_revision: base_rev,
                metadata: TransactionMetadata::default(),
                origin: MutationOrigin::Agent {
                    client_id: ClientId("c1".into()),
                },
                ops: vec![],
            }),
        }),
    );
    let [Effect::SendRpc { body, .. }] = rpc_effects.as_slice() else {
        panic!("expected SendRpc effect");
    };
    assert!(
        body.contains("\"code\":1005"),
        "mutating RPC command must return code 1005 conflict error"
    );
}

/// Scenario: Dirty conflict outranks agent transaction (F-014-UBI-01, F-014-STA-01)
///
/// Normative acceptance fixture matching `spec/gherkin/annex/external-write-and-stale-agent-mutation.feature`.
#[test]
fn dirty_conflict_outranks_agent_transaction() {
    let mut state = EditorState::default();
    let path = PathBuf::from("specs/auth.md");
    open_doc(&mut state, "specs/auth.md", "# Target Spec\n", 1);

    // Given the user has unsaved edits
    make_dirty_edit(&mut state, "Unsaved edits\n");
    let current_rev = state.document.revision();

    // And an external process changes the file on disk
    let (doc_k, path_k, eff_id) = trigger_external_mod(&mut state, &path);

    // And the editor enters ConflictModal
    let _ = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::DiskIdentityRead {
            document_key: doc_k,
            path_key: path_k.clone(),
            effect_id: eff_id,
            result: Ok(identity(99)),
        }),
    );
    assert!(state.is_conflict_modal_active());

    // When an agent submits a valid-looking mutation against the current in-memory revision
    let tx = Transaction {
        id: TransactionId("agent-mutation".into()),
        base_revision: current_rev, // perfectly valid against in-memory revision
        metadata: TransactionMetadata::default(),
        origin: MutationOrigin::Agent {
            client_id: ClientId("agent".into()),
        },
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("heading_anchor".into()),
                affinity: Affinity::After,
            },
            text: "Agent proposal\n".into(),
        }],
    };
    let effects = reduce(
        &mut state,
        AppCommand::SemanticEdit {
            target: SourceTarget {
                document_key: doc_k,
                path_key: path_k,
            },
            transaction: tx,
            anchors: Vec::new(),
        },
    );

    // Then the agent mutation shall be rejected while conflict resolution is active
    assert_eq!(effects, [] as [Effect; 0]);
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::ConflictModalActive),
        "agent mutation shall be rejected while conflict resolution is active"
    );

    // And neither local nor disk content shall be overwritten
    assert_eq!(
        state.document.revision(),
        current_rev,
        "revision must not advance"
    );
    assert_eq!(
        state.conflict_modal.as_ref().unwrap().disk_identity,
        identity(99),
        "disk identity in modal remains preserved"
    );
}

/// Spec §16 Contract: Read-only inspection remains possible while `ConflictModal` is active.
#[test]
fn read_only_inspection_allowed_during_conflict() {
    let mut state = EditorState::default();
    let path = PathBuf::from("/canonical/inspect.md");
    open_doc(&mut state, "/canonical/inspect.md", "Inspect text\n", 1);
    make_dirty_edit(&mut state, "Dirty text\n");

    let (doc_k, path_k, eff_id) = trigger_external_mod(&mut state, &path);
    let _ = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::DiskIdentityRead {
            document_key: doc_k,
            path_key: path_k,
            effect_id: eff_id,
            result: Ok(identity(50)),
        }),
    );
    assert!(state.is_conflict_modal_active());

    // Read-only inspection via EditorInfo succeeds
    let effects = reduce(
        &mut state,
        AppCommand::Rpc(RpcEnvelope {
            client_id: ClientId("reader".into()),
            request_id: "info-1".into(),
            request: RpcRequest::EditorInfo,
        }),
    );
    let [Effect::SendRpc { body, .. }] = effects.as_slice() else {
        panic!("expected SendRpc for EditorInfo");
    };
    assert!(
        body.contains("\"revision\":"),
        "EditorInfo must return revision info"
    );
}

/// Spec §16 Contract: Keyboard navigation / shortcut routing for O/R/S/Esc.
#[test]
fn keyboard_routing_resolves_conflict() {
    let mut state = EditorState::default();
    let path = PathBuf::from("/canonical/keyboard.md");
    open_doc(&mut state, "/canonical/keyboard.md", "Keyboard doc\n", 1);
    make_dirty_edit(&mut state, "Dirty keyboard\n");

    let (doc_k, path_k, eff_id) = trigger_external_mod(&mut state, &path);
    let _ = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::DiskIdentityRead {
            document_key: doc_k,
            path_key: path_k,
            effect_id: eff_id,
            result: Ok(identity(60)),
        }),
    );
    assert!(state.is_conflict_modal_active());

    // Pressing 'r' triggers Reload
    let effects = reduce(
        &mut state,
        AppCommand::Input(editxr_core::command::InputEvent::Key("r".into())),
    );
    assert!(!state.is_conflict_modal_active());
    assert_eq!(effects, vec![Effect::ReadFile(path)]);
}
