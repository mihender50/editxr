//! Space confirmation for the tab switcher.

use super::super::tests::create_test_app;
use super::super::EditorApp;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{DocumentKey, PathKey};
use editxr_document::{BufferRevision, History};
use std::path::{Path, PathBuf};

fn press(app: &mut EditorApp, code: KeyCode) {
    let event = Event::Key(KeyEvent::new_with_kind(
        code,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    ));
    let Some(InputEvent::Key(key)) = editxr_terminal::decode_event(&event) else {
        panic!("press did not decode");
    };
    app.handle_key(&key);
}

fn open_document(app: &mut EditorApp, path: &Path) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query("open document");
    app.handle_key("enter");
    for ch in path.to_str().unwrap().chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
}

fn fixture() -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app("alpha\nsecond line\n");
    app.handle_key("a");
    app.cursor_row = 1;
    app.cursor_col = 2;
    let b = dir.write("b.md", b"beta\nsecond line\n");
    open_document(&mut app, &b);
    app.handle_key("b");
    app.handle_key("!");
    app.handle_key("ctrl+z");
    app.cursor_row = 0;
    app.cursor_col = 3;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    let c = dir.write("c.md", b"gamma\nsecond line\n");
    open_document(&mut app, &c);
    app.handle_key("c");
    assert_eq!(app.tabs.active, 2);
    (app, dir)
}

fn open_switcher(app: &mut EditorApp) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query("switch tab");
    app.handle_key("enter");
    assert!(app.tabs.switcher.is_some());
}

type TabSnapshot = (
    Option<DocumentKey>,
    Option<PathKey>,
    PathBuf,
    Vec<u8>,
    bool,
    (BufferRevision, BufferRevision),
    (usize, usize),
    (Option<usize>, Option<usize>),
    Option<(usize, usize)>,
    History,
);

fn snapshot(app: &EditorApp) -> Vec<TabSnapshot> {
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
                tab.selection_range(),
                tab.editor_state.document.history().clone(),
            )
        })
        .collect()
}

// mutant: ignore Space or activate the active entry instead of the highlighted entry.
// traceability: untraced - R1234-674-SPACE-01/02 (#674) Space confirms the highlighted tab with Enter parity and preserves all tab state; post-v1.
#[test]
fn r1234_674_space_confirm_highlighted_like_enter_preserves_tabs() {
    let (mut app, _dir) = fixture();
    open_switcher(&mut app);
    press(&mut app, KeyCode::Up);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 1);
    let before = snapshot(&app);
    assert!(before.iter().all(|tab| !tab.4));
    assert!(!before[1].9.applied().is_empty());
    assert!(!before[1].9.redoable().is_empty());
    press(&mut app, KeyCode::Enter);
    assert!(app.tabs.switcher.is_none());
    assert_eq!(app.tabs.active, 1);
    assert_eq!(snapshot(&app), before);
    let notice = app.notification.clone();

    app.handle_key("alt+3");
    open_switcher(&mut app);
    press(&mut app, KeyCode::Up);
    let generation = app.tabs.generation;
    press(&mut app, KeyCode::Char(' '));
    assert!(app.tabs.switcher.is_none(), "Space must close the picker");
    assert_eq!(app.tabs.active, 1, "Space must activate the highlight");
    assert_eq!(app.tabs.generation, generation + 1);
    assert_eq!(app.notification, notice);
    assert_eq!(snapshot(&app), before);
}

// mutant: ignore Space when the active tab is highlighted.
// traceability: untraced - R1234-674-SPACE-01/02 (#674) Space confirms the already-active tab like Enter without changing tabs; post-v1.
#[test]
fn r1234_674_space_confirm_active_like_enter() {
    let (mut app, _dir) = fixture();
    open_switcher(&mut app);
    let before = snapshot(&app);
    let generation = app.tabs.generation;
    press(&mut app, KeyCode::Enter);
    assert!(app.tabs.switcher.is_none());
    assert_eq!(app.tabs.active, 2);
    assert_eq!(app.tabs.generation, generation);
    assert_eq!(snapshot(&app), before);
    let notice = app.notification.clone();
    open_switcher(&mut app);
    press(&mut app, KeyCode::Char(' '));
    assert!(app.tabs.switcher.is_none(), "Space must close the picker");
    assert_eq!(app.tabs.active, 2);
    assert_eq!(app.tabs.generation, generation);
    assert_eq!(app.notification, notice);
    assert_eq!(snapshot(&app), before);
}

// mutant: bypass the current-picker check for Space.
// traceability: untraced - R1234-674-SPACE-03 (#674) Space refuses stale generation and changed tab identity with the same notice as Enter; post-v1.
#[test]
fn r1234_674_space_confirm_outdated_like_enter() {
    for stale_identity in [false, true] {
        let (mut app, _dir) = fixture();
        open_switcher(&mut app);
        press(&mut app, KeyCode::Up);
        if stale_identity {
            app.tabs.parked[1]
                .editor_state
                .path_key
                .as_mut()
                .unwrap()
                .path_generation += 1;
        } else {
            app.tabs.generation += 1;
        }
        let before = snapshot(&app);
        let generation = app.tabs.generation;
        press(&mut app, KeyCode::Enter);
        assert!(app.tabs.switcher.is_none());
        assert_eq!(app.tabs.active, 2);
        assert_eq!(snapshot(&app), before);
        let notice = app.notification.clone();
        assert_eq!(
            notice.as_deref(),
            Some("Switch Tab cancelled: tabs changed")
        );

        open_switcher(&mut app);
        press(&mut app, KeyCode::Up);
        if stale_identity {
            app.tabs.parked[1]
                .editor_state
                .path_key
                .as_mut()
                .unwrap()
                .path_generation += 1;
        } else {
            app.tabs.generation += 1;
        }
        let stale_before = snapshot(&app);
        press(&mut app, KeyCode::Char(' '));
        assert!(app.tabs.switcher.is_none(), "stale picker must close");
        assert_eq!(app.tabs.active, 2);
        assert_eq!(app.notification, notice);
        assert_eq!(snapshot(&app), stale_before);
        assert_eq!(app.tabs.generation, generation + u64::from(!stale_identity));
    }
}

// mutant: ignore Space confirmation after the higher-priority owner relinquishes input.
// traceability: untraced - R1234-674-SPACE-04 (#674) closed-picker typing, higher-priority confirmation and Release retain their prior routes; post-v1.
#[test]
fn r1234_674_space_confirm_routing_and_release() {
    let (mut app, _dir) = fixture();
    assert!(!app.try_tab_switcher_key("space"));
    let before = app.document_bytes();
    press(&mut app, KeyCode::Char(' '));
    assert_ne!(app.document_bytes(), before);
    app.handle_key("ctrl+z");
    open_switcher(&mut app);
    press(&mut app, KeyCode::Up);
    let before = snapshot(&app);
    let release = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char(' '),
        KeyModifiers::NONE,
        KeyEventKind::Release,
    ));
    assert!(editxr_terminal::decode_event(&release).is_none());
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 1);
    assert_eq!(snapshot(&app), before);

    app.link_confirmation = Some((
        "https://example.invalid".to_owned(),
        app.editor_state.document.revision(),
    ));
    press(&mut app, KeyCode::Char(' '));
    assert!(app.link_confirmation.is_some());
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 1);
    assert_eq!(app.tabs.active, 2);
    assert_eq!(snapshot(&app), before);

    app.link_confirmation = None;
    press(&mut app, KeyCode::Char(' '));
    assert!(app.tabs.switcher.is_none());
    assert_eq!(app.tabs.active, 1);
    assert_eq!(snapshot(&app), before);
}
