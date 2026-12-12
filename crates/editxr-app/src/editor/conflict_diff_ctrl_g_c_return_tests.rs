//! CDR-01..03 (`r1109-253-conflict-diff-ctrl-g-c-return`, issue #253):
//! While `conflict_modal` and `conflict_diff_lines` are present, decoded `Ctrl+G`
//! and `Ctrl+C` (`Press` and `Repeat`) clear only `conflict_diff_lines` identically
//! to `Escape` and keep the conflict decision modal active without resolving the
//! conflict or mutating document, clipboard, history, or disk state.
#![allow(clippy::too_many_lines)]

use std::path::PathBuf;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{ConflictModal, DiskIdentity};
use editxr_document::BufferRevision;
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::EditorApp;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ConflictSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    dirty: bool,
    resolved_path: PathBuf,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    doc_scroll: usize,
    overlay_scroll: usize,
    clipboard: Option<String>,
    history: editxr_document::History,
    notification: Option<String>,
    conflict_modal: Option<ConflictModal>,
    conflict_diff_lines: Option<Vec<String>>,
    conflict_copy_dest: Option<String>,
}

fn snapshot(app: &EditorApp) -> ConflictSnapshot {
    let revision = app.editor_state.document.revision();
    let saved_revision = app.editor_state.document.saved_revision();
    ConflictSnapshot {
        bytes: app.document_bytes(),
        revision,
        saved_revision,
        dirty: revision != saved_revision,
        resolved_path: app.session.resolved_path().to_path_buf(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        doc_scroll: app.scroll_offset,
        overlay_scroll: app.view_offsets.overlay_scroll,
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        history: app.editor_state.document.history().clone(),
        notification: app.notification.clone(),
        conflict_modal: app.editor_state.conflict_modal.clone(),
        conflict_diff_lines: app.conflict_diff_lines.clone(),
        conflict_copy_dest: app.conflict_copy_dest.clone(),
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

fn arm_conflict_diff(app: &mut EditorApp, line_count: usize, overlay_scroll: usize) {
    app.editor_state.conflict_modal = Some(ConflictModal {
        local_revision: app.editor_state.document.revision(),
        disk_identity: DiskIdentity {
            len: 42,
            modified: None,
            unix_ids: None,
            content_sha256: Some([0xAB; 32]),
        },
        path_key: app
            .editor_state
            .path_key
            .clone()
            .expect("test app must have a path_key"),
    });
    app.conflict_diff_lines = Some(
        (0..line_count)
            .map(|idx| format!("diff row {idx:02} café 界"))
            .collect(),
    );
    app.view_offsets.overlay_scroll = overlay_scroll;
}

fn seed_dirty_editor_with_history(app: &mut EditorApp) {
    let _ = app.render_frame(60, 12);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.scroll_offset = 1;
    app.clipboard.set_internal_buffer("seeded-clip-café");
    app.notification = Some("conflict-diff-notice".into());
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::try_conflict_key (M1: omit "ctrl+g" or "ctrl+c" from the conflict_diff_lines Escape-return guard; M2: dismiss conflict_modal or dispatch ConflictChoice::Keep on "ctrl+g"/"ctrl+c" instead of only clearing conflict_diff_lines).
// traceability: untraced - CDR-01 (#253) while conflict_modal and conflict_diff_lines are present, decoded Ctrl+G and Ctrl+C (Press and Repeat) clear only conflict_diff_lines identically to Escape and keep conflict_modal active across scrolled, empty, single-line, tiny-viewport, and copy/pending-read states.
#[test]
fn cdr_01_alias_matches_existing_action() {
    for (code, modifiers) in [
        (KeyCode::Esc, KeyModifiers::NONE),
        (KeyCode::Char('g'), KeyModifiers::CONTROL),
        (KeyCode::Char('c'), KeyModifiers::CONTROL),
    ] {
        let release = Event::Key(KeyEvent::new_with_kind(
            code,
            modifiers,
            KeyEventKind::Release,
        ));
        assert!(
            decode_event(&release).is_none(),
            "KeyEventKind::Release for {code:?} {modifiers:?} must decode to None"
        );
    }

    let doc = "alpha café\nbeta 界\ngamma\n";

    // 1. Scrolled multi-line, single-line, empty, and tiny-viewport conflict diff parity against Escape across Press and Repeat.
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let ctrl_g = decoded_key(KeyCode::Char('g'), KeyModifiers::CONTROL, kind, "ctrl+g");
        let ctrl_c = decoded_key(KeyCode::Char('c'), KeyModifiers::CONTROL, kind, "ctrl+c");
        let esc = decoded_key(KeyCode::Esc, KeyModifiers::NONE, kind, "esc");

        for (line_count, scroll, viewport) in [
            (20usize, 5usize, (60u16, 12u16)),
            (1usize, 0usize, (60u16, 12u16)),
            (0usize, 0usize, (60u16, 12u16)),
            (10usize, 3usize, (9u16, 2u16)),
        ] {
            for alias_key in [&ctrl_g, &ctrl_c] {
                let (mut alias_app, _dir_a) = create_test_app(doc);
                let (mut esc_app, _dir_e) = create_test_app(doc);
                seed_dirty_editor_with_history(&mut alias_app);
                seed_dirty_editor_with_history(&mut esc_app);
                alias_app.viewport = viewport;
                esc_app.viewport = viewport;
                arm_conflict_diff(&mut alias_app, line_count, scroll);
                arm_conflict_diff(&mut esc_app, line_count, scroll);

                let shared_path_key = alias_app.editor_state.path_key.clone().unwrap();
                let shared_path = alias_app.session.resolved_path().to_path_buf();
                esc_app
                    .editor_state
                    .conflict_modal
                    .as_mut()
                    .unwrap()
                    .path_key = shared_path_key;
                let disk_before = std::fs::read(&shared_path).unwrap();
                let before = snapshot(&alias_app);
                assert!(before.conflict_modal.is_some());
                assert!(before.conflict_diff_lines.is_some());

                alias_app.handle_key(alias_key);
                esc_app.handle_key(&esc);

                assert!(
                    alias_app.conflict_diff_lines.is_none(),
                    "{alias_key} ({kind:?}, lines={line_count}, vp={viewport:?}) must clear conflict_diff_lines"
                );
                assert!(
                    alias_app.editor_state.conflict_modal.is_some(),
                    "{alias_key} ({kind:?}) must keep conflict_modal active"
                );
                assert_eq!(
                    alias_app.editor_state.conflict_modal, before.conflict_modal,
                    "{alias_key} ({kind:?}) must preserve ConflictModal identity fields"
                );
                assert_eq!(
                    alias_app.view_offsets.overlay_scroll, esc_app.view_offsets.overlay_scroll,
                    "{alias_key} ({kind:?}) overlay_scroll must match Escape"
                );
                assert_eq!(
                    alias_app.notification, esc_app.notification,
                    "{alias_key} ({kind:?}) notification must match Escape"
                );
                assert_eq!(alias_app.document_bytes(), before.bytes);
                assert_eq!(alias_app.editor_state.document.revision(), before.revision);
                assert_eq!(
                    alias_app.editor_state.document.saved_revision(),
                    before.saved_revision
                );
                assert_eq!((alias_app.cursor_row, alias_app.cursor_col), before.caret);
                assert_eq!(
                    (
                        alias_app.selection_anchor_row,
                        alias_app.selection_anchor_col
                    ),
                    before.selection
                );
                assert_eq!(
                    alias_app.clipboard.internal_buffer(),
                    Some("seeded-clip-café")
                );
                assert_eq!(alias_app.editor_state.document.history(), &before.history);
                assert_eq!(std::fs::read(&shared_path).unwrap(), disk_before);
            }
        }
    }

    // 2. Precedence over conflict_copy_dest and conflict_read_pending when conflict_diff_lines is also present:
    // Ctrl+G and Ctrl+C clear conflict_diff_lines first identically to Escape without clearing conflict_copy_dest.
    let ctrl_g = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
    );
    let ctrl_c = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+c",
    );
    let esc = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");

    for alias_key in [&ctrl_g, &ctrl_c] {
        let (mut alias_app, _dir_a) = create_test_app(doc);
        let (mut esc_app, _dir_e) = create_test_app(doc);
        seed_dirty_editor_with_history(&mut alias_app);
        seed_dirty_editor_with_history(&mut esc_app);
        arm_conflict_diff(&mut alias_app, 8, 2);
        arm_conflict_diff(&mut esc_app, 8, 2);
        alias_app.conflict_copy_dest = Some("draft-copy.md".to_owned());
        esc_app.conflict_copy_dest = Some("draft-copy.md".to_owned());

        alias_app.handle_key(alias_key);
        esc_app.handle_key(&esc);

        assert!(alias_app.conflict_diff_lines.is_none());
        assert!(alias_app.editor_state.conflict_modal.is_some());
        assert_eq!(alias_app.conflict_copy_dest, esc_app.conflict_copy_dest);
        assert_eq!(
            alias_app.conflict_copy_dest.as_deref(),
            Some("draft-copy.md")
        );
    }
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::try_conflict_key (M3: evaluate the conflict_diff_lines Escape/Ctrl+G/Ctrl+C guard outside the conflict_modal.is_none() check or claim Ctrl+G/Ctrl+C when conflict_modal is closed or shielded).
// traceability: untraced - CDR-02 and CDR-03 (#253) Ctrl+G and Ctrl+C preserve document/clipboard/history state and preserve existing routing when conflict_modal is closed, when conflict_diff_lines is None, or when a higher-priority owner is active.
#[test]
fn cdr_02_controls_preserve_state_and_routing() {
    // Non-vacuous History inequality control.
    let (mut hist_a, _da) = create_test_app("alpha\n");
    let (mut hist_b, _db) = create_test_app("alpha\n");
    for key in ["x", "!", "ctrl+z"] {
        hist_a.handle_key(key);
    }
    for key in ["x", "?", "ctrl+z"] {
        hist_b.handle_key(key);
    }
    assert_ne!(snapshot(&hist_a).history, snapshot(&hist_b).history);

    let ctrl_g = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
    );
    let ctrl_c = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+c",
    );

    // 1. Closed conflict_modal (even if stale conflict_diff_lines were left populated):
    // try_conflict_key returns false, Ctrl+C copies active selection, and Ctrl+G inserts image placeholder (kills M3).
    let (mut closed_app, _dir_closed) = create_test_app("alpha\nbeta\n");
    closed_app.clipboard.set_internal_buffer("prior-clip");
    closed_app.cursor_row = 0;
    closed_app.cursor_col = 0;
    closed_app.selection_anchor_row = Some(0);
    closed_app.selection_anchor_col = Some(5);
    closed_app.conflict_diff_lines = Some(vec!["stale diff line".to_owned()]);
    assert!(closed_app.editor_state.conflict_modal.is_none());
    assert!(!closed_app.try_conflict_key(&ctrl_g));
    assert!(!closed_app.try_conflict_key(&ctrl_c));
    assert!(
        closed_app.conflict_diff_lines.is_some(),
        "try_conflict_key must not mutate conflict_diff_lines when conflict_modal is None"
    );

    closed_app.handle_key(&ctrl_c);
    assert_eq!(
        closed_app.clipboard.internal_buffer(),
        Some("alpha"),
        "closed-conflict Ctrl+C must copy active selection into clipboard"
    );

    closed_app.selection_anchor_row = None;
    closed_app.selection_anchor_col = None;
    closed_app.handle_key(&ctrl_g);
    assert!(
        String::from_utf8_lossy(&closed_app.document_bytes()).starts_with("![image](image.png)"),
        "closed-conflict Ctrl+G must preserve Insert Image placeholder routing"
    );
    closed_app.handle_key("ctrl+z");
    assert_eq!(closed_app.document_bytes(), b"alpha\nbeta\n");

    // 2. Higher-priority owners (recovery_diagnostic and link_confirmation in route_key) shield conflict_diff_lines.
    let (mut app, _dir) = create_test_app("alpha café\nbeta 界\ngamma\n");
    seed_dirty_editor_with_history(&mut app);
    arm_conflict_diff(&mut app, 15, 4);

    app.recovery_diagnostic = Some("recovery-warning".to_owned());
    app.handle_key(&ctrl_g);
    assert!(
        app.recovery_diagnostic.is_none(),
        "higher-priority recovery_diagnostic must consume Ctrl+G first"
    );
    assert!(
        app.conflict_diff_lines.is_some(),
        "recovery_diagnostic must shield conflict_diff_lines from Ctrl+G"
    );

    app.recovery_diagnostic = Some("recovery-warning-2".to_owned());
    app.handle_key(&ctrl_c);
    assert!(
        app.recovery_diagnostic.is_none(),
        "higher-priority recovery_diagnostic must consume Ctrl+C first"
    );
    assert!(
        app.conflict_diff_lines.is_some(),
        "recovery_diagnostic must shield conflict_diff_lines from Ctrl+C"
    );

    app.link_confirmation = Some((
        "https://example.com".to_owned(),
        app.editor_state.document.revision(),
    ));
    app.route_key(&ctrl_g);
    assert!(app.link_confirmation.is_none());
    assert!(
        app.conflict_diff_lines.is_some(),
        "link_confirmation in try_priority_modal_key must shield conflict_diff_lines"
    );

    // 3. While conflict_diff_lines is open, paging and up/down scroll work, and unrelated keys stay swallowed.
    app.viewport = (60, 10);
    app.view_offsets.overlay_scroll = 0;
    app.handle_key("down");
    assert_eq!(app.view_offsets.overlay_scroll, 1);
    app.handle_key("up");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    app.handle_key("page-down");
    assert!(app.view_offsets.overlay_scroll > 0);
    app.handle_key("page-up");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    app.handle_key("x");
    assert!(app.conflict_diff_lines.is_some());
    assert!(app.editor_state.conflict_modal.is_some());

    // 4. Outside Diff (conflict_diff_lines == None), prompt keys ("c"/"s" open copy prompt, Esc keeps local edits) keep existing behavior.
    app.handle_key("esc");
    assert!(app.conflict_diff_lines.is_none());
    assert!(app.editor_state.conflict_modal.is_some());

    app.handle_key("c");
    assert_eq!(app.conflict_copy_dest.as_deref(), Some(""));
    app.handle_key("esc");
    assert!(app.conflict_copy_dest.is_none());
    assert!(app.editor_state.conflict_modal.is_some());

    app.handle_key("esc");
    assert!(
        app.editor_state.conflict_modal.is_none(),
        "Esc on conflict prompt without diff resolves via Keep"
    );
}
