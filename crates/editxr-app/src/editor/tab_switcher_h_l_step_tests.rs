//! R1239-674: lowercase h and l step the tab switcher highlight.

use super::super::tests::create_test_app;
use super::super::EditorApp;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{DocumentKey, PathKey};
use editxr_document::{BufferRevision, History};
use std::path::PathBuf;

fn send(app: &mut EditorApp, code: KeyCode, kind: KeyEventKind) {
    let event = Event::Key(KeyEvent::new_with_kind(code, KeyModifiers::NONE, kind));
    if let Some(InputEvent::Key(key)) = editxr_terminal::decode_event(&event) {
        app.handle_key(&key);
    } else {
        assert_eq!(kind, KeyEventKind::Release, "key was not decoded: {code:?}");
    }
}

fn press(app: &mut EditorApp, code: KeyCode) {
    send(app, code, KeyEventKind::Press);
}

fn open_switcher(app: &mut EditorApp) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query("switch tab");
    app.handle_key("enter");
}

type TabSnap = (
    Option<DocumentKey>,
    Option<PathKey>,
    PathBuf,
    Vec<u8>,
    bool,
    (BufferRevision, BufferRevision),
    (usize, usize),
    (Option<usize>, Option<usize>),
    History,
);

fn snapshot(app: &EditorApp) -> Vec<TabSnap> {
    (0..app.tab_count())
        .map(|i| {
            let tab = app.tab_at(i).unwrap();
            (
                tab.editor_state.document_key,
                tab.editor_state.path_key.clone(),
                tab.session.resolved_path().to_path_buf(),
                tab.document_bytes(),
                tab.editor_state.document.is_clean(),
                (
                    tab.editor_state.document.revision(),
                    tab.editor_state.document.saved_revision(),
                ),
                (tab.cursor_row, tab.cursor_col),
                (tab.selection_anchor_row, tab.selection_anchor_col),
                tab.editor_state.document.history().clone(),
            )
        })
        .collect()
}

fn tabs(count: usize) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app("first\nsecond line\n");
    for i in 0..count {
        if i > 0 {
            let path = dir.write(&format!("tab-{i}.md"), b"first\nsecond line\n");
            app.handle_key("ctrl+p");
            app.command_palette.set_query("open document");
            app.handle_key("enter");
            for ch in path.to_str().unwrap().chars() {
                app.handle_key(&ch.to_string());
            }
            app.handle_key("enter");
        }
        app.handle_key("x");
        app.handle_key("y");
        app.handle_key("ctrl+z");
        app.cursor_row = 1;
        app.cursor_col = 2;
        app.selection_anchor_row = Some(0);
        app.selection_anchor_col = Some(1);
    }
    app.handle_key("alt+1");
    assert_eq!(app.tab_count(), count);
    assert_eq!(app.tabs.active, 0);
    (app, dir)
}

fn check_direction(letter: char, arrow: KeyCode, previous: bool) {
    for count in [2, 3, 8] {
        let (mut app, _dir) = tabs(count);
        let (mut control, _control_dir) = tabs(count);
        let before = snapshot(&app);
        let generation = app.tabs.generation;
        assert!(before
            .iter()
            .all(|tab| !tab.4 && tab.8.can_undo() && tab.8.can_redo()));
        open_switcher(&mut app);
        open_switcher(&mut control);
        let mut expected = 0;
        for step in 0..=count {
            let kind = if step % 2 == 0 {
                KeyEventKind::Press
            } else {
                KeyEventKind::Repeat
            };
            send(&mut app, KeyCode::Char(letter), kind);
            send(&mut control, arrow, kind);
            expected = if previous {
                (expected + count - 1) % count
            } else {
                (expected + 1) % count
            };
            assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), expected);
            assert_eq!(
                app.tabs.switcher.as_ref().unwrap().selected(),
                control.tabs.switcher.as_ref().unwrap().selected()
            );
            assert_eq!(app.tabs.active, 0);
            assert_eq!(app.tabs.generation, generation);
            assert_eq!(snapshot(&app), before);
        }
        press(&mut app, KeyCode::Enter);
        press(&mut control, KeyCode::Enter);
        assert!(app.tabs.switcher.is_none());
        assert_eq!(app.tabs.active, expected);
        assert_eq!(app.tabs.active, control.tabs.active);
        assert_eq!(snapshot(&app), before);
    }
}

// mutant: omit h, swap its direction, or clamp at the first entry.
// traceability: untraced - R1239-674-HL-01 and HL-03 (#674) post-v1 switcher navigation outside features.yaml.
#[test]
fn r1239_674_h_step_matches_left_and_preserves_tabs() {
    check_direction('h', KeyCode::Left, true);
}

// mutant: omit l, swap its direction, or clamp at the last entry.
// traceability: untraced - R1239-674-HL-02 and HL-03 (#674) post-v1 switcher navigation outside features.yaml.
#[test]
fn r1239_674_l_step_matches_right_and_preserves_tabs() {
    check_direction('l', KeyCode::Right, false);
}

// mutant: omit h/l aliases after the higher-priority owner relinquishes input.
// traceability: untraced - R1239-674-HL-04 (#674) post-v1 switcher routing outside features.yaml.
#[test]
fn r1239_674_h_l_routing_and_release_are_unchanged() {
    let (mut app, _dir) = tabs(3);
    open_switcher(&mut app);
    for ch in ['h', 'l'] {
        let event = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char(ch),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        assert!(editxr_terminal::decode_event(&event).is_none());
        assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);
    }
    app.link_confirmation = Some((
        "https://example.com".to_owned(),
        app.editor_state.document.revision(),
    ));
    for ch in ['h', 'l'] {
        press(&mut app, KeyCode::Char(ch));
        assert!(app.link_confirmation.is_some());
        assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);
    }
    app.link_confirmation = None;
    press(&mut app, KeyCode::Char('h'));
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);
    press(&mut app, KeyCode::Char('l'));
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);
    press(&mut app, KeyCode::Esc);
    app.selection_anchor_row = None;
    app.selection_anchor_col = None;
    let before = app.document_bytes();
    press(&mut app, KeyCode::Char('h'));
    let after_h = app.document_bytes();
    assert_ne!(after_h, before);
    press(&mut app, KeyCode::Char('l'));
    assert_ne!(app.document_bytes(), after_h);
}
