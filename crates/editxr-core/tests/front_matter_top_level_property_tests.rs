//! #253 hardening tests: a property setter must not cross a YAML mapping boundary.

use editxr_core::front_matter::{build_set_property_transaction, FrontMatterError};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorResolver, AnchorTable, BufferRevision, DocumentRope,
    DocumentState, LogicalPosition,
};

fn apply_property(source: &str, key: &str, value: &str) -> (DocumentState, AnchorTable) {
    let mut doc = DocumentState::new(DocumentRope::from_bytes(source.as_bytes()).unwrap());
    let mut anchors = AnchorTable::new();
    let body_offset = source.find("Body").expect("fixture body");
    anchors.insert_anchor(Anchor {
        id: AnchorId("body".into()),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(body_offset),
    });

    let transaction =
        build_set_property_transaction(source, key, value, doc.revision(), &mut anchors)
            .expect("property transaction");
    let prepared = doc
        .prepare_forward_publication(&transaction, &anchors)
        .expect("prepare property transaction");
    let outcome = doc
        .finalize_publication(prepared, &mut anchors)
        .expect("publish property transaction");
    assert_eq!(outcome.commit.revision, BufferRevision::from_u64(1));
    (doc, anchors)
}

fn assert_applied(source: &str, expected: &str) {
    let (doc, anchors) = apply_property(source, "title", "updated");
    assert_eq!(doc.revision(), BufferRevision::from_u64(1));
    assert_eq!(doc.rope().to_bytes(), expected.as_bytes());
    assert_eq!(
        anchors.resolve(&AnchorId("body".into())),
        Some(LogicalPosition::ByteOffset(
            expected.find("Body").expect("expected body")
        )),
        "the body anchor follows the replaced front matter"
    );
}

// traceability: untraced - issue #253 local setter hardening; no feature-manifest edit is authorized by the slice spec
#[test]
fn nested_before_root_updates_only_root_and_preserves_document_state() {
    let source = "---\nmetadata:\n  title: child\ntitle: root\nother: kept\n---\nBody\n";
    let expected = "---\nmetadata:\n  title: child\ntitle: updated\nother: kept\n---\nBody\n";
    assert_applied(source, expected);
}

// traceability: untraced - issue #253 local setter hardening; no feature-manifest edit is authorized by the slice spec
#[test]
fn nested_only_same_name_appends_root_and_preserves_space_and_tab_indentation() {
    let source = "---\nmetadata:\n  title: child\n\t title: tab child\n  author: kept\n---\nBody\n";
    let expected = "---\nmetadata:\n  title: child\n\t title: tab child\n  author: kept\ntitle: updated\n---\nBody\n";
    assert_applied(source, expected);
}

// traceability: untraced - issue #253 local setter hardening; no feature-manifest edit is authorized by the slice spec
#[test]
fn root_update_and_invalid_or_unclosed_refusals_keep_legacy_controls() {
    let root = "---\ntitle: original\nother: kept\n---\nBody\n";
    let expected = "---\ntitle: updated\nother: kept\n---\nBody\n";
    assert_applied(root, expected);

    let source = "---\ntitle: original\n---\nBody\n";
    let doc = DocumentState::new(DocumentRope::from_bytes(source.as_bytes()).unwrap());
    let mut anchors = AnchorTable::new();
    anchors.insert_byte_offset("body", source.find("Body").unwrap());
    let before = anchors.clone();
    assert!(matches!(
        build_set_property_transaction(source, "bad:key", "value", doc.revision(), &mut anchors,),
        Err(FrontMatterError::InvalidSyntax(_))
    ));
    assert_eq!(
        anchors, before,
        "invalid key refusal leaves anchors unchanged"
    );

    let unclosed = "---\ntitle: original\nBody\n";
    let mut unclosed_anchors = AnchorTable::new();
    unclosed_anchors.insert_byte_offset("body", unclosed.find("Body").unwrap());
    let unclosed_before = unclosed_anchors.clone();
    assert_eq!(
        build_set_property_transaction(
            unclosed,
            "title",
            "updated",
            doc.revision(),
            &mut unclosed_anchors,
        ),
        Err(FrontMatterError::UnclosedFrontMatter)
    );
    assert_eq!(
        unclosed_anchors, unclosed_before,
        "unclosed block refusal leaves anchors unchanged"
    );
}
