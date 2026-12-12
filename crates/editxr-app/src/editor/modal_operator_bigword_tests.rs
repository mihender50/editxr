use super::tests::create_test_app;
use super::*;
use crate::testutil::ScratchDir;

fn text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).unwrap()
}

fn normal_app(source: &str) -> (EditorApp, ScratchDir) {
    let (mut app, dir) = create_test_app(source);
    app.handle_key("ctrl+r");
    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    assert_eq!(app.command_palette.filtered_commands().len(), 1);
    app.handle_key("enter");
    (app, dir)
}

fn keys(app: &mut EditorApp, input: &str) {
    for key in input.chars() {
        app.handle_key(&key.to_string());
    }
}

// traceability: untraced - MOD3-01/03/05 R1255 operator WORD range, count and line-boundary behavior; no authorized F-id row (EX-663).
// mutant: MOD3-M1 removes W/B/E from modal_pending_operator dispatch; this test's dW deletion and undo assertions go RED.
#[test]
fn modal_operator_bigword_delete_next_handles_count_and_line_edge() {
    let (mut app, _dir) = normal_app("foo.bar baz\n");
    let revision = app.editor_state.document.revision();
    let history = app.editor_state.document.history().clone();
    keys(&mut app, "dW");
    assert_eq!(text(&app), "baz\n");
    assert_eq!(
        app.editor_state.document.revision().get(),
        revision.get() + 1
    );
    assert_eq!(
        app.editor_state.document.history().applied().len(),
        history.applied().len() + 1
    );
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "foo.bar baz\n");

    let (mut app, _dir) = normal_app("foo.bar baz-qux end\n");
    keys(&mut app, "2dW");
    assert_eq!(text(&app), "end\n");

    let (mut app, _dir) = normal_app("foo.bar\nnext\n");
    keys(&mut app, "99dW");
    assert_eq!(text(&app), "\nnext\n");
}

// traceability: untraced - MOD3-01/03/05 R1255 backward WORD operator range and clamped grapheme boundaries (EX-663).
// mutant: MOD3-M1 removes W/B/E from modal_pending_operator dispatch; this test's dB range assertions go RED.
#[test]
fn modal_operator_bigword_delete_prev_handles_count_and_unicode() {
    let (mut app, _dir) = normal_app("one two three\n");
    app.cursor_col = 8;
    keys(&mut app, "dB");
    assert_eq!(text(&app), "one three\n");

    let (mut app, _dir) = normal_app("one two three\n");
    app.cursor_col = 8;
    keys(&mut app, "2dB");
    assert_eq!(text(&app), "three\n");

    let (mut app, _dir) = normal_app("界e\u{301} rest\n");
    app.cursor_col = "界e\u{301} ".len();
    keys(&mut app, "dB");
    assert_eq!(text(&app), "rest\n");
}

// traceability: untraced - MOD3-01/03/05 R1255 inclusive WORD-end deletion preserves graphemes and terminators (EX-663).
// mutant: MOD3-M2 omits the final grapheme for E; both dE result assertions go RED.
#[test]
fn modal_operator_bigword_delete_end_is_inclusive() {
    let (mut app, _dir) = normal_app("foo.bar baz\n");
    keys(&mut app, "dE");
    assert_eq!(text(&app), " baz\n");

    let (mut app, _dir) = normal_app("界e\u{301} rest\n");
    keys(&mut app, "dE");
    assert_eq!(text(&app), " rest\n");

    let (mut app, _dir) = normal_app("foo.bar baz\n");
    app.cursor_col = 7;
    keys(&mut app, "2dE");
    assert_eq!(text(&app), "foo.bar\n");
}

// traceability: untraced - MOD3-02/03/05 R1255 change-WORD deletes one range and enters Insert (EX-663).
// mutant: MOD3-M1 removes W/B/E from modal_pending_operator dispatch; this test's cW deletion assertions go RED.
#[test]
fn modal_operator_bigword_change_next_handles_count_and_line_edge() {
    let (mut app, _dir) = normal_app("foo.bar baz\n");
    keys(&mut app, "cW");
    assert_eq!(text(&app), "baz\n");
    assert!(app.status_line(80).0.contains("Insert"));

    let (mut app, _dir) = normal_app("foo.bar baz-qux end\n");
    keys(&mut app, "2cW");
    assert_eq!(text(&app), "end\n");
    assert!(app.status_line(80).0.contains("Insert"));

    let (mut app, _dir) = normal_app("foo.bar\nnext\n");
    keys(&mut app, "99cW");
    assert_eq!(text(&app), "\nnext\n");
    assert!(app.status_line(80).0.contains("Insert"));
}

// traceability: untraced - MOD3-02/03 R1255 backward WORD change range handles counts and Unicode (EX-663).
// mutant: MOD3-M1 removes W/B/E from modal_pending_operator dispatch; this test's cB range assertions go RED.
#[test]
fn modal_operator_bigword_change_prev_handles_count_and_unicode() {
    let (mut app, _dir) = normal_app("one two three\n");
    app.cursor_col = 8;
    keys(&mut app, "cB");
    assert_eq!(text(&app), "one three\n");
    assert!(app.status_line(80).0.contains("Insert"));

    let (mut app, _dir) = normal_app("one two three\n");
    app.cursor_col = 8;
    keys(&mut app, "2cB");
    assert_eq!(text(&app), "three\n");
    assert!(app.status_line(80).0.contains("Insert"));

    let (mut app, _dir) = normal_app("界e\u{301} rest\n");
    app.cursor_col = "界e\u{301} ".len();
    keys(&mut app, "cB");
    assert_eq!(text(&app), "rest\n");
    assert!(app.status_line(80).0.contains("Insert"));
}

// traceability: untraced - MOD3-02/03/05 R1255 inclusive WORD-end change preserves graphemes and line terminators (EX-663).
// mutant: MOD3-M2 omits the final grapheme for E; both cE result assertions go RED.
#[test]
fn modal_operator_bigword_change_end_is_inclusive() {
    let (mut app, _dir) = normal_app("foo.bar baz\n");
    keys(&mut app, "cE");
    assert_eq!(text(&app), " baz\n");
    assert!(app.status_line(80).0.contains("Insert"));

    let (mut app, _dir) = normal_app("界e\u{301} rest\n");
    keys(&mut app, "cE");
    assert_eq!(text(&app), " rest\n");
    assert!(app.status_line(80).0.contains("Insert"));

    let (mut app, _dir) = normal_app("foo.bar baz\n");
    app.cursor_col = 7;
    keys(&mut app, "2cE");
    assert_eq!(text(&app), "foo.bar\n");
    assert!(app.status_line(80).0.contains("Insert"));
}

// traceability: untraced - MOD3-03 R1255 counted E crosses WORDs, preserves Unicode graphemes, and clamps to the current line (EX-663).
#[test]
fn modal_operator_bigword_counted_end_crosses_words_and_clamps() {
    let (mut app, _dir) = normal_app("foo.bar baz qux\nnext\n");
    let revision = app.editor_state.document.revision();
    let history_len = app.editor_state.document.history().applied().len();
    keys(&mut app, "2dE");
    assert_eq!(text(&app), " qux\nnext\n");
    assert_eq!(
        app.editor_state.document.revision().get(),
        revision.get() + 1
    );
    assert_eq!(
        app.editor_state.document.history().applied().len(),
        history_len + 1
    );
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "foo.bar baz qux\nnext\n");

    let (mut app, _dir) = normal_app("foo.bar baz qux\nnext\n");
    keys(&mut app, "2cE");
    assert_eq!(text(&app), " qux\nnext\n");
    assert!(app.status_line(80).0.contains("Insert"));

    let (mut app, _dir) = normal_app("界文 e\u{301} x\nnext\n");
    keys(&mut app, "2dE");
    assert_eq!(text(&app), " x\nnext\n");

    let (mut app, _dir) = normal_app("foo.bar baz\nnext\n");
    keys(&mut app, "99dE");
    assert_eq!(text(&app), "\nnext\n");
}

// traceability: untraced - MOD3-04 R1255 stationary dE/cE preserve bytes, revision, history and mode at WORD ends (EX-663).
#[test]
fn modal_operator_bigword_stationary_end_preserves_state() {
    for (source, col) in [("foo.bar baz\n", 6), ("x y\n", 0)] {
        for operator in ["dE", "cE"] {
            let (mut app, _dir) = normal_app(source);
            app.cursor_col = col;
            let before = (
                app.document_bytes(),
                app.editor_state.document.revision(),
                app.editor_state.document.history().clone(),
            );
            keys(&mut app, operator);
            assert_eq!(
                (
                    app.document_bytes(),
                    app.editor_state.document.revision(),
                    app.editor_state.document.history().clone(),
                ),
                before,
                "{operator} at {source:?} column {col} must be stationary"
            );
            assert!(app.status_line(80).0.contains("Normal"));
        }
    }
}

// traceability: untraced - MOD3-04 R1255 read-only and stationary WORD operators preserve document and history (EX-663).
// mutant: MOD3-M3 removes modal_delete's read-only guard; the dW state snapshot assertion goes RED.
#[test]
fn modal_operator_bigword_denial_and_stationary_motion_do_not_mutate() {
    let (mut app, _dir) = normal_app("foo.bar baz\n");
    app.readonly = true;
    let before = (
        app.document_bytes(),
        app.editor_state.document.revision(),
        app.editor_state.document.history().clone(),
    );
    keys(&mut app, "dW");
    assert_eq!(
        (
            app.document_bytes(),
            app.editor_state.document.revision(),
            app.editor_state.document.history().clone(),
        ),
        before
    );

    let (mut app, _dir) = normal_app("foo.bar baz\n");
    let before = (
        app.document_bytes(),
        app.editor_state.document.revision(),
        app.editor_state.document.history().clone(),
    );
    keys(&mut app, "dB");
    assert_eq!(
        (
            app.document_bytes(),
            app.editor_state.document.revision(),
            app.editor_state.document.history().clone(),
        ),
        before
    );
    assert!(app.status_line(80).0.contains("Normal"));
}
