//! R1072-662-GIT-DIFF-CTRL-G-CLOSE-01..03: Ctrl+G dismisses the open read-only HEAD diff overlay.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use editxr_core::git::{
    BlameProvider, BlameRequest, BlameTooltip, BlameUnavailable, HeadBaseline, HeadBaselineOutcome,
    HeadBaselineProvider,
};

use super::super::tests::create_test_app;
use super::super::InputEvent;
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

struct StubBlameProvider {
    calls: Arc<AtomicUsize>,
}

impl BlameProvider for StubBlameProvider {
    fn blame_line(&self, request: &BlameRequest) -> Result<BlameTooltip, BlameUnavailable> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(BlameTooltip {
            commit_hash: request.head_oid.clone(),
            author: "Fixture Author".to_owned(),
            author_mail: None,
            timestamp: 1_700_000_000,
            summary: "fixture blame summary".to_owned(),
            line_number: request.line,
        })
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
) -> (
    EditorApp,
    crate::testutil::ScratchDir,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
) {
    let (mut app, dir) = create_test_app(current_text);
    let resolved = app.session.resolved_path().to_path_buf();
    let relative = resolved
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("notes.md")
        .to_owned();
    let head_calls = Arc::new(AtomicUsize::new(0));
    let blame_calls = Arc::new(AtomicUsize::new(0));
    app.set_head_baseline_provider(Box::new(StubHeadProvider {
        outcome: HeadBaselineOutcome::Bound(HeadBaseline {
            resolved_path: resolved,
            relative_path: relative,
            head_oid: "1111111111111111111111111111111111111111".to_owned(),
            content: baseline_text.to_owned(),
        }),
        calls: Arc::clone(&head_calls),
    }));
    app.set_blame_provider(Arc::new(StubBlameProvider {
        calls: Arc::clone(&blame_calls),
    }));
    app.bind_git_baseline();
    head_calls.store(0, Ordering::SeqCst);
    blame_calls.store(0, Ordering::SeqCst);
    (app, dir, head_calls, blame_calls)
}

fn send_decoded_key(app: &mut EditorApp, code: KeyCode, modifiers: KeyModifiers) -> String {
    let event = Event::Key(KeyEvent::new(code, modifiers));
    let Some(InputEvent::Key(key)) = editxr_terminal::decode_event(&event) else {
        panic!("expected decoded key event for {event:?}");
    };
    app.handle_key(&key);
    key
}

// traceability: untraced - R1072-662-GIT-DIFF-CTRL-G-CLOSE-01, R1072-662-GIT-DIFF-CTRL-G-CLOSE-03 (#662) Ctrl+G dismisses the open HEAD diff overlay through close_git_diff_view, resetting overlay scroll and preserving source, revision, caret, selection, and history.
// mutant: crates/editxr-app/src/editor/git_view.rs::try_git_diff_key (swallowing ctrl+g while diff_open, leaving overlay_scroll non-zero, or mutating source/caret/selection/history while dismissing fails this test).
#[test]
fn r1072_662_git_diff_ctrl_g_close_01_03_ctrl_g_dismisses_scrolled_overlay_and_preserves_document_state(
) {
    let baseline = numbered_lines("baseline line ", 40);
    let current = numbered_lines("modified line ", 40);
    let (mut app, _dir, head_calls, blame_calls) = bound_diff_app(&baseline, &current);
    app.viewport = (80, 12);

    // Establish non-zero caret, live selection, non-zero document scroll, and non-empty undo/redo history.
    app.handle_key("down");
    app.handle_key("down");
    app.handle_key("right");
    app.handle_key("!");
    app.handle_key("x");
    app.handle_key("ctrl+z");
    app.handle_key("shift+right");
    app.handle_key("shift+right");
    app.scroll_offset = 4;

    let bytes_before = app.document_bytes();
    let revision_before = app.editor_state.document.revision();
    let saved_revision_before = app.editor_state.document.saved_revision();
    let caret_before = (app.cursor_row, app.cursor_col);
    let selection_before = (app.selection_anchor_row, app.selection_anchor_col);
    let scroll_before = app.scroll_offset;
    let undo_before = app.editor_state.document.history().applied().len();
    let redo_before = app.editor_state.document.history().redoable().len();
    assert!(caret_before.0 > 0);
    assert!(selection_before.0.is_some());
    assert!(undo_before > 0 && redo_before > 0);

    // Open HEAD diff overlay through real decode_event(Ctrl+D) and scroll it down.
    let open_key = send_decoded_key(&mut app, KeyCode::Char('d'), KeyModifiers::CONTROL);
    assert_eq!(open_key, "ctrl+d");
    assert!(
        app.is_git_diff_view_open(),
        "precondition: HEAD diff overlay is open"
    );
    app.handle_key("j");
    app.handle_key("j");
    assert_eq!(
        app.view_offsets.overlay_scroll, 2,
        "precondition: HEAD diff overlay is scrolled"
    );
    app.notification = Some("stale overlay notice".to_owned());

    // Dismiss via real decode_event(Ctrl+G).
    let close_key = send_decoded_key(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert_eq!(close_key, "ctrl+g");
    assert!(
        !app.is_git_diff_view_open(),
        "Ctrl+G must dismiss the open HEAD diff overlay"
    );
    assert_eq!(
        app.view_offsets.overlay_scroll, 0,
        "Ctrl+G must reset overlay_scroll to 0 via close_git_diff_view"
    );
    assert_eq!(
        app.notification, None,
        "close_git_diff_view clears overlay notification"
    );

    // Source bytes, revision, saved revision, caret, selection, scroll, history, and Git providers remain untouched.
    assert_eq!(app.document_bytes(), bytes_before);
    assert_eq!(app.editor_state.document.revision(), revision_before);
    assert_eq!(
        app.editor_state.document.saved_revision(),
        saved_revision_before
    );
    assert_eq!((app.cursor_row, app.cursor_col), caret_before);
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        selection_before
    );
    assert_eq!(app.scroll_offset, scroll_before);
    assert_eq!(
        app.editor_state.document.history().applied().len(),
        undo_before
    );
    assert_eq!(
        app.editor_state.document.history().redoable().len(),
        redo_before
    );
    assert_eq!(head_calls.load(Ordering::SeqCst), 0);
    assert_eq!(blame_calls.load(Ordering::SeqCst), 0);
}

// traceability: untraced - R1072-662-GIT-DIFF-CTRL-G-CLOSE-02 (#662) When the HEAD diff overlay is closed, Ctrl+G retains its prior route and does not open a diff, add blame behavior beyond r1077-667 (#929), or invoke Git/network work.
// mutant: crates/editxr-app/src/editor/git_view.rs::try_git_diff_key (opening the diff on ctrl+g when closed or swallowing ctrl+g when diff_open fails this test).
#[test]
fn r1072_662_git_diff_ctrl_g_close_02_closed_diff_and_blame_overlay_keep_prior_ctrl_g_routes() {
    let baseline = numbered_lines("same line ", 20);
    let (mut app, _dir, head_calls, blame_calls) = bound_diff_app(&baseline, &baseline);
    app.viewport = (80, 12);

    // 1. With HEAD diff overlay closed, try_git_diff_key("ctrl+g") returns false and does not open a diff.
    assert!(!app.is_git_diff_view_open());
    assert!(!app.is_git_blame_overlay_open());
    assert!(
        !app.try_git_diff_key("ctrl+g"),
        "closed HEAD diff overlay must not claim ctrl+g in try_git_diff_key"
    );
    assert!(!app.is_git_diff_view_open());
    assert_eq!(head_calls.load(Ordering::SeqCst), 0);
    assert_eq!(blame_calls.load(Ordering::SeqCst), 0);

    // 2. While a blame overlay is open (and HEAD diff overlay is closed), Ctrl+G closes blame per r1077-667 (#929) without opening diff.
    app.request_git_blame_line();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !app.is_git_blame_overlay_open() {
        app.poll_git_blame();
        assert!(std::time::Instant::now() < deadline, "stub blame timed out");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    blame_calls.store(0, Ordering::SeqCst);
    let bytes_with_blame = app.document_bytes();
    let rev_with_blame = app.editor_state.document.revision();

    let key = send_decoded_key(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert_eq!(key, "ctrl+g");
    assert!(
        !app.is_git_blame_overlay_open(),
        "Ctrl+G closes an open blame overlay per r1077-667 (#929)"
    );
    assert!(
        !app.is_git_diff_view_open(),
        "Ctrl+G must not open the HEAD diff overlay while blame is open"
    );
    assert_eq!(app.document_bytes(), bytes_with_blame);
    assert_eq!(app.editor_state.document.revision(), rev_with_blame);
    assert_eq!(head_calls.load(Ordering::SeqCst), 0);
    assert_eq!(blame_calls.load(Ordering::SeqCst), 0);

    // 3. Open HEAD diff overlay on a modified buffer, scroll it, dismiss it with decoded Ctrl+G, and verify subsequent Ctrl+G takes its closed-view route.
    app.handle_key("x");
    app.viewport = (80, 8);
    send_decoded_key(&mut app, KeyCode::Char('d'), KeyModifiers::CONTROL);
    assert!(app.is_git_diff_view_open());
    app.handle_key("j");
    assert_eq!(app.view_offsets.overlay_scroll, 1);

    send_decoded_key(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert!(
        !app.is_git_diff_view_open(),
        "Ctrl+G must close the open HEAD diff overlay before returning to closed-view routing"
    );
    assert_eq!(app.view_offsets.overlay_scroll, 0);

    // Closed-view route check: in default mode, decoded Ctrl+G reaches the editor's image-insert fallback without opening diff or calling Git.
    assert!(!app.try_git_diff_key("ctrl+g"));
    send_decoded_key(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert!(
        !app.is_git_diff_view_open(),
        "Ctrl+G when closed must not reopen the HEAD diff overlay"
    );
    assert!(
        String::from_utf8_lossy(&app.document_bytes()).contains("![image](image.png)"),
        "closed-view Ctrl+G retains its prior editor route"
    );
    assert_eq!(head_calls.load(Ordering::SeqCst), 0);
    assert_eq!(blame_calls.load(Ordering::SeqCst), 0);
}
