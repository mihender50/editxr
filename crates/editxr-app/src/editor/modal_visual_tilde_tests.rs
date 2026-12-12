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

// traceability: untraced - MOD6-01/02 post-v1 issue #663 contract has no authorized F-id row.
#[test]
fn visual_tilde_toggles_selected_text_in_one_undo_step_and_returns_to_start() {
    let source = "Alpha Beta\n";
    let (mut app, _dir) = create_test_app(source);
    enable_modal(&mut app);
    app.handle_key("v");
    app.handle_key("5");
    app.handle_key("l");
    assert_eq!(app.selection_range(), Some((0, 5)));
    let before_history = app.editor_state.document.history().applied().len();

    app.handle_key("~");

    assert_eq!(text(&app), "aLPHA Beta\n");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(
        app.editor_state.document.history().applied().len(),
        before_history + 1
    );
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), source);
}

// traceability: untraced - MOD6-01/04 post-v1 issue #663 contract has no authorized F-id row.
#[test]
fn visual_tilde_toggles_multiline_selection_and_preserves_terminator() {
    let source = "abCd\nEfGh\n";
    let (mut app, _dir) = create_test_app(source);
    enable_modal(&mut app);
    app.cursor_col = 1;
    app.handle_key("v");
    app.handle_key("j");
    app.handle_key("l");

    app.handle_key("~");

    assert_eq!(text(&app), "aBcD\neFGh\n");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 1));
}

// traceability: untraced - MOD6-04 post-v1 issue #663 contract has no authorized F-id row.
#[test]
fn visual_tilde_preserves_graphemes_and_toggles_multibyte_case() {
    let source = "ßa\u{301}b\n";
    let (mut app, _dir) = create_test_app(source);
    enable_modal(&mut app);
    app.handle_key("v");
    app.handle_key("2");
    app.handle_key("l");

    app.handle_key("~");

    assert_eq!(text(&app), "SSA\u{301}b\n");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
}

// traceability: untraced - MOD6-03 post-v1 issue #663 contract has no authorized F-id row.
#[test]
fn visual_tilde_refuses_selection_over_65536_byte_limit_without_mutation() {
    let source = "a".repeat(65537);
    let (mut app, _dir) = create_test_app(&source);
    enable_modal(&mut app);
    app.handle_key("v");
    app.cursor_col = source.len();
    let before = (
        app.document_bytes(),
        app.editor_state.document.revision(),
        app.editor_state.document.history().clone(),
    );

    app.handle_key("~");

    assert_eq!(
        (
            app.document_bytes(),
            app.editor_state.document.revision(),
            app.editor_state.document.history().clone(),
        ),
        before
    );
    assert!(app
        .notification
        .as_deref()
        .is_some_and(|notice| notice.contains("64 KiB")));
    assert_eq!(app.modal_editing.mode, Mode::Visual);
}

// traceability: untraced - MOD6-03 exact admitted size boundary for post-v1 issue #663; no authorized F-id row.
// mutant: changing the production `>` size check to `>=` makes this exact-limit selection refuse instead of toggle.
#[test]
fn visual_tilde_accepts_selection_at_64_kib_limit() {
    let source = "a".repeat(65536);
    let (mut app, _dir) = create_test_app(&source);
    enable_modal(&mut app);
    app.handle_key("v");
    app.cursor_col = source.len();
    assert_eq!(app.selection_range(), Some((0, 65536)));
    let before_revision = app.editor_state.document.revision();

    app.handle_key("~");

    assert_eq!(text(&app), "A".repeat(65536));
    assert_ne!(app.editor_state.document.revision(), before_revision);
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
}

// traceability: untraced - MOD6-03 post-v1 issue #663 contract has no authorized F-id row.
#[test]
fn visual_tilde_refuses_readonly_selection_without_mutation() {
    let source = "Abc\n";
    let (mut app, _dir) = create_test_app(source);
    enable_modal(&mut app);
    app.handle_key("v");
    app.handle_key("l");
    app.readonly = true;
    let before = (
        app.document_bytes(),
        app.editor_state.document.revision(),
        app.editor_state.document.history().clone(),
        app.selection_range(),
    );

    app.handle_key("~");

    assert_eq!(
        (
            app.document_bytes(),
            app.editor_state.document.revision(),
            app.editor_state.document.history().clone(),
            app.selection_range(),
        ),
        before
    );
    assert_eq!(
        app.notification.as_deref(),
        Some("Cannot edit: document is read-only")
    );
    assert_eq!(app.modal_editing.mode, Mode::Visual);
}
