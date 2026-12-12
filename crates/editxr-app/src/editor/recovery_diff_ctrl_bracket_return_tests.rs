//! RBR-01..03 (`r1157-253-recovery-diff-ctrl-bracket-return`, issue #253):
//! While `recovery_modal` is present and `recovery_view == RecoveryView::Diff`,
//! decoded `Ctrl+[` (`Press` and `Repeat`) returns `recovery_view` to
//! `RecoveryView::Prompt` and resets `view_offsets.overlay_scroll` to `0`
//! identically to `Escape`, while retaining the same unresolved `RecoveryModal`,
//! checkpoint file on disk, diff buffer, document bytes, revisions, undo/redo
//! history, caret, selection, scroll offsets, clipboard, notification, and worker
//! state without triggering `Recover` or `Discard`.

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{CoreOutcome, DocumentKey, PathKey, RecoveryDiskMatch, RecoveryModal};
use editxr_document::{BufferRevision, History};
use editxr_terminal::decode_event;

use super::modal_editing::Mode;
use super::tests::create_test_app;
use super::{loop_step, EditorApp, Frame, RecoveryView, Screen};
use crate::cli::OpenOptions;
use crate::config_loader::ConfigEnv;
use crate::testutil::ScratchDir;

const SEEDED_DOC: &str = "Alpha e\u{301}cole 漢字\nsecond line café 界\nthird line 🚀\n";
const SEEDED_CLIPBOARD: &str = "keep-seeded-clipboard-café-漢字";
const CHECKPOINT_BYTES: &[u8] = b"checkpoint-marker-r1157-v1";

#[derive(Debug, Clone, PartialEq, Eq)]
struct ModalSnapshot {
    canonical_path: PathBuf,
    recovered_revision: BufferRevision,
    disk_status: RecoveryDiskMatch,
    record_path: PathBuf,
    recovered_content: String,
    disk_content: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecoverySnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    clean: bool,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    doc_scroll: usize,
    hscroll: usize,
    resolved_path: PathBuf,
    document_key: Option<DocumentKey>,
    path_key: Option<PathKey>,
    clipboard: Option<String>,
    notification: Option<String>,
    last_outcome: Option<CoreOutcome>,
    history: History,
    modal: Option<ModalSnapshot>,
    diff_lines: Vec<String>,
    checkpoint_bytes: Option<Vec<u8>>,
    save_in_flight: usize,
    parked_save_none: bool,
}

fn capture_snapshot(app: &EditorApp, checkpoint_path: &Path) -> RecoverySnapshot {
    let modal = app
        .editor_state
        .recovery_modal
        .as_ref()
        .map(|m| ModalSnapshot {
            canonical_path: m.canonical_path.clone(),
            recovered_revision: m.recovered_revision,
            disk_status: m.disk_status,
            record_path: m.record_path.clone(),
            recovered_content: m.recovered_content.clone(),
            disk_content: m.disk_content.clone(),
        });
    RecoverySnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision(),
        saved_revision: app.editor_state.document.saved_revision(),
        clean: app.editor_state.document.is_clean(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        doc_scroll: app.scroll_offset,
        hscroll: app.view_offsets.hscroll,
        resolved_path: app.session.resolved_path().to_path_buf(),
        document_key: app.editor_state.document_key,
        path_key: app.editor_state.path_key.clone(),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        notification: app.notification.clone(),
        last_outcome: app.editor_state.last_outcome.clone(),
        history: app.editor_state.document.history().clone(),
        modal,
        diff_lines: app.recovery_diff_lines.clone(),
        checkpoint_bytes: std::fs::read(checkpoint_path).ok(),
        save_in_flight: app.save_worker.in_flight(),
        parked_save_none: app.parked_save.is_none(),
    }
}

fn decode_key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> Option<String> {
    match decode_event(&Event::Key(KeyEvent::new_with_kind(code, modifiers, kind))) {
        Some(InputEvent::Key(name)) => Some(name),
        None => None,
        other => panic!("unexpected decoded input for {code:?} {modifiers:?}: {other:?}"),
    }
}

fn dispatch_decoded(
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

fn install_seeded_recovery_modal(
    app: &mut EditorApp,
    dir: &ScratchDir,
    identical_tiny: bool,
) -> PathBuf {
    let checkpoint_path = dir.write("recovery-checkpoint.exr", CHECKPOINT_BYTES);
    let (disk_lines, rec_lines) = if identical_tiny {
        ("same line\n".to_owned(), "same line\n".to_owned())
    } else {
        (
            "disk line e\u{301}cole\n".repeat(30),
            "recovered line 漢字\n".repeat(30),
        )
    };
    app.editor_state.recovery_modal = Some(RecoveryModal {
        canonical_path: app.session.resolved_path().to_path_buf(),
        recovered_revision: app.editor_state.document.revision(),
        disk_status: RecoveryDiskMatch::DiskUnchanged,
        record_path: checkpoint_path.clone(),
        recovered_content: rec_lines,
        disk_content: Some(disk_lines),
    });
    app.recovery_view = RecoveryView::Prompt;
    app.view_offsets.overlay_scroll = 0;
    checkpoint_path
}

fn seeded_recovery_diff_fixture(
    viewport: (u16, u16),
    identical_tiny: bool,
) -> (EditorApp, ScratchDir, PathBuf) {
    let (mut app, dir) = create_test_app(SEEDED_DOC);
    app.handle_key("down");
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    app.cursor_row = 1;
    app.cursor_col = 1;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(2);
    app.scroll_offset = 1;
    app.viewport = viewport;
    app.clipboard.set_internal_buffer(SEEDED_CLIPBOARD);
    let _ = app.render_frame(viewport.0, viewport.1);
    let checkpoint_path = install_seeded_recovery_modal(&mut app, &dir, identical_tiny);
    let view_key = dispatch_decoded(
        &mut app,
        KeyCode::Char('v'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(view_key, "v");
    assert!(app.recovery_view == RecoveryView::Diff);
    assert!(!app.recovery_diff_lines.is_empty());
    app.notification = Some("standing recovery notice".to_owned());
    (app, dir, checkpoint_path)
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

fn dispatch_cancel_pair(
    alias_app: &mut EditorApp,
    esc_twin: &mut EditorApp,
    kind: KeyEventKind,
    viewport: (u16, u16),
    use_loop_step: bool,
    label: &str,
) {
    if use_loop_step {
        let alias_ev = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('['),
            KeyModifiers::CONTROL,
            kind,
        ));
        let esc_ev = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Esc,
            KeyModifiers::NONE,
            kind,
        ));
        assert_eq!(
            send_via_loop_step(alias_app, &alias_ev, viewport),
            "ctrl+[",
            "{label}"
        );
        assert_eq!(
            send_via_loop_step(esc_twin, &esc_ev, viewport),
            "esc",
            "{label}"
        );
    } else {
        let decoded = dispatch_decoded(alias_app, KeyCode::Char('['), KeyModifiers::CONTROL, kind);
        assert_eq!(decoded, "ctrl+[", "{label}");
        let esc_decoded = dispatch_decoded(esc_twin, KeyCode::Esc, KeyModifiers::NONE, kind);
        assert_eq!(esc_decoded, "esc", "{label}");
    }
}

fn assert_bracket_matches_esc_twin(
    label: &str,
    kind: KeyEventKind,
    viewport: (u16, u16),
    identical_tiny: bool,
    use_loop_step: bool,
) {
    let (mut alias_app, _dir, cp_path) = seeded_recovery_diff_fixture(viewport, identical_tiny);
    let (mut esc_twin, _tdir, twin_cp_path) =
        seeded_recovery_diff_fixture(viewport, identical_tiny);

    let shared_doc_key = alias_app.editor_state.document_key;
    let shared_path_key = alias_app.editor_state.path_key.clone();
    esc_twin.editor_state.document_key = shared_doc_key;
    esc_twin.editor_state.path_key = shared_path_key;

    if !identical_tiny {
        for target in [&mut alias_app, &mut esc_twin] {
            dispatch_decoded(
                target,
                KeyCode::PageDown,
                KeyModifiers::NONE,
                KeyEventKind::Press,
            );
            dispatch_decoded(
                target,
                KeyCode::Down,
                KeyModifiers::NONE,
                KeyEventKind::Press,
            );
        }
        assert_eq!(alias_app.view_offsets.overlay_scroll, 8, "{label}");
        assert_eq!(esc_twin.view_offsets.overlay_scroll, 8, "{label}");
    }

    let before = capture_snapshot(&alias_app, &cp_path);
    assert!(!before.clean && before.modal.is_some(), "{label}");
    assert!(
        before.history.can_undo() && before.history.can_redo(),
        "{label}"
    );
    assert_eq!(
        before.checkpoint_bytes.as_deref(),
        Some(CHECKPOINT_BYTES),
        "{label}"
    );

    dispatch_cancel_pair(
        &mut alias_app,
        &mut esc_twin,
        kind,
        viewport,
        use_loop_step,
        label,
    );

    assert!(
        alias_app.recovery_view == RecoveryView::Prompt,
        "{label}: expected RecoveryView::Prompt after ctrl+["
    );
    assert!(esc_twin.recovery_view == RecoveryView::Prompt, "{label}");
    assert_eq!(alias_app.view_offsets.overlay_scroll, 0, "{label}");
    assert_eq!(
        alias_app.view_offsets.overlay_scroll, esc_twin.view_offsets.overlay_scroll,
        "{label}"
    );

    let after_alias = capture_snapshot(&alias_app, &cp_path);
    let mut after_esc = capture_snapshot(&esc_twin, &twin_cp_path);
    assert_eq!(
        after_alias, before,
        "{label}: snapshot must remain identical to before"
    );
    after_esc
        .resolved_path
        .clone_from(&after_alias.resolved_path);
    if let (Some(a_mod), Some(e_mod)) = (&after_alias.modal, &mut after_esc.modal) {
        e_mod.canonical_path.clone_from(&a_mod.canonical_path);
        e_mod.record_path.clone_from(&a_mod.record_path);
    }
    assert_eq!(
        after_alias, after_esc,
        "{label}: alias snapshot must match Esc twin"
    );
    assert!(alias_app.recovery_worker.try_error().is_none(), "{label}");

    // Returned modal remains unresolved and functional: pressing `v` re-enters RecoveryView::Diff.
    dispatch_decoded(
        &mut alias_app,
        KeyCode::Char('v'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert!(alias_app.recovery_view == RecoveryView::Diff, "{label}");
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::route_key (M1: remove "ctrl+[" from the RecoveryView::Diff cancel arm; M3: consume "ctrl+[" without transitioning RecoveryView::Diff to RecoveryView::Prompt or resetting overlay_scroll).
// traceability: untraced - RBR-01 (#253) while recovery_modal is present and recovery_view == RecoveryView::Diff, decoded Ctrl+[ (Press and Repeat) transitions recovery_view to RecoveryView::Prompt and resets overlay_scroll to 0 identically to Escape while retaining the same unresolved recovery modal and checkpoint record.
#[test]
fn rbr_01_alias_matches_escape() {
    for (label, kind, viewport, identical_tiny, use_loop) in [
        ("ctrl+[ press", KeyEventKind::Press, (80, 10), false, false),
        (
            "ctrl+[ repeat",
            KeyEventKind::Repeat,
            (80, 10),
            false,
            false,
        ),
        (
            "ctrl+[ tiny press",
            KeyEventKind::Press,
            (80, 2),
            true,
            false,
        ),
        (
            "ctrl+[ tiny repeat",
            KeyEventKind::Repeat,
            (80, 2),
            true,
            false,
        ),
        (
            "ctrl+[ loop press",
            KeyEventKind::Press,
            (80, 10),
            false,
            true,
        ),
        (
            "ctrl+[ loop repeat",
            KeyEventKind::Repeat,
            (80, 10),
            false,
            true,
        ),
    ] {
        assert_bracket_matches_esc_twin(label, kind, viewport, identical_tiny, use_loop);
    }
}

fn assert_prompt_and_closed_owner_controls() {
    // 1. RecoveryView::Prompt active: Ctrl+[ (Press and Repeat) remains ignored, never triggers Recover or Discard,
    // never deletes checkpoint bytes, and leaves overlay_scroll and modal unchanged.
    let (mut prompt_app, prompt_dir) = create_test_app(SEEDED_DOC);
    prompt_app.clipboard.set_internal_buffer(SEEDED_CLIPBOARD);
    let prompt_cp = install_seeded_recovery_modal(&mut prompt_app, &prompt_dir, false);
    prompt_app.view_offsets.overlay_scroll = 3;
    let prompt_snap = capture_snapshot(&prompt_app, &prompt_cp);
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let key = dispatch_decoded(
            &mut prompt_app,
            KeyCode::Char('['),
            KeyModifiers::CONTROL,
            kind,
        );
        assert_eq!(key, "ctrl+[");
        assert!(prompt_app.recovery_view == RecoveryView::Prompt);
        assert_eq!(prompt_app.view_offsets.overlay_scroll, 3);
        assert_eq!(capture_snapshot(&prompt_app, &prompt_cp), prompt_snap);
    }

    // 2. Closed recovery_modal (None): normal modal Insert -> Normal routing on Ctrl+[ stays intact
    // even if recovery_view was left at RecoveryView::Diff.
    let (mut modal_app, _modal_dir) = create_test_app(SEEDED_DOC);
    enable_modal_insert(&mut modal_app);
    modal_app.recovery_view = RecoveryView::Diff;
    assert!(modal_app.editor_state.recovery_modal.is_none());
    let key = dispatch_decoded(
        &mut modal_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert_eq!(key, "ctrl+[");
    assert_eq!(
        modal_app.modal_editing.mode,
        Mode::Normal,
        "absent recovery_modal must preserve normal modal Insert -> Normal routing on Ctrl+["
    );
}

fn assert_shielding_and_existing_choices() {
    // 1. Global Ctrl+Shift+Esc stop chord precedence runs before recovery_modal and preserves RecoveryView::Diff.
    let (mut stop_app, _stop_dir, stop_cp) = seeded_recovery_diff_fixture((80, 10), false);
    dispatch_decoded(
        &mut stop_app,
        KeyCode::PageDown,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(stop_app.view_offsets.overlay_scroll, 7);
    stop_app.handle_key("ctrl+shift+esc");
    assert_eq!(stop_app.notification.as_deref(), Some("No agents running"));
    assert!(stop_app.recovery_view == RecoveryView::Diff);
    assert_eq!(stop_app.view_offsets.overlay_scroll, 7);
    assert_eq!(
        std::fs::read(&stop_cp).ok().as_deref(),
        Some(CHECKPOINT_BYTES)
    );

    // 2. Higher-priority trust_prompt shields RecoveryView::Diff from Ctrl+[.
    let (mut trust_app, _trust_dir, trust_cp) = seeded_recovery_diff_fixture((80, 10), false);
    dispatch_decoded(
        &mut trust_app,
        KeyCode::PageDown,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(trust_app.view_offsets.overlay_scroll, 7);
    trust_app.trust_prompt = Some((
        OpenOptions {
            path: trust_app.session.resolved_path().to_path_buf(),
            readonly: false,
            line: None,
            workspace_root: None,
        },
        ConfigEnv::default(),
    ));
    assert!(trust_app.trust_prompt_active());
    let _ = dispatch_decoded(
        &mut trust_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert!(
        trust_app.recovery_view == RecoveryView::Diff,
        "higher-priority trust_prompt must shield RecoveryView::Diff from Ctrl+["
    );
    assert_eq!(trust_app.view_offsets.overlay_scroll, 7);
    assert!(trust_app.editor_state.recovery_modal.is_some());
    assert_eq!(
        std::fs::read(&trust_cp).ok().as_deref(),
        Some(CHECKPOINT_BYTES)
    );

    // 3. Existing 'r' (Recover) and 'd' (Discard) confirmation actions in RecoveryView::Prompt remain intact.
    let (mut rec_app, recover_dir) = create_test_app("disk baseline\n");
    let _recover_cp = install_seeded_recovery_modal(&mut rec_app, &recover_dir, false);
    dispatch_decoded(
        &mut rec_app,
        KeyCode::Char('r'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert!(rec_app.editor_state.recovery_modal.is_none());
    assert!(String::from_utf8(rec_app.document_bytes())
        .unwrap()
        .starts_with("recovered line 漢字"));

    let (mut disc_app, discard_dir) = create_test_app("disk baseline\n");
    let _discard_cp = install_seeded_recovery_modal(&mut disc_app, &discard_dir, false);
    dispatch_decoded(
        &mut disc_app,
        KeyCode::Char('d'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert!(disc_app.editor_state.recovery_modal.is_none());
    assert_eq!(disc_app.document_bytes(), b"disk baseline\n");
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::route_key (M2: treat printable "[" as the RecoveryView::Diff cancel alias; M4: clear parent recovery_modal or mutate document state when cancelling RecoveryView::Diff).
// traceability: untraced - RBR-02 and RBR-03 (#253) Ctrl+[ preserves full document, history, clipboard, checkpoint, and parent-modal state, ignores Release and printable "[", leaves RecoveryView::Prompt unchanged, and preserves higher-priority owners, scroll controls, and closed-owner modal Ctrl+[ routing.
#[test]
fn rbr_02_state_and_controls() {
    // Non-vacuous History inequality control.
    let (mut hist_a, _da) = create_test_app(SEEDED_DOC);
    let (mut hist_b, _db) = create_test_app(SEEDED_DOC);
    for key in ["down", "!", "ctrl+z"] {
        hist_a.handle_key(key);
    }
    for key in ["down", "?", "ctrl+z"] {
        hist_b.handle_key(key);
    }
    assert_ne!(
        hist_a.editor_state.document.history(),
        hist_b.editor_state.document.history()
    );

    // KeyEventKind::Release decodes to None for Ctrl+[, Esc, and printable '['.
    for (code, modifiers) in [
        (KeyCode::Char('['), KeyModifiers::CONTROL),
        (KeyCode::Esc, KeyModifiers::NONE),
        (KeyCode::Char('['), KeyModifiers::NONE),
    ] {
        assert_eq!(decode_key(code, modifiers, KeyEventKind::Release), None);
    }

    // 1. Printable '[' (Press and Repeat) in RecoveryView::Diff remains owned without cancelling (kills M2).
    let (mut diff_app, _diff_dir, diff_cp) = seeded_recovery_diff_fixture((80, 10), false);
    dispatch_decoded(
        &mut diff_app,
        KeyCode::PageDown,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    dispatch_decoded(
        &mut diff_app,
        KeyCode::Down,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(diff_app.view_offsets.overlay_scroll, 8);
    let before_printable = capture_snapshot(&diff_app, &diff_cp);
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let key = dispatch_decoded(&mut diff_app, KeyCode::Char('['), KeyModifiers::NONE, kind);
        assert_eq!(key, "[");
        assert!(
            diff_app.recovery_view == RecoveryView::Diff,
            "printable '[' ({kind:?}) must remain owned without cancelling RecoveryView::Diff"
        );
        assert_eq!(diff_app.view_offsets.overlay_scroll, 8);
        assert_eq!(capture_snapshot(&diff_app, &diff_cp), before_printable);
    }

    // 2. Existing Up/PageUp scroll controls in RecoveryView::Diff stay intact.
    dispatch_decoded(
        &mut diff_app,
        KeyCode::Up,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(diff_app.view_offsets.overlay_scroll, 7);
    dispatch_decoded(
        &mut diff_app,
        KeyCode::PageUp,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(diff_app.view_offsets.overlay_scroll, 0);
    dispatch_decoded(
        &mut diff_app,
        KeyCode::Down,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(diff_app.view_offsets.overlay_scroll, 1);

    // 3. Ctrl+[ cancels only RecoveryView::Diff -> RecoveryView::Prompt and zeros overlay_scroll
    // while retaining the exact unresolved parent recovery_modal and document state (kills M4).
    let before_cancel = capture_snapshot(&diff_app, &diff_cp);
    let cancel_key = dispatch_decoded(
        &mut diff_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert_eq!(cancel_key, "ctrl+[");
    assert!(diff_app.recovery_view == RecoveryView::Prompt);
    assert_eq!(diff_app.view_offsets.overlay_scroll, 0);
    assert!(
        diff_app.editor_state.recovery_modal.is_some(),
        "parent recovery_modal must remain unresolved after Ctrl+["
    );
    assert_eq!(capture_snapshot(&diff_app, &diff_cp), before_cancel);

    assert_prompt_and_closed_owner_controls();
    assert_shielding_and_existing_choices();
}
