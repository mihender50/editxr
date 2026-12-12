//! R1100-427-FKC-01..03: Front matter property key control-character refusal
//! before block parsing or anchor insertion, and preservation of control-free
//! Unicode and ASCII property names, colon, empty, and newline refusals,
//! value handling, format detection, and nested-before-root matching.

use editxr_core::front_matter::{
    build_set_property_transaction, parse_front_matter, parse_front_matter_for_edit,
    FrontMatterError, FrontMatterFormat,
};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorResolver, AnchorTable, BufferRevision, DocumentRope,
    DocumentState, EditOp, LogicalPosition, MutationOrigin, Transaction, TransactionId,
    TransactionMetadata,
};

fn seeded_doc_and_anchors(
    content: &str,
    target_rev: u64,
    body_marker: &str,
) -> (DocumentState, AnchorTable) {
    let mut doc = DocumentState::new(DocumentRope::from_bytes(content.as_bytes()).unwrap());
    let mut anchors = AnchorTable::new();
    let body_offset = content.find(body_marker).expect("fixture body marker");
    let _ = anchors.insert_anchor(Anchor {
        id: AnchorId("doc_start".into()),
        affinity: Affinity::Before,
        position: LogicalPosition::ByteOffset(0),
    });
    let _ = anchors.insert_anchor(Anchor {
        id: AnchorId("body_anchor".into()),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(body_offset),
    });
    let _ = anchors.insert_anchor(Anchor {
        id: AnchorId("doc_end".into()),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(content.len()),
    });

    for step in 1..=target_rev {
        let rev = doc.revision();
        let tx = Transaction {
            id: TransactionId(format!("seed-tx-{step}")),
            base_revision: rev,
            metadata: TransactionMetadata::default(),
            origin: MutationOrigin::HumanInput,
            ops: vec![EditOp::InsertText {
                at: editxr_document::AnchorRef {
                    anchor_id: AnchorId("doc_start".into()),
                    affinity: Affinity::Before,
                },
                text: String::new(),
            }],
        };
        let prepared = doc
            .prepare_forward_publication(&tx, &anchors)
            .expect("prepare seed tx");
        let _ = doc
            .finalize_publication(prepared, &mut anchors)
            .expect("finalize seed tx");
    }
    assert_eq!(doc.revision(), BufferRevision::from_u64(target_rev));
    (doc, anchors)
}

fn assert_control_key_refused_without_side_effects(
    source: &str,
    bad_key: &str,
    value: &str,
    target_rev: u64,
    body_marker: &str,
) {
    let (doc, mut anchors) = seeded_doc_and_anchors(source, target_rev, body_marker);
    let expected_anchors = anchors.clone();
    let expected_body_offset = source.find(body_marker).unwrap();

    let result =
        build_set_property_transaction(source, bad_key, value, doc.revision(), &mut anchors);
    assert_eq!(
        result,
        Err(FrontMatterError::InvalidSyntax("Invalid key name".into())),
        "FKC-01: control key {bad_key:?} on source {source:?} must be refused with InvalidSyntax"
    );
    assert_eq!(
        anchors, expected_anchors,
        "FKC-01/02: control key {bad_key:?} must not insert or mutate anchors"
    );
    assert_eq!(
        anchors.len(),
        3,
        "FKC-01/02: anchor count must remain 3 after refusing {bad_key:?}"
    );
    assert_eq!(
        anchors.resolve(&AnchorId("doc_start".into())),
        Some(LogicalPosition::ByteOffset(0))
    );
    assert_eq!(
        anchors.resolve(&AnchorId("body_anchor".into())),
        Some(LogicalPosition::ByteOffset(expected_body_offset))
    );
    assert_eq!(
        anchors.resolve(&AnchorId("doc_end".into())),
        Some(LogicalPosition::ByteOffset(source.len()))
    );
    assert_eq!(
        anchors.resolve(&AnchorId(format!("fm_insert_{target_rev}"))),
        None
    );
    assert_eq!(
        anchors.resolve(&AnchorId(format!("fm_start_{target_rev}"))),
        None
    );
    assert_eq!(
        anchors.resolve(&AnchorId(format!("fm_end_{target_rev}"))),
        None
    );
    assert_eq!(
        doc.revision(),
        BufferRevision::from_u64(target_rev),
        "FKC-02: document revision must remain unchanged after refusing {bad_key:?}"
    );
    assert_eq!(
        doc.rope().to_bytes(),
        source.as_bytes(),
        "FKC-02: canonical document bytes must remain unchanged after refusing {bad_key:?}"
    );
}

// traceability: untraced - issue #427 post-v1 FKC-01..02 front matter control-key refusal; no feature-manifest edit is authorized by the slice spec
// Mutant: crates/editxr-core/src/front_matter.rs::build_set_property_transaction (M1: restore LF-only key.contains('\n') control check; M2: validate only key.trim() for char::is_control; M3: insert an anchor into AnchorTable before returning InvalidSyntax).
#[test]
fn fkc_01_raw_controls_are_refused_before_anchor_writes() {
    let plain_source = "# Heading\nBody line with Crème Brûlée 🦀\n";
    let yaml_source = "---\ntitle: Original Title\nauthor: Alice\n---\n# Heading\nBody line with Crème Brûlée 🦀\n";
    let unclosed_source = "---\ntitle: Broken Block\nBody without closing fence\n";

    let control_keys = [
        // Interior raw controls (CR, tab, NUL, ESC, DEL, and C1 controls)
        "ti\rtle",
        "ti\ttle",
        "ti\0tle",
        "ti\x1btle",
        "ti\x7ftle",
        "ti\u{0085}tle",
        "ti\u{009b}tle",
        // Leading and trailing edge controls on nonempty keys (including CR and tab that str::trim would strip)
        "\rtitle",
        "title\r",
        "\ttitle",
        "title\t",
        "\r\ttitle\t\r",
        "\0title",
        "title\0",
        "\x1btitle",
        "title\x1b",
        "\x7ftitle",
        "title\x7f",
        "\u{0085}title",
        "title\u{009b}",
    ];

    for bad_key in control_keys {
        // 1. Plain document (insert path)
        assert_control_key_refused_without_side_effects(
            plain_source,
            bad_key,
            "Inserted Value",
            4,
            "Body",
        );

        // 2. Existing YAML block (update/append path)
        assert_control_key_refused_without_side_effects(
            yaml_source,
            bad_key,
            "Updated Value",
            7,
            "Body",
        );

        // 3. FKC-01 pre-parse ordering: even when front matter is unclosed, control keys fail with InvalidSyntax before parse_front_matter
        assert_control_key_refused_without_side_effects(
            unclosed_source,
            bad_key,
            "Unclosed Value",
            2,
            "Body",
        );
    }
}

// traceability: untraced - issue #427 post-v1 FKC-03 existing key/value/format/nested-root controls; no feature-manifest edit is authorized by the slice spec
// Mutant: crates/editxr-core/src/front_matter.rs::build_set_property_transaction (M4: reject non-ASCII Unicode keys via !key.is_ascii() in the key admission guard).
#[test]
fn fkc_02_existing_key_and_value_controls_keep_their_contract() {
    let plain_source = "# Plain Document\nBody paragraph.\n";
    let yaml_source = "---\ntitle: Original\nrésumé: Draft\n---\nBody paragraph.\n";

    // 1. Existing empty, whitespace-only, colon, and LF key refusals remain InvalidSyntax without anchor mutation
    for legacy_bad_key in [
        "",
        "   ",
        "\t\n",
        "bad:key",
        ":leading",
        "trailing:",
        "bad\nkey",
        "\nleading",
        "trailing\n",
    ] {
        assert_control_key_refused_without_side_effects(
            plain_source,
            legacy_bad_key,
            "kept",
            3,
            "Body",
        );
        assert_control_key_refused_without_side_effects(
            yaml_source,
            legacy_bad_key,
            "kept",
            5,
            "Body",
        );
    }

    // 2. Control-free Unicode and ASCII keys succeed on insert and update with exact Transaction and DocumentState output;
    // values with colons, tabs, or Unicode remain untouched (values are out of scope of FKC-01..03).
    {
        let (mut doc, mut anchors) = seeded_doc_and_anchors(plain_source, 6, "Body");
        let tx = build_set_property_transaction(
            plain_source,
            "日本語_ключ-1",
            "https://example.com:8443/path\t🦀",
            doc.revision(),
            &mut anchors,
        )
        .expect("control-free Unicode key insert must succeed");
        assert_eq!(tx.id, TransactionId("tx-fm-insert-6".into()));
        assert_eq!(tx.base_revision, BufferRevision::from_u64(6));

        let prepared = doc
            .prepare_forward_publication(&tx, &anchors)
            .expect("prepare insert tx");
        let outcome = doc
            .finalize_publication(prepared, &mut anchors)
            .expect("publish insert tx");
        assert_eq!(outcome.commit.revision, BufferRevision::from_u64(7));
        let expected_inserted =
            "---\n日本語_ключ-1: https://example.com:8443/path\t🦀\n---\n# Plain Document\nBody paragraph.\n";
        assert_eq!(doc.rope().to_bytes(), expected_inserted.as_bytes());
        assert_eq!(
            anchors.resolve(&AnchorId("body_anchor".into())),
            Some(LogicalPosition::ByteOffset(
                expected_inserted.find("Body").unwrap()
            ))
        );
    }

    // 3. Updating existing Unicode and ASCII keys in a YAML block and preserving nested-before-root matching
    {
        let (mut doc, mut anchors) = seeded_doc_and_anchors(yaml_source, 8, "Body");
        let tx = build_set_property_transaction(
            yaml_source,
            "résumé",
            "Published: v2",
            doc.revision(),
            &mut anchors,
        )
        .expect("control-free Unicode key update must succeed");
        assert_eq!(tx.id, TransactionId("tx-fm-update-8".into()));
        let prepared = doc
            .prepare_forward_publication(&tx, &anchors)
            .expect("prepare update tx");
        let outcome = doc
            .finalize_publication(prepared, &mut anchors)
            .expect("publish update tx");
        assert_eq!(outcome.commit.revision, BufferRevision::from_u64(9));
        let expected_updated =
            "---\ntitle: Original\nrésumé: Published: v2\n---\nBody paragraph.\n";
        assert_eq!(doc.rope().to_bytes(), expected_updated.as_bytes());
        assert_eq!(
            anchors.resolve(&AnchorId("body_anchor".into())),
            Some(LogicalPosition::ByteOffset(
                expected_updated.find("Body").unwrap()
            ))
        );
    }

    // 4. Nested-before-root YAML matching and YAML/TOML delimiter compatibility remain unchanged
    assert_nested_root_and_delimiter_controls();
}

fn assert_nested_root_and_delimiter_controls() {
    let nested_source = "---\nmetadata:\n  title: child\ntitle: root\n---\nBody\n";
    let (mut doc, mut anchors) = seeded_doc_and_anchors(nested_source, 1, "Body");
    let tx = build_set_property_transaction(
        nested_source,
        "title",
        "updated-root",
        doc.revision(),
        &mut anchors,
    )
    .expect("root update tx");
    let prepared = doc
        .prepare_forward_publication(&tx, &anchors)
        .expect("prepare nested root tx");
    let _ = doc
        .finalize_publication(prepared, &mut anchors)
        .expect("publish nested root tx");
    let expected_nested = "---\nmetadata:\n  title: child\ntitle: updated-root\n---\nBody\n";
    assert_eq!(doc.rope().to_bytes(), expected_nested.as_bytes());

    let toml_doc = "+++\ntitle = \"Hello\"\n+++\nBody";
    let parsed_toml = parse_front_matter(toml_doc)
        .expect("parse toml")
        .expect("toml block");
    assert_eq!(parsed_toml.format, FrontMatterFormat::Toml);
    assert_eq!(parsed_toml.raw_content, "title = \"Hello\"");

    let empty_adj = "---\n---\nBody\n";
    assert_eq!(
        parse_front_matter(empty_adj),
        Err(FrontMatterError::UnclosedFrontMatter)
    );
    let edit_empty = parse_front_matter_for_edit(empty_adj)
        .expect("editor empty front matter")
        .expect("block present");
    assert_eq!(edit_empty.raw_content, "");
}
