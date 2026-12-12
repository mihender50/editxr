//! Tests for F-039 Link Editing / Activation.

use editxr_core::link_editing::{
    build_link_update_transaction, find_link_at_offset, parse_links_in_line, validate_link_target,
    LinkKind, LinkValidationError,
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
fn link_editing_preserves_canonical_source_and_revision() {
    // F-039-UBI-01: The system shall implement Link Editing / Activation without
    // bypassing the canonical rope, workspace identity, capability policy,
    // revision checks, or single-writer reducer.
    let initial_text = "See [Documentation](https://editxr.org) for details.";
    let (mut doc, mut anchors) = make_doc_state(initial_text, 0);
    assert_eq!(doc.revision().get(), 0);

    let links = parse_links_in_line(initial_text);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].text, "Documentation");
    assert_eq!(links[0].target, "https://editxr.org");

    let found = find_link_at_offset(initial_text, 10).expect("link found at cursor");
    assert_eq!(found.text, "Documentation");

    let tx = build_link_update_transaction(
        0,
        &found,
        "User Guide",
        "https://editxr.dev/guide",
        doc.revision(),
        &mut anchors,
    )
    .expect("build link update tx");

    let prep = doc
        .prepare_forward_publication(&tx, &anchors)
        .expect("prepare");
    let outcome = doc
        .finalize_publication(prep, &mut anchors)
        .expect("finalize");

    assert_eq!(doc.revision().get(), 1);
    assert_eq!(outcome.commit.revision, BufferRevision::from_u64(1));
    assert_eq!(
        doc.rope().to_bytes(),
        b"See [User Guide](https://editxr.dev/guide) for details.".as_slice()
    );

    // Undo restores original bytes with single-step undo and monotonic revision increment
    let undo_outcome = doc.undo(&mut anchors).expect("undo");
    match undo_outcome {
        editxr_document::HistoryOutcome::Committed { result, .. } => {
            assert_eq!(result.revision, BufferRevision::from_u64(2));
        }
        other => panic!("expected Committed, got {other:?}"),
    }
    assert_eq!(doc.revision().get(), 2);
    assert_eq!(doc.rope().to_bytes(), initial_text.as_bytes());
}

#[test]
fn link_editing_failed_preconditions_preserves_canonical_state() {
    // F-039-UNW-01: If Link Editing / Activation cannot complete its preconditions
    // or external effects, the system shall preserve the last valid canonical
    // document state and report the failure without partial mutation.
    let text = "Check [Safe Link](https://example.com) now.";
    let (doc, mut anchors) = make_doc_state(text, 5);
    let rev_before = doc.revision();
    let bytes_before = doc.rope().to_bytes();

    let link = find_link_at_offset(text, 10).expect("found link");

    // Precondition failure 1: Disallowed scheme javascript:
    let err_js = build_link_update_transaction(
        0,
        &link,
        "Bad",
        "javascript:alert(1)",
        doc.revision(),
        &mut anchors,
    );
    assert!(matches!(
        err_js,
        Err(LinkValidationError::DisallowedScheme(_))
    ));

    // Precondition failure 2: Disallowed scheme data:
    let err_data = build_link_update_transaction(
        0,
        &link,
        "Bad",
        "data:text/html,evil",
        doc.revision(),
        &mut anchors,
    );
    assert!(matches!(
        err_data,
        Err(LinkValidationError::DisallowedScheme(_))
    ));

    // Precondition failure 3: Empty target
    let err_empty =
        build_link_update_transaction(0, &link, "Empty", "   ", doc.revision(), &mut anchors);
    assert!(matches!(err_empty, Err(LinkValidationError::EmptyTarget)));

    // Precondition failure 4: Cursor not on a link
    let no_link = find_link_at_offset(text, 0);
    assert!(no_link.is_none());

    // Document state remains untouched
    assert_eq!(doc.revision(), rev_before);
    assert_eq!(doc.rope().to_bytes(), bytes_before);
}

#[test]
fn link_activation_validates_safe_targets() {
    assert_eq!(
        validate_link_target("https://editxr.org").unwrap(),
        LinkKind::Web("https://editxr.org".to_string())
    );
    assert_eq!(
        validate_link_target("http://localhost:8080").unwrap(),
        LinkKind::Web("http://localhost:8080".to_string())
    );
    assert_eq!(
        validate_link_target("docs/architecture.md").unwrap(),
        LinkKind::LocalPath("docs/architecture.md".to_string())
    );
    assert_eq!(
        validate_link_target("#heading-anchor").unwrap(),
        LinkKind::Anchor("#heading-anchor".to_string())
    );
    assert_eq!(
        validate_link_target("mailto:team@editxr.org").unwrap(),
        LinkKind::Mailto("mailto:team@editxr.org".to_string())
    );
}
