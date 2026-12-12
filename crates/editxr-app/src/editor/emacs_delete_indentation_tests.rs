//! R1066-668-EDI: Alt+^ joins the current line onto the previous line.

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

// traceability: untraced - R1066-668-EDI slice requirements have no authorized manifest row (EX-668).
#[test]
fn r1066_668_edi_01_04_alt_caret_joins_with_one_space_keeps_terminators() {
    let (mut app, _dir) = emacs_app("foo  \n\t  bar baz\nlast\n");
    caret_at(&mut app, 1, 5);
    app.handle_key("alt+^");
    assert_eq!(text(&app), "foo bar baz\nlast\n");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 3));
    assert_eq!(revision(&app), 1);
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "foo  \n\t  bar baz\nlast\n");

    let (mut crlf, _dir) = emacs_app("a \r\n b\r\nc\r\n");
    caret_at(&mut crlf, 1, 1);
    crlf.handle_key("alt+shift+^");
    assert_eq!(text(&crlf), "a b\r\nc\r\n");
    assert_eq!((crlf.cursor_row, crlf.cursor_col), (0, 1));
}

// traceability: untraced - R1066-668-EDI slice requirements have no authorized manifest row (EX-668).
#[test]
fn r1066_668_edi_02_alt_caret_joins_without_space_when_a_side_is_blank() {
    let (mut blank_current, _dir) = emacs_app("abc\n   \n");
    caret_at(&mut blank_current, 1, 1);
    blank_current.handle_key("alt+^");
    assert_eq!(text(&blank_current), "abc\n");
    assert_eq!((blank_current.cursor_row, blank_current.cursor_col), (0, 3));

    let (mut blank_previous, _dir) = emacs_app("\n  xyz\n");
    caret_at(&mut blank_previous, 1, 2);
    blank_previous.handle_key("alt+^");
    assert_eq!(text(&blank_previous), "xyz\n");
    assert_eq!(
        (blank_previous.cursor_row, blank_previous.cursor_col),
        (0, 0)
    );
}

// traceability: untraced - R1066-668-EDI slice requirements have no authorized manifest row (EX-668).
#[test]
fn r1066_668_edi_03_alt_caret_refused_on_first_row_and_readonly() {
    let (mut first, _dir) = emacs_app("a\nb\n");
    caret_at(&mut first, 0, 0);
    first.handle_key("alt+^");
    assert_eq!((text(&first), revision(&first)), ("a\nb\n".into(), 0));
    assert_eq!(
        first.notification.as_deref(),
        Some("Nothing to join: first line")
    );

    let (mut readonly, _dir) = emacs_app("a\nb\n");
    caret_at(&mut readonly, 1, 0);
    readonly.readonly = true;
    readonly.handle_key("alt+^");
    assert_eq!((text(&readonly), revision(&readonly)), ("a\nb\n".into(), 0));
    assert!(readonly
        .notification
        .as_deref()
        .is_some_and(|n| n.starts_with("Cannot edit")));
}
