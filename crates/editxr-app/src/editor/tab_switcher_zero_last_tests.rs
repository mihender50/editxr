//! R1238-674: zero highlights the last tab without activation.

use super::super::tests::create_test_app;
use super::super::EditorApp;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{DocumentKey, PathKey};
use editxr_document::{BufferRevision, History};
use std::path::{Path, PathBuf};

fn press_decoded_kind(
    app: &mut EditorApp,
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    let Some(InputEvent::Key(name)) = editxr_terminal::decode_event(&event) else {
        panic!("decode_event produced no key for {code:?} {modifiers:?} {kind:?}");
    };
    app.handle_key(&name);
    name
}

fn press_decoded(app: &mut EditorApp, code: KeyCode, modifiers: KeyModifiers) -> String {
    press_decoded_kind(app, code, modifiers, KeyEventKind::Press)
}

fn open_from_palette(app: &mut EditorApp, path: &Path) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query("open document");
    app.handle_key("enter");
    for ch in path.to_str().unwrap().chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
}

fn open_switcher_via_palette(app: &mut EditorApp) {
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
    (usize, bool),
    History,
);

fn snapshot(app: &EditorApp) -> Vec<TabSnap> {
    (0..=app.tabs.parked.len())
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
                (tab.scroll_offset, tab.user_scrolled),
                tab.editor_state.document.history().clone(),
            )
        })
        .collect()
}

fn tabs(count: usize) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app("Alpha 漢 e\u{301}\nsecond row\n");
    for index in 1..count {
        let path = dir.write(&format!("zero-{index}.md"), b"Beta\nsecond row\n");
        open_from_palette(&mut app, &path);
    }
    for index in 0..count {
        app.handle_key(&format!("alt+{}", index + 1));
        app.handle_key("x");
        app.handle_key("y");
        app.handle_key("ctrl+z");
        app.cursor_row = 1;
        app.cursor_col = 2;
        app.selection_anchor_row = Some(0);
        app.selection_anchor_col = Some(1);
    }
    app.handle_key("alt+1");
    (app, dir)
}

// mutant: ignore 0, select the first entry, or activate the last entry immediately.
// traceability: untraced - R1238-674-ZERO-01..04 are post-v1 #674 picker behaviour outside features.yaml.
#[test]
fn r1238_674_zero_highlights_last_preserves_state_and_confirms_in_model_order() {
    for count in [2, 8] {
        let (mut app, _dir) = tabs(count);
        let before = snapshot(&app);
        assert!(before.iter().all(|tab| !tab.4));
        assert!(before
            .iter()
            .all(|tab| !tab.9.applied().is_empty() && !tab.9.redoable().is_empty()));
        let generation = app.tabs.generation;
        open_switcher_via_palette(&mut app);
        assert_eq!(app.tab_switcher_selected(), 1);
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            assert_eq!(
                press_decoded_kind(&mut app, KeyCode::Char('0'), KeyModifiers::NONE, kind),
                "0"
            );
            assert_eq!(app.tab_switcher_selected(), count);
            assert!(app.tabs.switcher.is_some());
            assert_eq!(app.tabs.active, 0);
            assert_eq!(app.tabs.generation, generation);
            assert_eq!(snapshot(&app), before);
        }
        app.handle_key("home");
        let release = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('0'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        assert!(editxr_terminal::decode_event(&release).is_none());
        assert_eq!(app.tab_switcher_selected(), 1);

        // A prompt ahead of the picker must keep the zero key.
        app.link_confirmation = Some((
            "https://example.com".into(),
            app.editor_state.document.revision(),
        ));
        press_decoded(&mut app, KeyCode::Char('0'), KeyModifiers::NONE);
        assert!(app.link_confirmation.is_some());
        assert_eq!(app.tab_switcher_selected(), 1);
        assert_eq!(snapshot(&app), before);
        app.link_confirmation = None;
        press_decoded(&mut app, KeyCode::Char('0'), KeyModifiers::NONE);
        press_decoded(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.tabs.switcher.is_none());
        assert_eq!(app.tabs.active, count - 1);
        assert_eq!(snapshot(&app), before);

        // Move the last tab left, then select the new last tab from a fresh picker.
        app.handle_key("ctrl+shift+page-up");
        assert_eq!(app.tabs.active, count - 2);
        let reordered = snapshot(&app);
        assert_eq!(reordered[count - 2], before[count - 1]);
        assert_eq!(reordered[count - 1], before[count - 2]);
        open_switcher_via_palette(&mut app);
        press_decoded(&mut app, KeyCode::Char('0'), KeyModifiers::NONE);
        assert_eq!(app.tab_switcher_selected(), count);
        assert_eq!(snapshot(&app), reordered);
        press_decoded(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(app.tabs.active, count - 1);
        assert_eq!(snapshot(&app), reordered);
        assert!(app.tabs.switcher.is_none());
    }
    let (mut app, _dir) = create_test_app("text\n");
    press_decoded(&mut app, KeyCode::Char('0'), KeyModifiers::NONE);
    assert_eq!(app.document_bytes(), b"0text\n");
}
