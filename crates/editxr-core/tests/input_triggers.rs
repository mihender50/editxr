//! Integration tests for F-004 Input Triggers (EARS-UBI-01..02, EVT-01..02, STA-01, UNW-01).
//!
//! Enforces:
//! - F-004-UBI-01: Canonical source, revision monotonicity, and single-writer invariants.
//! - F-004-UBI-02: User-visible state consistency with current buffer revision.
//! - F-004-EVT-01: Conversion of blocks to semantic kinds on eligible trigger completion.
//! - F-004-EVT-02: Backspace reversion of empty transformed blocks to paragraph semantics.
//! - F-004-STA-01: Suppression of trigger recognition during bracketed paste.
//! - F-004-UNW-01: Ineligible context (code fence, table) literal text insertion only.
//! - Annex normative fixture: spec/gherkin/annex/heading-trigger.feature

use editxr_core::command::{AppCommand, OpenLoaded, WorkerResult};
use editxr_core::effect::Effect;
use editxr_core::input_trigger::{
    detect_trigger, is_eligible_context, is_inside_code_fence, make_trigger_transaction,
    revert_empty_block_on_backspace, BlockKind, BlockTriggerKind,
};
use editxr_core::markdown_projection::{normalise_source_col, MarkdownProjection};
use editxr_core::reducer::reduce;
use editxr_core::state::{
    CoreOutcome, DiskIdentity, DocumentKey, EditorState, PathKey, SourceTarget,
};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRef, AnchorTable, BufferRevision, DocumentRope,
    DocumentState, EditOp, LogicalPosition, MutationOrigin, SelectionMetadata, SelectionSnapshot,
    Transaction, TransactionId, TransactionMetadata,
};

#[test]
fn input_triggers_preserve_invariants() {
    let raw = "";
    let mut doc = DocumentState::new(DocumentRope::from_bytes(raw.as_bytes()).unwrap());
    let mut anchors = AnchorTable::new();
    anchors.insert_anchor(Anchor {
        id: AnchorId("cursor".into()),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(0),
    });

    let detected = detect_trigger("# ").expect("trigger detected");
    assert_eq!(detected.kind, BlockTriggerKind::Heading(1));
    assert_eq!(detected.semantic_block_kind, BlockKind::new("Heading1"));

    let tx = make_trigger_transaction(
        doc.revision(),
        AnchorId("cursor".into()),
        &detected.delimiter,
    );
    let prepared = doc
        .prepare_forward_publication(&tx, &anchors)
        .expect("prepare succeeds");
    let outcome = doc
        .finalize_publication(prepared, &mut anchors)
        .expect("finalize succeeds");

    // Invariant assertions:
    // INV-001: Canonical source rope contains the literal trigger bytes "# "
    assert_eq!(doc.rope().to_bytes(), b"# ");
    assert_eq!(doc.rope().len_bytes(), 2);

    // INV-005: Buffer revision incremented monotonically
    assert_eq!(outcome.commit.revision, BufferRevision::INITIAL.next());
    assert_eq!(doc.revision(), BufferRevision::INITIAL.next());
}

#[test]
fn heading_trigger_converts_to_h1() {
    let detected = detect_trigger("# ").expect("H1 trigger detected");
    assert_eq!(detected.kind, BlockTriggerKind::Heading(1));
    assert_eq!(detected.delimiter, "# ");
    assert_eq!(detected.semantic_block_kind, BlockKind::new("Heading1"));

    let detected_h2 = detect_trigger("## ").expect("H2 trigger detected");
    assert_eq!(detected_h2.kind, BlockTriggerKind::Heading(2));
    assert_eq!(detected_h2.semantic_block_kind, BlockKind::new("Heading2"));

    let detected_h6 = detect_trigger("###### ").expect("H6 trigger detected");
    assert_eq!(detected_h6.kind, BlockTriggerKind::Heading(6));
    assert_eq!(detected_h6.semantic_block_kind, BlockKind::new("Heading6"));

    // Exceeding level 6 is not a heading trigger
    assert!(detect_trigger("####### ").is_none());

    assert_heading_reducer_publication_timing();
}

#[test]
fn list_trigger_converts_to_unordered_list() {
    let dash = detect_trigger("- ").expect("dash list trigger detected");
    assert_eq!(dash.kind, BlockTriggerKind::UnorderedList);
    assert_eq!(dash.semantic_block_kind, BlockKind::new("UnorderedList"));

    let star = detect_trigger("* ").expect("star list trigger detected");
    assert_eq!(star.kind, BlockTriggerKind::UnorderedList);
    assert_eq!(star.semantic_block_kind, BlockKind::new("UnorderedList"));

    let task = detect_trigger("- [ ] ").expect("task list trigger detected");
    assert_eq!(task.kind, BlockTriggerKind::TaskList);
    assert_eq!(task.semantic_block_kind, BlockKind::new("TaskList"));
}

#[test]
fn ordered_list_trigger_converts_to_ordered_list() {
    let ol1 = detect_trigger("1. ").expect("ordered list 1 trigger detected");
    assert_eq!(ol1.kind, BlockTriggerKind::OrderedList(1));
    assert_eq!(ol1.semantic_block_kind, BlockKind::new("OrderedList"));

    let ol42 = detect_trigger("42. ").expect("ordered list 42 trigger detected");
    assert_eq!(ol42.kind, BlockTriggerKind::OrderedList(42));
    assert_eq!(ol42.semantic_block_kind, BlockKind::new("OrderedList"));

    // Text without dot is not an ordered list trigger
    assert!(detect_trigger("1 ").is_none());
    assert!(detect_trigger("abc. ").is_none());
}

#[test]
fn blockquote_trigger_converts_to_blockquote() {
    let bq = detect_trigger("> ").expect("blockquote trigger detected");
    assert_eq!(bq.kind, BlockTriggerKind::Blockquote);
    assert_eq!(bq.semantic_block_kind, BlockKind::new("Blockquote"));

    assert!(detect_trigger(">text").is_none());
}

#[test]
fn backspace_reverts_empty_heading_trigger() {
    let heading_kind = BlockKind::new("Heading1");
    // User pressed backspace on an empty heading line where "# " was just deleted to "#" or ""
    let reverted = revert_empty_block_on_backspace(&heading_kind, "#");
    assert_eq!(reverted, Some(BlockKind::new("Paragraph")));

    let reverted_empty = revert_empty_block_on_backspace(&heading_kind, "");
    assert_eq!(reverted_empty, Some(BlockKind::new("Paragraph")));

    // Non-empty heading line does NOT revert to paragraph
    let not_reverted = revert_empty_block_on_backspace(&heading_kind, "# Heading with text");
    assert_eq!(not_reverted, None);

    // List and blockquote reversion
    let ul_kind = BlockKind::new("UnorderedList");
    assert_eq!(
        revert_empty_block_on_backspace(&ul_kind, "-"),
        Some(BlockKind::new("Paragraph"))
    );
    let bq_kind = BlockKind::new("Blockquote");
    assert_eq!(
        revert_empty_block_on_backspace(&bq_kind, ">"),
        Some(BlockKind::new("Paragraph"))
    );
}

#[test]
fn bracketed_paste_suppresses_trigger() {
    let paragraph = BlockKind::new("Paragraph");
    // Normal typing: eligible
    assert!(is_eligible_context(&paragraph, false));

    // Bracketed paste active: trigger recognition suppressed by default (F-004-STA-01)
    assert!(
        !is_eligible_context(&paragraph, true),
        "Bracketed paste must suppress trigger recognition"
    );
}

// traceability: F-004-UNW-01 - code-context eligibility and top-level fence boundaries
#[test]
fn code_fence_ineligible_context_literal_only() {
    let code_fence = BlockKind::new("CodeFence");
    let code_block = BlockKind::new("CodeBlock");
    let table_cell = BlockKind::new("TableCell");
    let table = BlockKind::new("Table");

    // Ineligible contexts must not convert triggers (F-004-UNW-01)
    assert!(!is_eligible_context(&code_fence, false));
    assert!(!is_eligible_context(&code_block, false));
    assert!(!is_eligible_context(&table_cell, false));
    assert!(!is_eligible_context(&table, false));

    // Normal paragraph or quote is eligible
    assert!(is_eligible_context(&BlockKind::new("Paragraph"), false));
    assert!(is_eligible_context(&BlockKind::new("Blockquote"), false));

    // F-004-UNW-01: exercise real source-line fence detection in this already
    // mapped test, rather than marking contract regression cases untraced.
    // The scanner covers top-level fence lines, not containing list/quote
    // parsing. Inputs include rope-style line endings and Unicode non-spaces.
    let cases: &[(&[&str], bool)] = &[
        (&[], false),
        (&["``"], false),
        (&["```"], true),
        (&["````"], true),
        (&["````", "```", "still inside"], true),
        (&["```", "```", "after"], false),
        (&["```", "````", "after"], false),
        (&["```", "~~~"], true),
        (&["~~~", "```"], true),
        (&["~~~", "~~~~"], false),
        (&["```", "``` rust"], true),
        (&["```", "```   "], false),
        (&["```", "```\t"], false),
        (&["```", "``` \t "], false),
        (&["```", "```\u{00a0}"], true),
        (&["```", "```\u{2003}"], true),
        (&["```", "```\u{2028}"], true),
        (&["  ```"], true),
        (&["   ```"], true),
        (&["    ```"], false),
        (&["\t```"], false),
        (&["\u{00a0}```"], false),
        (&["```", "  ```"], false),
        (&["```", "   ```"], false),
        (&["```", "    ```"], true),
        (&["```", "\t```"], true),
        (&["```rust"], true),
        (&["```rust", "```"], false),
        (&["```a`b"], false),
        (&["~~~a`b"], true),
        (&["` ` `"], false),
        (&["```\n", "```\n"], false),
        (&["```\r\n", "``` \t\r\n"], false),
        (&["~~~\r", "~~~\r"], false),
        (&["````\n", "```\n"], true),
        (&["```\r\n", "``` rust\r\n"], true),
    ];
    for &(lines, expected_inside) in cases {
        assert_eq!(
            is_inside_code_fence(lines.iter().copied()),
            expected_inside,
            "source lines {lines:?}"
        );
    }
}

/// Normative fixture matching `spec/gherkin/annex/heading-trigger.feature`:
/// ```gherkin
/// Scenario: Create H1 using delimiter trigger
///   Given the editor is open with an empty document
///   When the user types "# "
///   Then the source shall contain "# "
///   And the semantic block shall be Heading1
///   And the visual projection shall not show the "# " marker
///   And the cursor shall resolve to the first editable grapheme position
/// ```
#[test]
fn normative_annex_create_h1_using_delimiter_trigger() {
    // 1. Given the editor is open with an empty document
    let mut doc = DocumentState::new(DocumentRope::from_bytes(b"").unwrap());
    let mut anchors = AnchorTable::new();
    anchors.insert_anchor(Anchor {
        id: AnchorId("start".into()),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(0),
    });

    // 2. When the user types "# "
    let typed = "# ";
    let detected = detect_trigger(typed).expect("trigger detected");
    assert_eq!(detected.kind, BlockTriggerKind::Heading(1));

    let tx = make_trigger_transaction(
        doc.revision(),
        AnchorId("start".into()),
        &detected.delimiter,
    );
    let prepared = doc
        .prepare_forward_publication(&tx, &anchors)
        .expect("prepare succeeds");
    doc.finalize_publication(prepared, &mut anchors)
        .expect("finalize succeeds");

    // 3. Then the source shall contain "# "
    let source_str = String::from_utf8(doc.rope().to_bytes()).unwrap();
    assert_eq!(source_str, "# ");

    // 4. And the semantic block shall be Heading1
    assert_eq!(detected.semantic_block_kind, BlockKind::new("Heading1"));

    // 5. And the visual projection shall not show the "# " marker
    let glyphs = MarkdownProjection::scan(&source_str).project_line(0, &source_str, None);
    let visible_glyphs: String = glyphs.iter().map(|g| g.ch).collect();
    assert!(
        !visible_glyphs.contains("# "),
        "Visual projection must not show '# ' marker"
    );

    // 6. And the cursor shall resolve to the first editable grapheme position (source byte 2)
    let cursor_byte = Some(normalise_source_col(&glyphs, 0, source_str.len()));
    assert_eq!(
        cursor_byte,
        Some(2),
        "Cursor shall resolve to first editable grapheme position after '# '"
    );
}

// Reducer witnesses for F-004-EVT-01: real commits establish the heading prefix,
// and a held worker effect makes the in-flight interval deterministic.
fn type_at(
    state: &mut EditorState,
    target: &SourceTarget,
    offset: usize,
    text: &str,
) -> Vec<Effect> {
    let transaction = Transaction {
        id: TransactionId(format!("typed-{}", state.document.revision().get())),
        origin: MutationOrigin::HumanInput,
        base_revision: state.document.revision(),
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("cursor".into()),
                affinity: Affinity::After,
            },
            text: text.to_owned(),
        }],
        metadata: TransactionMetadata::default(),
    };
    reduce(
        state,
        AppCommand::SemanticEdit {
            target: target.clone(),
            transaction,
            anchors: vec![Anchor {
                id: AnchorId("cursor".into()),
                affinity: Affinity::After,
                position: LogicalPosition::ByteOffset(offset),
            }],
        },
    )
}

fn report_heading(state: &mut EditorState, target: &SourceTarget) {
    assert!(reduce(
        state,
        AppCommand::TypedInputCommitted {
            target: target.clone(),
            row: 0,
            col: 2,
        }
    )
    .is_empty());
}

fn heading_fixture() -> (EditorState, SourceTarget) {
    let target = SourceTarget {
        document_key: DocumentKey {
            editor_instance_id: 71,
            open_generation: 1,
        },
        path_key: PathKey {
            canonical_path: "heading-fixture.md".into(),
            path_generation: 1,
        },
    };
    let mut state = EditorState::default();
    assert!(reduce(
        &mut state,
        AppCommand::OpenInstalled(Box::new(OpenLoaded {
            document_key: target.document_key,
            path_key: target.path_key.clone(),
            identity: DiskIdentity {
                len: 0,
                modified: None,
                unix_ids: None,
                content_sha256: None
            },
            rope: DocumentRope::from_bytes(b"").expect("empty fixture"),
            anchors: AnchorTable::new(),
            read_only: false,
        }))
    )
    .is_empty());
    (state, target)
}

fn assert_heading_reducer_publication_timing() {
    let (mut state, target) = heading_fixture();
    assert!(type_at(&mut state, &target, 0, "#heading").is_empty());
    assert!(type_at(&mut state, &target, 1, " ").is_empty());
    let committed = state.document.revision();
    assert_eq!(state.last_outcome, Some(CoreOutcome::Committed(committed)));
    assert_eq!(state.document.rope().to_bytes(), b"# heading");
    report_heading(&mut state, &target);
    let mode = state
        .active_typed_trigger()
        .expect("prefix recognized before trailing text");
    assert_eq!(mode.trigger.kind, BlockTriggerKind::Heading(1));
    assert_eq!(mode.trigger.delimiter, "# ");
    assert_eq!((mode.row, mode.revision), (0, committed));

    // Move the edit caret inside the marker, then type another space. Before
    // the worker replies, the old source still has a recognizable prefix and
    // last_outcome still names the prior real commit: the flight guard matters.
    state.installed_selection =
        SelectionMetadata::Present(SelectionSnapshot::caret_at(1, Affinity::After));
    let effects = type_at(&mut state, &target, 1, " ");
    let [Effect::RepairSelection {
        target: repair_target,
        job,
        staged,
        requested,
    }] = <[_; 1]>::try_from(effects).expect("one repair effect")
    else {
        panic!("selection repair required")
    };
    assert!(state.selection_publication.is_some());
    assert_eq!(state.last_outcome, Some(CoreOutcome::Committed(committed)));
    assert_eq!(state.document.revision(), committed);
    assert_eq!(state.document.rope().to_bytes(), b"# heading");
    assert!(
        state.active_typed_trigger().is_some(),
        "prior mode is still a candidate"
    );
    report_heading(&mut state, &target);
    assert!(
        state.typed_trigger.is_none(),
        "in-flight notification clears the prior mode"
    );
    assert!(
        state.selection_publication.is_some(),
        "recognition does not consume the flight"
    );
    assert_eq!(state.document.revision(), committed);

    let result = editxr_projection::selection_worker::repair_staged_selection(
        *staged,
        job,
        requested,
        |_| Ok(()),
    )
    .expect("repair succeeds");
    assert!(reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::SelectionRepaired {
            target: repair_target,
            result: Ok(result),
        })
    )
    .is_empty());
    assert!(state.selection_publication.is_none());
    assert_eq!(state.document.rope().to_bytes(), b"#  heading");
    assert_eq!(state.document.revision(), committed.next());
    assert!(
        state.typed_trigger.is_none(),
        "completion does not replay the skipped notification"
    );
    report_heading(&mut state, &target);
    assert_eq!(
        state
            .active_typed_trigger()
            .expect("recognition after publication")
            .trigger
            .kind,
        BlockTriggerKind::Heading(1)
    );
}
