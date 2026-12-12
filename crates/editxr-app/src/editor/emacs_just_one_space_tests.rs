//! R1066-668-EJS-01..04: Alt+Space collapses the blanks around the caret in the Emacs profile.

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

// traceability: untraced - R1066-668-EJS-01 post-v1 Alt+Space just-one-space, no authorized manifest row (EX-668).
#[test]
fn r1066_668_ejs_01_run_collapses_to_one_space() {
    let (mut app, _dir) = emacs_app("foo \t  bar\nnext\n");
    caret_at(&mut app, 0, 5);
    app.handle_key("alt+space");
    assert_eq!(text(&app), "foo bar\nnext\n");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 4));
    assert_eq!(revision(&app), 1);
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "foo \t  bar\nnext\n");

    // The run is found from either edge as well.
    for col in [3, 7] {
        let (mut edge, _dir) = emacs_app("foo \t  bar\n");
        caret_at(&mut edge, 0, col);
        edge.handle_key("alt+space");
        assert_eq!(text(&edge), "foo bar\n", "caret at column {col}");
        assert_eq!(edge.cursor_col, 4);
    }

    // An existing single space is left alone: no edit, the caret moves after it.
    let (mut single, _dir) = emacs_app("a b\n");
    caret_at(&mut single, 0, 1);
    single.handle_key("alt+space");
    assert_eq!(
        (text(&single), revision(&single), single.cursor_col),
        ("a b\n".to_string(), 0, 2)
    );
}

// traceability: untraced - R1066-668-EJS-02 post-v1 Alt+Space inserts one space, no authorized manifest row (EX-668).
#[test]
fn r1066_668_ejs_02_no_blank_inserts_one_space() {
    let (mut app, _dir) = emacs_app("ab");
    caret_at(&mut app, 0, 1);
    app.handle_key("alt+space");
    assert_eq!(text(&app), "a b");
    assert_eq!(app.cursor_col, 2);
    assert_eq!(revision(&app), 1);
}

// traceability: untraced - R1066-668-EJS-03 post-v1 Alt+Space keeps terminators, no authorized manifest row (EX-668).
#[test]
fn r1066_668_ejs_03_run_at_line_end_keeps_terminator() {
    let (mut app, _dir) = emacs_app("foo   \nbar\n");
    caret_at(&mut app, 0, 6);
    app.handle_key("alt+space");
    assert_eq!(text(&app), "foo \nbar\n");

    let (mut crlf, _dir) = emacs_app("a  \r\n  b\r\n");
    caret_at(&mut crlf, 0, 3);
    crlf.handle_key("alt+space");
    assert_eq!(text(&crlf), "a \r\n  b\r\n");

    // A run at the start of the next line is never merged across the terminator.
    let (mut next, _dir) = emacs_app("ab\n  cd\n");
    caret_at(&mut next, 0, 2);
    next.handle_key("alt+space");
    assert_eq!(text(&next), "ab \n  cd\n");
}

// traceability: untraced - R1066-668-EJS-04 post-v1 Alt+Space read-only refusal, no authorized manifest row (EX-668).
#[test]
fn r1066_668_ejs_04_readonly_refused() {
    let (mut app, _dir) = emacs_app("a   b\n");
    caret_at(&mut app, 0, 2);
    app.readonly = true;
    app.handle_key("alt+space");
    assert_eq!(text(&app), "a   b\n");
    assert_eq!(revision(&app), 0);
    assert!(app
        .notification
        .as_deref()
        .is_some_and(|n| n.starts_with("Cannot edit")));
}
