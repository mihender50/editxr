//! Replace-all transaction endpoints must not take ownership of existing anchors.

use editxr_core::find_replace::build_replace_all_transaction;
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRange, AnchorResolver, AnchorTable, BufferRevision,
    DocumentRope, DocumentState, EditOp, LogicalPosition,
};

fn anchor(id: &str, offset: usize, affinity: Affinity) -> Anchor {
    Anchor {
        id: AnchorId(id.to_owned()),
        affinity,
        position: LogicalPosition::ByteOffset(offset),
    }
}

fn replacement_ranges(ops: &[EditOp]) -> Vec<AnchorRange> {
    ops.iter()
        .map(|op| match op {
            EditOp::ReplaceRange { range, .. } => range.clone(),
            other => panic!("unexpected replace-all operation: {other:?}"),
        })
        .collect()
}

// traceability: untraced - issue #253 library transaction identity regression; spec forbids feature-manifest/reach edits
#[test]
fn historical_endpoint_collisions_preserve_anchors_and_commit_unicode_matches() {
    let mut doc = DocumentState::new(DocumentRope::from_bytes("a猫-a猫".as_bytes()).unwrap());
    let mut anchors = AnchorTable::new();
    // These occupy different positions and both affinities, so replacing either
    // historical spelling would silently change caller-owned state.
    for existing in [
        anchor("replace_start_0_1", 0, Affinity::After),
        anchor("replace_end_0_4", 9, Affinity::Before),
        anchor("replace_start_1_6", 5, Affinity::Before),
        anchor("replace_end_1_9", 0, Affinity::After),
    ] {
        anchors.insert_anchor(existing);
    }
    let before = anchors.clone();

    let tx = build_replace_all_transaction(doc.rope(), doc.revision(), &mut anchors, "猫", "X")
        .expect("two Unicode matches should produce a transaction");

    let ranges = replacement_ranges(&tx.ops);
    let mut existing_only = anchors.clone();
    for id in ranges
        .iter()
        .flat_map(|range| [&range.start.anchor_id, &range.end.anchor_id])
    {
        existing_only.remove(id);
    }
    assert_eq!(
        existing_only, before,
        "building must not rebind existing anchors"
    );
    assert_eq!(ranges.len(), 2);
    assert_eq!(
        ranges
            .iter()
            .map(|range| (
                anchors.resolve(&range.start.anchor_id),
                anchors.resolve(&range.end.anchor_id)
            ))
            .collect::<Vec<_>>(),
        vec![
            (
                Some(LogicalPosition::ByteOffset(1)),
                Some(LogicalPosition::ByteOffset(4))
            ),
            (
                Some(LogicalPosition::ByteOffset(6)),
                Some(LogicalPosition::ByteOffset(9))
            ),
        ]
    );
    let endpoint_ids = ranges
        .iter()
        .flat_map(|range| [&range.start.anchor_id, &range.end.anchor_id])
        .collect::<Vec<_>>();
    assert_eq!(endpoint_ids.len(), 4);
    assert_eq!(
        endpoint_ids
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        4,
        "all endpoints in one transaction must be distinct"
    );

    let prepared = doc
        .prepare_forward_publication(&tx, &anchors)
        .expect("prepare replacement through canonical publication");
    doc.finalize_publication(prepared, &mut anchors)
        .expect("finalize replacement through canonical publication");
    assert_eq!(doc.rope().to_bytes(), "aX-aX".as_bytes());
}

// traceability: untraced - issue #253 library transaction identity regression; spec forbids feature-manifest/reach edits
#[test]
fn repeated_builds_keep_prior_endpoints_and_refusals_add_nothing() {
    let rope = DocumentRope::from_bytes("éx éx".as_bytes()).unwrap();
    let doc = DocumentState::new(rope.clone());
    let mut anchors = AnchorTable::new();
    let first = build_replace_all_transaction(doc.rope(), doc.revision(), &mut anchors, "x", "y")
        .expect("first staged transaction");
    let first_ranges = replacement_ranges(&first.ops);
    let first_bindings = first_ranges
        .iter()
        .map(|range| {
            (
                range.start.anchor_id.clone(),
                anchors.resolve(&range.start.anchor_id),
                range.end.anchor_id.clone(),
                anchors.resolve(&range.end.anchor_id),
            )
        })
        .collect::<Vec<_>>();

    let second = build_replace_all_transaction(doc.rope(), doc.revision(), &mut anchors, "x", "z")
        .expect("second staged transaction");
    let second_ranges = replacement_ranges(&second.ops);
    let second_ids = second_ranges
        .iter()
        .flat_map(|range| [&range.start.anchor_id, &range.end.anchor_id])
        .collect::<std::collections::HashSet<_>>();
    assert!(
        first_ranges
            .iter()
            .flat_map(|range| [&range.start.anchor_id, &range.end.anchor_id])
            .all(|id| !second_ids.contains(id)),
        "a later staged build must not reuse earlier transaction endpoints"
    );
    for (start_id, start_pos, end_id, end_pos) in first_bindings {
        assert_eq!(anchors.resolve(&start_id), start_pos);
        assert_eq!(anchors.resolve(&end_id), end_pos);
    }

    let before_refusals = anchors.clone();
    let canonical_before = doc.rope().to_bytes();
    let revision_before = doc.revision();
    assert!(
        build_replace_all_transaction(doc.rope(), doc.revision(), &mut anchors, "", "q").is_none()
    );
    assert!(build_replace_all_transaction(
        doc.rope(),
        doc.revision(),
        &mut anchors,
        "missing",
        "q"
    )
    .is_none());
    let truncated = DocumentRope::from_bytes("x".repeat(10_001).as_bytes()).unwrap();
    assert!(build_replace_all_transaction(
        &truncated,
        BufferRevision::from_u64(0),
        &mut anchors,
        "x",
        "q"
    )
    .is_none());
    assert_eq!(
        anchors, before_refusals,
        "refusal paths must not add or rebind anchors"
    );
    assert_eq!(doc.rope().to_bytes(), canonical_before);
    assert_eq!(doc.revision(), revision_before);
}

// traceability: untraced - issue #253 library transaction identity regression; spec forbids feature-manifest/reach edits
#[test]
fn generated_namespace_collisions_are_skipped_without_rebinding() {
    let rope = DocumentRope::from_bytes("a猫".as_bytes()).unwrap();
    let mut anchors = AnchorTable::new();
    for existing in [
        anchor("replace_all_ns0_start_0_1", 0, Affinity::After),
        anchor("replace_all_ns0_end_0_4", 4, Affinity::Before),
    ] {
        anchors.insert_anchor(existing);
    }
    let before = anchors.clone();

    let tx =
        build_replace_all_transaction(&rope, BufferRevision::from_u64(0), &mut anchors, "猫", "X")
            .expect("planner should skip occupied candidate IDs");

    let ranges = replacement_ranges(&tx.ops);
    let mut existing_only = anchors.clone();
    for id in ranges
        .iter()
        .flat_map(|range| [&range.start.anchor_id, &range.end.anchor_id])
    {
        existing_only.remove(id);
    }
    assert_eq!(
        existing_only, before,
        "occupied namespace IDs must remain unchanged"
    );
    let [range] = ranges.as_slice() else {
        panic!("expected exactly one replacement range")
    };
    assert_eq!(
        anchors.resolve(&range.start.anchor_id),
        Some(LogicalPosition::ByteOffset(1))
    );
    assert_eq!(
        anchors.resolve(&range.end.anchor_id),
        Some(LogicalPosition::ByteOffset(4))
    );
    assert_ne!(range.start.anchor_id.0, "replace_all_ns0_start_0_1");
    assert_ne!(range.end.anchor_id.0, "replace_all_ns0_end_0_4");
}

// traceability: untraced - issue #253 library transaction identity regression; spec forbids feature-manifest/reach edits
#[test]
fn exhausted_namespace_refuses_without_partial_anchor_insertion() {
    let rope = DocumentRope::from_bytes("a猫".as_bytes()).unwrap();
    let mut anchors = AnchorTable::new();
    for namespace in 0..64 {
        anchors.insert_anchor(anchor(
            &format!("replace_all_ns{namespace}_start_0_1"),
            0,
            if namespace % 2 == 0 {
                Affinity::Before
            } else {
                Affinity::After
            },
        ));
    }
    let before = anchors.clone();

    let tx =
        build_replace_all_transaction(&rope, BufferRevision::from_u64(0), &mut anchors, "猫", "X");

    assert!(
        tx.is_none(),
        "a fully occupied bounded namespace must refuse"
    );
    assert_eq!(
        anchors, before,
        "failed planning must not insert partial endpoints"
    );
}
