//! R1232-668: Emacs Ctrl+L recenters without modifying the document.

use super::tests::create_test_app;
use super::*;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_terminal::decode_event;

fn emacs_app(text: &str, width: u16, height: u16) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(text);
    let _ = app.render_frame(width, height);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("ctrl+p");
    app.command_palette.set_query("Toggle Emacs-style subset");
    assert_eq!(
        app.command_palette.selected_command().unwrap().id.as_str(),
        "edit.toggle_emacs_subset"
    );
    app.handle_key("enter");
    assert!(app.emacs.enabled);
    (app, dir)
}

fn decoded(kind: KeyEventKind) -> Option<InputEvent> {
    decode_event(&Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('l'),
        KeyModifiers::CONTROL,
        kind,
    )))
}

// traceability: untraced - R1232-668-CENTER post-v1 viewport centering has no authorized manifest row (EX-668).
// mutant: remove Ctrl+L dispatch or align the caret at the top instead of the middle.
#[test]
fn r1232_ctrl_l_centers_and_preserves_document_caret_and_mark() {
    let text = "line\n".repeat(30);
    for (height, middle) in [(6, 2), (7, 3)] {
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            let (mut app, _dir) = emacs_app(&text, 80, height);
            app.cursor_row = 12;
            app.cursor_col = 2;
            app.handle_key("ctrl+space");
            app.cursor_row = 14;
            let before = (
                app.document_bytes(),
                app.editor_state.document.revision().get(),
                app.cursor_row,
                app.cursor_col,
                app.selection_anchor_row,
                app.selection_anchor_col,
                app.selection_range(),
            );
            let Some(InputEvent::Key(key)) = decoded(kind) else {
                panic!("Ctrl+L must decode")
            };
            assert_eq!(key, "ctrl+l");
            app.handle_key(&key);
            let _ = app.render_frame(80, height);
            assert_eq!(app.scroll_offset, 14 - middle);
            assert_eq!(
                (
                    app.document_bytes(),
                    app.editor_state.document.revision().get(),
                    app.cursor_row,
                    app.cursor_col,
                    app.selection_anchor_row,
                    app.selection_anchor_col,
                    app.selection_range()
                ),
                before
            );
        }
    }
}

// traceability: untraced - R1232-668-CENTER post-v1 wrapped viewport centering has no authorized manifest row (EX-668).
// mutant: use the logical source row instead of the wrapped visual row.
#[test]
fn r1232_ctrl_l_centers_wrapped_visual_row_and_clamps_at_start() {
    let text = format!(
        "{}\n{}\n{}\n",
        "alpha ".repeat(25),
        "beta ".repeat(25),
        "gamma ".repeat(25)
    );
    let (mut app, _dir) = emacs_app(&text, 20, 7);
    app.set_soft_wrap(true);
    let _ = app.render_frame(20, 7);
    app.cursor_row = 1;
    app.cursor_col = 40;
    let (visual, _) = app
        .source_to_visual_point(1, 40, 20, 7)
        .expect("visual caret");
    assert!(visual > 3);
    app.handle_key("ctrl+l");
    let _ = app.render_frame(20, 7);
    assert_eq!(app.scroll_offset, visual - 3);
    app.cursor_row = 0;
    app.cursor_col = 0;
    app.handle_key("ctrl+l");
    let _ = app.render_frame(20, 7);
    assert_eq!(app.scroll_offset, 0);
    assert!(decoded(KeyEventKind::Release).is_none());
}

// traceability: untraced - R1232-668-CENTER post-v1 viewport routing has no authorized manifest row (EX-668).
// mutant: dispatch Ctrl+L when the text area is empty or while Emacs is disabled.
#[test]
fn r1232_ctrl_l_zero_text_height_and_disabled_profile_keep_scroll() {
    let text = "row\n".repeat(30);
    let (mut app, _dir) = emacs_app(&text, 80, 7);
    app.cursor_row = 14;
    app.scroll_offset = 3;
    app.viewport = (80, 1);
    app.handle_key("ctrl+l");
    assert_eq!(app.scroll_offset, 3);
    app.viewport = (80, 7);
    app.emacs_reset();
    assert!(!app.emacs.enabled);
    app.handle_key("ctrl+l");
    assert_eq!(app.scroll_offset, 3);
}

// traceability: untraced - R1232-668-CENTER post-v1 viewport navigation has no authorized manifest row (EX-668).
// mutant: keep automatic caret following disabled after recentering.
#[test]
fn r1232_ctrl_l_caret_follow_resumes_on_later_navigation() {
    let text = "row\n".repeat(30);
    let (mut app, _dir) = emacs_app(&text, 80, 7);
    app.cursor_row = 14;
    app.user_scrolled = true;
    app.handle_key("ctrl+l");
    assert!(!app.user_scrolled);
    let _ = app.render_frame(80, 7);
    assert_eq!(app.scroll_offset, 11);
    for _ in 0..8 {
        app.handle_key("down");
    }
    let _ = app.render_frame(80, 7);
    assert!(app.cursor_row >= app.scroll_offset);
    assert!(app.cursor_row < app.scroll_offset + 6);
}

// traceability: untraced - R1232-668-CENTER post-v1 input-owner precedence has no authorized manifest row (EX-668).
// mutant: let Ctrl+L reach recenter while an Emacs search or command palette owns input.
#[test]
fn r1232_ctrl_l_respects_search_and_palette_input_owners() {
    let text = "row\n".repeat(30);
    let (mut app, _dir) = emacs_app(&text, 80, 7);
    app.cursor_row = 14;
    app.scroll_offset = 2;
    app.handle_key("alt+s");
    assert!(app.emacs_search_prompt().is_some());
    app.handle_key("ctrl+l");
    assert_eq!(app.scroll_offset, 2);
    assert!(app.emacs_search_prompt().is_some());
    app.handle_key("esc");
    app.scroll_offset = 2;
    app.handle_key("ctrl+p");
    assert!(app.command_palette.is_open());
    app.handle_key("ctrl+l");
    assert_eq!(app.scroll_offset, 2);
    assert!(app.command_palette.is_open());
}
