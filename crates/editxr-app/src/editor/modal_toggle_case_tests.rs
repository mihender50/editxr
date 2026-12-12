//! R1066-663-MTC: modal `~` toggles case of whole graphemes and advances.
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

// traceability: untraced - R1066-663-MTC-01 (post-v1 #663 contract has no authorized F-id row).
#[test]
fn r1066_663_mtc_01_tilde_and_counted_tilde_toggle_case() {
    let source = "aBc de\n";
    let (mut one, _dir) = create_test_app(source);
    enable_modal(&mut one);
    let before_revision = one.editor_state.document.revision().get();
    let before_history = one.editor_state.document.history().applied().len();

    one.handle_key("~");

    assert_eq!(text(&one), "ABc de\n");
    assert_eq!(one.modal_editing.mode, Mode::Normal);
    assert_eq!((one.cursor_row, one.cursor_col), (0, 1));
    assert_eq!(
        one.editor_state.document.revision().get(),
        before_revision + 1
    );
    assert_eq!(
        one.editor_state.document.history().applied().len(),
        before_history + 1
    );
    one.handle_key("ctrl+z");
    assert_eq!(text(&one), source, "one undo restores the source");

    let (mut counted, _dir) = create_test_app(source);
    enable_modal(&mut counted);
    counted.handle_key("3");
    counted.handle_key("~");
    assert_eq!(text(&counted), "AbC de\n");
    assert_eq!((counted.cursor_row, counted.cursor_col), (0, 3));
    assert_eq!(counted.editor_state.document.revision().get(), 1);
    assert_eq!(counted.editor_state.document.history().applied().len(), 1);
    counted.handle_key("ctrl+z");
    assert_eq!(text(&counted), source, "counted toggle is one undo step");

    let (mut grapheme, _dir) = create_test_app("a\u{301}bc\n");
    enable_modal(&mut grapheme);
    grapheme.handle_key("~");
    assert_eq!(text(&grapheme), "A\u{301}bc\n");
    assert_eq!((grapheme.cursor_row, grapheme.cursor_col), (0, 3));

    let (mut crlf, _dir) = create_test_app("aBc\r\n");
    enable_modal(&mut crlf);
    crlf.handle_key("~");
    assert_eq!(text(&crlf), "ABc\r\n");

    let (mut expanding_case, _dir) = create_test_app("ßx\n");
    enable_modal(&mut expanding_case);
    expanding_case.handle_key("~");
    assert_eq!(text(&expanding_case), "SSx\n");
    assert_eq!(
        (expanding_case.cursor_row, expanding_case.cursor_col),
        (0, 2)
    );
}

// traceability: untraced - R1066-663-MTC-02 (post-v1 #663 contract has no authorized F-id row).
#[test]
fn r1066_663_mtc_02_tilde_uncased_or_line_end_is_noop() {
    let source = "1 2\nnext\n";
    let (mut uncased, _dir) = create_test_app(source);
    enable_modal(&mut uncased);
    let before = state(&uncased);
    uncased.handle_key("~");
    assert_eq!(text(&uncased), source);
    assert_eq!((uncased.cursor_row, uncased.cursor_col), (0, 1));
    assert_eq!(uncased.editor_state.document.revision().get(), before.3);
    assert_eq!(
        uncased.editor_state.document.history().applied().len(),
        before.4
    );

    let (mut line_end, _dir) = create_test_app(source);
    enable_modal(&mut line_end);
    line_end.cursor_col = 3;
    let before = state(&line_end);
    line_end.handle_key("~");
    assert_eq!(state(&line_end), before);
}

// traceability: untraced - R1066-663-MTC-03/04 (post-v1 #663 contract has no authorized F-id row).
#[test]
fn r1066_663_mtc_03_04_tilde_refused_readonly_visual_operator() {
    let source = "abc\n";
    let (mut readonly, _dir) = create_test_app(source);
    enable_modal(&mut readonly);
    readonly.readonly = true;
    let before = state(&readonly);
    readonly.handle_key("~");
    assert_eq!(state(&readonly), before);
    assert_eq!(
        readonly.notification.as_deref(),
        Some("Cannot edit: document is read-only")
    );

    for sequence in [vec!["v", "~"]]
        .into_iter()
        .chain(["d", "c"].into_iter().map(|op| vec![op, "~"]))
    {
        let (mut app, _dir) = create_test_app(source);
        enable_modal(&mut app);
        let before = state(&app);
        for key in &sequence {
            app.handle_key(key);
        }
        assert_eq!(text(&app), source, "sequence {sequence:?}");
        assert_eq!(app.editor_state.document.revision().get(), before.3);
        assert_eq!((app.cursor_row, app.cursor_col), before.1);
        assert_ne!(app.modal_editing.mode, Mode::Insert, "{sequence:?}");
        assert!(
            app.notification
                .as_deref()
                .unwrap_or("")
                .contains("Unsupported modal subset"),
            "sequence {sequence:?}"
        );
    }
}
