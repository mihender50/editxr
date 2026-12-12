//! R1076-674-TSLR-01..03: Tab switcher Left and Right move highlight with wrap without activating.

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

fn open_same_path_app(path: &Path) -> EditorApp {
    let (session, doc) = crate::session::Session::open(path).unwrap();
    let opts = crate::cli::OpenOptions {
        path: path.to_path_buf(),
        readonly: false,
        line: None,
        workspace_root: None,
    };
    EditorApp::new(session, &doc, &opts)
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

// mutant: ignore plain left or right in try_tab_switcher_key, swap directions, or clamp instead of wrapping.
// traceability: untraced - R1076-674-TSLR-01 (#674) Plain Left and Right step the open tab switcher highlight identically to Up and Down with wrap and one-entry stability; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1076_674_tslr_01_left_and_right_step_with_wrap_matching_up_and_down() {
    let (mut app_lr, _dir_lr, _paths_lr) = three_dirty_tabs();
    let (mut app_ud, _dir_ud, _paths_ud) = three_dirty_tabs();
    open_switcher_via_palette(&mut app_lr);
    open_switcher_via_palette(&mut app_ud);
    assert_eq!(app_lr.tabs.switcher.as_ref().unwrap().selected(), 1);

    let steps = [
        (KeyCode::Right, KeyCode::Down, KeyEventKind::Press, 2),
        (KeyCode::Right, KeyCode::Down, KeyEventKind::Repeat, 0),
        (KeyCode::Left, KeyCode::Up, KeyEventKind::Press, 2),
        (KeyCode::Left, KeyCode::Up, KeyEventKind::Repeat, 1),
        (KeyCode::Left, KeyCode::Up, KeyEventKind::Press, 0),
    ];
    for (lr, ud, kind, want) in steps {
        press_decoded_kind(&mut app_lr, lr, KeyModifiers::NONE, kind);
        press_decoded_kind(&mut app_ud, ud, KeyModifiers::NONE, kind);
        assert_eq!(app_lr.tabs.switcher.as_ref().unwrap().selected(), want);
        assert_eq!(
            app_lr.tabs.switcher.as_ref().unwrap().selected(),
            app_ud.tabs.switcher.as_ref().unwrap().selected()
        );
        assert_eq!(app_lr.tab_switcher_lines(40), app_ud.tab_switcher_lines(40));
    }

    // One-entry switcher stays open at index 0 on both Left and Right without mutating state.
    let (mut solo, _solo_dir) = create_test_app("Solo e\u{301}\nrow two\n");
    solo.handle_key("s");
    open_switcher_via_palette(&mut solo);
    press_decoded(&mut solo, KeyCode::Esc, KeyModifiers::NONE);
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
    let solo_before = snapshot(&solo);
    for code in [KeyCode::Left, KeyCode::Right] {
        press_decoded(&mut solo, code, KeyModifiers::NONE);
        assert_eq!(
            solo.tabs.switcher.as_ref().map(TabSwitcher::selected),
            Some(0)
        );
        assert_eq!(snapshot(&solo), solo_before);
    }
}

// mutant: activate, reorder, close, save, or mutate any active or parked tab state on Left or Right before Enter.
// traceability: untraced - R1076-674-TSLR-02 (#674) Moving the switcher highlight with Left or Right preserves active/parked identities, source, dirty flags, revisions, selections, and undo/redo until Enter; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1076_674_tslr_02_highlight_moves_preserve_all_active_and_parked_tab_state() {
    let (mut app, dir, paths) = three_dirty_tabs();
    let snap_before = snapshot(&app);
    let gen_before = app.tabs.generation;
    assert!(snap_before[1].9.can_undo() && snap_before[1].9.can_redo());
    assert!(!snap_before[0].4 && !snap_before[1].4 && !snap_before[2].4);

    // P2-1 control: equal (applied, redoable) lengths with distinct HistoryEntry contents must differ.
    let shared_path = dir.write("hist-probe.md", b"Seed\n");
    let mut twin_a = open_same_path_app(&shared_path);
    let mut twin_b = open_same_path_app(&shared_path);
    twin_b.editor_state.document_key = twin_a.editor_state.document_key;
    for key in ["b", "!", "ctrl+z"] {
        twin_a.handle_key(key);
    }
    for key in ["b", "?", "ctrl+z"] {
        twin_b.handle_key(key);
    }
    assert_ne!(snapshot(&twin_a), snapshot(&twin_b));

    open_switcher_via_palette(&mut app);
    for (code, want) in [
        (KeyCode::Right, 2),
        (KeyCode::Right, 0),
        (KeyCode::Left, 2),
        (KeyCode::Left, 1),
        (KeyCode::Left, 0),
    ] {
        press_decoded(&mut app, code, KeyModifiers::NONE);
        assert_eq!(
            app.tabs.switcher.as_ref().map(TabSwitcher::selected),
            Some(want)
        );
        assert_eq!(
            (app.tabs.active, app.session.resolved_path()),
            (1, paths[1].as_path())
        );
        assert_eq!(
            (app.tabs.parked.len(), app.tabs.generation),
            (2, gen_before)
        );
        assert!(app.tabs.closing.is_none() && app.tabs.open_prompt.is_none());
        assert_eq!(snapshot(&app), snap_before);
    }

    // Enter confirms the Left-selected first entry while preserving every tab's content and history.
    press_decoded(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.tabs.switcher.is_none());
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (0, paths[0].as_path())
    );
    assert_eq!(snapshot(&app), snap_before);
}

// mutant: bypass switcher_is_current on Enter, consume plain arrows when switcher is closed, or break Alt/reorder/digit/cancel/reserved routes.
// traceability: untraced - R1076-674-TSLR-03 (#674) Enter after Left/Right retains generation currentness checks and closed-picker arrows, Alt arrows, reorder, digit/letter, cancel, and reserved routes remain intact; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1076_674_tslr_03_enter_currentness_stale_refusal_and_other_routes_preserved() {
    let (mut app, _dir, paths) = three_dirty_tabs();
    assert!(!app.try_tab_switcher_key("left"));
    assert!(!app.try_tab_switcher_key("right"));

    // Closed switcher: plain Right/Left move the caret and Shift+Right extends selection.
    app.selection_anchor_row = None;
    app.selection_anchor_col = None;
    app.cursor_row = 0;
    app.cursor_col = 0;
    press_decoded(&mut app, KeyCode::Right, KeyModifiers::NONE);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 1));
    press_decoded(&mut app, KeyCode::Left, KeyModifiers::NONE);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    press_decoded(&mut app, KeyCode::Right, KeyModifiers::SHIFT);
    assert_eq!(app.selection_range(), Some((0, 1)));

    // Alt+Left cycles tabs, digit/j/k/Ctrl+G/Ctrl+P routes remain intact, and higher-priority diagnostic wins first.
    press_decoded(&mut app, KeyCode::Left, KeyModifiers::ALT);
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (0, paths[0].as_path())
    );
    open_switcher_via_palette(&mut app);
    app.recovery_diagnostic = Some("diag".to_owned());
    press_decoded(&mut app, KeyCode::Right, KeyModifiers::NONE);
    assert!(app.recovery_diagnostic.is_none());
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(0)
    );
    press_decoded(&mut app, KeyCode::Char('2'), KeyModifiers::NONE);
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(1)
    );
    press_decoded(&mut app, KeyCode::Char('c'), KeyModifiers::ALT);
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(2)
    );
    press_decoded(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert!(app.tabs.switcher.is_none());

    // Stale-generation twin refuses Enter after Left/Right without switching or altering tabs.
    let (mut stale, _sdir, spaths) = three_dirty_tabs();
    stale.handle_key("alt+1");
    open_switcher_via_palette(&mut stale);
    let stale_before = snapshot(&stale);
    stale.tabs.generation = stale.tabs.generation.wrapping_add(1);
    press_decoded(&mut stale, KeyCode::Left, KeyModifiers::NONE);
    assert_eq!(
        stale.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(2)
    );
    press_decoded(&mut stale, KeyCode::Enter, KeyModifiers::NONE);
    assert!(stale.tabs.switcher.is_none());
    assert_eq!(
        stale.notification.as_deref(),
        Some("Switch Tab cancelled: tabs changed")
    );
    assert_eq!(
        (stale.tabs.active, stale.session.resolved_path()),
        (0, spaths[0].as_path())
    );
    assert_eq!(snapshot(&stale), stale_before);

    // Current picker activates highlighted entry after decoded Right + Enter.
    open_switcher_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::Right, KeyModifiers::NONE);
    press_decoded(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.tabs.switcher.is_none());
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (1, paths[1].as_path())
    );
}
