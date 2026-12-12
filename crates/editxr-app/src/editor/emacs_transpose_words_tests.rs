//! R1066-668-ETW: Alt+T transposes words on the current line in the Emacs profile.

use super::super::tests::create_test_app;
use super::super::EditorApp;

fn text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).expect("UTF-8 fixture")
}

fn revision(app: &EditorApp) -> u64 {
    app.editor_state.document.revision().get()
}

fn emacs_app(source: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(source);
    let _ = app.render_frame(80, 24);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("ctrl+p");
    app.command_palette.set_query("Toggle Emacs-style subset");
    let command = app
        .command_palette
        .selected_command()
        .expect("palette action exists");
    assert_eq!(command.id.as_str(), "edit.toggle_emacs_subset");
    app.handle_key("enter");
    assert!(app.status_line(120).0.contains("Emacs subset"));
    (app, dir)
}

fn caret_at(app: &mut EditorApp, row: usize, col: usize) {
    app.cursor_row = row;
    app.cursor_col = col;
}

// traceability: untraced - R1066-668-ETW-01/02 slice requirements have no authorized manifest row (EX-668).
#[test]
fn r1066_668_etw_01_02_alt_t_swaps_words_keeps_separator() {
    let (mut app, _dir) = emacs_app("one, two three\nnext\n");
    caret_at(&mut app, 0, 4);
    app.handle_key("alt+t");
    assert_eq!(text(&app), "two, one three\nnext\n");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 8));
    assert_eq!(revision(&app), 1);
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "one, two three\nnext\n");
}

// traceability: untraced - R1066-668-ETW-01 slice requirements have no authorized manifest row (EX-668).
#[test]
fn r1066_668_etw_01_alt_t_inside_word_uses_that_word() {
    let (mut app, _dir) = emacs_app("alpha beta");
    caret_at(&mut app, 0, 8);
    app.handle_key("alt+t");
    assert_eq!(text(&app), "beta alpha");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 10));

    let (mut unicode, _dir) = emacs_app("café 東京\nunchanged\n");
    caret_at(&mut unicode, 0, 3);
    unicode.handle_key("alt+t");
    assert_eq!(text(&unicode), "東京 café\nunchanged\n");
    assert_eq!((unicode.cursor_row, unicode.cursor_col), (0, 12));

    let (mut later_line, _dir) = emacs_app("prefix words\nalpha beta");
    caret_at(&mut later_line, 1, 2);
    later_line.handle_key("alt+t");
    assert_eq!(text(&later_line), "prefix words\nbeta alpha");
    assert_eq!((later_line.cursor_row, later_line.cursor_col), (1, 10));
}

// traceability: untraced - R1066-668-ETW-03 slice requirements have no authorized manifest row (EX-668).
#[test]
fn r1066_668_etw_03_alt_t_refused_without_two_words_or_readonly() {
    let (mut solo, _dir) = emacs_app("solo\nword\n");
    caret_at(&mut solo, 0, 2);
    solo.handle_key("alt+t");
    assert_eq!((text(&solo), revision(&solo)), ("solo\nword\n".into(), 0));
    assert_eq!(solo.notification.as_deref(), Some("Nothing to transpose"));

    let (mut readonly, _dir) = emacs_app("a b");
    caret_at(&mut readonly, 0, 1);
    readonly.readonly = true;
    readonly.handle_key("alt+t");
    assert_eq!((text(&readonly), revision(&readonly)), ("a b".into(), 0));
    assert!(readonly
        .notification
        .as_deref()
        .is_some_and(|n| n.starts_with("Cannot edit")));

    let (mut selected, _dir) = emacs_app("one two");
    selected.handle_key("ctrl+space");
    selected.handle_key("alt+f");
    let selection = selected
        .selection_range()
        .expect("Emacs mark selects the word");
    selected.handle_key("alt+t");
    assert_eq!(text(&selected), "one two");
    assert_eq!(revision(&selected), 0);
    assert_eq!(selected.selection_range(), Some(selection));
}
