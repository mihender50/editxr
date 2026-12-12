//! RCT-01..03: decoded Ctrl+Shift+T uses the existing reopen action.

use super::tests::{create_test_app, settle_saves};
use super::EditorApp;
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
    assert_eq!(
        app.session.resolved_path(),
        std::fs::canonicalize(path).unwrap()
    );
}

fn palette_reopen(app: &mut EditorApp) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query("reopen closed");
    app.handle_key("enter");
}

fn chord(app: &mut EditorApp, kind: KeyEventKind) {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('T'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        kind,
    ));
    match editxr_terminal::decode_event(&event) {
        Some(InputEvent::Key(key)) => {
            assert_ne!(kind, KeyEventKind::Release);
            assert_eq!(key, "ctrl+shift+t");
            app.handle_key(&key);
        }
        None => assert_eq!(kind, KeyEventKind::Release),
        other => panic!("unexpected decoded event: {other:?}"),
    }
}

// mutant: omit Ctrl+Shift+T dispatch or invoke reopen twice.
// traceability: untraced - RCT-01/02 post-v1 shortcut for closed tabs (#659).
#[test]
fn r1243_reopen_press_repeat_preserve_dirty_parked_document() {
    let (mut app, dir) = create_test_app("First\n");
    let first = app.session.resolved_path().to_path_buf();
    app.handle_key("x");
    let key = app.editor_state.document_key;
    let path_key = app.editor_state.path_key.clone();
    let history = app.editor_state.document.history().clone();
    let revision = app.editor_state.document.revision();
    let second = dir.write("second.md", b"Second\n");
    let third = dir.write("third.md", b"Third\n");
    open(&mut app, &second);
    app.handle_key("ctrl+w");
    open(&mut app, &third);
    app.handle_key("ctrl+w");
    let second = std::fs::canonicalize(second).unwrap();
    let third = std::fs::canonicalize(third).unwrap();
    assert_eq!(app.tabs.closed, vec![second.clone(), third.clone()]);

    chord(&mut app, KeyEventKind::Press);
    assert_eq!(app.session.resolved_path(), third);
    assert_eq!(app.document_bytes(), b"Third\n");
    assert_eq!(app.tabs.closed, vec![second.clone()]);
    assert_eq!(app.tabs.parked.len(), 1);
    chord(&mut app, KeyEventKind::Repeat);
    assert_eq!(app.session.resolved_path(), second);
    assert_eq!(app.tabs.closed.len(), 0);
    assert_eq!(app.tabs.parked.len(), 2);
    app.handle_key("alt+1");
    assert_eq!(app.session.resolved_path(), first);
    assert_eq!(app.document_bytes(), b"xFirst\n");
    assert_eq!(app.editor_state.document_key, key);
    assert_eq!(app.editor_state.path_key, path_key);
    assert_eq!(app.editor_state.document.revision(), revision);
    assert_eq!(app.editor_state.document.history(), &history);
    assert!(!app.editor_state.document.is_clean());
    assert_eq!(std::fs::read(first).unwrap(), b"First\n");
}

// mutant: shortcut does not delegate to the reopen action on empty or missing history.
// traceability: untraced - RCT-02 post-v1 shortcut retains reopen failures (#659).
#[test]
fn r1243_reopen_empty_and_missing_match_palette() {
    let (mut app, dir) = create_test_app("First\n");
    palette_reopen(&mut app);
    let empty_notice = app.notification.clone();
    app.notification = None;
    chord(&mut app, KeyEventKind::Press);
    assert_eq!(app.notification, empty_notice);
    assert_eq!(app.notification.as_deref(), Some("No closed tab to reopen"));
    let path = dir.write("gone.md", b"Gone\n");
    open(&mut app, &path);
    app.handle_key("ctrl+w");
    let closed = app.tabs.closed.clone();
    std::fs::remove_file(path).unwrap();
    palette_reopen(&mut app);
    let failure_notice = app.notification.clone();
    app.notification = None;
    chord(&mut app, KeyEventKind::Repeat);
    assert_eq!(app.notification, failure_notice);
    assert_eq!(
        app.notification.as_deref(),
        Some("Open failed: file is unavailable")
    );
    assert_eq!(app.tabs.closed, closed);
    assert!(app.tabs.parked.is_empty());
}

// mutant: shortcut removes history despite tab-cap refusal.
// traceability: untraced - RCT-02 post-v1 shortcut respects tab capacity (#659).
#[test]
fn r1243_reopen_at_tab_cap_matches_palette_refusal() {
    let (mut app, dir) = create_test_app("First\n");
    let closed_path = dir.write("closed.md", b"Closed\n");
    open(&mut app, &closed_path);
    app.handle_key("ctrl+w");
    let closed = app.tabs.closed.clone();
    for i in 0..7 {
        let path = dir.write(&format!("tab{i}.md"), b"Tab\n");
        open(&mut app, &path);
    }
    palette_reopen(&mut app);
    let notice = app.notification.clone();
    app.notification = None;
    chord(&mut app, KeyEventKind::Press);
    assert_eq!(app.notification, notice);
    assert_eq!(
        app.notification.as_deref(),
        Some("Open refused: 8 tabs are already open")
    );
    assert_eq!(app.tabs.closed, closed);
    assert_eq!(app.tabs.parked.len(), 7);
}

// mutant: route shortcut before modal owners or ignore configured chord bindings.
// traceability: untraced - RCT-03 post-v1 owner, binding and release precedence (#659).
#[test]
fn r1243_reopen_respects_owner_binding_and_release() {
    let (mut app, dir) = create_test_app("First\n");
    let path = dir.write("closed.md", b"Closed\n");
    open(&mut app, &path);
    app.handle_key("ctrl+w");
    let closed = app.tabs.closed.clone();
    chord(&mut app, KeyEventKind::Release);
    assert_eq!(app.tabs.closed, closed);
    app.handle_key("ctrl+p");
    chord(&mut app, KeyEventKind::Press);
    assert!(app.command_palette.is_open());
    assert_eq!(app.tabs.closed, closed);
    app.handle_key("esc");
    app.handle_key("ctrl+f");
    chord(&mut app, KeyEventKind::Repeat);
    assert_eq!(app.tabs.closed, closed);
    app.handle_key("esc");
    app.handle_key("x");
    app.config
        .set_keybinding("ctrl+shift+t", "file.save")
        .unwrap();
    chord(&mut app, KeyEventKind::Press);
    settle_saves(&mut app);
    assert!(app.editor_state.document.is_clean());
    assert_eq!(app.tabs.closed, closed);
    assert!(app.tabs.parked.is_empty());
}
