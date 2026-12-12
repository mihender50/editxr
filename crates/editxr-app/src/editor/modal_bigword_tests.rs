//! Post-v1 #663 capital word-motion controls; no existing F-id mapping is claimed.
use super::super::tests::create_test_app;
use super::super::*;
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

fn assert_d_w_deletes_one_word(app: &mut EditorApp, expected: &str, revision: u64, history: usize) {
    app.handle_key("d");
    app.handle_key("W");
    assert_eq!(text(app), expected);
    assert_eq!(app.editor_state.document.revision().get(), revision + 1);
    assert_eq!(
        app.editor_state.document.history().applied().len(),
        history + 1
    );
}

// traceability: untraced - R1067-663-01..04 capital word motions, post-v1 without an authorized manifest row (EX-663).
#[test]
fn r1067_663_bigword_01_04_capital_word_motions_step_over_punctuation() {
    let source = "foo.bar baz-qux end";
    let (mut app, _dir) = normal_app(source);
    let revision = app.editor_state.document.revision();
    let history = app.editor_state.document.history().applied().len();

    app.cursor_col = 0;
    app.handle_key("B");
    assert_eq!(app.cursor_col, 0, "B clamps at column 0");
    app.cursor_col = 0;
    app.handle_key("w");
    assert_eq!(
        app.cursor_col, 3,
        "lowercase w keeps punctuation-aware behavior"
    );
    app.cursor_col = 0;
    app.handle_key("W");
    assert_eq!(app.cursor_col, 8);
    app.cursor_col = 4;
    app.handle_key("W");
    assert_eq!(
        app.cursor_col, 8,
        "W skips the containing non-whitespace run"
    );
    app.cursor_col = 10;
    app.handle_key("B");
    assert_eq!(
        app.cursor_col, 8,
        "B stays at a word's start when inside it"
    );
    app.cursor_col = 8;
    app.handle_key("B");
    assert_eq!(
        app.cursor_col, 0,
        "B at a word start selects the previous word"
    );
    // Keep the specified Gherkin path explicit as the canonical boundary case.
    app.cursor_col = 0;
    app.handle_key("W");
    assert_eq!(app.cursor_col, 8);
    app.handle_key("W");
    assert_eq!(app.cursor_col, 16);
    app.handle_key("B");
    assert_eq!(
        app.cursor_col, 8,
        "B at a word start selects the previous word"
    );

    app.cursor_col = 0;
    app.handle_key("E");
    assert_eq!(app.cursor_col, 6, "E selects the final grapheme of foo.bar");
    app.cursor_col = 16;
    app.handle_key("E");
    assert_eq!(app.cursor_col, 18);
    app.cursor_col = 7;
    app.handle_key("E");
    assert_eq!(app.cursor_col, 14, "E skips whitespace to the next word");
    app.cursor_col = 6;
    app.handle_key("E");
    assert_eq!(
        app.cursor_col, 6,
        "E remains on the current word's last grapheme"
    );
    app.cursor_col = source.len();
    app.handle_key("W");
    assert_eq!(app.cursor_col, source.len(), "W clamps at line end");

    app.cursor_col = 0;
    app.handle_key("v");
    app.handle_key("W");
    assert_eq!(app.cursor_col, 8);
    assert_eq!(app.selection_anchor_col, Some(0));
    assert_eq!(app.selection_anchor_row, Some(0));
    assert_eq!(app.editor_state.document.revision(), revision);
    assert_eq!(app.editor_state.document.history().applied().len(), history);
    assert_eq!(text(&app), source);

    let unicode_source = "界e\u{301} rest";
    let (mut unicode_app, _unicode_dir) = normal_app(unicode_source);
    unicode_app.cursor_col = 0;
    unicode_app.handle_key("E");
    assert_eq!(unicode_app.cursor_col, "界".len());
    unicode_app.cursor_col = 0;
    unicode_app.handle_key("W");
    assert_eq!(unicode_app.cursor_col, "界e\u{301} ".len());
    unicode_app.handle_key("B");
    assert_eq!(unicode_app.cursor_col, 0);
    assert_eq!(text(&unicode_app), unicode_source);

    app.handle_key("esc");
    app.cursor_col = 0;
    app.handle_key("2");
    app.handle_key("W");
    assert_eq!(
        app.cursor_col, 0,
        "counts remain unsupported for capital motions"
    );
    app.handle_key("esc");
    assert_d_w_deletes_one_word(&mut app, "baz-qux end", revision.get(), history);
}
