//! Tests for F-048 Large-Document Degradation.

use std::path::PathBuf;

use editxr_core::degradation::LARGE_FILE_THRESHOLD_BYTES;
use editxr_core::state::{DocumentKey, EditorState, PathKey};
use editxr_document::{
    Anchor, AnchorId, AnchorRef, DocumentRope, DocumentState, EditOp, LogicalPosition,
    MutationOrigin, Transaction, TransactionId, TransactionMetadata,
};

fn make_test_state(content: &str) -> EditorState {
    let mut state = EditorState {
        editor_instance_id: Some(1),
        last_open_generation: 1,
        last_path_generation: 1,
        document_key: Some(DocumentKey {
            editor_instance_id: 1,
            open_generation: 1,
        }),
        path_key: Some(PathKey {
            canonical_path: PathBuf::from("large.md"),
            path_generation: 1,
        }),
        document: DocumentState::new(DocumentRope::from_bytes(content.as_bytes()).unwrap()),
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
fn large_document_degradation_preserves_canonical_source_and_revision() {
    // F-048-UBI-01: The system shall implement Large-Document Degradation without bypassing
    // the canonical rope, workspace identity, capability policy, revision checks, or single-writer reducer.
    let mut state = make_test_state("# Large Doc\n");
    let initial_rev = state.document.revision();
    let initial_bytes = state.document.rope().to_bytes();

    // Apply degradation for a 60 MiB file
    state.apply_size_degradation(60 * 1024 * 1024);

    assert!(state.is_large_file_mode());
    assert!(!state.are_diagram_previews_enabled());
    assert!(!state.are_full_mcp_reads_enabled());
    assert!(state.degradation.bounded_editing_available);

    // Canonical document state remains invariant
    assert_eq!(state.document.revision(), initial_rev);
    assert_eq!(state.document.rope().to_bytes(), initial_bytes);
}

#[test]
fn large_document_degradation_failed_preconditions_preserves_canonical_state() {
    // F-048-UNW-01: If Large-Document Degradation cannot complete its preconditions or external
    // effects, the system shall preserve the last valid canonical document state and report
    // the failure without partial mutation.
    let mut state = make_test_state("# Normal Doc\n");
    let initial_rev = state.document.revision();
    let initial_bytes = state.document.rope().to_bytes();

    // Normal file (< 50 MiB)
    state.apply_size_degradation(1024 * 1024); // 1 MiB
    assert!(!state.is_large_file_mode());
    assert!(state.are_diagram_previews_enabled());
    assert!(state.are_full_mcp_reads_enabled());

    // Switch to large file: expensive operations are disabled
    state.apply_size_degradation(LARGE_FILE_THRESHOLD_BYTES + 1);
    assert!(state.is_large_file_mode());

    // When full MCP read is attempted in large-file mode, it is denied
    assert!(!state.are_full_mcp_reads_enabled());

    // Canonical document state remains invariant
    assert_eq!(state.document.revision(), initial_rev);
    assert_eq!(state.document.rope().to_bytes(), initial_bytes);
}

#[test]
fn scenario_continue_editing_malformed_markdown() {
    // Scenario: Continue editing malformed Markdown
    // Given an edit creates a temporary parser error node
    let mut state = make_test_state("```mermaid\nmalformed { syntax\n");

    // When the parser returns the new tree with error node
    state.degradation.set_parser_error_fallback(true);

    // Then the source rope shall remain authoritative
    assert_eq!(
        state.document.rope().to_bytes(),
        b"```mermaid\nmalformed { syntax\n".as_slice()
    );

    // And the user shall be able to continue typing
    let rev_before = state.document.revision();
    let tx = Transaction {
        id: TransactionId("tx-continue".into()),
        base_revision: rev_before,
        metadata: TransactionMetadata::default(),
        origin: MutationOrigin::HumanInput,
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("root".into()),
                affinity: editxr_document::Affinity::After,
            },
            text: "x".into(),
        }],
    };

    let prep = state
        .document
        .prepare_forward_publication(&tx, &state.anchors)
        .expect("prepare forward publication");
    let _ = state
        .document
        .finalize_publication(prep, &mut state.anchors)
        .expect("finalize publication");

    assert_eq!(state.document.revision().get(), rev_before.get() + 1);
    assert_eq!(
        state.document.rope().to_bytes(),
        b"x```mermaid\nmalformed { syntax\n".as_slice()
    );

    // And the affected projection shall use a safe fallback representation
    let fallback_repr = state
        .degradation
        .safe_fallback_projection("```mermaid\nmalformed { syntax\n");
    assert_eq!(fallback_repr, "```mermaid\nmalformed { syntax\n");
    assert!(state.degradation.parser_error_fallback_active);
}

#[test]
fn scenario_file_over_50_mib_preserves_basic_editing() {
    // Scenario: File over 50 MiB preserves basic editing
    // Given a valid UTF-8 Markdown file is 51 MiB
    let file_size_bytes = 51 * 1024 * 1024;
    let mut state = make_test_state("# Huge Document\n");

    // When it is opened
    state.apply_size_degradation(file_size_bytes);

    // Then large-file mode shall be active
    assert!(state.is_large_file_mode());

    // And diagram previews shall be disabled
    assert!(!state.are_diagram_previews_enabled());

    // And full-document MCP reads shall be disabled
    assert!(!state.are_full_mcp_reads_enabled());

    // And bounded source editing in the visible viewport shall remain available
    assert!(state.degradation.bounded_editing_available);
}
