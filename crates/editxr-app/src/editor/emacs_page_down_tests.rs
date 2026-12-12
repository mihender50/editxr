//! R1070-668-EPDV-01..03: Alt+Shift+V moves down one visible viewport page in the Emacs profile.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_terminal::decode_event;

use super::super::tests::create_test_app;
use super::super::EditorApp;

fn decoded_key(code: KeyCode, modifiers: KeyModifiers) -> String {
    match decode_event(&Event::Key(KeyEvent::new(code, modifiers))) {
        Some(InputEvent::Key(key)) => key,
        other => panic!("expected decoded Key event, got {other:?}"),
    }
}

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

// traceability: untraced - R1070-668-EPDV-01 R1070-668-EPDV-02 post-v1 Emacs Alt+Shift+V page-down motion has no authorized manifest row (EX-668).
// mutant: dropping "alt+shift+V" or "alt+V", shadowing plain "alt+v" page-up, stepping by 1 line instead of max(viewport_height - 1, 1), clearing self.emacs.mark / selection, resetting self.goal_screen_col, or mutating document state fails r1070_668_epdv_01_02_alt_shift_v_moves_down_one_viewport_page_preserving_column_and_mark.
#[test]
fn r1070_668_epdv_01_02_alt_shift_v_moves_down_one_viewport_page_preserving_column_and_mark() {
    let csi_u_upper = decoded_key(KeyCode::Char('V'), KeyModifiers::ALT | KeyModifiers::SHIFT);
    assert_eq!(csi_u_upper, "alt+shift+V");
    let legacy_upper = decoded_key(KeyCode::Char('V'), KeyModifiers::ALT);
    assert_eq!(legacy_upper, "alt+V");
    let csi_u_lower = decoded_key(KeyCode::Char('v'), KeyModifiers::ALT | KeyModifiers::SHIFT);
    assert_eq!(csi_u_lower, "alt+shift+v");
    let plain_alt_v = decoded_key(KeyCode::Char('v'), KeyModifiers::ALT);
    assert_eq!(plain_alt_v, "alt+v");

    let doc = concat!(
        "row00_0123456789\n",
        "row01_0123456789\n",
        "row02_0123456789\n",
        "row03_0123456789\n",
        "漢\n",
        "row05_0123456789\n",
        "row06_0123456789\n",
        "row07_0123456789\n",
        "row08_0123456789\n",
        "row09_0123456789\n",
    );
    // viewport height = 5 => page step = max(5 - 1, 1) = 4 logical rows.
    let (mut app, _dir) = emacs_app(doc, 5);
    app.cursor_row = 0;
    app.cursor_col = 6;
    app.handle_key("ctrl+space");
    let anchor = app.offset_for(0, 6);

    // First Alt+Shift+V (CSI-u/Kitty "alt+shift+V"): row 0 -> row 4 ("漢", display width 2 < goal 6), col clamps to "漢".len(), goal_screen_col stays Some(6).
    app.handle_key(&csi_u_upper);
    assert_eq!((app.cursor_row, app.cursor_col), (4, "漢".len()));
    assert_eq!(app.goal_screen_col, Some(6));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(6))
    );
    assert_eq!(
        app.selection_range(),
        Some((anchor, app.offset_for(4, "漢".len())))
    );

    // Second Alt+Shift+V (legacy "alt+V"): row 4 -> row 8 ("row08_0123456789"), desired column 6 is restored and mark remains active.
    app.handle_key(&legacy_upper);
    assert_eq!((app.cursor_row, app.cursor_col), (8, 6));
    assert_eq!(app.goal_screen_col, Some(6));
    assert_eq!(app.selection_range(), Some((anchor, app.offset_for(8, 6))));
    assert_eq!(app.caret_focus, Some(8));

    // Plain Alt+v ("alt+v", #879) is not shadowed: row 8 -> row 4 ("漢") via page-up, then "alt+shift+v" moves back down to (8, 6).
    app.handle_key(&plain_alt_v);
    assert_eq!((app.cursor_row, app.cursor_col), (4, "漢".len()));
    app.handle_key(&csi_u_lower);
    assert_eq!((app.cursor_row, app.cursor_col), (8, 6));
    assert_eq!(app.selection_range(), Some((anchor, app.offset_for(8, 6))));

    assert_eq!(text(&app), doc);
    assert_eq!(revision(&app), 0);
    assert!(app.editor_state.document.history().applied().is_empty());
}

// traceability: untraced - R1070-668-EPDV-01 R1070-668-EPDV-02 post-v1 Emacs Alt+Shift+V final-row clamp and short-viewport boundary have no authorized manifest row (EX-668).
// mutant: failing to clamp at line_count() - 1, stepping by 1 line or viewport_height instead of max(viewport_height - 1, 1), or keeping an unmarked selection fails r1070_668_epdv_01_02_clamps_at_final_row_and_handles_short_viewports.
#[test]
fn r1070_668_epdv_01_02_clamps_at_final_row_and_handles_short_viewports() {
    let csi_u_upper = decoded_key(KeyCode::Char('V'), KeyModifiers::ALT | KeyModifiers::SHIFT);
    let legacy_upper = decoded_key(KeyCode::Char('V'), KeyModifiers::ALT);
    let csi_u_lower = decoded_key(KeyCode::Char('v'), KeyModifiers::ALT | KeyModifiers::SHIFT);

    let doc = "line00_abcdef\nline01_abcdef\nline02_abcdef\nline03_abcdef\nline04_abcdef";
    // viewport height = 5 => page step = 4; starting at row 2 (2 + 4 > 4) clamps to final row 4 while preserving column 5.
    let (mut app, _dir) = emacs_app(doc, 5);
    app.cursor_row = 2;
    app.cursor_col = 5;
    app.handle_key(&csi_u_upper);
    assert_eq!((app.cursor_row, app.cursor_col), (4, 5));
    assert_eq!(app.goal_screen_col, Some(5));

    // At final row 4 without an active mark, Alt+Shift+V stays clamped at row 4 and clears any unmarked selection.
    app.selection_anchor_row = Some(4);
    app.selection_anchor_col = Some(2);
    assert!(app.selection_range().is_some());
    app.handle_key(&legacy_upper);
    assert_eq!((app.cursor_row, app.cursor_col), (4, 5));
    assert_eq!(app.selection_range(), None);

    // Short viewport boundaries: height 1 and height 2 both step by max(h - 1, 1) = 1; height 3 steps by 2.
    app.viewport = (80, 1);
    app.cursor_row = 0;
    app.cursor_col = 3;
    app.goal_screen_col = None;
    app.handle_key(&csi_u_upper);
    assert_eq!((app.cursor_row, app.cursor_col), (1, 3));

    app.viewport = (80, 2);
    app.handle_key(&legacy_upper);
    assert_eq!((app.cursor_row, app.cursor_col), (2, 3));

    app.viewport = (80, 3);
    app.handle_key(&csi_u_lower);
    assert_eq!((app.cursor_row, app.cursor_col), (4, 3));

    assert_eq!(text(&app), doc);
    assert_eq!(revision(&app), 0);
    assert!(app.editor_state.document.history().applied().is_empty());
}

// traceability: untraced - R1070-668-EPDV-03 post-v1 Emacs Alt+Shift+V disabled, search, paste, and configured-binding guards have no authorized manifest row (EX-668).
// mutant: stealing search input on alt+shift+v/V or alt+V, intercepting ctrl+v paste, ignoring configured keybindings on alt+shift+v across any decoded spelling, or running when Emacs is disabled fails r1070_668_epdv_03_disabled_search_paste_and_configured_bindings_do_not_page_down.
#[test]
fn r1070_668_epdv_03_disabled_search_paste_and_configured_bindings_do_not_page_down() {
    let csi_u_upper = decoded_key(KeyCode::Char('V'), KeyModifiers::ALT | KeyModifiers::SHIFT);
    let legacy_upper = decoded_key(KeyCode::Char('V'), KeyModifiers::ALT);
    let csi_u_lower = decoded_key(KeyCode::Char('v'), KeyModifiers::ALT | KeyModifiers::SHIFT);
    let all_spellings = [
        csi_u_upper.as_str(),
        legacy_upper.as_str(),
        csi_u_lower.as_str(),
    ];

    let doc = "line00_abcdef\nline01_abcdef\nline02_abcdef\nline03_abcdef\nline04_abcdef";
    let (mut app, _dir) = emacs_app(doc, 5);

    // Precondition: active Emacs outside search and without custom bindings pages down on every decoded Alt+Shift+V spelling.
    for key in all_spellings {
        app.cursor_row = 0;
        app.cursor_col = 2;
        app.handle_key(key);
        assert_eq!(
            (app.cursor_row, app.cursor_col),
            (4, 2),
            "expected page-down on decoded key {key:?}"
        );
    }

    // 1. While incremental search owns input, every decoded Alt+Shift+V spelling keeps the search route without paging the caret.
    app.cursor_row = 0;
    app.cursor_col = 0;
    app.handle_key("alt+s");
    for ch in ["l", "i", "n", "e", "0", "1"] {
        app.handle_key(ch);
    }
    assert_eq!(app.cursor_row, 1);
    assert!(app.emacs_search_prompt().is_some());
    for key in all_spellings {
        app.handle_key(key);
        assert_eq!(app.cursor_row, 1);
        assert!(app
            .emacs_search_prompt()
            .is_some_and(|lines| lines[0].ends_with("line01")));
    }
    app.handle_key("enter");

    // 2. Ctrl+V remains reserved for paste and is never claimed by Emacs page-down.
    app.cursor_row = 0;
    app.cursor_col = 2;
    assert!(!app.emacs_key("ctrl+v"));
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));

    // 3. When Emacs mode is disabled, none of the decoded Alt+Shift+V spellings run page motion.
    app.emacs_toggle();
    assert!(!app.emacs.enabled);
    for key in all_spellings {
        app.cursor_row = 0;
        app.cursor_col = 2;
        app.handle_key(key);
        assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    }

    // 4. Configured bindings on Alt+Shift+V take precedence across every decoded spelling, while a custom binding on plain "alt+v" does not suppress Alt+Shift+V.
    app.emacs_toggle();
    assert!(app.emacs.enabled);
    app.config
        .set_keybinding("alt+v", "file.save")
        .expect("valid alt+v custom binding");
    for key in all_spellings {
        app.cursor_row = 0;
        app.cursor_col = 2;
        assert!(
            app.emacs_key(key),
            "custom alt+v binding must not suppress emacs_key({key:?})"
        );
        assert_eq!((app.cursor_row, app.cursor_col), (4, 2));
    }
    app.cursor_row = 0;
    app.cursor_col = 2;
    app.config
        .set_keybinding("alt+shift+v", "palette.open")
        .expect("valid custom binding");
    for key in all_spellings {
        assert!(
            !app.emacs_key(key),
            "configured alt+shift+v binding must suppress emacs_key({key:?})"
        );
        assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    }
    app.handle_key(&csi_u_lower);
    assert!(app.command_palette.is_open());
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    app.handle_key("esc");

    assert_eq!(text(&app), doc);
    assert_eq!(revision(&app), 0);
    assert!(app.editor_state.document.history().applied().is_empty());
}
