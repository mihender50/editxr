//! SW-01..03: decoded Ctrl+Up/Down navigate without activating a tab.
use super::super::tests::create_test_app;
use super::super::EditorApp;
use super::{SwitcherEntry, TabSwitcher};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use std::path::Path;

fn open(app: &mut EditorApp, path: &Path) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query("open document");
    app.handle_key("enter");
    for ch in path.to_str().unwrap().chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
}

fn snapshot(app: &EditorApp) -> Vec<String> {
    (0..app.tab_count())
        .map(|i| {
            let tab = app.tab_at(i).unwrap();
            let s = &tab.editor_state;
            format!(
                "{:?}",
                (
                    s.document_key,
                    &s.path_key,
                    tab.document_bytes(),
                    s.document.is_clean(),
                    s.document.revision(),
                    s.document.saved_revision(),
                    s.document.history(),
                    (tab.cursor_row, tab.cursor_col),
                    (tab.selection_anchor_row, tab.selection_anchor_col)
                )
            )
        })
        .collect()
}

fn decoded(code: KeyCode, kind: KeyEventKind) -> Option<String> {
    let event = Event::Key(KeyEvent::new_with_kind(code, KeyModifiers::CONTROL, kind));
    match editxr_terminal::decode_event(&event) {
        Some(InputEvent::Key(key)) => Some(key),
        None => None,
        other => panic!("unexpected event: {other:?}"),
    }
}

fn check_direction(code: KeyCode, expected: &str, normal: &str, sequence: [usize; 4]) {
    let (mut app, dir) = create_test_app("first\nsecond\n");
    app.handle_key("a");
    for name in ["b.md", "c.md"] {
        let path = dir.write(name, b"second\nline\n");
        open(&mut app, &path);
        app.handle_key("x");
        app.handle_key("y");
        app.handle_key("ctrl+z");
        app.cursor_row = 1;
        app.cursor_col = 1;
        app.selection_anchor_row = Some(0);
        app.selection_anchor_col = Some(1);
    }
    app.handle_key("alt+2");
    let before = snapshot(&app);
    let active = app.editor_state.document_key;
    let generation = app.tabs.generation;
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());
    app.open_tab_switcher();
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 1);
    for (kind, want) in [
        KeyEventKind::Press,
        KeyEventKind::Repeat,
        KeyEventKind::Press,
        KeyEventKind::Repeat,
    ]
    .into_iter()
    .zip(sequence)
    {
        let initial = app.tabs.switcher.as_ref().unwrap().selected();
        app.handle_key(normal);
        assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), want);
        app.tabs.switcher.as_mut().unwrap().selected = initial;
        let name = decoded(code, kind).unwrap();
        assert_eq!(name, expected);
        app.handle_key(&name);
        assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), want);
        assert_eq!(app.editor_state.document_key, active);
        assert_eq!(app.tabs.generation, generation);
        assert_eq!(snapshot(&app), before);
    }
    assert!(decoded(code, KeyEventKind::Release).is_none());
    assert_eq!(snapshot(&app), before);
    let chosen = app.tabs.switcher.as_ref().unwrap().entries[sequence[3]].key;
    assert_ne!(Some(chosen), active);
    app.handle_key("enter");
    assert!(app.tabs.switcher.is_none());
    assert_eq!(app.editor_state.document_key, Some(chosen));
    assert_eq!(snapshot(&app), before);

    assert!(!app.try_tab_switcher_key(expected));
    let before_closed = snapshot(&app);
    app.handle_key(&decoded(code, KeyEventKind::Press).unwrap());
    assert!(app.tabs.switcher.is_none());
    assert_eq!(snapshot(&app), before_closed);

    app.open_tab_switcher();
    let selected = app.tabs.switcher.as_ref().unwrap().selected();
    app.recovery_diagnostic = Some("notice".to_owned());
    app.handle_key(&decoded(code, KeyEventKind::Press).unwrap());
    assert!(app.recovery_diagnostic.is_none());
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), selected);

    let (mut solo, _dir) = create_test_app("only\n");
    let key = solo.editor_state.document_key.unwrap();
    solo.tabs.switcher = Some(TabSwitcher {
        generation: solo.tabs.generation,
        original: key,
        entries: vec![SwitcherEntry {
            key,
            path: solo.editor_state.path_key.clone(),
            label: "only".into(),
        }],
        selected: 0,
    });
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        solo.handle_key(&decoded(code, kind).unwrap());
        assert_eq!(solo.tabs.switcher.as_ref().unwrap().selected(), 0);
    }
}

// mutant: remove ctrl+up from the previous-entry arm, or swap it to the next arm.
// traceability: F-032 - SW-01..03 decoded Ctrl+Up navigation and ownership.
#[test]
fn sw_01_ctrl_up_steps_backward_without_activation() {
    check_direction(KeyCode::Up, "ctrl+up", "up", [0, 2, 1, 0]);
}

// mutant: remove ctrl+down from the next-entry arm, or swap it to the previous arm.
// traceability: F-032 - SW-01..03 decoded Ctrl+Down navigation and ownership.
#[test]
fn sw_02_ctrl_down_steps_forward_without_activation() {
    check_direction(KeyCode::Down, "ctrl+down", "down", [2, 0, 1, 2]);
}
