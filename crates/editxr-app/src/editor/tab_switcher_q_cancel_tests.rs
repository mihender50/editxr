//! R1219-674-TSQ: q cancels the Tab Switcher without activating a tab.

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
    Option<(usize, usize)>,
    (usize, bool),
    History,
);

type AppSnap = (
    usize,
    usize,
    u64,
    Option<String>,
    Option<String>,
    Vec<TabSnap>,
);

fn snapshot(app: &EditorApp) -> AppSnap {
    let tabs = (0..=app.tabs.parked.len())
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
                (tab.scroll_offset, tab.user_scrolled),
                tab.editor_state.document.history().clone(),
            )
        })
        .collect();
    (
        app.tabs.active,
        app.tabs.parked.len(),
        app.tabs.generation,
        app.clipboard.internal_buffer().map(str::to_owned),
        app.notification.clone(),
        tabs,
    )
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
    app.cursor_row = 0;
    app.cursor_col = 5;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(0);
    app.scroll_offset = 1;
    app.user_scrolled = true;

    let c_raw = dir.write("c.md", b"Gamma\nrow two\nrow three\n");
    open_from_palette(&mut app, &c_raw);
    let c = std::fs::canonicalize(&c_raw).unwrap();
    app.handle_key("c");
    app.scroll_offset = 1;

    app.handle_key("alt+2");
    app.clipboard.set_internal_buffer("seeded clipboard");
    open_switcher_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (1, b.as_path())
    );
    (app, dir, vec![a, b, c])
}

// mutant: ignore q or activate the highlighted tab when q is pressed.
// traceability: untraced - R1219-674-TSQ-01..02 post-v1 Tab Switcher behavior is outside features.yaml (EX-674).
#[test]
fn r1219_674_q_cancel_keeps_all_tabs_and_matches_escape() {
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let (mut app, _dir, paths) = three_dirty_tabs();
        let (mut twin, _twin_dir, _) = three_dirty_tabs();
        open_switcher_via_palette(&mut app);
        open_switcher_via_palette(&mut twin);
        press_decoded(&mut app, KeyCode::Down, KeyModifiers::NONE);
        press_decoded(&mut twin, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);
        app.notification = Some("stale picker notice".to_owned());
        twin.notification = Some("stale picker notice".to_owned());
        let before = snapshot(&app);
        let release = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('q'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        assert!(editxr_terminal::decode_event(&release).is_none());
        assert!(app.tabs.switcher.is_some());
        assert_eq!(
            press_decoded_kind(&mut app, KeyCode::Char('q'), KeyModifiers::NONE, kind),
            "q"
        );
        assert!(app.tabs.switcher.is_none(), "q must dismiss the switcher");
        assert!(app.notification.is_none());
        assert_eq!(
            (app.tabs.active, app.session.resolved_path()),
            (1, paths[1].as_path())
        );
        press_decoded(&mut twin, KeyCode::Esc, KeyModifiers::NONE);
        assert!(twin.tabs.switcher.is_none() && twin.notification.is_none());
        assert_eq!(
            (app.tabs.active, app.tabs.parked.len()),
            (twin.tabs.active, twin.tabs.parked.len())
        );
        let after = snapshot(&app);
        assert_eq!(
            (after.0, after.1, after.2, after.3, after.5),
            (before.0, before.1, before.2, before.3, before.5)
        );
    }
    let (mut solo, _dir) = create_test_app("solo");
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
    assert!(solo.tabs.switcher.is_some());
    press_decoded(&mut solo, KeyCode::Char('q'), KeyModifiers::NONE);
    assert!(solo.tabs.switcher.is_none());
}

// mutant: route q to Tab Switcher when the switcher is closed or a higher modal owns input.
// traceability: untraced - R1219-674-TSQ-03 post-v1 Tab Switcher routing is outside features.yaml (EX-674).
#[test]
fn r1219_674_q_keeps_closed_and_higher_priority_routing() {
    let (mut app, _dir) = create_test_app("hello");
    assert!(!app.try_tab_switcher_key("q"));
    press_decoded(&mut app, KeyCode::Char('q'), KeyModifiers::NONE);
    assert_eq!(app.document_bytes(), b"qhello");
    let (mut multi, _multi_dir, _) = three_dirty_tabs();
    open_switcher_via_palette(&mut multi);
    multi.recovery_diagnostic = Some("Recovery warning".to_owned());
    press_decoded(&mut multi, KeyCode::Char('q'), KeyModifiers::NONE);
    assert!(
        multi.tabs.switcher.is_some(),
        "higher priority owner shields switcher"
    );
}
