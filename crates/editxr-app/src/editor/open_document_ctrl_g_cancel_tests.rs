//! R1074-659-ODCG-01..03: Ctrl+G cancels the Open Document prompt without opening a tab.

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

fn type_decoded(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        press_decoded(app, KeyCode::Char(ch), KeyModifiers::NONE);
    }
}

fn open_prompt_via_palette(app: &mut EditorApp) {
    press_decoded(app, KeyCode::Char('p'), KeyModifiers::CONTROL);
    app.command_palette.set_query("open document");
    press_decoded(app, KeyCode::Enter, KeyModifiers::NONE);
}

fn open_doc_via_palette(app: &mut EditorApp, path: &Path) {
    open_prompt_via_palette(app);
    type_decoded(app, path.to_str().unwrap());
    press_decoded(app, KeyCode::Enter, KeyModifiers::NONE);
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
                (
                    tab.editor_state.document.revision(),
                    tab.editor_state.document.saved_revision(),
                ),
                (tab.cursor_row, tab.cursor_col),
                (tab.selection_anchor_row, tab.selection_anchor_col),
                (tab.scroll_offset, tab.user_scrolled),
                (hist.applied().len(), hist.redoable().len()),
            )
        })
        .collect()
}

fn two_dirty_tabs() -> (EditorApp, crate::testutil::ScratchDir, PathBuf, PathBuf) {
    let (mut app, dir) = create_test_app("Alpha e\u{301}cole\nrow two\nrow three\n");
    let a = app.session.resolved_path().to_path_buf();

    let b_raw = dir.write("b-漢字.md", "Beta 漢字\nsecond row\nthird row\n".as_bytes());
    open_doc_via_palette(&mut app, &b_raw);
    let b = std::fs::canonicalize(&b_raw).unwrap();
    app.handle_key("b");
    app.scroll_offset = 1;

    app.handle_key("alt+1");
    app.handle_key("a");
    app.handle_key("!");
    app.handle_key("ctrl+z");
    app.cursor_row = 1;
    app.cursor_col = 3;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.scroll_offset = 1;
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (0, a.as_path())
    );
    (app, dir, a, b)
}

// mutant: ignore ctrl+g in handle_open_document_key or omit the "Open cancelled" notice cleanup.
// traceability: untraced - R1074-659-ODCG-01 (#659) Ctrl+G cancels the active Open Document prompt with Escape-equivalent cleanup on empty and nonempty inputs; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1074_659_odcg_01_cancel() {
    let (mut app, _dir, a, _b) = two_dirty_tabs();

    // Baseline Escape reference cleanup for comparison.
    open_prompt_via_palette(&mut app);
    type_decoded(&mut app, "draft-文.md");
    press_decoded(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    let esc_state = (app.tabs.open_prompt.clone(), app.notification.clone());
    assert_eq!(esc_state, (None, Some("Open cancelled".to_owned())));

    // Gherkin Scenario 2: empty prompt cancels on decoded Ctrl+G without resolving or opening a path.
    open_prompt_via_palette(&mut app);
    assert_eq!(app.tabs.open_prompt.as_deref(), Some(""));
    assert_eq!(
        press_decoded(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL),
        "ctrl+g"
    );
    assert_eq!(
        (app.tabs.open_prompt.clone(), app.notification.clone()),
        esc_state
    );

    // Nonempty Unicode path with typing + Backspace edit cancels with Escape-equivalent cleanup on Press and Repeat.
    open_prompt_via_palette(&mut app);
    type_decoded(&mut app, "fixture/third-文x");
    press_decoded(&mut app, KeyCode::Backspace, KeyModifiers::NONE);
    type_decoded(&mut app, ".md");
    assert_eq!(app.tabs.open_prompt.as_deref(), Some("fixture/third-文.md"));
    press_decoded(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert_eq!(
        (app.tabs.open_prompt.clone(), app.notification.clone()),
        esc_state
    );

    open_prompt_via_palette(&mut app);
    type_decoded(&mut app, "repeat-文.md");
    press_decoded_kind(
        &mut app,
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Repeat,
    );
    assert_eq!(
        (app.tabs.open_prompt.clone(), app.notification.clone()),
        esc_state
    );
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (0, a.as_path())
    );
}

// mutant: confirm/open or activate the typed path on ctrl+g, or mutate active/parked tab bytes, revision, caret, selection, scroll, dirty, or undo/redo state.
// traceability: untraced - R1074-659-ODCG-02 (#659) Ctrl+G cancellation preserves active and parked tab identities and document/caret/selection/dirty/undo state without opening or switching a tab; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1074_659_odcg_02_no_action() {
    let (mut app, dir, a, b) = two_dirty_tabs();
    let third_raw = dir.write("third-文.md", "Gamma 文\nrow two\n".as_bytes());
    let third_canon = std::fs::canonicalize(&third_raw).unwrap();

    // Normalize active tab user_scrolled before snapshot comparison.
    open_prompt_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    let snap_before = snapshot(&app);
    let gen_before = app.tabs.generation;
    assert!(snap_before[0].9 .0 > 0 && snap_before[0].9 .1 > 0);
    assert!(!snap_before[0].4 && !snap_before[1].4);

    // Gherkin Scenario 1: existing third file path typed while dirty tab A is active and B is parked; Ctrl+G opens nothing.
    open_prompt_via_palette(&mut app);
    type_decoded(&mut app, third_raw.to_str().unwrap());
    press_decoded(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert!(app.tabs.open_prompt.is_none());
    assert_eq!(app.notification.as_deref(), Some("Open cancelled"));
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (0, a.as_path())
    );
    assert_eq!(
        (app.tabs.parked.len(), app.tabs.generation),
        (1, gen_before)
    );
    assert_eq!(snapshot(&app), snap_before);

    // Typing parked tab B's path and pressing Ctrl+G does not switch active tab to B either.
    open_prompt_via_palette(&mut app);
    type_decoded(&mut app, b.to_str().unwrap());
    press_decoded(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert!(app.tabs.open_prompt.is_none());
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (0, a.as_path())
    );
    assert_eq!(snapshot(&app), snap_before);

    // Retained Enter control still opens the typed third document.
    open_prompt_via_palette(&mut app);
    type_decoded(&mut app, third_raw.to_str().unwrap());
    press_decoded(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.tabs.open_prompt.is_none());
    assert_eq!(
        (
            app.tabs.active,
            app.tabs.parked.len(),
            app.session.resolved_path()
        ),
        (2, 2, third_canon.as_path())
    );
}

// mutant: cancel Open Document on ordinary printable 'g', consume ctrl+g when closed, or bypass higher-priority modal owners.
// traceability: untraced - R1074-659-ODCG-03 (#659) Closed Open Document prompt, higher-priority input owners, ordinary editor Ctrl+G, and printable 'g' retain their existing behavior; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1074_659_odcg_03_owner_route() {
    let (mut app, _dir, a, _b) = two_dirty_tabs();

    // Closed owner gate returns false without mutating state, and full-route Ctrl+G runs ordinary editor Insert Image.
    let closed_snap = snapshot(&app);
    assert!(!app.try_open_document_key("ctrl+g"));
    assert!(app.tabs.open_prompt.is_none());
    assert_eq!(snapshot(&app), closed_snap);

    let rev_before = app.editor_state.document.revision();
    let gen_before = app.tabs.generation;
    press_decoded(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert!(app.tabs.open_prompt.is_none());
    assert_eq!(
        (app.tabs.active, app.tabs.parked.len(), app.tabs.generation),
        (0, 1, gen_before)
    );
    assert!(app.editor_state.document.revision() > rev_before);
    app.handle_key("ctrl+z");

    // Higher-priority owners (recovery_diagnostic and tab switcher) handle Ctrl+G first without cancelling open_prompt.
    open_prompt_via_palette(&mut app);
    type_decoded(&mut app, "dir/");
    app.recovery_diagnostic = Some("Recovery warning".to_owned());
    press_decoded(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert!(app.recovery_diagnostic.is_none());
    assert_eq!(app.tabs.open_prompt.as_deref(), Some("dir/"));

    let key = app.editor_state.document_key.unwrap();
    app.tabs.switcher = Some(TabSwitcher {
        generation: app.tabs.generation,
        original: key,
        entries: vec![SwitcherEntry {
            key,
            path: app.editor_state.path_key.clone(),
            label: bounded_label(app.session.resolved_path_opt(), 0),
        }],
        selected: 0,
    });
    // Read-only picker swallows ordinary printable 'g', then dismisses on Ctrl+G while open_prompt remains intact.
    press_decoded(&mut app, KeyCode::Char('g'), KeyModifiers::NONE);
    assert!(app.tabs.switcher.is_some());
    assert_eq!(app.tabs.open_prompt.as_deref(), Some("dir/"));
    press_decoded(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert!(app.tabs.switcher.is_none());
    assert_eq!(app.tabs.open_prompt.as_deref(), Some("dir/"));

    // Ordinary printable 'g' and 'G' append into the Open Document prompt rather than cancelling (M3 control).
    press_decoded(&mut app, KeyCode::Char('g'), KeyModifiers::NONE);
    press_decoded(&mut app, KeyCode::Char('G'), KeyModifiers::SHIFT);
    assert_eq!(app.tabs.open_prompt.as_deref(), Some("dir/gG"));

    // With Open Document now owning input, decoded Ctrl+G cancels without inserting into the active buffer.
    let rev_open = app.editor_state.document.revision();
    press_decoded(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert!(app.tabs.open_prompt.is_none());
    assert_eq!(app.notification.as_deref(), Some("Open cancelled"));
    assert_eq!(app.editor_state.document.revision(), rev_open);
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (0, a.as_path())
    );
}
