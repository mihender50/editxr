//! R1229-663-MOL: bare << outdents the current logical line.
use super::super::tests::create_test_app;
use super::super::*;
use super::Mode;

fn text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).unwrap()
}

fn enable_modal(app: &mut EditorApp) {
    app.handle_key("ctrl+r");
    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    app.handle_key("enter");
}

fn outdent(app: &mut EditorApp) {
    app.handle_key("<");
    app.handle_key("<");
}

// traceability: untraced - MOL-01 and MOL-02 slice-local post-v1 #663; manifest outside Touches.
// mutant: omit << dispatch, delete five spaces, or fail to adjust the caret.
#[test]
fn mol_01_02_outdent_one_transaction_preserves_terminators_and_caret() {
    for (source, row, col, expected, expected_col) in [
        ("   cat\r\nnext", 0, 4, "cat\r\nnext", 1),
        ("  a\n    猫\nend", 1, 7, "  a\n猫\nend", 3),
        (" x", 0, 1, "x", 0),
        ("     x\n", 0, 5, " x\n", 1),
        ("    x", 0, 2, "x", 0),
        ("   \n", 0, 1, "\n", 0),
    ] {
        let (mut app, _dir) = create_test_app(source);
        enable_modal(&mut app);
        app.cursor_row = row;
        app.cursor_col = col;
        let rev = app.editor_state.document.revision().get();
        let applied = app.editor_state.document.history().applied().len();
        outdent(&mut app);
        assert_eq!(text(&app), expected, "source {source:?}");
        assert_eq!((app.cursor_row, app.cursor_col), (row, expected_col));
        assert_eq!(app.modal_editing.mode, Mode::Normal);
        assert_eq!(app.editor_state.document.revision().get(), rev + 1);
        assert_eq!(
            app.editor_state.document.history().applied().len(),
            applied + 1
        );
        app.handle_key("ctrl+z");
        assert_eq!(text(&app), source, "one undo restores input");
        app.handle_key("ctrl+y");
        assert_eq!(text(&app), expected, "one redo restores outdent");
    }
}

// traceability: untraced - MOL-03 slice-local post-v1 #663; manifest outside Touches.
// mutant: treat tabs as indentation or mutate state after denied/no-op edit.
#[test]
fn mol_03_empty_tab_readonly_and_reducer_denial_preserve_state() {
    for source in ["", "abc\n", "\tcat\n"] {
        let (mut app, _dir) = create_test_app(source);
        enable_modal(&mut app);
        let before = (
            text(&app),
            app.cursor_row,
            app.cursor_col,
            app.editor_state.document.revision(),
            app.editor_state.document.history().clone(),
            app.secondary_cursors().to_vec(),
        );
        outdent(&mut app);
        assert_eq!(
            (
                text(&app),
                app.cursor_row,
                app.cursor_col,
                app.editor_state.document.revision(),
                app.editor_state.document.history().clone(),
                app.secondary_cursors().to_vec()
            ),
            before,
            "{source:?}"
        );
    }
    let (mut app, _dir) = create_test_app("plain\nsecond\n");
    enable_modal(&mut app);
    assert!(app.add_secondary_cursor_at(1, 2));
    let secondary = app.secondary_cursors().to_vec();
    outdent(&mut app);
    assert_eq!(app.secondary_cursors(), secondary.as_slice());
    assert_eq!(text(&app), "plain\nsecond\n");

    for reducer_denial in [false, true] {
        let (mut app, _dir) = create_test_app("    cat\n");
        enable_modal(&mut app);
        app.cursor_col = 4;
        if reducer_denial {
            app.editor_state.set_read_only(true);
        } else {
            app.readonly = true;
        }
        let before = (
            text(&app),
            app.cursor_row,
            app.cursor_col,
            app.editor_state.document.revision(),
            app.editor_state.document.history().clone(),
        );
        outdent(&mut app);
        assert_eq!(
            (
                text(&app),
                app.cursor_row,
                app.cursor_col,
                app.editor_state.document.revision(),
                app.editor_state.document.history().clone()
            ),
            before
        );
        assert_eq!(app.modal_editing.mode, Mode::Normal);
    }
}

// traceability: untraced - MOL-04 slice-local post-v1 #663; manifest outside Touches.
// mutant: dispatch in Insert/Visual or consume keys ahead of the palette.
#[test]
fn mol_04_existing_modes_and_input_owners_keep_routing() {
    for mode in [false, true] {
        let (mut app, _dir) = create_test_app("");
        if mode {
            enable_modal(&mut app);
            app.handle_key("i");
        } else {
            app.handle_key("ctrl+r");
        }
        outdent(&mut app);
        assert_eq!(text(&app), "<<");
    }
    for prefix in ["v", "3", "d", "c", "g"] {
        let (mut app, _dir) = create_test_app("    cat");
        enable_modal(&mut app);
        app.handle_key(prefix);
        let before = text(&app);
        outdent(&mut app);
        assert_eq!(text(&app), before, "prefix {prefix}");
        assert!(app.modal_editing.pending.is_none(), "prefix {prefix}");
    }
    let (mut app, _dir) = create_test_app("    cat");
    enable_modal(&mut app);
    app.handle_key("ctrl+p");
    assert!(app.command_palette.is_open());
    let before = text(&app);
    outdent(&mut app);
    assert_eq!(text(&app), before);
    assert!(app.command_palette.is_open());
}
