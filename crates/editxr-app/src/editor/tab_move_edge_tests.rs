//! R1183-674 MTE-01..04: `File: Move Tab First` and `File: Move Tab Last` reorder the active tab
//! straight to an endpoint. Drives the real palette route (`ctrl+p`, query, `enter`); no clock,
//! terminal or network.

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

fn run_palette(app: &mut EditorApp, query: &str) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query(query);
    app.handle_key("enter");
}

fn order(app: &EditorApp) -> Vec<PathBuf> {
    (0..=app.tabs.parked.len())
        .map(|i| app.tab_at(i).unwrap().session.resolved_path().to_path_buf())
        .collect()
}

/// Per-tab observable state in model order: path, bytes, revision, cleanliness, caret.
type Snap = Vec<(PathBuf, Vec<u8>, String, bool, (usize, usize))>;

fn snapshot(app: &EditorApp) -> Snap {
    let mut rows: Snap = (0..=app.tabs.parked.len())
        .map(|i| {
            let tab = app.tab_at(i).unwrap();
            (
                tab.session.resolved_path().to_path_buf(),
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

/// Five tabs [A, B, C, D, E], each with its own dirty edit, C (the middle one) active.
fn five_tabs_c_active() -> (EditorApp, crate::testutil::ScratchDir, Vec<PathBuf>) {
    let (mut app, dir) = create_test_app("Alpha\n");
    let a = app.session.resolved_path().to_path_buf();
    app.handle_key("a");
    let mut paths = vec![a];
    for (name, body, ch) in [
        ("b.md", "Beta\n", "b"),
        ("c.md", "Gamma\n", "c"),
        ("d.md", "Delta\n", "d"),
        ("e.md", "Eps\n", "e"),
    ] {
        let p = dir.write(name, body.as_bytes());
        open_from_palette(&mut app, &p);
        app.handle_key(ch);
        paths.push(std::fs::canonicalize(&p).unwrap());
    }
    app.handle_key("ctrl+page-up");
    app.handle_key("ctrl+page-up");
    assert_eq!(app.session.resolved_path(), paths[2], "C is active");
    (app, dir, paths)
}

fn text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).unwrap()
}

// traceability: untraced - R1183-674 MTE-01/02 backlog-only extension to #674, outside the v1 feature manifest.
// mutant: one adjacent move, activate the endpoint document, or reverse the parked vector
#[test]
fn r1183_mte_01_direct_edges_and_stable_other_order() {
    let (mut app, _dir, p) = five_tabs_c_active();
    let before = snapshot(&app);
    let key = app.editor_state.document_key;
    assert_eq!(text(&app), "cGamma\n");

    run_palette(&mut app, "Move Tab First");
    assert_eq!(
        order(&app),
        vec![
            p[2].clone(),
            p[0].clone(),
            p[1].clone(),
            p[3].clone(),
            p[4].clone()
        ],
        "C goes straight to the front; the others keep their relative order"
    );
    assert_eq!(app.session.resolved_path(), p[2], "C stays active");
    assert_eq!(app.editor_state.document_key, key, "same DocumentKey");
    assert_eq!(text(&app), "cGamma\n");
    assert_eq!(snapshot(&app), before, "no document is touched");

    run_palette(&mut app, "Move Tab Last");
    assert_eq!(
        order(&app),
        vec![
            p[0].clone(),
            p[1].clone(),
            p[3].clone(),
            p[4].clone(),
            p[2].clone()
        ],
        "C goes straight to the end; the others keep their relative order"
    );
    assert_eq!(app.session.resolved_path(), p[2]);
    assert_eq!(app.editor_state.document_key, key);
    assert_eq!(snapshot(&app), before);

    // Undo is the active document's own: it still reaches the one edit it made.
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "Gamma\n");
}

// traceability: untraced - R1183-674 MTE-03 backlog-only extension to #674, endpoint and single-tab no-ops.
// mutant: bump generation on an edge no-op or once per intermediate position
#[test]
fn r1183_mte_02_boundaries_and_single_generation() {
    let (mut app, _dir, p) = five_tabs_c_active();

    let g0 = app.tabs.generation;
    run_palette(&mut app, "Move Tab First");
    assert_eq!(app.tabs.generation, g0 + 1, "one bump for a genuine move");
    let g1 = app.tabs.generation;
    run_palette(&mut app, "Move Tab First");
    assert_eq!(app.tabs.generation, g1, "already first: no bump");
    assert_eq!(app.notification.as_deref(), Some("Tab is already first"));
    assert_eq!(order(&app)[0], p[2]);

    run_palette(&mut app, "Move Tab Last");
    assert_eq!(
        app.tabs.generation,
        g1 + 1,
        "one bump, not one per position"
    );
    let g2 = app.tabs.generation;
    run_palette(&mut app, "Move Tab Last");
    assert_eq!(app.tabs.generation, g2, "already last: no bump");
    assert_eq!(app.notification.as_deref(), Some("Tab is already last"));
    assert_eq!(order(&app)[4], p[2]);

    // One tab: the rows are disabled and nothing changes.
    let (mut single, _d) = create_test_app("Alpha\n");
    single.handle_key("x");
    let only = order(&single);
    let before = snapshot(&single);
    let g = single.tabs.generation;
    single.handle_key("ctrl+p");
    for title in ["File: Move Tab First", "File: Move Tab Last"] {
        let cmds = single.command_palette.filtered_commands();
        let row = cmds.iter().find(|c| c.title == title).expect(title);
        assert!(!row.is_enabled, "{title} needs two tabs");
    }
    single.handle_key("esc");
    assert_eq!(order(&single), only);
    assert_eq!(snapshot(&single), before);
    assert_eq!(single.tabs.generation, g);

    // Catalogue: appended rows, File category, no keybinding or capability.
    let (mut app2, _d2) = create_test_app("Alpha\n");
    app2.handle_key("ctrl+p");
    let ids: Vec<String> = app2
        .command_palette
        .filtered_commands()
        .iter()
        .map(|c| c.id.clone())
        .collect();
    let first = ids.iter().position(|i| i == "file.move_tab_first").unwrap();
    let last = ids.iter().position(|i| i == "file.move_tab_last").unwrap();
    let new_tab = ids.iter().position(|i| i == "file.new_tab").unwrap();
    assert_eq!((first, last), (new_tab + 1, new_tab + 2));
    for cmd in app2.command_palette.filtered_commands() {
        if cmd.id == "file.move_tab_first" || cmd.id == "file.move_tab_last" {
            assert_eq!(cmd.keybinding, None);
            assert_eq!(cmd.required_capability, None);
        }
    }
}

// traceability: untraced - R1183-674 MTE-03/04 backlog-only extension to #674, stale picker and adjacent controls.
// mutant: leave the captured switcher alive across an endpoint reorder
#[test]
fn r1183_mte_03_stale_picker_and_adjacent_controls() {
    let (mut app, _dir, p) = five_tabs_c_active();
    app.handle_key("ctrl+p");
    app.command_palette.set_query("Move Tab First");
    app.open_tab_switcher();
    assert!(app.tabs.switcher.is_some(), "a picker is captured");
    let g = app.tabs.generation;
    // The switcher would own `enter`, so the palette key handler is driven directly.
    app.handle_command_palette_key("enter");
    assert!(app.tabs.switcher.is_none(), "the reorder dismisses it");
    assert_eq!(app.tabs.generation, g + 1);
    assert_eq!(order(&app)[0], p[2]);
    app.handle_key("enter");
    assert_eq!(
        app.session.resolved_path(),
        p[2],
        "a stale picker cannot activate a replacement entry"
    );

    // Adjacent commands still swap one place and keep their own notices.
    run_palette(&mut app, "Move Tab Right");
    assert_eq!(
        order(&app),
        vec![
            p[0].clone(),
            p[2].clone(),
            p[1].clone(),
            p[3].clone(),
            p[4].clone()
        ]
    );
    run_palette(&mut app, "Move Tab Left");
    assert_eq!(order(&app)[0], p[2]);
    assert_eq!(app.session.resolved_path(), p[2]);
}
