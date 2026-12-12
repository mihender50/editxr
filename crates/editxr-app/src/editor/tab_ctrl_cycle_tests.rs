//! R1069-659-CTC-01..03: Ctrl+Tab and Ctrl+Shift+Tab cycle existing tabs without losing state.

use super::tests::{create_test_app, settle_saves};
use super::EditorApp;
use editxr_core::state::{DocumentKey, PathKey};
use editxr_document::BufferRevision;
use std::path::{Path, PathBuf};

fn open_from_palette(app: &mut EditorApp, path: &Path) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query("open document");
    app.handle_key("enter");
    for ch in path.to_str().unwrap().chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
}

type TabSnapshot = (
    Option<DocumentKey>,
    Option<PathKey>,
    PathBuf,
    Vec<u8>,
    bool,
    BufferRevision,
    (bool, bool),
    (usize, usize),
    (Option<usize>, Option<usize>),
    (usize, bool),
    Vec<String>,
);

fn snapshot(app: &EditorApp) -> Vec<TabSnapshot> {
    (0..=app.tabs.parked.len())
        .map(|index| {
            let tab = app.tab_at(index).unwrap();
            let history = tab.editor_state.document.history();
            (
                tab.editor_state.document_key,
                tab.editor_state.path_key.clone(),
                tab.session.resolved_path().to_path_buf(),
                tab.document_bytes(),
                tab.editor_state.document.is_clean(),
                tab.editor_state.document.revision(),
                (
                    tab.editor_state.save_flight.is_some(),
                    tab.editor_state.pending_save,
                ),
                (tab.cursor_row, tab.cursor_col),
                (tab.selection_anchor_row, tab.selection_anchor_col),
                (tab.scroll_offset, tab.user_scrolled),
                history
                    .applied()
                    .iter()
                    .map(|entry| entry.forward.id.0.clone())
                    .collect(),
            )
        })
        .collect()
}

// mutant: crates/editxr-app/src/editor.rs::handle_key_after_graphics (omitting ctrl+tab / ctrl+shift+tab routing, wrapping to the wrong index, creating a tab, or replacing the active tab driver's document state fails forward/reverse cycle and state-preservation assertions).
// traceability: untraced - R1069-659-CTC-01 R1069-659-CTC-02 (#659) Ctrl+Tab and Ctrl+Shift+Tab cycle forward and backward with wrap across existing tabs while preserving each tab's identity, caret, selection, scroll, history, dirty bytes, and save state; post-v1 roadmap slice with no feature manifest ID.
#[test]
fn r1069_659_ctc_01_ctrl_tab_and_reverse_cycle_without_losing_state() {
    let (mut app, dir) = create_test_app("Alpha\nline two\n");
    let first = app.session.resolved_path().to_path_buf();
    app.handle_key("a");
    app.cursor_row = 1;
    app.cursor_col = 3;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.scroll_offset = 1;
    app.user_scrolled = true;

    let second_path = dir.write("second.md", b"Beta\nrow two\n");
    open_from_palette(&mut app, &second_path);
    let second = std::fs::canonicalize(&second_path).unwrap();
    app.handle_key("b");
    app.cursor_row = 0;
    app.cursor_col = 4;
    app.selection_anchor_row = Some(1);
    app.selection_anchor_col = Some(2);
    app.scroll_offset = 2;
    app.user_scrolled = true;

    let third_path = dir.write("third.md", b"Gamma\nrow two\n");
    open_from_palette(&mut app, &third_path);
    let third = std::fs::canonicalize(&third_path).unwrap();
    app.handle_key("c");
    app.cursor_row = 1;
    app.cursor_col = 5;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(2);
    app.scroll_offset = 3;
    app.user_scrolled = false;

    app.handle_key("alt+1");
    assert_eq!(app.tabs.active, 0);
    assert_eq!(app.session.resolved_path(), first);

    let before = snapshot(&app);
    assert_eq!(before.len(), 3, "exactly three open tabs");
    assert!(before.iter().all(|tab| !tab.4), "all three tabs are dirty");

    // Forward cycle with wrap: 0 -> 1 -> 2 -> 0 (R1069-659-CTC-01).
    for (expected_index, expected_path) in [(1, &second), (2, &third), (0, &first)] {
        let gen_before = app.tabs.generation;
        app.handle_key("ctrl+tab");
        assert_eq!(app.tabs.active, expected_index);
        assert_eq!(app.session.resolved_path(), expected_path.as_path());
        assert_eq!(app.tabs.generation, gen_before + 1);
        assert_eq!(app.tabs.parked.len(), 2, "no tab opened or closed");
        assert_eq!(
            snapshot(&app),
            before,
            "all tab state preserved across Ctrl+Tab"
        );
    }

    // Reverse cycle with wrap: 0 -> 2 -> 1 -> 0 (R1069-659-CTC-02).
    for (expected_index, expected_path) in [(2, &third), (1, &second), (0, &first)] {
        let gen_before = app.tabs.generation;
        app.handle_key("ctrl+shift+tab");
        assert_eq!(app.tabs.active, expected_index);
        assert_eq!(app.session.resolved_path(), expected_path.as_path());
        assert_eq!(app.tabs.generation, gen_before + 1);
        assert_eq!(app.tabs.parked.len(), 2, "no tab opened or closed");
        assert_eq!(
            snapshot(&app),
            before,
            "all tab state preserved across Ctrl+Shift+Tab"
        );
    }

    // Verify independent undo/redo history on every tab after cycling.
    for (expected_index, path, original, edited) in [
        (
            0,
            first.as_path(),
            b"Alpha\nline two\n".as_slice(),
            b"aAlpha\nline two\n".as_slice(),
        ),
        (
            1,
            second.as_path(),
            b"Beta\nrow two\n".as_slice(),
            b"bBeta\nrow two\n".as_slice(),
        ),
        (
            2,
            third.as_path(),
            b"Gamma\nrow two\n".as_slice(),
            b"cGamma\nrow two\n".as_slice(),
        ),
    ] {
        assert_eq!(app.tabs.active, expected_index);
        assert_eq!(app.session.resolved_path(), path);
        app.handle_key("ctrl+z");
        assert_eq!(app.document_bytes(), original);
        app.handle_key("ctrl+y");
        assert_eq!(app.document_bytes(), edited);
        assert!(!app.editor_state.document.is_clean());
        app.handle_key("ctrl+tab");
    }
    assert_eq!(app.tabs.active, 0);

    // Save tab 0 and cycle forward and back: tab 0 keeps its saved clean state while tabs 1 and 2 remain dirty.
    app.handle_key("ctrl+s");
    settle_saves(&mut app);
    assert!(app.editor_state.document.is_clean());
    app.handle_key("ctrl+tab");
    assert_eq!(app.tabs.active, 1);
    assert!(!app.editor_state.document.is_clean());
    app.handle_key("ctrl+shift+tab");
    assert_eq!(app.tabs.active, 0);
    assert!(app.editor_state.document.is_clean());
}

// mutant: crates/editxr-app/src/editor.rs::handle_key_after_graphics (omitting the config.active().keybindings.contains_key(key) guard on ctrl+tab or ctrl+shift+tab switches tabs instead of running the configured binding, or creating/bumping a tab when only one tab is open breaks single-tab inertness).
// traceability: untraced - R1069-659-CTC-03 (#659) single-tab Ctrl+Tab and Ctrl+Shift+Tab are no-ops and configured keybindings take precedence over tab cycling; post-v1 roadmap slice with no feature manifest ID.
#[test]
fn r1069_659_ctc_02_single_tab_and_configured_binding_are_noops() {
    let (mut app, dir) = create_test_app("Only\n");
    let first = app.session.resolved_path().to_path_buf();
    app.handle_key("x");
    app.cursor_col = 1;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(0);
    app.scroll_offset = 1;
    app.user_scrolled = true;

    let single_before = snapshot(&app);
    let single_gen = app.tabs.generation;
    for chord in ["ctrl+tab", "ctrl+shift+tab"] {
        app.handle_key(chord);
        assert_eq!(app.tabs.active, 0);
        assert!(
            app.tabs.parked.is_empty(),
            "single tab must not create a tab"
        );
        assert_eq!(app.tabs.generation, single_gen);
        assert_eq!(snapshot(&app), single_before);
    }

    let second_path = dir.write("second.md", b"Second\n");
    open_from_palette(&mut app, &second_path);
    let second = std::fs::canonicalize(&second_path).unwrap();
    app.handle_key("y");
    app.handle_key("alt+1");
    assert_eq!(app.tabs.active, 0);
    assert_eq!(app.session.resolved_path(), first);

    // Configured ctrl+tab binding runs file.save and does not switch tabs.
    app.config.set_keybinding("ctrl+tab", "file.save").unwrap();
    let gen_before_save = app.tabs.generation;
    app.handle_key("ctrl+tab");
    settle_saves(&mut app);
    assert_eq!(app.tabs.active, 0, "bound ctrl+tab must not switch tabs");
    assert_eq!(app.tabs.generation, gen_before_save);
    assert_eq!(app.session.resolved_path(), first);
    assert!(
        app.editor_state.document.is_clean(),
        "bound ctrl+tab saved tab 0"
    );
    assert_eq!(std::fs::read(&first).unwrap(), b"xOnly\n");

    // Unbound ctrl+shift+tab still cycles backward to the second tab.
    app.handle_key("ctrl+shift+tab");
    assert_eq!(
        app.tabs.active, 1,
        "unbound ctrl+shift+tab activates previous/wrapped tab"
    );
    assert_eq!(app.session.resolved_path(), second);
    assert!(!app.editor_state.document.is_clean());

    // Configured ctrl+shift+tab binding on tab 1 runs file.save and does not switch tabs.
    app.config
        .set_keybinding("ctrl+shift+tab", "file.save")
        .unwrap();
    let gen_before_second_save = app.tabs.generation;
    app.handle_key("ctrl+shift+tab");
    settle_saves(&mut app);
    assert_eq!(
        app.tabs.active, 1,
        "bound ctrl+shift+tab must not switch tabs"
    );
    assert_eq!(app.tabs.generation, gen_before_second_save);
    assert_eq!(app.session.resolved_path(), second);
    assert!(
        app.editor_state.document.is_clean(),
        "bound ctrl+shift+tab saved tab 1"
    );
    assert_eq!(std::fs::read(&second).unwrap(), b"ySecond\n");
}
