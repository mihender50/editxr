//! R1216-674-TAB-SWITCHER-ALT-HOME-END-01..03: Alt+Home and Alt+End clamp tab switcher edges.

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

    app.handle_key("alt+2");
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (1, b.as_path())
    );
    (app, dir, vec![a, b, c])
}

// mutant: ignore alt+home/alt+end in try_tab_switcher_key, swap first and last indices, or wrap instead of clamping at 0 and len - 1.
// traceability: untraced - R1216-674-TAB-SWITCHER-ALT-HOME-END-01 (#674) Alt+Home highlights index 0 and Alt+End highlights len - 1 with clamped Home/End semantics via decode_event; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1216_674_tsahe_01_alt_home_and_alt_end_clamp_switcher_edges_via_decode_event() {
    // Gherkin Scenario 1: three-entry switcher with middle entry highlighted, Alt+End then Alt+Home.
    let (mut app, dir, mut paths) = three_dirty_tabs();
    let three_before = snapshot(&app);
    open_switcher_via_palette(&mut app);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 1);

    assert_eq!(
        press_decoded(&mut app, KeyCode::End, KeyModifiers::ALT),
        "alt+end"
    );
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);
    assert_eq!(app.tab_switcher_selected(), 3);
    assert!(app.tab_switcher_lines(40)[3].starts_with("> "));

    // Repeated Alt+End at last entry clamps at 2 (never wraps to 0).
    press_decoded_kind(
        &mut app,
        KeyCode::End,
        KeyModifiers::ALT,
        KeyEventKind::Repeat,
    );
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);

    assert_eq!(
        press_decoded(&mut app, KeyCode::Home, KeyModifiers::ALT),
        "alt+home"
    );
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);
    assert_eq!(app.tab_switcher_selected(), 1);
    assert!(app.tab_switcher_lines(40)[1].starts_with("> "));

    // Repeated Alt+Home at first entry clamps at 0 (never wraps to 2).
    press_decoded_kind(
        &mut app,
        KeyCode::Home,
        KeyModifiers::ALT,
        KeyEventKind::Repeat,
    );
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (1, paths[1].as_path())
    );
    assert_eq!(snapshot(&app), three_before);
    press_decoded(&mut app, KeyCode::Esc, KeyModifiers::NONE);

    // Four-entry check proves Alt+End from index 0 jumps straight to 3 (not +1) and Alt+Home from 3 jumps to 0.
    let d_raw = dir.write("d.md", b"Delta\n");
    open_from_palette(&mut app, &d_raw);
    paths.push(std::fs::canonicalize(&d_raw).unwrap());
    app.handle_key("alt+1");
    open_switcher_via_palette(&mut app);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);
    press_decoded(&mut app, KeyCode::End, KeyModifiers::ALT);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 3);
    press_decoded(&mut app, KeyCode::Home, KeyModifiers::ALT);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);
}

// mutant: activate the highlighted tab immediately on alt+home/alt+end, close the picker, reorder/open/close tabs, or ignore the aliases.
// traceability: untraced - R1216-674-TAB-SWITCHER-ALT-HOME-END-02 (#674) Alt+Home and Alt+End keep the switcher open without activating, reordering, opening, or closing tabs until Enter confirms; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1216_674_tsahe_02_aliases_keep_picker_open_until_enter_without_tab_mutation() {
    let (mut app, _dir, paths) = three_dirty_tabs();
    let snap_before = snapshot(&app);
    let gen_before = app.tabs.generation;

    open_switcher_via_palette(&mut app);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 1);

    press_decoded(&mut app, KeyCode::End, KeyModifiers::ALT);
    assert!(app.tabs.switcher.is_some(), "Alt+End must keep picker open");
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);
    assert_eq!(app.tabs.active, 1, "Alt+End must not activate before Enter");
    assert_eq!(app.session.resolved_path(), paths[1]);
    assert_eq!(
        app.tabs.generation, gen_before,
        "no tab activation or reorder"
    );
    assert_eq!(app.tabs.parked.len(), 2, "no tab opened or closed");
    assert_eq!(snapshot(&app), snap_before);

    // Confirmation via Enter activates the Alt+End-highlighted last tab and closes the picker.
    press_decoded(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.tabs.switcher.is_none());
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (2, paths[2].as_path())
    );
    assert_eq!(snapshot(&app), snap_before, "tab order and state preserved");

    // Reopen on tab 2, press Alt+Home, verify no immediate switch, then confirm tab 0 with Enter.
    let gen_at_c = app.tabs.generation;
    open_switcher_via_palette(&mut app);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);
    press_decoded(&mut app, KeyCode::Home, KeyModifiers::ALT);
    assert!(
        app.tabs.switcher.is_some(),
        "Alt+Home must keep picker open"
    );
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (2, paths[2].as_path())
    );
    assert_eq!(app.tabs.generation, gen_at_c);

    press_decoded(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.tabs.switcher.is_none());
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (0, paths[0].as_path())
    );
    assert_eq!(snapshot(&app), snap_before);
}

// mutant: consume alt+home/alt+end when switcher is closed, panic or mutate a one-entry switcher, or alter per-tab source/caret/selection/undo/dirty state while open.
// traceability: untraced - R1216-674-TAB-SWITCHER-ALT-HOME-END-03 (#674) Alt+Home and Alt+End preserve per-tab state, retain closed-switcher editor routing, and keep a one-entry picker valid; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1216_674_tsahe_03_preserves_tab_state_closed_routing_and_one_entry_picker() {
    // Gherkin Scenario 2: one-entry switcher stays at index 0 without document mutation.
    let (mut solo, _solo_dir) = create_test_app("Solo line 1\nSolo line 2\n");
    solo.handle_key("s");
    solo.cursor_row = 1;
    solo.cursor_col = 4;
    solo.selection_anchor_row = Some(0);
    solo.selection_anchor_col = Some(1);
    let solo_snap = snapshot(&solo);
    let doc_key = solo.editor_state.document_key.unwrap();
    solo.tabs.switcher = Some(TabSwitcher {
        generation: solo.tabs.generation,
        original: doc_key,
        entries: vec![SwitcherEntry {
            key: doc_key,
            path: solo.editor_state.path_key.clone(),
            label: bounded_label(solo.session.resolved_path_opt(), 0),
        }],
        selected: 0,
    });
    for code in [KeyCode::End, KeyCode::Home] {
        press_decoded(&mut solo, code, KeyModifiers::ALT);
        assert!(solo.tabs.switcher.is_some(), "one-entry picker stays open");
        assert_eq!(solo.tabs.switcher.as_ref().unwrap().selected(), 0);
        assert_eq!(snapshot(&solo), solo_snap);
    }

    // Multi-tab state preservation while open + closed-switcher routing before and after.
    let (mut app, _dir, paths) = three_dirty_tabs();
    assert!(!app.try_tab_switcher_key("alt+home"));
    assert!(!app.try_tab_switcher_key("alt+end"));

    let open_snap = snapshot(&app);
    assert!(
        open_snap[1].9 .0 > 0 && open_snap[1].9 .1 > 0,
        "undo+redo present"
    );
    open_switcher_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::Home, KeyModifiers::ALT);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);
    assert_eq!(snapshot(&app), open_snap);
    press_decoded(&mut app, KeyCode::End, KeyModifiers::ALT);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);
    assert_eq!(snapshot(&app), open_snap);
    press_decoded(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.tabs.switcher.is_none());

    // With the picker closed, these keys are not claimed by its handler.
    assert!(!app.try_tab_switcher_key("alt+home"));
    assert!(!app.try_tab_switcher_key("alt+end"));
    assert_eq!(snapshot(&app), open_snap);
    assert_eq!(app.session.resolved_path(), paths[1]);

    // Release and higher-priority palette ownership remain unchanged.
    let (mut app, _dir, _) = three_dirty_tabs();
    open_switcher_via_palette(&mut app);
    let before = app.tabs.switcher.as_ref().unwrap().selected();
    for code in [KeyCode::Home, KeyCode::End] {
        let event = Event::Key(KeyEvent::new_with_kind(
            code,
            KeyModifiers::ALT,
            KeyEventKind::Release,
        ));
        assert!(editxr_terminal::decode_event(&event).is_none());
        assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), before);
    }
    app.handle_key("esc");
    app.handle_key("ctrl+p");
    assert!(app.command_palette.is_open());
    press_decoded(&mut app, KeyCode::Home, KeyModifiers::ALT);
    press_decoded(&mut app, KeyCode::End, KeyModifiers::ALT);
    assert!(app.command_palette.is_open());
    assert!(app.tabs.switcher.is_none());
}
