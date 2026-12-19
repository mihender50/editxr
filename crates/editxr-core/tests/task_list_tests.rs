//! Tests for F-038 Task List Interaction.

use editxr_core::task_list::{
    build_task_toggle_transaction, parse_task_marker, toggle_task_line, TaskState,
};
use editxr_document::{
    Anchor, AnchorId, AnchorRef, AnchorResolver, AnchorTable, BufferRevision, DocumentRope,
    DocumentState, EditOp, HistoryOutcome, LogicalPosition, MutationOrigin, Transaction,
    TransactionId, TransactionMetadata,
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

/// Why `actual` is not exactly `expected`, or `None` when every byte matches.
/// The one whole-source oracle: the real history replay and the corrupted-result
/// negative controls below both go through it.
fn whole_source_mismatch(label: &str, actual: &[u8], expected: &[u8]) -> Option<String> {
    (actual != expected).then(|| {
        format!(
            "{label}: whole source differs: actual {:?}, expected {:?}",
            String::from_utf8_lossy(actual),
            String::from_utf8_lossy(expected),
        )
    })
}

fn assert_whole_source(label: &str, actual: &[u8], expected: &[u8]) {
    if let Some(mismatch) = whole_source_mismatch(label, actual, expected) {
        panic!("{mismatch}");
    }
}

/// One undo or redo that must have committed, as one new revision.
fn committed_history_step(
    outcome: HistoryOutcome,
    label: &str,
    previous: u64,
) -> editxr_document::CommitResult {
    let HistoryOutcome::Committed { result, .. } = outcome else {
        panic!("{label}: expected a committed history outcome, got {outcome:?}");
    };
    assert_eq!(result.previous_revision.get(), previous, "{label}");
    assert_eq!(result.revision.get(), previous + 1, "{label}");
    result
}

/// A task after a multibyte CRLF preamble: absolute byte offset, whole-source bytes and history.
///
/// `marker_in_line` is the byte offset of the marker inside the task line (its indent);
/// `unchecked` and `checked` are the six marker bytes before and after the toggle.
fn assert_task_history_after_multibyte_preamble(
    task_line: &str,
    checked_line: &str,
    marker_in_line: usize,
    unchecked: &str,
    checked: &str,
) {
    // "e-acute", a CJK character, CR LF: 7 bytes but only 4 scalars.
    let prefix = "\u{e9}\u{754c}\r\n";
    let suffix = "\r\nTail\r\n";
    let line_start_byte = prefix.len();
    assert_eq!(line_start_byte, 7);
    assert_ne!(line_start_byte, prefix.chars().count());

    let source = format!("{prefix}{task_line}{suffix}");
    let source_checked = format!("{prefix}{checked_line}{suffix}");
    let (mut doc, mut anchors) = make_doc_state(&source, 0);
    assert_eq!(doc.revision().get(), 0);
    assert_whole_source("fresh document", &doc.rope().to_bytes(), source.as_bytes());

    // The builder receives the task line only, without its terminator.
    let tx =
        build_task_toggle_transaction(line_start_byte, task_line, doc.revision(), &mut anchors)
            .expect("build tx after multibyte preamble");
    assert_eq!(tx.base_revision, doc.revision());

    // The marker range resolves to the intended nonzero byte region of the whole source.
    let marker_start = line_start_byte + marker_in_line;
    let marker_end = marker_start + unchecked.len();
    assert_eq!(
        anchors.resolve(&AnchorId(format!("task_start_{line_start_byte}"))),
        Some(LogicalPosition::ByteOffset(marker_start)),
    );
    assert_eq!(
        anchors.resolve(&AnchorId(format!("task_end_{line_start_byte}"))),
        Some(LogicalPosition::ByteOffset(marker_end)),
    );
    assert_eq!(
        &source.as_bytes()[marker_start..marker_end],
        unchecked.as_bytes()
    );

    let prep = doc
        .prepare_forward_publication(&tx, &anchors)
        .expect("prepare");
    let outcome = doc
        .finalize_publication(prep, &mut anchors)
        .expect("finalize");
    assert_eq!(outcome.commit.previous_revision.get(), 0);
    assert_eq!(outcome.commit.revision.get(), 1);
    assert_eq!(doc.revision().get(), 1);
    assert_eq!(outcome.commit.source_edits.len(), 1);
    let edit = &outcome.commit.source_edits[0];
    assert_eq!(edit.byte_range, marker_start..marker_end);
    assert_eq!(edit.removed, unchecked);
    assert_eq!(edit.inserted, checked);
    assert_whole_source("toggle", &doc.rope().to_bytes(), source_checked.as_bytes());

    // Real history replay: one undo and one redo, each a new committed revision.
    let undone = committed_history_step(doc.undo(&mut anchors).expect("undo"), "undo", 1);
    assert_eq!(undone.source_edits.len(), 1);
    assert_eq!(doc.revision().get(), 2);
    assert_whole_source("undo", &doc.rope().to_bytes(), source.as_bytes());
    let redone = committed_history_step(doc.redo(&mut anchors).expect("redo"), "redo", 2);
    assert_eq!(redone.source_edits.len(), 1);
    assert_eq!(doc.revision().get(), 3);
    assert_whole_source("redo", &doc.rope().to_bytes(), source_checked.as_bytes());

    // Negative controls through the same oracle: each corrupted result is rejected.
    let wrong_start = prefix.chars().count() + marker_in_line;
    let mut by_scalar_count = source.clone().into_bytes();
    by_scalar_count.splice(wrong_start..wrong_start + checked.len(), checked.bytes());
    assert!(
        whole_source_mismatch("scalar offset", &by_scalar_count, source_checked.as_bytes())
            .is_some()
    );
    let without_cr = source_checked.replace('\r', "");
    assert!(whole_source_mismatch(
        "dropped CR",
        without_cr.as_bytes(),
        source_checked.as_bytes()
    )
    .is_some());
    assert!(
        whole_source_mismatch("unchanged", source.as_bytes(), source_checked.as_bytes()).is_some()
    );
}

// traceability: F-038-UBI-01 - the toggle publishes through the canonical rope at the absolute byte offset and replays through real undo and redo
// mutant: build_task_toggle_transaction anchors the marker start at line_start_byte.min(4) (a scalar-count offset), or hard-codes the '-' bullet; DocumentState::undo or ::redo returns NothingToDo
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

    // Multibyte CRLF preamble: hyphen and indented-star bullets, each on a fresh revision-zero document.
    assert_task_history_after_multibyte_preamble(
        "- [ ] t\u{e2}che\u{1f642}",
        "- [x] t\u{e2}che\u{1f642}",
        0,
        "- [ ] ",
        "- [x] ",
    );
    assert_task_history_after_multibyte_preamble(
        "  * [ ] t\u{e2}che\u{1f642}",
        "  * [x] t\u{e2}che\u{1f642}",
        2,
        "* [ ] ",
        "* [x] ",
    );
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
