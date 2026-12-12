//! R1066-663-MSL: modal `S` changes the whole current line exactly like `cc`.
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

// traceability: untraced - R1066-663-MSL-01/02 (post-v1 #663 contract has no authorized F-id row).
#[test]
fn r1066_663_msl_01_02_s_upper_equals_cc() {
    for (source, row, col, expected) in [
        ("one\ntwo words\nthree\n", 1, 4, "one\n\nthree\n"),
        (
            "one\r\ntwo words\r\nthree\r\n",
            1,
            4,
            "one\r\n\r\nthree\r\n",
        ),
        ("only line", 0, 3, ""),
    ] {
        let (mut shift_s, _dir) = create_test_app(source);
        enable_modal(&mut shift_s);
        shift_s.cursor_row = row;
        shift_s.cursor_col = col;
        let (mut cc, _dir2) = create_test_app(source);
        enable_modal(&mut cc);
        cc.cursor_row = row;
        cc.cursor_col = col;
        let before = state(&shift_s).3;

        shift_s.handle_key("S");
        cc.handle_key("c");
        cc.handle_key("c");

        assert_eq!(text(&shift_s), expected, "source {source:?}");
        assert_eq!(state(&shift_s), state(&cc), "source {source:?}");
        assert_eq!(shift_s.modal_editing.mode, Mode::Insert);
        assert_eq!((shift_s.cursor_row, shift_s.cursor_col), (row, 0));
        assert_eq!(state(&shift_s).3, before + 1, "one transaction");

        shift_s.handle_key("ctrl+z");
        assert_eq!(text(&shift_s), source, "one undo restores {source:?}");
    }
}

// traceability: untraced - R1066-663-MSL-03/04 (post-v1 #663 contract has no authorized F-id row).
#[test]
fn r1066_663_msl_03_04_s_upper_refused_readonly_visual_counted_operator() {
    let source = "abc\n";
    let (mut readonly, _dir) = create_test_app(source);
    enable_modal(&mut readonly);
    readonly.readonly = true;
    let before = state(&readonly);
    readonly.handle_key("S");
    assert_eq!(state(&readonly), before);
    assert_eq!(readonly.modal_editing.mode, Mode::Normal);
    assert_eq!(
        readonly.notification.as_deref(),
        Some("Cannot edit: document is read-only")
    );

    for sequence in [vec!["v", "S"], vec!["3", "S"]]
        .into_iter()
        .chain(["d", "c", "g"].into_iter().map(|op| vec![op, "S"]))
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
            "{sequence:?}"
        );
        assert_eq!((app.cursor_row, app.cursor_col), cursor, "{sequence:?}");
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
