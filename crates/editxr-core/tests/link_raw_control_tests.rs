//! Integration tests for raw control character refusal in `validate_link_target`
//! and `build_link_update_transaction` (`r1099-426-link-target-raw-control-refusal`,
//! `LRC-01..03`, issue #426).

use editxr_core::link_editing::{
    build_link_update_transaction, find_link_at_offset, validate_link_target, LinkKind,
    LinkValidationError,
};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRef, AnchorResolver, AnchorTable, BufferRevision,
    DocumentRope, DocumentState, EditOp, LogicalPosition, MutationOrigin, Transaction,
    TransactionId, TransactionMetadata,
};

fn noop_identity_probe_tx(base_revision: BufferRevision) -> Transaction {
    Transaction {
        id: TransactionId("tx-identity-probe".into()),
        base_revision,
        metadata: TransactionMetadata::default(),
        origin: MutationOrigin::HumanInput,
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("root".into()),
                affinity: Affinity::After,
            },
            text: String::new(),
        }],
    }
}

fn make_seeded_doc_state(content: &str, target_rev: u64) -> (DocumentState, AnchorTable) {
    let mut doc = DocumentState::new(DocumentRope::from_bytes(content.as_bytes()).unwrap());
    let mut anchors = AnchorTable::new();
    let _ = anchors.insert_anchor(Anchor {
        id: AnchorId("root".into()),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(0),
    });
    let _ = anchors.insert_anchor(Anchor {
        id: AnchorId("seed_tail".into()),
        affinity: Affinity::Before,
        position: LogicalPosition::ByteOffset(content.len()),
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
                    affinity: Affinity::After,
                },
                text: String::new(),
            }],
        };
        let prep = doc.prepare_forward_publication(&tx, &anchors).unwrap();
        let _ = doc.finalize_publication(prep, &mut anchors).unwrap();
    }
    (doc, anchors)
}

// traceability: untraced - issue #426 LRC-01 raw control refusal before whitespace trimming in validate_link_target.
// mutant: crates/editxr-core/src/link_editing.rs::validate_link_target: M1 move control validation back after trim; M2 check only LF while accepting CR/tab/NUL.
#[test]
fn lrc_01_edge_controls_are_not_trimmed_into_authority() {
    let controls = [
        ("lf", "\n"),
        ("cr", "\r"),
        ("tab", "\t"),
        ("nul", "\0"),
        ("vt", "\x0b"),
        ("ff", "\x0c"),
        ("esc", "\x1b"),
        ("del", "\x7f"),
        ("nel", "\u{85}"),
        ("csi", "\u{9b}"),
    ];
    let bases = [
        ("web_https", "https://editxr.org/guide"),
        ("web_http", "http://localhost:8080/path"),
        ("local_ascii", "docs/architecture.md"),
        ("local_unicode", "筆記/架構.md"),
        ("mailto", "mailto:team@editxr.org"),
        ("anchor", "#heading-anchor"),
        ("disallowed_scheme", "javascript:alert(1)"),
    ];

    for (ctrl_name, ctrl) in controls {
        assert_eq!(
            validate_link_target(ctrl),
            Err(LinkValidationError::InvalidCharacters),
            "control-only target ({ctrl_name}) must return InvalidCharacters before trim"
        );
        let padded_ctrl = format!("  {ctrl}  ");
        assert_eq!(
            validate_link_target(&padded_ctrl),
            Err(LinkValidationError::InvalidCharacters),
            "space-padded control-only target ({ctrl_name}) must return InvalidCharacters"
        );

        for (base_name, base) in bases {
            let leading = format!("{ctrl}{base}");
            let trailing = format!("{base}{ctrl}");
            let both_edges = format!(" {ctrl}{base}{ctrl} ");
            let interior = format!("{base}{ctrl}tail");

            for (pos, candidate) in [
                ("leading", leading.as_str()),
                ("trailing", trailing.as_str()),
                ("both_edges", both_edges.as_str()),
                ("interior", interior.as_str()),
            ] {
                assert_eq!(
                    validate_link_target(candidate),
                    Err(LinkValidationError::InvalidCharacters),
                    "{base_name} target with {pos} {ctrl_name} ({candidate:?}) must be refused as InvalidCharacters"
                );
            }
        }
    }

    // Positive controls so a trivial always-Err validator cannot satisfy LRC-01.
    assert_eq!(
        validate_link_target("https://editxr.org/guide"),
        Ok(LinkKind::Web("https://editxr.org/guide".to_string()))
    );
    assert_eq!(
        validate_link_target("docs/architecture.md"),
        Ok(LinkKind::LocalPath("docs/architecture.md".to_string()))
    );
}

// traceability: untraced - issue #426 LRC-02 build_link_update_transaction refuses raw control targets before inserting endpoint anchors.
// mutant: crates/editxr-core/src/link_editing.rs::build_link_update_transaction: M3 insert endpoint anchors before rejecting the target.
#[test]
fn lrc_02_refusal_keeps_anchor_table_unchanged() {
    let line0 = "Intro paragraph.\n";
    let line1 = "See [Documentation](https://editxr.org) for details.";
    let initial_text = format!("{line0}{line1}");
    let line1_start = line0.len();

    let (mut doc, mut anchors) = make_seeded_doc_state(&initial_text, 3);
    let expected_rev = BufferRevision::from_u64(3);
    assert_eq!(doc.revision(), expected_rev);
    let expected_bytes = doc.rope().to_bytes();
    let expected_anchors = anchors.clone();
    let identity_probe_tx = noop_identity_probe_tx(expected_rev);
    let prepared_probe = doc
        .prepare_forward_publication(&identity_probe_tx, &anchors)
        .expect("prepare pre-refusal identity probe");

    let found = find_link_at_offset(line1, 10).expect("link found at offset");
    assert_eq!(found.span, 4..39);
    let (abs_start, abs_end) = (line1_start + found.span.start, line1_start + found.span.end);
    let start_anchor_id = AnchorId(format!("link_start_{abs_start}_3"));
    let end_anchor_id = AnchorId(format!("link_end_{abs_end}_3"));

    for bad_target in [
        "https://editxr.dev/guide\n",
        "\nhttps://editxr.dev/guide",
        "https://editxr.dev/guide\r",
        "\thttps://editxr.dev/guide",
        "docs/guide.md\0",
        "\n",
    ] {
        let res = build_link_update_transaction(
            line1_start,
            &found,
            "User Guide",
            bad_target,
            doc.revision(),
            &mut anchors,
        );
        assert_eq!(
            res,
            Err(LinkValidationError::InvalidCharacters),
            "{bad_target:?}"
        );
        assert_eq!(anchors, expected_anchors, "{bad_target:?}");
        assert_eq!(anchors.len(), 2);
        assert_eq!(
            anchors.resolve(&AnchorId("root".into())),
            Some(LogicalPosition::ByteOffset(0))
        );
        assert_eq!(
            anchors.resolve(&AnchorId("seed_tail".into())),
            Some(LogicalPosition::ByteOffset(initial_text.len()))
        );
        assert_eq!(anchors.resolve(&start_anchor_id), None);
        assert_eq!(anchors.resolve(&end_anchor_id), None);
        assert_eq!(
            (doc.revision(), doc.rope().to_bytes()),
            (expected_rev, expected_bytes.clone())
        );
    }

    // Proves AnchorTable generation never advanced during any refused call (even transiently).
    let probe_outcome = doc
        .finalize_publication(prepared_probe, &mut anchors)
        .expect("pre-refusal prepared publication must still match AnchorTable generation");
    assert_eq!(probe_outcome.commit.revision, BufferRevision::from_u64(4));
    assert_eq!(doc.rope().to_bytes(), expected_bytes);

    // Positive control: a control-free target inserts the two endpoint anchors and publishes cleanly.
    let active_rev = doc.revision();
    let active_start_id = AnchorId(format!("link_start_{abs_start}_{}", active_rev.get()));
    let active_end_id = AnchorId(format!("link_end_{abs_end}_{}", active_rev.get()));
    let tx = build_link_update_transaction(
        line1_start,
        &found,
        "User Guide",
        "https://editxr.dev/guide",
        active_rev,
        &mut anchors,
    )
    .expect("valid target builds link update transaction");
    assert_eq!(tx.base_revision, active_rev);
    assert_eq!(anchors.len(), 4);
    assert_eq!(
        anchors.resolve(&active_start_id),
        Some(LogicalPosition::ByteOffset(abs_start))
    );
    assert_eq!(
        anchors.resolve(&active_end_id),
        Some(LogicalPosition::ByteOffset(abs_end))
    );
    let prep = doc
        .prepare_forward_publication(&tx, &anchors)
        .expect("prepare valid link update");
    let outcome = doc
        .finalize_publication(prep, &mut anchors)
        .expect("finalize valid link update");
    assert_eq!(outcome.commit.revision, BufferRevision::from_u64(5));
    assert_eq!(
        doc.rope().to_bytes(),
        b"Intro paragraph.\nSee [User Guide](https://editxr.dev/guide) for details.".as_slice()
    );
}

// traceability: untraced - issue #426 LRC-03 control-free targets with ordinary spaces, Unicode local paths, and scheme denials retain classification.
// mutant: crates/editxr-core/src/link_editing.rs::validate_link_target: M4 reject non-control whitespace as InvalidCharacters instead of trimming.
#[test]
fn lrc_03_control_free_classifications_survive() {
    assert_eq!(
        validate_link_target(""),
        Err(LinkValidationError::EmptyTarget)
    );
    assert_eq!(
        validate_link_target("   "),
        Err(LinkValidationError::EmptyTarget)
    );
    assert_eq!(
        validate_link_target("\u{00a0}\u{3000}"),
        Err(LinkValidationError::EmptyTarget)
    );

    assert_eq!(
        validate_link_target("  https://editxr.org/Docs?b=2&a=1#Frag  "),
        Ok(LinkKind::Web(
            "https://editxr.org/Docs?b=2&a=1#Frag".to_string()
        ))
    );
    assert_eq!(
        validate_link_target(" http://localhost:8080/path?x=1&y=2 "),
        Ok(LinkKind::Web(
            "http://localhost:8080/path?x=1&y=2".to_string()
        ))
    );
    assert_eq!(
        validate_link_target("  mailto:Team@EditXR.org  "),
        Ok(LinkKind::Mailto("mailto:Team@EditXR.org".to_string()))
    );
    assert_eq!(
        validate_link_target("  #Heading-Anchor_2  "),
        Ok(LinkKind::Anchor("#Heading-Anchor_2".to_string()))
    );
    assert_eq!(
        validate_link_target("  docs/architecture.md  "),
        Ok(LinkKind::LocalPath("docs/architecture.md".to_string()))
    );
    assert_eq!(
        validate_link_target("  筆記/架構-é.md  "),
        Ok(LinkKind::LocalPath("筆記/架構-é.md".to_string()))
    );
    assert_eq!(
        validate_link_target("  docs/my notes.md  "),
        Ok(LinkKind::LocalPath("docs/my notes.md".to_string()))
    );
    assert_eq!(
        validate_link_target("  ftp://files.example.org/pub  "),
        Ok(LinkKind::LocalPath(
            "ftp://files.example.org/pub".to_string()
        ))
    );

    assert_eq!(
        validate_link_target("javascript:alert(1)"),
        Err(LinkValidationError::DisallowedScheme(
            "javascript:alert(1)".to_string()
        ))
    );
    assert_eq!(
        validate_link_target("  JAVASCRIPT:alert(1)  "),
        Err(LinkValidationError::DisallowedScheme(
            "JAVASCRIPT:alert(1)".to_string()
        ))
    );
    assert_eq!(
        validate_link_target("  DaTa:text/html,evil  "),
        Err(LinkValidationError::DisallowedScheme(
            "DaTa:text/html,evil".to_string()
        ))
    );
    assert_eq!(
        validate_link_target("  VbScRiPt:msgbox(1)  "),
        Err(LinkValidationError::DisallowedScheme(
            "VbScRiPt:msgbox(1)".to_string()
        ))
    );
}
