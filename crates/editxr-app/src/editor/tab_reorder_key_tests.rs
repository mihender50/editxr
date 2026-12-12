//! R1067-674-01..03: Ctrl+Shift+PageUp and Ctrl+Shift+PageDown move the active tab one place.
//! Drives `handle_key` on `EditorApp`; no clock, terminal or network.

use super::super::tests::create_test_app;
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

fn order(app: &EditorApp) -> Vec<PathBuf> {
    (0..=app.tabs.parked.len())
        .map(|i| app.tab_at(i).unwrap().session.resolved_path().to_path_buf())
        .collect()
}

/// Per-tab observable document state, in model order: bytes, revision, cleanliness, caret.
type Snap = Vec<(Vec<u8>, String, bool, (usize, usize))>;

fn snapshot(app: &EditorApp) -> Snap {
    let mut rows: Snap = (0..=app.tabs.parked.len())
        .map(|i| {
            let tab = app.tab_at(i).unwrap();
            (
                tab.document_bytes(),
                format!("{:?}", tab.editor_state.document.revision()),
                tab.editor_state.document.is_clean(),
                (tab.cursor_row, tab.cursor_col),
            )
        })
        .collect();
    rows.sort();
    rows
}

/// Three tabs [A, B, C], each with its own dirty edit, B active.
fn three_tabs_b_active() -> (EditorApp, crate::testutil::ScratchDir, Vec<PathBuf>) {
    let (mut app, dir) = create_test_app("Alpha\n");
    let a = app.session.resolved_path().to_path_buf();
    let b = dir.write("b.md", b"Beta\n");
    let c = dir.write("c.md", b"Gamma\n");
    app.handle_key("a");
    open_from_palette(&mut app, &b);
    app.handle_key("b");
    open_from_palette(&mut app, &c);
    app.handle_key("c");
    app.handle_key("ctrl+page-up");
    let paths = vec![
        a,
        std::fs::canonicalize(&b).unwrap(),
        std::fs::canonicalize(&c).unwrap(),
    ];
    assert_eq!(app.session.resolved_path(), paths[1], "B is active");
    (app, dir, paths)
}

fn text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).unwrap()
}

// traceability: untraced - R1067-674-01..03 backlog-only extension to #674, outside the v1 feature manifest.
#[test]
fn r1067_674_tab_reorder_01_03_ctrl_shift_page_keys_move_active_tab() {
    let (mut app, _dir, p) = three_tabs_b_active();
    let before = snapshot(&app);

    // Gherkin: B active, PageDown twice -> A, C, B; then unchanged; B stays active with its document.
    app.handle_key("ctrl+shift+page-down");
    assert_eq!(order(&app), vec![p[0].clone(), p[2].clone(), p[1].clone()]);
    assert_eq!(app.session.resolved_path(), p[1], "B stays active");
    assert_eq!(text(&app), "bBeta\n");
    app.handle_key("ctrl+shift+page-down");
    assert_eq!(order(&app), vec![p[0].clone(), p[2].clone(), p[1].clone()]);
    assert_eq!(app.session.resolved_path(), p[1]);
    assert_eq!(snapshot(&app), before, "no document is touched");

    // R1067-674-01: PageUp moves it back left one place, twice to the front, then stops.
    app.handle_key("ctrl+shift+page-up");
    assert_eq!(order(&app), vec![p[0].clone(), p[1].clone(), p[2].clone()]);
    app.handle_key("ctrl+shift+page-up");
    assert_eq!(order(&app), vec![p[1].clone(), p[0].clone(), p[2].clone()]);
    assert_eq!(app.session.resolved_path(), p[1]);
    app.handle_key("ctrl+shift+page-up");
    assert_eq!(order(&app), vec![p[1].clone(), p[0].clone(), p[2].clone()]);
    assert_eq!(app.session.resolved_path(), p[1]);
    assert_eq!(snapshot(&app), before);
    assert_eq!(text(&app), "bBeta\n");
}

// traceability: untraced - R1067-674-01/02 backlog-only extension to #674, the unhyphenated spelling.
#[test]
fn r1067_674_tab_reorder_01_02_unhyphenated_spellings_do_the_same() {
    let (mut app, _dir, p) = three_tabs_b_active();
    app.handle_key("ctrl+shift+pagedown");
    assert_eq!(order(&app), vec![p[0].clone(), p[2].clone(), p[1].clone()]);
    app.handle_key("ctrl+shift+pageup");
    assert_eq!(order(&app), vec![p[0].clone(), p[1].clone(), p[2].clone()]);
    assert_eq!(app.session.resolved_path(), p[1]);
}

// traceability: untraced - R1067-674-03 backlog-only extension to #674, one tab never reorders.
#[test]
fn r1067_674_tab_reorder_03_single_tab_keeps_order_and_document() {
    let (mut app, _dir) = create_test_app("Alpha\n");
    app.handle_key("x");
    let only = order(&app);
    let before = snapshot(&app);
    for key in ["ctrl+shift+page-up", "ctrl+shift+page-down"] {
        app.handle_key(key);
        assert_eq!(order(&app), only, "{key}");
        assert_eq!(snapshot(&app), before, "{key}");
        assert_eq!(text(&app), "xAlpha\n", "{key}");
    }
}

// traceability: untraced - R1067-674-01/02 backlog-only extension to #674, reorder keeps cycling and plain chords apart.
#[test]
fn r1067_674_tab_reorder_01_02_plain_ctrl_page_keys_still_cycle_not_reorder() {
    let (mut app, _dir, p) = three_tabs_b_active();
    app.handle_key("ctrl+page-down");
    assert_eq!(
        app.session.resolved_path(),
        p[2],
        "cycling still activates the next tab"
    );
    assert_eq!(order(&app), p, "cycling never reorders");
}

// traceability: untraced - R1067-674 modal guard, the chords do nothing while a modal owns input.
#[test]
fn r1067_674_tab_reorder_modal_owner_blocks_the_chords() {
    let (mut app, _dir, p) = three_tabs_b_active();
    app.handle_key("ctrl+p");
    assert!(app.modal_owns_input(), "the palette owns input");
    app.handle_key("ctrl+shift+page-down");
    app.handle_key("esc");
    assert_eq!(order(&app), p);
    assert_eq!(app.session.resolved_path(), p[1]);
}
