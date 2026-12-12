//! R1080-253-RDPK-01..03: `PageUp` and `PageDown` scroll `RecoveryView::Diff` via decoded terminal keys.

use std::path::Path;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::history::HistoryIntent;
use editxr_core::state::{RecoveryDiskMatch, RecoveryModal};
use editxr_document::{BufferRevision, History};
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::{EditorApp, RecoveryView};
use crate::testutil::ScratchDir;

fn decode_key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> Option<String> {
    match decode_event(&Event::Key(KeyEvent::new_with_kind(code, modifiers, kind))) {
        Some(InputEvent::Key(name)) => Some(name),
        None => None,
        other => panic!("unexpected decoded input for {code:?} {modifiers:?}: {other:?}"),
    }
}

fn press_decoded_kind(
    app: &mut EditorApp,
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
) -> String {
    let key = decode_key(code, modifiers, kind)
        .unwrap_or_else(|| panic!("expected key for {code:?} {modifiers:?} {kind:?}"));
    app.handle_key(&key);
    key
}

fn press_plain(app: &mut EditorApp, code: KeyCode) -> String {
    press_decoded_kind(app, code, KeyModifiers::NONE, KeyEventKind::Press)
}

fn open_same_path_app(path: &Path) -> EditorApp {
    let (session, doc) = crate::session::Session::open(path).unwrap();
    let opts = crate::cli::OpenOptions {
        path: path.to_path_buf(),
        readonly: false,
        line: None,
        workspace_root: None,
    };
    EditorApp::new(session, &doc, &opts)
}

fn install_recovery_modal(app: &mut EditorApp, dir: &ScratchDir) {
    let disk_lines = "disk line\n".repeat(30);
    let rec_lines = "recovered line\n".repeat(30);
    app.editor_state.recovery_modal = Some(RecoveryModal {
        canonical_path: app.session.resolved_path().to_path_buf(),
        recovered_revision: app.editor_state.document.revision(),
        disk_status: RecoveryDiskMatch::DiskUnchanged,
        record_path: dir.write("recovery-checkpoint.exr", b"checkpoint"),
        recovered_content: rec_lines,
        disk_content: Some(disk_lines),
    });
    app.recovery_view = RecoveryView::Prompt;
    app.view_offsets.overlay_scroll = 0;
}

fn app_in_recovery_diff(viewport: (u16, u16)) -> (EditorApp, ScratchDir) {
    let (mut app, dir) = create_test_app("Alpha e\u{301}cole\nsecond line\nthird line\n");
    app.viewport = viewport;
    install_recovery_modal(&mut app, &dir);
    app.handle_key("v");
    assert!(app.recovery_view == RecoveryView::Diff);
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    assert!(!app.recovery_diff_lines.is_empty());
    (app, dir)
}

#[derive(Debug, PartialEq, Eq)]
struct StateSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    clean: bool,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    scroll: usize,
    history: History,
    notification: Option<String>,
    modal_present: bool,
    diff_lines: Vec<String>,
}

fn capture_state(app: &EditorApp) -> StateSnapshot {
    StateSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision(),
        saved_revision: app.editor_state.document.saved_revision(),
        clean: app.editor_state.document.is_clean(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        scroll: app.scroll_offset,
        history: app.editor_state.document.history().clone(),
        notification: app.notification.clone(),
        modal_present: app.editor_state.recovery_modal.is_some(),
        diff_lines: app.recovery_diff_lines.clone(),
    }
}

// mutant: omit "page-down" or "page-up" from RecoveryView::Diff in EditorApp::route_key or swap saturating_add and saturating_sub.
// traceability: untraced - R1080-253-RDPK-01 (#253) Decoded PageDown ("page-down") and PageUp ("page-up") (Press and Repeat) adjust view_offsets.overlay_scroll identically to twin "pagedown" and "pageup" calls while Release decodes to None; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1080_253_rdpk_01_page_down_and_page_up_scroll_diff_matching_pagedown_and_pageup_twins() {
    assert_eq!(
        decode_key(KeyCode::PageDown, KeyModifiers::NONE, KeyEventKind::Release),
        None
    );
    assert_eq!(
        decode_key(KeyCode::PageUp, KeyModifiers::NONE, KeyEventKind::Release),
        None
    );

    // Viewport height 10 -> page = (10 - 3).max(1) = 7.
    let (mut app, _dir) = app_in_recovery_diff((80, 10));
    let (mut twin, _tdir) = app_in_recovery_diff((80, 10));

    let steps = [
        (
            KeyCode::PageDown,
            KeyEventKind::Press,
            "page-down",
            "pagedown",
            7,
        ),
        (
            KeyCode::PageDown,
            KeyEventKind::Repeat,
            "page-down",
            "pagedown",
            14,
        ),
        (KeyCode::PageUp, KeyEventKind::Press, "page-up", "pageup", 7),
        (
            KeyCode::PageUp,
            KeyEventKind::Repeat,
            "page-up",
            "pageup",
            0,
        ),
        (KeyCode::PageUp, KeyEventKind::Press, "page-up", "pageup", 0),
    ];
    for (code, kind, expected_decoded, twin_key, want_scroll) in steps {
        let key = press_decoded_kind(&mut app, code, KeyModifiers::NONE, kind);
        assert_eq!(key, expected_decoded);
        twin.handle_key(twin_key);
        assert_eq!(app.view_offsets.overlay_scroll, want_scroll);
        assert_eq!(
            app.view_offsets.overlay_scroll,
            twin.view_offsets.overlay_scroll
        );
        assert!(app.recovery_view == RecoveryView::Diff);
    }

    // Threshold boundaries for page = (viewport.1 as usize).saturating_sub(3).max(1): heights 0, 2, 3, 4, 5.
    for (h, want_page) in [(0u16, 1usize), (2, 1), (3, 1), (4, 1), (5, 2)] {
        let (mut b_app, _bdir) = app_in_recovery_diff((80, h));
        press_plain(&mut b_app, KeyCode::PageDown);
        assert_eq!(b_app.view_offsets.overlay_scroll, want_page, "height={h}");
        press_plain(&mut b_app, KeyCode::PageUp);
        assert_eq!(b_app.view_offsets.overlay_scroll, 0, "height={h}");
    }

    // Existing Up/Down (+1/-1) and Esc return-to-prompt routes in RecoveryView::Diff remain intact.
    press_plain(&mut app, KeyCode::Down);
    assert_eq!(app.view_offsets.overlay_scroll, 1);
    press_plain(&mut app, KeyCode::Up);
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    press_plain(&mut app, KeyCode::PageDown);
    assert_eq!(app.view_offsets.overlay_scroll, 7);
    press_plain(&mut app, KeyCode::Esc);
    assert!(app.recovery_view == RecoveryView::Prompt);
    assert_eq!(app.view_offsets.overlay_scroll, 0);
}

// mutant: reset self.recovery_view = RecoveryView::Prompt on "page-down" or "page-up", clear recovery_modal, or mutate document/history state.
// traceability: untraced - R1080-253-RDPK-02 (#253) Paging the recovery diff via "page-down"/"page-up" keeps recovery_view == RecoveryView::Diff and recovery_modal intact without mutating document bytes, revision, dirty state, caret, selection, undo/redo history, or notification; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1080_253_rdpk_02_paging_preserves_diff_view_recovery_modal_and_document_state() {
    let doc = "Alpha e\u{301}cole 漢字\nsecond line\nthird line\n";
    let (mut app, dir) = create_test_app(doc);

    // Non-vacuous History equality control: equal (applied, redoable) lengths with distinct HistoryEntry contents must differ.
    let probe_path = dir.write("hist-probe.md", doc.as_bytes());
    let mut twin_a = open_same_path_app(&probe_path);
    let mut twin_b = open_same_path_app(&probe_path);
    twin_b.editor_state.document_key = twin_a.editor_state.document_key;
    for k in ["down", "!", "ctrl+z"] {
        twin_a.handle_key(k);
    }
    for k in ["down", "?", "ctrl+z"] {
        twin_b.handle_key(k);
    }
    assert_ne!(capture_state(&twin_a), capture_state(&twin_b));

    // Seed dirty document with both undo and redo entries, caret, selection, scroll, and notification before opening recovery diff.
    app.handle_key("down");
    app.handle_key("!");
    app.handle_key("?");
    app.apply_history(HistoryIntent::Undo);
    app.cursor_row = 1;
    app.cursor_col = 1;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(2);
    app.scroll_offset = 1;
    app.viewport = (80, 9);
    install_recovery_modal(&mut app, &dir);
    app.handle_key("v");
    app.notification = Some("standing recovery notice".to_owned());

    let snap_before = capture_state(&app);
    assert!(!snap_before.clean && snap_before.modal_present);
    assert!(snap_before.history.can_undo() && snap_before.history.can_redo());

    for (code, kind, want_scroll) in [
        (KeyCode::PageDown, KeyEventKind::Press, 6usize),
        (KeyCode::PageDown, KeyEventKind::Repeat, 12),
        (KeyCode::PageUp, KeyEventKind::Press, 6),
        (KeyCode::PageUp, KeyEventKind::Repeat, 0),
    ] {
        press_decoded_kind(&mut app, code, KeyModifiers::NONE, kind);
        assert!(app.recovery_view == RecoveryView::Diff);
        assert!(app.editor_state.recovery_modal.is_some());
        assert_eq!(app.view_offsets.overlay_scroll, want_scroll);
        assert_eq!(capture_state(&app), snap_before);
    }
}

// mutant: allow PageDown/PageUp in RecoveryView::Prompt to trigger recovery/discard/diff or bypass global emergency stop precedence.
// traceability: untraced - R1080-253-RDPK-03 (#253) In RecoveryView::Prompt, PageDown and PageUp neither accept recovery/discard choices nor open RecoveryView::Diff, tiny viewports saturate at 0 without underflow, and global precedence (ctrl+shift+esc) applies before recovery_modal; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1080_253_rdpk_03_prompt_view_saturation_and_global_precedence_preserved() {
    let (mut app, dir) = create_test_app("Prompt line 1\nPrompt line 2\n");
    app.viewport = (80, 2);
    install_recovery_modal(&mut app, &dir);
    let prompt_snap = capture_state(&app);
    assert!(app.recovery_view == RecoveryView::Prompt);

    // Gherkin Scenario 2 (part 1): PageDown/PageUp in RecoveryView::Prompt do not trigger Recover/Discard/ViewDiff or scroll.
    for (code, kind) in [
        (KeyCode::PageDown, KeyEventKind::Press),
        (KeyCode::PageDown, KeyEventKind::Repeat),
        (KeyCode::PageUp, KeyEventKind::Press),
        (KeyCode::PageUp, KeyEventKind::Repeat),
    ] {
        press_decoded_kind(&mut app, code, KeyModifiers::NONE, kind);
        assert!(app.recovery_view == RecoveryView::Prompt);
        assert!(app.editor_state.recovery_modal.is_some());
        assert_eq!(app.view_offsets.overlay_scroll, 0);
        assert_eq!(capture_state(&app), prompt_snap);
    }

    // Gherkin Scenario 2 (part 2): enter RecoveryView::Diff at height 2 (page=1), PageUp at scroll 0 saturates at 0 without underflow.
    app.handle_key("v");
    assert!(app.recovery_view == RecoveryView::Diff);
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    press_decoded_kind(
        &mut app,
        KeyCode::PageUp,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    assert!(app.recovery_view == RecoveryView::Diff);
    press_decoded_kind(
        &mut app,
        KeyCode::PageDown,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(app.view_offsets.overlay_scroll, 1);
    press_decoded_kind(
        &mut app,
        KeyCode::PageUp,
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    );
    assert_eq!(app.view_offsets.overlay_scroll, 0);

    // Global precedence (ctrl+shift+esc) runs before recovery_modal even while RecoveryView::Diff is active.
    app.handle_key("ctrl+shift+esc");
    assert_eq!(app.notification.as_deref(), Some("No agents running"));
    assert!(app.recovery_view == RecoveryView::Diff);
}
