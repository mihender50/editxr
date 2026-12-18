//! EDIT-GRAPHEME1-R1..R6 (#1315): Backspace and Delete in the document buffer remove one whole grapheme
//! cluster, the same unit the Left and Right arrows cross, for one caret and for several.

use super::tests::create_test_app;
use super::EditorApp;
use crate::testutil::ScratchDir;

const FAMILY: &str = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
const FLAG_DE: &str = "\u{1F1E9}\u{1F1EA}";
const FLAG_FR: &str = "\u{1F1EB}\u{1F1F7}";
const E_ACUTE_COMBINING: &str = "e\u{301}";

fn app_with(text: &str) -> (EditorApp, ScratchDir) {
    let (mut app, dir) = create_test_app(text);
    let _ = app.render_frame(80, 24);
    (app, dir)
}

fn doc_text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).expect("UTF-8 fixture document")
}

fn revision(app: &EditorApp) -> u64 {
    app.editor_state.document.revision().get()
}

fn caret_at(app: &mut EditorApp, row: usize, col: usize) {
    app.cursor_row = row;
    app.cursor_col = col;
}

// R1: Backspace after a family emoji removes the whole cluster in one transaction; Undo restores it in one step.
// mutant: crates/editxr-app/src/editor.rs::delete_backward steps one `char` (prev_char_boundary) instead of one cluster.
// traceability: untraced - EDIT-GRAPHEME1-R1 (#1315) post-v1 editing unit; no manifest row changed.
#[test]
fn backspace_after_a_family_emoji_removes_the_whole_cluster_and_undo_restores_it() {
    let text = format!("a{FAMILY}\n");
    let (mut app, _dir) = app_with(&text);
    caret_at(&mut app, 0, 1 + FAMILY.len());
    let rev = revision(&app);
    app.handle_key("backspace");
    assert_eq!(doc_text(&app), "a\n");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 1));
    assert_eq!(revision(&app), rev + 1, "one transaction");
    app.handle_key("ctrl+z");
    assert_eq!(doc_text(&app), text, "one Undo restores the whole emoji");
}

// R1: a flag (two regional indicators) and a base letter with a combining accent each go in one Backspace.
// mutant: crates/editxr-app/src/editor.rs::delete_backward steps one `char` (prev_char_boundary) instead of one cluster.
// traceability: untraced - EDIT-GRAPHEME1-R1 (#1315) post-v1 editing unit; no manifest row changed.
#[test]
fn backspace_after_a_flag_or_a_combining_accent_removes_the_whole_cluster() {
    for (cluster, what) in [(FLAG_DE, "flag"), (E_ACUTE_COMBINING, "combining accent")] {
        let text = format!("x{cluster}\n");
        let (mut app, _dir) = app_with(&text);
        caret_at(&mut app, 0, 1 + cluster.len());
        app.handle_key("backspace");
        assert_eq!(doc_text(&app), "x\n", "{what}");
        assert_eq!(app.cursor_col, 1, "{what}");
    }
}

// R2: Delete before a cluster removes the whole cluster and leaves the caret where it was.
// mutant: crates/editxr-app/src/editor/text_input.rs::delete_forward steps one `char` (next_char_boundary) instead of one cluster.
// traceability: untraced - EDIT-GRAPHEME1-R2 (#1315) post-v1 editing unit; no manifest row changed.
#[test]
fn delete_before_a_cluster_removes_the_whole_cluster_and_keeps_the_caret() {
    for (cluster, what) in [
        (FAMILY, "family emoji"),
        (FLAG_FR, "flag"),
        (E_ACUTE_COMBINING, "combining accent"),
    ] {
        let text = format!("{cluster}z\n");
        let (mut app, _dir) = app_with(&text);
        caret_at(&mut app, 0, 0);
        let rev = revision(&app);
        app.handle_key("delete");
        assert_eq!(doc_text(&app), "z\n", "{what}");
        assert_eq!((app.cursor_row, app.cursor_col), (0, 0), "{what}");
        assert_eq!(revision(&app), rev + 1, "{what}: one transaction");
        app.handle_key("ctrl+z");
        assert_eq!(doc_text(&app), text, "{what}: one Undo restores it");
    }
}

// R3: with two cursors, Backspace removes the whole flag at each cursor in one transaction.
// mutant: crates/editxr-app/src/editor/multi_cursor.rs::backward_delete_range_for steps one `char` (prev_char_boundary).
// traceability: untraced - EDIT-GRAPHEME1-R3 (#1315) post-v1 multi-cursor editing unit; no manifest row changed.
#[test]
fn multi_cursor_backspace_removes_a_whole_flag_at_each_cursor_in_one_transaction() {
    let (mut app, _dir) = app_with(&format!("a{FLAG_DE}\nb{FLAG_FR}\n"));
    caret_at(&mut app, 0, 1 + FLAG_DE.len());
    assert!(app.add_secondary_cursor_at(1, 1 + FLAG_FR.len()));
    let rev = revision(&app);
    app.handle_key("backspace");
    assert_eq!(doc_text(&app), "a\nb\n");
    assert_eq!(revision(&app), rev + 1, "one transaction for both cursors");
}

// R3: with two cursors, Delete removes the whole cluster after each cursor in one transaction.
// mutant: crates/editxr-app/src/editor/multi_cursor.rs::forward_delete_range_for steps one `char` (next_char_boundary).
// traceability: untraced - EDIT-GRAPHEME1-R3 (#1315) post-v1 multi-cursor editing unit; no manifest row changed.
#[test]
fn multi_cursor_delete_removes_a_whole_cluster_after_each_cursor_in_one_transaction() {
    let (mut app, _dir) = app_with(&format!("{FAMILY}a\n{E_ACUTE_COMBINING}b\n"));
    caret_at(&mut app, 0, 0);
    assert!(app.add_secondary_cursor_at(1, 0));
    let rev = revision(&app);
    app.handle_key("delete");
    assert_eq!(doc_text(&app), "a\nb\n");
    assert_eq!(revision(&app), rev + 1, "one transaction for both cursors");
}

// R4: single-scalar characters remove exactly the bytes they removed before: ASCII and a one-scalar e-acute.
// mutant: crates/editxr-app/src/editor.rs::delete_backward removes two scalars at a time.
// traceability: untraced - EDIT-GRAPHEME1-R4 (#1315) unchanged single-scalar behaviour pin; no manifest row changed.
#[test]
fn single_scalar_characters_remove_exactly_one_character_each_way() {
    let (mut app, _dir) = app_with("ab\u{e9}cd\n");
    caret_at(&mut app, 0, "ab\u{e9}".len());
    app.handle_key("backspace");
    assert_eq!(doc_text(&app), "abcd\n");
    assert_eq!(app.cursor_col, 2);
    let (mut app, _dir) = app_with("ab\u{e9}cd\n");
    caret_at(&mut app, 0, 2);
    app.handle_key("delete");
    assert_eq!(doc_text(&app), "abcd\n");
    assert_eq!(app.cursor_col, 2);
}

// R5: line joins and a non-empty selection behave as before.
// mutant: crates/editxr-app/src/editor.rs::delete_backward skips the column-0 join or the selection path.
// traceability: untraced - EDIT-GRAPHEME1-R5 (#1315) unchanged join and selection behaviour pin; no manifest row changed.
#[test]
fn line_joins_and_selections_behave_as_before() {
    let (mut app, _dir) = app_with(&format!("one\n{FAMILY}two\n"));
    caret_at(&mut app, 1, 0);
    app.handle_key("backspace");
    assert_eq!(
        doc_text(&app),
        format!("one{FAMILY}two\n"),
        "Backspace at column 0 joins"
    );
    assert_eq!(app.cursor_row, 0, "the caret moves up with the join");

    let (mut app, _dir) = app_with(&format!("one{FAMILY}\ntwo\n"));
    caret_at(&mut app, 0, "one".len() + FAMILY.len());
    app.handle_key("delete");
    assert_eq!(
        doc_text(&app),
        format!("one{FAMILY}two\n"),
        "Delete at the end of a line joins"
    );

    let (mut app, _dir) = app_with(&format!("a{FAMILY}b\n"));
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    caret_at(&mut app, 0, 1 + FAMILY.len());
    app.handle_key("backspace");
    assert_eq!(
        doc_text(&app),
        "ab\n",
        "a selection is deleted as a selection"
    );
}

// R6: for every string and every cluster boundary, the span Backspace removes is the span Left crosses, and the span
// Delete removes is the span Right crosses.
// mutant: crates/editxr-app/src/editor.rs::delete_backward or text_input.rs::delete_forward uses a different boundary function than the arrow keys.
// traceability: untraced - EDIT-GRAPHEME1-R6 (#1315) Backspace/Delete agree with the arrow keys; no manifest row changed.
#[test]
fn backspace_and_delete_remove_the_span_the_arrow_keys_cross() {
    let strings = [
        format!("a{FAMILY}b"),
        format!("{FLAG_DE}{FLAG_FR}x"),
        format!("{E_ACUTE_COMBINING}\u{e9}z{E_ACUTE_COMBINING}"),
        "plain ascii".to_string(),
        format!("{FAMILY}{FAMILY}"),
    ];
    for line in &strings {
        let text = format!("{line}\n");
        let (mut arrows, _dir) = app_with(&text);
        let mut boundaries = vec![line.len()];
        caret_at(&mut arrows, 0, line.len());
        while arrows.cursor_col > 0 {
            arrows.handle_key("left");
            boundaries.push(arrows.cursor_col);
        }
        boundaries.reverse();
        for pair in boundaries.windows(2) {
            let (start, end) = (pair[0], pair[1]);
            let (mut app, _dir) = app_with(&text);
            caret_at(&mut app, 0, end);
            app.handle_key("backspace");
            let expect = format!("{}{}\n", &line[..start], &line[end..]);
            assert_eq!(doc_text(&app), expect, "Backspace at {end} in {line:?}");
            assert_eq!(
                app.cursor_col, start,
                "caret after Backspace at {end} in {line:?}"
            );

            let (mut app, _dir) = app_with(&text);
            caret_at(&mut app, 0, start);
            app.handle_key("delete");
            assert_eq!(doc_text(&app), expect, "Delete at {start} in {line:?}");
            assert_eq!(
                app.cursor_col, start,
                "caret after Delete at {start} in {line:?}"
            );
        }
    }
}
