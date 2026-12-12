//! R1073-674-TSCG-01..03: Ctrl+G dismisses the open tab switcher without activating a tab.

use super::super::tests::create_test_app;
use super::super::EditorApp;
use super::{bounded_label, SwitcherEntry, TabSwitcher};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{DocumentKey, PathKey};
use editxr_document::BufferRevision;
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
    BufferRevision,
    (usize, usize),
    (Option<usize>, Option<usize>),
    (usize, bool),
    (usize, usize),
);

fn snapshot(app: &EditorApp) -> Vec<TabSnap> {
    (0..=app.tabs.parked.len())
        .map(|i| {
            let tab = app.tab_at(i).unwrap();
            let hist = tab.editor_state.document.history();
            (
                tab.editor_state.document_key,
                tab.editor_state.path_key.clone(),
                tab.session.resolved_path().to_path_buf(),
                tab.document_bytes(),
                tab.editor_state.document.is_clean(),
                tab.editor_state.document.revision(),
                (tab.cursor_row, tab.cursor_col),
                (tab.selection_anchor_row, tab.selection_anchor_col),
                (tab.scroll_offset, tab.user_scrolled),
                (hist.applied().len(), hist.redoable().len()),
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
    app.user_scrolled = true;

    let c_raw = dir.write("c.md", b"Gamma\nrow two\nrow three\n");
    open_from_palette(&mut app, &c_raw);
    let c = std::fs::canonicalize(&c_raw).unwrap();
    app.handle_key("c");
    app.scroll_offset = 1;

    app.handle_key("alt+2");
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (1, b.as_path())
    );
    (app, dir, vec![a, b, c])
}

// mutant: ignore ctrl+g in try_tab_switcher_key, activate the highlighted entry on ctrl+g, or leave stale notification set.
// traceability: untraced - R1073-674-TSCG-01 (#674) Ctrl+G dismisses the open tab switcher through the Escape path without activating the highlighted entry; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1073_674_tscg_01_ctrl_g_dismisses_open_switcher_like_escape_without_activation() {
    let (mut app, _dir, paths) = three_dirty_tabs();
    let gen_before = app.tabs.generation;

    // Multi-entry switcher with highlight moved to inactive entry 2: Press Ctrl+G dismisses without switching.
    open_switcher_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);
    app.notification = Some("stale switcher notice".to_owned());

    assert_eq!(
        press_decoded(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL),
        "ctrl+g"
    );
    assert!(app.tabs.switcher.is_none(), "Ctrl+G must dismiss switcher");
    assert!(app.notification.is_none(), "Escape dismissal clears notice");
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (1, paths[1].as_path())
    );
    assert_eq!(app.tabs.generation, gen_before);

    // Key repeat on moved highlight (entry 0) also dismisses without activating tab 0.
    open_switcher_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);
    press_decoded_kind(
        &mut app,
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Repeat,
    );
    assert!(app.tabs.switcher.is_none());
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (1, paths[1].as_path())
    );

    // One-entry switcher also dismisses cleanly via Ctrl+G without mutating tab state.
    let (mut solo, _solo_dir) = create_test_app("Solo tab\nline 2\n");
    solo.handle_key("x");
    let solo_key = solo.editor_state.document_key.unwrap();
    solo.tabs.switcher = Some(TabSwitcher {
        generation: solo.tabs.generation,
        original: solo_key,
        entries: vec![SwitcherEntry {
            key: solo_key,
            path: solo.editor_state.path_key.clone(),
            label: bounded_label(solo.session.resolved_path_opt(), 0),
        }],
        selected: 0,
    });
    solo.notification = Some("solo notice".to_owned());
    let solo_before = snapshot(&solo);
    press_decoded(&mut solo, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert!(solo.tabs.switcher.is_none());
    assert!(solo.notification.is_none());
    assert_eq!(snapshot(&solo), solo_before);

    // Enter activation control remains intact when reopening the multi-tab switcher.
    open_switcher_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::Down, KeyModifiers::NONE);
    press_decoded(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.tabs.switcher.is_none());
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (2, paths[2].as_path())
    );
}

// mutant: activate the highlighted tab on ctrl+g, reorder/open/close tabs, or mutate source/dirty/revision/caret/selection/scroll/undo state.
// traceability: untraced - R1073-674-TSCG-02 (#674) Ctrl+G cancellation preserves active tab identity, tab order/count, and every tab source, dirty, revision, caret, selection, scroll, and undo/redo state; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1073_674_tscg_02_cancel_preserves_tab_identity_order_and_all_tab_state() {
    let (mut app, _dir, paths) = three_dirty_tabs();
    // Normalize active tab's user_scrolled flag to post-non-tab-key state before snapshot comparison.
    open_switcher_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::Esc, KeyModifiers::NONE);

    let snap_before = snapshot(&app);
    let gen_before = app.tabs.generation;
    assert!(
        snap_before[1].9 .0 > 0 && snap_before[1].9 .1 > 0,
        "active tab has both undo and redo entries"
    );
    assert!(!snap_before[0].4 && !snap_before[1].4 && !snap_before[2].4);

    // Gherkin Scenario 1: open switcher over independently edited tabs, highlight inactive entry, press Ctrl+G.
    open_switcher_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::Home, KeyModifiers::NONE);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);
    press_decoded(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);

    assert!(app.tabs.switcher.is_none());
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (1, paths[1].as_path())
    );
    assert_eq!(app.tabs.parked.len(), 2);
    assert_eq!(app.tabs.generation, gen_before);
    assert_eq!(snapshot(&app), snap_before);

    // Reserved Ctrl+P pass-through from open switcher still closes the switcher and opens the command palette.
    open_switcher_via_palette(&mut app);
    assert!(app.tabs.switcher.is_some());
    press_decoded(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);
    assert!(app.tabs.switcher.is_none());
    assert!(app.command_palette.is_open());
    press_decoded(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(snapshot(&app), snap_before);

    // Tab reorder after Ctrl+G cancellation continues to work normally.
    press_decoded(
        &mut app,
        KeyCode::Right,
        KeyModifiers::ALT | KeyModifiers::SHIFT,
    );
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (2, paths[1].as_path())
    );
}

// mutant: consume ctrl+g when the switcher is closed, bypass higher-priority modal owners, or open/close a document on ctrl+g.
// traceability: untraced - R1073-674-TSCG-03 (#674) Closed switcher and higher-priority input owners preserve the prior Ctrl+G route without opening or closing a document; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1073_674_tscg_03_closed_switcher_and_higher_owner_preserve_prior_ctrl_g_route() {
    let (mut app, _dir, paths) = three_dirty_tabs();

    // Gherkin Scenario 2: closed switcher returns false from try_tab_switcher_key("ctrl+g") and preserves ordinary Ctrl+G route.
    assert!(!app.try_tab_switcher_key("ctrl+g"));
    let rev_before = app.editor_state.document.revision();
    let gen_before = app.tabs.generation;
    press_decoded(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert!(app.tabs.switcher.is_none());
    assert!(app.tabs.open_prompt.is_none());
    assert!(app.tabs.closing.is_none());
    assert_eq!(
        (app.tabs.active, app.tabs.parked.len(), app.tabs.generation),
        (1, 2, gen_before)
    );
    assert!(
        app.editor_state.document.revision() > rev_before,
        "ordinary editor Ctrl+G image-insert route must still run when switcher is closed"
    );
    app.handle_key("ctrl+z");

    // Higher-priority owners (link_confirmation and recovery_diagnostic) above try_tab_switcher_key keep precedence.
    open_switcher_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);
    let held_snap = snapshot(&app);

    app.link_confirmation = Some((
        "https://example.com".to_owned(),
        app.editor_state.document.revision(),
    ));
    press_decoded(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    // r1080-253-link-confirm-ctrl-g-cancel: link confirmation cancels on Ctrl+G while switcher stays open.
    assert!(
        app.link_confirmation.is_none(),
        "r1080-253-link-confirm-ctrl-g-cancel: link confirmation cancels on Ctrl+G"
    );
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(2),
        "higher-priority link confirmation must prevent switcher dismissal"
    );
    app.link_confirmation = None;

    app.recovery_diagnostic = Some("Recovery warning".to_owned());
    press_decoded(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert!(
        app.recovery_diagnostic.is_none(),
        "recovery diagnostic consumes first Ctrl+G"
    );
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(2),
        "switcher remains open until it owns input"
    );
    assert_eq!(snapshot(&app), held_snap);

    // Once higher-priority owners are cleared, Ctrl+G reaches try_tab_switcher_key and cancels without activation.
    press_decoded(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert!(app.tabs.switcher.is_none());
    assert!(app.tabs.open_prompt.is_none());
    assert!(app.tabs.closing.is_none());
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (1, paths[1].as_path())
    );
    assert_eq!(snapshot(&app), held_snap);
}
