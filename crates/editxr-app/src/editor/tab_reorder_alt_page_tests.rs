//! R1069-674-TRAP-01..03: Alt+Shift+PageUp and Alt+Shift+PageDown alias adjacent tab reorder.
//! Drives `handle_key` on `EditorApp`; no clock, terminal or network.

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

fn order(app: &EditorApp) -> Vec<PathBuf> {
    (0..=app.tabs.parked.len())
        .map(|i| app.tab_at(i).unwrap().session.resolved_path().to_path_buf())
        .collect()
}

/// Per-tab observable ownership state sorted by resolved path:
/// (`path`, `doc_key_debug`, `path_key_debug`, `bytes`, `revision`, `clean`, `caret`, `selection_anchor`).
type TabSnap = (
    PathBuf,
    String,
    String,
    Vec<u8>,
    String,
    bool,
    (usize, usize),
    (Option<usize>, Option<usize>),
);

fn snapshot(app: &EditorApp) -> Vec<TabSnap> {
    let mut rows: Vec<TabSnap> = (0..=app.tabs.parked.len())
        .map(|i| {
            let tab = app.tab_at(i).unwrap();
            (
                tab.session.resolved_path().to_path_buf(),
                format!("{:?}", tab.editor_state.document_key),
                format!("{:?}", tab.editor_state.path_key),
                tab.document_bytes(),
                format!("{:?}", tab.editor_state.document.revision()),
                tab.editor_state.document.is_clean(),
                (tab.cursor_row, tab.cursor_col),
                (tab.selection_anchor_row, tab.selection_anchor_col),
            )
        })
        .collect();
    rows.sort();
    rows
}

/// Three tabs [A, B, C] with distinct dirty state and middle tab B active with selection.
fn three_tabs_distinct_b_active() -> (EditorApp, crate::testutil::ScratchDir, Vec<PathBuf>) {
    let (mut app, dir) = create_test_app("Alpha\n");
    let a = app.session.resolved_path().to_path_buf();
    let b = dir.write("b.md", b"Beta\n");
    let c = dir.write("c.md", b"Gamma\n");
    app.handle_key("a");
    open_from_palette(&mut app, &b);
    app.handle_key("b");
    app.handle_key("!");
    app.handle_key("shift+right");
    open_from_palette(&mut app, &c);
    app.handle_key("ctrl+page-up");
    let paths = vec![
        a,
        std::fs::canonicalize(&b).unwrap(),
        std::fs::canonicalize(&c).unwrap(),
    ];
    assert_eq!(app.tabs.active, 1, "B is active in middle slot");
    assert_eq!(app.session.resolved_path(), paths[1], "B is active");
    (app, dir, paths)
}

fn text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).unwrap()
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::try_tab_chord (removing alt+shift+page-up/down arms, swapping left/right directions, activating a different tab, or clearing selection/ownership fails this test).
// traceability: untraced - R1069-674-TRAP-01 backlog-only slice on #674, outside the v1 feature manifest.
#[test]
fn r1069_674_trap_01_alt_shift_page_moves_one_neighbor_and_preserves_state() {
    let (mut app, _dir, p) = three_tabs_distinct_b_active();
    let before = snapshot(&app);
    let b_identity = (
        app.editor_state.document_key,
        app.editor_state.path_key.clone(),
    );

    // Move right one position with hyphenated chord: [A, B, C] -> [A, C, B].
    app.handle_key("alt+shift+page-down");
    assert_eq!(order(&app), vec![p[0].clone(), p[2].clone(), p[1].clone()]);
    assert_eq!(app.tabs.active, 2);
    assert_eq!(app.session.resolved_path(), p[1], "B stays active");
    assert_eq!(
        (
            app.editor_state.document_key,
            app.editor_state.path_key.clone()
        ),
        b_identity
    );
    assert_eq!(text(&app), "b!Beta\n");
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(2)),
        "selection remains attached to active tab"
    );
    assert!(app.tabs.switcher.is_none(), "never opens the switcher");
    assert_eq!(snapshot(&app), before, "all per-tab state stays intact");

    // Move back left with hyphenated chord, then once more with unhyphenated pageup -> [B, A, C].
    app.handle_key("alt+shift+page-up");
    assert_eq!(order(&app), vec![p[0].clone(), p[1].clone(), p[2].clone()]);
    assert_eq!(app.tabs.active, 1);
    app.handle_key("alt+shift+pageup");
    assert_eq!(order(&app), vec![p[1].clone(), p[0].clone(), p[2].clone()]);
    assert_eq!(app.tabs.active, 0);
    assert_eq!(snapshot(&app), before);

    // Move back right with unhyphenated pagedown -> [A, B, C].
    app.handle_key("alt+shift+pagedown");
    assert_eq!(order(&app), vec![p[0].clone(), p[1].clone(), p[2].clone()]);
    assert_eq!(app.tabs.active, 1);
    assert_eq!(app.session.resolved_path(), p[1]);
    assert_eq!(snapshot(&app), before);

    // History stays attached to B and reorder creates no undo entry.
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "bBeta\n");
    app.handle_key("ctrl+y");
    assert_eq!(text(&app), "b!Beta\n");

    // Save attribution writes B's modified bytes only to p[1], leaving A and C on disk untouched.
    app.handle_key("ctrl+s");
    settle_saves(&mut app);
    assert!(app.editor_state.document.is_clean());
    assert_eq!(std::fs::read_to_string(&p[1]).unwrap(), "b!Beta\n");
    assert_eq!(std::fs::read_to_string(&p[0]).unwrap(), "Alpha\n");
    assert_eq!(std::fs::read_to_string(&p[2]).unwrap(), "Gamma\n");
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::try_tab_chord (wrapping at ends, opening the switcher, or omitting the keybindings.contains_key priority guard fails this test).
// traceability: untraced - R1069-674-TRAP-02, R1069-674-TRAP-03 backlog-only slice on #674, outside the v1 feature manifest.
#[test]
fn r1069_674_trap_02_boundaries_and_keybinding_priority_are_preserved() {
    let (mut app, _dir, p) = three_tabs_distinct_b_active();

    // Move to right end (index 2 of 3 tabs) and confirm no-op without wrapping or opening switcher.
    assert_eq!(order(&app).len(), 3);
    app.handle_key("alt+shift+page-down");
    assert_eq!(order(&app), vec![p[0].clone(), p[2].clone(), p[1].clone()]);
    assert_eq!(app.tabs.active, 2);
    let rev_at_right = app.editor_state.document.revision();
    for key in ["alt+shift+page-down", "alt+shift+pagedown"] {
        app.handle_key(key);
        assert_eq!(
            order(&app),
            vec![p[0].clone(), p[2].clone(), p[1].clone()],
            "right boundary must not wrap on {key}"
        );
        assert_eq!(app.tabs.active, 2);
        assert_eq!(app.session.resolved_path(), p[1]);
        assert_eq!(app.editor_state.document.revision(), rev_at_right);
        assert!(app.tabs.switcher.is_none());
    }

    // Move to left end and confirm no-op without wrapping or opening switcher.
    app.handle_key("alt+shift+page-up");
    app.handle_key("alt+shift+page-up");
    assert_eq!(order(&app), vec![p[1].clone(), p[0].clone(), p[2].clone()]);
    assert_eq!(app.tabs.active, 0);
    for key in ["alt+shift+page-up", "alt+shift+pageup"] {
        app.handle_key(key);
        assert_eq!(
            order(&app),
            vec![p[1].clone(), p[0].clone(), p[2].clone()],
            "left boundary must not wrap on {key}"
        );
        assert_eq!(app.tabs.active, 0);
        assert_eq!(app.session.resolved_path(), p[1]);
        assert!(app.tabs.switcher.is_none());
    }

    // Modal owner blocks reorder.
    app.handle_key("ctrl+p");
    assert!(app.command_palette.is_open());
    app.handle_key("alt+shift+page-down");
    app.handle_key("esc");
    assert!(!app.command_palette.is_open());
    assert_eq!(order(&app), vec![p[1].clone(), p[0].clone(), p[2].clone()]);
    assert_eq!(app.tabs.active, 0);

    // Configured keybindings retain priority over Alt+Shift+PageUp/Down reorder.
    app.config
        .set_keybinding("alt+shift+page-down", "palette.open")
        .unwrap();
    app.config
        .set_keybinding("alt+shift+page-up", "file.save")
        .unwrap();
    let gen_before_bound = app.tabs.generation;
    assert!(!app.try_tab_chord("alt+shift+page-down"));
    app.handle_key("alt+shift+page-down");
    assert!(
        app.command_palette.is_open(),
        "bound alt+shift+page-down must dispatch palette.open"
    );
    app.handle_key("esc");
    assert_eq!(order(&app), vec![p[1].clone(), p[0].clone(), p[2].clone()]);
    assert_eq!(app.tabs.active, 0);
    assert_eq!(app.tabs.generation, gen_before_bound);
    assert!(app.tabs.switcher.is_none());

    assert!(!app.try_tab_chord("alt+shift+page-up"));
    assert!(!app.editor_state.document.is_clean());
    app.handle_key("alt+shift+page-up");
    settle_saves(&mut app);
    assert!(
        app.editor_state.document.is_clean(),
        "bound alt+shift+page-up must dispatch file.save"
    );
    assert_eq!(std::fs::read_to_string(&p[1]).unwrap(), "b!Beta\n");
    assert_eq!(order(&app), vec![p[1].clone(), p[0].clone(), p[2].clone()]);
    assert_eq!(app.tabs.generation, gen_before_bound);

    // Unbound spelling still reorders normally.
    app.handle_key("alt+shift+pagedown");
    assert_eq!(order(&app), vec![p[0].clone(), p[1].clone(), p[2].clone()]);
    assert_eq!(app.tabs.active, 1);

    // Single-tab boundary is a clean no-op.
    let (mut single, _sdir) = create_test_app("Solo\n");
    let solo_order = order(&single);
    for key in ["alt+shift+page-up", "alt+shift+page-down"] {
        single.handle_key(key);
        assert_eq!(order(&single), solo_order);
        assert_eq!(single.tabs.active, 0);
        assert_eq!(text(&single), "Solo\n");
        assert!(single.tabs.switcher.is_none());
    }
}
