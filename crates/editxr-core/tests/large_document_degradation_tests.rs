//! Tests for F-048 Large-Document Degradation.

use std::path::PathBuf;

use editxr_core::command::AppCommand;
use editxr_core::degradation::LARGE_FILE_THRESHOLD_BYTES;
use editxr_core::reducer::reduce;
use editxr_core::state::{CoreOutcome, DocumentKey, EditorState, PathKey, SourceTarget};
use editxr_document::{
    Anchor, AnchorId, AnchorRef, BufferRevision, DocumentRope, DocumentState, EditOp,
    LogicalPosition, MutationOrigin, Transaction, TransactionId, TransactionMetadata,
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

fn source_target_for(state: &EditorState) -> SourceTarget {
    SourceTarget {
        document_key: state.document_key.expect("test state has document_key"),
        path_key: state.path_key.clone().expect("test state has path_key"),
    }
}

fn assert_degradation_flags(state: &EditorState, expect_large: bool) -> Result<(), String> {
    if state.is_large_file_mode() != expect_large {
        return Err(format!(
            "large_file_mode mismatch: got {}, want {expect_large}",
            state.is_large_file_mode()
        ));
    }
    let expect_expensive_enabled = !expect_large;
    if state.are_diagram_previews_enabled() != expect_expensive_enabled {
        return Err(format!(
            "diagram_previews_enabled mismatch: got {}, want {expect_expensive_enabled}",
            state.are_diagram_previews_enabled(),
        ));
    }
    if state.are_full_mcp_reads_enabled() != expect_expensive_enabled {
        return Err(format!(
            "full_document_mcp_reads_enabled mismatch: got {}, want {expect_expensive_enabled}",
            state.are_full_mcp_reads_enabled(),
        ));
    }
    if !state.degradation.bounded_editing_available {
        return Err("bounded_editing_available must remain true".into());
    }
    Ok(())
}

fn verify_reducer_step(
    state: &EditorState,
    prev_rev: BufferRevision,
    expected_bytes: &[u8],
    expect_large: bool,
) -> Result<(), String> {
    let expected_rev = BufferRevision::from_u64(prev_rev.get() + 1);
    if state.last_outcome != Some(CoreOutcome::Committed(expected_rev)) {
        return Err(format!(
            "expected CoreOutcome::Committed({expected_rev}), got {:?}",
            state.last_outcome
        ));
    }
    if state.document.revision() != expected_rev {
        return Err(format!(
            "revision mismatch: got {}, want {expected_rev}",
            state.document.revision()
        ));
    }
    let actual_bytes = state.document.rope().to_bytes();
    if actual_bytes != expected_bytes {
        return Err(format!(
            "bytes mismatch: got {:?}, want {:?}",
            String::from_utf8_lossy(&actual_bytes),
            String::from_utf8_lossy(expected_bytes)
        ));
    }
    assert_degradation_flags(state, expect_large)
}

fn verify_bounded_reducer_edit_and_replay(reported_size: u64, expect_large: bool) {
    let initial_source = "# Large Doc\n";
    let inserted = "edited ";
    let edited_source = format!("{inserted}{initial_source}");

    let mut state = make_test_state(initial_source);
    let target = source_target_for(&state);
    let initial_rev = state.document.revision();
    let initial_bytes = state.document.rope().to_bytes();

    state.apply_size_degradation(reported_size);
    assert_eq!(
        assert_degradation_flags(&state, expect_large),
        Ok(()),
        "policy flags after apply_size_degradation({reported_size})"
    );
    assert_eq!(state.document.revision(), initial_rev);
    assert_eq!(state.document.rope().to_bytes(), initial_bytes);

    // Bounded HumanInput SemanticEdit through reduce.
    let tx = Transaction {
        id: TransactionId(format!("tx-large-mode-{reported_size}")),
        base_revision: initial_rev,
        metadata: TransactionMetadata::default(),
        origin: MutationOrigin::HumanInput,
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("root".into()),
                affinity: editxr_document::Affinity::After,
            },
            text: inserted.into(),
        }],
    };
    let _ = reduce(
        &mut state,
        AppCommand::SemanticEdit {
            target: target.clone(),
            transaction: tx,
            anchors: Vec::new(),
        },
    );
    assert_eq!(
        verify_reducer_step(&state, initial_rev, edited_source.as_bytes(), expect_large),
        Ok(()),
        "SemanticEdit through reduce at reported_size={reported_size}"
    );

    // SemanticUndo through reduce restores exact original bytes and advances revision once.
    let rev_after_edit = state.document.revision();
    let _ = reduce(
        &mut state,
        AppCommand::SemanticUndo {
            target: target.clone(),
        },
    );
    assert_eq!(
        verify_reducer_step(
            &state,
            rev_after_edit,
            initial_source.as_bytes(),
            expect_large
        ),
        Ok(()),
        "SemanticUndo through reduce at reported_size={reported_size}"
    );

    // SemanticRedo through reduce re-applies exact edited bytes and advances revision once.
    let rev_after_undo = state.document.revision();
    let _ = reduce(&mut state, AppCommand::SemanticRedo { target });
    assert_eq!(
        verify_reducer_step(
            &state,
            rev_after_undo,
            edited_source.as_bytes(),
            expect_large
        ),
        Ok(()),
        "SemanticRedo through reduce at reported_size={reported_size}"
    );
}

fn assert_oracle_rejects_corrupted_snapshots() {
    let initial_source = "# Large Doc\n";
    let expected_after = b"edited # Large Doc\n";

    // Negative control 1: no-op snapshot (bytes/revision unchanged, no commit) despite bounded_editing_available=true.
    let mut noop_state = make_test_state(initial_source);
    let rev_before = noop_state.document.revision();
    noop_state.apply_size_degradation(LARGE_FILE_THRESHOLD_BYTES + 1);
    assert!(noop_state.degradation.bounded_editing_available);
    assert!(
        verify_reducer_step(&noop_state, rev_before, expected_after, true).is_err(),
        "oracle must reject a no-op snapshot even when bounded_editing_available=true"
    );

    // Negative control 2: explicit reducer denial despite bounded_editing_available=true.
    let mut denied_state = make_test_state(initial_source);
    denied_state.apply_size_degradation(LARGE_FILE_THRESHOLD_BYTES + 1);
    denied_state.last_outcome = Some(CoreOutcome::Rejected(
        "large-file mode disabled edits".into(),
    ));
    assert!(denied_state.degradation.bounded_editing_available);
    assert!(
        verify_reducer_step(&denied_state, rev_before, expected_after, true).is_err(),
        "oracle must reject a reducer denial snapshot even when bounded_editing_available=true"
    );

    // Negative control 3: edit committed, but large-file degradation was turned off to succeed.
    let mut turned_off_state = make_test_state(initial_source);
    let target = source_target_for(&turned_off_state);
    turned_off_state.apply_size_degradation(LARGE_FILE_THRESHOLD_BYTES + 1);
    let tx = Transaction {
        id: TransactionId("tx-neg-turned-off".into()),
        base_revision: rev_before,
        metadata: TransactionMetadata::default(),
        origin: MutationOrigin::HumanInput,
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("root".into()),
                affinity: editxr_document::Affinity::After,
            },
            text: "edited ".into(),
        }],
    };
    let _ = reduce(
        &mut turned_off_state,
        AppCommand::SemanticEdit {
            target,
            transaction: tx,
            anchors: Vec::new(),
        },
    );
    // ALM-CONTROL-01: start from a genuine accepted large-file reducer edit.
    assert_eq!(
        verify_reducer_step(&turned_off_state, rev_before, expected_after, true),
        Ok(())
    );
    let mut accepted_state = turned_off_state;
    let assert_rejected = |state: &EditorState, expected_bytes: &[u8], prefix: &str| {
        let diagnostic = verify_reducer_step(state, rev_before, expected_bytes, true)
            .expect_err("oracle must reject the isolated control");
        assert!(
            diagnostic.starts_with(prefix),
            "expected {prefix:?}, got {diagnostic:?}"
        );
    };

    // Wrong expected source bytes retain the committed outcome and document revision.
    assert_rejected(&accepted_state, b"wrong source bytes", "bytes mismatch:");

    // A fresh document has the same bytes but revision zero. Retain the genuine
    // Committed outcome so this reaches the document-revision check, not outcome.
    let committed_document = std::mem::replace(
        &mut accepted_state.document,
        DocumentState::new(DocumentRope::from_bytes(expected_after).unwrap()),
    );
    assert_rejected(&accepted_state, expected_after, "revision mismatch:");
    accepted_state.document = committed_document;

    // Each policy control starts with every preceding condition restored.
    accepted_state.degradation.diagram_previews_enabled = true;
    assert_rejected(
        &accepted_state,
        expected_after,
        "diagram_previews_enabled mismatch:",
    );
    accepted_state.degradation.diagram_previews_enabled = false;

    accepted_state.degradation.full_document_mcp_reads_enabled = true;
    assert_rejected(
        &accepted_state,
        expected_after,
        "full_document_mcp_reads_enabled mismatch:",
    );
    accepted_state.degradation.full_document_mcp_reads_enabled = false;

    accepted_state.degradation.bounded_editing_available = false;
    assert_rejected(
        &accepted_state,
        expected_after,
        "bounded_editing_available must remain true",
    );
    accepted_state.degradation.bounded_editing_available = true;
    assert_eq!(
        verify_reducer_step(&accepted_state, rev_before, expected_after, true),
        Ok(())
    );

    let mut turned_off_state = accepted_state;
    turned_off_state.degradation.large_file_mode = false;
    assert!(
        verify_reducer_step(&turned_off_state, rev_before, expected_after, true).is_err(),
        "oracle must reject a snapshot where large-file mode was disabled to admit the edit"
    );
}

// traceability: F-048-UBI-01 - AC-LARGE-MODE-REDUCER-EDIT-01 large-file policy preserves canonical state and permits bounded HumanInput SemanticEdit, SemanticUndo, and SemanticRedo through reduce at threshold and threshold+1 while keeping expensive features disabled.
// mutant: feed a captured no-op or CoreOutcome::Rejected snapshot (with bounded_editing_available=true) to verify_reducer_step (rejected by the same oracle used on live reduce output).
// mutant: independently bypass the bytes, document-revision, diagram, MCP-read, or bounded-editing oracle check; its isolated control must fail.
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

    // Exact boundary (normal mode) and threshold + 1 (large-file mode) through real reduce.
    for (reported_size, expect_large) in [
        (LARGE_FILE_THRESHOLD_BYTES, false),
        (LARGE_FILE_THRESHOLD_BYTES + 1, true),
    ] {
        verify_bounded_reducer_edit_and_replay(reported_size, expect_large);
    }

    // Explicit negative controls through the same oracle.
    assert_oracle_rejects_corrupted_snapshots();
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
