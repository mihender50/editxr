//! R1218-674: uppercase J and K navigate the tab switcher.

use super::super::tests::create_test_app;
use super::super::EditorApp;
use super::{bounded_label, SwitcherEntry, TabSwitcher};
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

fn three_dirty_tabs() -> (EditorApp, crate::testutil::ScratchDir, Vec<PathBuf>) {
    let (mut app, dir) = create_test_app("Alpha e\u{301}cole\nrow two\nrow three\n");
    let a = app.session.resolved_path().to_path_buf();
    app.handle_key("a");
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.scroll_offset = 2;

    let b_raw = dir.write("b.md", "Beta 漢字\nsecond row\nthird row\n".as_bytes());
    open_from_palette(&mut app, &b_raw);
    let b = std::fs::canonicalize(&b_raw).unwrap();
    app.handle_key("b");
    app.handle_key("!");
    app.handle_key("ctrl+z");
    app.cursor_row = 1;
    app.cursor_col = 3;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.scroll_offset = 1;

    let c_raw = dir.write("c.md", b"Gamma\nrow two\nrow three\n");
    open_from_palette(&mut app, &c_raw);
    let c = std::fs::canonicalize(&c_raw).unwrap();
    app.handle_key("c");
    app.scroll_offset = 1;

    app.handle_key("alt+2");
    open_switcher_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (1, b.as_path())
    );
    (app, dir, vec![a, b, c])
}

// mutant: omit J, omit K, or swap their navigation directions.
// traceability: F-032 - uppercase switcher navigation preserves editor state and routing.
#[test]
fn r1218_674_uppercase_j_k_step_without_activating() {
    let (mut app, _dir, paths) = three_dirty_tabs();
    let before = snapshot(&app);
    let generation = app.tabs.generation;
    open_switcher_via_palette(&mut app);
    for (key, kind, expected) in [
        ('J', KeyEventKind::Press, 2),
        ('J', KeyEventKind::Repeat, 0),
        ('K', KeyEventKind::Press, 2),
        ('K', KeyEventKind::Repeat, 1),
        ('K', KeyEventKind::Press, 0),
    ] {
        assert_eq!(
            press_decoded_kind(&mut app, KeyCode::Char(key), KeyModifiers::SHIFT, kind),
            key.to_string()
        );
        assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), expected);
        assert_eq!(app.tabs.active, 1);
        assert_eq!(app.tabs.generation, generation);
        assert_eq!(snapshot(&app), before);
    }
    let release = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('J'),
        KeyModifiers::SHIFT,
        KeyEventKind::Release,
    ));
    assert!(editxr_terminal::decode_event(&release).is_none());
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);
    press_decoded(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.tabs.switcher.is_none());
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (0, paths[0].as_path())
    );
    assert_eq!(snapshot(&app), before);

    // Link confirmation is an earlier prompt and keeps ownership of both keys.
    open_switcher_via_palette(&mut app);
    app.link_confirmation = Some((
        "https://example.com".to_owned(),
        app.editor_state.document.revision(),
    ));
    for ch in ['J', 'K'] {
        press_decoded(&mut app, KeyCode::Char(ch), KeyModifiers::SHIFT);
        assert!(app.link_confirmation.is_some());
        assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);
    }
    app.link_confirmation = None;
    press_decoded(&mut app, KeyCode::Esc, KeyModifiers::NONE);

    // A higher-priority diagnostic consumes input before the picker.
    open_switcher_via_palette(&mut app);
    app.recovery_diagnostic = Some("diagnostic".to_owned());
    press_decoded(&mut app, KeyCode::Char('J'), KeyModifiers::SHIFT);
    assert!(app.recovery_diagnostic.is_none());
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);
    press_decoded(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    let original = app.document_bytes();
    press_decoded(&mut app, KeyCode::Char('J'), KeyModifiers::SHIFT);
    assert_ne!(app.document_bytes(), original);
    let after_j = app.document_bytes();
    press_decoded(&mut app, KeyCode::Char('K'), KeyModifiers::SHIFT);
    assert_ne!(app.document_bytes(), after_j);

    // Production refuses to open with one tab; exercise the bounded one-entry state directly.
    let (mut solo, _solo_dir) = create_test_app("Solo\n");
    let key = solo.editor_state.document_key.unwrap();
    solo.tabs.switcher = Some(TabSwitcher {
        generation: solo.tabs.generation,
        original: key,
        entries: vec![SwitcherEntry {
            key,
            path: solo.editor_state.path_key.clone(),
            label: bounded_label(solo.session.resolved_path_opt(), 0),
        }],
        selected: 0,
    });
    let solo_before = snapshot(&solo);
    for ch in ['J', 'K'] {
        press_decoded(&mut solo, KeyCode::Char(ch), KeyModifiers::SHIFT);
        assert_eq!(solo.tabs.switcher.as_ref().unwrap().selected(), 0);
        assert_eq!(snapshot(&solo), solo_before);
    }
}
