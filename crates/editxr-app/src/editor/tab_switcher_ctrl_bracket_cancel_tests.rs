//! R1178-674-TSCB-01..03: Decoded Ctrl+[ (Press and Repeat) dismisses the open Tab Switcher
//! with exact Esc cancellation postconditions without activating its selection.

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{DocumentKey, ExitPhase, PathKey};
use editxr_document::{BufferRevision, History};

use super::super::modal_editing::Mode;
use super::super::tests::create_test_app;
use super::super::EditorApp;
use super::{bounded_label, SwitcherEntry, TabSwitcher};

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

#[derive(Debug, PartialEq, Eq)]
struct TabSnap {
    document_key: Option<DocumentKey>,
    path_key: Option<PathKey>,
    resolved_path: PathBuf,
    bytes: Vec<u8>,
    is_clean: bool,
    revisions: (BufferRevision, BufferRevision),
    caret: (usize, usize),
    selection_anchor: (Option<usize>, Option<usize>),
    selection_range: Option<(usize, usize)>,
    scroll: (usize, bool),
    save_ownership: (bool, bool, bool, bool),
    history: History,
}

#[derive(Debug, PartialEq, Eq)]
struct AppSnap {
    active: usize,
    parked_len: usize,
    generation: u64,
    closed_history: Vec<PathBuf>,
    clipboard: Option<String>,
    notification: Option<String>,
    modal_mode: Mode,
    tabs: Vec<TabSnap>,
}

fn snapshot(app: &EditorApp) -> AppSnap {
    let tabs = (0..=app.tabs.parked.len())
        .map(|i| {
            let tab = app.tab_at(i).unwrap();
            let st = &tab.editor_state;
            TabSnap {
                document_key: st.document_key,
                path_key: st.path_key.clone(),
                resolved_path: tab.session.resolved_path().to_path_buf(),
                bytes: tab.document_bytes(),
                is_clean: st.document.is_clean(),
                revisions: (st.document.revision(), st.document.saved_revision()),
                caret: (tab.cursor_row, tab.cursor_col),
                selection_anchor: (tab.selection_anchor_row, tab.selection_anchor_col),
                selection_range: tab.selection_range(),
                scroll: (tab.scroll_offset, tab.user_scrolled),
                save_ownership: (
                    st.pending_save,
                    st.save_flight.is_some(),
                    st.identity_check.is_some(),
                    tab.parked_save.is_some(),
                ),
                history: st.document.history().clone(),
            }
        })
        .collect();
    AppSnap {
        active: app.tabs.active,
        parked_len: app.tabs.parked.len(),
        generation: app.tabs.generation,
        closed_history: app.tabs.closed.clone(),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        notification: app.notification.clone(),
        modal_mode: app.modal_editing.mode,
        tabs,
    }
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

    let closed_seed = dir.write("closed-history.md", b"closed\n");
    app.tabs.closed.push(closed_seed);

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

fn enable_modal_insert(app: &mut EditorApp) {
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    app.handle_key("enter");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    app.handle_key("i");
    assert_eq!(app.modal_editing.mode, Mode::Insert);
}

fn assert_esc_twin_parity(app_s: &AppSnap, esc_s: &AppSnap) {
    assert_eq!(
        (
            app_s.active,
            app_s.parked_len,
            app_s.generation,
            &app_s.clipboard,
            &app_s.notification
        ),
        (
            esc_s.active,
            esc_s.parked_len,
            esc_s.generation,
            &esc_s.clipboard,
            &esc_s.notification
        )
    );
    for (tab_a, tab_e) in app_s.tabs.iter().zip(esc_s.tabs.iter()) {
        assert_eq!(
            tab_a.document_key.map(|k| k.open_generation),
            tab_e.document_key.map(|k| k.open_generation)
        );
        assert_eq!(tab_a.bytes, tab_e.bytes);
        assert_eq!(tab_a.is_clean, tab_e.is_clean);
        assert_eq!(tab_a.revisions, tab_e.revisions);
        assert_eq!(tab_a.caret, tab_e.caret);
        assert_eq!(tab_a.selection_anchor, tab_e.selection_anchor);
        assert_eq!(tab_a.selection_range, tab_e.selection_range);
        assert_eq!(tab_a.scroll, tab_e.scroll);
        assert_eq!(tab_a.save_ownership, tab_e.save_ownership);
        assert_eq!(tab_a.history, tab_e.history);
    }
}

fn assert_solo_switcher_ctrl_bracket_cancel() {
    let (mut solo, _solo_dir) = create_test_app("Solo tab\nline 2\n");
    solo.handle_key("x");
    solo.clipboard.set_internal_buffer("solo clip");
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
    press_decoded(&mut solo, KeyCode::Char('['), KeyModifiers::CONTROL);
    assert!(solo.tabs.switcher.is_none() && solo.notification.is_none());
    assert_eq!(snapshot(&solo).tabs, solo_before.tabs);
    assert_eq!(solo.clipboard.internal_buffer(), Some("solo clip"));
}

fn assert_closed_modal_and_typing_controls(app: &mut EditorApp, active_path: &Path) {
    assert!(!app.try_tab_switcher_key("ctrl+["));
    let before_typing = snapshot(app);
    assert_eq!(
        press_decoded(app, KeyCode::Char('['), KeyModifiers::NONE),
        "["
    );
    assert!(
        app.document_bytes().starts_with("[ 漢字".as_bytes()),
        "printable '[' while switcher is closed must retain ordinary typing"
    );
    app.handle_key("ctrl+z");
    assert_eq!(app.document_bytes(), before_typing.tabs[1].bytes);

    enable_modal_insert(app);
    let modal_insert_snap = snapshot(app);
    assert_eq!(modal_insert_snap.modal_mode, Mode::Insert);
    assert_eq!(
        press_decoded(app, KeyCode::Char('['), KeyModifiers::CONTROL),
        "ctrl+["
    );
    assert_eq!(
        app.modal_editing.mode,
        Mode::Normal,
        "closed switcher must preserve modal Insert -> Normal route on Ctrl+["
    );
    assert!(app.tabs.switcher.is_none() && app.tabs.open_prompt.is_none());
    assert_eq!(
        (
            app.tabs.active,
            app.tabs.parked.len(),
            app.tabs.generation,
            app.session.resolved_path()
        ),
        (
            modal_insert_snap.active,
            modal_insert_snap.parked_len,
            modal_insert_snap.generation,
            active_path
        )
    );
    assert_eq!(app.clipboard.internal_buffer(), Some("seeded clipboard"));

    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    app.handle_key("enter");
    assert_eq!(app.modal_editing.mode, Mode::Disabled);
    let disabled_snap = snapshot(app);
    press_decoded(app, KeyCode::Char('['), KeyModifiers::CONTROL);
    assert_eq!(snapshot(app), disabled_snap);
}

fn assert_higher_owner_shields(
    app: &mut EditorApp,
    open_tabs_snap: &[TabSnap],
    active_path: &Path,
) {
    app.link_confirmation = Some((
        "https://example.com".to_owned(),
        app.editor_state.document.revision(),
    ));
    press_decoded(app, KeyCode::Char('['), KeyModifiers::CONTROL);
    assert!(
        app.link_confirmation.is_some(),
        "active link_confirmation owns priority modal input above the Tab Switcher"
    );
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(2),
        "higher-priority link_confirmation must shield the open Tab Switcher from Ctrl+["
    );
    assert_eq!(snapshot(app).tabs, open_tabs_snap);
    app.link_confirmation = None;

    app.recovery_diagnostic = Some("Recovery warning".to_owned());
    press_decoded(app, KeyCode::Char('['), KeyModifiers::CONTROL);
    assert!(
        app.recovery_diagnostic.is_none(),
        "recovery_diagnostic consumes first Ctrl+[ above the Tab Switcher"
    );
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(2),
        "higher-priority recovery_diagnostic must shield the open Tab Switcher from Ctrl+["
    );
    assert_eq!(snapshot(app).tabs, open_tabs_snap);
    assert_eq!(app.clipboard.internal_buffer(), Some("seeded clipboard"));

    press_decoded(app, KeyCode::Char('['), KeyModifiers::CONTROL);
    assert!(app.tabs.switcher.is_none() && app.notification.is_none());
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (1, active_path)
    );
    assert_eq!(snapshot(app).tabs, open_tabs_snap);
    assert_eq!(app.clipboard.internal_buffer(), Some("seeded clipboard"));
}

fn assert_reserved_and_enter_currentness_controls() {
    let (mut app, _dir, paths) = three_dirty_tabs();
    let snap_before = snapshot(&app);

    open_switcher_via_palette(&mut app);
    assert!(app.tabs.switcher.is_some());
    press_decoded(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);
    assert!(app.tabs.switcher.is_none() && app.command_palette.is_open());
    press_decoded(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(snapshot(&app), snap_before);

    open_switcher_via_palette(&mut app);
    assert!(app.tabs.switcher.is_some());
    press_decoded(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
    assert!(app.tabs.switcher.is_none());
    assert!(matches!(app.exit_phase, ExitPhase::DirtyExit(_)));
    press_decoded(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(app.exit_phase, ExitPhase::Editing);

    let (mut save_app, _sdir, _spaths) = three_dirty_tabs();
    open_switcher_via_palette(&mut save_app);
    assert!(save_app.tabs.switcher.is_some());
    press_decoded(&mut save_app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    assert!(save_app.tabs.switcher.is_none());
    assert!(
        save_app.editor_state.pending_save || save_app.editor_state.save_flight.is_some(),
        "reserved Ctrl+S must leave the switcher and enter the save guard once"
    );

    open_switcher_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);
    app.tabs.generation += 1;
    press_decoded(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.tabs.switcher.is_none());
    assert_eq!(
        app.notification.as_deref(),
        Some("Switch Tab cancelled: tabs changed")
    );
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (1, paths[1].as_path())
    );

    open_switcher_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);
    press_decoded(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.tabs.switcher.is_none());
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (2, paths[2].as_path())
    );
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::try_tab_switcher_key (M1 remove "ctrl+[" from the real cancellation arm; M2 route "ctrl+[" through Enter activation).
// traceability: untraced - TSCB-01 TSCB-02 (#674) decoded Ctrl+[ (Press and Repeat) dismisses the open Tab Switcher with exact Esc parity (switcher=None, notification=None) without activating a highlighted dirty tab, preserving every active and parked document's DocumentKey/PathKey, source, revision/saved_revision, dirty state, full undo/redo History, caret, selection, scroll, save ownership, tab count/order, closed-path history, and clipboard; post-v1 #674 slice outside features.yaml.
#[test]
fn r1178_tscb_01_cancel_matches_escape() {
    let (mut app, dir, paths) = three_dirty_tabs();
    let (mut esc_twin, _esc_dir, _esc_paths) = three_dirty_tabs();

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

    let snap_before = snapshot(&app);
    let gen_before = app.tabs.generation;
    assert_eq!(app.clipboard.internal_buffer(), Some("seeded clipboard"));
    assert_eq!(
        (app.selection_range(), &app.document_bytes()[0..5]),
        (Some((0, 5)), &b"bBeta"[..])
    );
    assert!(
        snap_before.tabs[1].history.can_undo() && snap_before.tabs[1].history.can_redo(),
        "active tab has both undo and redo entries"
    );
    assert!(
        !snap_before.tabs[0].is_clean
            && !snap_before.tabs[1].is_clean
            && !snap_before.tabs[2].is_clean
    );
    assert_eq!(snap_before.closed_history.len(), 1);

    open_switcher_via_palette(&mut app);
    open_switcher_via_palette(&mut esc_twin);
    press_decoded(&mut app, KeyCode::Down, KeyModifiers::NONE);
    press_decoded(&mut esc_twin, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);
    app.notification = Some("stale switcher notice".to_owned());
    esc_twin.notification = Some("stale switcher notice".to_owned());

    assert_eq!(
        press_decoded(&mut app, KeyCode::Char('['), KeyModifiers::CONTROL),
        "ctrl+["
    );
    press_decoded(&mut esc_twin, KeyCode::Esc, KeyModifiers::NONE);

    assert!(
        app.tabs.switcher.is_none(),
        "Ctrl+[ Press must dismiss the open Tab Switcher"
    );
    assert_eq!(
        (
            app.editor_state.document_key,
            app.tabs.active,
            app.session.resolved_path()
        ),
        (
            snap_before.tabs[1].document_key,
            1,
            paths[1].as_path()
        ),
        "Ctrl+[ must preserve active DocumentKey and tab order without activating the highlighted tab"
    );
    assert!(
        app.notification.is_none(),
        "Ctrl+[ dismissal must clear notification like Esc"
    );
    assert_eq!(app.tabs.generation, gen_before);
    assert_eq!(snapshot(&app), snap_before);
    assert_esc_twin_parity(&snapshot(&app), &snapshot(&esc_twin));

    open_switcher_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::Home, KeyModifiers::NONE);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);
    app.notification = Some("repeat switcher notice".to_owned());
    assert_eq!(
        press_decoded_kind(
            &mut app,
            KeyCode::Char('['),
            KeyModifiers::CONTROL,
            KeyEventKind::Repeat,
        ),
        "ctrl+["
    );
    assert!(app.tabs.switcher.is_none() && app.notification.is_none());
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (1, paths[1].as_path())
    );
    assert_eq!(snapshot(&app), snap_before);

    assert_solo_switcher_ctrl_bracket_cancel();
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::try_tab_switcher_key (M3 also cancel on printable "["; or M1 omit "ctrl+[" from cancellation arm).
// traceability: untraced - TSCB-01 TSCB-03 (#674) Release produces no dispatched key, printable "[" leaves an open switcher open and types normally when closed, closed switcher preserves modal Insert->Normal routing on Ctrl+[, higher-priority owners shield an open switcher, and reserved Ctrl+S/Q/P and Enter currentness guards remain unchanged; post-v1 #674 slice outside features.yaml.
#[test]
fn r1178_tscb_02_decode_and_owner_controls() {
    let (mut app, _dir, paths) = three_dirty_tabs();

    for modifiers in [KeyModifiers::CONTROL, KeyModifiers::NONE] {
        let release_event = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('['),
            modifiers,
            KeyEventKind::Release,
        ));
        assert!(editxr_terminal::decode_event(&release_event).is_none());
    }

    assert_closed_modal_and_typing_controls(&mut app, &paths[1]);

    open_switcher_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);
    app.notification = Some("keep notice on [".to_owned());
    let open_tabs_snap = snapshot(&app).tabs;

    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        assert_eq!(
            press_decoded_kind(&mut app, KeyCode::Char('['), KeyModifiers::NONE, kind),
            "["
        );
        assert_eq!(
            app.tabs.switcher.as_ref().map(TabSwitcher::selected),
            Some(2),
            "printable '[' ({kind:?}) must leave the open Tab Switcher open at the same selection"
        );
        assert_eq!(app.notification.as_deref(), Some("keep notice on ["));
        assert_eq!(
            (app.tabs.active, app.session.resolved_path()),
            (1, paths[1].as_path())
        );
        assert_eq!(snapshot(&app).tabs, open_tabs_snap);
        assert_eq!(app.clipboard.internal_buffer(), Some("seeded clipboard"));
    }

    assert_higher_owner_shields(&mut app, &open_tabs_snap, &paths[1]);
    assert_reserved_and_enter_currentness_controls();
}
