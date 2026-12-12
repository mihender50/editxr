//! R1068-668-DHS-01..03: Alt+\ deletes the blanks around the caret in the Emacs profile.

use super::super::tests::create_test_app;
use super::super::EditorApp;

fn text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).expect("UTF-8 fixture")
}

fn revision(app: &EditorApp) -> u64 {
    app.editor_state.document.revision().get()
}

fn emacs_app(source: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(source);
    let _ = app.render_frame(80, 24);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    assert!(app.raw_view);
    app.handle_key("ctrl+p");
    app.command_palette.set_query("Toggle Emacs-style subset");
    let command = app
        .command_palette
        .selected_command()
        .expect("palette action exists");
    assert_eq!(command.id.as_str(), "edit.toggle_emacs_subset");
    app.handle_key("enter");
    assert!(app.status_line(120).0.contains("Emacs subset"));
    (app, dir)
}

fn caret_at(app: &mut EditorApp, row: usize, col: usize) {
    app.cursor_row = row;
    app.cursor_col = col;
}

// traceability: untraced - R1068-668-DHS-01 post-v1 Alt+\ delete-horizontal-space, no authorized manifest row (EX-668).
// mutant: leave the blanks after the caret, or split the removal into two history steps.
#[test]
fn r1068_668_dhs_01_alt_backslash_removes_blanks_around_the_caret_in_one_undo_step() {
    let (mut app, _dir) = emacs_app("a \t b\nnext\n");
    caret_at(&mut app, 0, 2);
    app.handle_key("alt+\\");
    assert_eq!(text(&app), "ab\nnext\n");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 1));
    assert_eq!(revision(&app), 1);
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "a \t b\nnext\n");

    // The run is found from either edge, and a caret at the end of the line trims trailing blanks.
    for (source, col, expected, expected_col) in [
        ("a \t b\n", 1, "ab\n", 1),
        ("a \t b\n", 4, "ab\n", 1),
        ("end  \t\nnext\n", 6, "end\nnext\n", 3),
        ("  lead\n", 0, "lead\n", 0),
    ] {
        let (mut edge, _dir) = emacs_app(source);
        caret_at(&mut edge, 0, col);
        edge.handle_key("alt+\\");
        assert_eq!(text(&edge), expected, "{source:?} caret at column {col}");
        assert_eq!(
            (edge.cursor_row, edge.cursor_col),
            (0, expected_col),
            "{source:?} caret position after alt+\\"
        );
    }
}

// traceability: untraced - R1068-668-DHS-02 post-v1 Alt+\ does nothing without adjacent blanks, with a mark or with a selection (EX-668).
// mutant: ignore the mark or the selection, or edit when no blank touches the caret.
#[test]
fn r1068_668_dhs_02_no_blanks_mark_or_selection_changes_nothing() {
    let (mut plain, _dir) = emacs_app("ab cd\n");
    caret_at(&mut plain, 0, 1);
    plain.handle_key("alt+\\");
    assert_eq!(text(&plain), "ab cd\n");
    assert_eq!(revision(&plain), 0);

    let (mut marked, _dir) = emacs_app("a  b\n");
    caret_at(&mut marked, 0, 2);
    marked.handle_key("ctrl+space");
    marked.handle_key("alt+\\");
    assert_eq!(text(&marked), "a  b\n");
    assert_eq!(revision(&marked), 0);
    // Clearing the mark with ctrl+g then pressing alt+\ removes the blanks.
    marked.handle_key("ctrl+g");
    marked.handle_key("alt+\\");
    assert_eq!(text(&marked), "ab\n");
    assert_eq!(revision(&marked), 1);

    let (mut selected, _dir) = emacs_app("a  b\n");
    caret_at(&mut selected, 0, 1);
    selected.handle_key("shift+right");
    assert!(selected.selection_range().is_some());
    selected.handle_key("alt+\\");
    assert_eq!(text(&selected), "a  b\n");
    assert_eq!(revision(&selected), 0);
    // With the Emacs subset disabled, alt+\ leaves the line untouched.
    let (mut disabled, _dir) = create_test_app("a  b\n");
    let _ = disabled.render_frame(80, 24);
    if !disabled.raw_view {
        disabled.handle_key("ctrl+r");
    }
    caret_at(&mut disabled, 0, 1);
    disabled.handle_key("alt+\\");
    assert_eq!(text(&disabled), "a  b\n");
    assert_eq!(revision(&disabled), 0);
}

// traceability: untraced - R1068-668-DHS-03 post-v1 Alt+\ never removes a newline and never touches the kill ring (EX-668).
// mutant: delete the line terminator with the blanks, or push the removed blanks onto the kill ring.
#[test]
fn r1068_668_dhs_03_newlines_and_kill_ring_are_untouched() {
    // Blank-only lines keep their terminators; the removal stops at the line end.
    let (mut app, _dir) = emacs_app("first  \n  \nlast\n");
    caret_at(&mut app, 0, 5);
    app.handle_key("alt+\\");
    assert_eq!(text(&app), "first\n  \nlast\n");
    caret_at(&mut app, 1, 1);
    app.handle_key("alt+\\");
    assert_eq!(text(&app), "first\n\nlast\n");

    // The kill ring holds the earlier kill, not the removed blanks.
    let (mut ring, _dir) = emacs_app("kill  me\nx \t y\n");
    caret_at(&mut ring, 0, 0);
    ring.handle_key("alt+d");
    assert_eq!(text(&ring), "  me\nx \t y\n");
    caret_at(&mut ring, 1, 2);
    ring.handle_key("alt+\\");
    assert_eq!(text(&ring), "  me\nxy\n");
    assert_eq!((ring.cursor_row, ring.cursor_col), (1, 1));
    ring.handle_key("alt+y");
    assert_eq!(text(&ring), "  me\nxkilly\n");
}
