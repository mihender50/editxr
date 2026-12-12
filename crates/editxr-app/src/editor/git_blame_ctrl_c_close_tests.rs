//! R1085-667-BOCC-01..03: `Ctrl+C` closes the read-only Git blame overlay
//! like `Esc`/`q`/`Ctrl+G` without editing the document, overwriting the
//! clipboard, or starting Git work, while preserving printable `c`,
//! closed-overlay selection copy on `Ctrl+C`, and higher-priority owners.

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
use editxr_core::state::{DirtyExit, ExitPhase};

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
    clipboard: Option<String>,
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
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        history: app.editor_state.document.history().clone(),
        notification: app.notification.clone(),
        blame_open: app.is_git_blame_overlay_open(),
        diff_open: app.is_git_diff_view_open(),
        has_baseline_context: app.current_blame_context().is_some(),
    }
}

// mutant: crates/editxr-app/src/editor/git_view.rs::try_git_diff_key (M1 omitting "ctrl+c" from the blame dismiss arm or M2 leaving overlay_scroll non-zero / notification non-None on "ctrl+c" fails this test).
// traceability: untraced - R1085-667-BOCC-01 (#667) decoded Ctrl+C (Press/Repeat) closes the scrolled Git blame overlay with exact Esc/q/Ctrl+G-equivalent cleanup while Release decodes to None.
#[test]
fn r1085_667_bocc_01_ctrl_c_closes_scrolled_blame_overlay_like_esc_q_and_ctrl_g() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None
    );

    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");
    let q_key = decoded_key(
        KeyCode::Char('q'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "q",
    );
    let ctrl_g_key = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
    );

    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let ctrl_c = decoded_key(KeyCode::Char('c'), KeyModifiers::CONTROL, kind, "ctrl+c");

        let (mut cc_app, _dir_cc) = create_test_app("alpha\nbeta\ngamma\n");
        let (mut esc_app, _dir_esc) = create_test_app("alpha\nbeta\ngamma\n");
        let (mut q_app, _dir_q) = create_test_app("alpha\nbeta\ngamma\n");
        let (mut ctrl_g_app, _dir_ctrl_g) = create_test_app("alpha\nbeta\ngamma\n");

        let (head_cc, blame_cc) = install_mock_git_providers(&mut cc_app, "alpha\nbeta\ngamma\n");
        let (head_e, blame_e) = install_mock_git_providers(&mut esc_app, "alpha\nbeta\ngamma\n");
        let (head_q, blame_q) = install_mock_git_providers(&mut q_app, "alpha\nbeta\ngamma\n");
        let (head_ctrl_g, blame_ctrl_g) =
            install_mock_git_providers(&mut ctrl_g_app, "alpha\nbeta\ngamma\n");

        for app in [&mut cc_app, &mut esc_app, &mut q_app, &mut ctrl_g_app] {
            app.clipboard.set_internal_buffer("seeded-clip");
            install_scrolled_blame_overlay(app);
        }

        cc_app.handle_key(&ctrl_c);
        esc_app.handle_key(&esc_key);
        q_app.handle_key(&q_key);
        ctrl_g_app.handle_key(&ctrl_g_key);

        assert!(
            !cc_app.is_git_blame_overlay_open(),
            "decoded ctrl+c ({kind:?}) must close the blame overlay"
        );
        assert!(cc_app.git_blame_overlay_lines().is_none());
        assert_eq!(cc_app.view_offsets.overlay_scroll, 0);
        assert_eq!(cc_app.notification, None);
        assert_eq!(
            snapshot(&cc_app),
            snapshot(&esc_app),
            "ctrl+c dismissal must match Esc state exactly"
        );
        assert_eq!(
            snapshot(&cc_app),
            snapshot(&q_app),
            "ctrl+c dismissal must match q state exactly"
        );
        assert_eq!(
            snapshot(&cc_app),
            snapshot(&ctrl_g_app),
            "ctrl+c dismissal must match ctrl+g state exactly"
        );
        assert_eq!(head_cc.load(Ordering::SeqCst), 0);
        assert_eq!(blame_cc.load(Ordering::SeqCst), 0);
        assert_eq!(head_e.load(Ordering::SeqCst), 0);
        assert_eq!(blame_e.load(Ordering::SeqCst), 0);
        assert_eq!(head_q.load(Ordering::SeqCst), 0);
        assert_eq!(blame_q.load(Ordering::SeqCst), 0);
        assert_eq!(head_ctrl_g.load(Ordering::SeqCst), 0);
        assert_eq!(blame_ctrl_g.load(Ordering::SeqCst), 0);
    }
}

// mutant: crates/editxr-app/src/editor/git_view.rs::try_git_diff_key (M1 ignoring "ctrl+c" or M2 failing to clear overlay_scroll/notification or leaking into editor selection copy fails this test).
// traceability: untraced - R1085-667-BOCC-02 (#667) closing Git blame on Ctrl+C preserves diff_open, dirty Unicode document bytes, revision, saved revision, dirty flag, caret, selection, seeded clipboard even with active selection, full undo/redo history, and baseline binding with zero Git provider calls.
#[test]
fn r1085_667_bocc_02_ctrl_c_close_preserves_document_clipboard_history_and_baseline() {
    let (mut app, _dir) = create_test_app("first café\nsecond 界 line\nthird line\n");
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(1);
    app.selection_anchor_col = Some(6);
    app.clipboard.set_internal_buffer("seeded-clipboard-café");

    let current_text = String::from_utf8(app.document_bytes()).expect("UTF-8 fixture");
    let (head_calls, blame_calls) = install_mock_git_providers(&mut app, &current_text);
    install_scrolled_blame_overlay(&mut app);

    let before = snapshot(&app);
    assert!(!app.editor_state.document.is_clean());
    assert_ne!(before.revision, before.saved_revision);
    assert!(before.history.can_undo());
    assert!(before.history.can_redo());
    assert!(before.blame_open);
    assert!(!before.diff_open);
    assert!(before.overlay_scroll > 0);
    assert_eq!(
        before.clipboard.as_deref(),
        Some("seeded-clipboard-café"),
        "precondition: seeded clipboard must be set before Ctrl+C"
    );
    assert!(
        app.selection_range().is_some(),
        "precondition: active selection exists while blame overlay is open"
    );
    assert!(before.has_baseline_context);

    let ctrl_c = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+c",
    );
    app.handle_key(&ctrl_c);

    let after = snapshot(&app);
    assert!(!after.blame_open);
    assert!(!after.diff_open);
    assert!(!app.is_git_blame_pending());
    assert_eq!(after.overlay_scroll, 0);
    assert_eq!(after.notification, None);
    assert_eq!(after.bytes, before.bytes);
    assert_eq!(after.revision, before.revision);
    assert_eq!(after.saved_revision, before.saved_revision);
    assert!(!app.editor_state.document.is_clean());
    assert_eq!(after.caret, before.caret);
    assert_eq!(after.selection, before.selection);
    assert_eq!(after.scroll_offset, before.scroll_offset);
    assert_eq!(
        after.clipboard,
        Some("seeded-clipboard-café".to_owned()),
        "closing blame overlay on Ctrl+C must not overwrite seeded clipboard from active selection"
    );
    assert_eq!(after.history, before.history);
    assert!(after.has_baseline_context);
    assert_eq!(head_calls.load(Ordering::SeqCst), 0);
    assert_eq!(blame_calls.load(Ordering::SeqCst), 0);
}

// mutant: crates/editxr-app/src/editor/git_view.rs::try_git_diff_key (M3 closing Git blame on ordinary printable "c", M1 omitting "ctrl+c", or M2 leaving overlay_scroll/notification non-zero fails this test).
// traceability: untraced - R1085-667-BOCC-03 (#667) printable c stays swallowed in Git blame overlay, closed-overlay Ctrl+C copies active selection into clipboard, and higher-priority owners (CommandPalette, DirtyExit) shield an open blame overlay.
#[test]
fn r1085_667_bocc_03_printable_c_closed_selection_copy_and_higher_owners_preserved() {
    // 1. Printable "c" (Press and Repeat) while Git blame owns input is swallowed without closing or mutating state.
    let (mut open_app, _dir_open) = create_test_app("alpha\nbeta\ngamma\n");
    open_app.handle_key("!");
    open_app.clipboard.set_internal_buffer("keep-clipboard");
    let (head_open, blame_open) =
        install_mock_git_providers(&mut open_app, "!alpha\nbeta\ngamma\n");
    install_scrolled_blame_overlay(&mut open_app);
    let before_c = snapshot(&open_app);

    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let plain_c = decoded_key(KeyCode::Char('c'), KeyModifiers::NONE, kind, "c");
        open_app.handle_key(&plain_c);
        assert_eq!(
            snapshot(&open_app),
            before_c,
            "printable c ({kind:?}) must leave blame overlay open and state unchanged"
        );
    }
    assert_eq!(head_open.load(Ordering::SeqCst), 0);
    assert_eq!(blame_open.load(Ordering::SeqCst), 0);

    // 2. Higher-priority owner CommandPalette shields an open blame overlay on Ctrl+C.
    open_app.open_command_palette();
    open_app.command_palette.set_query("Blame");
    let ctrl_c = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+c",
    );
    open_app.handle_key(&ctrl_c);
    assert!(
        !open_app.command_palette.is_open(),
        "CommandPalette must consume Ctrl+C first"
    );
    assert!(
        open_app.is_git_blame_overlay_open(),
        "CommandPalette must shield open blame overlay from Ctrl+C"
    );
    assert_eq!(
        open_app.view_offsets.overlay_scroll,
        before_c.overlay_scroll
    );

    // 3. Higher-priority owner DirtyExit shields an open blame overlay on Ctrl+C.
    open_app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    open_app.handle_key(&ctrl_c);
    assert_eq!(
        open_app.exit_phase,
        ExitPhase::Editing,
        "DirtyExit prompt must consume Ctrl+C first"
    );
    assert!(
        open_app.is_git_blame_overlay_open(),
        "DirtyExit prompt must shield open blame overlay from Ctrl+C"
    );
    assert_eq!(
        open_app.view_offsets.overlay_scroll,
        before_c.overlay_scroll
    );

    // 4. Once higher-priority owners are closed, Ctrl+C reaches try_git_diff_key and closes the blame overlay.
    open_app.handle_key(&ctrl_c);
    assert!(!open_app.is_git_blame_overlay_open());
    assert_eq!(open_app.view_offsets.overlay_scroll, 0);
    assert_eq!(open_app.notification, None);

    // 5. Closed blame overlay does not consume Ctrl+C in try_git_diff_key and preserves normal selection copy into clipboard.
    assert!(!open_app.try_git_diff_key(&ctrl_c));
    let (mut copy_app, _dir_copy) = create_test_app("alpha\nbeta\n");
    copy_app.clipboard.set_internal_buffer("prior-clip");
    copy_app.cursor_row = 0;
    copy_app.cursor_col = 0;
    copy_app.selection_anchor_row = Some(0);
    copy_app.selection_anchor_col = Some(5);
    let bytes_before = copy_app.document_bytes();
    let rev_before = copy_app.editor_state.document.revision();

    copy_app.handle_key(&ctrl_c);
    assert!(!copy_app.is_git_blame_overlay_open());
    assert_eq!(
        copy_app.clipboard.internal_buffer(),
        Some("alpha"),
        "closed-overlay Ctrl+C must copy the active selection into clipboard"
    );
    assert_eq!(copy_app.document_bytes(), bytes_before);
    assert_eq!(copy_app.editor_state.document.revision(), rev_before);
}
