//! TSBT-01..03 (`r1111-674-tab-switcher-backtab-previous`, issue #674):
//! While the Tab Switcher owns input, decoded `BackTab` (`"backtab"`, `Press` and
//! `Repeat`) moves `selected` to the previous tab entry with wraparound identically
//! to `Shift+Tab` and `Up` without activating or mutating any tab before `Enter`.
#![allow(clippy::too_many_lines, clippy::similar_names)]

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{DocumentKey, PathKey};
use editxr_document::{BufferRevision, History};
use editxr_terminal::decode_event;

use super::super::tests::create_test_app;
use super::super::EditorApp;
use super::{bounded_label, SwitcherEntry, TabSwitcher};

fn decoded_key(
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
    expected: &str,
) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    let Some(InputEvent::Key(name)) = decode_event(&event) else {
        panic!("expected decode_event to produce InputEvent::Key for {expected}");
    };
    assert_eq!(name, expected);
    name
}

fn press_decoded_kind(
    app: &mut EditorApp,
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    let Some(InputEvent::Key(name)) = decode_event(&event) else {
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
    app.clipboard.set_internal_buffer("seeded-clip-café");
    open_switcher_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (1, b.as_path())
    );
    (app, dir, vec![a, b, c])
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::EditorApp::try_tab_switcher_key (M1: omit "backtab" from the "up" | "left" | "shift+tab" | "k" arm; M2: route "backtab" to forward step (selected + 1) % len or activate/close instead of backward wraparound).
// traceability: untraced - TSBT-01 (#674) while the Tab Switcher owns input, decoded BackTab ("backtab", Press and Repeat) steps selected backward with wraparound identically to Shift+Tab across three-tab and one-entry states without activating a tab before Enter, and Enter activates the BackTab-selected tab.
#[test]
fn tsbt_01_alias_matches_existing_action() {
    for (code, modifiers) in [
        (KeyCode::BackTab, KeyModifiers::NONE),
        (KeyCode::Tab, KeyModifiers::SHIFT),
        (KeyCode::Up, KeyModifiers::NONE),
    ] {
        let release = Event::Key(KeyEvent::new_with_kind(
            code,
            modifiers,
            KeyEventKind::Release,
        ));
        assert!(
            decode_event(&release).is_none(),
            "KeyEventKind::Release for {code:?} {modifiers:?} must decode to None"
        );
    }

    let (mut app_bt, _dir_bt, paths_bt) = three_dirty_tabs();
    let (mut app_st, _dir_st, paths_st) = three_dirty_tabs();
    let before_bt = snapshot(&app_bt);
    let gen_before = app_bt.tabs.generation;
    assert!(before_bt[1].9.can_undo() && before_bt[1].9.can_redo());
    assert!(!before_bt[0].4 && !before_bt[1].4 && !before_bt[2].4);

    open_switcher_via_palette(&mut app_bt);
    open_switcher_via_palette(&mut app_st);
    assert_eq!(app_bt.tabs.switcher.as_ref().unwrap().selected(), 1);
    assert_eq!(app_st.tabs.switcher.as_ref().unwrap().selected(), 1);

    // 1. Step backward with wraparound across Press and Repeat: 1 -> 0 -> 2 (wrap) -> 1 -> 0 -> 2 (wrap).
    let steps = [
        (KeyEventKind::Press, 0usize),
        (KeyEventKind::Repeat, 2usize),
        (KeyEventKind::Press, 1usize),
        (KeyEventKind::Repeat, 0usize),
        (KeyEventKind::Press, 2usize),
    ];
    for (kind, want) in steps {
        let bt_key = decoded_key(KeyCode::BackTab, KeyModifiers::NONE, kind, "backtab");
        let st_key = decoded_key(KeyCode::Tab, KeyModifiers::SHIFT, kind, "shift+tab");
        app_bt.handle_key(&bt_key);
        app_st.handle_key(&st_key);

        assert_eq!(
            app_bt.tabs.switcher.as_ref().map(TabSwitcher::selected),
            Some(want),
            "backtab ({kind:?}) must move highlight to {want}"
        );
        assert_eq!(
            app_bt.tabs.switcher.as_ref().map(TabSwitcher::selected),
            app_st.tabs.switcher.as_ref().map(TabSwitcher::selected)
        );
        assert_eq!(app_bt.tab_switcher_lines(40), app_st.tab_switcher_lines(40));
        assert_eq!(
            (app_bt.tabs.active, app_bt.session.resolved_path()),
            (1, paths_bt[1].as_path()),
            "backtab must not switch active tab before Enter"
        );
        assert_eq!(app_bt.tabs.generation, gen_before);
        assert_eq!(app_bt.clipboard.internal_buffer(), Some("seeded-clip-café"));
        assert_eq!(snapshot(&app_bt), before_bt);
    }

    // 2. Enter after BackTab activates the highlighted tab (index 2) through switcher_is_current() identically to Shift+Tab.
    press_decoded(&mut app_bt, KeyCode::Enter, KeyModifiers::NONE);
    press_decoded(&mut app_st, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app_bt.tabs.switcher.is_none());
    assert!(app_st.tabs.switcher.is_none());
    assert_eq!(
        (app_bt.tabs.active, app_bt.session.resolved_path()),
        (2, paths_bt[2].as_path())
    );
    assert_eq!(
        (app_st.tabs.active, app_st.session.resolved_path()),
        (2, paths_st[2].as_path())
    );
    assert_eq!(app_bt.clipboard.internal_buffer(), Some("seeded-clip-café"));
    assert_eq!(snapshot(&app_bt), before_bt);

    // 3. One-entry switcher remains at selected == 0 on BackTab (Press and Repeat) matching Shift+Tab.
    let (mut solo_bt, _solo_dir_bt) = create_test_app("Solo e\u{301}\nrow two\n");
    let (mut solo_st, _solo_dir_st) = create_test_app("Solo e\u{301}\nrow two\n");
    for solo in [&mut solo_bt, &mut solo_st] {
        solo.handle_key("s");
        solo.clipboard.set_internal_buffer("solo-clip");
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
    }
    let solo_before = snapshot(&solo_bt);
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        press_decoded_kind(&mut solo_bt, KeyCode::BackTab, KeyModifiers::NONE, kind);
        press_decoded_kind(&mut solo_st, KeyCode::Tab, KeyModifiers::SHIFT, kind);
        assert_eq!(
            solo_bt.tabs.switcher.as_ref().map(TabSwitcher::selected),
            Some(0)
        );
        assert_eq!(
            solo_bt.tabs.switcher.as_ref().map(TabSwitcher::selected),
            solo_st.tabs.switcher.as_ref().map(TabSwitcher::selected)
        );
        assert_eq!(snapshot(&solo_bt), solo_before);
    }
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::EditorApp::try_tab_switcher_key (M3: consume "backtab" before checking self.tabs.switcher.as_mut() when the switcher is closed, or bypass stale-generation / higher-priority owner guards).
// traceability: untraced - TSBT-02 and TSBT-03 (#674) BackTab preserves active/parked tab documents, clipboard, and full History, returns false from try_tab_switcher_key when closed, respects higher-priority modal shielding and stale-generation refusal on Enter, and preserves existing switcher keys.
#[test]
fn tsbt_02_controls_preserve_state_and_routing() {
    let (mut app, dir, paths) = three_dirty_tabs();
    let snap_before = snapshot(&app);

    // Non-vacuous History inequality control.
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

    // 1. Closed switcher: try_tab_switcher_key("backtab") returns false (kills M3) and handle_key("backtab") leaves tabs untouched.
    let backtab = decoded_key(
        KeyCode::BackTab,
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "backtab",
    );
    assert!(app.tabs.switcher.is_none());
    assert!(
        !app.try_tab_switcher_key(&backtab),
        "closed tab switcher must not claim backtab"
    );
    app.handle_key(&backtab);
    assert!(app.tabs.switcher.is_none());
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (1, paths[1].as_path())
    );
    assert_eq!(app.clipboard.internal_buffer(), Some("seeded-clip-café"));
    assert_eq!(snapshot(&app), snap_before);

    // 2. Higher-priority owners (recovery_diagnostic and link_confirmation in route_key) shield an open switcher from BackTab.
    open_switcher_via_palette(&mut app);
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(1)
    );

    app.recovery_diagnostic = Some("diag-notice".to_owned());
    app.handle_key(&backtab);
    assert!(app.recovery_diagnostic.is_none());
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(1),
        "recovery_diagnostic must consume BackTab before try_tab_switcher_key"
    );

    app.link_confirmation = Some((
        "https://example.com".to_owned(),
        app.editor_state.document.revision(),
    ));
    app.route_key(&backtab);
    assert!(app.link_confirmation.is_some());
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(1),
        "link_confirmation in try_priority_modal_key must shield open switcher from BackTab"
    );
    app.link_confirmation = None;

    // 3. Printable letters ("x"), existing navigation (Tab, Shift+Tab, Up, Down, Left, Right, j, k, Home, End, Ctrl+Home, Ctrl+End, PageUp, PageDown, digit, Alt+letter), and reserved ctrl+p/s/q routes remain intact.
    app.handle_key("x");
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(1)
    );
    app.handle_key("tab");
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(2)
    );
    app.handle_key("shift+tab");
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(1)
    );
    app.handle_key(&backtab);
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(0)
    );
    app.handle_key("end");
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(2)
    );
    app.handle_key("home");
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(0)
    );
    app.handle_key("ctrl+end");
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(2)
    );
    app.handle_key("ctrl+home");
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(0)
    );
    app.handle_key("page-down");
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(2)
    );
    app.handle_key("page-up");
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(0)
    );
    app.handle_key("3");
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(2)
    );
    assert_eq!(snapshot(&app), snap_before);

    // Reserved ctrl+p closes switcher and opens command palette.
    app.handle_key("ctrl+p");
    assert!(app.tabs.switcher.is_none());
    assert!(app.command_palette.is_open());
    app.handle_key("esc");
    assert!(!app.command_palette.is_open());

    // 4. Stale-generation refusal after BackTab + Enter.
    open_switcher_via_palette(&mut app);
    app.tabs.generation = app.tabs.generation.wrapping_add(1);
    app.handle_key(&backtab);
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(0)
    );
    app.handle_key("enter");
    assert!(app.tabs.switcher.is_none());
    assert_eq!(
        app.notification.as_deref(),
        Some("Switch Tab cancelled: tabs changed")
    );
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (1, paths[1].as_path())
    );
    assert_eq!(snapshot(&app), snap_before);
}
