//! R1070-659-TSAA-01..03: Alt+Left and Alt+Right cycle open tabs outside Emacs mode.

use super::tests::{create_test_app, settle_saves};
use super::EditorApp;
use editxr_core::markdown_projection::text_columns;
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

fn configure_tab_view(
    app: &mut EditorApp,
    prefix: &str,
    caret: (usize, usize),
    anchor: (usize, usize),
    scroll: (usize, bool),
) {
    app.handle_key(prefix);
    app.cursor_row = caret.0;
    app.cursor_col = caret.1;
    app.selection_anchor_row = Some(anchor.0);
    app.selection_anchor_col = Some(anchor.1);
    app.scroll_offset = scroll.0;
    app.user_scrolled = scroll.1;
}

fn assert_cycle_steps(
    app: &mut EditorApp,
    chord: &str,
    steps: &[(usize, &Path)],
    expected_snapshot: &[TabSnapshot],
) {
    for &(expected_index, expected_path) in steps {
        let gen_before = app.tabs.generation;
        app.handle_key(chord);
        assert_eq!(app.tabs.active, expected_index);
        assert_eq!(app.session.resolved_path(), expected_path);
        assert_eq!(app.tabs.generation, gen_before + 1);
        assert_eq!(app.tabs.parked.len(), expected_snapshot.len() - 1);
        assert_eq!(snapshot(app), expected_snapshot);
    }
}

fn assert_bound_save_keeps_tab(
    app: &mut EditorApp,
    chord: &str,
    expected_tab: usize,
    expected_path: &Path,
    expected_disk: &[u8],
) {
    app.config.set_keybinding(chord, "file.save").unwrap();
    let gen_before = app.tabs.generation;
    app.handle_key(chord);
    settle_saves(app);
    assert_eq!(app.tabs.active, expected_tab, "bound {chord} keeps tab");
    assert_eq!(app.tabs.generation, gen_before);
    assert_eq!(app.session.resolved_path(), expected_path);
    assert!(app.editor_state.document.is_clean());
    assert_eq!(std::fs::read(expected_path).unwrap(), expected_disk);
}

// mutant: reverse Alt+Left and Alt+Right directions, omit wraparound, open/close/reorder a tab, or drop per-tab caret, selection, scroll, undo, dirty, or save state on activation.
// traceability: untraced - R1070-659-TSAA-01 R1070-659-TSAA-02 (#659) Alt+Right and Alt+Left cycle forward and backward with wrap across open tabs outside Emacs mode while preserving each tab's independent document and view state; post-v1 roadmap slice with no feature manifest ID.
#[test]
fn r1070_659_tsaa_01_02_alt_arrows_cycle_with_wrap_and_preserve_tab_state() {
    let (mut app, dir) = create_test_app("Alpha e\u{301}cole\nline two\n");
    let first = app.session.resolved_path().to_path_buf();
    configure_tab_view(&mut app, "a", (1, 3), (0, 1), (1, true));

    let second_path = dir.write("second.md", "Beta 漢字\nrow two\n".as_bytes());
    open_from_palette(&mut app, &second_path);
    let second = std::fs::canonicalize(&second_path).unwrap();
    configure_tab_view(&mut app, "b", (0, 4), (1, 2), (2, true));

    app.handle_key("alt+1");
    assert!(!app.emacs.enabled, "Emacs mode is disabled");
    assert_eq!(app.tabs.active, 0);

    // Gherkin scenario: two dirty tabs with distinct carets and Emacs disabled, Alt+Right then Alt+Left.
    let two_tab_before = snapshot(&app);
    assert_eq!(two_tab_before.len(), 2);
    assert!(two_tab_before.iter().all(|tab| !tab.4));
    assert_cycle_steps(
        &mut app,
        "alt+right",
        &[(1, second.as_path())],
        &two_tab_before,
    );
    assert_eq!((app.cursor_row, app.cursor_col), (0, 4));
    assert!(text_columns(&app.status_line(24).0) <= 24);
    assert_cycle_steps(
        &mut app,
        "alt+left",
        &[(0, first.as_path())],
        &two_tab_before,
    );
    assert_eq!((app.cursor_row, app.cursor_col), (1, 3));

    // Three tabs prove forward vs reverse direction as well as wraparound at both ends.
    app.handle_key("alt+2");
    let third_path = dir.write("third.md", b"Gamma\nrow two\n");
    open_from_palette(&mut app, &third_path);
    let third = std::fs::canonicalize(&third_path).unwrap();
    configure_tab_view(&mut app, "c", (1, 5), (0, 2), (3, false));

    app.handle_key("alt+1");
    let before = snapshot(&app);
    assert_eq!(before.len(), 3);
    assert!(before.iter().all(|tab| !tab.4));

    assert_cycle_steps(
        &mut app,
        "alt+right",
        &[
            (1, second.as_path()),
            (2, third.as_path()),
            (0, first.as_path()),
        ],
        &before,
    );
    assert_cycle_steps(
        &mut app,
        "alt+left",
        &[
            (2, third.as_path()),
            (1, second.as_path()),
            (0, first.as_path()),
        ],
        &before,
    );

    // Independent undo/redo history and save state stay attached to each tab.
    for (idx, path, orig, edited) in [
        (
            0,
            first.as_path(),
            "Alpha e\u{301}cole\nline two\n".as_bytes(),
            "aAlpha e\u{301}cole\nline two\n".as_bytes(),
        ),
        (
            1,
            second.as_path(),
            "Beta 漢字\nrow two\n".as_bytes(),
            "bBeta 漢字\nrow two\n".as_bytes(),
        ),
        (
            2,
            third.as_path(),
            b"Gamma\nrow two\n".as_slice(),
            b"cGamma\nrow two\n".as_slice(),
        ),
    ] {
        assert_eq!((app.tabs.active, app.session.resolved_path()), (idx, path));
        app.handle_key("ctrl+z");
        assert_eq!(app.document_bytes(), orig);
        app.handle_key("ctrl+y");
        assert_eq!(app.document_bytes(), edited);
        app.handle_key("alt+right");
    }
    app.handle_key("ctrl+s");
    settle_saves(&mut app);
    assert!(app.editor_state.document.is_clean());
    app.handle_key("alt+right");
    assert!(!app.editor_state.document.is_clean());
    app.handle_key("alt+left");
    assert!(app.editor_state.document.is_clean());
    let _ = app.render_frame(24, 8);
}

// mutant: let Alt+Left or Alt+Right switch tabs when Emacs mode owns input, ignore configured keybindings on Alt+Left or Alt+Right, or mutate tab state when only one tab is open.
// traceability: untraced - R1070-659-TSAA-03 (#659) single-tab Alt+Left/Right is unchanged, configured keybindings take precedence, and Emacs mode ownership prevents tab activation; post-v1 roadmap slice with no feature manifest ID.
#[test]
fn r1070_659_tsaa_03_single_tab_keybinding_and_emacs_prevent_tab_switch() {
    let (mut app, dir) = create_test_app("Only\n");
    let first = app.session.resolved_path().to_path_buf();
    configure_tab_view(&mut app, "x", (0, 1), (0, 0), (1, false));

    let single_before = snapshot(&app);
    let single_gen = app.tabs.generation;
    for chord in ["alt+right", "alt+left"] {
        app.handle_key(chord);
        assert_eq!(app.tabs.active, 0);
        assert!(app.tabs.parked.is_empty());
        assert_eq!(app.tabs.generation, single_gen);
        assert_eq!(snapshot(&app), single_before);
    }

    let second_path = dir.write("second.md", b"Second\n");
    open_from_palette(&mut app, &second_path);
    let second = std::fs::canonicalize(&second_path).unwrap();
    app.handle_key("y");
    app.handle_key("alt+1");
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (0, first.as_path())
    );

    // When Emacs mode owns input on tab 0, neither Alt+Right nor Alt+Left switches tabs.
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.emacs_toggle();
    assert!(app.emacs.enabled);
    app.cursor_row = 0;
    app.cursor_col = 0;
    app.handle_key("ctrl+space");
    app.handle_key("right");
    assert_eq!(app.selection_range(), Some((0, 1)));

    let emacs_gen = app.tabs.generation;
    for chord in ["alt+right", "alt+left"] {
        app.handle_key(chord);
        assert_eq!(
            app.tabs.active, 0,
            "{chord} must not switch tabs in Emacs mode"
        );
        assert_eq!(app.tabs.generation, emacs_gen);
        assert_eq!(app.selection_range(), Some((0, 1)));
    }
    app.handle_key("alt+s");
    app.handle_key("O");
    for chord in ["alt+right", "alt+left"] {
        app.handle_key(chord);
        assert_eq!(
            app.tabs.active, 0,
            "{chord} must not switch tabs in Emacs search"
        );
        assert_eq!(app.tabs.generation, emacs_gen);
    }
    app.handle_key("esc");

    // Once Emacs mode is disabled, Alt+Right and Alt+Left activate tabs again.
    app.emacs_toggle();
    assert!(!app.emacs.enabled);
    app.handle_key("alt+right");
    assert_eq!(
        app.tabs.active, 1,
        "Alt+Right switches tabs after Emacs off"
    );
    assert_eq!(app.session.resolved_path(), second);
    app.handle_key("alt+left");
    assert_eq!(app.tabs.active, 0);

    // Configured bindings take precedence while the unbound alias still cycles.
    assert_bound_save_keeps_tab(&mut app, "alt+right", 0, &first, b"xOnly\n");
    app.handle_key("alt+left");
    assert_eq!(app.tabs.active, 1, "unbound alt+left wraps to tab 1");
    assert!(!app.editor_state.document.is_clean());
    assert_bound_save_keeps_tab(&mut app, "alt+left", 1, &second, b"ySecond\n");
}
