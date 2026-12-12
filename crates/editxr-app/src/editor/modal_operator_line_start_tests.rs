use super::modal_editing::Mode;
use super::tests::create_test_app;
use super::*;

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

fn keys(app: &mut EditorApp, sequence: &str) {
    for key in sequence.chars() {
        app.handle_key(&key.to_string());
    }
}

// traceability: untraced - MOD2-01/03 post-v1 issue #663 has no authorized F-id row.
#[test]
fn d0_deletes_only_before_the_caret_on_its_line_in_one_undo_step() {
    let source = "before\r\néclair rest\r\nafter";
    let (mut app, _dir) = create_test_app(source);
    enable_modal(&mut app);
    app.cursor_row = 1;
    app.cursor_col = "éclair ".len();
    let before_history = app.editor_state.document.history().applied().len();

    keys(&mut app, "d0");

    assert_eq!(text(&app), "before\r\nrest\r\nafter");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    assert_eq!((app.cursor_row, app.cursor_col), (1, 0));
    assert_eq!(
        app.editor_state.document.history().applied().len(),
        before_history + 1
    );
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), source);
}

// traceability: untraced - MOD2-02 post-v1 issue #663 has no authorized F-id row.
#[test]
fn c0_deletes_before_the_caret_and_enters_insert_mode() {
    let source = "alpha beta\n";
    let (mut app, _dir) = create_test_app(source);
    enable_modal(&mut app);
    app.cursor_col = 6;

    keys(&mut app, "c0");

    assert_eq!(text(&app), "beta\n");
    assert_eq!(app.modal_editing.mode, Mode::Insert);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
}

// traceability: untraced - MOD2-02/04 post-v1 issue #663 has no authorized F-id row.
// mutant: keeping a writable zero-width `c0` in Normal mode fails this assertion.
#[test]
fn writable_c0_at_column_zero_enters_insert_without_document_mutation() {
    for source in ["alpha beta\n", "\n", ""] {
        let (mut app, _dir) = create_test_app(source);
        enable_modal(&mut app);
        let before = (
            app.document_bytes(),
            app.editor_state.document.revision(),
            app.editor_state.document.history().clone(),
        );

        keys(&mut app, "c0");

        assert_eq!(
            (
                app.document_bytes(),
                app.editor_state.document.revision(),
                app.editor_state.document.history().clone(),
            ),
            before,
            "zero-width c0 must not commit for source {source:?}"
        );
        assert_eq!(app.modal_editing.mode, Mode::Insert, "source {source:?}");
        assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    }
}

// traceability: untraced - MOD2-02/04 post-v1 issue #663 has no authorized F-id row.
// mutant: omitting the read-only zero-width refusal notification fails this assertion.
#[test]
fn readonly_c0_at_column_zero_refuses_without_document_mutation() {
    let (mut app, _dir) = create_test_app("alpha beta\n");
    enable_modal(&mut app);
    app.readonly = true;
    let before = (
        app.document_bytes(),
        app.editor_state.document.revision(),
        app.editor_state.document.history().clone(),
    );

    keys(&mut app, "c0");

    assert_eq!(
        (
            app.document_bytes(),
            app.editor_state.document.revision(),
            app.editor_state.document.history().clone(),
        ),
        before
    );
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    assert_eq!(
        app.notification.as_deref(),
        Some("Cannot edit: document is read-only")
    );
}

// traceability: untraced - MOD2-04 post-v1 issue #663 has no authorized F-id row.
#[test]
fn d0_at_column_zero_and_readonly_c0_leave_document_history_unchanged() {
    let (mut app, _dir) = create_test_app("alpha beta\n");
    enable_modal(&mut app);
    let before = (
        app.document_bytes(),
        app.editor_state.document.revision(),
        app.editor_state.document.history().clone(),
    );
    keys(&mut app, "d0");
    assert_eq!(
        (
            app.document_bytes(),
            app.editor_state.document.revision(),
            app.editor_state.document.history().clone(),
        ),
        before
    );
    assert_eq!(app.modal_editing.mode, Mode::Normal);

    app.cursor_col = 6;
    app.readonly = true;
    let before = (
        app.document_bytes(),
        app.editor_state.document.revision(),
        app.editor_state.document.history().clone(),
    );
    keys(&mut app, "c0");
    assert_eq!(
        (
            app.document_bytes(),
            app.editor_state.document.revision(),
            app.editor_state.document.history().clone(),
        ),
        before
    );
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    assert_eq!(
        app.notification.as_deref(),
        Some("Cannot edit: document is read-only")
    );
}

// traceability: untraced - MOD2-05 post-v1 issue #663 has no authorized F-id row.
#[test]
fn zero_after_a_count_digit_remains_part_of_the_count() {
    let source = "line 0\nline 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\nline 8\nline 9\nline 10\nline 11\n";
    let (mut app, _dir) = create_test_app(source);
    enable_modal(&mut app);

    keys(&mut app, "10G");

    assert_eq!(text(&app), source);
    assert_eq!(app.cursor_row, 9);
    assert_eq!(app.cursor_col, 0);
    assert!(app.modal_editing.pending.is_none());
}
