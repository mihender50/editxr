//! Tests for F-040 Front Matter Editing.

use editxr_core::front_matter::{
    build_set_property_transaction, parse_front_matter, parse_front_matter_for_edit,
    FrontMatterError, FrontMatterFormat,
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

#[test]
fn front_matter_preserves_canonical_source_and_revision() {
    // F-040-UBI-01: The system shall implement Front Matter Editing without
    // bypassing the canonical rope, workspace identity, capability policy,
    // revision checks, or single-writer reducer.
    let initial_source = "---\ntitle: Initial Title\ndraft: true\n---\n# Heading\nContent.";
    let (mut doc, mut anchors) = make_doc_state(initial_source, 0);
    assert_eq!(doc.revision().get(), 0);

    // Update existing property in-place
    let tx = build_set_property_transaction(
        initial_source,
        "title",
        "Updated Title",
        doc.revision(),
        &mut anchors,
    )
    .expect("build tx");

    let prep = doc
        .prepare_forward_publication(&tx, &anchors)
        .expect("prepare");
    let outcome = doc
        .finalize_publication(prep, &mut anchors)
        .expect("finalize");

    assert_eq!(doc.revision().get(), 1);
    assert_eq!(outcome.commit.revision, BufferRevision::from_u64(1));
    let expected = "---\ntitle: Updated Title\ndraft: true\n---\n# Heading\nContent.";
    assert_eq!(doc.rope().to_bytes(), expected.as_bytes());

    // Single-step undo restores exact bytes
    let undo = doc.undo(&mut anchors).expect("undo");
    match undo {
        HistoryOutcome::Committed { result, .. } => {
            assert_eq!(result.revision, BufferRevision::from_u64(2));
        }
        other => panic!("expected committed undo, got {other:?}"),
    }
    assert_eq!(doc.revision().get(), 2);
    assert_eq!(doc.rope().to_bytes(), initial_source.as_bytes());

    // Insert front matter on document that has none
    let no_fm = "# Unfronted Document\nParagraph.";
    let (mut doc2, mut anchors2) = make_doc_state(no_fm, 10);
    let tx_ins =
        build_set_property_transaction(no_fm, "author", "Aletheia", doc2.revision(), &mut anchors2)
            .expect("insert fm");
    let prep2 = doc2
        .prepare_forward_publication(&tx_ins, &anchors2)
        .expect("prepare2");
    let _ = doc2
        .finalize_publication(prep2, &mut anchors2)
        .expect("finalize2");
    assert_eq!(doc2.revision().get(), 11);
    assert_eq!(
        doc2.rope().to_bytes(),
        b"---\nauthor: Aletheia\n---\n# Unfronted Document\nParagraph.".as_slice()
    );
}

#[test]
fn front_matter_failed_preconditions_preserves_canonical_state() {
    // F-040-UNW-01: If Front Matter Editing cannot complete its preconditions
    // or external effects, the system shall preserve the last valid canonical
    // document state and report the failure without partial mutation.
    let unclosed = "---\ntitle: Broken Document without closing delimiter\n# Heading";
    let (doc, mut anchors) = make_doc_state(unclosed, 3);
    let rev_before = doc.revision();
    let bytes_before = doc.rope().to_bytes();

    let err_unclosed =
        build_set_property_transaction(unclosed, "title", "New", doc.revision(), &mut anchors);
    assert_eq!(err_unclosed, Err(FrontMatterError::UnclosedFrontMatter));

    let err_invalid_key =
        build_set_property_transaction(unclosed, "bad:key", "val", doc.revision(), &mut anchors);
    assert!(matches!(
        err_invalid_key,
        Err(FrontMatterError::InvalidSyntax(_))
    ));

    assert_eq!(doc.revision(), rev_before);
    assert_eq!(doc.rope().to_bytes(), bytes_before);
}

#[test]
fn front_matter_parsing_and_format_detection() {
    // YAML detection
    let yaml_doc = "---\ntitle: Hello\nauthor: Alice\n---\nBody";
    let parsed_yaml = parse_front_matter(yaml_doc).unwrap().expect("parsed yaml");
    assert_eq!(parsed_yaml.format, FrontMatterFormat::Yaml);
    assert_eq!(parsed_yaml.raw_content, "title: Hello\nauthor: Alice");

    // TOML detection
    let toml_doc = "+++\ntitle = \"Hello\"\n+++\nBody";
    let parsed_toml = parse_front_matter(toml_doc).unwrap().expect("parsed toml");
    assert_eq!(parsed_toml.format, FrontMatterFormat::Toml);
    assert_eq!(parsed_toml.raw_content, "title = \"Hello\"");

    // Document without front matter
    let plain = "# Just a title\nSome text.";
    assert_eq!(parse_front_matter(plain).unwrap(), None);
}

// traceability: untraced - F-040 parser boundary for a closed empty block; app-level observable is covered by slice 427a
#[test]
fn empty_front_matter_is_editor_specific_and_property_setter_keeps_legacy_error() {
    let source = "---\n---\nBody\n";
    assert_eq!(
        parse_front_matter(source),
        Err(FrontMatterError::UnclosedFrontMatter),
        "the shared parser keeps its existing empty-block behavior"
    );
    assert_eq!(
        build_set_property_transaction(
            source,
            "title",
            "Body",
            BufferRevision::from_u64(0),
            &mut AnchorTable::new()
        ),
        Err(FrontMatterError::UnclosedFrontMatter),
        "the property setter continues to reject the formerly unclosed block"
    );
    let parsed = parse_front_matter_for_edit(source)
        .expect("editor parser accepts the closed empty block")
        .expect("opening delimiter is present");
    assert_eq!(parsed.raw_content, "");
    assert_eq!(parsed.content_span, 4..4);
    assert_eq!(parsed.full_span, 0..8);
    assert_eq!(&source[parsed.full_span.end..], "Body\n");
}

// traceability: untraced - F-040 shared and editor parsers reject short delimiter candidates; app behavior is covered by slice 427a
#[test]
fn front_matter_parser_rejects_short_closing_fence_candidates() {
    for source in [
        "---\n",
        "---\n-",
        "---\n--",
        "---\nab",
        "---\n---x",
        "---\n---é\n",
        "---\nx\n---é",
        "+++\r\n",
        "+++\r\n+",
        "+++\r\n++",
        "+++\r\n+++x",
    ] {
        assert_eq!(
            parse_front_matter(source),
            Err(FrontMatterError::UnclosedFrontMatter),
            "short delimiter candidate must be rejected without panicking: {source:?}"
        );
        assert_eq!(
            parse_front_matter_for_edit(source),
            Err(FrontMatterError::UnclosedFrontMatter),
            "editor parser must reject short delimiter candidates without slicing past EOF: {source:?}"
        );
    }

    let yaml_eof = parse_front_matter_for_edit("---\n---").expect("closing delimiter at EOF");
    let yaml_eof = yaml_eof.expect("closed block");
    assert_eq!(yaml_eof.content_span, 4..4);
    assert_eq!(yaml_eof.full_span, 0..7);
    let toml_eof =
        parse_front_matter_for_edit("+++\r\n+++").expect("CRLF closing delimiter at EOF");
    let toml_eof = toml_eof.expect("closed block");
    assert_eq!(toml_eof.content_span, 5..5);
    assert_eq!(toml_eof.full_span, 0..8);
}

// traceability: untraced - F-040 CRLF adjacent fences preserve body offset; palette behavior is covered in the app crate
#[test]
fn crlf_adjacent_front_matter_fences_preserve_body_start() {
    let source = "---\r\n---\r\nBody";
    let parsed = parse_front_matter_for_edit(source)
        .expect("CRLF fences parse")
        .expect("opening delimiter is present");
    assert_eq!(parsed.content_span, 5..5);
    assert_eq!(parsed.full_span, 0..10);
    assert_eq!(&source[parsed.full_span.end..], "Body");
}

// traceability: untraced - F-040 a later closing fence must outrank an empty immediate candidate; features.yaml mapping is slice 427b
#[test]
fn later_front_matter_closing_fence_is_not_shadowed_by_an_immediate_candidate() {
    for source in [
        "---\n---\nfoo: bar\n---\nBody\n",
        "---\r\n---\r\nfoo: bar\r\n---\r\nBody\r\n",
        "+++\n+++\nk = 1\n+++\nBody\n",
        "+++\r\n+++\r\nk = 1\r\n+++\r\nBody\r\n",
    ] {
        let parsed = parse_front_matter(source)
            .expect("later closing fence parses")
            .expect("opening delimiter is present");
        let edit_parsed = parse_front_matter_for_edit(source)
            .expect("editor parser preserves later closing fence precedence")
            .expect("opening delimiter is present");
        assert_eq!(edit_parsed.format, parsed.format, "{source:?}");
        assert_eq!(edit_parsed.raw_content, parsed.raw_content, "{source:?}");
        assert_eq!(edit_parsed.content_span, parsed.content_span, "{source:?}");
        assert_eq!(edit_parsed.full_span, parsed.full_span, "{source:?}");
    }
}

// traceability: untraced - F-040 parser compatibility for delimiter-like lines; editor behavior is covered in the app crate
#[test]
fn malformed_later_fence_keeps_shared_parser_unclosed_result() {
    for source in [
        "---\n---\nfoo\n--- \nBody",
        "---\n---\nfoo\n----\nBody",
        "---\r\n---\r\nfoo\r\n----\r\nBody",
        "+++\n+++\nk = 1\n+++ \nBody",
        "+++\r\n+++\r\nk = 1\r\n++++\r\nBody",
    ] {
        assert_eq!(
            parse_front_matter(source),
            Err(FrontMatterError::UnclosedFrontMatter),
            "delimiter prefix with an invalid tail must not become an empty block: {source:?}"
        );
        assert_eq!(
            parse_front_matter_for_edit(source),
            Err(FrontMatterError::UnclosedFrontMatter),
            "editor parser rejects malformed later candidates too: {source:?}"
        );
    }
}

// traceability: untraced - P3-427-SCAN-01..03 parse_front_matter_inner evaluates find_close_candidate once and preserves adjacent/later/empty semantics
#[test]
fn parse_front_matter_inner_reuses_single_close_candidate_lookup_and_preserves_adjacent_semantics()
{
    let src = include_str!("../src/front_matter.rs");
    let fn_start = src.find("fn parse_front_matter_inner(").unwrap();
    let fn_end = fn_start + src[fn_start..].find("\nfn find_close_candidate(").unwrap();
    let body: String = src[fn_start..fn_end]
        .lines()
        .map(|l| l.split("//").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n");
    let call_count = body
        .matches("find_close_candidate(source, open_len, delim)")
        .count();
    let total_calls = body.matches("find_close_candidate(").count();
    assert_eq!(call_count, 1, "P3-427-SCAN-01: expected 1 find_close_candidate(source, open_len, delim) call, found {call_count}");
    assert_eq!(
        total_calls, 1,
        "P3-427-SCAN-01: expected 1 total find_close_candidate call, found {total_calls}"
    );
    assert!(
        body.contains("let close_candidate = find_close_candidate(source, open_len, delim);")
            && body.contains("close_candidate.is_none()")
            && body.contains("close_candidate.ok_or(FrontMatterError::UnclosedFrontMatter)?"),
        "P3-427-SCAN-01: close_candidate Option result must be bound once and reused for both decisions"
    );

    // Scenario 1 (P3-427-SCAN-01, P3-427-SCAN-02): adjacent delimiter + valid later candidate across YAML/TOML and LF/CRLF.
    for (source, fmt, content, cspan, fspan) in [
        (
            "---\n---\nfoo: bar\n---\nBody\n",
            FrontMatterFormat::Yaml,
            "---\nfoo: bar",
            4usize..16,
            0usize..21,
        ),
        (
            "---\r\n---\r\nfoo: bar\r\n---\r\nBody\r\n",
            FrontMatterFormat::Yaml,
            "---\r\nfoo: bar",
            5..18,
            0..25,
        ),
        (
            "+++\n+++\nk = 1\n+++\nBody\n",
            FrontMatterFormat::Toml,
            "+++\nk = 1",
            4..13,
            0..18,
        ),
        (
            "+++\r\n+++\r\nk = 1\r\n+++\r\nBody\r\n",
            FrontMatterFormat::Toml,
            "+++\r\nk = 1",
            5..15,
            0..22,
        ),
    ] {
        let general = parse_front_matter(source).unwrap().unwrap();
        let editor = parse_front_matter_for_edit(source).unwrap().unwrap();
        assert_eq!(editor, general, "{source:?}");
        assert_eq!(editor.format, fmt, "{source:?}");
        assert_eq!(editor.raw_content, content, "{source:?}");
        assert_eq!(editor.content_span, cspan, "{source:?}");
        assert_eq!(editor.full_span, fspan, "{source:?}");
    }

    // Scenario 3 (P3-427-SCAN-03): empty adjacent YAML and TOML fixtures with LF and CRLF when no later candidate exists.
    for (source, fmt, cstart, fend, tail) in [
        (
            "---\n---\nBody\n",
            FrontMatterFormat::Yaml,
            4usize,
            8usize,
            "Body\n",
        ),
        (
            "---\r\n---\r\nBody\r\n",
            FrontMatterFormat::Yaml,
            5,
            10,
            "Body\r\n",
        ),
        ("+++\n+++\nBody\n", FrontMatterFormat::Toml, 4, 8, "Body\n"),
        (
            "+++\r\n+++\r\nBody\r\n",
            FrontMatterFormat::Toml,
            5,
            10,
            "Body\r\n",
        ),
    ] {
        assert_eq!(
            parse_front_matter(source),
            Err(FrontMatterError::UnclosedFrontMatter),
            "{source:?}"
        );
        let editor = parse_front_matter_for_edit(source).unwrap().unwrap();
        assert_eq!(editor.format, fmt, "{source:?}");
        assert_eq!(editor.raw_content, "", "{source:?}");
        assert_eq!(editor.content_span, cstart..cstart, "{source:?}");
        assert_eq!(editor.full_span, 0..fend, "{source:?}");
        assert_eq!(&source[fend..], tail, "{source:?}");
    }
}
