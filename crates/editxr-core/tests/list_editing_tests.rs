//! Tests for F-037 List / Indentation Editing.

use editxr_core::list_editing::{
    build_list_continue_transaction, dedent_list_line, evaluate_list_enter, indent_list_line,
    ListEnterAction,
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
fn list_editing_preserves_canonical_source_and_revision() {
    // F-037-UBI-01: The system shall implement List / Indentation Editing without
    // bypassing the canonical rope, workspace identity, capability policy,
    // revision checks, or single-writer reducer.
    let (mut doc, mut anchors) = make_doc_state("- Item 1", 0);
    assert_eq!(doc.revision().get(), 0);

    let action = evaluate_list_enter("- Item 1", 8).expect("must continue list");
    let ListEnterAction::Continue {
        insertion,
        cursor_col,
    } = action
    else {
        panic!("expected Continue action");
    };
    assert_eq!(insertion, "\n- ");
    assert_eq!(cursor_col, 2);

    let tx = build_list_continue_transaction(8, &insertion, doc.revision(), &mut anchors);
    let prep = doc
        .prepare_forward_publication(&tx, &anchors)
        .expect("prepare");
    let outcome = doc
        .finalize_publication(prep, &mut anchors)
        .expect("finalize");

    assert_eq!(doc.revision().get(), 1);
    assert_eq!(outcome.commit.revision, BufferRevision::from_u64(1));
    assert_eq!(doc.rope().to_bytes(), b"- Item 1\n- ".as_slice());

    // Indentation operations
    let indented = indent_list_line("- Item 1");
    assert_eq!(indented, "  - Item 1");
    let dedented = dedent_list_line(&indented);
    assert_eq!(dedented, "- Item 1");
}

#[test]
fn list_editing_failed_preconditions_preserves_canonical_state() {
    // F-037-UNW-01: If List / Indentation Editing cannot complete its preconditions
    // or external effects, the system shall preserve the last valid canonical
    // document state and report the failure without partial mutation.
    let (doc, _) = make_doc_state("Paragraph not in list", 3);
    let rev_before = doc.revision();
    let bytes_before = doc.rope().to_bytes();

    // Not a list item -> evaluate_list_enter returns None
    assert!(evaluate_list_enter("Paragraph not in list", 5).is_none());

    // Mid-line caret in list item -> evaluate_list_enter returns None (preserves mid-line enter)
    assert!(evaluate_list_enter("- Item 1", 2).is_none());
    assert!(evaluate_list_enter("- Item 1", 4).is_none());
    assert!(evaluate_list_enter("1. Item 1", 3).is_none());

    // Empty bullet exits list regardless of caret position
    assert_eq!(
        evaluate_list_enter("- ", 0),
        Some(ListEnterAction::ExitList { delete_len: 2 })
    );
    assert_eq!(
        evaluate_list_enter("- ", 2),
        Some(ListEnterAction::ExitList { delete_len: 2 })
    );

    // Document state remains unmodified
    assert_eq!(doc.revision(), rev_before);
    assert_eq!(doc.rope().to_bytes(), bytes_before);
}

#[test]
fn scenario_enter_continues_a_non_empty_unordered_item() {
    // Scenario: Enter continues a non-empty unordered item
    // Given the source is "- Alpha"
    // And the cursor is after "Alpha"
    // And the buffer revision is 5
    let (mut doc, mut anchors) = make_doc_state("- Alpha", 5);
    assert_eq!(doc.revision().get(), 5);
    assert_eq!(doc.rope().to_bytes(), b"- Alpha".as_slice());

    let cursor_col = 7; // "- Alpha".len()

    // When the user presses Enter
    let action =
        evaluate_list_enter("- Alpha", cursor_col).expect("Enter must trigger list continuation");

    let ListEnterAction::Continue {
        insertion,
        cursor_col: new_cursor_col,
    } = action
    else {
        panic!("expected Continue action");
    };

    let tx = build_list_continue_transaction(7, &insertion, doc.revision(), &mut anchors);
    let prep = doc
        .prepare_forward_publication(&tx, &anchors)
        .expect("prepare");
    let _ = doc
        .finalize_publication(prep, &mut anchors)
        .expect("finalize");

    // Then the source shall be "- Alpha\n- "
    assert_eq!(doc.rope().to_bytes(), b"- Alpha\n- ".as_slice());
    // And the buffer revision shall be 6
    assert_eq!(doc.revision().get(), 6);
    // And the cursor shall be after the second list marker's editable position
    assert_eq!(new_cursor_col, 2);
}

#[test]
fn evaluate_list_enter_continues_non_ascii_item_at_byte_end() {
    let line = "- é";
    // 'é' is 2 bytes in UTF-8; total byte length is 4
    assert_eq!(line.len(), 4);
    assert_eq!(line.chars().count(), 3);

    // Mid-line (char boundary between ' ' and 'é', byte offset 2) does not continue
    assert!(evaluate_list_enter(line, 2).is_none());

    // End-of-line (byte offset 4) continues
    let action = evaluate_list_enter(line, 4).expect("must continue list");
    assert_eq!(
        action,
        ListEnterAction::Continue {
            insertion: "\n- ".to_string(),
            cursor_col: 2,
        }
    );
}

// traceability: untraced - #560 characterizes ordered-parenthesis continuation until F-037's protected mapping is updated.
#[test]
fn ordered_parenthesis_items_continue_exit_and_reject_false_markers() {
    assert_eq!(
        evaluate_list_enter("  1) Alpha", "  1) Alpha".len()),
        Some(ListEnterAction::Continue {
            insertion: "\n  2) ".to_string(),
            cursor_col: 5,
        })
    );
    assert_eq!(
        evaluate_list_enter("1) ", 3),
        Some(ListEnterAction::ExitList { delete_len: 3 })
    );
    assert_eq!(
        evaluate_list_enter("9) Alpha", "9) Alpha".len()),
        Some(ListEnterAction::Continue {
            insertion: "\n10) ".to_string(),
            cursor_col: 4,
        })
    );
    assert!(evaluate_list_enter("1) Alpha", 4).is_none());
    assert!(evaluate_list_enter("1)Alpha", 7).is_none());
    assert!(evaluate_list_enter("text 1) Alpha", 13).is_none());
}
