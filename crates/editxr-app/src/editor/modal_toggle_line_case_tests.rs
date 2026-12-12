//! R1230-663-MTL: modal `g~~` toggles ASCII case on the current line.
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

fn state(app: &EditorApp) -> (String, (usize, usize), Mode, u64, usize, usize) {
    (
        text(app),
        (app.cursor_row, app.cursor_col),
        app.modal_editing.mode,
        app.editor_state.document.revision().get(),
        app.editor_state.document.history().applied().len(),
        app.editor_state.document.history().redoable().len(),
    )
}

fn type_g_tilde_tilde(app: &mut EditorApp) {
    app.handle_key("g");
    app.handle_key("~");
    app.handle_key("~");
}

// traceability: untraced - MTL-01/02 from post-v1 issue #663 has no authorized F-id row.
#[test]
fn modal_toggle_line_case_bare_sequence_toggles_ascii_on_current_line_once() {
    for (source, row, col, expected) in [
        ("aB é\r\nnext", 0, 1, "Ab é\r\nnext"),
        ("aB é\nnext", 0, 1, "Ab é\nnext"),
        ("first\r\nxYz\nlast", 1, 1, "first\r\nXyZ\nlast"),
        ("aZ", 0, 1, "Az"),
    ] {
        let (mut app, _dir) = create_test_app(source);
        enable_modal(&mut app);
        app.cursor_row = row;
        app.cursor_col = col;
        let before = state(&app);

        app.handle_key("g");
        app.handle_key("~");
        assert!(app.modal_editing.pending.is_some());
        assert_eq!(text(&app), source, "prefix must not edit");
        app.handle_key("~");

        assert_eq!(text(&app), expected, "source {source:?}");
        assert_eq!((app.cursor_row, app.cursor_col), (row, col));
        assert_eq!(app.modal_editing.mode, Mode::Normal);
        assert_eq!(app.editor_state.document.revision().get(), before.3 + 1);
        assert_eq!(
            app.editor_state.document.history().applied().len(),
            before.4 + 1,
            "one semantic transaction"
        );

        app.handle_key("ctrl+z");
        assert_eq!(text(&app), source, "one undo restores {source:?}");
        app.handle_key("ctrl+y");
        assert_eq!(text(&app), expected, "redo restores {expected:?}");
    }
}

// traceability: untraced - MTL-03 from post-v1 issue #663 has no authorized F-id row.
#[test]
fn modal_toggle_line_case_empty_or_letterless_line_is_noop() {
    // A positive control proves that this route recognizes g~~ before checking
    // that letterless input leaves the document and history unchanged.
    let (mut control, _dir) = create_test_app("a");
    enable_modal(&mut control);
    type_g_tilde_tilde(&mut control);
    assert_eq!(text(&control), "A");

    for (source, row, col) in [("123 é\nnext", 0, 2), ("\r\nnext", 0, 0)] {
        let (mut app, _dir) = create_test_app(source);
        enable_modal(&mut app);
        app.cursor_row = row;
        app.cursor_col = col;
        assert!(app.add_secondary_cursor_at(1, 1));
        let secondary = app.secondary_cursors().len();
        let before = state(&app);

        type_g_tilde_tilde(&mut app);

        assert_eq!(state(&app), before, "source {source:?}");
        assert_eq!(app.secondary_cursors().len(), secondary);
        assert!(app.modal_editing.pending.is_none());
    }
}

// traceability: untraced - MTL-03/04 from post-v1 issue #663 has no authorized F-id row.
#[test]
fn modal_toggle_line_case_readonly_cancel_and_other_modes_preserve_routing() {
    let source = "abcD\n";
    let (mut control, _dir) = create_test_app(source);
    enable_modal(&mut control);
    type_g_tilde_tilde(&mut control);
    assert_eq!(text(&control), "ABCd\n");

    let (mut readonly, _dir) = create_test_app(source);
    enable_modal(&mut readonly);
    readonly.readonly = true;
    let before = state(&readonly);
    type_g_tilde_tilde(&mut readonly);
    assert_eq!(state(&readonly), before);
    assert_eq!(
        readonly.notification.as_deref(),
        Some("Cannot edit: document is read-only")
    );

    let (mut denied, _dir) = create_test_app(source);
    enable_modal(&mut denied);
    denied.editor_state.set_read_only(true);
    assert!(!denied.commit_replace(0, 1, "", "denial-probe"));
    let before = state(&denied);
    type_g_tilde_tilde(&mut denied);
    assert_eq!(state(&denied), before, "semantic transaction denial");

    let (mut shielded, _dir) = create_test_app(source);
    enable_modal(&mut shielded);
    shielded.editor_state.conflict_modal = Some(editxr_core::state::ConflictModal {
        local_revision: shielded.editor_state.document.revision(),
        disk_identity: editxr_core::state::DiskIdentity {
            len: 1,
            modified: None,
            unix_ids: None,
            content_sha256: None,
        },
        path_key: shielded.editor_state.path_key.clone().unwrap(),
    });
    let before = state(&shielded);
    type_g_tilde_tilde(&mut shielded);
    assert_eq!(state(&shielded), before, "conflict prompt owns input");

    let (mut cancelled, _dir) = create_test_app(source);
    enable_modal(&mut cancelled);
    cancelled.handle_key("g");
    cancelled.handle_key("esc");
    cancelled.handle_key("~");
    cancelled.handle_key("~");
    assert_eq!(
        text(&cancelled),
        "ABcD\n",
        "cancelled prefix is not replayed"
    );
    assert_eq!(cancelled.modal_editing.mode, Mode::Normal);

    let (mut visual, _dir) = create_test_app(source);
    enable_modal(&mut visual);
    visual.handle_key("v");
    let before = state(&visual);
    type_g_tilde_tilde(&mut visual);
    assert_eq!(text(&visual), source);
    assert_eq!((visual.cursor_row, visual.cursor_col), before.1);
    assert_eq!(visual.modal_editing.mode, Mode::Visual);

    let (mut insert, _dir) = create_test_app(source);
    enable_modal(&mut insert);
    insert.handle_key("i");
    type_g_tilde_tilde(&mut insert);
    assert_eq!(text(&insert), "g~~abcD\n");
    assert_eq!(insert.modal_editing.mode, Mode::Insert);

    let (mut existing_g, _dir) = create_test_app("first\nsecond\n");
    enable_modal(&mut existing_g);
    existing_g.cursor_row = 1;
    existing_g.handle_key("g");
    existing_g.handle_key("g");
    assert_eq!((existing_g.cursor_row, existing_g.cursor_col), (0, 0));
    assert_eq!(text(&existing_g), "first\nsecond\n");

    let (mut counted, _dir) = create_test_app(source);
    enable_modal(&mut counted);
    counted.handle_key("3");
    counted.handle_key("g");
    counted.handle_key("~");
    counted.handle_key("~");
    assert_eq!(text(&counted), "AbcD\n", "counted g remains unsupported");

    let (mut other_operator, _dir) = create_test_app(source);
    enable_modal(&mut other_operator);
    other_operator.handle_key("d");
    other_operator.handle_key("~");
    other_operator.handle_key("~");
    assert_eq!(
        text(&other_operator),
        "AbcD\n",
        "d is not a line-case prefix"
    );
}
