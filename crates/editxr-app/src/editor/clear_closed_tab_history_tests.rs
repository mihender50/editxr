//! R1179-CCH: clear only the session's bounded closed-tab path history.

use std::path::{Path, PathBuf};

use editxr_core::command_palette::{CommandCategory, CommandPalette, PaletteContext};
use editxr_core::state::{DocumentKey, PathKey};
use editxr_document::{BufferRevision, History};

use super::super::tests::create_test_app;
use super::super::EditorApp;

fn open_from_palette(app: &mut EditorApp, path: &Path) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query("open document");
    app.handle_key("enter");
    for ch in path.to_str().unwrap().chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
    assert_eq!(
        app.session.resolved_path(),
        std::fs::canonicalize(path).unwrap()
    );
}

fn run_palette(app: &mut EditorApp, query: &str) {
    app.handle_key("ctrl+p");
    assert!(
        app.command_palette.is_open(),
        "ordinary palette must own input"
    );
    app.command_palette.set_query(query);
    app.handle_key("enter");
}

#[derive(Debug, PartialEq, Eq)]
struct TabSnapshot {
    key: Option<DocumentKey>,
    path_key: Option<PathKey>,
    path: PathBuf,
    bytes: Vec<u8>,
    disk: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    clean: bool,
    history: History,
    caret: (usize, usize),
    anchor: (Option<usize>, Option<usize>),
    selection: Option<(usize, usize)>,
    pending: (bool, bool, bool, bool),
}

#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    active: usize,
    generation: u64,
    lifetimes: String,
    clipboard: Option<String>,
    tabs: Vec<TabSnapshot>,
}

fn snapshot(app: &EditorApp) -> Snapshot {
    let tabs = (0..=app.tabs.parked.len())
        .map(|index| {
            let tab = app.tab_at(index).unwrap();
            let state = &tab.editor_state;
            let path = tab.session.resolved_path().to_path_buf();
            TabSnapshot {
                key: state.document_key,
                path_key: state.path_key.clone(),
                disk: std::fs::read(&path).unwrap(),
                path,
                bytes: tab.document_bytes(),
                revision: state.document.revision(),
                saved_revision: state.document.saved_revision(),
                clean: state.document.is_clean(),
                history: state.document.history().clone(),
                caret: (tab.cursor_row, tab.cursor_col),
                anchor: (tab.selection_anchor_row, tab.selection_anchor_col),
                selection: tab.selection_range(),
                pending: (
                    state.pending_save,
                    state.save_flight.is_some(),
                    state.identity_check.is_some(),
                    tab.parked_save.is_some(),
                ),
            }
        })
        .collect();
    Snapshot {
        active: app.tabs.active,
        generation: app.tabs.generation,
        lifetimes: format!("{:?}", app.tabs.lifetimes),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        tabs,
    }
}

// traceability: untraced - R1179-CCH-01/02 post-v1 closed-tab history command (#659).
// mutant: omit clearing the closed paths, or clear a parked tab instead.
#[test]
fn r1179_cch_01_palette_clears_only_closed_paths() {
    let (mut app, dir) = create_test_app("Alpha\n");
    app.handle_key("x");
    let second = dir.write("second.md", b"Beta\n");
    open_from_palette(&mut app, &second);
    app.handle_key("y");
    app.handle_key("z");
    app.handle_key("ctrl+z");
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(0);
    let third = dir.write("private-path.md", b"Gamma\n");
    open_from_palette(&mut app, &third);
    app.handle_key("ctrl+w");
    assert_eq!(
        app.tabs.closed,
        vec![std::fs::canonicalize(&third).unwrap()]
    );
    assert_eq!(app.tabs.parked.len(), 1);
    assert!(!app.editor_state.document.is_clean());
    assert!(!app.tabs.parked[0].editor_state.document.is_clean());
    let before = snapshot(&app);
    run_palette(&mut app, "File: Clear Closed Tab History");
    assert!(
        app.tabs.closed.is_empty(),
        "the palette command must clear closed paths"
    );
    assert_eq!(
        app.notification.as_deref(),
        Some("Closed tab history cleared")
    );
    assert_eq!(app.tabs.parked.len(), 1, "parked tabs must remain present");
    assert_eq!(
        snapshot(&app),
        before,
        "open tabs, lifetimes, history and disk must not change"
    );
    assert_eq!(std::fs::read(&third).unwrap(), b"Gamma\n");
}

// traceability: untraced - R1179-CCH-02/03 post-v1 repeat and reopen behavior (#659).
// mutant: prevent later closes from recording their paths.
#[test]
fn r1179_cch_02_empty_reopen_and_future_close() {
    let (mut app, dir) = create_test_app("Alpha\n");
    let old = dir.write("old.md", b"Old\n");
    app.tabs.closed.push(std::fs::canonicalize(&old).unwrap());
    assert_eq!(app.tabs.closed.len(), 1);
    run_palette(&mut app, "File: Clear Closed Tab History");
    assert!(app.tabs.closed.is_empty());
    let before = snapshot(&app);
    run_palette(&mut app, "File: Clear Closed Tab History");
    assert_eq!(
        app.notification.as_deref(),
        Some("Closed tab history cleared")
    );
    assert_eq!(snapshot(&app), before);
    run_palette(&mut app, "reopen closed");
    assert_eq!(app.notification.as_deref(), Some("No closed tab to reopen"));
    assert_eq!(snapshot(&app), before);
    let later = dir.write("later.md", b"Later\n");
    open_from_palette(&mut app, &later);
    app.handle_key("ctrl+w");
    assert_eq!(
        app.tabs.closed,
        vec![std::fs::canonicalize(&later).unwrap()]
    );
    run_palette(&mut app, "reopen closed");
    assert_eq!(
        app.session.resolved_path(),
        std::fs::canonicalize(&later).unwrap()
    );
    assert!(app.tabs.closed.is_empty());
    assert_eq!(app.document_bytes(), b"Later\n");
    assert_eq!(std::fs::read(old).unwrap(), b"Old\n");
}

const HISTORICAL_PALETTE_IDS: [&str; 43] = [
    "file.save",
    "file.save_as",
    "file.open",
    "file.switch_tab",
    "file.move_tab_left",
    "file.move_tab_right",
    "file.close_other_tabs",
    "file.quit",
    "image.insert_reference",
    "image.generate",
    "edit.select_next_occurrence",
    "edit.select_all_occurrences",
    "intent.dispatch",
    "find.open",
    "history.undo",
    "history.redo",
    "edit.front_matter",
    "table.insert_column",
    "table.delete_column",
    "agent.stop_all",
    "proposals.review",
    "help.doctor",
    "help.audit",
    "link.open",
    "file.export_pdf",
    "file.export_docx",
    "edit.toggle_modal_subset",
    "lsp.definition",
    "git.next_hunk",
    "git.prev_hunk",
    "edit.toggle_emacs_subset",
    "edit.emacs_set_mark",
    "edit.emacs_kill_line",
    "edit.emacs_kill_region",
    "edit.emacs_yank",
    "edit.emacs_yank_pop",
    "edit.emacs_isearch_forward",
    "edit.emacs_isearch_backward",
    "git.blame_line",
    "edit.select_previous_occurrence",
    "lsp.document_symbols",
    "preview.html",
    "file.reopen_closed_tab",
];

// traceability: untraced - R1179-CCH-04 append-only palette and conflict guard (#659).
// mutant: expose the new command in the conflict-only catalogue.
#[test]
fn r1179_cch_03_catalogue_prefix_and_conflict_guard() {
    let mut palette = CommandPalette::new();
    palette.open(PaletteContext::default());
    let all = palette.filtered_commands();
    let ids: Vec<_> = all.iter().map(|c| c.id.as_str()).collect();
    let mut previous = None;
    for id in HISTORICAL_PALETTE_IDS {
        let at = ids.iter().position(|candidate| *candidate == id).unwrap();
        assert!(
            previous.is_none_or(|prev| at > prev),
            "historical order changed: {id}"
        );
        previous = Some(at);
    }
    assert_eq!(
        &ids[..18],
        &HISTORICAL_PALETTE_IDS[..18],
        "the first viewport is unchanged"
    );
    let added = ids
        .iter()
        .position(|id| *id == "file.clear_closed_tab_history");
    assert!(
        added.is_some(),
        "the real catalogue must contain the clear action"
    );
    assert!(added.unwrap() > previous.unwrap());
    palette.set_query("File: Clear Closed Tab History");
    let row = palette.selected_command().unwrap();
    assert_eq!(row.id, "file.clear_closed_tab_history");
    assert_eq!(row.title, "File: Clear Closed Tab History");
    assert_eq!(row.category, CommandCategory::File);
    assert_eq!(row.keybinding, None);
    assert_eq!(row.required_capability, None);
    assert!(row.is_enabled);
    assert_eq!(
        palette.execute_selected().unwrap(),
        "file.clear_closed_tab_history"
    );

    let mut conflict = CommandPalette::new();
    conflict.open(PaletteContext {
        in_conflict_modal: true,
        ..PaletteContext::default()
    });
    conflict.set_query("Clear Closed Tab History");
    assert!(conflict.filtered_commands().is_empty());
    assert!(conflict.execute_selected().is_err());

    let (mut app, dir) = create_test_app("Alpha\n");
    let path = dir.write("not-in-notice.md", b"B\n");
    open_from_palette(&mut app, &path);
    app.handle_key("ctrl+w");
    let closed = app.tabs.closed.clone();
    app.tabs.open_prompt = Some(String::new());
    app.handle_key("ctrl+p");
    assert!(
        !app.command_palette.is_open(),
        "higher input owner blocks palette"
    );
    assert_eq!(app.tabs.closed, closed);
    // Force the dispatch helper while the higher-priority prompt still owns input.
    // This tests the handler's guard without referencing a new method on the RED base.
    app.command_palette.open(PaletteContext::default());
    app.command_palette
        .set_query("File: Clear Closed Tab History");
    app.handle_command_palette_key("enter");
    assert_eq!(
        app.tabs.closed, closed,
        "direct dispatch cannot bypass the owner"
    );
    app.tabs.open_prompt = None;
    run_palette(&mut app, "File: Clear Closed Tab History");
    assert!(app.tabs.closed.is_empty());
    assert_eq!(
        app.notification.as_deref(),
        Some("Closed tab history cleared")
    );
    assert!(!app.notification.as_ref().unwrap().contains("not-in-notice"));
}
