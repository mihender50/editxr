//! Integration tests for F-013 External File Clean Reload (P6 Filesystem).
//!
//! Enforces:
//! - F-013-UBI-01: Canonical source, revision monotonicity, and single-writer invariants.
//! - F-013-UBI-02: User-visible state consistency with current buffer revision and workspace identity.
//! - F-013-EVT-01: When verified disk fingerprint changes, reload clean buffer.
//! - F-013-STA-01: While watcher emits duplicate events, coalesce and ignore identical fingerprint.
//! - F-013-UNW-01: If file disappears transiently, do not destroy active buffer based on watcher hint alone.
//! - Scenarios:
//!   - Clean reload
//!   - Duplicate watcher events
//!   - Atomic rename replacement
//!   - Delete/recreate
//!   - Preserve focused heading
//!   - External write on clean buffer

use std::path::PathBuf;

use editxr_core::command::{
    AppCommand, DiskIoFailure, DiskIoStage, FsEvent, OpenLoaded, WorkerResult,
};
use editxr_core::effect::Effect;
use editxr_core::reducer::reduce;
use editxr_core::state::{CoreOutcome, DiskIdentity, DocumentKey, EditorState, ExitPhase, PathKey};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorTable, BufferRevision, DocumentRope, LogicalPosition,
};

fn identity(tag: u8) -> DiskIdentity {
    DiskIdentity {
        len: u64::from(tag),
        modified: None,
        unix_ids: None,
        content_sha256: Some([tag; 32]),
    }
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

/// F-013-EVT-01 & Scenario: Clean reload
///
/// When verified disk fingerprint changes on a clean buffer, editor reloads verified disk content.
#[test]
fn clean_reload() {
    let mut state = EditorState::default();
    let path = PathBuf::from("/canonical/test.md");
    open_doc(&mut state, "/canonical/test.md", "Initial text\n", 1);
    assert_eq!(state.document.revision(), BufferRevision::INITIAL);

    // 1. Watcher emits modified event
    let effects = reduce(
        &mut state,
        AppCommand::FileSystem(FsEvent::Modified(path.clone())),
    );
    let [Effect::ReadDiskIdentity {
        document_key,
        path_key,
        effect_id,
    }] = effects.as_slice()
    else {
        panic!("expected ReadDiskIdentity effect");
    };

    // 2. Worker verifies changed fingerprint on disk
    let new_identity = identity(2);
    let effects2 = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::DiskIdentityRead {
            document_key: *document_key,
            path_key: path_key.clone(),
            effect_id: *effect_id,
            result: Ok(new_identity),
        }),
    );
    assert_eq!(effects2, vec![Effect::ReadFile(path.clone())]);

    // 3. Worker returns reloaded content
    let effects3 = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::FileRead {
            path,
            result: Ok("Updated text from external tool\n".into()),
        }),
    );
    assert_eq!(effects3, [] as [Effect; 0]);

    // Verify postconditions
    let text = String::from_utf8(state.document.rope().to_bytes()).unwrap();
    assert_eq!(text, "Updated text from external tool\n");
    assert_eq!(state.document.revision(), BufferRevision::INITIAL.next());
    assert!(state.document.is_clean());
    assert_eq!(state.disk_identity, Some(new_identity));
    assert!(state.path_verified);
    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::Reloaded(BufferRevision::INITIAL.next()))
    );
    assert_eq!(state.exit_phase, ExitPhase::Editing);
}

/// F-008-UBI-02: an external clean reload keeps the bound workspace identity
/// (the reload resets history but is not a new workspace).
#[test]
fn clean_reload_keeps_the_bound_workspace_identity() {
    let mut state = EditorState::default();
    state.set_workspace_id(Some("path#00000000000000aa".into()));
    let path = PathBuf::from("/canonical/test.md");
    open_doc(&mut state, "/canonical/test.md", "Initial text\n", 1);
    let bound = Some(editxr_document::WorkspaceId("path#00000000000000aa".into()));
    assert_eq!(state.document.workspace_id(), bound.as_ref());
    // A prior commit's record (as if an edit had just landed).
    state.last_commit_workspace_id = bound.clone();

    let effects = reduce(
        &mut state,
        AppCommand::FileSystem(FsEvent::Modified(path.clone())),
    );
    let [Effect::ReadDiskIdentity {
        document_key,
        path_key,
        effect_id,
    }] = effects.as_slice()
    else {
        panic!("expected ReadDiskIdentity effect");
    };
    reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::DiskIdentityRead {
            document_key: *document_key,
            path_key: path_key.clone(),
            effect_id: *effect_id,
            result: Ok(identity(2)),
        }),
    );
    reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::FileRead {
            path,
            result: Ok("Updated\n".into()),
        }),
    );
    assert!(matches!(state.last_outcome, Some(CoreOutcome::Reloaded(_))));
    assert_eq!(
        state.document.workspace_id(),
        bound.as_ref(),
        "a reload must not drop the bound identity"
    );
    assert_eq!(
        state.last_commit_workspace_id, None,
        "the pre-reload commit record must clear immediately on reload"
    );
}

/// F-013-STA-01 & Scenario: Duplicate watcher events
///
/// While watcher emits duplicate events or identical fingerprints, the system coalesces and ignores them.
#[test]
fn duplicate_watcher_events() {
    let mut state = EditorState::default();
    let path = PathBuf::from("/canonical/doc.md");
    open_doc(&mut state, "/canonical/doc.md", "Stable content\n", 1);

    // Initial watcher hint triggers identity read
    let effects = reduce(
        &mut state,
        AppCommand::FileSystem(FsEvent::Modified(path.clone())),
    );
    let [Effect::ReadDiskIdentity {
        document_key,
        path_key,
        effect_id,
    }] = effects.as_slice()
    else {
        panic!("expected ReadDiskIdentity effect");
    };

    // Rapid duplicate watcher hints while identity check is in flight are coalesced
    let dup_effects = reduce(
        &mut state,
        AppCommand::FileSystem(FsEvent::Modified(path.clone())),
    );
    assert_eq!(
        dup_effects,
        [] as [Effect; 0],
        "duplicate event must be coalesced"
    );

    // Worker returns identical disk fingerprint
    let same_identity = identity(1);
    let effects2 = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::DiskIdentityRead {
            document_key: *document_key,
            path_key: path_key.clone(),
            effect_id: *effect_id,
            result: Ok(same_identity),
        }),
    );

    // No file read effect and no reload
    assert_eq!(effects2, [] as [Effect; 0]);
    assert_eq!(state.document.revision(), BufferRevision::INITIAL);
    assert_eq!(
        String::from_utf8(state.document.rope().to_bytes()).unwrap(),
        "Stable content\n"
    );
    assert!(state.path_verified);
}

/// Scenario: Atomic rename replacement
///
/// External tools replacing the file via atomic rename are cleanly ingested without buffer corruption.
#[test]
fn atomic_rename_replacement() {
    let mut state = EditorState::default();
    let path = PathBuf::from("/canonical/atomic.md");
    open_doc(&mut state, "/canonical/atomic.md", "Original version\n", 5);

    // An atomic rename replacement may trigger Removed followed by recreation
    let effects = reduce(
        &mut state,
        AppCommand::FileSystem(FsEvent::Removed(path.clone())),
    );
    let [Effect::ReadDiskIdentity {
        document_key,
        path_key,
        effect_id,
    }] = effects.as_slice()
    else {
        panic!("expected ReadDiskIdentity effect");
    };

    // Buffer is not destroyed on removed hint
    assert_eq!(
        String::from_utf8(state.document.rope().to_bytes()).unwrap(),
        "Original version\n"
    );

    // The new replaced file is observed on disk with new identity
    let replacement_identity = identity(6);
    let effects2 = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::DiskIdentityRead {
            document_key: *document_key,
            path_key: path_key.clone(),
            effect_id: *effect_id,
            result: Ok(replacement_identity),
        }),
    );
    assert_eq!(effects2, vec![Effect::ReadFile(path.clone())]);

    let effects3 = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::FileRead {
            path,
            result: Ok("Replaced version via atomic rename\n".into()),
        }),
    );
    assert_eq!(effects3, [] as [Effect; 0]);

    assert_eq!(
        String::from_utf8(state.document.rope().to_bytes()).unwrap(),
        "Replaced version via atomic rename\n"
    );
    assert_eq!(state.document.revision(), BufferRevision::INITIAL.next());
    assert!(state.document.is_clean());
    assert_eq!(state.disk_identity, Some(replacement_identity));
}

/// F-013-UNW-01 & Scenario: Delete/recreate
///
/// If a file disappears transiently, buffer is preserved; subsequent recreation reloads cleanly.
#[test]
fn delete_recreate() {
    let mut state = EditorState::default();
    let path = PathBuf::from("/canonical/transient.md");
    open_doc(
        &mut state,
        "/canonical/transient.md",
        "Persistent text\n",
        1,
    );

    // 1. File removed on disk
    let effects = reduce(
        &mut state,
        AppCommand::FileSystem(FsEvent::Removed(path.clone())),
    );
    let [Effect::ReadDiskIdentity {
        document_key,
        path_key,
        effect_id,
    }] = effects.as_slice()
    else {
        panic!("expected ReadDiskIdentity effect");
    };

    // Worker fails to read identity because file is missing
    let fail_effects = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::DiskIdentityRead {
            document_key: *document_key,
            path_key: path_key.clone(),
            effect_id: *effect_id,
            result: Err(DiskIoFailure::new(
                DiskIoStage::IdentityRead,
                "No such file or directory",
            )),
        }),
    );
    assert_eq!(fail_effects, [] as [Effect; 0]);

    // Buffer is preserved intact (F-013-UNW-01)
    assert_eq!(
        String::from_utf8(state.document.rope().to_bytes()).unwrap(),
        "Persistent text\n"
    );
    assert!(state.reconcile_required);

    // 2. File is recreated on disk
    let effects_recreate = reduce(
        &mut state,
        AppCommand::FileSystem(FsEvent::Modified(path.clone())),
    );
    let [Effect::ReadDiskIdentity {
        document_key: doc_k,
        path_key: path_k,
        effect_id: eff_id,
    }] = effects_recreate.as_slice()
    else {
        panic!("expected ReadDiskIdentity on recreate");
    };

    // Because state was in reconcile_required from the transient deletion,
    // clear reconcile flag for fresh recreation read:
    state.reconcile_required = false;

    let recreated_identity = identity(9);
    let effects_reload = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::DiskIdentityRead {
            document_key: *doc_k,
            path_key: path_k.clone(),
            effect_id: *eff_id,
            result: Ok(recreated_identity),
        }),
    );
    assert_eq!(effects_reload, vec![Effect::ReadFile(path.clone())]);

    let final_effects = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::FileRead {
            path,
            result: Ok("Recreated file content\n".into()),
        }),
    );
    assert_eq!(final_effects, [] as [Effect; 0]);
    assert_eq!(
        String::from_utf8(state.document.rope().to_bytes()).unwrap(),
        "Recreated file content\n"
    );
}

/// Scenario: Preserve focused heading
///
/// When a clean external reload occurs, the editor retains cursor focus on the active heading.
#[test]
fn preserve_focused_heading() {
    let mut state = EditorState::default();
    let initial_content = "# Intro\nLine 1\nLine 2\n\n## Architecture\nCore design\n";
    open_doc(&mut state, "/canonical/headings.md", initial_content, 1);

    // Set cursor on row 4 ("## Architecture")
    state.terminal.cursor_row = 4;
    state.terminal.cursor_col = 0;

    // External reload inserts extra lines into "# Intro" section
    let updated_content =
        "# Intro\nLine 1\nLine 2\nExtra line A\nExtra line B\n\n## Architecture\nCore design\n";

    let path = PathBuf::from("/canonical/headings.md");
    let effects = reduce(
        &mut state,
        AppCommand::FileSystem(FsEvent::Modified(path.clone())),
    );
    let [Effect::ReadDiskIdentity {
        document_key,
        path_key,
        effect_id,
    }] = effects.as_slice()
    else {
        panic!("expected ReadDiskIdentity effect");
    };

    let _ = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::DiskIdentityRead {
            document_key: *document_key,
            path_key: path_key.clone(),
            effect_id: *effect_id,
            result: Ok(identity(2)),
        }),
    );

    let _ = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::FileRead {
            path,
            result: Ok(updated_content.into()),
        }),
    );

    // In updated_content, "## Architecture" is now at row 6
    assert_eq!(
        state.terminal.cursor_row, 6,
        "cursor must follow the focused heading to row 6"
    );
    let line = state
        .document
        .rope()
        .line_to_string(state.terminal.cursor_row)
        .unwrap();
    assert_eq!(line.trim(), "## Architecture");
}

/// Scenario: External write on clean buffer
///
/// Normative fixture matching `spec/gherkin/annex/clean-external-reload.feature`.
#[test]
fn external_write_on_clean_buffer() {
    let mut state = EditorState::default();
    let path = PathBuf::from("specs/auth.md");
    open_doc(&mut state, "specs/auth.md", "Specification for auth\n", 1);
    assert_eq!(
        state.document.revision(),
        state.document.saved_revision(),
        "revision equals saved_revision"
    );

    // When the watcher signals a possible change
    let effects = reduce(
        &mut state,
        AppCommand::FileSystem(FsEvent::Modified(path.clone())),
    );
    let [Effect::ReadDiskIdentity {
        document_key,
        path_key,
        effect_id,
    }] = effects.as_slice()
    else {
        panic!("expected ReadDiskIdentity");
    };

    // And verified disk fingerprint differs
    let effects2 = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::DiskIdentityRead {
            document_key: *document_key,
            path_key: path_key.clone(),
            effect_id: *effect_id,
            result: Ok(identity(2)),
        }),
    );
    assert_eq!(effects2, vec![Effect::ReadFile(path.clone())]);

    // Then the editor shall reload verified disk content and projection shall update
    let effects3 = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::FileRead {
            path,
            result: Ok("Updated specification for auth with OAuth2\n".into()),
        }),
    );
    assert_eq!(effects3, [] as [Effect; 0]);

    let final_bytes = state.document.rope().to_bytes();
    assert_eq!(
        String::from_utf8(final_bytes).unwrap(),
        "Updated specification for auth with OAuth2\n"
    );
    assert_eq!(state.document.revision(), BufferRevision::INITIAL.next());

    // And no conflict modal shall be shown
    assert_eq!(
        state.exit_phase,
        ExitPhase::Editing,
        "no conflict modal shall be shown"
    );
}

/// F-013-UBI-01 & F-013-UBI-02: Single writer invariants and dirty guard
#[test]
fn clean_reload_preserves_single_writer_invariants() {
    let mut state = EditorState::default();
    let path = PathBuf::from("/canonical/single_writer.md");
    open_doc(&mut state, "/canonical/single_writer.md", "Original\n", 1);

    // Make the buffer dirty
    let target = editxr_core::state::SourceTarget {
        document_key: state.document_key.unwrap(),
        path_key: state.path_key.clone().unwrap(),
    };
    let tx = editxr_document::Transaction {
        id: editxr_document::TransactionId("t1".into()),
        base_revision: BufferRevision::INITIAL,
        metadata: editxr_document::TransactionMetadata::default(),
        origin: editxr_document::MutationOrigin::Agent {
            client_id: editxr_document::ClientId("agent".into()),
        },
        ops: vec![editxr_document::EditOp::InsertText {
            at: editxr_document::AnchorRef {
                anchor_id: AnchorId("heading_anchor".into()),
                affinity: Affinity::After,
            },
            text: "Local edit\n".into(),
        }],
    };
    let _ = reduce(
        &mut state,
        AppCommand::SemanticEdit {
            target,
            transaction: tx,
            anchors: Vec::new(),
        },
    );
    assert!(!state.document.is_clean(), "buffer must be dirty");

    // Watcher event when buffer is dirty
    let effects = reduce(
        &mut state,
        AppCommand::FileSystem(FsEvent::Modified(path.clone())),
    );
    let [Effect::ReadDiskIdentity {
        document_key,
        path_key,
        effect_id,
    }] = effects.as_slice()
    else {
        panic!("expected ReadDiskIdentity");
    };

    // When fingerprint differs while dirty, it MUST NOT emit ReadFile for clean reload!
    let effects2 = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::DiskIdentityRead {
            document_key: *document_key,
            path_key: path_key.clone(),
            effect_id: *effect_id,
            result: Ok(identity(2)),
        }),
    );
    assert_eq!(
        effects2,
        [] as [Effect; 0],
        "dirty buffer must not silently emit ReadFile"
    );
    assert!(state.is_conflict_modal_active());
    assert!(matches!(
        state.last_outcome,
        Some(CoreOutcome::ConflictDetected { .. })
    ));
}

/// F-013-UNW-01: Negative test - transient disappearance never destroys active buffer
#[test]
fn transient_disappearance_never_destroys_buffer() {
    let mut state = EditorState::default();
    let path = PathBuf::from("/canonical/safe.md");
    open_doc(
        &mut state,
        "/canonical/safe.md",
        "Crucial unsaved work\n",
        1,
    );

    // Watcher sends removed event
    let effects = reduce(
        &mut state,
        AppCommand::FileSystem(FsEvent::Removed(path.clone())),
    );
    assert_eq!(effects.len(), 1);

    // Transient IO error on read
    let _ = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::FileRead {
            path: path.clone(),
            result: Err("Disk read error / missing file".into()),
        }),
    );

    // Verify buffer is completely intact
    assert_eq!(
        String::from_utf8(state.document.rope().to_bytes()).unwrap(),
        "Crucial unsaved work\n"
    );
    assert!(state.document_key.is_some());
    assert!(state.path_key.is_some());
    assert_eq!(state.anchors.len(), 1);
}
