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

type Snapshot = (Vec<u8>, String, usize);

fn snapshot(app: &EditorApp) -> Snapshot {
    (
        app.document_bytes(),
        format!("{:?}", app.editor_state.document.revision()),
        app.editor_state.document.history().applied().len(),
    )
}

// traceability: untraced - MOD1-01 post-v1 issue #663 has no authorized F-id row.
// mutant: removing the `$` operator arm leaves the text unchanged and fails this assertion.
#[test]
fn d_dollar_deletes_to_the_end_of_the_line_in_one_undo_step() {
    let source = "alpha beta\nsecond\n";
    let (mut app, _dir) = create_test_app(source);
    enable_modal(&mut app);
    app.cursor_row = 0;
    app.cursor_col = 6;
    let before = snapshot(&app);

    keys(&mut app, "d$");

    assert_eq!(text(&app), "alpha \nsecond\n");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 6));
    assert_eq!(snapshot(&app).2, before.2 + 1);
    assert!(app.modal_editing.pending.is_none());
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), source);
}

// traceability: untraced - MOD1-02 post-v1 issue #663 has no authorized F-id row.
// mutant: omitting change-mode handling for `c$` fails the Insert-mode assertion.
#[test]
fn c_dollar_deletes_to_the_end_of_a_crlf_line_and_enters_insert() {
    let source = "one two\r\nthree";
    let (mut app, _dir) = create_test_app(source);
    enable_modal(&mut app);
    app.cursor_col = 4;

    keys(&mut app, "c$");

    assert_eq!(text(&app), "one \r\nthree");
    assert_eq!(app.modal_editing.mode, Mode::Insert);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 4));
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), source);
}

// traceability: untraced - MOD1-03 post-v1 issue #663 has no authorized F-id row.
// mutant: extending the range past the line content deletes a terminator and fails here.
#[test]
fn d_dollar_never_touches_the_terminator_or_another_line() {
    for (source, row, col, expected) in [
        ("abc\ndef\n", 0, 1, "a\ndef\n"),
        ("abc\r\ndef\r\n", 0, 1, "a\r\ndef\r\n"),
        ("abc\ndef", 1, 1, "abc\nd"),
        ("abc\ndef\n", 1, 0, "abc\n\n"),
        ("éclair\n", 0, "é".len(), "é\n"),
    ] {
        let (mut app, _dir) = create_test_app(source);
        enable_modal(&mut app);
        app.cursor_row = row;
        app.cursor_col = col;

        keys(&mut app, "d$");

        assert_eq!(text(&app), expected, "source {source:?}");
        assert_eq!(app.modal_editing.mode, Mode::Normal, "source {source:?}");
    }
}

// traceability: untraced - MOD1-03 post-v1 issue #663 has no authorized F-id row.
#[test]
fn c_dollar_on_an_unterminated_last_line_deletes_only_that_line_content() {
    let (mut app, _dir) = create_test_app("first\nlast word");
    enable_modal(&mut app);
    app.cursor_row = 1;
    app.cursor_col = 5;

    keys(&mut app, "c$");

    assert_eq!(text(&app), "first\nlast ");
    assert_eq!(app.modal_editing.mode, Mode::Insert);
}

// traceability: untraced - MOD1-04 post-v1 issue #663 has no authorized F-id row.
// mutant: committing an empty range for `d$` at the end of the line changes the revision.
#[test]
fn d_dollar_at_the_end_of_the_line_leaves_document_revision_and_history_unchanged() {
    for source in ["abc\n", "abc", "\n", ""] {
        let (mut app, _dir) = create_test_app(source);
        enable_modal(&mut app);
        app.cursor_col = source.trim_end_matches('\n').len();
        let before = snapshot(&app);

        keys(&mut app, "d$");

        assert_eq!(snapshot(&app), before, "source {source:?}");
        assert_eq!(app.modal_editing.mode, Mode::Normal, "source {source:?}");
    }
}

// traceability: untraced - MOD1-04 post-v1 issue #663 has no authorized F-id row.
// mutant: committing an empty range for `c$` at the end of the line changes the revision.
#[test]
fn c_dollar_at_the_end_of_the_line_enters_insert_without_mutating_the_document() {
    for source in ["abc\n", "abc", "\n", ""] {
        let (mut app, _dir) = create_test_app(source);
        enable_modal(&mut app);
        app.cursor_col = source.trim_end_matches('\n').len();
        let before = snapshot(&app);

        keys(&mut app, "c$");

        assert_eq!(snapshot(&app), before, "source {source:?}");
        assert_eq!(app.modal_editing.mode, Mode::Insert, "source {source:?}");
    }
}

// traceability: untraced - MOD1-04 post-v1 issue #663 has no authorized F-id row.
// mutant: letting `c$` enter Insert in a read-only document fails the mode assertion.
#[test]
fn readonly_d_dollar_and_c_dollar_refuse_without_mutation() {
    for seq in ["d$", "c$"] {
        let (mut app, _dir) = create_test_app("alpha beta\n");
        enable_modal(&mut app);
        app.readonly = true;
        app.cursor_col = 6;
        let before = snapshot(&app);

        keys(&mut app, seq);

        assert_eq!(snapshot(&app), before, "{seq}");
        assert_eq!(app.modal_editing.mode, Mode::Normal, "{seq}");
        assert_eq!(
            app.notification.as_deref(),
            Some("Cannot edit: document is read-only"),
            "{seq}"
        );
    }
}

// traceability: untraced - MOD1-05 post-v1 issue #663 has no authorized F-id row.
// mutant: accepting `$` after a count or `g` edits the text and fails here.
#[test]
fn dollar_after_a_count_or_g_keeps_the_refusal_without_editing() {
    for seq in ["2d$", "d2$", "2c$", "c2$", "dg$", "cg$", "d3$"] {
        let (mut app, _dir) = create_test_app("alpha beta\nsecond\n");
        enable_modal(&mut app);
        app.cursor_col = 6;
        let before = snapshot(&app);

        keys(&mut app, seq);

        assert_eq!(snapshot(&app), before, "{seq}");
        assert!(!app.status_line(80).0.contains("Insert"), "{seq}");
    }
}

// traceability: untraced - MOD1-05 post-v1 issue #663 has no authorized F-id row.
// Pins that `v$` is the ordinary motion and edits nothing; it does not reach the
// pending-operator arm, so it does not guard the Normal-mode check in that arm.
#[test]
fn dollar_in_visual_mode_never_runs_the_operator_motion() {
    let (mut app, _dir) = create_test_app("alpha beta\nsecond\n");
    enable_modal(&mut app);
    app.cursor_col = 6;
    let before = snapshot(&app);

    keys(&mut app, "v$");

    assert_eq!(snapshot(&app), before);
    assert_eq!(app.modal_editing.mode, Mode::Visual);
}

// traceability: untraced - MOD1-01/02 bare `D` and `C` keep their own behavior.
#[test]
fn bare_d_and_c_still_match_the_operator_forms() {
    for (operator, bare) in [("d$", "D"), ("c$", "C")] {
        let source = "alpha beta\r\nsecond";
        let (mut a, _da) = create_test_app(source);
        let (mut b, _db) = create_test_app(source);
        for app in [&mut a, &mut b] {
            enable_modal(app);
            app.cursor_col = 3;
        }

        keys(&mut a, operator);
        keys(&mut b, bare);

        assert_eq!(text(&a), text(&b), "{operator} vs {bare}");
        assert_eq!(a.modal_editing.mode, b.modal_editing.mode, "{operator}");
        assert_eq!(
            (a.cursor_row, a.cursor_col),
            (b.cursor_row, b.cursor_col),
            "{operator}"
        );
    }
}

// traceability: untraced - MOD1-01/02/03 hostile R2 P2-1: a CR that is not part of the final terminator is content.
// mutant: stripping every trailing CR and LF (the old endpoint) leaves the lone CR behind.
#[test]
fn d_dollar_and_c_dollar_delete_a_lone_cr_that_is_line_content() {
    for (source, operator, expected, mode) in [
        ("abc\r", "d$", "", Mode::Normal),
        ("abc\r\r\nnext", "d$", "\r\nnext", Mode::Normal),
        ("abc\r", "c$", "", Mode::Insert),
        ("abc\r\r\nnext", "c$", "\r\nnext", Mode::Insert),
        ("abc\r\nnext", "d$", "\r\nnext", Mode::Normal),
        ("a\rb\nnext", "d$", "\nnext", Mode::Normal),
    ] {
        let (mut app, _dir) = create_test_app(source);
        enable_modal(&mut app);
        app.cursor_row = 0;
        app.cursor_col = 0;

        keys(&mut app, operator);

        assert_eq!(text(&app), expected, "{operator} on {source:?}");
        assert_eq!(app.modal_editing.mode, mode, "{operator} on {source:?}");
        app.handle_key("ctrl+z");
        assert_eq!(text(&app), source, "undo {operator} on {source:?}");
    }
}

// traceability: untraced - MOD1-01/02 `d$` and `c$` keep matching `D` and `C` on a lone CR.
#[test]
fn bare_d_and_c_treat_a_lone_cr_as_content_like_the_operator_forms() {
    for (operator, bare) in [("d$", "D"), ("c$", "C")] {
        let source = "ab\rcd\r\r\nnext";
        let (mut a, _da) = create_test_app(source);
        let (mut b, _db) = create_test_app(source);
        for app in [&mut a, &mut b] {
            enable_modal(app);
            app.cursor_col = 1;
        }

        keys(&mut a, operator);
        keys(&mut b, bare);

        assert_eq!(text(&a), text(&b), "{operator} vs {bare}");
        assert_eq!(text(&a), "a\r\nnext", "{operator}");
        assert_eq!(a.modal_editing.mode, b.modal_editing.mode, "{operator}");
    }
}
