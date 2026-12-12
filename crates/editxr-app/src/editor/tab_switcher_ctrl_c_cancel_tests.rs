//! R1077-674-TSCC-01..03: Ctrl+C dismisses the open tab switcher without activating a tab.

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

// mutant: ignore ctrl+c in try_tab_switcher_key, activate the highlighted entry on ctrl+c, or leave stale notification set.
// traceability: untraced - R1077-674-TSCC-01 (#674) Decoded Ctrl+C (Press and Repeat) dismisses the open tab switcher identically to Esc/Ctrl+G, clearing self.tabs.switcher and self.notification without activating a highlighted non-active tab; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1077_674_tscc_01_ctrl_c_dismisses_open_switcher_like_escape_without_activation() {
    let (mut app, _dir, paths) = three_dirty_tabs();
    let (mut esc_twin, _esc_dir, _esc_paths) = three_dirty_tabs();
    let gen_before = app.tabs.generation;

    // Multi-entry switcher with highlight moved to non-active entry 2: Press Ctrl+C dismisses like Esc twin.
    open_switcher_via_palette(&mut app);
    open_switcher_via_palette(&mut esc_twin);
    press_decoded(&mut app, KeyCode::Down, KeyModifiers::NONE);
    press_decoded(&mut esc_twin, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);
    app.notification = Some("stale switcher notice".to_owned());
    esc_twin.notification = Some("stale switcher notice".to_owned());

    // Release event decodes to None and leaves the open switcher untouched.
    let release_event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Release,
    ));
    assert!(editxr_terminal::decode_event(&release_event).is_none());
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(2)
    );

    assert_eq!(
        press_decoded(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL),
        "ctrl+c"
    );
    press_decoded(&mut esc_twin, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.tabs.switcher.is_none(), "Ctrl+C must dismiss switcher");
    assert!(app.notification.is_none(), "Ctrl+C dismissal clears notice");
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (1, paths[1].as_path())
    );
    assert_eq!(app.tabs.generation, gen_before);
    let (app_s, esc_s) = (snapshot(&app), snapshot(&esc_twin));
    assert_eq!(
        (app_s.0, app_s.1, app_s.3, app_s.4),
        (esc_s.0, esc_s.1, esc_s.3, esc_s.4)
    );

    // Key repeat on moved highlight (entry 0) also dismisses without activating tab 0.
    open_switcher_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);
    app.notification = Some("repeat notice".to_owned());
    assert_eq!(
        press_decoded_kind(
            &mut app,
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            KeyEventKind::Repeat,
        ),
        "ctrl+c"
    );
    assert!(app.tabs.switcher.is_none() && app.notification.is_none());
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (1, paths[1].as_path())
    );

    // One-entry switcher also dismisses cleanly via Ctrl+C without mutating tab state or clipboard.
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
    press_decoded(&mut solo, KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert!(solo.tabs.switcher.is_none() && solo.notification.is_none());
    assert_eq!(snapshot(&solo).5, solo_before.5);
    assert_eq!(solo.clipboard.internal_buffer(), Some("solo clip"));
}

// mutant: activate the highlighted tab on ctrl+c, overwrite clipboard from selection, or mutate document bytes/revision/dirty/caret/selection/full history.
// traceability: untraced - R1077-674-TSCC-02 (#674) Ctrl+C cancellation keeps active tab index, parked tabs, document bytes, revision, dirty state, caret, selection, clipboard, and full undo/redo history unchanged across all open tabs; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1077_674_tscc_02_cancel_preserves_tabs_buffers_clipboard_and_full_history() {
    let (mut app, dir, paths) = three_dirty_tabs();
    let snap_before = snapshot(&app);

    // Control: equal (applied, redoable) lengths with distinct HistoryEntry contents must differ in snapshot.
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

    assert_eq!(
        app.clipboard.internal_buffer(),
        Some("seeded clipboard"),
        "clipboard has distinct pre-existing value before open-switcher Ctrl+C"
    );
    assert_eq!(
        (app.selection_range(), &app.document_bytes()[0..5]),
        (Some((0, 5)), &b"bBeta"[..]),
        "active tab has non-empty selection that open-switcher Ctrl+C must NOT copy"
    );
    assert!(
        snap_before.5[1].10.can_undo() && snap_before.5[1].10.can_redo(),
        "active tab has both undo and redo entries"
    );
    assert!(!snap_before.5[0].4 && !snap_before.5[1].4 && !snap_before.5[2].4);

    // Gherkin Scenario 1: open switcher with non-active tab highlighted, dispatch decoded Ctrl+C (Press and Repeat).
    open_switcher_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::Home, KeyModifiers::NONE);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);
    press_decoded(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);

    assert!(app.tabs.switcher.is_none());
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (1, paths[1].as_path())
    );
    assert_eq!(snapshot(&app), snap_before);

    open_switcher_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::End, KeyModifiers::NONE);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);
    press_decoded_kind(
        &mut app,
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Repeat,
    );
    assert!(app.tabs.switcher.is_none());
    assert_eq!(snapshot(&app), snap_before);

    // Reserved Ctrl+P pass-through from open switcher still closes the switcher and opens the command palette.
    open_switcher_via_palette(&mut app);
    assert!(app.tabs.switcher.is_some());
    press_decoded(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);
    assert!(app.tabs.switcher.is_none() && app.command_palette.is_open());
    press_decoded(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(snapshot(&app), snap_before);
}

// mutant: dismiss or activate on printable c while switcher is open, consume ctrl+c when switcher is closed, or bypass higher-priority modal owners.
// traceability: untraced - R1077-674-TSCC-03 (#674) Ordinary c while the switcher is open remains ignored, closed-switcher Ctrl+C preserves normal editor copy behavior, and higher-priority owners shield an open switcher; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1077_674_tscc_03_printable_c_closed_copy_and_higher_owners_preserved() {
    let (mut app, _dir, paths) = three_dirty_tabs();

    // Closed switcher returns false from try_tab_switcher_key("ctrl+c") and preserves normal Ctrl+C copy behavior.
    assert!(!app.try_tab_switcher_key("ctrl+c"));
    let pre_copy = snapshot(&app);
    assert_eq!(
        (app.selection_range(), &app.document_bytes()[0..5]),
        (Some((0, 5)), &b"bBeta"[..])
    );
    press_decoded(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert!(app.tabs.switcher.is_none());
    assert_eq!(
        app.clipboard.internal_buffer(),
        Some("bBeta"),
        "closed-switcher Ctrl+C must copy the active selection into the clipboard"
    );
    assert_eq!(snapshot(&app).5, pre_copy.5);

    // Open switcher ignores ordinary printable "c" (Press and Repeat) without closing, activating, or inserting into buffer.
    open_switcher_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);
    app.notification = Some("keep notice on c".to_owned());
    let open_tabs_snap = snapshot(&app).5;

    assert_eq!(
        press_decoded(&mut app, KeyCode::Char('c'), KeyModifiers::NONE),
        "c"
    );
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(2),
        "ordinary c must leave the switcher open at the same selection"
    );
    assert_eq!(app.notification.as_deref(), Some("keep notice on c"));
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (1, paths[1].as_path())
    );
    assert_eq!(snapshot(&app).5, open_tabs_snap);

    press_decoded_kind(
        &mut app,
        KeyCode::Char('c'),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    );
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(2)
    );
    assert_eq!(snapshot(&app).5, open_tabs_snap);

    // Higher-priority owners (link_confirmation and recovery_diagnostic) shield the open switcher from Ctrl+C.
    app.link_confirmation = Some((
        "https://example.com".to_owned(),
        app.editor_state.document.revision(),
    ));
    press_decoded(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert!(app.link_confirmation.is_none());
    assert_eq!(app.notification.as_deref(), Some("Open Link cancelled"));
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(2)
    );

    app.recovery_diagnostic = Some("Recovery warning".to_owned());
    press_decoded(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert!(app.recovery_diagnostic.is_none());
    assert_eq!(
        app.tabs.switcher.as_ref().map(TabSwitcher::selected),
        Some(2)
    );
    assert_eq!(snapshot(&app).5, open_tabs_snap);

    // Once higher-priority owners are cleared, Ctrl+C reaches try_tab_switcher_key and cancels without activation.
    press_decoded(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert!(app.tabs.switcher.is_none() && app.notification.is_none());
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (1, paths[1].as_path())
    );
    assert_eq!(snapshot(&app).5, open_tabs_snap);
}
