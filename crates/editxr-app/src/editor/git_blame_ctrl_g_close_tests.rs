//! R1077-667-BLCG-01..03: `Ctrl+G` dismisses the read-only Git blame overlay
//! like `Esc`/`q` without editing the document or starting Git work, while
//! preserving printable `g`, closed-overlay Insert Image `Ctrl+G`, and
//! higher-priority overlays.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::git::{
    BlameProvider, BlameRequest, BlameTooltip, BlameUnavailable, HeadBaseline, HeadBaselineOutcome,
    HeadBaselineProvider,
};
use editxr_document::History;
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
        author: "Ålice 界".to_owned(),
        author_mail: None,
        timestamp: 1_700_000_000,
        summary: "fixture blame summary café".to_owned(),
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
struct BlameSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    scroll_offset: usize,
    overlay_scroll: usize,
    history: History,
    notification: Option<String>,
    blame_open: bool,
    diff_open: bool,
    has_baseline_context: bool,
}

fn snapshot(app: &EditorApp) -> BlameSnapshot {
    BlameSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        saved_revision: app.editor_state.document.saved_revision().get(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        scroll_offset: app.scroll_offset,
        overlay_scroll: app.view_offsets.overlay_scroll,
        history: app.editor_state.document.history().clone(),
        notification: app.notification.clone(),
        blame_open: app.is_git_blame_overlay_open(),
        diff_open: app.is_git_diff_view_open(),
        has_baseline_context: app.current_blame_context().is_some(),
    }
}

// mutant: crates/editxr-app/src/editor/git_view.rs::try_git_diff_key (M1 omitting "ctrl+g" from the blame dismiss arm or M2 leaving overlay_scroll non-zero on "ctrl+g" fails this test).
// traceability: untraced - R1077-667-BLCG-01 (#667) decoded Ctrl+G (Press/Repeat) dismisses the scrolled Git blame overlay with exact Esc-equivalent cleanup while Release decodes to None.
#[test]
fn r1077_667_blcg_01_ctrl_g_dismisses_scrolled_blame_overlay_like_esc() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None
    );

    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");

    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let ctrl_g = decoded_key(KeyCode::Char('g'), KeyModifiers::CONTROL, kind, "ctrl+g");

        let (mut cg_app, _dir_cg) = create_test_app("alpha\nbeta\ngamma\n");
        let (mut esc_app, _dir_esc) = create_test_app("alpha\nbeta\ngamma\n");
        let (head_cg, blame_cg) = install_mock_git_providers(&mut cg_app, "alpha\nbeta\ngamma\n");
        let (head_e, blame_e) = install_mock_git_providers(&mut esc_app, "alpha\nbeta\ngamma\n");
        install_scrolled_blame_overlay(&mut cg_app);
        install_scrolled_blame_overlay(&mut esc_app);

        cg_app.handle_key(&ctrl_g);
        esc_app.handle_key(&esc_key);

        assert!(
            !cg_app.is_git_blame_overlay_open(),
            "decoded ctrl+g ({kind:?}) must dismiss the blame overlay"
        );
        assert!(cg_app.git_blame_overlay_lines().is_none());
        assert_eq!(cg_app.view_offsets.overlay_scroll, 0);
        assert_eq!(cg_app.notification, None);
        assert_eq!(
            snapshot(&cg_app),
            snapshot(&esc_app),
            "ctrl+g dismissal must match Esc state exactly"
        );
        assert_eq!(head_cg.load(Ordering::SeqCst), 0);
        assert_eq!(blame_cg.load(Ordering::SeqCst), 0);
        assert_eq!(head_e.load(Ordering::SeqCst), 0);
        assert_eq!(blame_e.load(Ordering::SeqCst), 0);
    }
}

// mutant: crates/editxr-app/src/editor/git_view.rs::try_git_diff_key (M1 ignoring "ctrl+g" or M2 failing to clear overlay_scroll / leaking into document edits fails this test).
// traceability: untraced - R1077-667-BLCG-02 (#667) dismissing Git blame on Ctrl+G preserves document bytes, revision, dirty state, caret, selection, full undo/redo history, and HEAD baseline binding with zero Git provider calls.
#[test]
fn r1077_667_blcg_02_ctrl_g_dismissal_preserves_document_history_and_baseline() {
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
    assert_ne!(before.revision, before.saved_revision);
    assert!(before.history.can_undo());
    assert!(before.history.can_redo());
    assert!(before.blame_open);
    assert!(!before.diff_open);
    assert!(before.overlay_scroll > 0);
    assert!(before.has_baseline_context);

    let ctrl_g = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
    );
    app.handle_key(&ctrl_g);

    let after = snapshot(&app);
    assert!(!after.blame_open);
    assert!(!after.diff_open);
    assert!(!app.is_git_blame_pending());
    assert_eq!(after.overlay_scroll, 0);
    assert_eq!(after.notification, None);
    assert_eq!(after.bytes, before.bytes);
    assert_eq!(after.revision, before.revision);
    assert_eq!(after.saved_revision, before.saved_revision);
    assert_ne!(after.revision, after.saved_revision);
    assert_eq!(after.caret, before.caret);
    assert_eq!(after.selection, before.selection);
    assert_eq!(after.scroll_offset, before.scroll_offset);
    assert_eq!(after.history, before.history);
    assert!(after.has_baseline_context);
    assert_eq!(head_calls.load(Ordering::SeqCst), 0);
    assert_eq!(blame_calls.load(Ordering::SeqCst), 0);
}

// mutant: crates/editxr-app/src/editor/git_view.rs::try_git_diff_key (M3 dismissing Git blame on ordinary printable "g" fails this test).
// traceability: untraced - R1077-667-BLCG-03 (#667) printable g remains a non-dismissing no-op in Git blame, closed-overlay Ctrl+G preserves Insert Image routing, and Command Palette shields an open blame overlay.
#[test]
fn r1077_667_blcg_03_printable_g_closed_insert_image_and_higher_owner_preserved() {
    // 1. Printable "g" while Git blame owns input is a non-dismissing no-op.
    let (mut open_app, _dir_open) = create_test_app("alpha\nbeta\ngamma\n");
    let (head_open, blame_open) = install_mock_git_providers(&mut open_app, "alpha\nbeta\ngamma\n");
    install_scrolled_blame_overlay(&mut open_app);
    let before_g = snapshot(&open_app);

    let plain_g = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "g",
    );
    open_app.handle_key(&plain_g);
    assert_eq!(
        snapshot(&open_app),
        before_g,
        "printable g must leave blame overlay open and state unchanged"
    );
    assert_eq!(head_open.load(Ordering::SeqCst), 0);
    assert_eq!(blame_open.load(Ordering::SeqCst), 0);

    // 2. Higher-priority owner (Command Palette) shields an open blame overlay on Ctrl+G.
    open_app.open_command_palette();
    open_app.command_palette.set_query("Blame");
    let ctrl_g = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
    );
    open_app.handle_key(&ctrl_g);
    assert!(
        open_app.is_git_blame_overlay_open(),
        "Command Palette must shield open blame overlay from ctrl+g"
    );
    assert_eq!(
        open_app.view_offsets.overlay_scroll,
        before_g.overlay_scroll
    );

    // 3. Closed blame overlay preserves existing Ctrl+G Insert Image routing matching Ctrl+Shift+I.
    let (mut cg_closed, _dir_c1) = create_test_app("hello\n");
    let (mut ref_closed, _dir_c2) = create_test_app("hello\n");
    cg_closed.handle_key(&ctrl_g);
    ref_closed.handle_key("ctrl+shift+i");
    assert!(!cg_closed.is_git_blame_overlay_open());
    assert_eq!(cg_closed.document_bytes(), ref_closed.document_bytes());
    assert!(
        String::from_utf8_lossy(&cg_closed.document_bytes()).contains("![image]("),
        "closed-overlay ctrl+g must preserve Insert Image routing"
    );
    assert_eq!(
        cg_closed.editor_state.document.revision(),
        ref_closed.editor_state.document.revision()
    );
    assert_eq!(cg_closed.notification, ref_closed.notification);
}
