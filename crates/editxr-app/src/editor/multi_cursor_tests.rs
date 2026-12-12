//! Integration tests for R935 post-v1 multi-cursor editing (#660).
//!
//! Covers `R935-MCUR-01..05`, the four Gherkin scenarios, and the STE dimensions
//! (`boundary`, `state_edge`, `concurrency_order`, and `frame_render`).

use editxr_core::command::{CursorByteRange, MultiCursorError, RpcEnvelope, RpcRequest};
use editxr_core::CellPosition;
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRef, BufferRevision, ClientId, EditOp, LogicalPosition,
    MutationOrigin, Transaction, TransactionId, TransactionMetadata,
};

use super::multi_cursor::SecondaryCursor;
use super::tests::create_test_app;
use super::*;

fn doc_text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).expect("UTF-8 test fixture")
}

fn revision(app: &EditorApp) -> u64 {
    app.editor_state.document.revision().get()
}

fn keys(app: &mut EditorApp, names: &[&str]) {
    for name in names {
        app.handle_key(name);
    }
}

fn app_at(text: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(text);
    let _ = app.render_frame(80, 24);
    (app, dir)
}

// R935-MCUR-01, R935-MCUR-02: Scenario "Add cursor above or below and type once"
// Given a three-line UTF-8 document with the primary cursor at line 1 column 2,
// when the user adds a secondary cursor on line 2 and types "x",
// then one semantic transaction inserts "x" at both cursors in descending offset order
// and advances the document revision once.
// mutant: M660-ignore-secondary-insert - typing only at primary cursor leaves secondary line unchanged.
// traceability: untraced - R935-MCUR-01/02 post-v1 multi-cursor slice (#660) has no authorized manifest row (EX-660).
#[test]
fn r935_mcur_scenario_1_add_cursor_above_or_below_and_type_once() {
    let (mut app, _dir) = app_at("ab1\ncd2\nef3\n");
    keys(&mut app, &["right", "right"]);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));

    // Add secondary cursor below on line 1 (zero-based) via Ctrl+Alt+Down.
    keys(&mut app, &["ctrl+alt+down"]);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    assert_eq!(app.secondary_cursors(), &[SecondaryCursor::point(1, 2)]);

    // Adding a duplicate position at the primary cursor or existing secondary cursor is deduplicated.
    assert!(!app.add_secondary_cursor_at(0, 2));
    assert!(!app.add_secondary_cursor_at(1, 2));
    assert_eq!(app.secondary_cursors().len(), 1);

    // Type "x" once: both cursors receive "x" in one atomic transaction.
    let rev_before = revision(&app);
    keys(&mut app, &["x"]);
    assert_eq!(doc_text(&app), "abx1\ncdx2\nef3\n");
    assert_eq!(revision(&app), rev_before + 1);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 3));
    assert_eq!(app.secondary_cursors(), &[SecondaryCursor::point(1, 3)]);

    // Also verify adding a cursor ABOVE when primary is on line 2.
    let (mut app_up, _dir_up) = app_at("ab1\ncd2\nef3\n");
    keys(&mut app_up, &["down", "down", "right"]);
    assert_eq!((app_up.cursor_row, app_up.cursor_col), (2, 1));
    keys(&mut app_up, &["ctrl+alt+up", "z"]);
    assert_eq!(doc_text(&app_up), "ab1\nczd2\nezf3\n");
    assert_eq!(revision(&app_up), 1);
    assert_eq!((app_up.cursor_row, app_up.cursor_col), (2, 2));
    assert_eq!(app_up.secondary_cursors(), &[SecondaryCursor::point(1, 2)]);
}

// R935-MCUR-02: Scenario "Overlapping multi-cursor selections collapse deterministically"
// Given two cursors whose selections overlap on the same line,
// when the user deletes or types replacement text,
// then the ranges merge into one deterministic edit and no duplicate or out-of-bounds
// operation is committed.
// mutant: M660-skip-overlap-merge - unmerged overlapping selections double-delete or fail reducer bounds.
// traceability: untraced - R935-MCUR-02 post-v1 multi-cursor overlap slice (#660) has no authorized manifest row (EX-660).
#[test]
fn r935_mcur_scenario_2_overlapping_selections_collapse_deterministically() {
    let (mut app, _dir) = app_at("abcdef\nsecond\n");
    // Primary selection covers bytes 1..4 ("bcd").
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.cursor_row = 0;
    app.cursor_col = 4;

    // Secondary selection overlaps on the same line covering bytes 2..5 ("cde").
    assert!(app.add_secondary_selection(0, 2, 0, 5));
    assert_eq!(app.secondary_cursors().len(), 1);

    keys(&mut app, &["X"]);
    assert_eq!(doc_text(&app), "aXf\nsecond\n");
    assert_eq!(revision(&app), 1);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    assert!(
        !app.has_secondary_cursors(),
        "merged overlapping selections collapse to the single resulting cursor"
    );

    // Also verify overlapping deletion (Backspace) on overlapping selections.
    let (mut app_del, _dir_del) = app_at("abcdef\n");
    app_del.selection_anchor_row = Some(0);
    app_del.selection_anchor_col = Some(1);
    app_del.cursor_row = 0;
    app_del.cursor_col = 4;
    assert!(app_del.add_secondary_selection(0, 3, 0, 6));
    keys(&mut app_del, &["backspace"]);
    assert_eq!(doc_text(&app_del), "a\n");
    assert_eq!(revision(&app_del), 1);
    assert_eq!((app_del.cursor_row, app_del.cursor_col), (0, 1));
    assert!(!app_del.has_secondary_cursors());
}

// R935-MCUR-03: Scenario "Invalid secondary range fails closed"
// Given a multi-cursor command containing an invalid byte range or stale revision,
// when the reducer validates the transaction,
// then the command is rejected and document content, revision, history and cursor state
// remain unchanged.
// mutant: M660-partial-commit-on-invalid-secondary - applying valid primary range when secondary is invalid mutates document.
// traceability: untraced - R935-MCUR-03 post-v1 multi-cursor fail-closed slice (#660) has no authorized manifest row (EX-660).
#[test]
fn r935_mcur_scenario_3_invalid_secondary_range_or_refusal_fails_closed() {
    let (mut app, _dir) = app_at("aé1\nbé2\n");
    app.cursor_row = 0;
    app.cursor_col = 3; // after 'é' (bytes 1..3)
    assert!(app.add_secondary_cursor_at(1, 3));
    let snapshot_before = app.cursor_set_snapshot();
    let bytes_before = app.document_bytes();
    let rev_before = revision(&app);
    let history_before = app.editor_state.document.history().applied().len();

    // 1. Invalid UTF-8 boundary (byte 2 is inside 'é' on line 0).
    let err = app
        .try_apply_multi_cursor_ranges(
            &[CursorByteRange::point(0), CursorByteRange::point(2)],
            "!",
            "bad",
        )
        .expect_err("mid-scalar byte offset must be rejected");
    assert!(matches!(
        err,
        MultiCursorError::InvalidBoundary {
            index: 1,
            offset: 2,
            ..
        }
    ));
    assert_eq!(app.document_bytes(), bytes_before);
    assert_eq!(revision(&app), rev_before);
    assert_eq!(
        app.editor_state.document.history().applied().len(),
        history_before
    );
    assert_eq!(app.cursor_set_snapshot(), snapshot_before);

    // 2. Inverted range.
    let err = app
        .try_apply_multi_cursor_ranges(
            &[CursorByteRange::point(0), CursorByteRange::new(4, 1)],
            "!",
            "inv",
        )
        .expect_err("inverted byte range must be rejected");
    assert_eq!(
        err,
        MultiCursorError::InvertedRange {
            index: 1,
            start: 4,
            end: 1
        }
    );
    assert_eq!(app.document_bytes(), bytes_before);
    assert_eq!(revision(&app), rev_before);
    assert_eq!(app.cursor_set_snapshot(), snapshot_before);

    // 3. Reducer refusal (e.g. read-only mode) during multi-cursor typing leaves cursor set,
    // document, revision, and history untouched.
    app.readonly = true;
    keys(&mut app, &["x"]);
    assert_eq!(app.document_bytes(), bytes_before);
    assert_eq!(revision(&app), rev_before);
    assert_eq!(
        app.editor_state.document.history().applied().len(),
        history_before
    );
    assert_eq!(app.cursor_set_snapshot(), snapshot_before);
}

// R935-MCUR-04: Scenario "Undo and redo restore multi-cursor edits as one unit"
// Given a committed multi-cursor insertion across three lines,
// when the user invokes undo and then redo,
// then undo restores all three lines and cursor positions in one step
// and redo reapplies all three edits in one step.
// mutant: M660-drop-history-cursor-snapshot - omitting pre/post cursor snapshot loses secondary cursors on undo/redo.
// traceability: untraced - R935-MCUR-04 post-v1 multi-cursor undo/redo slice (#660) has no authorized manifest row (EX-660).
#[test]
fn r935_mcur_scenario_4_undo_and_redo_restore_multi_cursor_edits_as_one_unit() {
    let (mut app, _dir) = app_at("one\ntwo\nthree\n");
    keys(&mut app, &["right", "ctrl+alt+down", "ctrl+alt+down"]);
    let pre_edit_cursors = app.cursor_set_snapshot();
    assert_eq!(pre_edit_cursors.primary_row, 0);
    assert_eq!(pre_edit_cursors.primary_col, 1);
    assert_eq!(
        pre_edit_cursors.secondary,
        vec![SecondaryCursor::point(1, 1), SecondaryCursor::point(2, 1)]
    );

    keys(&mut app, &["-"]);
    assert_eq!(doc_text(&app), "o-ne\nt-wo\nt-hree\n");
    assert_eq!(revision(&app), 1);
    let post_edit_cursors = app.cursor_set_snapshot();
    assert_eq!(post_edit_cursors.primary_col, 2);
    assert_eq!(
        post_edit_cursors.secondary,
        vec![SecondaryCursor::point(1, 2), SecondaryCursor::point(2, 2)]
    );

    // Even if the user cleared secondary cursors before pressing Ctrl+Z, one Undo restores
    // the pre-edit document AND the complete pre-edit cursor set.
    keys(&mut app, &["esc"]);
    assert!(!app.has_secondary_cursors());

    keys(&mut app, &["ctrl+z"]);
    assert_eq!(doc_text(&app), "one\ntwo\nthree\n");
    assert_eq!(revision(&app), 2);
    assert_eq!(app.cursor_set_snapshot(), pre_edit_cursors);

    // One Redo restores the complete post-edit document and post-edit cursor set.
    keys(&mut app, &["ctrl+y"]);
    assert_eq!(doc_text(&app), "o-ne\nt-wo\nt-hree\n");
    assert_eq!(revision(&app), 3);
    assert_eq!(app.cursor_set_snapshot(), post_edit_cursors);
}

// R935-MCUR-01, R935-MCUR-02: STE boundary — first byte, last byte, empty line,
// CRLF/LF line endings, multi-byte scalar (é, CJK, emoji), and maximum cursors on visible lines.
// mutant: M660-unsnapped-utf8-col - skipping prev_char_boundary snap allows mid-codepoint secondary cursor.
// traceability: untraced - R935-MCUR-01/02 post-v1 multi-cursor boundary slice (#660) has no authorized manifest row (EX-660).
#[test]
fn r935_mcur_ste_boundary_utf8_crlf_empty_line_and_visible_lines() {
    // 1. Multi-byte scalars (é = 2 bytes, 中 = 3 bytes, 🚀 = 4 bytes) and empty line:
    // adding a secondary cursor at a mid-scalar byte column snaps back to a valid UTF-8 boundary.
    let (mut app, _dir) = app_at("aé\n\n中b\n🚀c\n");
    // Place primary cursor at end of line 3 ("🚀c", col 5).
    app.cursor_row = 3;
    app.cursor_col = 5;
    // Add secondary cursor at mid-scalar offsets on line 0 ('é' is bytes 1..3), line 1 (empty),
    // and line 2 ('中' is bytes 0..3).
    assert!(app.add_secondary_cursor_at(0, 2)); // snaps to byte 1 (start of 'é')
    assert!(app.add_secondary_cursor_at(1, 9)); // clamps to byte 0 on empty line
    assert!(app.add_secondary_cursor_at(2, 2)); // snaps to byte 0 (start of '中')
    assert_eq!(
        app.secondary_cursors(),
        &[
            SecondaryCursor::point(0, 1),
            SecondaryCursor::point(1, 0),
            SecondaryCursor::point(2, 0),
        ]
    );
    keys(&mut app, &["!"]);
    assert_eq!(doc_text(&app), "a!é\n!\n!中b\n🚀c!\n");

    // 2. CRLF line endings preserved on multi-cursor insert and newline.
    let (mut app_crlf, _dir_crlf) = app_at("ab\r\ncd\r\n");
    keys(&mut app_crlf, &["right", "ctrl+alt+down", "X"]);
    assert_eq!(doc_text(&app_crlf), "aXb\r\ncXd\r\n");

    // 3. First byte, last byte, and 24 visible lines with cursors on every line.
    let mut many_lines = String::new();
    for i in 0..24 {
        use std::fmt::Write as _;
        let _ = writeln!(many_lines, "line{i:02}");
    }
    let (mut app_many, _dir_many) = app_at(&many_lines);
    for _ in 1..24 {
        assert!(app_many.add_cursor_below());
    }
    assert_eq!(app_many.secondary_cursors().len(), 23);
    keys(&mut app_many, &["#"]);
    for (idx, line) in doc_text(&app_many).lines().enumerate() {
        assert_eq!(line, format!("#line{idx:02}"));
    }
}

// R935-MCUR-01..05: STE state_edge — add cursor above/below, remove secondary cursor,
// clear to primary cursor, type, backspace, delete, undo, redo, save after multi-cursor edit.
// mutant: M660-ignore-escape-clear - failing to clear secondary cursors on Esc mutates multiple lines during single-cursor typing.
// traceability: untraced - R935-MCUR-01..05 post-v1 multi-cursor lifecycle slice (#660) has no authorized manifest row (EX-660).
#[test]
fn r935_mcur_ste_state_edge_lifecycle_and_save_after_multi_cursor_edit() {
    let (mut app, _dir) = app_at("cat\ndog\nfox\n");
    keys(&mut app, &["right"]); // (0, 1)
    keys(&mut app, &["ctrl+alt+down", "ctrl+alt+down"]);
    assert_eq!(app.secondary_cursors().len(), 2);

    // Remove last secondary cursor via ctrl+alt+u leaves only row 1 secondary cursor.
    keys(&mut app, &["ctrl+alt+u"]);
    assert_eq!(app.secondary_cursors(), &[SecondaryCursor::point(1, 1)]);

    // Type 'u', then Backspace, then Delete forward.
    keys(&mut app, &["u"]);
    assert_eq!(doc_text(&app), "cuat\nduog\nfox\n");
    keys(&mut app, &["backspace"]);
    assert_eq!(doc_text(&app), "cat\ndog\nfox\n");
    keys(&mut app, &["delete"]);
    assert_eq!(doc_text(&app), "ct\ndg\nfox\n");

    // Clear secondary cursors via Esc; single-cursor typing only edits row 0 (R935-MCUR-05).
    keys(&mut app, &["esc"]);
    assert!(!app.has_secondary_cursors());
    keys(&mut app, &["a"]);
    assert_eq!(doc_text(&app), "cat\ndg\nfox\n");

    // Save after multi-cursor edit succeeds through the normal file worker path.
    keys(&mut app, &["ctrl+s"]);
    app.drain_file_work_for(std::time::Duration::from_secs(2));
    assert!(app.editor_state.document.is_clean());
}

// R935-MCUR-02, R935-MCUR-05: STE concurrency_order — human multi-cursor edit followed by
// agent transaction or stale agent revision; single-writer ordering preserved.
// mutant: M660-accept-stale-agent-after-multi-cursor - skipping revision check admits stale agent edit after multi-cursor commit.
// traceability: untraced - R935-MCUR-02/05 post-v1 multi-cursor concurrency slice (#660) has no authorized manifest row (EX-660).
#[test]
fn r935_mcur_ste_concurrency_order_human_multi_cursor_and_agent_transactions() {
    let (mut app, _dir) = app_at("aa\nbb\n");
    keys(&mut app, &["ctrl+alt+down", "1"]);
    assert_eq!(doc_text(&app), "1aa\n1bb\n");
    assert_eq!(revision(&app), 1);

    // Stale agent transaction targeting base_revision 0 is rejected by the single-writer reducer.
    let stale_tx = Transaction {
        id: TransactionId("agent-stale".into()),
        origin: MutationOrigin::Agent {
            client_id: ClientId("agent-1".into()),
        },
        base_revision: BufferRevision::INITIAL,
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("cursor_mc_0_0".into()),
                affinity: Affinity::After,
            },
            text: "STALE".into(),
        }],
        metadata: TransactionMetadata::default(),
    };
    let ws = app.editor_state.workspace_id().map(str::to_owned);
    let effects = reduce(
        &mut app.editor_state,
        AppCommand::Rpc(RpcEnvelope {
            client_id: ClientId("agent-1".into()),
            request_id: "req-stale".into(),
            request: RpcRequest::ApplyTransaction {
                transaction: Box::new(stale_tx),
                workspace_id: ws.clone(),
                expected_revision: Some(BufferRevision::INITIAL),
            },
        }),
    );
    assert_eq!(effects.len(), 1);
    assert_eq!(doc_text(&app), "1aa\n1bb\n");
    assert_eq!(revision(&app), 1);

    // Current-revision agent transaction commits cleanly after the multi-cursor edit.
    let anchor_id = AnchorId("agent_end".into());
    let _ = app.editor_state.anchors.insert_anchor(Anchor {
        id: anchor_id.clone(),
        affinity: Affinity::Before,
        position: LogicalPosition::ByteOffset(doc_text(&app).len()),
    });
    let valid_tx = Transaction {
        id: TransactionId("agent-ok".into()),
        origin: MutationOrigin::Agent {
            client_id: ClientId("agent-1".into()),
        },
        base_revision: app.editor_state.document.revision(),
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id,
                affinity: Affinity::After,
            },
            text: "cc\n".into(),
        }],
        metadata: TransactionMetadata::default(),
    };
    let _ = reduce(
        &mut app.editor_state,
        AppCommand::Rpc(RpcEnvelope {
            client_id: ClientId("agent-1".into()),
            request_id: "req-ok".into(),
            request: RpcRequest::ApplyTransaction {
                transaction: Box::new(valid_tx),
                workspace_id: ws,
                expected_revision: Some(BufferRevision::from_u64(1)),
            },
        }),
    );
    assert_eq!(doc_text(&app), "1aa\n1bb\ncc\n");
    assert_eq!(revision(&app), 2);
}

// R935-MCUR-01, R935-MCUR-05: STE frame_render — primary and secondary cursor projections
// remain deterministic in Frame without changing single-cursor snapshots.
// mutant: M660-skip-secondary-frame-paint - omitting paint_secondary_cursors leaves secondary cursor cells unhighlighted in Frame.
// traceability: untraced - R935-MCUR-01/05 post-v1 multi-cursor frame slice (#660) has no authorized manifest row (EX-660).
#[test]
fn r935_mcur_ste_frame_render_projections_deterministic_and_single_cursor_unchanged() {
    let (mut app, _dir) = app_at("hello\nworld\n");
    keys(&mut app, &["right", "right"]);
    let single_frame_before = app.render_frame(40, 10);
    assert_eq!(
        single_frame_before.cursor(),
        Some(CellPosition { row: 0, col: 2 })
    );
    assert!(app.secondary_cursor_frame_positions(40, 10).is_empty());

    // Add a secondary cursor on row 1 col 2 and render.
    keys(&mut app, &["ctrl+alt+down"]);
    let multi_frame = app.render_frame(40, 10);
    assert_eq!(
        multi_frame.cursor(),
        Some(CellPosition { row: 0, col: 2 }),
        "primary hardware cursor stays at primary position"
    );
    assert_eq!(
        app.secondary_cursor_frame_positions(40, 10),
        vec![CellPosition { row: 1, col: 2 }]
    );
    let sec_cell = multi_frame
        .cell(CellPosition { row: 1, col: 2 })
        .expect("secondary cursor cell in frame");
    assert!(
        sec_cell.modifiers.reverse,
        "secondary cursor cell is highlighted deterministically in Frame"
    );

    // Clearing secondary cursors produces a Frame identical to the single-cursor Frame (R935-MCUR-05).
    keys(&mut app, &["esc"]);
    let cleared_frame = app.render_frame(40, 10);
    assert_eq!(cleared_frame, single_frame_before);
}

fn select_next_occurrence(app: &mut EditorApp) {
    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Select Next Occurrence");
    app.handle_key("enter");
}

// mutant: M673-no-palette-dispatch leaves the complete selection set unchanged.
// traceability: untraced - R935-MCUR2-01/05 post-v1 occurrence slice (#673) has no authorized manifest row (EX-673).
#[test]
fn r935_mcur2_palette_occurrences_share_one_atomic_edit_and_history() {
    let (mut app, _dir) = app_at("cat cat cat");
    app.raw_view = true;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(0);
    app.cursor_col = 3;
    let before = app.cursor_set_snapshot();
    select_next_occurrence(&mut app);
    assert_eq!(
        app.secondary_cursors(),
        &[SecondaryCursor::with_selection(0, 7, 0, 4)]
    );
    select_next_occurrence(&mut app);
    assert_eq!(app.secondary_cursors().len(), 2);
    assert_eq!(revision(&app), 0);
    assert_eq!(app.cursor_col, before.primary_col);
    assert_eq!(app.selection_anchor_col, before.primary_anchor_col);
    let selected = app.cursor_set_snapshot();
    app.handle_key("X");
    assert_eq!(doc_text(&app), "X X X");
    assert_eq!(revision(&app), 1);
    app.handle_key("ctrl+z");
    assert_eq!(doc_text(&app), "cat cat cat");
    assert_eq!(app.cursor_set_snapshot(), selected);
    app.handle_key("ctrl+y");
    assert_eq!(doc_text(&app), "X X X");
}

fn occurrence_app(
    text: &str,
    start: usize,
    end: usize,
) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(text);
    app.raw_view = true;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(start);
    app.cursor_col = end;
    (app, dir)
}

// mutant: M673-ignore-wrap either misses the first match or repeats the last match.
// traceability: untraced - R935-MCUR2-01/02 post-v1 bounded occurrence order (#673), no manifest row (EX-673).
#[test]
fn r935_mcur2_reversed_wrap_exhaustion_and_no_history() {
    let (mut app, _dir) = occurrence_app("aa aa aa", 8, 6);
    select_next_occurrence(&mut app);
    assert_eq!(
        app.secondary_cursors(),
        &[SecondaryCursor::with_selection(0, 2, 0, 0)]
    );
    select_next_occurrence(&mut app);
    assert_eq!(
        app.secondary_cursors(),
        &[
            SecondaryCursor::with_selection(0, 2, 0, 0),
            SecondaryCursor::with_selection(0, 5, 0, 3),
        ]
    );
    let selected = app.cursor_set_snapshot();
    for _ in 0..3 {
        select_next_occurrence(&mut app);
        assert_eq!(app.cursor_set_snapshot(), selected);
    }
    assert_eq!((app.cursor_col, app.selection_anchor_col), (6, Some(8)));
    assert!(app
        .notification
        .as_deref()
        .unwrap()
        .contains("No more occurrences"));
    assert!(app.editor_state.document.history().applied().is_empty());
    assert_eq!(revision(&app), 0);
}

// mutant: M673-ignore-overlap appends a range already occupied by a cursor.
// traceability: untraced - R935-MCUR2-02 overlap/duplicate refusal (#673), no manifest row (EX-673).
#[test]
fn r935_mcur2_overlap_duplicates_and_literal_not_regex() {
    let (mut app, _dir) = occurrence_app("aaaa aaaa", 0, 2);
    assert!(app.add_secondary_selection(0, 2, 0, 4));
    select_next_occurrence(&mut app);
    assert_eq!(app.secondary_cursors().len(), 2);
    assert_eq!(
        app.secondary_cursors()[1],
        SecondaryCursor::with_selection(0, 7, 0, 5)
    );
    let (mut literal, _dir2) = occurrence_app("a.* a.* A.* axx", 0, 3);
    select_next_occurrence(&mut literal);
    assert_eq!(
        literal.secondary_cursors(),
        &[SecondaryCursor::with_selection(0, 7, 0, 4)]
    );
    let before = literal.cursor_set_snapshot();
    select_next_occurrence(&mut literal);
    assert_eq!(literal.cursor_set_snapshot(), before);
}

// mutant: M673-split-grapheme selects the a inside a combining cluster.
// traceability: untraced - R935-MCUR2-02 exact UTF-8 and whole graphemes (#673), no manifest row (EX-673).
#[test]
fn r935_mcur2_combining_zwj_normalization_and_crlf() {
    let (mut app, _dir) = occurrence_app("a a\u{301} a", 0, 1);
    select_next_occurrence(&mut app);
    assert_eq!(
        app.secondary_cursors(),
        &[SecondaryCursor::with_selection(0, 7, 0, 6)]
    );
    let (mut normalized, _dir2) = occurrence_app("é e\u{301} é", 0, 2);
    select_next_occurrence(&mut normalized);
    assert_eq!(
        normalized.secondary_cursors(),
        &[SecondaryCursor::with_selection(0, 9, 0, 7)]
    );
    let emoji = "👩‍💻";
    let (mut zwj, _dir3) = occurrence_app(&format!("{emoji} {emoji}"), 0, emoji.len());
    select_next_occurrence(&mut zwj);
    assert_eq!(zwj.secondary_cursors().len(), 1);
    let (mut split, _dir4) = occurrence_app(&format!("{emoji} {emoji}"), 0, 4);
    let before = split.cursor_set_snapshot();
    select_next_occurrence(&mut split);
    assert_eq!(split.cursor_set_snapshot(), before);
    let (mut crlf, _dir5) = occurrence_app("x\r\nx", 0, 1);
    select_next_occurrence(&mut crlf);
    assert_eq!(
        crlf.secondary_cursors(),
        &[SecondaryCursor::with_selection(1, 1, 1, 0)]
    );
    crlf.clear_secondary_cursors();
    crlf.cursor_row = 1;
    crlf.cursor_col = 1;
    let before = crlf.cursor_set_snapshot();
    select_next_occurrence(&mut crlf);
    assert_eq!(crlf.cursor_set_snapshot(), before);
}

// mutant: M673-ignore-seed-cap allocates/captures an oversized literal.
// traceability: untraced - R935-MCUR2-03 seed empty/N/N+1 (#673), no manifest row (EX-673).
#[test]
fn r935_mcur2_literal_limits_empty_and_multiline_are_atomic() {
    for size in [4096, 4097] {
        let literal = "a".repeat(size);
        let (mut app, _dir) = occurrence_app(&format!("{literal} {literal}"), 0, size);
        let before = app.cursor_set_snapshot();
        select_next_occurrence(&mut app);
        if size == 4096 {
            assert_eq!(app.secondary_cursors().len(), 1);
        } else {
            assert_eq!(app.cursor_set_snapshot(), before);
        }
        assert_eq!(revision(&app), 0);
    }
    let (mut app, _dir) = occurrence_app("x\nx", 0, 0);
    let before = app.cursor_set_snapshot();
    select_next_occurrence(&mut app);
    assert_eq!(app.cursor_set_snapshot(), before);
    app.cursor_row = 1;
    app.cursor_col = 1;
    let before = app.cursor_set_snapshot();
    select_next_occurrence(&mut app);
    assert_eq!(app.cursor_set_snapshot(), before);
}

// mutant: M673-ignore-source-cap materializes an ineligible oversized search view.
// traceability: untraced - R935-MCUR2-03 source byte N/N+1 (#673), no manifest row (EX-673).
#[test]
fn r935_mcur2_source_limits_and_large_repeated_text() {
    for size in [1_048_576, 1_048_577] {
        let source = format!("a {}a", "x".repeat(size - 3));
        assert_eq!(source.len(), size);
        let (mut app, _dir) = occurrence_app(&source, 0, 1);
        let before = app.cursor_set_snapshot();
        select_next_occurrence(&mut app);
        if size == 1_048_576 {
            assert_eq!(app.secondary_cursors().len(), 1);
        } else {
            assert_eq!(app.cursor_set_snapshot(), before);
        }
    }
}

// mutant: M673-append-past-cap appends a 257th selection or drops the old set.
// traceability: untraced - R935-MCUR2-03 inherited and 256 total cap (#673), no manifest row (EX-673).
#[test]
fn r935_mcur2_total_cap_and_budget_boundary() {
    let (mut app, _dir) = occurrence_app(&"a ".repeat(256), 0, 1);
    for i in 1..255 {
        assert!(app.add_secondary_selection(0, i * 2, 0, i * 2 + 1));
    }
    select_next_occurrence(&mut app);
    assert_eq!(app.secondary_cursors().len(), 255);
    let before = app.cursor_set_snapshot();
    select_next_occurrence(&mut app);
    assert_eq!(app.cursor_set_snapshot(), before);
    assert_eq!(
        app.select_next_occurrence_with_budget(0),
        Err("Occurrence selection cursor limit reached")
    );
    for budget in [11, 12] {
        let (mut bounded, _dir2) = occurrence_app("a a", 0, 1);
        let before = bounded.cursor_set_snapshot();
        let result = bounded.select_next_occurrence_with_budget(budget);
        if budget == 12 {
            assert!(result.is_ok());
            assert_eq!(bounded.secondary_cursors().len(), 1);
        } else {
            assert_eq!(result, Err("Occurrence search work budget depleted"));
            assert_eq!(bounded.cursor_set_snapshot(), before);
        }
    }
}

// mutant: M673-ignore-context-join retains a continuation after a document/selection generation changes.
// traceability: untraced - R935-MCUR2-04 lifetime and selection invalidation (#673), no manifest row (EX-673).
#[test]
fn r935_mcur2_document_revision_primary_and_generation_invalidation() {
    let (mut app, _dir) = occurrence_app("a a a", 0, 1);
    select_next_occurrence(&mut app);
    assert!(app.has_occurrence_continuation());
    app.editor_state
        .document_key
        .as_mut()
        .unwrap()
        .open_generation += 1;
    app.retire_stale_occurrence();
    assert!(!app.has_occurrence_continuation());
    select_next_occurrence(&mut app);
    assert!(app.has_occurrence_continuation());
    app.handle_key("left");
    assert!(!app.has_occurrence_continuation());
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(0);
    app.cursor_col = 1;
    select_next_occurrence(&mut app);
    app.remove_last_secondary_cursor();
    assert!(!app.has_occurrence_continuation());
    select_next_occurrence(&mut app);
    app.handle_key("X");
    assert!(!app.has_occurrence_continuation());
    app.handle_key("ctrl+z");
    assert!(!app.has_occurrence_continuation());
}

// mutant: M673-bypass-context admits the raw-only action in a rendered or modal context.
// traceability: untraced - R935-MCUR2-06 execution context and disabled capability (#673), no manifest row (EX-673).
#[test]
fn r935_mcur2_unsupported_context_and_capability_refuse() {
    let (mut app, _dir) = occurrence_app("a a", 0, 1);
    app.raw_view = false;
    let before = app.cursor_set_snapshot();
    select_next_occurrence(&mut app);
    assert_eq!(app.cursor_set_snapshot(), before);
    app.raw_view = true;
    app.modal_editing.mode = super::modal_editing::Mode::Normal;
    select_next_occurrence(&mut app);
    assert_eq!(app.cursor_set_snapshot(), before);
    app.modal_editing.mode = super::modal_editing::Mode::Disabled;
    app.command_palette.set_raw_source(true);
    app.command_palette
        .open(editxr_core::command_palette::PaletteContext::default());
    app.command_palette
        .set_query("Edit: Select Next Occurrence");
    app.handle_key("enter");
    assert_eq!(app.cursor_set_snapshot(), before);
    app.command_palette.close();
    app.open_command_palette();
    app.command_palette
        .set_query("Edit: Select Next Occurrence");
    app.raw_view = false; // context changes after catalog construction
    app.handle_key("enter");
    assert_eq!(app.cursor_set_snapshot(), before);
    app.command_palette.close();
    app.raw_view = true;
    select_next_occurrence(&mut app);
    assert_eq!(
        app.secondary_cursors().len(),
        1,
        "positive admission control"
    );
}

// mutant: M673-primary-paste replaces only the primary selection or inserts after a denial.
// traceability: untraced - R935-MCUR2-05/06 real paste event and atomic refusal (#673), no manifest row (EX-673).
#[test]
fn r935_mcur2_paste_event_uses_atomic_set_and_refuses_without_fallback() {
    let (mut app, _dir) = occurrence_app("a a a", 0, 1);
    select_next_occurrence(&mut app);
    select_next_occurrence(&mut app);
    let before = app.cursor_set_snapshot();
    let mut screen = Screen::default();
    app.readonly = true;
    apply_loop_event(&mut app, &mut screen, Some(InputEvent::Paste("Z".into())));
    assert_eq!(doc_text(&app), "a a a");
    assert_eq!(app.cursor_set_snapshot(), before);
    app.readonly = false;
    app.paste_limit_bytes = 1;
    apply_loop_event(&mut app, &mut screen, Some(InputEvent::Paste("ZZ".into())));
    assert_eq!(doc_text(&app), "a a a");
    assert_eq!(app.cursor_set_snapshot(), before);
    apply_loop_event(&mut app, &mut screen, Some(InputEvent::Paste("Z".into())));
    assert_eq!(doc_text(&app), "Z Z Z");
    assert_eq!(revision(&app), 1);
    app.handle_key("ctrl+z");
    assert_eq!(doc_text(&app), "a a a");
    assert_eq!(app.cursor_set_snapshot(), before);
}

// mutant: M673-clamp-invalid-secondary silently repairs the bad target and partially edits.
// traceability: untraced - R935-MCUR2-05 actual input invalid target refuses atomically (#673), no manifest row (EX-673).
#[test]
fn r935_mcur2_invalid_target_typing_deletion_and_paste_have_no_primary_fallback() {
    for key in ["X", "backspace", "delete", "paste"] {
        let (mut app, _dir) = occurrence_app("a a", 0, 1);
        select_next_occurrence(&mut app);
        assert_eq!(app.secondary_cursors().len(), 1);
        app.multi_cursor.secondary[0].col = usize::MAX;
        let before = app.cursor_set_snapshot();
        if key == "paste" {
            apply_loop_event(
                &mut app,
                &mut Screen::default(),
                Some(InputEvent::Paste("Z".into())),
            );
        } else {
            app.handle_key(key);
        }
        assert_eq!(doc_text(&app), "a a");
        assert_eq!(revision(&app), 0);
        assert_eq!(app.cursor_set_snapshot(), before);
        assert!(app.editor_state.document.history().applied().is_empty());
    }
}

// mutant: M673-collect-all-matches drains the budget past the first eligible occurrence.
// traceability: untraced - R935-MCUR2-03/07 first match bounded retention (#673), no manifest row (EX-673).
#[test]
fn r935_mcur2_repeated_text_stops_at_first_match_with_small_scan_budget() {
    let source = "a ".repeat(16_384);
    let (mut app, _dir) = occurrence_app(&source, 0, 1);
    assert!(app
        .select_next_occurrence_with_budget(source.len() * 2 + 8)
        .is_ok());
    assert_eq!(
        app.secondary_cursors(),
        &[SecondaryCursor::with_selection(0, 3, 0, 2)]
    );
}

// mutant: M673-ignore-prompt-join revives a continuation after a conflicting prompt.
// traceability: untraced - R935-MCUR2-04 prompt/Save As/manual selection lifetimes (#673), no manifest row (EX-673).
#[test]
fn r935_mcur2_prompts_and_primary_changes_retire_old_literal() {
    for prompt in ["ctrl+f", "ctrl+shift+s"] {
        let (mut app, _dir) = occurrence_app("a a b b", 0, 1);
        select_next_occurrence(&mut app);
        assert!(app.has_occurrence_continuation());
        app.handle_key(prompt);
        assert!(!app.has_occurrence_continuation());
        app.handle_key("esc");
    }
    let (mut app, _dir) = occurrence_app("a a b b", 0, 1);
    select_next_occurrence(&mut app);
    app.selection_anchor_col = Some(4);
    app.cursor_col = 5;
    select_next_occurrence(&mut app);
    assert!(app
        .secondary_cursors()
        .contains(&SecondaryCursor::with_selection(0, 7, 0, 6)));
}

// mutant: M673-ignore-open-lifetime joins same-path revision-zero replacement to old search.
// traceability: untraced - R935-MCUR2-04 close/reopen, active document and path identity (#673), no manifest row (EX-673).
#[test]
fn r935_mcur2_same_path_zero_revision_and_active_document_identity_join() {
    for change in 0..4 {
        let (mut app, _dir) = occurrence_app("a a a", 0, 1);
        select_next_occurrence(&mut app);
        assert!(app.has_occurrence_continuation());
        assert_eq!(revision(&app), 0);
        let key = app.editor_state.document_key;
        let path = app.editor_state.path_key.clone();
        match change {
            0 => app.editor_state.document_key = None, // closed
            1 => {
                app.editor_state
                    .document_key
                    .as_mut()
                    .unwrap()
                    .open_generation += 1;
            } // reopen same path/revision
            2 => {
                app.editor_state
                    .document_key
                    .as_mut()
                    .unwrap()
                    .editor_instance_id += 1;
            } // other active reducer document
            _ => app.editor_state.path_key = None,     // changed Save As/path binding
        }
        app.retire_stale_occurrence();
        assert!(!app.has_occurrence_continuation());
        app.editor_state.document_key = key;
        app.editor_state.path_key = path;
        assert!(
            !app.has_occurrence_continuation(),
            "returning to old context cannot revive it"
        );
    }
}

// mutant: M673-ignore-reload keeps offsets through a source revision change.
// traceability: untraced - R935-MCUR2-04 actual watcher reload and source lifetime (#673), no manifest row (EX-673).
#[test]
fn r935_mcur2_clean_watcher_reload_retires_occurrence() {
    let (mut app, _dir) = occurrence_app("a a a", 0, 1);
    select_next_occurrence(&mut app);
    assert!(app.has_occurrence_continuation());
    let path = app
        .editor_state
        .path_key
        .as_ref()
        .unwrap()
        .canonical_path
        .clone();
    std::fs::write(&path, "b b b").unwrap();
    app.apply_watcher_event(editxr_core::command::FsEvent::Modified(path));
    assert!(!app.has_occurrence_continuation());
    let deadline = Instant::now() + Duration::from_secs(3);
    while doc_text(&app) != "b b b" && Instant::now() < deadline {
        app.drain_reload_reads();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(doc_text(&app), "b b b");
    assert!(!app.has_occurrence_continuation());
}

// mutant: M673-ignore-suspend retains old search through the shared suspend/resume preparation.
// traceability: untraced - R935-MCUR2-04 job-control lifetime and narrow frame safety (#673), no manifest row (EX-673).
#[test]
fn r935_mcur2_suspend_resume_preparation_and_tiny_frames_preserve_source() {
    for _action in [JobControlAction::Suspend, JobControlAction::Resume] {
        let (mut app, _dir) = occurrence_app("界 界", 0, 3);
        select_next_occurrence(&mut app);
        assert!(app.has_occurrence_continuation());
        app.prepare_occurrence_job_control(); // same production preparation in BOTH real job-control arms
        assert!(!app.has_occurrence_continuation());
        for width in [1, 2, 3] {
            let frame = app.render_frame(width, 3);
            assert_eq!(frame.width(), width);
        }
        assert_eq!(doc_text(&app), "界 界");
        assert_eq!(revision(&app), 0);
    }
}

// mutant: M673-ignore-agent-revision retains a search literal after an admitted RPC transaction.
// traceability: untraced - R935-MCUR2-04/07 real agent-originated source mutation (#673), no manifest row (EX-673).
#[cfg(unix)]
#[test]
fn r935_mcur2_agent_revision_retires_continuation_without_searching() {
    let (mut app, _dir) = occurrence_app("a a a", 0, 1);
    select_next_occurrence(&mut app);
    assert!(app.has_occurrence_continuation());
    let anchor = AnchorId("mcur2-agent-end".into());
    let _ = app.editor_state.anchors.insert_anchor(Anchor {
        id: anchor.clone(),
        affinity: Affinity::Before,
        position: LogicalPosition::ByteOffset(5),
    });
    let transaction = Transaction {
        id: TransactionId("mcur2-agent".into()),
        origin: MutationOrigin::Agent {
            client_id: ClientId("agent-1".into()),
        },
        base_revision: app.editor_state.document.revision(),
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: anchor,
                affinity: Affinity::Before,
            },
            text: "!".into(),
        }],
        metadata: TransactionMetadata::default(),
    };
    let workspace_id = app.editor_state.workspace_id().map(str::to_owned);
    let effects = app.reduce_service_request(RpcEnvelope {
        client_id: ClientId("agent-1".into()),
        request_id: "mcur2-agent-rpc".into(),
        request: RpcRequest::ApplyTransaction {
            transaction: Box::new(transaction),
            workspace_id,
            expected_revision: Some(BufferRevision::INITIAL),
        },
    });
    app.run_effects(effects);
    assert_eq!(doc_text(&app), "a a a!");
    assert_eq!(revision(&app), 1);
    assert!(!app.has_occurrence_continuation());
}

fn select_all_occurrences(app: &mut EditorApp) {
    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Select All Occurrences");
    app.handle_key("enter");
}

fn secondary_texts(app: &EditorApp) -> Vec<(usize, usize, usize, usize)> {
    app.secondary_cursors()
        .iter()
        .map(|c| {
            (
                c.selection_anchor_row.unwrap(),
                c.selection_anchor_col.unwrap(),
                c.row,
                c.col,
            )
        })
        .collect()
}

// mutant: M935-3-no-dispatch leaves the cursor set unchanged after the palette row runs.
// traceability: untraced - R935-MCUR3-01/07 select-all over whole-grapheme matches (#673), no manifest row.
#[test]
fn select_all_occurrences_adds_every_whole_grapheme_match_in_order() {
    // The combining-mark foo is not on a grapheme boundary and is skipped.
    let text = "foo foo foo\nfoo foo\u{301} foo";
    let (mut app, _dir) = occurrence_app(text, 0, 3);
    select_all_occurrences(&mut app);
    assert_eq!(app.cursor_col, 3);
    assert_eq!(app.selection_anchor_col, Some(0));
    assert_eq!(
        secondary_texts(&app),
        vec![(0, 4, 0, 7), (0, 8, 0, 11), (1, 0, 1, 3), (1, 10, 1, 13)]
    );
    assert_eq!(revision(&app), 0);
    let selected = app.cursor_set_snapshot();
    app.handle_key("X");
    assert_eq!(doc_text(&app), "X X X\nX foo\u{301} X");
    assert_eq!(revision(&app), 1);
    app.handle_key("ctrl+z");
    assert_eq!(doc_text(&app), text);
    assert!(app.editor_state.document.history().applied().is_empty());
    assert_eq!(app.cursor_set_snapshot(), selected);
}

// mutant: M935-3-overlap-primary allows a match overlapping the primary or an existing secondary.
// traceability: untraced - R935-MCUR3-04 overlap skipping (#673), no manifest row.
#[test]
fn select_all_occurrences_skips_matches_overlapping_primary_or_existing_secondaries() {
    let (mut app, _dir) = occurrence_app("aaaa aaaa aa", 0, 2);
    assert!(app.add_secondary_selection(0, 5, 0, 7));
    select_all_occurrences(&mut app);
    assert_eq!(
        secondary_texts(&app),
        vec![(0, 2, 0, 4), (0, 5, 0, 7), (0, 7, 0, 9), (0, 10, 0, 12)]
    );
    // Same range set a second time adds nothing and keeps the set.
    let before = app.cursor_set_snapshot();
    select_all_occurrences(&mut app);
    assert_eq!(app.cursor_set_snapshot(), before);
    assert!(app
        .notification
        .as_deref()
        .unwrap()
        .contains("No other occurrences"));
}

// mutant: M935-3-partial-subset selects the first N candidates when over the cap.
// traceability: untraced - R935-MCUR3-02 atomic cap refusal (#673), no manifest row.
#[test]
fn select_all_occurrences_over_cap_refuses_without_partial_set() {
    let (mut app, _dir) = occurrence_app(&"a ".repeat(300), 0, 1);
    let before = app.cursor_set_snapshot();
    select_all_occurrences(&mut app);
    assert_eq!(app.cursor_set_snapshot(), before);
    assert!(app.secondary_cursors().is_empty());
    assert_eq!(
        app.notification.as_deref(),
        Some("Select all would exceed 256 cursors: nothing selected")
    );
    // 257 occurrences: one over by exactly one.
    let (mut app, _dir) = occurrence_app(&"a ".repeat(257), 0, 1);
    select_all_occurrences(&mut app);
    assert!(app.secondary_cursors().is_empty());
}

// mutant: M935-3-off-by-one refuses or overruns at exactly 256 total cursors.
// traceability: untraced - R935-MCUR3-02 cap boundary (#673), no manifest row.
#[test]
fn select_all_occurrences_exactly_at_cap_succeeds() {
    let (mut app, _dir) = occurrence_app(&"a ".repeat(256), 0, 1);
    select_all_occurrences(&mut app);
    assert_eq!(app.secondary_cursors().len(), 255);
    let before = app.cursor_set_snapshot();
    select_next_occurrence(&mut app);
    assert_eq!(app.cursor_set_snapshot(), before);
    assert_eq!(
        app.notification.as_deref(),
        Some("Occurrence selection cursor limit reached")
    );
}

// mutant: M935-3-budget-per-match resets the work budget for every match instead of sharing it.
// traceability: untraced - R935-MCUR3-03 shared work budget (#673), no manifest row.
#[test]
fn select_all_occurrences_work_budget_exhaustion_refuses_atomically() {
    let text = "a ".repeat(40);
    let mut needed = None;
    for budget in 1..2000 {
        let (mut app, _dir) = occurrence_app(&text, 0, 1);
        let before = app.cursor_set_snapshot();
        match app.select_all_occurrences_with_budget(budget) {
            Ok(()) => {
                needed = Some(budget);
                assert_eq!(app.secondary_cursors().len(), 39);
                break;
            }
            Err(reason) => {
                assert_eq!(reason, "Occurrence search work budget depleted");
                assert_eq!(app.cursor_set_snapshot(), before);
                assert!(app.secondary_cursors().is_empty());
            }
        }
    }
    let needed = needed.expect("budget below 2000 must suffice");
    // Boundary table (2 per byte) plus the scan comparisons (2 per byte) are all charged to ONE budget.
    assert!(
        needed > 4 * text.len(),
        "budget must cover the entire shared scan: {needed}"
    );
}

// mutant: M935-3-continuation-alive leaves the occurrence continuation active after success.
// traceability: untraced - R935-MCUR3-05 continuation retirement (#673), no manifest row.
#[test]
fn select_all_occurrences_retires_continuation_and_select_next_adds_no_duplicate() {
    let (mut app, _dir) = occurrence_app("a a a a a", 0, 1);
    select_next_occurrence(&mut app);
    select_next_occurrence(&mut app);
    assert_eq!(app.secondary_cursors().len(), 2);
    assert!(app.has_occurrence_continuation());
    select_all_occurrences(&mut app);
    assert!(!app.has_occurrence_continuation());
    assert_eq!(app.secondary_cursors().len(), 4);
    let mut unique = secondary_texts(&app);
    unique.dedup();
    assert_eq!(unique.len(), 4);
    let before = app.cursor_set_snapshot();
    select_next_occurrence(&mut app);
    assert_eq!(app.cursor_set_snapshot(), before);
    assert_eq!(app.notification.as_deref(), Some("No more occurrences"));
}

// mutant: M935-3-bypass-context admits select-all in a rendered, table or modal context.
// traceability: untraced - R935-MCUR3-06 context refusal (#673), no manifest row.
#[test]
fn select_all_occurrences_refuses_in_rendered_table_and_modal_contexts() {
    let (mut app, _dir) = occurrence_app("a a a", 0, 1);
    let before = app.cursor_set_snapshot();
    app.raw_view = false;
    select_all_occurrences(&mut app);
    assert_eq!(app.cursor_set_snapshot(), before);
    app.raw_view = true;
    app.modal_editing.mode = super::modal_editing::Mode::Normal;
    select_all_occurrences(&mut app);
    assert_eq!(app.cursor_set_snapshot(), before);
    app.modal_editing.mode = super::modal_editing::Mode::Disabled;
    app.raw_view = true;
    app.command_palette.close();
    assert_eq!(
        app.select_all_occurrences_with_budget(OCCURRENCE_WORK_LIMIT_FOR_TESTS)
            .map(|()| app.secondary_cursors().len()),
        Ok(2)
    );

    let (mut table, _dir) = occurrence_app("| a | a |\n| - | - |\n| a | a |\n", 2, 3);
    let before = table.cursor_set_snapshot();
    select_all_occurrences(&mut table);
    assert_eq!(table.cursor_set_snapshot(), before);
    table.command_palette.close();
    assert_eq!(
        table.select_all_occurrences_with_budget(OCCURRENCE_WORK_LIMIT_FOR_TESTS),
        Err("Occurrence selection is unavailable in tables")
    );
    assert_eq!(table.cursor_set_snapshot(), before);
    table.open_command_palette();
    table
        .command_palette
        .set_query("Edit: Select All Occurrences");
    table.raw_view = false; // context changes after catalogue construction
    table.handle_key("enter");
    assert_eq!(table.cursor_set_snapshot(), before);
}

const OCCURRENCE_WORK_LIMIT_FOR_TESTS: usize = super::multi_cursor::OCCURRENCE_WORK_LIMIT;

// mutant: M935-3-mutate-state bumps the revision, history or clipboard on select-all.
// traceability: untraced - R935-MCUR3-05 no document/history/clipboard change (#673), no manifest row.
#[test]
fn select_all_occurrences_never_changes_bytes_revision_history_or_clipboard() {
    let (mut app, _dir) = occurrence_app("a a a", 0, 1);
    app.handle_key("end");
    app.handle_key("X");
    app.handle_key("ctrl+z");
    app.handle_key("ctrl+y");
    app.clipboard.set_internal_buffer("clip");
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(0);
    app.cursor_col = 1;
    let state = |app: &EditorApp| {
        (
            doc_text(app),
            revision(app),
            app.editor_state.document.saved_revision().get(),
            app.editor_state.document.history().applied().len(),
            app.editor_state.document.history().redoable().len(),
            app.clipboard.internal_buffer().map(str::to_owned),
        )
    };
    let before = state(&app);
    select_all_occurrences(&mut app); // success
    assert_eq!(state(&app), before);
    assert!(!app.secondary_cursors().is_empty());
    select_all_occurrences(&mut app); // nothing else
    assert_eq!(state(&app), before);
    app.raw_view = false;
    select_all_occurrences(&mut app); // refused
    assert_eq!(state(&app), before);
}

// mutant: M935-3-per-cursor-edit applies the later edit as separate transactions.
// traceability: untraced - R935-MCUR3-07 one transaction and one undo (#673), no manifest row.
#[test]
fn select_all_occurrences_typing_is_one_transaction_and_one_undo() {
    let (mut app, _dir) = occurrence_app("cat cat cat cat", 0, 3);
    select_all_occurrences(&mut app);
    let selected = app.cursor_set_snapshot();
    app.handle_key("X");
    assert_eq!(doc_text(&app), "X X X X");
    assert_eq!(revision(&app), 1);
    assert_eq!(app.editor_state.document.history().applied().len(), 1);
    app.handle_key("ctrl+z");
    assert_eq!(doc_text(&app), "cat cat cat cat");
    assert!(app.editor_state.document.history().applied().is_empty());
    assert_eq!(app.cursor_set_snapshot(), selected);
    app.handle_key("ctrl+y");
    assert_eq!(doc_text(&app), "X X X X");
}

// mutant: M935-3-no-catalog-row omits the row or enables it outside ordinary raw source.
// traceability: untraced - R935-MCUR3-06 palette admission state (#673), no manifest row.
#[test]
fn palette_catalog_lists_select_all_with_real_admission_state() {
    let (mut app, _dir) = occurrence_app("a a", 0, 1);
    app.open_command_palette();
    app.command_palette.set_query("Select All Occurrences");
    let rows = app.command_palette.filtered_commands();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "edit.select_all_occurrences");
    assert_eq!(rows[0].title, "Edit: Select All Occurrences");
    assert!(rows[0].is_enabled);
    assert_eq!(rows[0].keybinding, None);
    app.command_palette.close();
    app.raw_view = false;
    app.open_command_palette();
    app.command_palette.set_query("Select All Occurrences");
    let rows = app.command_palette.filtered_commands();
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].is_enabled);
}

fn select_previous_occurrence(app: &mut EditorApp) {
    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Select Previous Occurrence");
    app.handle_key("enter");
}

// mutant: M660-search-forward scans forward from the primary selection instead of backward.
// mutant: M660-skip-wrap omits the wrap window from the end of the document back toward the primary origin.
// traceability: untraced - PV-SELPREV-01/02 post-v1 select previous occurrence backward walk and wrap (#660), no manifest row (EX-660).
#[test]
fn pv_selprev_01_02_previous_walks_backward_then_wraps_without_mutating_document() {
    let source = "foo a foo b foo c foo";
    let (mut app, _dir) = occurrence_app(source, 18, 21);
    app.clipboard.set_internal_buffer("clip");
    let state = |app: &EditorApp| {
        (
            doc_text(app),
            revision(app),
            app.editor_state.document.saved_revision().get(),
            app.editor_state.document.history().applied().len(),
            app.editor_state.document.history().redoable().len(),
            app.clipboard.internal_buffer().map(str::to_owned),
            app.cursor_row,
            app.cursor_col,
            app.selection_anchor_row,
            app.selection_anchor_col,
        )
    };
    let before = state(&app);

    select_previous_occurrence(&mut app);
    assert_eq!(secondary_texts(&app), vec![(0, 12, 0, 15)]);
    assert_eq!(state(&app), before);

    select_previous_occurrence(&mut app);
    assert_eq!(secondary_texts(&app), vec![(0, 6, 0, 9), (0, 12, 0, 15)]);
    assert_eq!(state(&app), before);

    select_previous_occurrence(&mut app);
    assert_eq!(
        secondary_texts(&app),
        vec![(0, 0, 0, 3), (0, 6, 0, 9), (0, 12, 0, 15)]
    );
    assert_eq!(state(&app), before);
    let all_three = app.cursor_set_snapshot();

    // Fourth invocation wraps from the end of the document and finds no other occurrence.
    select_previous_occurrence(&mut app);
    assert_eq!(app.cursor_set_snapshot(), all_three);
    assert_eq!(app.notification.as_deref(), Some("No more occurrences"));
    assert_eq!(state(&app), before);

    // Editing replaces all four selections in one transaction and one undo restores them.
    app.handle_key("Z");
    assert_eq!(doc_text(&app), "Z a Z b Z c Z");
    assert_eq!(revision(&app), 1);
    assert_eq!(app.editor_state.document.history().applied().len(), 1);
    app.handle_key("ctrl+z");
    assert_eq!(doc_text(&app), source);
    assert_eq!(app.cursor_set_snapshot(), all_three);

    // Starting at the second "foo" (6..9) walks backward to 0..3, then wraps from the end
    // back toward origin (6) through 18..21 and 12..15 without revisiting primary or added ranges.
    let (mut mid, _dir2) = occurrence_app(source, 6, 9);
    select_previous_occurrence(&mut mid);
    assert_eq!(secondary_texts(&mid), vec![(0, 0, 0, 3)]);
    select_previous_occurrence(&mut mid);
    assert_eq!(secondary_texts(&mid), vec![(0, 0, 0, 3), (0, 18, 0, 21)]);
    select_previous_occurrence(&mut mid);
    assert_eq!(
        secondary_texts(&mid),
        vec![(0, 0, 0, 3), (0, 12, 0, 15), (0, 18, 0, 21)]
    );
    let mid_all = mid.cursor_set_snapshot();
    select_previous_occurrence(&mut mid);
    assert_eq!(mid.cursor_set_snapshot(), mid_all);
    assert_eq!(mid.notification.as_deref(), Some("No more occurrences"));
}

// mutant: M660-rescan-when-exhausted fails to retain the exhausted continuation and rescans the document.
// traceability: untraced - PV-SELPREV-03 post-v1 select previous occurrence stable exhaustion without rescanning (#660), no manifest row (EX-660).
#[test]
fn pv_selprev_03_exhaustion_is_stable_and_does_not_rescan() {
    let source = format!("{}{}a", " ".repeat(380), "a ".repeat(32_260));
    let primary_start = 380 + 32_260 * 2;
    let (mut app, _dir) = occurrence_app(&source, primary_start, primary_start + 1);
    // Cover every earlier "a" with one existing secondary selection so no eligible occurrence remains.
    assert!(app.add_secondary_selection(0, 380, 0, primary_start));
    let before = app.cursor_set_snapshot();

    // First exhausted invocation scans unwrapped + wrapped windows and records exhausted = true.
    select_previous_occurrence(&mut app);
    assert_eq!(app.cursor_set_snapshot(), before);
    assert_eq!(app.notification.as_deref(), Some("No more occurrences"));
    assert!(app.has_occurrence_continuation());

    // Place 251 point cursors on the leading spaces (without bumping generation) so that any
    // rescan of 0..primary_start would spend 32_260 * 253 > OCCURRENCE_WORK_LIMIT and fail with
    // "Occurrence search work budget depleted" instead of returning the retained exhaustion text.
    let mut with_points: Vec<SecondaryCursor> =
        (0..251).map(|col| SecondaryCursor::point(0, col)).collect();
    with_points.push(SecondaryCursor::with_selection(0, primary_start, 0, 380));
    app.multi_cursor.secondary = with_points;
    let exhausted_snapshot = app.cursor_set_snapshot();
    app.notification = None;

    select_previous_occurrence(&mut app);
    assert_eq!(app.cursor_set_snapshot(), exhausted_snapshot);
    assert_eq!(app.notification.as_deref(), Some("No more occurrences"));
    assert!(app.has_occurrence_continuation());
}

// mutant: M660-allow-overlap accepts a candidate occurrence overlapping the primary or an existing secondary cursor.
// mutant: M660-ignore-grapheme-boundary accepts a byte match that splits a combining mark or ZWJ grapheme cluster.
// traceability: untraced - PV-SELPREV-01 post-v1 select previous occurrence overlap and grapheme boundaries (#660), no manifest row (EX-660).
#[test]
fn pv_selprev_01_overlap_grapheme_combining_zwj_and_crlf_boundaries() {
    // "aaaa" with the last "aa" (2..4) selected skips overlapping 1..3 and selects 0..2.
    let (mut overlap, _dir1) = occurrence_app("aaaa", 2, 4);
    select_previous_occurrence(&mut overlap);
    assert_eq!(secondary_texts(&overlap), vec![(0, 0, 0, 2)]);
    let after_first = overlap.cursor_set_snapshot();
    select_previous_occurrence(&mut overlap);
    assert_eq!(overlap.cursor_set_snapshot(), after_first);
    assert_eq!(overlap.notification.as_deref(), Some("No more occurrences"));

    // Existing secondary cursor at 2..4 in "aaaaaa" with primary 4..6 is treated as occupied.
    let (mut occupied, _dir2) = occurrence_app("aaaaaa", 4, 6);
    assert!(occupied.add_secondary_selection(0, 2, 0, 4));
    select_previous_occurrence(&mut occupied);
    assert_eq!(secondary_texts(&occupied), vec![(0, 0, 0, 2), (0, 2, 0, 4)]);

    // Combining mark: "e" + U+0301 at 2..5 is not matched when searching backward for "e".
    let (mut combining, _dir3) = occurrence_app("e e\u{301} e", 6, 7);
    select_previous_occurrence(&mut combining);
    assert_eq!(secondary_texts(&combining), vec![(0, 0, 0, 1)]);
    let combining_done = combining.cursor_set_snapshot();
    select_previous_occurrence(&mut combining);
    assert_eq!(combining.cursor_set_snapshot(), combining_done);
    assert_eq!(
        combining.notification.as_deref(),
        Some("No more occurrences")
    );

    // Literal byte match without Unicode normalization equivalence ("é" vs "e\u{301}").
    let (mut norm, _dir4) = occurrence_app("é e\u{301} é", 7, 9);
    select_previous_occurrence(&mut norm);
    assert_eq!(secondary_texts(&norm), vec![(0, 0, 0, 2)]);

    // ZWJ cluster whole-grapheme match and split-cluster refusal.
    let emoji = "👩‍💻";
    let zwj_text = format!("{emoji} {emoji}");
    let second_start = emoji.len() + 1;
    let (mut zwj, _dir5) = occurrence_app(&zwj_text, second_start, second_start + emoji.len());
    select_previous_occurrence(&mut zwj);
    assert_eq!(secondary_texts(&zwj), vec![(0, 0, 0, emoji.len())]);

    let (mut split, _dir6) = occurrence_app(&zwj_text, second_start, second_start + 4);
    let split_before = split.cursor_set_snapshot();
    select_previous_occurrence(&mut split);
    assert_eq!(split.cursor_set_snapshot(), split_before);
    assert_eq!(
        split.notification.as_deref(),
        Some("Occurrence selection must contain whole graphemes")
    );

    // CRLF across lines and refusal when selection crosses a line break.
    let (mut crlf, _dir7) = create_test_app("x\r\nx");
    crlf.raw_view = true;
    crlf.selection_anchor_row = Some(1);
    crlf.selection_anchor_col = Some(0);
    crlf.cursor_row = 1;
    crlf.cursor_col = 1;
    select_previous_occurrence(&mut crlf);
    assert_eq!(secondary_texts(&crlf), vec![(0, 0, 0, 1)]);
    crlf.clear_secondary_cursors();
    crlf.selection_anchor_row = Some(0);
    crlf.selection_anchor_col = Some(0);
    crlf.cursor_row = 1;
    crlf.cursor_col = 1;
    let crlf_before = crlf.cursor_set_snapshot();
    select_previous_occurrence(&mut crlf);
    assert_eq!(crlf.cursor_set_snapshot(), crlf_before);
}

// mutant: M660-collect-all-matches scans all occurrences instead of retaining one candidate within the active window.
// mutant: M660-drop-table-or-raw-guard admits select-previous in a table, rendered view, or modal context.
// traceability: untraced - PV-SELPREV-04 post-v1 select previous occurrence shared work budget, source, literal, cursor cap and context refusals (#660), no manifest row (EX-660).
#[test]
fn pv_selprev_04_budget_source_literal_and_cursor_cap_limits_are_atomic() {
    // Shared work budget boundary (OCCURRENCE_WORK_LIMIT = 8,388,608):
    // With pairs = 32,260 ("a " repeated) and 251 point secondary cursors after primary:
    // pad = 377 spends exactly 260 * 32_260 + 2 * 377 + 254 = 8,388,608 work units and succeeds;
    // pad = 378 spends 8,388,610 work units (budget 2 units below cost) and refuses atomically.
    for pad in [377usize, 378] {
        let pairs = 32_260;
        let primary_col = pairs * 2;
        let source = format!("{}a{}", "a ".repeat(pairs), " ".repeat(pad));
        let (mut app, _dir) = occurrence_app(&source, primary_col, primary_col + 1);
        for k in 0..251 {
            assert!(app.add_secondary_cursor_at(0, primary_col + 1 + k));
        }
        let before = app.cursor_set_snapshot();
        select_previous_occurrence(&mut app);
        if pad == 377 {
            assert_eq!(app.secondary_cursors().len(), 252);
            assert_eq!(
                app.secondary_cursors()[0],
                SecondaryCursor::with_selection(0, primary_col - 1, 0, primary_col - 2)
            );
        } else {
            assert_eq!(
                app.notification.as_deref(),
                Some("Occurrence search work budget depleted")
            );
            assert_eq!(app.cursor_set_snapshot(), before);
        }
    }

    // Bounded window scan vs collect-all-matches: when the second "a" (2..3) is selected in the
    // pad = 378 document, scanning only 0..2 succeeds well within OCCURRENCE_WORK_LIMIT, whereas
    // scanning the full document to collect all matches depletes the work budget.
    {
        let pairs = 32_260;
        let tail_start = pairs * 2 + 1;
        let source = format!("{}a{}", "a ".repeat(pairs), " ".repeat(378));
        let (mut app, _dir) = occurrence_app(&source, 2, 3);
        for k in 0..251 {
            assert!(app.add_secondary_cursor_at(0, tail_start + k));
        }
        select_previous_occurrence(&mut app);
        assert_eq!(app.secondary_cursors().len(), 252);
        assert_eq!(
            app.secondary_cursors()[0],
            SecondaryCursor::with_selection(0, 1, 0, 0)
        );
    }

    // Source byte limit N = 1,048,576 vs N + 1 = 1,048,577.
    for size in [1_048_576usize, 1_048_577] {
        let source = format!("a {}a", "x".repeat(size - 3));
        assert_eq!(source.len(), size);
        let (mut app, _dir) = occurrence_app(&source, size - 1, size);
        let before = app.cursor_set_snapshot();
        select_previous_occurrence(&mut app);
        if size == 1_048_576 {
            assert_eq!(secondary_texts(&app), vec![(0, 0, 0, 1)]);
        } else {
            assert_eq!(
                app.notification.as_deref(),
                Some("Occurrence source exceeds 1048576 bytes")
            );
            assert_eq!(app.cursor_set_snapshot(), before);
        }
    }

    // Literal byte limit N = 4096 vs N + 1 = 4097.
    for size in [4096usize, 4097] {
        let literal = "a".repeat(size);
        let source = format!("{literal} {literal}");
        let second_start = size + 1;
        let (mut app, _dir) = occurrence_app(&source, second_start, second_start + size);
        let before = app.cursor_set_snapshot();
        select_previous_occurrence(&mut app);
        if size == 4096 {
            assert_eq!(secondary_texts(&app), vec![(0, 0, 0, size)]);
        } else {
            assert_eq!(
                app.notification.as_deref(),
                Some("Select a nonempty single-line literal of at most 4096 bytes")
            );
            assert_eq!(app.cursor_set_snapshot(), before);
        }
    }

    // Total cursor cap: 256 (1 primary + 255 secondaries).
    let (mut cap_app, _dir) = occurrence_app(&"a ".repeat(256), 255 * 2, 255 * 2 + 1);
    for i in 0..254 {
        assert!(cap_app.add_secondary_selection(0, i * 2, 0, i * 2 + 1));
    }
    select_previous_occurrence(&mut cap_app);
    assert_eq!(cap_app.secondary_cursors().len(), 255);
    let at_cap = cap_app.cursor_set_snapshot();
    select_previous_occurrence(&mut cap_app);
    assert_eq!(cap_app.cursor_set_snapshot(), at_cap);
    assert_eq!(
        cap_app.notification.as_deref(),
        Some("Occurrence selection cursor limit reached")
    );

    // Context refusals: rendered view, modal editing, and markdown table.
    let (mut ctx_app, _dir) = occurrence_app("a a", 2, 3);
    let ctx_before = ctx_app.cursor_set_snapshot();
    ctx_app.raw_view = false;
    select_previous_occurrence(&mut ctx_app);
    assert_eq!(ctx_app.cursor_set_snapshot(), ctx_before);
    ctx_app.raw_view = true;
    ctx_app.modal_editing.mode = super::modal_editing::Mode::Normal;
    select_previous_occurrence(&mut ctx_app);
    assert_eq!(ctx_app.cursor_set_snapshot(), ctx_before);

    let (mut table, _dir) = occurrence_app("| a | a |\n| - | - |\n| a | a |\n", 6, 7);
    let table_before = table.cursor_set_snapshot();
    select_previous_occurrence(&mut table);
    assert_eq!(table.cursor_set_snapshot(), table_before);
}

// mutant: M660-retain-other-direction-frontier reuses Select Next frontier, wrap state or exhaustion when switching direction.
// traceability: untraced - PV-SELPREV-05 post-v1 select previous occurrence direction switch starts fresh continuation (#660), no manifest row (EX-660).
#[test]
fn pv_selprev_05_direction_switch_starts_fresh_and_ignores_other_direction_exhaustion() {
    // Select Next adds the occurrence after primary (18..21); Select Previous then starts fresh
    // from primary (12..15), treating 18..21 as occupied, and selects 6..9 then 0..3.
    let (mut app, _dir) = occurrence_app("foo a foo b foo c foo", 12, 15);
    select_next_occurrence(&mut app);
    assert_eq!(secondary_texts(&app), vec![(0, 18, 0, 21)]);

    select_previous_occurrence(&mut app);
    assert_eq!(secondary_texts(&app), vec![(0, 6, 0, 9), (0, 18, 0, 21)]);

    select_previous_occurrence(&mut app);
    assert_eq!(
        secondary_texts(&app),
        vec![(0, 0, 0, 3), (0, 6, 0, 9), (0, 18, 0, 21)]
    );

    // When Select Next wraps to 0..3 from primary 12..15 (setting Next wrapped = true, next = 3),
    // switching to Select Previous discards Next's wrapped frontier and finds 6..9 before primary.
    let (mut wrapped_next, _dir2) = occurrence_app("foo a foo b foo", 12, 15);
    select_next_occurrence(&mut wrapped_next);
    assert_eq!(secondary_texts(&wrapped_next), vec![(0, 0, 0, 3)]);
    select_previous_occurrence(&mut wrapped_next);
    assert_eq!(
        secondary_texts(&wrapped_next),
        vec![(0, 0, 0, 3), (0, 6, 0, 9)]
    );

    // Symmetrically, when Select Previous wraps to 12..15 from primary 0..3 (setting Previous
    // wrapped = true, next = 12), switching to Select Next starts fresh from primary 0..3 and finds 6..9.
    let (mut wrapped_prev, _dir3) = occurrence_app("foo a foo b foo", 0, 3);
    select_previous_occurrence(&mut wrapped_prev);
    assert_eq!(secondary_texts(&wrapped_prev), vec![(0, 12, 0, 15)]);
    select_next_occurrence(&mut wrapped_prev);
    assert_eq!(
        secondary_texts(&wrapped_prev),
        vec![(0, 6, 0, 9), (0, 12, 0, 15)]
    );

    // Even if an earlier forward continuation was marked exhausted, switching to Select Previous
    // is not suppressed by the forward exhaustion state.
    let (mut exh, _dir4) = occurrence_app("foo a foo", 6, 9);
    assert!(exh.add_secondary_selection(0, 0, 0, 3));
    select_next_occurrence(&mut exh);
    assert_eq!(exh.notification.as_deref(), Some("No more occurrences"));
    // Remove the occupied range without changing primary/revision/generation to isolate direction exhaustion.
    exh.multi_cursor.secondary.clear();
    select_previous_occurrence(&mut exh);
    assert_eq!(secondary_texts(&exh), vec![(0, 0, 0, 3)]);
}

// mutant: M660-skip-stale-retirement reuses a stale previous continuation after revision, primary, prompt or job-control changes.
// traceability: untraced - PV-SELPREV-06 post-v1 select previous occurrence continuation retirement (#660), no manifest row (EX-660).
#[test]
fn pv_selprev_06_staleness_retires_continuation_on_revision_primary_and_prompt_changes() {
    for prompt in ["ctrl+f", "ctrl+shift+s"] {
        let (mut app, _dir) = occurrence_app("a a a b b", 4, 5);
        select_previous_occurrence(&mut app);
        assert!(app.has_occurrence_continuation());
        app.handle_key(prompt);
        assert!(!app.has_occurrence_continuation());
        app.handle_key("esc");
    }

    // Primary selection change retires the old "a" continuation and begins a new "b" continuation.
    let (mut app, _dir) = occurrence_app("a a b b", 2, 3);
    select_previous_occurrence(&mut app);
    assert_eq!(secondary_texts(&app), vec![(0, 0, 0, 1)]);
    assert!(app.has_occurrence_continuation());
    app.selection_anchor_col = Some(6);
    app.cursor_col = 7;
    select_previous_occurrence(&mut app);
    assert_eq!(secondary_texts(&app), vec![(0, 0, 0, 1), (0, 4, 0, 5)]);

    // Document revision, target open_generation, leaving raw view, modal editing, and job control retire it.
    let (mut rev_app, _dir2) = occurrence_app("a a a", 4, 5);
    select_previous_occurrence(&mut rev_app);
    assert!(rev_app.has_occurrence_continuation());
    rev_app
        .editor_state
        .document_key
        .as_mut()
        .unwrap()
        .open_generation += 1;
    rev_app.retire_stale_occurrence();
    assert!(!rev_app.has_occurrence_continuation());

    select_previous_occurrence(&mut rev_app);
    assert!(rev_app.has_occurrence_continuation());
    rev_app.raw_view = false;
    rev_app.retire_stale_occurrence();
    assert!(!rev_app.has_occurrence_continuation());
    rev_app.raw_view = true;

    select_previous_occurrence(&mut rev_app);
    assert!(rev_app.has_occurrence_continuation());
    rev_app.prepare_occurrence_job_control();
    assert!(!rev_app.has_occurrence_continuation());

    select_previous_occurrence(&mut rev_app);
    assert!(rev_app.has_occurrence_continuation());
    rev_app.handle_key("X");
    assert!(!rev_app.has_occurrence_continuation());
}

// PV-MCMOVE-01, PV-MCMOVE-02, PV-MCMOVE-04: Scenario "horizontal moves apply to every cursor [PV-MCMOVE-01, 02]"
// Given three cursors on three lines of "abc", "de" and "fgh" at columns 1, 2 and 0 and no selection,
// when right, left, end and home are pressed in turn,
// then every cursor moves by one cluster, back, to line end and to column zero in each step
// and the document bytes, revision and history are unchanged.
// mutant: crates/editxr-app/src/editor/multi_cursor.rs::multi_cursor_move_horizontal (moving only the primary cursor and leaving secondary cursors unmoved fails pv_mcmove_01_02_scenario_1_horizontal_moves_apply_to_every_cursor).
// traceability: untraced - PV-MCMOVE-01/02/04 post-v1 multi-cursor horizontal motion slice (#660) has no authorized manifest row (EX-660).
#[test]
fn pv_mcmove_01_02_scenario_1_horizontal_moves_apply_to_every_cursor() {
    let (mut app, _dir) = app_at("abc\nde\nfgh\n");
    app.cursor_row = 0;
    app.cursor_col = 1;
    assert!(app.add_secondary_cursor_at(1, 2));
    assert!(app.add_secondary_cursor_at(2, 0));
    let bytes_before = app.document_bytes();
    let rev_before = revision(&app);
    let applied_before = app.editor_state.document.history().applied().len();
    let redoable_before = app.editor_state.document.history().redoable().len();
    let clean_before = app.editor_state.document.is_clean();
    let tab_before = app.tabs.active;
    let gen_before = app
        .editor_state
        .document_key
        .expect("document key")
        .open_generation;

    // 1. Right: primary (0, 1) -> (0, 2); secondary (1, 2) wraps past end of "de" to (2, 0);
    //    secondary (2, 0) -> (2, 1).
    app.handle_key("right");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    assert_eq!(
        app.secondary_cursors(),
        &[SecondaryCursor::point(2, 0), SecondaryCursor::point(2, 1)]
    );

    // 2. Left: primary (0, 2) -> (0, 1); secondary (2, 0) wraps back to (1, 2);
    //    secondary (2, 1) -> (2, 0).
    app.handle_key("left");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 1));
    assert_eq!(
        app.secondary_cursors(),
        &[SecondaryCursor::point(1, 2), SecondaryCursor::point(2, 0)]
    );

    // 3. End: every cursor moves to the end of its own line (3, 2, 3).
    app.handle_key("end");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 3));
    assert_eq!(
        app.secondary_cursors(),
        &[SecondaryCursor::point(1, 2), SecondaryCursor::point(2, 3)]
    );

    // 4. Home: every cursor moves to column zero of its own line (0, 0, 0).
    app.handle_key("home");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(
        app.secondary_cursors(),
        &[SecondaryCursor::point(1, 0), SecondaryCursor::point(2, 0)]
    );

    // PV-MCMOVE-04: document bytes, revision, undo/redo, dirty state, tab state and generation unchanged.
    assert_eq!(app.document_bytes(), bytes_before);
    assert_eq!(revision(&app), rev_before);
    assert_eq!(
        app.editor_state.document.history().applied().len(),
        applied_before
    );
    assert_eq!(
        app.editor_state.document.history().redoable().len(),
        redoable_before
    );
    assert_eq!(app.editor_state.document.is_clean(), clean_before);
    assert_eq!(app.tabs.active, tab_before);
    assert_eq!(
        app.editor_state.document_key.unwrap().open_generation,
        gen_before
    );

    // Subsequent typing lands at all three moved cursors in one transaction.
    app.handle_key("!");
    assert_eq!(doc_text(&app), "!abc\n!de\n!fgh\n");
    assert_eq!(revision(&app), rev_before + 1);
}

// PV-MCMOVE-05: Scenario "wrap at line edges and document edges [PV-MCMOVE-05]"
// Given cursors at the end of line one and at the start of line two,
// when right is pressed and then left is pressed,
// then each cursor wraps like the single caret and none moves before the first or after the last line.
// mutant: crates/editxr-app/src/editor/multi_cursor.rs::step_horizontal_cursor (wrapping left at row 0 col 0 or right at end of last row past document edges fails pv_mcmove_05_scenario_2_wrap_at_line_edges_and_document_edges_and_crlf).
// traceability: untraced - PV-MCMOVE-05 post-v1 multi-cursor line/document edge wrap slice (#660) has no authorized manifest row (EX-660).
#[test]
fn pv_mcmove_05_scenario_2_wrap_at_line_edges_and_document_edges_and_crlf() {
    // 1. Line-edge wrap and unwrap across lines.
    let (mut app, _dir) = app_at("ab\ncd\nef");
    app.cursor_row = 0;
    app.cursor_col = 2; // end of line 0
    assert!(app.add_secondary_cursor_at(1, 0)); // start of line 1
    assert!(app.add_secondary_cursor_at(1, 2)); // end of line 1

    app.handle_key("right");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 0));
    assert_eq!(
        app.secondary_cursors(),
        &[SecondaryCursor::point(1, 1), SecondaryCursor::point(2, 0)]
    );

    app.handle_key("left");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    assert_eq!(
        app.secondary_cursors(),
        &[SecondaryCursor::point(1, 0), SecondaryCursor::point(1, 2)]
    );

    // 2. Document-edge bounds: start of first line on Left, end of last line on Right.
    let (mut edge_app, _dir2) = app_at("ab\ncd");
    edge_app.cursor_row = 0;
    edge_app.cursor_col = 0;
    assert!(edge_app.add_secondary_cursor_at(1, 1));
    edge_app.handle_key("left");
    assert_eq!((edge_app.cursor_row, edge_app.cursor_col), (0, 0));
    assert_eq!(
        edge_app.secondary_cursors(),
        &[SecondaryCursor::point(1, 0)]
    );

    // Secondary cursor at (0, 0) while primary is at (0, 2) also stays at (0, 0) on Left.
    edge_app.clear_secondary_cursors();
    edge_app.cursor_row = 0;
    edge_app.cursor_col = 2;
    assert!(edge_app.add_secondary_cursor_at(0, 0));
    edge_app.handle_key("left");
    assert_eq!((edge_app.cursor_row, edge_app.cursor_col), (0, 1));
    assert_eq!(
        edge_app.secondary_cursors(),
        &[SecondaryCursor::point(0, 0)]
    );

    // Secondary cursor at end of last line (1, 2) stays at (1, 2) on Right.
    edge_app.clear_secondary_cursors();
    edge_app.cursor_row = 0;
    edge_app.cursor_col = 0;
    assert!(edge_app.add_secondary_cursor_at(1, 2));
    edge_app.handle_key("right");
    assert_eq!((edge_app.cursor_row, edge_app.cursor_col), (0, 1));
    assert_eq!(
        edge_app.secondary_cursors(),
        &[SecondaryCursor::point(1, 2)]
    );

    // 3. CRLF line endings: End stops before \r\n and Right wraps across \r\n to column 0 of next line.
    let (mut crlf_app, _dir3) = app_at("ab\r\ncd\r\nef");
    crlf_app.cursor_row = 0;
    crlf_app.cursor_col = 1;
    assert!(crlf_app.add_secondary_cursor_at(1, 1));
    crlf_app.handle_key("end");
    assert_eq!((crlf_app.cursor_row, crlf_app.cursor_col), (0, 2));
    assert_eq!(
        crlf_app.secondary_cursors(),
        &[SecondaryCursor::point(1, 2)]
    );
    crlf_app.handle_key("right");
    assert_eq!((crlf_app.cursor_row, crlf_app.cursor_col), (1, 0));
    assert_eq!(
        crlf_app.secondary_cursors(),
        &[SecondaryCursor::point(2, 0)]
    );
    crlf_app.handle_key("left");
    assert_eq!((crlf_app.cursor_row, crlf_app.cursor_col), (0, 2));
    assert_eq!(
        crlf_app.secondary_cursors(),
        &[SecondaryCursor::point(1, 2)]
    );
}

// PV-MCMOVE-03: Scenario "colliding cursors merge [PV-MCMOVE-03]"
// Given two cursors in "ab" and "ab" below it at the same column where one move lands them on one position,
// when the move lands two cursors on one position,
// then one cursor remains, the primary keeps its role, and with one cursor left has_secondary_cursors is false.
// mutant: crates/editxr-app/src/editor/multi_cursor.rs::multi_cursor_move_horizontal (skipping collision merge against primary or secondary cursors leaves duplicate cursors after move and fails pv_mcmove_03_scenario_3_colliding_cursors_merge_and_respect_256_cap).
// traceability: untraced - PV-MCMOVE-03 post-v1 multi-cursor collision merge and 256-cap slice (#660) has no authorized manifest row (EX-660).
#[test]
fn pv_mcmove_03_scenario_3_colliding_cursors_merge_and_respect_256_cap() {
    // 1. Secondary cursor collides with primary cursor on Left at document start -> merges into primary,
    //    has_secondary_cursors() becomes false, and single-cursor typing resumes.
    let (mut app, _dir) = app_at("ab\nab\n");
    app.cursor_row = 0;
    app.cursor_col = 0;
    assert!(app.add_secondary_cursor_at(0, 1));
    assert!(app.has_secondary_cursors());
    app.handle_key("left");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert!(!app.has_secondary_cursors());
    assert!(app.secondary_cursors().is_empty());
    app.handle_key("Z");
    assert_eq!(doc_text(&app), "Zab\nab\n");

    // 2. Cross-line wrap collision: line 0 is empty ("\nab\n"), primary at (0, 0) and secondary at (1, 0);
    //    pressing Left wraps secondary from (1, 0) to (0, 0), colliding with primary at (0, 0).
    let (mut wrap_col, _dir2) = app_at("\nab\n");
    wrap_col.cursor_row = 0;
    wrap_col.cursor_col = 0;
    assert!(wrap_col.add_secondary_cursor_at(1, 0));
    wrap_col.handle_key("left");
    assert_eq!((wrap_col.cursor_row, wrap_col.cursor_col), (0, 0));
    assert!(!wrap_col.has_secondary_cursors());

    // 3. Two secondary cursors on the same line collide with each other on End and Home while primary stays distinct.
    let (mut sec_col, _dir3) = app_at("ab\ncd\n");
    sec_col.cursor_row = 0;
    sec_col.cursor_col = 1;
    assert!(sec_col.add_secondary_cursor_at(1, 0));
    assert!(sec_col.add_secondary_cursor_at(1, 1));
    assert_eq!(sec_col.secondary_cursors().len(), 2);
    sec_col.handle_key("end");
    assert_eq!((sec_col.cursor_row, sec_col.cursor_col), (0, 2));
    assert_eq!(sec_col.secondary_cursors(), &[SecondaryCursor::point(1, 2)]);

    // 4. 256-cursor boundary (1 primary + 255 secondaries): all 256 move, stay sorted in ascending (row, col),
    //    and never exceed MAX_SECONDARY_CURSORS (255).
    let doc_256 = "ab\n".repeat(256);
    let (mut cap_app, _dir4) = app_at(&doc_256);
    for r in 1..256 {
        assert!(cap_app.add_secondary_cursor_at(r, 0));
    }
    assert_eq!(cap_app.secondary_cursors().len(), 255);
    // Even if an unnormalized 256th secondary entry is injected, moving normalizes and caps at 255.
    cap_app
        .multi_cursor
        .secondary
        .push(SecondaryCursor::point(255, 1));
    cap_app.handle_key("end");
    assert_eq!((cap_app.cursor_row, cap_app.cursor_col), (0, 2));
    assert_eq!(cap_app.secondary_cursors().len(), 255);
    for (idx, sec) in cap_app.secondary_cursors().iter().enumerate() {
        assert_eq!(*sec, SecondaryCursor::point(idx + 1, 2));
    }
    cap_app.handle_key("left");
    assert_eq!((cap_app.cursor_row, cap_app.cursor_col), (0, 1));
    for (idx, sec) in cap_app.secondary_cursors().iter().enumerate() {
        assert_eq!(*sec, SecondaryCursor::point(idx + 1, 1));
    }
    cap_app.handle_key("home");
    assert_eq!((cap_app.cursor_row, cap_app.cursor_col), (0, 0));
    for (idx, sec) in cap_app.secondary_cursors().iter().enumerate() {
        assert_eq!(*sec, SecondaryCursor::point(idx + 1, 0));
    }
}

// PV-MCMOVE-01, PV-MCMOVE-02: Scenario "selections and grapheme clusters [PV-MCMOVE-01]"
// Given a secondary cursor with a selection inside a line with "e" + U+0301 and a ZWJ sequence,
// when right is pressed,
// then its selection is cleared and it moves one whole cluster, never inside one.
// mutant: crates/editxr-app/src/editor/multi_cursor.rs::multi_cursor_move_horizontal (preserving selection_anchor_row/selection_anchor_col on secondary cursors instead of clearing selections fails pv_mcmove_01_scenario_4_selections_cleared_and_grapheme_clusters_respected).
// traceability: untraced - PV-MCMOVE-01/02 post-v1 multi-cursor cluster boundary and selection clear slice (#660) has no authorized manifest row (EX-660).
#[test]
fn pv_mcmove_01_scenario_4_selections_cleared_and_grapheme_clusters_respected() {
    // "e\u{0301}" = 3 bytes (0..3), "👩‍💻" = 11 bytes (3..14), "z" = 1 byte (14..15).
    let line = "e\u{0301}👩‍💻z";
    assert_eq!(line.len(), 15);
    let (mut app, _dir) = app_at(&format!("{line}\n{line}\n"));

    // Primary has selection 3..0 (caret at 0, anchor at 3) on row 0.
    app.cursor_row = 0;
    app.cursor_col = 0;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(3);

    // Secondary 0 on row 1 has selection 3..0 (caret at 0, anchor at 3, before combining cluster).
    // Secondary 1 on row 1 has selection 14..3 (caret at 3, anchor at 14, before ZWJ cluster).
    assert!(app.add_secondary_selection(1, 3, 1, 0));
    assert!(app.add_secondary_selection(1, 14, 1, 3));

    // Press Right: primary and secondary 0 jump over "e\u{0301}" (0 -> 3),
    // secondary 1 jumps over "👩‍💻" (3 -> 14), and all selections are cleared.
    app.handle_key("right");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 3));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (None, None)
    );
    assert_eq!(
        app.secondary_cursors(),
        &[SecondaryCursor::point(1, 3), SecondaryCursor::point(1, 14),]
    );

    // Press Right again: (0, 3) -> (0, 14) over ZWJ, (1, 3) -> (1, 14), (1, 14) -> (1, 15).
    app.handle_key("right");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 14));
    assert_eq!(
        app.secondary_cursors(),
        &[SecondaryCursor::point(1, 14), SecondaryCursor::point(1, 15),]
    );

    // Press Left: steps back by whole clusters (14 -> 3, 15 -> 14), never landing inside ZWJ or combining mark.
    app.handle_key("left");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 3));
    assert_eq!(
        app.secondary_cursors(),
        &[SecondaryCursor::point(1, 3), SecondaryCursor::point(1, 14),]
    );

    // Even when a secondary cursor with a selection is at (1, 0) and Home is pressed (no position change),
    // its selection anchor is still cleared to None.
    app.clear_secondary_cursors();
    app.cursor_row = 0;
    app.cursor_col = 0;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(3);
    assert!(app.add_secondary_selection(1, 3, 1, 0));
    app.handle_key("home");
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (None, None)
    );
    assert_eq!(app.secondary_cursors(), &[SecondaryCursor::point(1, 0)]);
}

// PV-MCMOVE-04, PV-MCMOVE-06: Scenario "nothing else changes [PV-MCMOVE-04, 06]"
// Given no secondary cursors, or the command palette open,
// when left is pressed,
// then the single caret moves as before, or the palette receives the key, and no secondary cursor exists to move.
// mutant: crates/editxr-app/src/editor/multi_cursor.rs::multi_cursor_horizontal_motion_active (moving cursors while command_palette or a modal owner owns input fails pv_mcmove_04_06_scenario_5_single_cursor_modal_owner_and_occurrence_retirement).
// traceability: untraced - PV-MCMOVE-04/06 post-v1 multi-cursor modal owner, single-cursor and occurrence retirement slice (#660) has no authorized manifest row (EX-660).
#[test]
fn pv_mcmove_04_06_scenario_5_single_cursor_modal_owner_and_occurrence_retirement() {
    // 1. Active occurrence continuation is retired by horizontal move even when primary cursor is already at (0, 0),
    //    and the secondary selection is cleared and moved to (0, 0) -> merging into primary.
    let (mut occ_app, _dir) = occurrence_app("aa aa aa", 2, 0);
    select_next_occurrence(&mut occ_app);
    assert!(occ_app.has_occurrence_continuation());
    assert_eq!(
        occ_app.secondary_cursors(),
        &[SecondaryCursor::with_selection(0, 5, 0, 3)]
    );
    occ_app.handle_key("right");
    assert!(!occ_app.has_occurrence_continuation());
    assert_eq!((occ_app.cursor_row, occ_app.cursor_col), (0, 1));
    assert_eq!(occ_app.secondary_cursors(), &[SecondaryCursor::point(0, 6)]);

    // 2. With the command palette open (modal owner), Left/Right/Home/End do not move primary or secondary cursors.
    occ_app.open_command_palette();
    assert!(occ_app.command_palette.is_open());
    let before_palette = occ_app.cursor_set_snapshot();
    for key in ["left", "right", "home", "end"] {
        occ_app.handle_key(key);
        assert_eq!(occ_app.cursor_set_snapshot(), before_palette);
    }
    occ_app.handle_key("esc");
    assert!(!occ_app.command_palette.is_open());
    // Esc closed the palette without clearing the editor's secondary cursors.
    assert_eq!(occ_app.cursor_set_snapshot(), before_palette);

    // 2.5. Out-of-scope Shift+right extends primary selection without moving secondary cursors.
    occ_app.handle_key("shift+right");
    assert_eq!((occ_app.cursor_row, occ_app.cursor_col), (0, 2));
    assert_eq!(
        (occ_app.selection_anchor_row, occ_app.selection_anchor_col),
        (Some(0), Some(1))
    );
    assert_eq!(occ_app.secondary_cursors(), &[SecondaryCursor::point(0, 6)]);

    // 3. With no secondary cursors, Left/Right/Home/End move the single caret as before and create no secondary cursors.
    occ_app.clear_secondary_cursors();
    assert!(!occ_app.has_secondary_cursors());
    occ_app.handle_key("end");
    assert_eq!((occ_app.cursor_row, occ_app.cursor_col), (0, 8));
    assert!(!occ_app.has_secondary_cursors());
    occ_app.handle_key("left");
    assert_eq!((occ_app.cursor_row, occ_app.cursor_col), (0, 7));
    occ_app.handle_key("home");
    assert_eq!((occ_app.cursor_row, occ_app.cursor_col), (0, 0));
    occ_app.handle_key("right");
    assert_eq!((occ_app.cursor_row, occ_app.cursor_col), (0, 1));
    assert!(!occ_app.has_secondary_cursors());
}
