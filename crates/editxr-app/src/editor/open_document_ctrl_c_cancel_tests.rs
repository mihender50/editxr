//! `R1085-659-ODCC-01..03`: `Ctrl+C` cancels the Open Document prompt like `Esc` and `Ctrl+G`.

use super::super::tests::create_test_app;
use super::super::EditorApp;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{DirtyExit, DocumentKey, ExitPhase, PathKey};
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
    app.clipboard
        .set_internal_buffer("seeded-open-doc-clipboard-文");
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (0, a.as_path())
    );
    (app, dir, a, b)
}

// mutant: M1 omit "ctrl+c" from EditorApp::handle_open_document_key cancel alias in crates/editxr-app/src/editor/tab_state.rs; M2 map "ctrl+c" to "enter" in handle_open_document_key.
// traceability: untraced - R1085-659-ODCC-01 (#659) decoded Ctrl+C (Press and Repeat) cancels the Open Document prompt identically to Esc and Ctrl+G while Release decodes to None; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1085_659_odcc_01_ctrl_c_press_and_repeat_cancel_open_document_like_esc_and_ctrl_g() {
    let release_event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Release,
    ));
    assert_eq!(editxr_terminal::decode_event(&release_event), None);

    let (mut app, dir, a, _b) = two_dirty_tabs();
    let third_raw = dir.write("third-文.md", "Gamma 文\nrow two\n".as_bytes());

    // Baseline Escape and Ctrl+G reference cleanup for comparison.
    open_prompt_via_palette(&mut app);
    type_decoded(&mut app, "draft-文.md");
    press_decoded(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    let esc_state = (app.tabs.open_prompt.clone(), app.notification.clone());
    assert_eq!(esc_state, (None, Some("Open cancelled".to_owned())));

    open_prompt_via_palette(&mut app);
    type_decoded(&mut app, "draft-文.md");
    press_decoded(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    let ctrl_g_state = (app.tabs.open_prompt.clone(), app.notification.clone());
    assert_eq!(ctrl_g_state, esc_state);

    // Empty prompt cancels on decoded Ctrl+C (Press) without resolving or opening a path.
    open_prompt_via_palette(&mut app);
    assert_eq!(app.tabs.open_prompt.as_deref(), Some(""));
    assert_eq!(
        press_decoded(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL),
        "ctrl+c"
    );
    assert_eq!(
        (app.tabs.open_prompt.clone(), app.notification.clone()),
        esc_state
    );

    // Nonempty Unicode path with typing + Backspace edit cancels with Esc/Ctrl+G-equivalent cleanup on Press.
    open_prompt_via_palette(&mut app);
    type_decoded(&mut app, "fixture/third-文x");
    press_decoded(&mut app, KeyCode::Backspace, KeyModifiers::NONE);
    type_decoded(&mut app, ".md");
    assert_eq!(app.tabs.open_prompt.as_deref(), Some("fixture/third-文.md"));
    press_decoded(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert_eq!(
        (app.tabs.open_prompt.clone(), app.notification.clone()),
        ctrl_g_state
    );

    // Existing readable path on disk also cancels on decoded Ctrl+C (Repeat) without invoking open_document_tab.
    open_prompt_via_palette(&mut app);
    type_decoded(&mut app, "repeat-文.md");
    app.tabs.open_prompt = Some(third_raw.to_string_lossy().into_owned());
    assert_eq!(
        press_decoded_kind(
            &mut app,
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            KeyEventKind::Repeat,
        ),
        "ctrl+c"
    );
    assert_eq!(
        (app.tabs.open_prompt.clone(), app.notification.clone()),
        esc_state
    );
    assert_eq!(app.tabs.parked.len(), 1);
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (0, a.as_path())
    );
}

// mutant: M2 map "ctrl+c" to "enter" in EditorApp::handle_open_document_key; M1 omit "ctrl+c" from handle_open_document_key cancel alias.
// traceability: untraced - R1085-659-ODCC-02 (#659) cancelling the Open Document prompt on Ctrl+C preserves tab count, active tab, parked tabs, document bytes, revisions, dirty state, caret, selection, seeded clipboard, and History; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1085_659_odcc_02_ctrl_c_cancel_preserves_tabs_document_clipboard_selection_and_history() {
    let (mut app, dir, a, b) = two_dirty_tabs();
    let third_raw = dir.write("third-文.md", "Gamma 文\nrow two\n".as_bytes());
    let third_canon = std::fs::canonicalize(&third_raw).unwrap();

    // Normalize active tab user_scrolled before snapshot comparison.
    open_prompt_via_palette(&mut app);
    press_decoded(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    let snap_before = snapshot(&app);
    let gen_before = app.tabs.generation;
    let bytes_before = app.document_bytes();
    let rev_before = app.editor_state.document.revision();
    assert!(!snap_before[0].9.applied().is_empty() && !snap_before[0].9.redoable().is_empty());
    assert!(!snap_before[0].4 && !snap_before[1].4);
    assert_eq!(
        app.clipboard.internal_buffer(),
        Some("seeded-open-doc-clipboard-文")
    );

    // Existing third file path on disk in open_prompt while dirty tab A is active and B is parked; Ctrl+C (Press) opens nothing.
    open_prompt_via_palette(&mut app);
    type_decoded(&mut app, "third-文.md");
    app.tabs.open_prompt = Some(third_raw.to_string_lossy().into_owned());
    press_decoded(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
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
    assert_eq!(
        app.clipboard.internal_buffer(),
        Some("seeded-open-doc-clipboard-文")
    );
    assert_eq!(snapshot(&app), snap_before);

    // Parked tab B path in open_prompt; Ctrl+C (Repeat) does not switch active tab to B or overwrite clipboard.
    open_prompt_via_palette(&mut app);
    app.tabs.open_prompt = Some(b.to_string_lossy().into_owned());
    press_decoded_kind(
        &mut app,
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Repeat,
    );
    assert!(app.tabs.open_prompt.is_none());
    assert_eq!(app.notification.as_deref(), Some("Open cancelled"));
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (0, a.as_path())
    );
    assert_eq!(
        app.clipboard.internal_buffer(),
        Some("seeded-open-doc-clipboard-文")
    );
    assert_eq!(snapshot(&app), snap_before);

    // Verify full History round-trip (redo then undo) still works after Ctrl+C cancellation.
    press_decoded(&mut app, KeyCode::Char('y'), KeyModifiers::CONTROL);
    assert!(app.editor_state.document.revision() > rev_before);
    press_decoded(&mut app, KeyCode::Char('z'), KeyModifiers::CONTROL);
    assert_eq!(app.document_bytes(), bytes_before);

    // Retained Enter control still opens the typed third document.
    open_prompt_via_palette(&mut app);
    app.tabs.open_prompt = Some(third_raw.to_string_lossy().into_owned());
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

// mutant: M3 map "c" to "esc" in EditorApp::handle_open_document_key; M1 omit "ctrl+c" from handle_open_document_key cancel alias.
// traceability: untraced - R1085-659-ODCC-03 (#659) printable "c" appends to open_prompt, higher-priority owners (CommandPalette, DirtyExit) shield open_prompt on Ctrl+C, and closed-prompt Ctrl+C copies active selection; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1085_659_odcc_03_printable_c_appends_closed_ctrl_c_copies_selection_and_higher_priority_owners_shield(
) {
    let (mut app, _dir, a, _b) = two_dirty_tabs();

    // Closed owner gate returns false without mutating state.
    let closed_snap = snapshot(&app);
    assert!(!app.try_open_document_key("ctrl+c"));
    assert!(app.tabs.open_prompt.is_none());
    assert_eq!(snapshot(&app), closed_snap);

    // Open prompt and verify ordinary printable 'c' (Press and Repeat) and 'C' append into open_prompt rather than cancelling.
    open_prompt_via_palette(&mut app);
    type_decoded(&mut app, "dir/");
    press_decoded(&mut app, KeyCode::Char('c'), KeyModifiers::NONE);
    press_decoded_kind(
        &mut app,
        KeyCode::Char('c'),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    );
    press_decoded(&mut app, KeyCode::Char('C'), KeyModifiers::SHIFT);
    assert_eq!(app.tabs.open_prompt.as_deref(), Some("dir/ccC"));

    // Higher-priority owner 1: CommandPalette shields an open tabs.open_prompt on Ctrl+C.
    app.open_command_palette();
    assert!(app.command_palette.is_open());
    press_decoded(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert!(!app.command_palette.is_open());
    assert_eq!(app.tabs.open_prompt.as_deref(), Some("dir/ccC"));

    // Higher-priority owner 2: DirtyExit shields an open tabs.open_prompt on Ctrl+C.
    app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    press_decoded(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert_eq!(app.exit_phase, ExitPhase::Editing);
    assert_eq!(
        app.notification.as_deref(),
        Some("Quit cancelled; editing resumed")
    );
    assert_eq!(app.tabs.open_prompt.as_deref(), Some("dir/ccC"));

    // Now that Open Document owns input again, decoded Ctrl+C cancels open_prompt without overwriting seeded clipboard.
    press_decoded(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert!(app.tabs.open_prompt.is_none());
    assert_eq!(app.notification.as_deref(), Some("Open cancelled"));
    assert_eq!(
        app.clipboard.internal_buffer(),
        Some("seeded-open-doc-clipboard-文")
    );
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (0, a.as_path())
    );

    // With Open Document prompt closed, full-route decoded Ctrl+C copies the active selection into clipboard.
    app.cursor_row = 0;
    app.cursor_col = 5;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(0);
    press_decoded(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert_eq!(app.clipboard.internal_buffer(), Some("aAlph"));
}
