//! R1069-662-GDCH: Ctrl+Home and Ctrl+End jump the open read-only HEAD diff overlay to its endpoints.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use editxr_core::git::{HeadBaseline, HeadBaselineOutcome, HeadBaselineProvider};

use super::super::tests::create_test_app;
use super::EditorApp;

struct StubHeadProvider {
    outcome: HeadBaselineOutcome,
    calls: Arc<AtomicUsize>,
}

impl HeadBaselineProvider for StubHeadProvider {
    fn load_head_baseline(&self, _resolved_path: &Path) -> HeadBaselineOutcome {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.outcome.clone()
    }
}

fn numbered_lines(prefix: &str, count: usize) -> String {
    let mut text = String::new();
    for line in 0..count {
        writeln!(text, "{prefix}{line}").expect("append fixture line");
    }
    text
}

fn bound_diff_app(
    baseline_text: &str,
    current_text: &str,
) -> (EditorApp, crate::testutil::ScratchDir, Arc<AtomicUsize>) {
    let (mut app, dir) = create_test_app(current_text);
    let resolved = app.session.resolved_path().to_path_buf();
    let calls = Arc::new(AtomicUsize::new(0));
    app.set_head_baseline_provider(Box::new(StubHeadProvider {
        outcome: HeadBaselineOutcome::Bound(HeadBaseline {
            resolved_path: resolved,
            relative_path: "notes.md".to_owned(),
            head_oid: "1111111111111111111111111111111111111111".to_owned(),
            content: baseline_text.to_owned(),
        }),
        calls: Arc::clone(&calls),
    }));
    app.bind_git_baseline();
    calls.store(0, Ordering::SeqCst);
    (app, dir, calls)
}

fn expected_last_offset(app: &EditorApp) -> usize {
    let total = app.git_diff_overlay_lines().len();
    let capacity = usize::from(app.viewport.1).saturating_sub(2);
    if total <= capacity {
        return 0;
    }
    let rows = capacity.saturating_sub(1).max(1);
    total - rows
}

// traceability: untraced - R1069-662-GDCH-01, R1069-662-GDCH-02 (#662) Ctrl+Home and Ctrl+End jump the open HEAD diff overlay to its start and end without altering document state.
// mutant: swap "home" and "end" on "ctrl+home"/"ctrl+end", drop either spelling, or mutate document bytes/cursor/selection/history while open.
#[test]
fn r1069_662_gdch_01_ctrl_home_and_ctrl_end_scroll_overlay_endpoints() {
    let baseline = numbered_lines("baseline line ", 40);
    let current = numbered_lines("modified line ", 40);
    let (mut app, _dir, calls) = bound_diff_app(&baseline, &current);
    app.viewport = (80, 12);

    // Establish non-zero caret, non-zero selection anchor row, non-zero doc scroll, and undo/redo history.
    app.handle_key("down");
    app.handle_key("down");
    app.handle_key("right");
    app.handle_key("!");
    app.handle_key("x");
    app.handle_key("ctrl+z");
    app.handle_key("shift+right");
    app.handle_key("shift+right");
    app.scroll_offset = 3;

    let bytes = app.document_bytes();
    let revision = app.editor_state.document.revision();
    let saved_revision = app.editor_state.document.saved_revision();
    let caret = (app.cursor_row, app.cursor_col);
    let selection = (app.selection_anchor_row, app.selection_anchor_col);
    let scroll = app.scroll_offset;
    let undo_depth = app.editor_state.document.history().applied().len();
    let redo_depth = app.editor_state.document.history().redoable().len();
    assert!(caret.0 > 0, "precondition: caret is on a non-zero row");
    assert!(
        selection.0.is_some_and(|row| row > 0),
        "precondition: selection anchor is on a non-zero row"
    );
    assert!(
        undo_depth > 0 && redo_depth > 0,
        "precondition: history non-empty"
    );

    app.handle_key("ctrl+d");
    assert!(
        app.is_git_diff_view_open(),
        "precondition: diff overlay open"
    );
    let last = expected_last_offset(&app);
    assert!(last > 0, "precondition: diff overlay spans multiple pages");
    assert_eq!(app.view_offsets.overlay_scroll, 0);

    // Ctrl+End jumps to the last visible page and matches End.
    app.handle_key("ctrl+end");
    assert!(
        app.is_git_diff_view_open(),
        "Ctrl+End keeps diff overlay open"
    );
    assert_eq!(
        app.view_offsets.overlay_scroll, last,
        "Ctrl+End scrolls the open diff overlay to its end"
    );

    // Stepping up one line and pressing Ctrl+End returns to the exact end.
    app.handle_key("k");
    assert_eq!(app.view_offsets.overlay_scroll, last - 1);
    app.handle_key("ctrl+end");
    assert_eq!(app.view_offsets.overlay_scroll, last);

    // Ctrl+Home jumps back to offset 0.
    app.handle_key("ctrl+home");
    assert!(
        app.is_git_diff_view_open(),
        "Ctrl+Home keeps diff overlay open"
    );
    assert_eq!(
        app.view_offsets.overlay_scroll, 0,
        "Ctrl+Home scrolls the open diff overlay to its beginning"
    );

    // Stepping down one line and pressing Ctrl+Home returns to 0.
    app.handle_key("j");
    assert_eq!(app.view_offsets.overlay_scroll, 1);
    app.handle_key("ctrl+home");
    assert_eq!(app.view_offsets.overlay_scroll, 0);

    // Document bytes, revision, saved revision, caret, selection, scroll, history, and Git reads are untouched.
    assert_eq!(app.document_bytes(), bytes);
    assert_eq!(app.editor_state.document.revision(), revision);
    assert_eq!(app.editor_state.document.saved_revision(), saved_revision);
    assert_eq!((app.cursor_row, app.cursor_col), caret);
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        selection
    );
    assert_eq!(app.scroll_offset, scroll);
    assert_eq!(
        app.editor_state.document.history().applied().len(),
        undo_depth
    );
    assert_eq!(
        app.editor_state.document.history().redoable().len(),
        redo_depth
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Short diff fitting inside the viewport stays at offset 0 for both endpoints.
    let (mut short_app, _short_dir, _short_calls) =
        bound_diff_app("line-1\nline-2\n", "line-1\nCHANGED-2\n");
    short_app.viewport = (80, 12);
    short_app.handle_key("ctrl+d");
    assert_eq!(expected_last_offset(&short_app), 0);
    short_app.handle_key("ctrl+end");
    assert!(short_app.is_git_diff_view_open());
    assert_eq!(short_app.view_offsets.overlay_scroll, 0);
    short_app.handle_key("ctrl+home");
    assert!(short_app.is_git_diff_view_open());
    assert_eq!(short_app.view_offsets.overlay_scroll, 0);
}

// traceability: untraced - R1069-662-GDCH-03 (#662) Closed HEAD diff overlay preserves editor Ctrl+Home/Ctrl+End routes without opening the overlay.
// mutant: consume "ctrl+home" or "ctrl+end" when diff_open is false, open the overlay on either key, reverse endpoints while open, or edit the document.
#[test]
fn r1069_662_gdch_02_closed_overlay_preserves_editor_routes() {
    let baseline = numbered_lines("baseline line ", 40);
    let current = numbered_lines("modified line ", 40);
    let (mut app, _dir, calls) = bound_diff_app(&baseline, &current);
    app.viewport = (80, 12);

    let bytes_initial = app.document_bytes();
    let rev_initial = app.editor_state.document.revision();
    let last_doc_row = app.line_count().saturating_sub(1);
    assert!(last_doc_row > 10, "precondition: multi-line document");

    // 1. Before ever opening the overlay, Ctrl+End and Ctrl+Home use their normal editor routes.
    assert!(!app.is_git_diff_view_open());
    assert!(!app.try_git_diff_key("ctrl+end"));
    assert!(!app.try_git_diff_key("ctrl+home"));
    app.handle_key("ctrl+end");
    assert!(
        !app.is_git_diff_view_open(),
        "Ctrl+End with overlay closed must not open the diff overlay"
    );
    assert_eq!(
        app.cursor_row, last_doc_row,
        "Ctrl+End moves caret to document end"
    );
    app.handle_key("ctrl+home");
    assert!(
        !app.is_git_diff_view_open(),
        "Ctrl+Home with overlay closed must not open the diff overlay"
    );
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, 0),
        "Ctrl+Home moves caret to document start"
    );
    assert_eq!(app.document_bytes(), bytes_initial);
    assert_eq!(app.editor_state.document.revision(), rev_initial);

    // 2. While the overlay is open, Ctrl+End and Ctrl+Home jump the overlay endpoints and keep editor state intact.
    app.handle_key("down");
    app.handle_key("down");
    app.handle_key("right");
    app.handle_key("shift+right");
    let caret_before = (app.cursor_row, app.cursor_col);
    let sel_before = (app.selection_anchor_row, app.selection_anchor_col);
    let undo_before = app.editor_state.document.history().applied().len();
    let redo_before = app.editor_state.document.history().redoable().len();

    app.handle_key("ctrl+d");
    assert!(app.is_git_diff_view_open());
    let last_overlay = expected_last_offset(&app);
    assert!(last_overlay > 0);
    app.handle_key("ctrl+end");
    assert_eq!(
        app.view_offsets.overlay_scroll, last_overlay,
        "Ctrl+End jumps open overlay to end"
    );
    app.handle_key("ctrl+home");
    assert_eq!(
        app.view_offsets.overlay_scroll, 0,
        "Ctrl+Home jumps open overlay to start"
    );
    assert!(app.is_git_diff_view_open());
    assert_eq!((app.cursor_row, app.cursor_col), caret_before);
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        sel_before
    );
    assert_eq!(app.document_bytes(), bytes_initial);
    assert_eq!(app.editor_state.document.revision(), rev_initial);
    assert_eq!(
        app.editor_state.document.history().applied().len(),
        undo_before
    );
    assert_eq!(
        app.editor_state.document.history().redoable().len(),
        redo_before
    );

    // 3. After closing the overlay, neither key is consumed and normal editor document jumps resume.
    app.handle_key("esc");
    assert!(!app.is_git_diff_view_open());
    assert!(!app.try_git_diff_key("ctrl+end"));
    assert!(!app.try_git_diff_key("ctrl+home"));
    app.handle_key("ctrl+end");
    assert!(!app.is_git_diff_view_open());
    assert_eq!(app.cursor_row, last_doc_row);
    app.handle_key("ctrl+home");
    assert!(!app.is_git_diff_view_open());
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(app.document_bytes(), bytes_initial);
    assert_eq!(app.editor_state.document.revision(), rev_initial);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}
