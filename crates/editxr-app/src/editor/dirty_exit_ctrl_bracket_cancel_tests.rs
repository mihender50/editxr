//! DEB-01..03 (`r1193-253-dirty-exit-ctrl-bracket-cancel`, issue #253):
//! While `DirtyExit::Prompt` or `DirtyExit::DiscardConfirm` owns input, decoded
//! `Ctrl+[` (`KeyEventKind::Press` and `KeyEventKind::Repeat`) takes the exact
//! `Esc` cancellation transition and notification (`ExitPhase::Editing`,
//! `"Quit cancelled; editing resumed"`) across fitting (`80x24`, `20x4`) and
//! sub-threshold (`!overlay_fits`, including `1x1`) viewports without saving,
//! discarding, exiting, or mutating document/disk/recovery bytes, history,
//! clipboard, caret, or selection, while `KeyEventKind::Release` and printable
//! `'['` do not cancel and inactive or shielded `DirtyExit` retains existing
//! routing and precedence.

use std::path::PathBuf;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{
    ConflictModal, DirtyExit, DiskIdentity, DocumentKey, ExitPhase, PathKey, RecoveryDiskMatch,
    RecoveryModal,
};
use editxr_core::WorkspaceTrust;
use editxr_document::{BufferRevision, History};
use editxr_terminal::decode_event;

use super::modal_editing::Mode;
use super::tests::{create_test_app, settle_saves};
use super::*;
use crate::cli::OpenOptions;
use crate::config_loader::ConfigEnv;

const UNICODE_DOC: &str = "alpha café 界\nbeta e\u{301} 👩\u{200d}💻\ngamma 漢字 🚀\n";
const SEEDED_CLIPBOARD: &str = "keep-dirty-exit-clipboard-café-漢字";

#[derive(Debug, Clone, PartialEq, Eq)]
struct DirtyExitFullSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    is_dirty: bool,
    caret: (usize, usize),
    byte_offset: usize,
    selection: (Option<usize>, Option<usize>),
    scroll: usize,
    hscroll: usize,
    history: History,
    clipboard: Option<String>,
    resolved_path: PathBuf,
    document_key: Option<DocumentKey>,
    path_key: Option<PathKey>,
    disk_identity: Option<DiskIdentity>,
    active_tab: usize,
    parked_tabs: usize,
    modal_mode: Mode,
    exit_phase: ExitPhase,
    close_after_save: CloseAfterSave,
    notification: Option<String>,
    should_quit: bool,
    link_confirmation_open: bool,
}

fn snapshot(app: &EditorApp) -> DirtyExitFullSnapshot {
    let revision = app.editor_state.document.revision();
    let saved_revision = app.editor_state.document.saved_revision();
    DirtyExitFullSnapshot {
        bytes: app.document_bytes(),
        revision,
        saved_revision,
        is_dirty: !app.editor_state.document.is_clean(),
        caret: (app.cursor_row, app.cursor_col),
        byte_offset: app.current_byte_offset(),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        scroll: app.scroll_offset,
        hscroll: app.view_offsets.hscroll,
        history: app.editor_state.document.history().clone(),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        resolved_path: app.session.resolved_path().to_path_buf(),
        document_key: app.editor_state.document_key,
        path_key: app.editor_state.path_key.clone(),
        disk_identity: app.editor_state.disk_identity,
        active_tab: app.tabs.active,
        parked_tabs: app.tabs.parked.len(),
        modal_mode: app.modal_editing.mode,
        exit_phase: app.exit_phase,
        close_after_save: app.close_after_save,
        notification: app.notification.clone(),
        should_quit: app.should_quit(),
        link_confirmation_open: app.link_confirmation.is_some(),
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
        panic!("expected decode_event to produce InputEvent::Key({expected:?}) for {code:?} {modifiers:?} {kind:?}");
    };
    assert_eq!(key, expected);
    key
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

fn dirty_unicode_fixture() -> (
    EditorApp,
    crate::testutil::ScratchDir,
    PathBuf,
    PathBuf,
    Vec<u8>,
    Vec<u8>,
) {
    let (mut app, dir) = create_test_app(UNICODE_DOC);
    let _ = app.render_frame(80, 24);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    let doc_path = app.session.resolved_path().to_path_buf();
    let disk_before = std::fs::read(&doc_path).expect("read initial disk bytes");
    let rec_path = dir.write(
        "unsaved-recovery.rec",
        b"recovery-bytes-caf\xc3\xa9-\xe7\x95\x8c",
    );
    let rec_before = std::fs::read(&rec_path).expect("read initial recovery bytes");
    app.recovery_record = Some(rec_path.clone());

    // Build dirty Unicode state with both undo and redo history entries, selection, scroll, and clipboard.
    app.handle_key("λ");
    app.handle_key("!");
    app.handle_key("ctrl+z");
    assert!(!app.editor_state.document.is_clean());
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());

    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.scroll_offset = 1;
    app.clipboard.set_internal_buffer(SEEDED_CLIPBOARD);

    (app, dir, doc_path, rec_path, disk_before, rec_before)
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::handle_dirty_exit_key (M1: omit local "ctrl+[" -> "esc" normalization in handle_dirty_exit_key so deb_01_prompt_and_confirm_cancel_like_esc fails its ExitPhase::Editing assertion)
// traceability: untraced - r1193-253-dirty-exit-ctrl-bracket-cancel (DEB-01, #253): while DirtyExit::Prompt or DirtyExit::DiscardConfirm owns input at fitting viewports (80x24, 20x4), decoded Ctrl+[ Press or Repeat takes the exact Esc cancellation transition and notification, restoring Editing without saving, discarding, or exiting.
#[allow(clippy::too_many_lines)]
#[test]
fn deb_01_prompt_and_confirm_cancel_like_esc() {
    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");
    let bell_key = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
    );
    let abort_key = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+c",
    );

    for (width, height) in [(80u16, 24u16), (20, 4)] {
        assert!(
            overlay_fits(width, height),
            "precondition: {width}x{height} must satisfy overlay_fits"
        );
        for enter_discard_confirm in [false, true] {
            for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
                let ctrl_bracket =
                    decoded_key(KeyCode::Char('['), KeyModifiers::CONTROL, kind, "ctrl+[");

                let (
                    mut bracket_app,
                    _dir_bracket,
                    doc_bracket,
                    rec_bracket,
                    disk_bracket,
                    rec_bytes_bracket,
                ) = dirty_unicode_fixture();
                let (mut esc_app, _dir_esc, _doc_esc, _rec_esc, _disk_esc, _rec_bytes_esc) =
                    dirty_unicode_fixture();
                let (mut bell_app, _dir_bell, _doc_bell, _rec_bell, _disk_bell, _rec_bytes_bell) =
                    dirty_unicode_fixture();
                let (
                    mut abort_app,
                    _dir_abort,
                    _doc_abort,
                    _rec_abort,
                    _disk_abort,
                    _rec_bytes_abort,
                ) = dirty_unicode_fixture();

                for app in [
                    &mut bracket_app,
                    &mut esc_app,
                    &mut bell_app,
                    &mut abort_app,
                ] {
                    let _ = app.render_frame(width, height);
                    app.handle_key("ctrl+q");
                    assert_eq!(
                        app.exit_phase,
                        ExitPhase::DirtyExit(DirtyExit::Prompt),
                        "ctrl+q must enter DirtyExit::Prompt via real route at {width}x{height}"
                    );
                    if enter_discard_confirm {
                        app.handle_key("d");
                        assert_eq!(
                            app.exit_phase,
                            ExitPhase::DirtyExit(DirtyExit::DiscardConfirm),
                            "d must enter DirtyExit::DiscardConfirm via real route at {width}x{height}"
                        );
                    }
                    app.close_after_save = CloseAfterSave::Waiting;
                }

                let before_bracket = snapshot(&bracket_app);

                bracket_app.handle_key(&ctrl_bracket);
                esc_app.handle_key(&esc_key);
                bell_app.handle_key(&bell_key);
                abort_app.handle_key(&abort_key);

                assert_eq!(
                    bracket_app.exit_phase,
                    ExitPhase::Editing,
                    "Ctrl+[ ({kind:?}, confirm={enter_discard_confirm}) must cancel to ExitPhase::Editing at {width}x{height}"
                );
                assert_eq!(
                    bracket_app.notification.as_deref(),
                    Some("Quit cancelled; editing resumed")
                );
                assert_eq!(bracket_app.close_after_save, CloseAfterSave::No);
                assert!(!bracket_app.should_quit());
                assert!(!bracket_app.editor_state.document.is_clean());

                let after_bracket = snapshot(&bracket_app);
                assert_eq!(after_bracket.bytes, before_bracket.bytes);
                assert_eq!(after_bracket.revision, before_bracket.revision);
                assert_eq!(after_bracket.saved_revision, before_bracket.saved_revision);
                assert_eq!(after_bracket.history, before_bracket.history);
                assert_eq!(after_bracket.caret, before_bracket.caret);
                assert_eq!(after_bracket.byte_offset, before_bracket.byte_offset);
                assert_eq!(after_bracket.selection, before_bracket.selection);
                assert_eq!(after_bracket.scroll, before_bracket.scroll);
                assert_eq!(after_bracket.clipboard, before_bracket.clipboard);
                assert_eq!(std::fs::read(&doc_bracket).unwrap(), disk_bracket);
                assert!(rec_bracket.exists());
                assert_eq!(std::fs::read(&rec_bracket).unwrap(), rec_bytes_bracket);

                let mut after_esc = snapshot(&esc_app);
                let mut after_bell = snapshot(&bell_app);
                let mut after_abort = snapshot(&abort_app);
                // Align per-tempdir paths/keys before comparing full snapshots across oracle instances.
                after_esc.resolved_path = after_bracket.resolved_path.clone();
                after_esc.document_key = after_bracket.document_key;
                after_esc.path_key = after_bracket.path_key.clone();
                after_esc.disk_identity = after_bracket.disk_identity;
                after_bell.resolved_path = after_bracket.resolved_path.clone();
                after_bell.document_key = after_bracket.document_key;
                after_bell.path_key = after_bracket.path_key.clone();
                after_bell.disk_identity = after_bracket.disk_identity;
                after_abort.resolved_path = after_bracket.resolved_path.clone();
                after_abort.document_key = after_bracket.document_key;
                after_abort.path_key = after_bracket.path_key.clone();
                after_abort.disk_identity = after_bracket.disk_identity;

                assert_eq!(
                    after_bracket, after_esc,
                    "Ctrl+[ must match Esc cancellation state identically"
                );
                assert_eq!(
                    after_bracket, after_bell,
                    "Ctrl+[ must match Ctrl+G cancellation state identically"
                );
                assert_eq!(
                    after_bracket, after_abort,
                    "Ctrl+[ must match Ctrl+C cancellation state identically"
                );
            }
        }
    }
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::handle_dirty_exit_key (M2: omit "ctrl+[" from the !overlay_fits tiny-geometry whitelist so deb_02_tiny_geometry_and_no_io_state_parity fails its 1x1 cancellation assertion; M4: map "ctrl+[" to discard instead of Esc so deb_02_tiny_geometry_and_no_io_state_parity fails its snapshot/no-exit assertion)
// traceability: untraced - r1193-253-dirty-exit-ctrl-bracket-cancel (DEB-02, #253): below overlay_fits (including 1x1), decoded Ctrl+[ cancels DirtyExit::Prompt and DirtyExit::DiscardConfirm like Esc while destructive/committing answers remain guarded and document/history/clipboard/selection/disk/recovery bytes are preserved.
#[allow(clippy::too_many_lines)]
#[test]
fn deb_02_tiny_geometry_and_no_io_state_parity() {
    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");

    for (width, height) in [(1u16, 1u16), (9, 3), (10, 2), (9, 2), (8, 2)] {
        assert!(
            !overlay_fits(width, height),
            "precondition: {width}x{height} must be below overlay_fits"
        );
        for enter_discard_confirm in [false, true] {
            for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
                let ctrl_bracket =
                    decoded_key(KeyCode::Char('['), KeyModifiers::CONTROL, kind, "ctrl+[");

                let (mut cb_app, _dir_cb, doc_cb, rec_cb, disk_cb, rec_bytes_cb) =
                    dirty_unicode_fixture();
                let (mut esc_app, _dir_esc, _doc_esc, _rec_esc, _disk_esc, _rec_bytes_esc) =
                    dirty_unicode_fixture();

                for app in [&mut cb_app, &mut esc_app] {
                    // Enter Prompt or DiscardConfirm on a fitting viewport via real production keys,
                    // then resize below overlay_fits (including 1x1).
                    let _ = app.render_frame(80, 24);
                    app.handle_key("ctrl+q");
                    if enter_discard_confirm {
                        app.handle_key("d");
                        assert_eq!(
                            app.exit_phase,
                            ExitPhase::DirtyExit(DirtyExit::DiscardConfirm)
                        );
                    } else {
                        assert_eq!(app.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));
                    }
                    let _ = app.render_frame(width, height);
                    app.close_after_save = CloseAfterSave::Waiting;

                    // Verify destructive/committing keys remain guarded at this tiny geometry.
                    for guarded_key in ["d", "y", "s", "enter"] {
                        app.handle_key(guarded_key);
                        assert!(
                            matches!(app.exit_phase, ExitPhase::DirtyExit(_)),
                            "destructive/committing key {guarded_key:?} must remain guarded at {width}x{height}"
                        );
                        assert!(!app.should_quit());
                        assert_eq!(
                            app.notification.as_deref(),
                            Some("Enlarge the terminal to answer the quit prompt (Esc cancels)")
                        );
                    }
                }

                let before_cb = snapshot(&cb_app);

                cb_app.handle_key(&ctrl_bracket);
                esc_app.handle_key(&esc_key);

                // First assert no-exit, no-discard, and disk/recovery/state snapshot preservation (kills M4).
                assert!(
                    !cb_app.should_quit(),
                    "Ctrl+[ ({kind:?}, confirm={enter_discard_confirm}) at {width}x{height} must never exit or discard"
                );
                assert!(
                    !matches!(
                        cb_app.exit_phase,
                        ExitPhase::DirtyExit(
                            DirtyExit::DiscardRequested | DirtyExit::DiscardConfirm
                        )
                    ) || !enter_discard_confirm
                        && cb_app.exit_phase != ExitPhase::DirtyExit(DirtyExit::DiscardConfirm),
                    "Ctrl+[ ({kind:?}) at {width}x{height} must not advance or confirm discard: {:?}",
                    cb_app.exit_phase
                );
                assert!(
                    rec_cb.exists(),
                    "Ctrl+[ at {width}x{height} must not delete recovery record"
                );
                assert_eq!(std::fs::read(&rec_cb).unwrap(), rec_bytes_cb);
                assert_eq!(std::fs::read(&doc_cb).unwrap(), disk_cb);
                assert_eq!(cb_app.document_bytes(), before_cb.bytes);
                assert_eq!(cb_app.editor_state.document.revision(), before_cb.revision);
                assert_eq!(
                    cb_app.editor_state.document.saved_revision(),
                    before_cb.saved_revision
                );
                assert_eq!(cb_app.editor_state.document.history(), &before_cb.history);
                assert_eq!(cb_app.clipboard.internal_buffer(), Some(SEEDED_CLIPBOARD));

                // Next assert tiny-viewport cancellation to Editing and Esc parity (kills M2).
                assert_eq!(
                    cb_app.exit_phase,
                    ExitPhase::Editing,
                    "Ctrl+[ ({kind:?}, confirm={enter_discard_confirm}) must cancel DirtyExit to Editing at tiny viewport {width}x{height}"
                );
                assert_eq!(cb_app.close_after_save, CloseAfterSave::No);
                assert_eq!(
                    cb_app.notification.as_deref(),
                    Some("Quit cancelled; editing resumed")
                );

                let after_cb = snapshot(&cb_app);
                let mut after_esc = snapshot(&esc_app);
                after_esc.resolved_path = after_cb.resolved_path.clone();
                after_esc.document_key = after_cb.document_key;
                after_esc.path_key = after_cb.path_key.clone();
                after_esc.disk_identity = after_cb.disk_identity;
                assert_eq!(
                    after_cb, after_esc,
                    "Ctrl+[ at tiny viewport {width}x{height} must match Esc state parity identically"
                );
            }
        }
    }

    // Retained save and discard controls at fitting viewport (80x24).
    {
        let (mut save_app, _dir_s, doc_s, _rec_s, _disk_s, _rec_bytes_s) = dirty_unicode_fixture();
        let expected_bytes = save_app.document_bytes();
        save_app.handle_key("ctrl+q");
        assert_eq!(save_app.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));
        save_app.handle_key("s");
        settle_saves(&mut save_app);
        assert!(save_app.should_quit());
        assert!(save_app.editor_state.document.is_clean());
        assert_eq!(std::fs::read(&doc_s).unwrap(), expected_bytes);
    }
    {
        let (mut disc_app, _dir_d, _doc_d, rec_d, _disk_d, _rec_bytes_d) = dirty_unicode_fixture();
        disc_app.handle_key("ctrl+q");
        disc_app.handle_key("d");
        assert_eq!(
            disc_app.exit_phase,
            ExitPhase::DirtyExit(DirtyExit::DiscardConfirm)
        );
        disc_app.handle_key("y");
        assert_eq!(
            disc_app.exit_phase,
            ExitPhase::DirtyExit(DirtyExit::DiscardRequested)
        );
        assert!(disc_app.should_quit());
        let deadline = Instant::now() + Duration::from_secs(5);
        while rec_d.exists() && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(!rec_d.exists(), "confirmed discard deletes recovery record");
    }
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::handle_dirty_exit_key (M3: normalize printable "[" to "esc" in handle_dirty_exit_key so deb_03_printable_release_closed_and_shielded_routes fails its prompt-still-pending assertion)
// traceability: untraced - r1193-253-dirty-exit-ctrl-bracket-cancel (DEB-03, #253): Release and printable '[' do not cancel DirtyExit; inactive or shielded DirtyExit retains existing routing and precedence, including modal Insert-to-Normal Ctrl+[ when closed and Global Stop before modals.
#[allow(clippy::too_many_lines)]
#[test]
fn deb_03_printable_release_closed_and_shielded_routes() {
    // 1. KeyEventKind::Release for Ctrl+[ and printable '[' decodes to None.
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('['),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None,
        "Ctrl+[ Release must decode to None"
    );
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('['),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ))),
        None,
        "printable '[' Release must decode to None"
    );

    // 2. Printable '[' (Press and Repeat) and Ctrl+Shift+[ are swallowed in DirtyExit::Prompt
    // and DirtyExit::DiscardConfirm at both 80x24 and 1x1 without cancelling or mutating state (kills M3).
    for (width, height) in [(80u16, 24u16), (1, 1)] {
        for enter_discard_confirm in [false, true] {
            let (mut app, _dir, doc_path, rec_path, disk_before, rec_before) =
                dirty_unicode_fixture();
            let _ = app.render_frame(80, 24);
            app.handle_key("ctrl+q");
            if enter_discard_confirm {
                app.handle_key("d");
                assert_eq!(
                    app.exit_phase,
                    ExitPhase::DirtyExit(DirtyExit::DiscardConfirm)
                );
            } else {
                assert_eq!(app.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));
            }
            let _ = app.render_frame(width, height);
            let expected_phase = app.exit_phase;
            let before = snapshot(&app);

            for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
                let plain_bracket = decoded_key(KeyCode::Char('['), KeyModifiers::NONE, kind, "[");
                app.handle_key(&plain_bracket);
                assert_eq!(
                    app.exit_phase, expected_phase,
                    "printable '[' ({kind:?}) must keep dirty-exit prompt pending at {width}x{height}"
                );
                if overlay_fits(width, height) {
                    assert_eq!(
                        snapshot(&app),
                        before,
                        "printable '[' ({kind:?}) must leave all source/history/clipboard/selection state unchanged"
                    );
                } else {
                    assert_eq!(
                        app.notification.as_deref(),
                        Some("Enlarge the terminal to answer the quit prompt (Esc cancels)")
                    );
                    assert_eq!(app.document_bytes(), before.bytes);
                    assert_eq!(app.editor_state.document.history(), &before.history);
                    assert_eq!(app.clipboard.internal_buffer(), Some(SEEDED_CLIPBOARD));
                    assert_eq!(
                        (app.selection_anchor_row, app.selection_anchor_col),
                        before.selection
                    );
                }
                assert_eq!(std::fs::read(&doc_path).unwrap(), disk_before);
                assert_eq!(std::fs::read(&rec_path).unwrap(), rec_before);

                let ctrl_shift_bracket = decoded_key(
                    KeyCode::Char('['),
                    KeyModifiers::CONTROL | KeyModifiers::SHIFT,
                    kind,
                    "ctrl+shift+[",
                );
                app.handle_key(&ctrl_shift_bracket);
                assert_eq!(
                    app.exit_phase, expected_phase,
                    "Ctrl+Shift+[ ({kind:?}) must keep dirty-exit prompt pending at {width}x{height}"
                );
                if overlay_fits(width, height) {
                    assert_eq!(
                        snapshot(&app),
                        before,
                        "Ctrl+Shift+[ ({kind:?}) must leave all source/history/clipboard/selection state unchanged"
                    );
                } else {
                    assert_eq!(
                        app.notification.as_deref(),
                        Some("Enlarge the terminal to answer the quit prompt (Esc cancels)")
                    );
                    assert_eq!(app.document_bytes(), before.bytes);
                    assert_eq!(app.editor_state.document.history(), &before.history);
                    assert_eq!(app.clipboard.internal_buffer(), Some(SEEDED_CLIPBOARD));
                    assert_eq!(
                        (app.selection_anchor_row, app.selection_anchor_col),
                        before.selection
                    );
                }
                assert_eq!(std::fs::read(&doc_path).unwrap(), disk_before);
                assert_eq!(std::fs::read(&rec_path).unwrap(), rec_before);
            }
        }
    }

    // 3. Modal editing Insert -> Normal when DirtyExit is closed, and preserved Mode::Insert
    // while DirtyExit owns the first Ctrl+[ followed by Insert -> Normal on the second Ctrl+[.
    {
        let (mut app, _dir, _doc_path, _rec_path, _disk_before, _rec_before) =
            dirty_unicode_fixture();
        enable_modal_insert(&mut app);
        assert_eq!(app.modal_editing.mode, Mode::Insert);

        app.handle_key("ctrl+q");
        assert_eq!(app.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));

        let ctrl_bracket = decoded_key(
            KeyCode::Char('['),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
            "ctrl+[",
        );

        // First Ctrl+[ cancels DirtyExit::Prompt and keeps modal editing in Mode::Insert.
        app.handle_key(&ctrl_bracket);
        assert_eq!(app.exit_phase, ExitPhase::Editing);
        assert_eq!(
            app.modal_editing.mode,
            Mode::Insert,
            "cancelling DirtyExit with Ctrl+[ must not simultaneously exit modal Insert mode"
        );

        // Second Ctrl+[ with DirtyExit now closed transitions modal editing from Insert to Normal.
        app.handle_key(&ctrl_bracket);
        assert_eq!(app.exit_phase, ExitPhase::Editing);
        assert_eq!(
            app.modal_editing.mode,
            Mode::Normal,
            "closed DirtyExit must preserve modal Insert-to-Normal Ctrl+[ routing"
        );
    }

    // 4. Global Stop ("ctrl+shift+esc") runs before modals (including DirtyExit).
    {
        let (mut app, _dir, _doc_path, _rec_path, _disk_before, _rec_before) =
            dirty_unicode_fixture();
        app.handle_key("ctrl+q");
        assert_eq!(app.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));
        let before_bytes = app.document_bytes();

        app.handle_key("ctrl+shift+esc");
        assert_eq!(
            app.exit_phase,
            ExitPhase::DirtyExit(DirtyExit::Prompt),
            "Global Stop chord must not be swallowed or misinterpreted as DirtyExit cancel"
        );
        assert_eq!(app.notification.as_deref(), Some("No agents running"));
        assert_eq!(app.document_bytes(), before_bytes);
    }

    // 5. Higher-priority modals/overlays above DirtyExit in handle_key_after_graphics / route_key
    // shield DirtyExit from consuming Ctrl+[.
    let ctrl_bracket = decoded_key(
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+[",
    );

    // 5a. Workspace Trust prompt outranks DirtyExit
    {
        let (mut app, _dir, _doc_path, _rec_path, _disk_before, _rec_before) =
            dirty_unicode_fixture();
        app.handle_key("ctrl+q");
        assert_eq!(app.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));
        app.link_trust = WorkspaceTrust::Restricted;
        app.trust_prompt = Some((
            OpenOptions {
                path: PathBuf::from("untrusted.md"),
                readonly: false,
                line: None,
                workspace_root: None,
            },
            ConfigEnv::default(),
        ));
        assert!(app.trust_prompt_active());

        app.handle_key(&ctrl_bracket);
        assert_eq!(
            app.exit_phase,
            ExitPhase::DirtyExit(DirtyExit::Prompt),
            "shielded DirtyExit::Prompt must remain active beneath Workspace Trust prompt"
        );
        assert_ne!(
            app.notification.as_deref(),
            Some("Quit cancelled; editing resumed")
        );
    }

    // 5b. Crash Recovery modal outranks DirtyExit
    {
        let (mut app, _dir, _doc_path, _rec_path, _disk_before, _rec_before) =
            dirty_unicode_fixture();
        app.handle_key("ctrl+q");
        app.editor_state.recovery_modal = Some(RecoveryModal {
            canonical_path: PathBuf::from("/tmp/recovery.md"),
            recovered_revision: BufferRevision::INITIAL,
            disk_status: RecoveryDiskMatch::DiskUnchanged,
            record_path: PathBuf::from("/tmp/recovery.json"),
            recovered_content: "recovered\n".to_owned(),
            disk_content: None,
        });

        app.handle_key(&ctrl_bracket);
        assert!(app.editor_state.recovery_modal.is_some());
        assert_eq!(
            app.exit_phase,
            ExitPhase::DirtyExit(DirtyExit::Prompt),
            "shielded DirtyExit::Prompt must remain active beneath recovery_modal"
        );
    }

    // 5c. Conflict modal outranks DirtyExit
    {
        let (mut app, _dir, _doc_path, _rec_path, _disk_before, _rec_before) =
            dirty_unicode_fixture();
        app.handle_key("ctrl+q");
        app.editor_state.conflict_modal = Some(ConflictModal {
            path_key: app.editor_state.path_key.clone().expect("path_key"),
            local_revision: app.editor_state.document.revision(),
            disk_identity: app.editor_state.disk_identity.expect("disk_identity"),
        });

        app.handle_key(&ctrl_bracket);
        assert!(
            app.editor_state.conflict_modal.is_some(),
            "ConflictModal consumes Ctrl+[ first and remains open"
        );
        assert_eq!(
            app.exit_phase,
            ExitPhase::DirtyExit(DirtyExit::Prompt),
            "shielded DirtyExit::Prompt must remain active beneath conflict_modal"
        );
    }

    // 5d. Context menu outranks DirtyExit
    {
        let (mut app, _dir, _doc_path, _rec_path, _disk_before, _rec_before) =
            dirty_unicode_fixture();
        app.open_context_menu(0, 0);
        assert!(app.context_menu.is_some());
        app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);

        app.handle_key(&ctrl_bracket);
        assert_eq!(
            app.exit_phase,
            ExitPhase::DirtyExit(DirtyExit::Prompt),
            "shielded DirtyExit::Prompt must remain active beneath context_menu"
        );
        assert_ne!(
            app.notification.as_deref(),
            Some("Quit cancelled; editing resumed")
        );
    }

    // 5e. DirtyExit outranks image_generation modal (image_generation_at_front requires ExitPhase::Editing),
    // so Ctrl+[ cancels DirtyExit::Prompt first while preserving the underlying image_generation modal.
    {
        let (mut app, _dir, _doc_path, _rec_path, _disk_before, _rec_before) =
            dirty_unicode_fixture();
        super::image_generation::enable_generation_for_test(&mut app);
        app.start_image_generation();
        assert!(app.image_generation.modal());
        app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);

        app.handle_key(&ctrl_bracket);
        assert_eq!(
            app.exit_phase,
            ExitPhase::Editing,
            "DirtyExit::Prompt outranks image_generation and cancels on Ctrl+["
        );
        assert!(
            app.image_generation.modal(),
            "underlying image_generation modal remains open after DirtyExit cancel"
        );
        assert_eq!(
            app.notification.as_deref(),
            Some("Quit cancelled; editing resumed")
        );
    }

    // 5f. link_confirmation preemption parity with Esc when DirtyExit is active,
    // and link_confirmation shielding when DirtyExit is inactive (Editing).
    {
        let (mut lc_app, _dir_lc) = create_test_app("hello\n");
        let _ = lc_app.render_frame(80, 24);
        let r = lc_app.editor_state.document.revision();
        lc_app.link_confirmation = Some(("https://example.com".to_owned(), r));
        lc_app.handle_key(&ctrl_bracket);
        assert_eq!(lc_app.exit_phase, ExitPhase::Editing);
        assert_eq!(lc_app.document_bytes(), b"hello\n");

        let (mut cb_preempt, _dir_p1, _doc_1, _rec_1, _disk_1, _rec_b1) = dirty_unicode_fixture();
        let (mut esc_preempt, _dir_p2, _doc_2, _rec_2, _disk_2, _rec_b2) = dirty_unicode_fixture();
        for twin in [&mut cb_preempt, &mut esc_preempt] {
            let _ = twin.render_frame(80, 24);
            twin.handle_key("ctrl+q");
            let rev = twin.editor_state.document.revision();
            twin.link_confirmation = Some(("https://example.com".to_owned(), rev));
        }
        cb_preempt.handle_key(&ctrl_bracket);
        esc_preempt.handle_key("esc");
        assert!(cb_preempt.link_confirmation.is_none());
        assert_eq!(cb_preempt.exit_phase, ExitPhase::Editing);
        assert_eq!(cb_preempt.notification, esc_preempt.notification);
    }
}
