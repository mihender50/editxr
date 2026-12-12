//! Find-owned Ctrl+N / Ctrl+P navigation (issue #253).
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::history::HistoryIntent;
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::EditorApp;

fn dispatch(app: &mut EditorApp, code: KeyCode, mods: KeyModifiers, kind: KeyEventKind) {
    let event = Event::Key(KeyEvent::new_with_kind(code, mods, kind));
    if let Some(InputEvent::Key(key)) = decode_event(&event) {
        app.handle_key(&key);
    }
}

fn assert_dirty_alias(letter: char, arrow: KeyCode) {
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        for query in ["fox", "missing", ""] {
            let (mut alias, _a) = create_test_app("fox first\nfox middle\nfox last\n");
            let (mut reference, _b) = create_test_app("fox first\nfox middle\nfox last\n");
            for app in [&mut alias, &mut reference] {
                app.handle_key("!");
                app.handle_key("?");
                app.apply_history(HistoryIntent::Undo);
                app.cursor_row = 1;
                app.cursor_col = 0;
                app.find_query = Some(query.to_owned());
                app.clipboard.set_internal_buffer("clipboard sentinel");
            }
            let bytes = alias.document_bytes();
            let revision = alias.editor_state.document.revision();
            let history = alias.editor_state.document.history().clone();
            assert!(!alias.editor_state.document.is_clean());
            assert!(!history.applied().is_empty());
            assert!(!history.redoable().is_empty());
            dispatch(
                &mut alias,
                KeyCode::Char(letter),
                KeyModifiers::CONTROL,
                kind,
            );
            dispatch(&mut reference, arrow, KeyModifiers::NONE, kind);
            assert_eq!(
                (alias.cursor_row, alias.cursor_col),
                (reference.cursor_row, reference.cursor_col),
                "{letter} {kind:?} {query:?}"
            );
            assert_eq!(alias.find_notice, reference.find_notice);
            assert_eq!(alias.find_query.as_deref(), Some(query));
            assert_eq!(alias.document_bytes(), bytes);
            assert_eq!(alias.editor_state.document.revision(), revision);
            assert_eq!(alias.editor_state.document.history(), &history);
            assert_eq!(
                alias.clipboard.internal_buffer(),
                Some("clipboard sentinel")
            );
        }
    }
}

// mutant: remove ctrl+n, remove ctrl+p, or swap their Find navigation aliases.
// traceability: untraced - FNAV-01..03 (#253) Find-owned post-v1 shortcuts compare with existing navigation, state and ownership routes outside features.yaml.
#[test]
fn r1225_find_ctrl_n_p_match_navigation_and_ownership() {
    for (letter, arrow) in [('n', KeyCode::Down), ('p', KeyCode::Up)] {
        assert_dirty_alias(letter, arrow);
        let (mut wrap, _wrap_dir) = create_test_app("fox first\nfox middle\nfox last\n");
        wrap.find_query = Some("fox".to_owned());
        wrap.cursor_row = if letter == 'n' { 2 } else { 0 };
        dispatch(
            &mut wrap,
            KeyCode::Char(letter),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
        );
        assert_eq!(wrap.cursor_row, if letter == 'n' { 0 } else { 2 });
        assert!(wrap.find_notice.as_deref().unwrap().contains("wrapped"));

        let (mut capped, _a) = create_test_app(&"a".repeat(10_001));
        let (mut capped_reference, _b) = create_test_app(&"a".repeat(10_001));
        capped.find_query = Some("a".to_owned());
        capped_reference.find_query = Some("a".to_owned());
        dispatch(
            &mut capped,
            KeyCode::Char(letter),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
        );
        dispatch(
            &mut capped_reference,
            arrow,
            KeyModifiers::NONE,
            KeyEventKind::Press,
        );
        assert_eq!(
            capped.current_byte_offset(),
            capped_reference.current_byte_offset()
        );
        assert_eq!(capped.find_notice, capped_reference.find_notice);

        let (mut release, _c) = create_test_app("fox\nfox\n");
        release.find_query = Some("fox".to_owned());
        dispatch(
            &mut release,
            KeyCode::Char(letter),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        );
        assert_eq!((release.cursor_row, release.cursor_col), (0, 0));
        assert_eq!(release.find_notice, None);

        let (mut closed, _d) = create_test_app("fox\nfox\n");
        assert!(!closed.try_find_key(&format!("ctrl+{letter}")));
        dispatch(
            &mut closed,
            KeyCode::Char(letter),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
        );
        assert!(closed.find_query.is_none());
        if letter == 'p' {
            assert!(closed.command_palette.is_open());
        }
        let (mut shield, _e) = create_test_app("fox\nfox\n");
        shield.find_query = Some("fox".to_owned());
        shield.open_command_palette();
        dispatch(
            &mut shield,
            KeyCode::Char(letter),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
        );
        assert!(shield.command_palette.is_open());
        assert_eq!(shield.find_query.as_deref(), Some("fox"));
        assert_eq!((shield.cursor_row, shield.cursor_col), (0, 0));
    }
}
