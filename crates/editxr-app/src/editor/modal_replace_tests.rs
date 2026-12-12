//! R1068-663-MRC: modal `r` replaces one grapheme without entering Insert.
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

fn state(app: &EditorApp) -> (String, (usize, usize), Mode, u64, usize) {
    (
        text(app),
        (app.cursor_row, app.cursor_col),
        app.modal_editing.mode,
        app.editor_state.document.revision().get(),
        app.editor_state.document.history().applied().len(),
    )
}

// traceability: untraced - R1068-663-MRC-01 (post-v1 #663 contract has no authorized F-id row).
#[test]
fn r1068_663_mrc_01_r_replaces_the_cluster_under_the_caret_in_one_undo_step() {
    let source = "abc\n";
    let (mut app, _dir) = create_test_app(source);
    enable_modal(&mut app);
    app.cursor_col = 1;
    let before_revision = app.editor_state.document.revision().get();
    let before_history = app.editor_state.document.history().applied().len();

    app.handle_key("r");
    app.handle_key("X");

    assert_eq!(text(&app), "aXc\n");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 1));
    assert_eq!(
        app.editor_state.document.revision().get(),
        before_revision + 1
    );
    assert_eq!(
        app.editor_state.document.history().applied().len(),
        before_history + 1
    );
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), source, "one undo restores the source");

    let source = "ae\u{301}bc\n";
    let (mut grapheme, _dir) = create_test_app(source);
    enable_modal(&mut grapheme);
    grapheme.cursor_col = 1;
    grapheme.handle_key("r");
    grapheme.handle_key("界");
    assert_eq!(text(&grapheme), "a界bc\n");
    assert_eq!((grapheme.cursor_row, grapheme.cursor_col), (0, 1));
    assert_eq!(grapheme.modal_editing.mode, Mode::Normal);
    grapheme.handle_key("ctrl+z");
    assert_eq!(text(&grapheme), source);
}

// traceability: untraced - R1068-663-MRC-02 (post-v1 #663 contract has no authorized F-id row).
#[test]
fn r1068_663_mrc_02_r_esc_and_end_of_line_change_nothing() {
    let source = "abc\n";
    let (mut cancelled, _dir) = create_test_app(source);
    enable_modal(&mut cancelled);
    cancelled.cursor_col = 1;
    let before = state(&cancelled);
    cancelled.handle_key("r");
    cancelled.handle_key("esc");
    assert_eq!(state(&cancelled), before);
    assert!(cancelled.modal_editing.pending.is_none());

    for key in ["tab", "delete", "enter", "left", "\t", "\u{7}"] {
        let (mut invalid, _dir) = create_test_app(source);
        enable_modal(&mut invalid);
        invalid.cursor_col = 1;
        let before = state(&invalid);
        invalid.handle_key("r");
        invalid.handle_key(key);
        assert_eq!(state(&invalid), before, "key {key:?} after r");
        assert!(invalid.modal_editing.pending.is_none(), "key {key:?}");
    }

    let (mut line_end, _dir) = create_test_app(source);
    enable_modal(&mut line_end);
    line_end.cursor_col = 3;
    let before = state(&line_end);
    line_end.handle_key("r");
    line_end.handle_key("X");
    assert_eq!(state(&line_end), before);
    assert!(line_end.modal_editing.pending.is_none());

    let (mut counted, _dir) = create_test_app(source);
    enable_modal(&mut counted);
    let before = state(&counted);
    counted.handle_key("3");
    counted.handle_key("r");
    assert_eq!(state(&counted), before);
    assert!(counted.modal_editing.pending.is_none());
    assert!(counted
        .notification
        .as_deref()
        .unwrap_or("")
        .contains("Unsupported modal subset sequence"));

    let (mut visual, _dir) = create_test_app(source);
    enable_modal(&mut visual);
    visual.handle_key("v");
    let before = state(&visual);
    visual.handle_key("r");
    visual.handle_key("X");
    assert_eq!(state(&visual), before);
}

// traceability: untraced - R1068-663-MRC-03 (post-v1 #663 contract has no authorized F-id row).
#[test]
fn r1068_663_mrc_03_r_types_normally_when_disabled_or_in_insert() {
    let (mut normal, _dir) = create_test_app("abc\n");
    enable_modal(&mut normal);
    normal.handle_key("r");
    assert!(normal
        .modal_editing
        .pending
        .is_some_and(|pending| pending.operator == Some('r')));
    normal.handle_key("esc");

    let (mut disabled, _dir) = create_test_app("abc\n");
    disabled.handle_key("r");
    assert_eq!(text(&disabled), "rabc\n");
    assert_eq!(disabled.modal_editing.mode, Mode::Disabled);

    let (mut insert, _dir) = create_test_app("abc\n");
    enable_modal(&mut insert);
    insert.handle_key("i");
    assert_eq!(insert.modal_editing.mode, Mode::Insert);
    insert.handle_key("r");
    assert_eq!(text(&insert), "rabc\n");
    assert_eq!(insert.modal_editing.mode, Mode::Insert);
}
