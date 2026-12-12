//! R1069-668-EAV-01..03: Alt+V moves up one visible viewport page in the Emacs profile.

use super::super::tests::create_test_app;
use super::super::EditorApp;

fn text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).expect("UTF-8 fixture")
}

fn revision(app: &EditorApp) -> u64 {
    app.editor_state.document.revision().get()
}

fn emacs_app(source: &str, height: u16) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(source);
    let _ = app.render_frame(80, height);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    assert!(app.raw_view);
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

// traceability: untraced - R1069-668-EAV-01 post-v1 Emacs Alt+V page-up motion has no authorized manifest row (EX-668).
// mutant: stepping by 1 line instead of max(viewport_height - 1, 1), clearing self.emacs.mark / selection, resetting self.goal_screen_col, or mutating document state fails r1069_668_eav_01_alt_v_moves_one_viewport_page_and_preserves_mark.
#[test]
fn r1069_668_eav_01_alt_v_moves_one_viewport_page_and_preserves_mark() {
    let doc = concat!(
        "row00_0123456789\n",
        "row01_0123456789\n",
        "row02_0123456789\n",
        "row03_0123456789\n",
        "row04_0123456789\n",
        "漢\n",
        "row06_0123456789\n",
        "row07_0123456789\n",
        "row08_0123456789\n",
        "row09_0123456789\n",
    );
    // viewport height = 5 => page step = max(5 - 1, 1) = 4 logical rows.
    let (mut app, _dir) = emacs_app(doc, 5);
    app.cursor_row = 9;
    app.cursor_col = 6;
    app.handle_key("ctrl+space");
    let anchor = app.offset_for(9, 6);

    // First Alt+V: row 9 -> row 5 ("漢", display width 2 < goal 6), col clamps to "漢".len(), goal_screen_col stays Some(6).
    app.handle_key("alt+v");
    assert_eq!((app.cursor_row, app.cursor_col), (5, "漢".len()));
    assert_eq!(app.goal_screen_col, Some(6));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(9), Some(6))
    );
    assert_eq!(
        app.selection_range(),
        Some((app.offset_for(5, "漢".len()), anchor))
    );

    // Second Alt+V: row 5 -> row 1 ("row01_0123456789"), desired column 6 is restored and mark remains active.
    app.handle_key("alt+v");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 6));
    assert_eq!(app.goal_screen_col, Some(6));
    assert_eq!(app.selection_range(), Some((app.offset_for(1, 6), anchor)));
    assert_eq!(app.caret_focus, Some(1));
    assert_eq!(text(&app), doc);
    assert_eq!(revision(&app), 0);
    assert!(app.editor_state.document.history().applied().is_empty());
}

// traceability: untraced - R1069-668-EAV-02 R1069-668-EAV-03 post-v1 Emacs Alt+V clamp, short-viewport boundary, and disabled/search routes have no authorized manifest row (EX-668).
// mutant: failing to clamp at row 0, using viewport_height instead of max(viewport_height - 1, 1), or intercepting alt+v while search owns input or Emacs is disabled fails r1069_668_eav_02_clamps_and_preserves_disabled_or_search_routes.
#[test]
fn r1069_668_eav_02_clamps_and_preserves_disabled_or_search_routes() {
    let doc = "line00_abcdef\nline01_abcdef\nline02_abcdef\nline03_abcdef\nline04_abcdef\n";
    // viewport height = 5 => page step = 4; starting at row 2 (< 4) clamps to row 0 while preserving column 5.
    let (mut app, _dir) = emacs_app(doc, 5);
    app.cursor_row = 2;
    app.cursor_col = 5;
    app.handle_key("alt+v");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 5));
    assert_eq!(app.goal_screen_col, Some(5));

    // At row 0 without an active mark, Alt+V stays clamped at row 0 and clears any unmarked selection.
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(2);
    assert!(app.selection_range().is_some());
    app.handle_key("alt+v");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 5));
    assert_eq!(app.selection_range(), None);

    // Short viewport boundaries: height 1 and height 2 both step by max(h - 1, 1) = 1; height 3 steps by 2.
    app.viewport = (80, 1);
    app.cursor_row = 4;
    app.cursor_col = 3;
    app.goal_screen_col = None;
    app.handle_key("alt+v");
    assert_eq!((app.cursor_row, app.cursor_col), (3, 3));

    app.viewport = (80, 2);
    app.handle_key("alt+v");
    assert_eq!((app.cursor_row, app.cursor_col), (2, 3));

    app.viewport = (80, 3);
    app.handle_key("alt+v");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 3));

    // While incremental search owns input, Alt+V keeps the search route without paging the caret.
    app.viewport = (80, 5);
    app.cursor_row = 0;
    app.cursor_col = 0;
    app.handle_key("alt+s");
    for ch in ["l", "i", "n", "e", "0", "4"] {
        app.handle_key(ch);
    }
    assert_eq!(app.cursor_row, 4);
    assert!(app.emacs_search_prompt().is_some());
    app.handle_key("alt+v");
    assert_eq!(app.cursor_row, 4);
    assert!(app
        .emacs_search_prompt()
        .is_some_and(|lines| lines[0].ends_with("line04")));
    app.handle_key("enter");

    // When the Emacs profile is disabled, Alt+V keeps its existing route and does not move the caret.
    app.emacs_toggle();
    assert!(!app.emacs.enabled);
    app.cursor_row = 4;
    app.cursor_col = 2;
    app.handle_key("alt+v");
    assert_eq!((app.cursor_row, app.cursor_col), (4, 2));

    assert_eq!(text(&app), doc);
    assert_eq!(revision(&app), 0);
    assert!(app.editor_state.document.history().applied().is_empty());
}
