//! R1066-663-MSUB: modal `s` deletes one grapheme and enters Insert mode.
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

// traceability: untraced - R1066-663-MSUB-01 (post-v1 #663 contract has no authorized F-id row).
#[test]
fn r1066_663_msub_01_s_deletes_grapheme_and_enters_insert() {
    let source = "a🇯🇵b\nsecond\n";
    let (mut app, _dir) = create_test_app(source);
    enable_modal(&mut app);
    app.cursor_col = 1;
    let revision = app.editor_state.document.revision();
    let history = app.editor_state.document.history().applied().len();

    app.handle_key("s");

    assert_eq!(text(&app), "ab\nsecond\n");
    assert_eq!(app.modal_editing.mode, Mode::Insert);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 1));
    assert_eq!(
        app.editor_state.document.revision().get(),
        revision.get() + 1
    );
    assert_eq!(
        app.editor_state.document.history().applied().len(),
        history + 1
    );

    app.handle_key("X");
    assert_eq!(text(&app), "aXb\nsecond\n");
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "ab\nsecond\n");
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), source);
}

// traceability: untraced - R1066-663-MSUB-02 (post-v1 #663 contract has no authorized F-id row).
#[test]
fn r1066_663_msub_02_s_at_line_end_enters_insert_without_deleting() {
    let source = "ab\ncd\n";
    let (mut app, _dir) = create_test_app(source);
    enable_modal(&mut app);
    app.cursor_col = 2;
    let revision = app.editor_state.document.revision();
    let history = app.editor_state.document.history().applied().len();

    app.handle_key("s");

    assert_eq!(text(&app), source);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    assert_eq!(app.modal_editing.mode, Mode::Insert);
    assert_eq!(app.editor_state.document.revision(), revision);
    assert_eq!(app.editor_state.document.history().applied().len(), history);
}

// traceability: untraced - R1066-663-MSUB-03/04 (post-v1 #663 contract has no authorized F-id row).
#[test]
fn r1066_663_msub_03_04_s_refused_readonly_visual_counted_operator() {
    let source = "abc\n";
    let (mut readonly, _dir) = create_test_app(source);
    enable_modal(&mut readonly);
    readonly.readonly = true;
    let revision = readonly.editor_state.document.revision();
    readonly.handle_key("s");
    assert_eq!(text(&readonly), source);
    assert_eq!(readonly.editor_state.document.revision(), revision);
    assert_eq!(readonly.modal_editing.mode, Mode::Normal);
    assert_eq!(
        readonly.notification.as_deref(),
        Some("Cannot edit: document is read-only")
    );

    for sequence in [vec!["v", "s"], vec!["3", "s"]]
        .into_iter()
        .chain(["d", "c", "g"].into_iter().map(|op| vec![op, "s"]))
    {
        let (mut app, _dir) = create_test_app(source);
        enable_modal(&mut app);
        let revision = app.editor_state.document.revision();
        let cursor = (app.cursor_row, app.cursor_col);
        for &key in &sequence {
            app.handle_key(key);
        }
        assert_eq!(text(&app), source, "sequence {sequence:?}");
        assert_eq!(
            app.editor_state.document.revision(),
            revision,
            "sequence {sequence:?}"
        );
        assert_eq!(
            (app.cursor_row, app.cursor_col),
            cursor,
            "sequence {sequence:?}"
        );
        assert_ne!(
            app.modal_editing.mode,
            Mode::Insert,
            "sequence {sequence:?}"
        );
        assert!(
            app.notification
                .as_deref()
                .unwrap_or("")
                .contains("Unsupported modal subset"),
            "sequence {sequence:?}"
        );
    }
}
