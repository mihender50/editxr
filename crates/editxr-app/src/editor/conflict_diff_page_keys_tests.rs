//! R1080-253-CDPK-01..03: Conflict modal diff preview scrolls via decoded
//! terminal `PageUp` (`"page-up"`) and `PageDown` (`"page-down"`) identically to
//! `"pageup"` and `"pagedown"`, keeping `conflict_modal` and `conflict_diff_lines`
//! open, clamping when content fits within the viewport, preserving document/history/
//! notification state, and leaving closed-modal document paging and higher-priority
//! owners unchanged.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{ConflictModal, DiskIdentity};
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::*;

#[derive(Debug, PartialEq, Eq)]
struct ConflictDiffSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    dirty: bool,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    doc_scroll: usize,
    hscroll: usize,
    undo_depth: usize,
    redo_depth: usize,
    notification: Option<String>,
    conflict_modal_open: bool,
    conflict_diff_lines: Option<Vec<String>>,
}

fn snapshot(app: &EditorApp) -> ConflictDiffSnapshot {
    let rev = app.editor_state.document.revision().get();
    let saved = app.editor_state.document.saved_revision().get();
    ConflictDiffSnapshot {
        bytes: app.document_bytes(),
        revision: rev,
        saved_revision: saved,
        dirty: rev != saved,
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        doc_scroll: app.scroll_offset,
        hscroll: app.view_offsets.hscroll,
        undo_depth: app.editor_state.document.history().applied().len(),
        redo_depth: app.editor_state.document.history().redoable().len(),
        notification: app.notification.clone(),
        conflict_modal_open: app.editor_state.conflict_modal.is_some(),
        conflict_diff_lines: app.conflict_diff_lines.clone(),
    }
}

fn decoded_key(
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
    expected: &str,
) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    let Some(InputEvent::Key(key)) = decode_event(&event) else {
        panic!("expected decode_event to produce InputEvent::Key for {expected}");
    };
    assert_eq!(key, expected);
    key
}

fn arm_conflict_diff(app: &mut EditorApp, line_count: usize) {
    app.editor_state.conflict_modal = Some(ConflictModal {
        local_revision: app.editor_state.document.revision(),
        disk_identity: DiskIdentity {
            len: 42,
            modified: None,
            unix_ids: None,
            content_sha256: None,
        },
        path_key: app
            .editor_state
            .path_key
            .clone()
            .expect("test app must have a path_key"),
    });
    app.conflict_diff_lines = Some(
        (0..line_count)
            .map(|idx| format!("diff row {idx:02}"))
            .collect(),
    );
    app.view_offsets.overlay_scroll = 0;
}

fn seed_dirty_editor_with_history(app: &mut EditorApp) {
    let _ = app.render_frame(60, 12);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    assert!(app.editor_state.document.history().can_redo());
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.scroll_offset = 1;
    app.notification = Some("conflict-notice".into());
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::try_conflict_key: omit "page-down" or "page-up" from the conflict_diff_lines scroll match arm so decoded terminal PageDown/PageUp keys are ignored
// traceability: untraced - R1080-253-CDPK-01 (#253) decoded PageDown ("page-down") and PageUp ("page-up") via Press and Repeat scroll view_offsets.overlay_scroll identically to twin "pagedown" and "pageup" calls across step and clamp bounds while Release yields None.
#[test]
fn r1080_253_cdpk_01_decoded_page_down_and_page_up_scroll_conflict_diff_like_pagedown_and_pageup() {
    for code in [KeyCode::PageDown, KeyCode::PageUp] {
        let release = Event::Key(KeyEvent::new_with_kind(
            code,
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        assert_eq!(
            decode_event(&release),
            None,
            "terminal decoder must ignore KeyEventKind::Release for {code:?}"
        );
    }

    // Viewport height 12 -> capacity = 10, rows = 9. With total = 25 lines, last = 16.
    // PageDown steps: 0 -> 9 -> 16 (clamped) -> 16 (clamped).
    // PageUp steps: 16 -> 7 -> 0 (clamped) -> 0 (clamped).
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let page_down = decoded_key(KeyCode::PageDown, KeyModifiers::NONE, kind, "page-down");
        let page_up = decoded_key(KeyCode::PageUp, KeyModifiers::NONE, kind, "page-up");

        let initial = "alpha\nbeta\ngamma\ndelta\n";
        let (mut decoded_app, _d1) = create_test_app(initial);
        let (mut legacy_app, _d2) = create_test_app(initial);
        seed_dirty_editor_with_history(&mut decoded_app);
        seed_dirty_editor_with_history(&mut legacy_app);
        decoded_app.viewport = (60, 12);
        legacy_app.viewport = (60, 12);
        arm_conflict_diff(&mut decoded_app, 25);
        arm_conflict_diff(&mut legacy_app, 25);
        let before = snapshot(&decoded_app);

        for expected_scroll in [9usize, 16, 16] {
            decoded_app.handle_key(&page_down);
            legacy_app.handle_key("pagedown");
            assert_eq!(
                decoded_app.view_offsets.overlay_scroll, expected_scroll,
                "decoded page-down ({kind:?}) must advance and clamp overlay_scroll to {expected_scroll}"
            );
            assert_eq!(
                decoded_app.view_offsets.overlay_scroll,
                legacy_app.view_offsets.overlay_scroll
            );
            assert_eq!(snapshot(&decoded_app), before);
            assert_eq!(snapshot(&decoded_app), snapshot(&legacy_app));
        }

        for expected_scroll in [7usize, 0, 0] {
            decoded_app.handle_key(&page_up);
            legacy_app.handle_key("pageup");
            assert_eq!(
                decoded_app.view_offsets.overlay_scroll, expected_scroll,
                "decoded page-up ({kind:?}) must step back and clamp overlay_scroll to {expected_scroll}"
            );
            assert_eq!(
                decoded_app.view_offsets.overlay_scroll,
                legacy_app.view_offsets.overlay_scroll
            );
            assert_eq!(snapshot(&decoded_app), before);
            assert_eq!(snapshot(&decoded_app), snapshot(&legacy_app));
        }
    }
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::try_conflict_key: close conflict_diff_lines = None or invert page-up/page-down direction when paging the conflict diff preview
// traceability: untraced - R1080-253-CDPK-02 (#253) paging conflict_diff_lines on "page-down"/"page-up" keeps conflict_modal and conflict_diff_lines open, clamps short fitting diffs to 0, and preserves document bytes, revision, dirty state, caret, selection, history, and notification.
#[test]
fn r1080_253_cdpk_02_paging_keeps_conflict_diff_open_clamps_short_diff_and_preserves_editor_state()
{
    let page_down = decoded_key(
        KeyCode::PageDown,
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "page-down",
    );
    let page_up = decoded_key(
        KeyCode::PageUp,
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "page-up",
    );

    let (mut app, _dir) = create_test_app("line 1\nline 2\nline 3\n");
    seed_dirty_editor_with_history(&mut app);
    app.viewport = (60, 10); // capacity = 8, rows = 7

    // 1. Tall diff (20 lines -> last = 13): page-down advances 0 -> 7 -> 13, page-up steps 13 -> 6 -> 0,
    //    keeping conflict_modal and conflict_diff_lines open and preserving all document/editor fields.
    arm_conflict_diff(&mut app, 20);
    let tall_before = snapshot(&app);
    assert!(tall_before.dirty);
    assert!(tall_before.undo_depth > 0);
    assert!(tall_before.redo_depth > 0);

    app.handle_key(&page_down);
    assert_eq!(app.view_offsets.overlay_scroll, 7);
    assert!(app.editor_state.conflict_modal.is_some());
    assert!(app.conflict_diff_lines.is_some());
    assert_eq!(snapshot(&app), tall_before);

    app.handle_key(&page_down);
    assert_eq!(app.view_offsets.overlay_scroll, 13);
    assert_eq!(snapshot(&app), tall_before);

    app.handle_key(&page_up);
    assert_eq!(app.view_offsets.overlay_scroll, 6);
    assert_eq!(snapshot(&app), tall_before);

    app.handle_key(&page_up);
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    assert_eq!(snapshot(&app), tall_before);

    // 2. Short and exact-fit diffs (0, 3, and 8 lines <= capacity 8): overlay_scroll stays 0
    //    and conflict_diff_lines stays open.
    for short_len in [0usize, 3, 8] {
        arm_conflict_diff(&mut app, short_len);
        app.view_offsets.overlay_scroll = 5;
        let short_before = snapshot(&app);

        app.handle_key(&page_down);
        assert_eq!(
            app.view_offsets.overlay_scroll, 0,
            "short diff (len={short_len}) must clamp overlay_scroll to 0 on page-down"
        );
        assert_eq!(snapshot(&app), short_before);

        app.view_offsets.overlay_scroll = 5;
        app.handle_key(&page_up);
        assert_eq!(
            app.view_offsets.overlay_scroll, 0,
            "short diff (len={short_len}) must clamp overlay_scroll to 0 on page-up"
        );
        assert_eq!(snapshot(&app), short_before);
    }

    // 3. Esc still closes conflict_diff_lines while keeping conflict_modal open.
    app.handle_key("esc");
    assert!(
        app.conflict_diff_lines.is_none(),
        "Esc must still close conflict_diff_lines"
    );
    assert!(
        app.editor_state.conflict_modal.is_some(),
        "Esc from diff view must return to conflict_modal prompt"
    );
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::try_conflict_key: swallow "page-down"/"page-up" even when conflict_modal is None so ordinary document PageDown/PageUp paging stops moving the caret
// traceability: untraced - R1080-253-CDPK-03 (#253) ordinary document PageUp/PageDown with no open conflict modal and higher-priority owners (link_confirmation / recovery_modal / DirtyExit) remain unchanged.
#[test]
fn r1080_253_cdpk_03_closed_conflict_modal_and_higher_priority_owners_stay_unchanged() {
    let page_down = decoded_key(
        KeyCode::PageDown,
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "page-down",
    );
    let page_up = decoded_key(
        KeyCode::PageUp,
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "page-up",
    );

    // 1. With no conflict_modal open, decoded "page-down" and "page-up" page the document caret (step 8 at height 10) without touching overlay_scroll.
    let doc = (0..30)
        .map(|i| format!("doc line {i:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    let (mut doc_app, _d1) = create_test_app(&doc);
    let _ = doc_app.render_frame(60, 10);
    assert!(doc_app.editor_state.conflict_modal.is_none());

    doc_app.handle_key(&page_down);
    assert_eq!(
        doc_app.cursor_row, 8,
        "document PageDown must move caret down by page step when conflict_modal is closed"
    );
    assert_eq!(doc_app.view_offsets.overlay_scroll, 0);

    doc_app.handle_key(&page_up);
    assert_eq!(doc_app.cursor_row, 0);
    assert_eq!(doc_app.view_offsets.overlay_scroll, 0);

    // 2. Higher-priority link_confirmation in try_priority_modal_key / route_key shields conflict_diff_lines from scrolling.
    let (mut layered_app, _d3) = create_test_app("alpha\nbeta\n");
    layered_app.viewport = (60, 10);
    arm_conflict_diff(&mut layered_app, 25);
    layered_app.view_offsets.overlay_scroll = 4;
    layered_app.link_confirmation = Some((
        "https://example.com".to_owned(),
        layered_app.editor_state.document.revision(),
    ));
    layered_app.route_key(&page_down);
    assert_eq!(
        layered_app.view_offsets.overlay_scroll, 4,
        "link_confirmation above conflict_modal in try_priority_modal_key must shield conflict_diff_lines"
    );
    assert!(layered_app.link_confirmation.is_some());

    // 3. Higher-priority recovery_diagnostic in try_priority_modal_key and ExitPhase::DirtyExit stay unchanged.
    layered_app.recovery_diagnostic = Some("recovery notice".to_owned());
    layered_app.view_offsets.overlay_scroll = 4;
    layered_app.handle_key(&page_down);
    assert_eq!(
        layered_app.view_offsets.overlay_scroll, 4,
        "higher-priority recovery_diagnostic must consume the key before try_conflict_key"
    );
    assert!(layered_app.recovery_diagnostic.is_none());
    assert!(
        layered_app.link_confirmation.is_none(),
        "handle_key must cancel superseded link_confirmation when modal is active"
    );

    layered_app.editor_state.conflict_modal = None;
    layered_app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    layered_app.handle_key(&page_down);
    assert_eq!(
        layered_app.exit_phase,
        ExitPhase::DirtyExit(DirtyExit::Prompt),
        "DirtyExit prompt must remain open on PageDown"
    );
    assert_eq!(layered_app.view_offsets.overlay_scroll, 4);
}
