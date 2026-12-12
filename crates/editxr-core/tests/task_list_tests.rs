//! Tests for F-038 Task List Interaction.

use editxr_core::task_list::{
    build_task_toggle_transaction, parse_task_marker, toggle_task_line, TaskState,
};
use editxr_document::{
    Anchor, AnchorId, AnchorRef, AnchorTable, BufferRevision, DocumentRope, DocumentState, EditOp,
    LogicalPosition, MutationOrigin, Transaction, TransactionId, TransactionMetadata,
};

fn make_doc_state(content: &str, target_rev: u64) -> (DocumentState, AnchorTable) {
    let mut doc = DocumentState::new(DocumentRope::from_bytes(content.as_bytes()).unwrap());
    let mut anchors = AnchorTable::new();
    let _ = anchors.insert_anchor(Anchor {
        id: AnchorId("root".into()),
        affinity: editxr_document::Affinity::After,
        position: LogicalPosition::ByteOffset(0),
    });

    for i in 1..=target_rev {
        let rev = doc.revision();
        let tx = Transaction {
            id: TransactionId(format!("tx-{i}")),
            base_revision: rev,
            metadata: TransactionMetadata::default(),
            origin: MutationOrigin::HumanInput,
            ops: vec![EditOp::InsertText {
                at: AnchorRef {
                    anchor_id: AnchorId("root".into()),
                    affinity: editxr_document::Affinity::After,
                },
                text: String::new(),
            }],
        };
        let prep = doc.prepare_forward_publication(&tx, &anchors).unwrap();
        let _ = doc.finalize_publication(prep, &mut anchors).unwrap();
    }
    (doc, anchors)
}

#[test]
fn task_list_preserves_canonical_source_and_revision() {
    // F-038-UBI-01: The system shall implement Task List Interaction without
    // bypassing the canonical rope, workspace identity, capability policy,
    // revision checks, or single-writer reducer.
    let (mut doc, mut anchors) = make_doc_state("- [ ] Task Item", 0);
    assert_eq!(doc.revision().get(), 0);

    let (toggled, new_state) = toggle_task_line("- [ ] Task Item").expect("toggle task");
    assert_eq!(toggled, "- [x] Task Item");
    assert_eq!(new_state, TaskState::Checked);

    let tx = build_task_toggle_transaction(0, "- [ ] Task Item", doc.revision(), &mut anchors)
        .expect("build tx");
    let prep = doc
        .prepare_forward_publication(&tx, &anchors)
        .expect("prepare");
    let outcome = doc
        .finalize_publication(prep, &mut anchors)
        .expect("finalize");

    assert_eq!(doc.revision().get(), 1);
    assert_eq!(outcome.commit.revision, BufferRevision::from_u64(1));
    assert_eq!(doc.rope().to_bytes(), b"- [x] Task Item".as_slice());

    // Toggle back to unchecked
    let (toggled_back, state_back) = toggle_task_line(&toggled).expect("toggle back");
    assert_eq!(toggled_back, "- [ ] Task Item");
    assert_eq!(state_back, TaskState::Unchecked);
}

#[test]
fn task_list_failed_preconditions_preserves_canonical_state() {
    // F-038-UNW-01: If Task List Interaction cannot complete its preconditions
    // or external effects, the system shall preserve the last valid canonical
    // document state and report the failure without partial mutation.
    let (doc, mut anchors) = make_doc_state("Ordinary paragraph", 4);
    let rev_before = doc.revision();
    let bytes_before = doc.rope().to_bytes();

    // Not a task line -> parse_task_marker returns None
    assert!(parse_task_marker("Ordinary paragraph").is_none());
    assert!(toggle_task_line("Ordinary paragraph").is_none());
    assert!(
        build_task_toggle_transaction(0, "Ordinary paragraph", doc.revision(), &mut anchors)
            .is_none()
    );

    // State remains unmodified
    assert_eq!(doc.revision(), rev_before);
    assert_eq!(doc.rope().to_bytes(), bytes_before);
}

#[test]
fn scenario_keyboard_toggle_canonicalizes_checked_marker() {
    // Scenario: Keyboard toggle canonicalizes checked marker
    // Given the source is "- [ ] Ship"
    // And the task checkbox is focused
    // And the buffer revision is 12
    let (mut doc, mut anchors) = make_doc_state("- [ ] Ship", 12);
    assert_eq!(doc.revision().get(), 12);
    assert_eq!(doc.rope().to_bytes(), b"- [ ] Ship".as_slice());

    // When the user presses Space
    let tx = build_task_toggle_transaction(0, "- [ ] Ship", doc.revision(), &mut anchors)
        .expect("build toggle tx");

    let prep = doc
        .prepare_forward_publication(&tx, &anchors)
        .expect("prepare");
    let _ = doc
        .finalize_publication(prep, &mut anchors)
        .expect("finalize");

    // Then the source shall be "- [x] Ship"
    assert_eq!(doc.rope().to_bytes(), b"- [x] Ship".as_slice());
    // And the buffer revision shall be 13
    assert_eq!(doc.revision().get(), 13);

    // Also verify uppercase "- [X] Ship" canonicalizes to "- [ ] Ship" on toggle
    let (toggled_upper, state) = toggle_task_line("- [X] Ship").expect("toggle upper");
    assert_eq!(toggled_upper, "- [ ] Ship");
    assert_eq!(state, TaskState::Unchecked);
}

// traceability: F-038 R-003 state_edge: marker forms at the parser boundary.
// mutant: accept a marker with no trailing space ("- [ ]") as a task; or drop the indent from the rewritten line
#[test]
fn task_list_marker_boundaries_indent_star_and_incomplete_markers() {
    // Indented star marker keeps its indent and bullet when toggled.
    let (toggled, state) = toggle_task_line("    * [ ] nested").expect("nested star task");
    assert_eq!(toggled, "    * [x] nested");
    assert_eq!(state, TaskState::Checked);
    // A marker with no text after it is a boundary that is not a task (needs the trailing space).
    assert!(parse_task_marker("- [ ]").is_none());
    assert!(toggle_task_line("- [x]").is_none());
    // Checkbox without a list bullet, and an unknown mark, are not tasks.
    assert!(parse_task_marker("[ ] loose").is_none());
    assert!(parse_task_marker("- [?] unknown").is_none());
    // Round trip returns the original bytes exactly.
    let (back, _) = toggle_task_line(&toggled).expect("toggle back");
    assert_eq!(back, "    * [ ] nested");
}

// traceability: F-038 R-003 failure: a stale base revision is refused and leaves the document untouched.
// mutant: publish the toggle against a revision other than the one the transaction names
#[test]
fn task_list_toggle_with_stale_revision_is_refused_without_mutation() {
    let (doc, mut anchors) = make_doc_state("- [ ] Ship", 3);
    let stale = BufferRevision::from_u64(1);
    let tx = build_task_toggle_transaction(0, "- [ ] Ship", stale, &mut anchors).expect("tx");
    let before = doc.rope().to_bytes();
    let rev = doc.revision();
    let refused = doc.prepare_forward_publication(&tx, &anchors);
    assert!(refused.is_err(), "stale base revision must be refused");
    assert_eq!(doc.rope().to_bytes(), before);
    assert_eq!(doc.revision(), rev);
}
