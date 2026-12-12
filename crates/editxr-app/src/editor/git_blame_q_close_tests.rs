//! R1073-667-BLQC-01..03: `q` dismisses the read-only Git blame overlay like Esc
//! without editing the document or starting Git work, while preserving closed-editor
//! typing, HEAD-diff `q`, and higher-priority overlays.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::git::{
    BlameProvider, BlameRequest, BlameTooltip, BlameUnavailable, HeadBaseline, HeadBaselineOutcome,
    HeadBaselineProvider,
};
use editxr_terminal::decode_event;

use super::super::tests::create_test_app;
use super::{blame_overlay_lines, BlameOverlay, EditorApp};

const OID_FIXTURE: &str = "1111111111111111111111111111111111111111";

struct CountingHeadProvider {
    calls: Arc<AtomicUsize>,
    baseline: HeadBaseline,
}

impl HeadBaselineProvider for CountingHeadProvider {
    fn load_head_baseline(&self, _resolved_path: &Path) -> HeadBaselineOutcome {
        self.calls.fetch_add(1, Ordering::SeqCst);
        HeadBaselineOutcome::Bound(self.baseline.clone())
    }
}

struct CountingBlameProvider {
    calls: Arc<AtomicUsize>,
}

impl BlameProvider for CountingBlameProvider {
    fn blame_line(&self, _request: &BlameRequest) -> Result<BlameTooltip, BlameUnavailable> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(BlameUnavailable::Failed)
    }
}

fn decoded_key(
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
    expected: &str,
) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    let Some(InputEvent::Key(name)) = decode_event(&event) else {
        panic!("expected decode_event to produce InputEvent::Key for {expected}");
    };
    assert_eq!(name, expected);
    name
}

fn install_mock_git_providers(
    app: &mut EditorApp,
    head_content: &str,
) -> (Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let resolved = app.session.resolved_path().to_path_buf();
    let head_calls = Arc::new(AtomicUsize::new(0));
    let blame_calls = Arc::new(AtomicUsize::new(0));
    let baseline = HeadBaseline {
        resolved_path: resolved,
        relative_path: "doc.md".to_owned(),
        head_oid: OID_FIXTURE.to_owned(),
        content: head_content.to_owned(),
    };
    app.set_head_baseline_provider(Box::new(CountingHeadProvider {
        calls: Arc::clone(&head_calls),
        baseline,
    }));
    app.set_blame_provider(Arc::new(CountingBlameProvider {
        calls: Arc::clone(&blame_calls),
    }));
    app.bind_git_baseline();
    head_calls.store(0, Ordering::SeqCst);
    blame_calls.store(0, Ordering::SeqCst);
    (head_calls, blame_calls)
}

fn install_scrolled_blame_overlay(app: &mut EditorApp) {
    app.viewport = (80, 5);
    let context = app
        .current_blame_context()
        .expect("bound baseline must produce a blame context");
    let tooltip = BlameTooltip {
        line_number: context.line,
        commit_hash: OID_FIXTURE.to_owned(),
        author: "Alice".to_owned(),
        author_mail: None,
        timestamp: 1_700_000_000,
        summary: "fixture blame summary".to_owned(),
    };
    app.git_view.blame_overlay = Some(BlameOverlay {
        context,
        lines: blame_overlay_lines(&tooltip),
    });
    app.notification = Some("Blame overlay notice".to_owned());
    app.view_offsets.overlay_scroll = 0;
    app.handle_key("down");
    app.handle_key("down");
    assert!(app.is_git_blame_overlay_open());
    assert!(
        app.view_offsets.overlay_scroll > 0,
        "precondition: blame overlay must have nonzero scroll"
    );
}

#[derive(Debug, PartialEq, Eq)]
struct EditorSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    scroll_offset: usize,
    overlay_scroll: usize,
    undo_depth: usize,
    redo_depth: usize,
    notification: Option<String>,
    blame_open: bool,
    diff_open: bool,
}

fn snapshot(app: &EditorApp) -> EditorSnapshot {
    EditorSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        saved_revision: app.editor_state.document.saved_revision().get(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        scroll_offset: app.scroll_offset,
        overlay_scroll: app.view_offsets.overlay_scroll,
        undo_depth: app.editor_state.document.history().applied().len(),
        redo_depth: app.editor_state.document.history().redoable().len(),
        notification: app.notification.clone(),
        blame_open: app.is_git_blame_overlay_open(),
        diff_open: app.is_git_diff_view_open(),
    }
}

// mutant: crates/editxr-app/src/editor/git_view.rs::try_git_diff_key (ignoring "q" in the blame_overlay branch or routing "q" into source editing fails this test).
// traceability: untraced - R1073-667-BLQC-01 (#667) decoded `q` (Press/Repeat) dismisses the visible scrolled blame overlay with the same overlay, notice, and scroll cleanup as Esc while uppercase `Q` leaves it open.
#[test]
fn r1073_667_blqc_01_q_dismisses_scrolled_blame_overlay_like_esc() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('q'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ))),
        None
    );

    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");
    let upper_q = decoded_key(
        KeyCode::Char('Q'),
        KeyModifiers::SHIFT,
        KeyEventKind::Press,
        "Q",
    );

    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let q_key = decoded_key(KeyCode::Char('q'), KeyModifiers::NONE, kind, "q");

        let (mut q_app, _dir_q) = create_test_app("alpha\nbeta\ngamma\n");
        let (mut esc_app, _dir_e) = create_test_app("alpha\nbeta\ngamma\n");
        let (head_q, blame_q) = install_mock_git_providers(&mut q_app, "alpha\nbeta\ngamma\n");
        let (head_e, blame_e) = install_mock_git_providers(&mut esc_app, "alpha\nbeta\ngamma\n");
        install_scrolled_blame_overlay(&mut q_app);
        install_scrolled_blame_overlay(&mut esc_app);

        // Uppercase Q stays on the non-close branch.
        let scroll_before_upper = q_app.view_offsets.overlay_scroll;
        q_app.handle_key(&upper_q);
        assert!(
            q_app.is_git_blame_overlay_open(),
            "uppercase Q must not close blame overlay"
        );
        assert_eq!(q_app.view_offsets.overlay_scroll, scroll_before_upper);

        q_app.handle_key(&q_key);
        esc_app.handle_key(&esc_key);

        assert!(
            !q_app.is_git_blame_overlay_open(),
            "decoded q must dismiss the blame overlay"
        );
        assert!(q_app.git_blame_overlay_lines().is_none());
        assert_eq!(q_app.view_offsets.overlay_scroll, 0);
        assert_eq!(q_app.notification, None);
        assert_eq!(
            snapshot(&q_app),
            snapshot(&esc_app),
            "q dismissal must match Esc state exactly"
        );
        assert_eq!(head_q.load(Ordering::SeqCst), 0);
        assert_eq!(blame_q.load(Ordering::SeqCst), 0);
        assert_eq!(head_e.load(Ordering::SeqCst), 0);
        assert_eq!(blame_e.load(Ordering::SeqCst), 0);
    }
}

// mutant: crates/editxr-app/src/editor/git_view.rs::try_git_diff_key (routing "q" into source editing or leaving blame open fails this test).
// traceability: untraced - R1073-667-BLQC-02 (#667) dismissing blame on `q` preserves document bytes, revision, caret, selection, and undo/redo history and launches no Git/provider work.
#[test]
fn r1073_667_blqc_02_q_dismissal_preserves_document_history_and_runs_no_git() {
    let (mut app, _dir) = create_test_app("first line\nsecond line\nthird line\n");
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(1);
    app.selection_anchor_col = Some(5);

    let current_text = String::from_utf8(app.document_bytes()).expect("UTF-8 fixture");
    let (head_calls, blame_calls) = install_mock_git_providers(&mut app, &current_text);
    install_scrolled_blame_overlay(&mut app);

    let before = snapshot(&app);
    assert!(before.undo_depth > 0, "expected active undo history");
    assert!(before.redo_depth > 0, "expected active redo history");
    assert!(before.blame_open);
    assert!(before.overlay_scroll > 0);

    let q_key = decoded_key(
        KeyCode::Char('q'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "q",
    );
    app.handle_key(&q_key);

    assert!(!app.is_git_blame_overlay_open());
    assert!(!app.is_git_blame_pending());
    assert!(!app.is_git_diff_view_open());
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    assert_eq!(app.notification, None);
    assert_eq!(app.document_bytes(), before.bytes);
    assert_eq!(app.editor_state.document.revision().get(), before.revision);
    assert_eq!(
        app.editor_state.document.saved_revision().get(),
        before.saved_revision
    );
    assert_eq!((app.cursor_row, app.cursor_col), before.caret);
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        before.selection
    );
    assert_eq!(app.scroll_offset, before.scroll_offset);
    assert_eq!(
        app.editor_state.document.history().applied().len(),
        before.undo_depth
    );
    assert_eq!(
        app.editor_state.document.history().redoable().len(),
        before.redo_depth
    );
    assert_eq!(head_calls.load(Ordering::SeqCst), 0);
    assert_eq!(blame_calls.load(Ordering::SeqCst), 0);
}

// mutant: crates/editxr-app/src/editor/git_view.rs::try_git_diff_key (claiming "q" when neither Git overlay is open fails this test).
// traceability: untraced - R1073-667-BLQC-03 (#667) when blame is closed or a higher-priority overlay owns input, ordinary editor typing, HEAD-diff `q` close, and palette input remain unchanged.
#[test]
fn r1073_667_blqc_03_closed_blame_head_diff_and_higher_owners_preserve_q() {
    let q_key = decoded_key(
        KeyCode::Char('q'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "q",
    );

    // 1. Closed blame & closed diff: try_git_diff_key does not claim q, and handle_key types 'q'.
    let (mut closed_app, _dir_c) = create_test_app("alpha\nbeta\n");
    let (head_c, blame_c) = install_mock_git_providers(&mut closed_app, "alpha\nbeta\n");
    let bytes_before = closed_app.document_bytes();
    let rev_before = closed_app.editor_state.document.revision().get();
    assert!(
        !closed_app.try_git_diff_key(&q_key),
        "closed Git overlays must not consume q"
    );
    closed_app.handle_key(&q_key);
    assert_eq!(
        closed_app.document_bytes(),
        [b"q".as_slice(), bytes_before.as_slice()].concat()
    );
    assert_ne!(
        closed_app.editor_state.document.revision().get(),
        rev_before
    );
    assert_eq!(head_c.load(Ordering::SeqCst), 0);
    assert_eq!(blame_c.load(Ordering::SeqCst), 0);

    // 2. HEAD diff overlay open (blame closed): existing HEAD-diff q close behavior stays intact.
    let mut head_lines = String::new();
    let mut live_lines = String::new();
    for idx in 0..20 {
        let _ = writeln!(head_lines, "baseline {idx}");
        let _ = writeln!(live_lines, "modified {idx}");
    }
    let (mut diff_app, _dir_d) = create_test_app(&live_lines);
    let (head_d, blame_d) = install_mock_git_providers(&mut diff_app, &head_lines);
    diff_app.viewport = (80, 8);
    diff_app.open_git_diff_view();
    diff_app.handle_key("down");
    assert!(diff_app.is_git_diff_view_open());
    assert!(!diff_app.is_git_blame_overlay_open());
    assert!(diff_app.view_offsets.overlay_scroll > 0);
    let diff_bytes = diff_app.document_bytes();
    let diff_rev = diff_app.editor_state.document.revision().get();

    diff_app.handle_key(&q_key);
    assert!(!diff_app.is_git_diff_view_open());
    assert_eq!(diff_app.view_offsets.overlay_scroll, 0);
    assert_eq!(diff_app.document_bytes(), diff_bytes);
    assert_eq!(diff_app.editor_state.document.revision().get(), diff_rev);
    assert_eq!(head_d.load(Ordering::SeqCst), 0);
    assert_eq!(blame_d.load(Ordering::SeqCst), 0);

    // 3. Higher-priority surface (Command Palette) owns input: q goes to the palette, not blame.
    let (mut pal_app, _dir_p) = create_test_app("alpha\nbeta\n");
    let (head_p, blame_p) = install_mock_git_providers(&mut pal_app, "alpha\nbeta\n");
    install_scrolled_blame_overlay(&mut pal_app);
    pal_app.open_command_palette();
    pal_app.command_palette.set_query("Git");
    let pal_bytes = pal_app.document_bytes();
    let pal_rev = pal_app.editor_state.document.revision().get();

    pal_app.handle_key(&q_key);
    assert!(pal_app.command_palette.is_open());
    assert_eq!(pal_app.command_palette.query(), "Gitq");
    assert!(pal_app.is_git_blame_overlay_open());
    assert_eq!(pal_app.document_bytes(), pal_bytes);
    assert_eq!(pal_app.editor_state.document.revision().get(), pal_rev);
    assert_eq!(head_p.load(Ordering::SeqCst), 0);
    assert_eq!(blame_p.load(Ordering::SeqCst), 0);
}
