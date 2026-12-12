//! SBC-01..03 (`r1161-253-save-as-ctrl-bracket-cancel`, issue #253):
//! While the Save As destination prompt (`save_as_destination`) owns input,
//! decoded `Ctrl+[` (`Press` and `Repeat`) cancels it identically to `Esc`:
//! `save_as_destination` becomes `None` and `notification` becomes
//! `Some("Save As cancelled")`, with no reducer `SaveAsChoice::Confirm`,
//! no file write, no session/canonical path rebind, and no file watcher change,
//! while preserving canonical document bytes, revisions, dirty state, undo/redo
//! history, caret, selection, scroll offsets, clipboard, modal editing mode,
//! printable `'['` text entry, closed-owner modal `Insert -> Normal` routing,
//! and higher-priority input owners.

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{
    ConflictModal, CoreOutcome, DirtyExit, DiskIdentity, DocumentKey, ExitPhase, PathKey,
    RecoveryDiskMatch, RecoveryModal,
};
use editxr_document::{BufferRevision, History};
use editxr_terminal::decode_event;

use super::modal_editing::Mode;
use super::tests::{create_test_app, settle_saves};
use super::{loop_step, CellPosition, EditorApp, Frame, Screen};
use crate::cli::OpenOptions;
use crate::config_loader::ConfigEnv;
use crate::testutil::ScratchDir;

const SEEDED_DOC: &str = "# Heading e\u{301}cole 漢字\nsecond line café 界\nthird line 🚀\n";
const SEEDED_CLIPBOARD: &str = "keep-seeded-clipboard-café-漢字";

#[derive(Debug, Clone, PartialEq, Eq)]
struct SaveAsCancelSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    dirty: bool,
    caret: (usize, usize),
    byte_offset: usize,
    selection: (Option<usize>, Option<usize>),
    doc_scroll: usize,
    hscroll: usize,
    viewport: (u16, u16),
    resolved_path: PathBuf,
    file_identity: Option<editxr_fs::FileIdentity>,
    disk_identity: Option<DiskIdentity>,
    document_key: Option<DocumentKey>,
    path_key: Option<PathKey>,
    file_watcher_path: Option<PathBuf>,
    clipboard: Option<String>,
    notification: Option<String>,
    last_outcome: Option<CoreOutcome>,
    history: History,
    modal_mode: Mode,
    save_as_destination: Option<String>,
    reducer_save_as_modal_open: bool,
    disk_bytes: Vec<u8>,
    save_in_flight: usize,
    parked_save_none: bool,
}

fn capture_snapshot(app: &EditorApp) -> SaveAsCancelSnapshot {
    let session_path = app.session.path();
    SaveAsCancelSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision(),
        saved_revision: app.editor_state.document.saved_revision(),
        dirty: !app.editor_state.document.is_clean(),
        caret: (app.cursor_row, app.cursor_col),
        byte_offset: app.current_byte_offset(),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        doc_scroll: app.scroll_offset,
        hscroll: app.view_offsets.hscroll,
        viewport: app.viewport,
        resolved_path: app.session.resolved_path().to_path_buf(),
        file_identity: app.session.identity_opt(),
        disk_identity: app.editor_state.disk_identity,
        document_key: app.editor_state.document_key,
        path_key: app.editor_state.path_key.clone(),
        file_watcher_path: app.file_watcher_path.clone(),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        notification: app.notification.clone(),
        last_outcome: app.editor_state.last_outcome.clone(),
        history: app.editor_state.document.history().clone(),
        modal_mode: app.modal_editing.mode,
        save_as_destination: app.save_as_destination.clone(),
        reducer_save_as_modal_open: app.editor_state.save_as_modal.is_some(),
        disk_bytes: std::fs::read(session_path).expect("fixture session file readable"),
        save_in_flight: app.save_worker.in_flight(),
        parked_save_none: app.parked_save.is_none(),
    }
}

fn frame_text(app: &mut EditorApp, width: u16, height: u16) -> String {
    let frame = app.render_frame(width, height);
    let mut out = String::new();
    for r in 0..height {
        for c in 0..width {
            if let Some(cell) = frame.cell(CellPosition { row: r, col: c }) {
                out.push_str(&cell.glyph);
            }
        }
        out.push('\n');
    }
    out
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

fn type_destination(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        if ch == ' ' {
            app.handle_key("space");
        } else {
            app.handle_key(&ch.to_string());
        }
    }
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

fn seeded_save_as_fixture(
    suffix: &str,
    in_modal_insert: bool,
) -> (EditorApp, ScratchDir, Option<PathBuf>) {
    let (mut app, dir) = create_test_app(SEEDED_DOC);
    std::fs::create_dir_all(dir.path().join("fixture")).expect("create fixture subdir");
    if in_modal_insert {
        enable_modal_insert(&mut app);
    }
    app.handle_key("down");
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    app.cursor_row = 1;
    app.cursor_col = 3;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(2);
    app.scroll_offset = 1;
    app.viewport = (80, 24);
    app.clipboard.set_internal_buffer(SEEDED_CLIPBOARD);
    let canonical = app
        .editor_state
        .path_key
        .as_ref()
        .expect("path_key")
        .canonical_path
        .clone();
    app.file_watcher = Some(editxr_fs::PollingWatcher::new(std::time::Duration::ZERO));
    app.file_watcher
        .as_mut()
        .expect("watcher")
        .track(&canonical);
    app.file_watcher_path = Some(canonical);
    let _ = app.render_frame(80, 24);

    let open_key = dispatch_decoded(
        &mut app,
        KeyCode::Char('S'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        KeyEventKind::Press,
    );
    assert_eq!(open_key, "ctrl+shift+s");
    assert_eq!(app.save_as_destination.as_deref(), Some(""));

    let target_path = if suffix.trim().is_empty() {
        if !suffix.is_empty() {
            type_destination(&mut app, suffix);
            assert_eq!(app.save_as_destination.as_deref(), Some(suffix));
        }
        None
    } else {
        let p = dir.path().join(suffix);
        let typed = p.to_string_lossy().into_owned();
        type_destination(&mut app, &typed);
        assert_eq!(app.save_as_destination.as_deref(), Some(typed.as_str()));
        Some(p)
    };
    (app, dir, target_path)
}

fn normalize_twin_snapshot(reference: &SaveAsCancelSnapshot, twin: &mut SaveAsCancelSnapshot) {
    twin.resolved_path.clone_from(&reference.resolved_path);
    twin.file_identity = reference.file_identity;
    twin.disk_identity = reference.disk_identity;
    twin.document_key = reference.document_key;
    twin.path_key.clone_from(&reference.path_key);
    twin.file_watcher_path
        .clone_from(&reference.file_watcher_path);
}

fn dispatch_cancel_pair(
    alias_app: &mut EditorApp,
    esc_twin: &mut EditorApp,
    kind: KeyEventKind,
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
            send_via_loop_step(alias_app, &alias_ev, (80, 24)),
            "ctrl+[",
            "{label}"
        );
        assert_eq!(
            send_via_loop_step(esc_twin, &esc_ev, (80, 24)),
            "esc",
            "{label}"
        );
    } else {
        assert_eq!(
            dispatch_decoded(alias_app, KeyCode::Char('['), KeyModifiers::CONTROL, kind),
            "ctrl+[",
            "{label}"
        );
        assert_eq!(
            dispatch_decoded(esc_twin, KeyCode::Esc, KeyModifiers::NONE, kind),
            "esc",
            "{label}"
        );
    }
}

fn assert_bracket_matches_esc_twin(
    label: &str,
    suffix: &str,
    in_modal_insert: bool,
    kind: KeyEventKind,
    use_loop_step: bool,
) {
    let (mut alias_app, _adir, alias_target) = seeded_save_as_fixture(suffix, in_modal_insert);
    let (mut esc_twin, _edir, esc_target) = seeded_save_as_fixture(suffix, in_modal_insert);

    assert!(
        frame_text(&mut alias_app, 80, 24).contains("Enter to save, Esc to cancel."),
        "{label}"
    );
    let before = capture_snapshot(&alias_app);
    assert!(
        before.dirty && before.save_as_destination.is_some(),
        "{label}"
    );
    assert!(
        before.history.can_undo() && before.history.can_redo(),
        "{label}"
    );

    dispatch_cancel_pair(&mut alias_app, &mut esc_twin, kind, use_loop_step, label);

    assert!(
        alias_app.save_as_destination.is_none(),
        "{label}: expected save_as_destination prompt cancellation to None (Esc-parity) after ctrl+["
    );
    assert_eq!(
        alias_app.save_as_destination, esc_twin.save_as_destination,
        "{label}: expected Esc parity on save_as_destination"
    );
    assert_eq!(
        alias_app.notification.as_deref(),
        Some("Save As cancelled"),
        "{label}: expected Save As cancelled notification after ctrl+["
    );
    assert!(
        !frame_text(&mut alias_app, 80, 24).contains("Enter to save, Esc to cancel."),
        "{label}: Save As dialog must no longer render after ctrl+["
    );
    if let Some(dest) = &alias_target {
        assert!(!dest.exists(), "{label}: cancel must not create {dest:?}");
    }
    if let Some(edest) = &esc_target {
        assert!(!edest.exists(), "{label}");
    }

    let mut expected_after = before;
    expected_after.save_as_destination = None;
    expected_after.notification = Some("Save As cancelled".to_owned());
    let after_alias = capture_snapshot(&alias_app);
    let mut after_esc = capture_snapshot(&esc_twin);
    normalize_twin_snapshot(&after_alias, &mut after_esc);
    assert_eq!(
        after_alias, expected_after,
        "{label}: only save_as_destination and notification may change"
    );
    assert_eq!(
        after_alias, after_esc,
        "{label}: full state after ctrl+[ must match Esc twin"
    );
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::handle_save_as_key (M1: remove "ctrl+[" from the real cancel arm; M3: consume "ctrl+[" but keep the Save As prompt active).
// traceability: untraced - SBC-01 (#253) while save_as_destination owns input, decoded Ctrl+[ (Press and Repeat) cancels it identically to Esc (save_as_destination = None, notification = "Save As cancelled") with no write, path rebind, or watcher change.
#[test]
fn sbc_01_alias_matches_escape() {
    for (label, suffix, in_modal_insert, kind, use_loop) in [
        ("empty press direct", "", false, KeyEventKind::Press, false),
        (
            "whitespace repeat direct",
            "   ",
            false,
            KeyEventKind::Repeat,
            false,
        ),
        (
            "ascii press direct",
            "fixture/copy.md",
            true,
            KeyEventKind::Press,
            false,
        ),
        (
            "unicode repeat direct",
            "fixture/new-café-漢字-🚀.md",
            true,
            KeyEventKind::Repeat,
            false,
        ),
        ("empty press loop", "", true, KeyEventKind::Press, true),
        (
            "unicode repeat loop",
            "fixture/new-café-漢字-🚀.md",
            false,
            KeyEventKind::Repeat,
            true,
        ),
    ] {
        assert_bracket_matches_esc_twin(label, suffix, in_modal_insert, kind, use_loop);
    }
}

fn assert_no_submit_and_exact_state_preserved() {
    for (suffix, kind) in [
        ("fixture/save-as-ctrl-bracket-文.md", KeyEventKind::Press),
        ("fixture/save-as-ctrl-bracket-文.md", KeyEventKind::Repeat),
        ("", KeyEventKind::Press),
        ("", KeyEventKind::Repeat),
    ] {
        let (mut app, _dir, target_path) = seeded_save_as_fixture(suffix, true);
        let (mut esc_app, _edir, _etarget) = seeded_save_as_fixture(suffix, true);

        let before = capture_snapshot(&app);
        let orig_session_path = app.session.path().to_path_buf();
        let orig_canonical = app
            .editor_state
            .path_key
            .as_ref()
            .expect("path_key")
            .canonical_path
            .clone();

        dispatch_decoded(&mut app, KeyCode::Char('['), KeyModifiers::CONTROL, kind);
        dispatch_decoded(&mut esc_app, KeyCode::Esc, KeyModifiers::NONE, kind);

        if let Some(dest) = &target_path {
            assert!(
                !dest.exists(),
                "no-command/no-write/no-submit: Ctrl+[ ({kind:?}) must never write Save As destination {dest:?}"
            );
        }
        assert!(
            app.save_as_destination.is_none(),
            "no-command/no-write/no-submit: Ctrl+[ ({kind:?}) must close save_as_destination"
        );
        assert_eq!(
            app.notification.as_deref(),
            Some("Save As cancelled"),
            "no-command/no-write/no-submit: Ctrl+[ ({kind:?}) must report Save As cancelled, never Save As needs a destination or Saved as"
        );
        assert_eq!(app.session.path(), orig_session_path.as_path());
        assert_eq!(
            app.editor_state
                .path_key
                .as_ref()
                .expect("path_key")
                .canonical_path,
            orig_canonical
        );
        assert_eq!(
            app.file_watcher_path.as_deref(),
            Some(orig_canonical.as_path())
        );
        assert_eq!(
            app.modal_editing.mode,
            Mode::Insert,
            "cancelling Save As with Ctrl+[ must preserve underlying Mode::Insert"
        );

        let mut expected_after = before;
        expected_after.save_as_destination = None;
        expected_after.notification = Some("Save As cancelled".to_owned());
        let after = capture_snapshot(&app);
        let mut after_esc = capture_snapshot(&esc_app);
        normalize_twin_snapshot(&after, &mut after_esc);
        assert_eq!(after, expected_after);
        assert_eq!(after, after_esc);
    }
}

fn assert_printable_bracket_and_edit_controls() {
    let (mut app, dir, _) = seeded_save_as_fixture("", false);
    let prefix = dir
        .path()
        .join("fixture/draft-café-")
        .to_string_lossy()
        .into_owned();
    type_destination(&mut app, &prefix);
    assert_eq!(app.save_as_destination.as_deref(), Some(prefix.as_str()));

    // Printable '[' (Press and Repeat) appends to save_as_destination without cancelling (kills M4).
    let mut expected = prefix.clone();
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let key = dispatch_decoded(&mut app, KeyCode::Char('['), KeyModifiers::NONE, kind);
        assert_eq!(key, "[");
        expected.push('[');
        assert!(
            app.save_as_destination.is_some(),
            "printable '[' ({kind:?}) must keep save_as_destination owned without cancelling"
        );
        assert_eq!(
            app.save_as_destination.as_deref(),
            Some(expected.as_str()),
            "printable '[' ({kind:?}) must append to save_as_destination"
        );
        assert_ne!(app.notification.as_deref(), Some("Save As cancelled"));
    }

    // Backspace removes printable '[' clusters; Ctrl+U clears; empty Enter notifies without closing.
    for _ in 0..2 {
        dispatch_decoded(
            &mut app,
            KeyCode::Backspace,
            KeyModifiers::NONE,
            KeyEventKind::Press,
        );
    }
    assert_eq!(app.save_as_destination.as_deref(), Some(prefix.as_str()));
    dispatch_decoded(
        &mut app,
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert_eq!(app.save_as_destination.as_deref(), Some(""));
    dispatch_decoded(
        &mut app,
        KeyCode::Enter,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(app.save_as_destination.as_deref(), Some(""));
    assert_eq!(
        app.notification.as_deref(),
        Some("Save As needs a destination")
    );

    // Cancel with Ctrl+[, then verify Ctrl+G, Ctrl+C, and subsequent Enter confirmation controls remain intact.
    dispatch_decoded(
        &mut app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert!(app.save_as_destination.is_none());
    assert_eq!(app.notification.as_deref(), Some("Save As cancelled"));

    for (code, expected_key) in [
        (KeyCode::Char('g'), "ctrl+g"),
        (KeyCode::Char('c'), "ctrl+c"),
    ] {
        dispatch_decoded(
            &mut app,
            KeyCode::Char('S'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            KeyEventKind::Press,
        );
        assert_eq!(app.save_as_destination.as_deref(), Some(""));
        let k = dispatch_decoded(&mut app, code, KeyModifiers::CONTROL, KeyEventKind::Press);
        assert_eq!(k, expected_key);
        assert!(app.save_as_destination.is_none());
        assert_eq!(app.notification.as_deref(), Some("Save As cancelled"));
    }

    let confirm_dest = dir.path().join("fixture/confirmed-after-cancel-文.md");
    let confirm_str = confirm_dest.to_string_lossy().into_owned();
    dispatch_decoded(
        &mut app,
        KeyCode::Char('S'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        KeyEventKind::Press,
    );
    type_destination(&mut app, &confirm_str);
    dispatch_decoded(
        &mut app,
        KeyCode::Enter,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    settle_saves(&mut app);
    assert!(app.save_as_destination.is_none());
    assert_eq!(
        std::fs::read(&confirm_dest).expect("confirmed Save As writes destination"),
        app.document_bytes()
    );
}

fn assert_closed_owner_and_stop_chord_controls() {
    // 1. Closed Save As: direct try_save_as_key("ctrl+[") returns false; full route transitions Mode::Insert -> Mode::Normal.
    let (mut closed_app, _cdir) = create_test_app(SEEDED_DOC);
    enable_modal_insert(&mut closed_app);
    assert!(closed_app.save_as_destination.is_none());
    let before_direct = capture_snapshot(&closed_app);
    assert!(!closed_app.try_save_as_key("ctrl+["));
    assert_eq!(capture_snapshot(&closed_app), before_direct);

    dispatch_decoded(
        &mut closed_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert_eq!(closed_app.modal_editing.mode, Mode::Normal);
    assert!(closed_app.save_as_destination.is_none());

    // 2. Global Ctrl+Shift+Esc stop chord precedence runs before Save As and leaves save_as_destination intact.
    let (mut stop_app, _sdir, _) = seeded_save_as_fixture("fixture/stop-chord.md", false);
    let stop_dest = stop_app.save_as_destination.clone();
    stop_app.handle_key("ctrl+shift+esc");
    assert_eq!(stop_app.notification.as_deref(), Some("No agents running"));
    assert_eq!(stop_app.save_as_destination, stop_dest);
}

fn assert_higher_priority_modal_shielding() {
    // Higher-priority owners (trust_prompt, recovery_modal, conflict_modal, DirtyExit, CommandPalette, open_prompt) shield open Save As.
    let (mut trust_app, _tdir, _) = seeded_save_as_fixture("fixture/trust-shield.md", false);
    let trust_dest = trust_app.save_as_destination.clone();
    trust_app.trust_prompt = Some((
        OpenOptions {
            path: trust_app.session.resolved_path().to_path_buf(),
            readonly: false,
            line: None,
            workspace_root: None,
        },
        ConfigEnv::default(),
    ));
    dispatch_decoded(
        &mut trust_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert_eq!(trust_app.save_as_destination, trust_dest);

    let (mut rec_app, rdir, _) = seeded_save_as_fixture("fixture/recovery-shield.md", false);
    let rec_dest = rec_app.save_as_destination.clone();
    let cp = rdir.write("rec.exr", b"cp");
    rec_app.editor_state.recovery_modal = Some(RecoveryModal {
        canonical_path: Path::new("/tmp/rec.md").to_path_buf(),
        recovered_revision: rec_app.editor_state.document.revision(),
        disk_status: RecoveryDiskMatch::DiskUnchanged,
        record_path: cp,
        recovered_content: "rec\n".to_owned(),
        disk_content: Some("disk\n".to_owned()),
    });
    dispatch_decoded(
        &mut rec_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert_eq!(rec_app.save_as_destination, rec_dest);

    let (mut conf_app, _cfdir, _) = seeded_save_as_fixture("fixture/conflict-shield.md", false);
    let conf_dest = conf_app.save_as_destination.clone();
    conf_app.editor_state.conflict_modal = Some(ConflictModal {
        local_revision: conf_app.editor_state.document.revision(),
        disk_identity: DiskIdentity {
            len: 10,
            modified: None,
            unix_ids: None,
            content_sha256: None,
        },
        path_key: conf_app.editor_state.path_key.clone().expect("path_key"),
    });
    dispatch_decoded(
        &mut conf_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert_eq!(conf_app.save_as_destination, conf_dest);

    let (mut exit_app, _exdir, _) = seeded_save_as_fixture("fixture/dirty-exit-shield.md", false);
    let exit_dest = exit_app.save_as_destination.clone();
    exit_app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    dispatch_decoded(
        &mut exit_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert_eq!(exit_app.save_as_destination, exit_dest);

    let (mut pal_app, _pdir, _) = seeded_save_as_fixture("fixture/palette-shield.md", false);
    let pal_dest = pal_app.save_as_destination.clone();
    pal_app.open_command_palette();
    assert!(pal_app.command_palette.is_open());
    dispatch_decoded(
        &mut pal_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert!(!pal_app.command_palette.is_open()); // palette owner cancels itself and shields Save As
    assert_eq!(pal_app.save_as_destination, pal_dest);

    let (mut open_app, _odir, _) = seeded_save_as_fixture("fixture/open-prompt-shield.md", false);
    let open_dest = open_app.save_as_destination.clone();
    open_app.tabs.open_prompt = Some("other.md".to_owned());
    dispatch_decoded(
        &mut open_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert!(open_app.tabs.open_prompt.is_none());
    assert_eq!(open_app.save_as_destination, open_dest);
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::handle_save_as_key (M2: interpret "ctrl+[" as Enter/confirm instead of cancel; M4: handle printable "[" as Save As cancellation).
// traceability: untraced - SBC-02 and SBC-03 (#253) Ctrl+[ never confirms or writes a Save As destination, preserves full document, history, clipboard, watcher, path, and modal state, ignores Release, keeps printable "[" as destination text without cancelling, and preserves closed-owner modal Ctrl+[ routing and higher-priority owners.
#[test]
fn sbc_02_owner_controls_and_state() {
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

    assert_no_submit_and_exact_state_preserved();
    assert_printable_bracket_and_edit_controls();
    assert_closed_owner_and_stop_chord_controls();
    assert_higher_priority_modal_shielding();
}
