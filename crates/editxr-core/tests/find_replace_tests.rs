//! Tests for F-036 Find / Replace / Go-To.

use editxr_core::find::{
    next_match_after_capped, outcome_notice, prompt_step_for_key, FindStep, FindTarget,
};
use editxr_core::find_replace::{
    build_replace_all_transaction, find_canonical_matches, find_canonical_matches_capped,
    validate_goto, MAX_FIND_MATCHES,
};
use editxr_document::{
    Anchor, AnchorId, AnchorTable, BufferRevision, DocumentRope, DocumentState, LogicalPosition,
};

fn make_doc_state(content: &str, target_rev: u64) -> (DocumentState, AnchorTable) {
    let mut doc = DocumentState::new(DocumentRope::from_bytes(content.as_bytes()).unwrap());
    let mut anchors = AnchorTable::new();
    let _ = anchors.insert_anchor(Anchor {
        id: AnchorId("root".into()),
        affinity: editxr_document::Affinity::After,
        position: LogicalPosition::ByteOffset(0),
    });

    // Advance revision to target_rev if needed
    for i in 1..=target_rev {
        let rev = doc.revision();
        let tx = editxr_document::Transaction {
            id: editxr_document::TransactionId(format!("tx-{i}")),
            base_revision: rev,
            metadata: editxr_document::TransactionMetadata::default(),
            origin: editxr_document::MutationOrigin::Agent {
                client_id: editxr_document::ClientId("user".into()),
            },
            ops: vec![editxr_document::EditOp::InsertText {
                at: editxr_document::AnchorRef {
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
fn find_replace_preserves_canonical_source_and_revision() {
    // F-036-UBI-01: The system shall implement Find / Replace / Go-To without
    // bypassing the canonical rope, workspace identity, capability policy,
    // revision checks, or single-writer reducer.
    let (mut doc, mut anchors) = make_doc_state("The quick brown fox", 0);
    let rev_before = doc.revision();
    let bytes_before = doc.rope().to_bytes();

    // Find operation does NOT mutate document or revision
    let matches = find_canonical_matches(doc.rope(), "brown");
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].byte_start, 10);
    assert_eq!(matches[0].byte_end, 15);
    assert_eq!(doc.revision(), rev_before);
    assert_eq!(doc.rope().to_bytes(), bytes_before);

    // Go-to validation does NOT mutate document or revision
    let target_offset = validate_goto(doc.rope(), 1);
    assert_eq!(target_offset, Some(0));
    assert_eq!(doc.revision(), rev_before);
    assert_eq!(doc.rope().to_bytes(), bytes_before);

    // Replace operation creates a transaction that commits through single-writer DocumentState
    let tx = build_replace_all_transaction(doc.rope(), doc.revision(), &mut anchors, "fox", "cat")
        .expect("build tx");
    let prep = doc
        .prepare_forward_publication(&tx, &anchors)
        .expect("prepare");
    let _ = doc
        .finalize_publication(prep, &mut anchors)
        .expect("finalize");

    assert_eq!(doc.revision().get(), 1);
    assert_eq!(doc.rope().to_bytes(), b"The quick brown cat".as_slice());
}

#[test]
fn find_replace_failed_preconditions_preserves_canonical_state() {
    // F-036-UNW-01: If Find / Replace / Go-To cannot complete its preconditions
    // or external effects, the system shall preserve the last valid canonical
    // document state and report the failure without partial mutation.
    let (doc, mut anchors) = make_doc_state("Stable Content", 5);
    let rev_before = doc.revision();
    let bytes_before = doc.rope().to_bytes();

    // Search for nonexistent pattern returns empty without mutation
    let matches = find_canonical_matches(doc.rope(), "nonexistent");
    assert_eq!(matches, [] as [editxr_core::find_replace::SearchMatch; 0]);
    assert_eq!(doc.revision(), rev_before);
    assert_eq!(doc.rope().to_bytes(), bytes_before);

    // Replace with empty from-pattern returns None without mutation
    let res =
        build_replace_all_transaction(doc.rope(), doc.revision(), &mut anchors, "", "replacement");
    assert!(res.is_none());
    assert_eq!(doc.revision(), rev_before);
    assert_eq!(doc.rope().to_bytes(), bytes_before);

    // Go-to line out of bounds returns None
    assert!(validate_goto(doc.rope(), 999).is_none());
    assert!(validate_goto(doc.rope(), 0).is_none());
    assert_eq!(doc.revision(), rev_before);
    assert_eq!(doc.rope().to_bytes(), bytes_before);
}

#[test]
fn scenario_search_canonical_markdown_delimiter() {
    // Scenario: Search canonical Markdown delimiter
    // Given the source is "**bold**"
    let rope = DocumentRope::from_bytes(b"**bold**").unwrap();

    // When the user presses Ctrl+F and enters "**"
    let matches = find_canonical_matches(&rope, "**");

    // Then the search engine shall find two canonical-source matches
    assert_eq!(matches.len(), 2);
    assert_eq!(matches[0].byte_start, 0);
    assert_eq!(matches[0].byte_end, 2);
    assert_eq!(matches[1].byte_start, 6);
    assert_eq!(matches[1].byte_end, 8);

    // And the projection shall map both matches to the owning bold construct
    assert_eq!(matches[0].owning_construct.as_deref(), Some("bold"));
    assert_eq!(matches[1].owning_construct.as_deref(), Some("bold"));

    // And the source and buffer revision shall remain unchanged
    assert_eq!(rope.to_bytes(), b"**bold**".as_slice());
}

#[test]
fn scenario_replace_all_uses_one_snapshot_and_one_transaction() {
    // Scenario: Replace all uses one snapshot and one transaction
    // Given the source is "cat cat cat"
    // And the buffer revision is 8
    let (mut doc, mut anchors) = make_doc_state("cat cat cat", 8);
    assert_eq!(doc.revision().get(), 8);
    assert_eq!(doc.rope().to_bytes(), b"cat cat cat".as_slice());

    // When Replace All replaces literal "cat" with "dog"
    let tx = build_replace_all_transaction(doc.rope(), doc.revision(), &mut anchors, "cat", "dog")
        .expect("build replace-all transaction");

    // Then the transaction is committed in exactly one commit
    let prepared = doc
        .prepare_forward_publication(&tx, &anchors)
        .expect("prepare forward publication");
    let outcome = doc
        .finalize_publication(prepared, &mut anchors)
        .expect("finalize publication");

    // Then the source shall be "dog dog dog"
    assert_eq!(doc.rope().to_bytes(), b"dog dog dog".as_slice());
    // And the buffer revision shall be 9
    assert_eq!(doc.revision().get(), 9);
    assert_eq!(outcome.commit.revision, BufferRevision::from_u64(9));

    // And Undo shall restore "cat cat cat" in one undo operation
    let undo_outcome = doc.undo(&mut anchors).expect("undo");

    assert_eq!(doc.rope().to_bytes(), b"cat cat cat".as_slice());
    assert_eq!(doc.revision().get(), 10);
    assert!(matches!(
        undo_outcome,
        editxr_document::HistoryOutcome::Committed { .. }
    ));
}

fn rope_of(s: &str) -> DocumentRope {
    DocumentRope::from_bytes(s.as_bytes()).unwrap()
}

// traceability: untraced - R935-FINDB-01 hardening of shipped F-036 Find, spec in lanes backlog r935 (no EARS manifest row yet)
#[test]
fn find_prompt_ignores_key_that_would_exceed_256_byte_query() {
    let at255 = "a".repeat(255);
    assert_eq!(
        prompt_step_for_key("b", &at255),
        FindStep::Edit("a".repeat(255) + "b")
    );
    let at256 = "a".repeat(256);
    assert_eq!(prompt_step_for_key("b", &at256), FindStep::Ignore);
    assert_eq!(prompt_step_for_key("space", &at256), FindStep::Ignore);
    assert_eq!(
        prompt_step_for_key("space", &at255),
        FindStep::Edit("a".repeat(255) + " ")
    );
    let at257 = "a".repeat(257);
    assert_eq!(prompt_step_for_key("b", &at257), FindStep::Ignore);
}

// traceability: untraced - R935-FINDB-01 hardening of shipped F-036 Find, spec in lanes backlog r935 (no EARS manifest row yet)
#[test]
fn find_prompt_never_splits_multibyte_char_at_query_bound() {
    let at255 = "a".repeat(255);
    assert_eq!(prompt_step_for_key("\u{e9}", &at255), FindStep::Ignore);
    let at254 = "a".repeat(254);
    match prompt_step_for_key("\u{e9}", &at254) {
        FindStep::Edit(q) => assert_eq!(q.len(), 256),
        other => panic!("expected edit, got {other:?}"),
    }
}

// traceability: untraced - R935-FINDB-01 hardening of shipped F-036 Find, spec in lanes backlog r935 (no EARS manifest row yet)
#[test]
fn find_prompt_backspace_still_works_at_query_bound() {
    let at256 = "a".repeat(256);
    assert_eq!(
        prompt_step_for_key("backspace", &at256),
        FindStep::Edit("a".repeat(255))
    );
}

// traceability: untraced - R935-FINDB-02 hardening of shipped F-036 Find, spec in lanes backlog r935 (no EARS manifest row yet)
#[test]
fn find_capped_returns_first_10000_matches_in_order() {
    let rope = rope_of(&"a".repeat(10_001));
    let found = find_canonical_matches_capped(&rope, "a");
    assert_eq!(MAX_FIND_MATCHES, 10_000);
    assert_eq!(found.matches.len(), 10_000);
    assert!(found.truncated);
    assert_eq!(found.matches[0].byte_start, 0);
    assert_eq!(found.matches[9_999].byte_start, 9_999);
    assert!(found
        .matches
        .windows(2)
        .all(|w| w[0].byte_start < w[1].byte_start));
    let one = find_canonical_matches_capped(&rope_of("a"), "a");
    assert_eq!((one.matches.len(), one.truncated), (1, false));
    let none = find_canonical_matches_capped(&rope_of("a"), "z");
    assert_eq!((none.matches.len(), none.truncated), (0, false));
    let empty = find_canonical_matches_capped(&rope_of("a"), "");
    assert_eq!((empty.matches.len(), empty.truncated), (0, false));
}

// traceability: untraced - R935-FINDB-02 hardening of shipped F-036 Find, spec in lanes backlog r935 (no EARS manifest row yet)
#[test]
fn find_capped_at_exactly_10000_is_not_truncated() {
    let found = find_canonical_matches_capped(&rope_of(&"a".repeat(10_000)), "a");
    assert_eq!(found.matches.len(), 10_000);
    assert!(!found.truncated);
    let below = find_canonical_matches_capped(&rope_of(&"a".repeat(9_999)), "a");
    assert_eq!((below.matches.len(), below.truncated), (9_999, false));
}

// traceability: untraced - R935-FINDB-02 hardening of shipped F-036 Find, spec in lanes backlog r935 (no EARS manifest row yet)
#[test]
fn find_capped_keeps_non_overlap_multibyte_and_crlf_behaviour() {
    let overlap = find_canonical_matches_capped(&rope_of("aaaa"), "aa");
    assert_eq!(overlap.matches.len(), 2);
    let multi = find_canonical_matches_capped(&rope_of("\u{e9}x\u{e9}"), "\u{e9}");
    assert_eq!(multi.matches.len(), 2);
    assert_eq!(multi.matches[1].byte_start, 3);
    let crlf = find_canonical_matches_capped(&rope_of("a\r\nb\r\na"), "a");
    assert_eq!(crlf.matches.len(), 2);
    assert_eq!(crlf.matches[1].byte_start, 6);
    let crlf_needle = find_canonical_matches_capped(&rope_of("a\r\nb\r\n"), "\r\n");
    assert_eq!(crlf_needle.matches.len(), 2);
}

// traceability: untraced - R935-FINDB-02 hardening of shipped F-036 Find, spec in lanes backlog r935 (no EARS manifest row yet)
#[test]
fn find_canonical_matches_wrapper_matches_capped_vector() {
    let rope = rope_of(&"ab".repeat(10_050));
    assert_eq!(
        find_canonical_matches(&rope, "ab"),
        find_canonical_matches_capped(&rope, "ab").matches
    );
    assert_eq!(find_canonical_matches(&rope, "ab").len(), 10_000);
}

// traceability: untraced - R935-FINDB-03 hardening of shipped F-036 Find, spec in lanes backlog r935 (no EARS manifest row yet)
#[test]
fn find_outcome_notice_marks_capped_total_with_plus() {
    let found = find_canonical_matches_capped(&rope_of(&"a".repeat(10_001)), "a");
    let t = next_match_after_capped(&found.matches, 0, found.truncated).unwrap();
    assert_eq!((t.ordinal, t.total, t.total_capped), (2, 10_000, true));
    assert_eq!(outcome_notice("a", Some(&t)), "Match 2 of 10000+");
    let w = next_match_after_capped(&found.matches, 99_999, found.truncated).unwrap();
    assert_eq!(
        outcome_notice("a", Some(&w)),
        "Match 1 of 10000+ (wrapped to the top)"
    );
}

// traceability: untraced - R935-FINDB-03 hardening of shipped F-036 Find, spec in lanes backlog r935 (no EARS manifest row yet)
#[test]
fn find_outcome_notice_uncapped_strings_unchanged() {
    let found = find_canonical_matches_capped(&rope_of(&"a".repeat(10_000)), "a");
    let t = next_match_after_capped(&found.matches, 0, found.truncated).unwrap();
    assert_eq!(outcome_notice("a", Some(&t)), "Match 2 of 10000");
    let w = FindTarget {
        byte_start: 0,
        ordinal: 1,
        total: 3,
        total_capped: false,
        wrapped: true,
    };
    assert_eq!(
        outcome_notice("a", Some(&w)),
        "Match 1 of 3 (wrapped to the top)"
    );
}

// traceability: untraced - R935-FINDB-04 hardening of shipped F-036 Find, spec in lanes backlog r935 (no EARS manifest row yet)
#[test]
fn replace_all_returns_none_for_truncated_matches_and_inserts_no_anchors() {
    let (doc, mut anchors) = make_doc_state(&"a".repeat(10_001), 0);
    let before = format!("{anchors:?}");
    let tx = build_replace_all_transaction(doc.rope(), doc.revision(), &mut anchors, "a", "b");
    assert!(tx.is_none());
    assert_eq!(format!("{anchors:?}"), before);

    let (doc, mut anchors) = make_doc_state(&"a".repeat(10_000), 0);
    let tx = build_replace_all_transaction(doc.rope(), doc.revision(), &mut anchors, "a", "b");
    assert_eq!(tx.expect("exact cap still builds").ops.len(), 10_000);
}

// traceability: untraced - R935-FINDB-05 hardening of shipped F-036 Find, spec in lanes backlog r935 (no EARS manifest row yet)
#[test]
fn find_never_changes_revision_or_bytes_even_when_capped() {
    let (doc, _anchors) = make_doc_state(&"a".repeat(10_001), 0);
    let rev = doc.revision();
    let bytes = doc.rope().to_bytes();
    let found = find_canonical_matches_capped(doc.rope(), "a");
    assert!(found.truncated);
    assert_eq!(doc.revision(), rev);
    assert_eq!(doc.rope().to_bytes(), bytes);
}
