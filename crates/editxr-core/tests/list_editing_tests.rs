//! Tests for F-037 List / Indentation Editing.

use editxr_core::list_editing::{
    build_list_continue_transaction, dedent_list_line, evaluate_list_enter, indent_list_line,
    ListEnterAction,
};
use editxr_document::{
    Anchor, AnchorId, AnchorRef, AnchorTable, BufferRevision, DocumentRope, DocumentState, EditOp,
    HistoryOutcome, LogicalPosition, MutationOrigin, Transaction, TransactionId,
    TransactionMetadata,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RejectionStage {
    PrepareRejected,
    PublishedBytesMismatch,
}

impl RejectionStage {
    fn expected_prefix(self, offset: usize) -> String {
        match self {
            Self::PrepareRejected => format!("prepare rejected offset {offset}:"),
            Self::PublishedBytesMismatch => {
                format!("published bytes mismatch at offset {offset}:")
            }
        }
    }

    fn other(self) -> Self {
        match self {
            Self::PrepareRejected => Self::PublishedBytesMismatch,
            Self::PublishedBytesMismatch => Self::PrepareRejected,
        }
    }
}

fn diagnostic_matches_stage(
    result: &Result<(), String>,
    expected_stage: RejectionStage,
    offset: usize,
) -> bool {
    let prefix = expected_stage.expected_prefix(offset);
    matches!(result, Err(err) if err.starts_with(&prefix))
}

fn assert_wrong_coordinate_control_stages(
    case: &MultibyteContinuationCase,
    insertion: &str,
    controls: [(usize, &'static str); 3],
) {
    let label = case.label;
    for ((off, kind), stage) in controls.into_iter().zip(case.control_stages) {
        let actual = validate_continuation_round_trip(case, off, insertion);
        let other = stage.other();
        let sample = Err(format!("{} synthetic control", other.expected_prefix(off)));
        for (res, exp, pos, tag) in [
            (&actual, stage, off, "observed stage"),
            (&sample, other, off, "other-stage baseline"),
        ] {
            assert!(
                diagnostic_matches_stage(res, exp, pos),
                "{label} ({kind}) {tag}: {res:?}"
            );
        }
        for (res, exp, pos, tag) in [
            (&actual, other, off, "interchanged stage"),
            (&actual, stage, off + 1, "mismatched offset"),
            (&Ok(()), stage, off, "non-error Ok"),
            (&sample, stage, off, "synthetic wrong stage"),
        ] {
            assert!(
                !diagnostic_matches_stage(res, exp, pos),
                "{label} ({kind}) must reject {tag}: {res:?}"
            );
        }
    }
}

struct MultibyteContinuationCase {
    label: &'static str,
    prefix: &'static str,
    line: &'static str,
    suffix: &'static str,
    expected_insertion: &'static str,
    expected_cursor_col: usize,
    expected_source: &'static str,
    expected_continued: &'static str,
    control_stages: [RejectionStage; 3],
}

fn validate_continuation_round_trip(
    case: &MultibyteContinuationCase,
    cursor_byte_offset: usize,
    insertion: &str,
) -> Result<(), String> {
    let (mut doc, mut anchors) = make_doc_state(case.expected_source, 0);
    if doc.revision().get() != 0 {
        return Err(format!("initial revision was {}", doc.revision().get()));
    }
    if doc.rope().to_bytes() != case.expected_source.as_bytes() {
        return Err("initial document bytes mismatch".to_string());
    }

    let tx = build_list_continue_transaction(
        cursor_byte_offset,
        insertion,
        doc.revision(),
        &mut anchors,
    );
    let prep = doc
        .prepare_forward_publication(&tx, &anchors)
        .map_err(|err| format!("prepare rejected offset {cursor_byte_offset}: {err:?}"))?;
    let outcome = doc
        .finalize_publication(prep, &mut anchors)
        .map_err(|err| format!("finalize rejected offset {cursor_byte_offset}: {err:?}"))?;

    if doc.revision().get() != 1 || outcome.commit.revision != BufferRevision::from_u64(1) {
        return Err(format!(
            "forward publish revision mismatch: doc={} commit={:?}",
            doc.revision().get(),
            outcome.commit.revision
        ));
    }
    if doc.rope().to_bytes() != case.expected_continued.as_bytes() {
        return Err(format!(
            "published bytes mismatch at offset {cursor_byte_offset}: got {:?}",
            String::from_utf8_lossy(&doc.rope().to_bytes())
        ));
    }

    let undo = doc
        .undo(&mut anchors)
        .map_err(|err| format!("undo failed: {err:?}"))?;
    match undo {
        HistoryOutcome::Committed { result, .. } => {
            if result.revision != BufferRevision::from_u64(2) || doc.revision().get() != 2 {
                return Err(format!(
                    "undo revision mismatch: doc={} commit={:?}",
                    doc.revision().get(),
                    result.revision
                ));
            }
        }
        other => return Err(format!("expected committed undo, got {other:?}")),
    }
    if doc.rope().to_bytes() != case.expected_source.as_bytes() {
        return Err("undo did not restore exact original bytes".to_string());
    }
    let extra_undo = doc
        .undo(&mut anchors)
        .map_err(|err| format!("second undo check failed: {err:?}"))?;
    if !matches!(extra_undo, HistoryOutcome::NothingToDo) || doc.revision().get() != 2 {
        return Err(format!(
            "continuation spanned more than one undo step: {extra_undo:?}"
        ));
    }

    let redo = doc
        .redo(&mut anchors)
        .map_err(|err| format!("redo failed: {err:?}"))?;
    match redo {
        HistoryOutcome::Committed { result, .. } => {
            if result.revision != BufferRevision::from_u64(3) || doc.revision().get() != 3 {
                return Err(format!(
                    "redo revision mismatch: doc={} commit={:?}",
                    doc.revision().get(),
                    result.revision
                ));
            }
        }
        other => return Err(format!("expected committed redo, got {other:?}")),
    }
    if doc.rope().to_bytes() != case.expected_continued.as_bytes() {
        return Err("redo did not replay exact continued bytes".to_string());
    }
    let extra_redo = doc
        .redo(&mut anchors)
        .map_err(|err| format!("second redo check failed: {err:?}"))?;
    if !matches!(extra_redo, HistoryOutcome::NothingToDo) || doc.revision().get() != 3 {
        return Err(format!("continuation left extra redo step: {extra_redo:?}"));
    }

    Ok(())
}

fn assert_multibyte_preamble_continuations() {
    let cases = [
        MultibyteContinuationCase {
            label: "indented star after multibyte LF preamble",
            prefix: "界é\n",
            line: "  * é🙂",
            suffix: "\nTail\n",
            expected_insertion: "\n  * ",
            expected_cursor_col: 4,
            expected_source: "界é\n  * é🙂\nTail\n",
            expected_continued: "界é\n  * é🙂\n  * \nTail\n",
            control_stages: [RejectionStage::PublishedBytesMismatch; 3],
        },
        MultibyteContinuationCase {
            label: "indented ordered 9->10 after multibyte LF preamble",
            prefix: "界é\n",
            line: "  9. é🙂",
            suffix: "\nTail\n",
            expected_insertion: "\n  10. ",
            expected_cursor_col: 6,
            expected_source: "界é\n  9. é🙂\nTail\n",
            expected_continued: "界é\n  9. é🙂\n  10. \nTail\n",
            control_stages: [RejectionStage::PublishedBytesMismatch; 3],
        },
    ];

    for case in &cases {
        assert_eq!(
            format!("{}{}{}", case.prefix, case.line, case.suffix),
            case.expected_source,
            "{}",
            case.label
        );
        let local_byte_end = case.line.len();
        let local_scalar_end = case.line.chars().count();
        let abs_byte_end = case.prefix.len() + local_byte_end;
        let abs_scalar_end = case.prefix.chars().count() + local_scalar_end;
        assert_ne!(local_byte_end, local_scalar_end, "{}", case.label);
        assert_ne!(abs_byte_end, abs_scalar_end, "{}", case.label);
        assert_ne!(abs_byte_end, local_byte_end, "{}", case.label);

        let action = evaluate_list_enter(case.line, local_byte_end)
            .expect("multibyte list item at byte end must continue");
        assert_eq!(
            action,
            ListEnterAction::Continue {
                insertion: case.expected_insertion.to_string(),
                cursor_col: case.expected_cursor_col,
            },
            "{}",
            case.label
        );
        let ListEnterAction::Continue {
            insertion,
            cursor_col,
        } = action
        else {
            panic!("expected Continue action for {}", case.label);
        };
        assert_eq!(cursor_col, case.expected_cursor_col, "{}", case.label);

        assert_eq!(
            validate_continuation_round_trip(case, abs_byte_end, &insertion),
            Ok(()),
            "{}",
            case.label
        );

        assert_wrong_coordinate_control_stages(
            case,
            &insertion,
            [
                (local_byte_end, "line-local byte offset without preamble"),
                (abs_scalar_end, "absolute scalar-count coordinate"),
                (local_scalar_end, "line-local scalar-count coordinate"),
            ],
        );
    }
}

// traceability: F-037-UBI-01 - list continuation after a multibyte preamble commits at the absolute UTF-8 byte offset and replays through single-step undo and redo
// mutant: diagnostic_matches_stage accepts either prepare-rejected or published-bytes-mismatch stage prefixes, or build_list_continue_transaction anchors at line-local/scalar-count coordinates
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

    assert_multibyte_preamble_continuations();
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
