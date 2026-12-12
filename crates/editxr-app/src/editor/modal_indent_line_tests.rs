//! R1228-663-MIL: indent a logical line with bare `>>`.

use super::super::tests::create_test_app;
use super::super::EditorApp;
use super::Mode;

fn normal_app(source: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(source);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    app.handle_key("enter");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    (app, dir)
}

// traceability: untraced - R1228-663-MIL-01/02 (#663), bare >> indents in one undoable edit.
#[test]
fn mil_01_indent_exact_bytes_caret_and_history() {
    for (source, expected, col) in [
        ("abc\r\nnext", "    abc\r\nnext", 1),
        ("éx\nnext", "    éx\nnext", 2),
        ("abc", "    abc", 0),
        ("\nnext", "    \nnext", 0),
        ("", "    ", 0),
    ] {
        let (mut app, _dir) = normal_app(source);
        app.cursor_col = col;
        app.handle_key(">");
        app.handle_key(">");
        assert_eq!(app.document_bytes(), expected.as_bytes());
        assert_eq!(app.cursor_col, col + 4);
        assert_eq!(app.modal_editing.mode, Mode::Normal);
        app.handle_key("ctrl+z");
        assert_eq!(app.document_bytes(), source.as_bytes());
        app.handle_key("ctrl+y");
        assert_eq!(app.document_bytes(), expected.as_bytes());
    }
}

// traceability: untraced - R1228-663-MIL-03/04 (#663), denial and cancellation preserve state.
#[test]
fn mil_03_denial_and_cancel_keep_document() {
    let (mut app, _dir) = normal_app("abc\n");
    assert!(app.add_secondary_cursor_at(0, 2));
    app.readonly = true;
    app.cursor_col = 1;
    let rev = app.editor_state.document.revision();
    app.handle_key(">");
    app.handle_key(">");
    assert_eq!(app.document_bytes(), b"abc\n");
    assert_eq!(app.cursor_col, 1);
    assert_eq!(app.secondary_cursors().len(), 1);
    assert_eq!(app.editor_state.document.revision(), rev);
    app.readonly = false;
    app.handle_key(">");
    app.handle_key("esc");
    assert_eq!(app.document_bytes(), b"abc\n");
}

// traceability: untraced - R1228-663-MIL-04 (#663), other input modes preserve typing.
#[test]
fn mil_04_other_modes_and_overlay_keep_ownership() {
    let (mut insert, _dir) = normal_app("abc");
    insert.handle_key("i");
    insert.handle_key(">");
    insert.handle_key(">");
    assert_eq!(insert.document_bytes(), b">>abc");

    let (mut disabled, _dir) = create_test_app("abc");
    if !disabled.raw_view {
        disabled.handle_key("ctrl+r");
    }
    disabled.handle_key(">");
    disabled.handle_key(">");
    assert_eq!(disabled.document_bytes(), b">>abc");

    let (mut overlay, _dir) = normal_app("abc");
    overlay.handle_key("ctrl+p");
    overlay.handle_key(">");
    overlay.handle_key(">");
    assert_eq!(overlay.document_bytes(), b"abc");
    assert_eq!(overlay.modal_editing.mode, Mode::Normal);
}
