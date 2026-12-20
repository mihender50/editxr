//! Replace-all with byte-identical `from` and `to` is a no-op (Refs #253).
//!
//! The builder is a library API with no production caller outside its own
//! module and tests, so these tests drive the real builder and then follow its
//! result through the real `DocumentState` publication path, the way any caller
//! would.

use editxr_core::find_replace::{build_replace_all_transaction, find_canonical_matches};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorTable, BufferRevision, DocumentRope, DocumentState,
    HistoryOutcome, LogicalPosition, Transaction,
};

fn state_of(text: &str) -> DocumentState {
    DocumentState::new(DocumentRope::from_bytes(text.as_bytes()).unwrap())
}

/// Unrelated caller-owned anchors, in both affinities, that a replace-all must
/// leave exactly as supplied when it refuses.
fn seeded_anchors() -> AnchorTable {
    let mut anchors = AnchorTable::new();
    for (id, offset, affinity) in [
        ("caller_a", 0, Affinity::Before),
        ("caller_b", 1, Affinity::After),
    ] {
        anchors.insert_anchor(Anchor {
            id: AnchorId(id.to_owned()),
            affinity,
            position: LogicalPosition::ByteOffset(offset),
        });
    }
    anchors
}

/// Commits `tx` through the canonical publication path.
fn commit(doc: &mut DocumentState, anchors: &mut AnchorTable, tx: &Transaction) {
    let prepared = doc
        .prepare_forward_publication(tx, anchors)
        .expect("prepare forward publication");
    doc.finalize_publication(prepared, anchors)
        .expect("finalize publication");
}

// traceability: untraced - slice-local contract: replace-all identity is a no-op (EX-253), library builder only, no manifest/reach edit
#[test]
fn iar_01_identity_no_transaction_or_anchors() {
    // ASCII, a combining sequence and CRLF: each identity pattern really occurs
    // in the source, so a None cannot be explained by "no match".
    let cases: [(&str, &str); 3] = [
        ("cat dog cat", "cat"),
        ("cafe\u{301} e\u{301}", "e\u{301}"),
        ("one\r\ntwo\r\nthree", "\r\n"),
    ];
    for (source, pattern) in cases {
        let doc = state_of(source);
        assert!(
            !find_canonical_matches(doc.rope(), pattern).is_empty(),
            "fixture must contain the identity pattern {pattern:?}"
        );
        let mut anchors = seeded_anchors();
        let anchors_before = anchors.clone();

        let built = build_replace_all_transaction(
            doc.rope(),
            doc.revision(),
            &mut anchors,
            pattern,
            pattern,
        );

        assert!(
            built.is_none(),
            "identity replace {pattern:?} -> {pattern:?} must build no transaction"
        );
        assert_eq!(
            anchors, anchors_before,
            "identity replace {pattern:?} must leave the supplied anchor table unchanged"
        );
    }
}

// traceability: untraced - slice-local contract: replace-all identity is a no-op (EX-253), library builder only, no manifest/reach edit
#[test]
fn iar_02_identity_keeps_dirty_revision_and_undo_state() {
    // Dirty state with existing history: one real replacement already committed.
    let mut dirty = state_of("cat dog cat");
    let mut dirty_anchors = seeded_anchors();
    let first = build_replace_all_transaction(
        dirty.rope(),
        dirty.revision(),
        &mut dirty_anchors,
        "dog",
        "emu",
    )
    .expect("real replacement builds");
    commit(&mut dirty, &mut dirty_anchors, &first);
    assert!(!dirty.is_clean());
    assert_eq!(dirty.history().applied().len(), 1);

    // Clean state: a fresh document, and a saved one.
    let clean = state_of("cat dog cat");
    let mut saved = state_of("cat dog cat");
    let mut saved_anchors = seeded_anchors();
    let bump = build_replace_all_transaction(
        saved.rope(),
        saved.revision(),
        &mut saved_anchors,
        "dog",
        "emu",
    )
    .expect("real replacement builds");
    commit(&mut saved, &mut saved_anchors, &bump);
    saved.mark_saved(saved.revision()).expect("mark saved");
    assert!(saved.is_clean());

    for (label, mut doc) in [("dirty", dirty), ("fresh", clean), ("saved", saved)] {
        let mut anchors = seeded_anchors();
        let anchors_before = anchors.clone();
        let bytes_before = doc.rope().to_bytes();
        let revision_before: BufferRevision = doc.revision();
        let saved_before = doc.saved_revision();
        let clean_before = doc.is_clean();
        let history_before = doc.history().clone();

        // Follow the builder result exactly as a caller would.
        if let Some(tx) =
            build_replace_all_transaction(doc.rope(), doc.revision(), &mut anchors, "cat", "cat")
        {
            commit(&mut doc, &mut anchors, &tx);
        }

        assert_eq!(doc.rope().to_bytes(), bytes_before, "{label}: source bytes");
        assert_eq!(doc.revision(), revision_before, "{label}: revision");
        assert_eq!(
            doc.saved_revision(),
            saved_before,
            "{label}: saved revision"
        );
        assert_eq!(doc.is_clean(), clean_before, "{label}: clean/dirty state");
        assert_eq!(*doc.history(), history_before, "{label}: undo/redo history");
        assert_eq!(anchors, anchors_before, "{label}: anchor table");
    }
}

// traceability: untraced - slice-local contract: replace-all identity is a no-op (EX-253), library builder only, no manifest/reach edit
#[test]
fn iar_03_real_replacement_still_commits_once_and_undoes() {
    let mut doc = state_of("cat cat");
    let mut anchors = seeded_anchors();
    let tx = build_replace_all_transaction(doc.rope(), doc.revision(), &mut anchors, "cat", "dog")
        .expect("a differing replacement still builds");
    commit(&mut doc, &mut anchors, &tx);
    assert_eq!(doc.rope().to_bytes(), b"dog dog".as_slice());
    assert_eq!(doc.revision().get(), 1, "one commit for all matches");
    assert_eq!(doc.history().applied().len(), 1);
    let undone = doc.undo(&mut anchors).expect("undo");
    assert!(matches!(undone, HistoryOutcome::Committed { .. }));
    assert_eq!(doc.rope().to_bytes(), b"cat cat".as_slice());

    // Visually identical but byte-different text is a real replacement: the
    // composed U+00E9 becomes the decomposed e + U+0301.
    let mut doc = state_of("caf\u{e9}");
    let mut anchors = seeded_anchors();
    let tx = build_replace_all_transaction(
        doc.rope(),
        doc.revision(),
        &mut anchors,
        "\u{e9}",
        "e\u{301}",
    )
    .expect("composed -> decomposed differs in bytes, so it builds");
    commit(&mut doc, &mut anchors, &tx);
    assert_eq!(doc.rope().to_bytes(), "cafe\u{301}".as_bytes());

    // Preexisting refusals (already green on main, unchanged here): no match
    // and empty `from` still return None.
    let doc = state_of("cat");
    let mut anchors = seeded_anchors();
    assert!(
        build_replace_all_transaction(doc.rope(), doc.revision(), &mut anchors, "zzz", "yyy")
            .is_none()
    );
    assert!(
        build_replace_all_transaction(doc.rope(), doc.revision(), &mut anchors, "", "x").is_none()
    );
}
