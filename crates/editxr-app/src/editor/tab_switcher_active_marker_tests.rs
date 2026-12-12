//! R1236-659: active, highlighted and dirty picker indicators.

use std::path::Path;

use editxr_core::markdown_projection::text_columns;
use editxr_core::state::DocumentKey;
use editxr_document::{BufferRevision, History};

use super::super::tests::create_test_app;
use super::super::EditorApp;
use super::{bounded_label, SwitcherEntry, TabSwitcher};

fn open_from_palette(app: &mut EditorApp, path: &Path) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query("open document");
    app.handle_key("enter");
    for ch in path.to_str().unwrap().chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
}

#[derive(Debug, PartialEq, Eq)]
struct TabSnapshot {
    key: Option<DocumentKey>,
    bytes: Vec<u8>,
    revisions: (BufferRevision, BufferRevision),
    clean: bool,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>, Option<(usize, usize)>),
    scroll: usize,
    history: History,
}

fn snapshot(app: &EditorApp) -> Vec<TabSnapshot> {
    (0..=app.tabs.parked.len())
        .map(|index| {
            let tab = app.tab_at(index).unwrap();
            let document = &tab.editor_state.document;
            TabSnapshot {
                key: tab.editor_state.document_key,
                bytes: tab.document_bytes(),
                revisions: (document.revision(), document.saved_revision()),
                clean: document.is_clean(),
                caret: (tab.cursor_row, tab.cursor_col),
                selection: (
                    tab.selection_anchor_row,
                    tab.selection_anchor_col,
                    tab.selection_range(),
                ),
                scroll: tab.scroll_offset,
                history: document.history().clone(),
            }
        })
        .collect()
}

// mutant: making the active marker follow selected, omitting it, or replacing dirty with active breaks these rows.
// traceability: untraced - R1236-ACTIVE-01/02/04 post-v1 #659 picker display and independent document histories.
#[test]
fn r1236_active_marker_tracks_document_while_highlight_moves_and_history_survives() {
    let (mut app, dir) = create_test_app("Alpha\nsecond\n");
    app.handle_key("a");
    let b = dir.write("b.md", b"Beta\nsecond\n");
    open_from_palette(&mut app, &b);
    app.handle_key("b");
    app.handle_key("!");
    app.handle_key("ctrl+z");
    assert!(app.editor_state.document.history().can_redo());
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(0);
    app.scroll_offset = 1;
    app.user_scrolled = true;
    app.handle_key("alt+1");
    app.cursor_col = 3;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.scroll_offset = 1;
    app.user_scrolled = false;
    let before = snapshot(&app);
    assert!(before.iter().all(|tab| !tab.clean));

    app.open_tab_switcher();
    assert_eq!(
        app.tab_switcher_lines(80),
        vec!["Switch Tab", "> @ *test.md", "    *b.md"]
    );
    assert_eq!(snapshot(&app), before);
    app.handle_key("down");
    assert_eq!(
        app.tab_switcher_lines(80),
        vec!["Switch Tab", "  @ *test.md", ">   *b.md"]
    );
    assert_eq!(app.tabs.active, 0);
    assert_eq!(snapshot(&app), before);
    app.handle_key("esc");
    assert!(app.tabs.switcher.is_none());
    assert_eq!(app.tabs.active, 0);
    assert_eq!(snapshot(&app), before);

    app.handle_key("ctrl+z");
    assert_eq!(app.document_bytes(), b"Alpha\nsecond\n");
    app.handle_key("ctrl+y");
    assert_eq!(app.document_bytes(), b"aAlpha\nsecond\n");
    app.handle_key("alt+2");
    app.handle_key("ctrl+y");
    assert_eq!(app.document_bytes(), b"b!Beta\nsecond\n");
    app.handle_key("ctrl+z");
    assert_eq!(app.document_bytes(), b"bBeta\nsecond\n");
    app.handle_key("ctrl+z");
    assert_eq!(app.document_bytes(), b"Beta\nsecond\n");
    app.handle_key("ctrl+y");
    assert_eq!(app.document_bytes(), b"bBeta\nsecond\n");

    app.handle_key("alt+1");
    app.open_tab_switcher();
    app.handle_key("down");
    app.handle_key("enter");
    assert_eq!(app.tabs.active, 1);
    app.open_tab_switcher();
    assert_eq!(
        app.tab_switcher_lines(80),
        vec!["Switch Tab", "    *test.md", "> @ *b.md"]
    );
}

// mutant: clipping rows by bytes instead of display columns loses the wide or combining label.
// traceability: untraced - R1236-ACTIVE-03 post-v1 #659 narrow picker rows and Unicode clipping.
#[test]
fn r1236_active_marker_narrow_unicode_rows_fit_and_keep_fitting_graphemes() {
    let (mut app, dir) = create_test_app("A\n");
    let path = dir.write("界e\u{301}.md", b"B\n");
    open_from_palette(&mut app, &path);
    app.handle_key("x");
    app.open_tab_switcher();
    for width in 0..=12 {
        let rows = app.tab_switcher_lines(width);
        assert!(
            rows.iter().all(|row| text_columns(row) <= width),
            "width {width}: {rows:?}"
        );
    }
    assert_eq!(app.tab_switcher_lines(5)[2], "> @ *");
    assert_eq!(app.tab_switcher_lines(6)[2], "> @ *");
    assert_eq!(app.tab_switcher_lines(7)[2], "> @ *界");
    assert_eq!(app.tab_switcher_lines(8)[2], "> @ *界e\u{301}");
}

// mutant: using the selected or model index rather than captured identity moves the active marker.
// traceability: untraced - R1236-ACTIVE-01/02 post-v1 #659 marker resolves captured identity, including no match.
#[test]
fn r1236_active_marker_uses_captured_identity_and_no_match_has_no_marker() {
    let (mut app, dir) = create_test_app("A\n");
    let path = dir.write("b.md", b"B\n");
    open_from_palette(&mut app, &path);
    app.handle_key("alt+1");
    app.open_tab_switcher();
    app.tabs.switcher.as_mut().unwrap().entries.swap(0, 1);
    assert_eq!(
        app.tab_switcher_lines(80),
        vec!["Switch Tab", ">    b.md", "  @  test.md"]
    );
    let picker = app.tabs.switcher.as_mut().unwrap();
    picker.original.open_generation = u64::MAX;
    assert_eq!(
        app.tab_switcher_lines(80),
        vec!["Switch Tab", ">    b.md", "     test.md"]
    );
}

// mutant: omitting the active marker breaks the single-entry rendering control.
// traceability: untraced - R1236-ACTIVE-01 post-v1 #659 single-document guard and picker rendering control.
#[test]
fn r1236_active_marker_single_document_guard_and_rendering() {
    let (mut app, _dir) = create_test_app("Only\n");
    app.handle_key("x");
    let before = snapshot(&app);
    app.open_tab_switcher();
    assert!(app.tabs.switcher.is_none());
    assert_eq!(snapshot(&app), before);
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
    assert_eq!(
        app.tab_switcher_lines(80),
        vec!["Switch Tab", "> @ *test.md"]
    );
    app.handle_key("esc");
    assert_eq!(snapshot(&app), before);
}
