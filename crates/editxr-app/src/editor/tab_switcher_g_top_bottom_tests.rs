//! R1214-659-TSGB-01..03: g and G jump the tab switcher highlight.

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

fn four_dirty_tabs() -> (EditorApp, crate::testutil::ScratchDir, Vec<PathBuf>) {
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

    let c_raw = dir.write("gamma.txt", b"Gamma\nrow two\nrow three\n");
    open_from_palette(&mut app, &c_raw);
    let c = std::fs::canonicalize(&c_raw).unwrap();
    app.handle_key("c");
    app.scroll_offset = 1;

    let d_raw = dir.write("delta.md", b"Delta\nrow two\nrow three\n");
    open_from_palette(&mut app, &d_raw);
    let d = std::fs::canonicalize(&d_raw).unwrap();
    app.handle_key("d");

    app.handle_key("alt+2");
    app.clipboard.set_internal_buffer("seeded clipboard");
    open_switcher_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (1, b.as_path())
    );
    (app, dir, vec![a, b, c, d])
}

// mutant: remove g or G, swap their destinations, or step instead of clamping.
// traceability: untraced - TSGB-01 (#659) decoded g/G press and repeat jump to first/last without activation; post-v1 roadmap slice outside features.yaml.
#[test]
fn tsgb_01_g_and_g_jump_to_first_and_last_entries_via_decode_event() {
    let (mut app, _dir, paths) = four_dirty_tabs();
    open_switcher_via_palette(&mut app);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 1);
    for (ch, modifiers, kind, expected) in [
        ('G', KeyModifiers::SHIFT, KeyEventKind::Press, 3),
        ('g', KeyModifiers::NONE, KeyEventKind::Press, 0),
        ('G', KeyModifiers::SHIFT, KeyEventKind::Repeat, 3),
        ('g', KeyModifiers::NONE, KeyEventKind::Repeat, 0),
    ] {
        assert_eq!(
            press_decoded_kind(&mut app, KeyCode::Char(ch), modifiers, kind),
            ch.to_string()
        );
        assert_eq!(
            app.tabs.switcher.as_ref().unwrap().selected(),
            expected,
            "{ch} {kind:?}"
        );
        assert_eq!(
            (app.tabs.active, app.session.resolved_path()),
            (1, paths[1].as_path())
        );
    }
    press_decoded(&mut app, KeyCode::End, KeyModifiers::NONE);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 3);
    press_decoded(&mut app, KeyCode::Home, KeyModifiers::NONE);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);
    press_decoded(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.tabs.switcher.is_none());
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (0, paths[0].as_path())
    );
}

// mutant: activate or dismiss immediately, or mutate document, history, caret, clipboard, or tab order on either jump.
// traceability: untraced - TSGB-02 (#659) g/G preserve every tab and clipboard until Enter activates the selected entry; post-v1 roadmap slice outside features.yaml.
#[test]
fn tsgb_02_g_and_g_keep_picker_open_and_preserve_tabs_document_and_history() {
    let (mut app, _dir, paths) = four_dirty_tabs();
    open_switcher_via_palette(&mut app);
    let before = snapshot(&app);
    assert!(!before.5[1].10.applied().is_empty() && !before.5[1].10.redoable().is_empty());
    assert!(before.5.iter().all(|tab| !tab.4));
    for (ch, mods, selected) in [('g', KeyModifiers::NONE, 0), ('G', KeyModifiers::SHIFT, 3)] {
        press_decoded(&mut app, KeyCode::Char(ch), mods);
        assert!(app.tabs.switcher.is_some(), "jump must leave picker open");
        assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), selected);
        assert_eq!(
            snapshot(&app),
            before,
            "jump must preserve all tabs and clipboard"
        );
    }
    press_decoded(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.tabs.switcher.is_none());
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (3, paths[3].as_path())
    );
}

// mutant: misroute one-entry, Ctrl/Alt/Release/higher-owner keys, or consume g/G when the switcher is closed.
// traceability: untraced - TSGB-03 (#659) one-tab boundaries and decoded controls preserve existing routes; post-v1 roadmap slice outside features.yaml.
#[test]
fn tsgb_03_single_entry_ctrl_g_alt_g_higher_owners_and_closed_switcher_controls() {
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
    for (ch, mods) in [('g', KeyModifiers::NONE), ('G', KeyModifiers::SHIFT)] {
        press_decoded(&mut solo, KeyCode::Char(ch), mods);
        assert_eq!(solo.tabs.switcher.as_ref().unwrap().selected(), 0);
    }
    press_decoded(&mut solo, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert!(solo.tabs.switcher.is_none());

    let (mut app, _dir, paths) = four_dirty_tabs();
    open_switcher_via_palette(&mut app);
    for ch in ['g', 'G'] {
        let release = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char(ch),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        assert!(editxr_terminal::decode_event(&release).is_none());
        assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 1);
    }
    app.link_confirmation = Some((
        "https://example.com".to_owned(),
        app.editor_state.document.revision(),
    ));
    press_decoded(&mut app, KeyCode::Char('G'), KeyModifiers::SHIFT);
    assert!(app.link_confirmation.is_some());
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 1);
    app.link_confirmation = None;
    assert_eq!(
        press_decoded(&mut app, KeyCode::Char('g'), KeyModifiers::ALT),
        "alt+g"
    );
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);
    press_decoded(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert!(app.tabs.switcher.is_none());
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (1, paths[1].as_path())
    );

    open_switcher_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::Char('j'), KeyModifiers::NONE);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);
    press_decoded(&mut app, KeyCode::Char('k'), KeyModifiers::NONE);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 1);
    press_decoded(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);
    assert!(app.tabs.switcher.is_none());
    assert!(app.command_palette.is_open());
    press_decoded(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    open_switcher_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    assert!(app.tabs.switcher.is_none());
    open_switcher_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
    assert!(app.tabs.switcher.is_none());
    assert!(matches!(
        app.exit_phase,
        super::super::ExitPhase::DirtyExit(_)
    ));

    let (mut closed, _closed_dir) = create_test_app("abc\n");
    assert!(!closed.try_tab_switcher_key("g"));
    assert!(!closed.try_tab_switcher_key("G"));
    press_decoded(&mut closed, KeyCode::Char('g'), KeyModifiers::NONE);
    press_decoded(&mut closed, KeyCode::Char('G'), KeyModifiers::SHIFT);
    assert_eq!(closed.document_bytes(), b"gGabc\n");

    let (mut modal, _modal_dir) = create_test_app("one\ntwo\nthree\n");
    modal.handle_key("ctrl+r");
    modal.handle_key("ctrl+p");
    modal
        .command_palette
        .set_query("Edit: Toggle modal editing subset");
    modal.handle_key("enter");
    press_decoded(&mut modal, KeyCode::Char('G'), KeyModifiers::SHIFT);
    assert_eq!(modal.cursor_row, modal.line_count() - 1);
    press_decoded(&mut modal, KeyCode::Char('g'), KeyModifiers::NONE);
    press_decoded(&mut modal, KeyCode::Char('g'), KeyModifiers::NONE);
    assert_eq!(modal.cursor_row, 0);
}
