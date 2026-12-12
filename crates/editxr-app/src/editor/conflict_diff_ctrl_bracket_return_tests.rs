//! CBR-01..03 (`r1156-253-conflict-diff-ctrl-bracket-return`, issue #253):
//! While `conflict_modal` and `conflict_diff_lines` are present, decoded `Ctrl+[`
//! (`Press` and `Repeat`) clears only `conflict_diff_lines` identically to `Escape`
//! and returns to the same unresolved `conflict_modal` without resolving the
//! conflict or mutating document, clipboard, history, overlay offset, notification,
//! or disk state.

use std::path::PathBuf;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{
    ConflictModal, CoreOutcome, DiskIdentity, DocumentKey, PathKey, RecoveryDiskMatch,
    RecoveryModal,
};
use editxr_document::BufferRevision;
use editxr_terminal::decode_event;

use super::modal_editing::Mode;
use super::tests::create_test_app;
use super::{loop_step, EditorApp, Frame, RecoveryView, Screen};
use crate::cli::OpenOptions;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ConflictSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    dirty: bool,
    resolved_path: PathBuf,
    document_key: Option<DocumentKey>,
    path_key: Option<PathKey>,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    doc_scroll: usize,
    hscroll: usize,
    overlay_scroll: usize,
    clipboard: Option<String>,
    history: editxr_document::History,
    notification: Option<String>,
    last_outcome: Option<CoreOutcome>,
    conflict_modal: Option<ConflictModal>,
    conflict_diff_lines: Option<Vec<String>>,
    conflict_copy_dest: Option<String>,
    conflict_read_pending: Option<()>,
    copy_pending: Option<ConflictModal>,
    copy_modal_stash: Option<ConflictModal>,
    parked_save_present: bool,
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
        document_key: app.editor_state.document_key,
        path_key: app.editor_state.path_key.clone(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        doc_scroll: app.scroll_offset,
        hscroll: app.view_offsets.hscroll,
        overlay_scroll: app.view_offsets.overlay_scroll,
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        history: app.editor_state.document.history().clone(),
        notification: app.notification.clone(),
        last_outcome: app.editor_state.last_outcome.clone(),
        conflict_modal: app.editor_state.conflict_modal.clone(),
        conflict_diff_lines: app.conflict_diff_lines.clone(),
        conflict_copy_dest: app.conflict_copy_dest.clone(),
        conflict_read_pending: app.conflict_read_pending,
        copy_pending: app.copy_pending.clone(),
        copy_modal_stash: app.copy_modal_stash.clone(),
        parked_save_present: app.parked_save.is_some(),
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

fn send_via_loop_step(app: &mut EditorApp, event: &Event, viewport: (u16, u16)) -> String {
    let decoded = decode_event(event).expect("expected terminal event to decode");
    let key_name = match &decoded {
        InputEvent::Key(name) => name.clone(),
        other => panic!("expected InputEvent::Key, got {other:?}"),
    };
    let mut screen = Screen::default();
    let mut pending = Some(decoded);
    loop_step(
        app,
        &mut screen,
        viewport,
        &mut |_: &Frame| Ok(()),
        &mut |_| Ok(pending.take()),
    )
    .expect("loop_step must succeed");
    key_name
}

fn arm_conflict_diff(app: &mut EditorApp, line_count: usize, overlay_scroll: usize) {
    app.editor_state.conflict_modal = Some(ConflictModal {
        local_revision: app.editor_state.document.revision(),
        disk_identity: DiskIdentity {
            len: 42,
            modified: None,
            unix_ids: None,
            content_sha256: Some([0xCD; 32]),
        },
        path_key: app
            .editor_state
            .path_key
            .clone()
            .expect("test app must have a path_key"),
    });
    app.conflict_diff_lines = Some(
        (0..line_count)
            .map(|idx| format!("diff row {idx:02} café 界 🚀"))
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
    app.view_offsets.hscroll = 2;
    app.clipboard.set_internal_buffer("seeded-clip-café-界");
    app.notification = Some("conflict-diff-ctrl-bracket-notice".into());
}

fn enable_modal_insert(app: &mut EditorApp) {
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    app.handle_key("enter");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    app.handle_key("i");
    assert_eq!(app.modal_editing.mode, Mode::Insert);
}

fn assert_escape_parity_case(
    doc: &str,
    kind: KeyEventKind,
    line_count: usize,
    scroll: usize,
    viewport: (u16, u16),
    use_loop_step: bool,
) {
    let ctrl_bracket_event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        kind,
    ));
    let esc_event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Esc,
        KeyModifiers::NONE,
        kind,
    ));
    let ctrl_bracket = decoded_key(KeyCode::Char('['), KeyModifiers::CONTROL, kind, "ctrl+[");
    let esc = decoded_key(KeyCode::Esc, KeyModifiers::NONE, kind, "esc");

    let (mut alias_app, _dir_a) = create_test_app(doc);
    let (mut esc_app, _dir_e) = create_test_app(doc);
    seed_dirty_editor_with_history(&mut alias_app);
    seed_dirty_editor_with_history(&mut esc_app);
    alias_app.viewport = viewport;
    esc_app.viewport = viewport;
    let _ = alias_app.render_frame(viewport.0, viewport.1);
    let _ = esc_app.render_frame(viewport.0, viewport.1);
    arm_conflict_diff(&mut alias_app, line_count, scroll);
    arm_conflict_diff(&mut esc_app, line_count, scroll);

    let shared_path_key = alias_app.editor_state.path_key.clone().unwrap();
    let shared_doc_key = alias_app.editor_state.document_key;
    let shared_path = alias_app.session.resolved_path().to_path_buf();
    esc_app.editor_state.document_key = shared_doc_key;
    esc_app.editor_state.path_key = Some(shared_path_key.clone());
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

    if use_loop_step {
        assert_eq!(
            send_via_loop_step(&mut alias_app, &ctrl_bracket_event, viewport),
            "ctrl+["
        );
        assert_eq!(
            send_via_loop_step(&mut esc_app, &esc_event, viewport),
            "esc"
        );
    } else {
        alias_app.handle_key(&ctrl_bracket);
        esc_app.handle_key(&esc);
    }

    assert!(
        alias_app.conflict_diff_lines.is_none(),
        "ctrl+[ ({kind:?}, lines={line_count}, vp={viewport:?}, loop={use_loop_step}) must clear conflict_diff_lines"
    );
    assert!(
        alias_app.editor_state.conflict_modal.is_some(),
        "ctrl+[ ({kind:?}) must keep parent conflict_modal unresolved"
    );
    assert_eq!(
        alias_app.editor_state.conflict_modal, before.conflict_modal,
        "ctrl+[ ({kind:?}) must preserve exact ConflictModal identity and metadata"
    );
    assert_eq!(
        alias_app.view_offsets.overlay_scroll, esc_app.view_offsets.overlay_scroll,
        "ctrl+[ ({kind:?}) overlay_scroll must match Escape"
    );
    assert_eq!(
        alias_app.notification, esc_app.notification,
        "ctrl+[ ({kind:?}) notification must match Escape"
    );
    let mut after_alias = snapshot(&alias_app);
    let mut after_esc = snapshot(&esc_app);
    after_esc
        .resolved_path
        .clone_from(&after_alias.resolved_path);
    assert_eq!(
        after_alias, after_esc,
        "ctrl+[ ({kind:?}, lines={line_count}, vp={viewport:?}) snapshot must match Escape"
    );
    after_alias.conflict_diff_lines = before.conflict_diff_lines.clone();
    assert_eq!(
        after_alias, before,
        "only conflict_diff_lines may change when ctrl+[ cancels the conflict diff preview"
    );
    assert_eq!(std::fs::read(&shared_path).unwrap(), disk_before);
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::try_conflict_key (M1: remove "ctrl+[" from the conflict_diff_lines cancel arm; M3: consume "ctrl+[" without clearing conflict_diff_lines).
// traceability: untraced - CBR-01 (#253) while conflict_modal and conflict_diff_lines are present, decoded Ctrl+[ (Press and Repeat) clears only conflict_diff_lines identically to Escape and returns to the same unresolved conflict_modal.
#[test]
fn cbr_01_alias_matches_escape() {
    let doc = "alpha café\nbeta 界\ngamma 🚀\n";

    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        for (line_count, scroll, viewport) in [
            (20usize, 5usize, (60u16, 12u16)),
            (1usize, 0usize, (60u16, 12u16)),
            (0usize, 0usize, (60u16, 12u16)),
            (10usize, 3usize, (9u16, 2u16)),
        ] {
            assert_escape_parity_case(doc, kind, line_count, scroll, viewport, false);
        }
        assert_escape_parity_case(doc, kind, 14, 4, (80, 24), true);
    }

    // Precedence over conflict_copy_dest and conflict_read_pending when conflict_diff_lines is also present:
    // Ctrl+[ clears only conflict_diff_lines first identically to Escape without clearing conflict_copy_dest or conflict_read_pending.
    let ctrl_bracket = decoded_key(
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+[",
    );
    let esc = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");

    let (mut alias_app, _dir_a) = create_test_app(doc);
    let (mut esc_app, _dir_e) = create_test_app(doc);
    seed_dirty_editor_with_history(&mut alias_app);
    seed_dirty_editor_with_history(&mut esc_app);
    arm_conflict_diff(&mut alias_app, 8, 2);
    arm_conflict_diff(&mut esc_app, 8, 2);
    alias_app.conflict_copy_dest = Some("draft-copy-café.md".to_owned());
    esc_app.conflict_copy_dest = Some("draft-copy-café.md".to_owned());
    alias_app.conflict_read_pending = Some(());
    esc_app.conflict_read_pending = Some(());

    alias_app.handle_key(&ctrl_bracket);
    esc_app.handle_key(&esc);

    assert!(alias_app.conflict_diff_lines.is_none());
    assert!(alias_app.editor_state.conflict_modal.is_some());
    assert_eq!(alias_app.conflict_copy_dest, esc_app.conflict_copy_dest);
    assert_eq!(
        alias_app.conflict_copy_dest.as_deref(),
        Some("draft-copy-café.md")
    );
    assert_eq!(alias_app.conflict_read_pending, Some(()));
}

fn assert_parent_conflict_and_copy_controls(doc: &str, ctrl_bracket: &str) {
    // With no diff (conflict_diff_lines == None) and no active child prompt, ctrl+[ remains ignored
    // by the parent conflict modal (must NOT mean Keep, Overwrite, Reload, or Save-as-copy).
    let (mut parent_app, dir_p) = create_test_app(doc);
    seed_dirty_editor_with_history(&mut parent_app);
    arm_conflict_diff(&mut parent_app, 6, 3);
    parent_app.handle_key(ctrl_bracket);
    assert!(parent_app.conflict_diff_lines.is_none());
    assert!(parent_app.editor_state.conflict_modal.is_some());

    let parent_before = snapshot(&parent_app);
    let disk_path = parent_app.session.resolved_path().to_path_buf();
    let disk_before = std::fs::read(&disk_path).unwrap();

    parent_app.handle_key(ctrl_bracket);
    assert!(
        parent_app.editor_state.conflict_modal.is_some(),
        "ctrl+[ on parent conflict_modal with no diff must NOT resolve Keep/Overwrite/Reload/SaveAsCopy"
    );
    assert_eq!(snapshot(&parent_app), parent_before);
    assert_eq!(std::fs::read(&disk_path).unwrap(), disk_before);

    // Separate copy handler cancels only the active conflict_copy_dest child overlay on ctrl+[ while keeping the parent conflict_modal unresolved.
    parent_app.handle_key("c");
    assert_eq!(parent_app.conflict_copy_dest.as_deref(), Some(""));
    for ch in ['c', 'o', 'p', 'y', '.', 'm', 'd'] {
        parent_app.handle_key(&ch.to_string());
    }
    assert_eq!(parent_app.conflict_copy_dest.as_deref(), Some("copy.md"));
    let copy_before = snapshot(&parent_app);
    parent_app.handle_key(ctrl_bracket);
    assert_eq!(
        parent_app.conflict_copy_dest.as_deref(),
        None,
        "separate conflict copy handler must cancel only conflict_copy_dest on ctrl+["
    );
    let mut expected_after_copy_cancel = copy_before;
    expected_after_copy_cancel.conflict_copy_dest = None;
    assert_eq!(snapshot(&parent_app), expected_after_copy_cancel);
    assert!(!dir_p.path().join("copy.md").exists());

    // Existing Esc controls on copy prompt and parent conflict modal remain intact.
    parent_app.handle_key("c");
    assert_eq!(parent_app.conflict_copy_dest.as_deref(), Some(""));
    for ch in ['c', 'o', 'p', 'y', '.', 'm', 'd'] {
        parent_app.handle_key(&ch.to_string());
    }
    assert_eq!(parent_app.conflict_copy_dest.as_deref(), Some("copy.md"));
    parent_app.handle_key("esc");
    assert!(parent_app.conflict_copy_dest.is_none());
    assert!(parent_app.editor_state.conflict_modal.is_some());

    parent_app.handle_key("esc");
    assert!(
        parent_app.editor_state.conflict_modal.is_none(),
        "Esc on parent conflict prompt without diff resolves via Keep"
    );
}

fn assert_higher_priority_and_closed_owner_controls(doc: &str, ctrl_bracket: &str) {
    // 1. Closed conflict_modal: try_conflict_key returns false even if stale conflict_diff_lines exists,
    // and modal Insert mode transitions to Mode::Normal on Ctrl+[.
    let (mut closed_app, _dir_c) = create_test_app(doc);
    enable_modal_insert(&mut closed_app);
    closed_app.conflict_diff_lines = Some(vec!["stale diff".to_owned()]);
    assert!(closed_app.editor_state.conflict_modal.is_none());
    assert!(
        !closed_app.try_conflict_key(ctrl_bracket),
        "try_conflict_key must return false when conflict_modal is None"
    );
    assert!(
        closed_app.conflict_diff_lines.is_some(),
        "try_conflict_key must not clear conflict_diff_lines when conflict_modal is None"
    );
    closed_app.handle_key(ctrl_bracket);
    assert_eq!(
        closed_app.modal_editing.mode,
        Mode::Normal,
        "closed conflict_modal must allow normal modal Insert -> Normal routing on Ctrl+["
    );

    // 2. Higher-priority owners (trust_prompt, recovery_modal, link_confirmation, recovery_diagnostic)
    // and global Ctrl+Shift+Esc precedence shield conflict_diff_lines.
    let (mut app, _dir) = create_test_app(doc);
    seed_dirty_editor_with_history(&mut app);
    arm_conflict_diff(&mut app, 15, 4);

    // Ctrl+Shift+Esc global stop precedence runs before try_conflict_key and preserves conflict_diff_lines.
    app.handle_key("ctrl+shift+esc");
    assert!(
        app.conflict_diff_lines.is_some(),
        "ctrl+shift+esc must not cancel conflict_diff_lines"
    );
    assert!(app.editor_state.conflict_modal.is_some());

    // Higher-priority trust_prompt in handle_key_after_graphics shields conflict_diff_lines.
    app.trust_prompt = Some((
        OpenOptions {
            path: app.session.resolved_path().to_path_buf(),
            readonly: false,
            line: None,
            workspace_root: None,
        },
        crate::config_loader::ConfigEnv::default(),
    ));
    app.handle_key(ctrl_bracket);
    assert!(
        app.conflict_diff_lines.is_some(),
        "trust_prompt must shield conflict_diff_lines from Ctrl+["
    );
    app.trust_prompt = None;

    // Higher-priority recovery_modal in route_key shields conflict_diff_lines.
    app.editor_state.recovery_modal = Some(RecoveryModal {
        canonical_path: app.session.resolved_path().to_path_buf(),
        recovered_revision: app.editor_state.document.revision(),
        disk_status: RecoveryDiskMatch::DiskUnchanged,
        record_path: app.session.resolved_path().with_extension("recovery"),
        recovered_content: "recovered\n".to_owned(),
        disk_content: Some("disk\n".to_owned()),
    });
    app.recovery_view = RecoveryView::Prompt;
    app.handle_key(ctrl_bracket);
    assert!(
        app.conflict_diff_lines.is_some(),
        "higher-priority recovery_modal must shield conflict_diff_lines from Ctrl+["
    );
    app.editor_state.recovery_modal = None;

    // Higher-priority recovery_diagnostic in try_priority_modal_key shields conflict_diff_lines.
    app.recovery_diagnostic = Some("recovery-warning".to_owned());
    app.handle_key(ctrl_bracket);
    assert!(
        app.recovery_diagnostic.is_none(),
        "higher-priority recovery_diagnostic must consume Ctrl+[ first"
    );
    assert!(
        app.conflict_diff_lines.is_some(),
        "recovery_diagnostic must shield conflict_diff_lines from Ctrl+["
    );

    // Higher-priority link_confirmation in try_priority_modal_key shields conflict_diff_lines.
    app.link_confirmation = Some((
        "https://example.com".to_owned(),
        app.editor_state.document.revision(),
    ));
    app.route_key(ctrl_bracket);
    assert!(
        app.conflict_diff_lines.is_some(),
        "link_confirmation in try_priority_modal_key must shield conflict_diff_lines"
    );
    app.link_confirmation = None;
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::try_conflict_key (M2: treat printable "[" as the cancel alias; M4: cancel parent conflict_modal or mutate document state when cancelling conflict_diff_lines).
// traceability: untraced - CBR-02 and CBR-03 (#253) Ctrl+[ preserves full document/history/clipboard/offset/parent-modal state, ignores Release and printable "[", leaves parent conflict_modal and copy prompt unchanged when conflict_diff_lines is None, and preserves higher-priority owners and closed-owner modal routing.
#[test]
fn cbr_02_state_and_controls() {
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

    // KeyEventKind::Release decodes to None for Esc, Ctrl+[, and printable '['.
    for (code, modifiers) in [
        (KeyCode::Esc, KeyModifiers::NONE),
        (KeyCode::Char('['), KeyModifiers::CONTROL),
        (KeyCode::Char('['), KeyModifiers::NONE),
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

    let ctrl_bracket = decoded_key(
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+[",
    );
    let printable_bracket = decoded_key(
        KeyCode::Char('['),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "[",
    );

    let doc = "alpha café\nbeta 界\ngamma 🚀\n";
    let (mut app, _dir) = create_test_app(doc);
    seed_dirty_editor_with_history(&mut app);
    app.viewport = (60, 10);
    arm_conflict_diff(&mut app, 25, 4);

    // 1. Printable '[' and unrelated keys remain owned without cancelling conflict_diff_lines (kills M2).
    let before_printable = snapshot(&app);
    app.handle_key(&printable_bracket);
    assert!(
        app.conflict_diff_lines.is_some(),
        "printable '[' must remain swallowed without cancelling conflict_diff_lines"
    );
    assert!(
        app.editor_state.conflict_modal.is_some(),
        "printable '[' must preserve parent conflict_modal"
    );
    assert_eq!(snapshot(&app), before_printable);

    // 2. Existing overlay scrolling (up/down/page-down/page-up) works while conflict_diff_lines is open.
    app.view_offsets.overlay_scroll = 0;
    app.handle_key("down");
    assert_eq!(app.view_offsets.overlay_scroll, 1);
    app.handle_key("up");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    app.handle_key("page-down");
    assert!(app.view_offsets.overlay_scroll > 0);
    app.handle_key("page-up");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    app.view_offsets.overlay_scroll = 4;

    // 3. Ctrl+[ cancels only conflict_diff_lines and preserves the unresolved parent conflict_modal (kills M4).
    let before_cancel = snapshot(&app);
    app.handle_key(&ctrl_bracket);
    assert!(app.conflict_diff_lines.is_none());
    assert_eq!(
        app.editor_state.conflict_modal, before_cancel.conflict_modal,
        "parent conflict_modal must stay unresolved with identical metadata after Ctrl+["
    );
    assert_eq!(app.view_offsets.overlay_scroll, 4);
    let mut after_cancel = snapshot(&app);
    after_cancel.conflict_diff_lines = before_cancel.conflict_diff_lines.clone();
    assert_eq!(after_cancel, before_cancel);

    assert_parent_conflict_and_copy_controls(doc, &ctrl_bracket);
    assert_higher_priority_and_closed_owner_controls(doc, &ctrl_bracket);
}
