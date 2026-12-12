//! R1231: the decoded Ctrl+2 mark alias follows the existing mark behavior.

use super::tests::create_test_app;
use super::*;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_terminal::decode_event;

fn decoded_ctrl_2(kind: KeyEventKind) -> Option<String> {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('2'),
        KeyModifiers::CONTROL,
        kind,
    ));
    match decode_event(&event) {
        Some(InputEvent::Key(key)) => Some(key),
        _ => None,
    }
}

fn enable(app: &mut EditorApp) {
    let _ = app.render_frame(80, 24);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.emacs_toggle();
    assert!(app.emacs.enabled);
}

// traceability: untraced - R1231 post-v1 #668 mark alias, no protected manifest change.
// mutant: remove the ctrl+2 alias from the Emacs key match.
#[test]
fn r1231_mark_alias_matches_existing_toggle_and_motion() {
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let (mut alias, _alias_dir) = create_test_app("alpha beta\n");
        let (mut reference, _reference_dir) = create_test_app("alpha beta\n");
        enable(&mut alias);
        enable(&mut reference);
        let key = decoded_ctrl_2(kind).expect("Ctrl+2 press or repeat must decode");
        assert_eq!(key, "ctrl+2");
        let revision = alias.editor_state.document.revision();
        alias.handle_key(&key);
        reference.handle_key("ctrl+space");
        assert_eq!(
            (alias.selection_anchor_row, alias.selection_anchor_col),
            (
                reference.selection_anchor_row,
                reference.selection_anchor_col
            )
        );
        alias.handle_key("right");
        reference.handle_key("right");
        assert_eq!(alias.selection_range(), reference.selection_range());
        assert_eq!(alias.selection_range(), Some((0, 1)));
        alias.handle_key(&key);
        reference.handle_key("ctrl+space");
        assert_eq!(alias.selection_range(), reference.selection_range());
        assert_eq!(alias.selection_range(), None);
        alias.handle_key("right");
        reference.handle_key("right");
        assert_eq!(alias.selection_range(), None);
        assert_eq!(alias.selection_range(), reference.selection_range());
        assert_eq!(alias.document_bytes(), reference.document_bytes());
        assert_eq!(alias.editor_state.document.revision(), revision);
    }

    assert!(decoded_ctrl_2(KeyEventKind::Release).is_none());

    for (source, column, expected) in [("a\u{301}b", 1, 0), ("", 0, 0), ("abc", 3, 3)] {
        let (mut alias, _alias_dir) = create_test_app(source);
        let (mut reference, _reference_dir) = create_test_app(source);
        enable(&mut alias);
        enable(&mut reference);
        alias.cursor_col = column;
        reference.cursor_col = column;
        let revision = alias.editor_state.document.revision();
        alias.handle_key("ctrl+2");
        reference.handle_key("ctrl+space");
        assert_eq!(alias.cursor_col, expected);
        assert_eq!(alias.cursor_col, reference.cursor_col);
        assert_eq!(alias.selection_anchor_col, reference.selection_anchor_col);
        assert_eq!(alias.selection_anchor_col, Some(expected));
        assert_eq!(alias.document_bytes(), reference.document_bytes());
        assert_eq!(alias.editor_state.document.revision(), revision);
    }

    let (mut app, _dir) = create_test_app("abc\n");
    enable(&mut app);
    app.handle_key("ctrl+p");
    app.handle_key("ctrl+2");
    assert!(app.command_palette.is_open());
    assert_eq!(app.command_palette.query(), "");
    assert_eq!(app.selection_anchor_row, None);
    app.handle_key("esc");
    app.handle_key("alt+s");
    let notice = app.notification.clone();
    app.handle_key("ctrl+2");
    assert_eq!(app.notification, notice);
    assert_eq!(app.selection_anchor_row, None);
    app.handle_key("esc");
    app.emacs_toggle();
    app.handle_key("ctrl+2");
    assert_eq!(app.selection_anchor_row, None);
    assert_eq!(app.document_bytes(), b"abc\n");
    assert_eq!(app.editor_state.document.revision().get(), 0);

    let (mut switched, _switched_dir) = create_test_app("abc\n");
    enable(&mut switched);
    switched.toggle_modal_subset();
    switched.handle_key("ctrl+2");
    assert!(!switched.emacs.enabled);
    assert_eq!(switched.selection_anchor_row, None);
    assert_eq!(switched.document_bytes(), b"abc\n");
}
