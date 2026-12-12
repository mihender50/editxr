//! Tests for F-044 External Rename / Delete.

use editxr_core::command::{AppCommand, DiskIoFailure, DiskIoStage, InputEvent, WorkerResult};
use editxr_core::reducer::reduce;
use editxr_core::state::{CoreOutcome, DiskIdentity, DocumentKey, EditorState, EffectId, PathKey};
use editxr_document::{Anchor, AnchorId, DocumentRope, DocumentState, LogicalPosition};
use std::path::PathBuf;

fn make_test_state(path_str: &str, content: &str) -> EditorState {
    let mut state = EditorState {
        editor_instance_id: Some(1),
        last_open_generation: 1,
        last_path_generation: 1,
        document_key: Some(DocumentKey {
            editor_instance_id: 1,
            open_generation: 1,
        }),
        path_key: Some(PathKey {
            canonical_path: PathBuf::from(path_str),
            path_generation: 1,
        }),
        disk_identity: Some(DiskIdentity {
            len: content.len() as u64,
            modified: None,
            unix_ids: None,
            content_sha256: None,
        }),
        path_verified: true,
        document: DocumentState::new(DocumentRope::from_bytes(content.as_bytes()).unwrap()),
        identity_check: Some(EffectId {
            editor_instance_id: 1,
            open_generation: 1,
            effect_sequence: 1,
        }),
        ..Default::default()
    };

    let _ = state.anchors.insert_anchor(Anchor {
        id: AnchorId("root".into()),
        affinity: editxr_document::Affinity::After,
        position: LogicalPosition::ByteOffset(0),
    });

    state
}

#[test]
fn external_delete_preserves_canonical_source_and_revision() {
    // F-044-UBI-01: The system shall implement External Rename / Delete without
    // bypassing the canonical rope, workspace identity, capability policy,
    // revision checks, or single-writer reducer.
    let mut state = make_test_state("/repo/spec.md", "# Spec\n");
    assert_eq!(state.document.revision().get(), 0);
    assert!(state.document.is_clean());
    assert_eq!(state.document.rope().to_bytes(), b"# Spec\n".as_slice());

    // Detach path
    state.detach_path();
    assert!(state.is_detached());
    assert_eq!(state.status_path(), "[Detached]");

    // In-memory rope and revision remain identical
    assert_eq!(state.document.revision().get(), 0);
    assert_eq!(state.document.rope().to_bytes(), b"# Spec\n".as_slice());

    // Saving while detached invokes Save As modal
    reduce(
        &mut state,
        AppCommand::Input(InputEvent::Key("ctrl+s".into())),
    );
    assert!(state.is_save_as_modal_active());
}

#[test]
fn external_delete_failed_preconditions_preserves_canonical_state() {
    // F-044-UNW-01: If External Rename / Delete cannot complete its preconditions
    // or external effects, the system shall preserve the last valid canonical
    // document state and report the failure without partial mutation.
    let mut state = make_test_state("/repo/spec.md", "# Spec\n");
    let rev_before = state.document.revision();
    let bytes_before = state.document.rope().to_bytes();

    let doc_key = state.document_key.unwrap();
    let path_key = state.path_key.clone().unwrap();

    // Transient IO permission error does not detach path; requires reconciliation
    reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::DiskIdentityRead {
            document_key: doc_key,
            path_key: path_key.clone(),
            effect_id: EffectId {
                editor_instance_id: 1,
                open_generation: 1,
                effect_sequence: 1,
            },
            result: Err(DiskIoFailure::new(
                DiskIoStage::IdentityRead,
                "Permission denied reading path identity",
            )),
        }),
    );

    assert!(!state.is_detached());
    assert!(state.reconcile_required);
    assert!(matches!(
        state.last_outcome,
        Some(CoreOutcome::ReconcileRequired(_))
    ));

    // Document rope and revision untouched
    assert_eq!(state.document.revision(), rev_before);
    assert_eq!(state.document.rope().to_bytes(), bytes_before);
}

#[test]
fn scenario_deleted_active_file_becomes_detached() {
    // Scenario: Deleted active file becomes detached
    // Given "/repo/spec.md" is open and clean
    // And the source is "# Spec\n"
    let mut state = make_test_state("/repo/spec.md", "# Spec\n");
    assert!(state.document.is_clean());
    assert_eq!(state.document.rope().to_bytes(), b"# Spec\n".as_slice());

    let doc_key = state.document_key.unwrap();
    let path_key = state.path_key.clone().unwrap();

    // When the file is deleted
    // And verification confirms it remains absent after debounce
    reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::DiskIdentityRead {
            document_key: doc_key,
            path_key,
            effect_id: EffectId {
                editor_instance_id: 1,
                open_generation: 1,
                effect_sequence: 1,
            },
            result: Err(DiskIoFailure::with_kind(
                DiskIoStage::IdentityRead,
                editxr_core::command::DiskIoFailureKind::ConfirmedAbsent,
                "No such file or directory",
            )),
        }),
    );

    // Then the in-memory source shall remain "# Spec\n"
    assert_eq!(state.document.rope().to_bytes(), b"# Spec\n".as_slice());
    // And the document shall enter detached-path state
    assert!(state.is_detached());
    assert_eq!(state.last_outcome, Some(CoreOutcome::PathDetached));

    // And ordinary Save shall invoke Save As
    reduce(
        &mut state,
        AppCommand::Input(InputEvent::Key("ctrl+s".into())),
    );
    assert!(state.is_save_as_modal_active());
}

// traceability: F-044-UNW-01 - detach is driven by the typed kind only: NotFound alone, or "file not found" text with kind Other, never detaches.
#[test]
fn only_the_typed_confirmed_absent_kind_detaches() {
    use editxr_core::command::DiskIoFailureKind;
    let cases = [
        DiskIoFailure::with_kind(
            DiskIoStage::IdentityRead,
            DiskIoFailureKind::NotFound,
            "file not found: confirmed absent",
        ),
        DiskIoFailure::new(
            DiskIoStage::IdentityRead,
            "file not found: confirmed absent (permanently deleted)",
        ),
    ];
    for failure in cases {
        let mut state = make_test_state("/repo/spec.md", "# Spec\n");
        let document_key = state.document_key.unwrap();
        let path_key = state.path_key.clone().unwrap();
        reduce(
            &mut state,
            AppCommand::Worker(WorkerResult::DiskIdentityRead {
                document_key,
                path_key,
                effect_id: EffectId {
                    editor_instance_id: 1,
                    open_generation: 1,
                    effect_sequence: 1,
                },
                result: Err(failure),
            }),
        );
        assert!(!state.is_detached());
        assert!(state.reconcile_required);
    }
}

// traceability: F-044-UNW-01 - DiskIoFailure::new never derives a kind from message text.
#[test]
fn disk_io_failure_new_never_classifies_by_substring() {
    use editxr_core::command::DiskIoFailureKind;
    let failure = DiskIoFailure::new(
        DiskIoStage::IdentityRead,
        "file not found, confirmed absent",
    );
    assert_eq!(failure.kind, DiskIoFailureKind::Other);
    let io = std::io::Error::from(std::io::ErrorKind::NotFound);
    assert_eq!(
        DiskIoFailure::from_io_error(DiskIoStage::IdentityRead, &io).kind,
        DiskIoFailureKind::NotFound
    );
}

// traceability: F-044-UNW-01 - a document replace clears every detached/reattach trace.
#[test]
fn document_replace_clears_detached_state() {
    use editxr_core::command::OpenLoaded;
    let mut state = make_test_state("/repo/spec.md", "# Spec\n");
    state.detach_path();
    state.pending_reattach = true;
    assert!(state.detached_path.is_some());
    reduce(
        &mut state,
        AppCommand::OpenInstalled(Box::new(OpenLoaded {
            document_key: DocumentKey {
                editor_instance_id: 1,
                open_generation: 2,
            },
            path_key: PathKey {
                canonical_path: PathBuf::from("/repo/other.md"),
                path_generation: 2,
            },
            identity: DiskIdentity {
                len: 2,
                modified: None,
                unix_ids: None,
                content_sha256: None,
            },
            rope: DocumentRope::from_bytes(b"x\n").unwrap(),
            anchors: editxr_document::AnchorTable::new(),
            read_only: false,
        })),
    );
    assert!(!state.is_detached());
    assert!(state.detached_path.is_none());
    assert!(!state.pending_reattach);
}
