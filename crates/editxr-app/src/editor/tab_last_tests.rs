//! R1068-659-TLZ-01..03: Alt+0 activates the last tab without losing state.

use super::super::tests::{create_test_app, settle_saves};
use super::super::EditorApp;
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
    PathBuf,
    Vec<u8>,
    bool,
    (usize, usize),
    (Option<usize>, Option<usize>),
);

fn snapshot(app: &EditorApp) -> Vec<TabSnapshot> {
    (0..=app.tabs.parked.len())
        .map(|index| {
            let tab = app.tab_at(index).unwrap();
            (
                tab.session.resolved_path().to_path_buf(),
                tab.document_bytes(),
                tab.editor_state.document.is_clean(),
                (tab.cursor_row, tab.cursor_col),
                (tab.selection_anchor_row, tab.selection_anchor_col),
            )
        })
        .collect()
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::try_tab_chord (omitting Alt+0 leaves the first tab active).
// traceability: untraced - R1068-659-TLZ-01 (#659) Alt+0 selects the last tab and preserves all tab/document state; backlog-only chord contract.
#[test]
fn r1068_659_tlz_01_alt_zero_activates_last_tab_and_preserves_each_tab_state() {
    let (mut app, dir) = create_test_app("First\n");
    let first = app.session.resolved_path().to_path_buf();
    app.handle_key("a");
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);

    let second_path = dir.write("second.md", b"Second\n");
    open_from_palette(&mut app, &second_path);
    let second = std::fs::canonicalize(&second_path).unwrap();
    app.handle_key("b");
    app.cursor_col = 3;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(2);

    let third_path = dir.write("third.md", b"Third\n");
    open_from_palette(&mut app, &third_path);
    let third = std::fs::canonicalize(&third_path).unwrap();
    app.handle_key("c");
    app.cursor_col = 4;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(3);
    app.handle_key("alt+1");
    assert_eq!(app.tabs.active, 0, "start from the first tab");

    let before = snapshot(&app);
    assert_eq!(
        before.iter().map(|tab| tab.0.clone()).collect::<Vec<_>>(),
        vec![first.clone(), second.clone(), third.clone()]
    );
    assert!(before.iter().all(|tab| !tab.2), "all three tabs are dirty");

    app.handle_key("alt+0");

    assert_eq!(app.tabs.active, 2, "Alt+0 activates the last tab");
    assert_eq!(app.session.resolved_path(), third);
    assert_eq!(snapshot(&app), before, "all tab state survives activation");

    // Each tab's undo stack must travel with its parked document driver.
    for (chord, path, original, edited) in [
        (
            "alt+1",
            first.as_path(),
            b"First\n".as_slice(),
            b"aFirst\n".as_slice(),
        ),
        (
            "alt+2",
            second.as_path(),
            b"Second\n".as_slice(),
            b"bSecond\n".as_slice(),
        ),
        (
            "alt+3",
            third.as_path(),
            b"Third\n".as_slice(),
            b"cThird\n".as_slice(),
        ),
    ] {
        app.handle_key(chord);
        assert_eq!(app.session.resolved_path(), path);
        app.handle_key("ctrl+z");
        assert_eq!(app.document_bytes(), original);
        app.handle_key("ctrl+y");
        assert_eq!(app.document_bytes(), edited);
        assert!(!app.editor_state.document.is_clean());
    }
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::try_tab_chord (wrapping Alt+0 or bumping the generation on an already-last selection breaks inertness).
// traceability: untraced - R1068-659-TLZ-02 (#659) one-tab and already-last Alt+0 are recognized no-ops; backlog-only chord contract.
#[test]
fn r1068_659_tlz_02_single_or_already_last_alt_zero_is_a_no_op() {
    let (mut app, dir) = create_test_app("Only\n");
    app.handle_key("x");
    let one_tab = snapshot(&app);
    let one_generation = app.tabs.generation;
    assert!(app.try_tab_chord("alt+0"));
    assert_eq!(app.tabs.generation, one_generation);
    assert_eq!(snapshot(&app), one_tab);

    let second_path = dir.write("second.md", b"Second\n");
    open_from_palette(&mut app, &second_path);
    app.handle_key("y");
    let already_last = snapshot(&app);
    let last_generation = app.tabs.generation;
    assert_eq!(app.tabs.active, 1);
    assert!(app.try_tab_chord("alt+0"));
    assert_eq!(app.tabs.generation, last_generation);
    assert_eq!(snapshot(&app), already_last);
    assert_eq!(app.document_bytes(), b"ySecond\n");
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::try_tab_chord (removing the configured-keybinding guard makes Alt+0 switch tabs instead of saving).
// traceability: untraced - R1068-659-TLZ-03 (#659) configured Alt+0 keybinding takes priority over tab activation; backlog-only chord contract.
#[test]
fn r1068_659_tlz_03_configured_alt_zero_binding_wins() {
    let (mut app, dir) = create_test_app("First\n");
    let first = app.session.resolved_path().to_path_buf();
    app.config.set_keybinding("alt+0", "file.save").unwrap();
    app.handle_key("z");
    assert!(!app.editor_state.document.is_clean());

    let second_path = dir.write("second.md", b"Second\n");
    open_from_palette(&mut app, &second_path);
    let second = std::fs::canonicalize(&second_path).unwrap();
    app.handle_key("alt+1");
    assert_eq!(app.session.resolved_path(), first);

    app.handle_key("alt+0");
    settle_saves(&mut app);

    assert_eq!(app.tabs.active, 0, "binding must not activate the last tab");
    assert_eq!(app.session.resolved_path(), first);
    assert!(
        app.editor_state.document.is_clean(),
        "file.save binding ran"
    );
    assert_eq!(std::fs::read(&first).unwrap(), b"zFirst\n");
    assert_eq!(
        app.tabs.parked[0].session.resolved_path(),
        second,
        "the second tab remains open and in the same slot"
    );
}
