//! DRC-01..03 (#253): While the System Doctor report (`doctor_report.is_some()`)
//! owns input, decoded `Ctrl+[` (`KeyEventKind::Press` and `KeyEventKind::Repeat`)
//! cancels it identically to `Esc` (`"esc"`, `"ctrl+g"`, `"ctrl+c"`):
//! `doctor_report` becomes `None`, `notification` becomes `None`, and
//! `view_offsets.overlay_scroll` resets to `0`, while preserving canonical
//! document bytes, revisions, dirty state, full `editxr_document::History`,
//! caret, selection, secondary cursors, scroll offsets, clipboard, tabs,
//! session/path identity, underlying modal editing mode (`Mode::Insert`), and
//! other overlay states (`audit_report`), ignoring `KeyEventKind::Release`,
//! swallowing printable `"["` without cancellation, preserving higher-priority
//! modal owners and `Ctrl+Shift+Esc` stop chord precedence, and preserving
//! normal closed-owner modal `Ctrl+[` (`Mode::Insert -> Mode::Normal`) routing.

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
use super::multi_cursor::SecondaryCursor;
use super::tests::create_test_app;
use super::{loop_step, CellPosition, EditorApp, Frame, Screen};
use crate::cli::OpenOptions;
use crate::config_loader::ConfigEnv;
use crate::testutil::ScratchDir;

const SEEDED_DOC: &str = "alpha café 界\nbeta e\u{301} 👩\u{200d}💻\ngamma 漢字 🚀\ndelta line\n";
const SEEDED_CLIPBOARD: &str = "keep-doctor-clipboard-café-漢字";

#[derive(Debug, Clone, PartialEq, Eq)]
struct DoctorCloseSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    dirty: bool,
    caret: (usize, usize),
    byte_offset: usize,
    selection: (Option<usize>, Option<usize>),
    secondary_cursors: Vec<SecondaryCursor>,
    doc_scroll: usize,
    hscroll: usize,
    overlay_scroll: usize,
    viewport: (u16, u16),
    resolved_path: PathBuf,
    file_identity: Option<editxr_fs::FileIdentity>,
    disk_identity: Option<DiskIdentity>,
    document_key: Option<DocumentKey>,
    path_key: Option<PathKey>,
    clipboard: Option<String>,
    notification: Option<String>,
    last_outcome: Option<CoreOutcome>,
    history: History,
    modal_mode: Mode,
    active_tab: usize,
    parked_tabs: usize,
    doctor_open: bool,
    audit_report: Option<String>,
    disk_bytes: Vec<u8>,
    save_in_flight: usize,
    parked_save_count: usize,
}

fn capture_snapshot(app: &EditorApp) -> DoctorCloseSnapshot {
    let session_path = app.session.path();
    DoctorCloseSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision(),
        saved_revision: app.editor_state.document.saved_revision(),
        dirty: !app.editor_state.document.is_clean(),
        caret: (app.cursor_row, app.cursor_col),
        byte_offset: app.current_byte_offset(),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        secondary_cursors: app.secondary_cursors().to_vec(),
        doc_scroll: app.scroll_offset,
        hscroll: app.view_offsets.hscroll,
        overlay_scroll: app.view_offsets.overlay_scroll,
        viewport: app.viewport,
        resolved_path: app.session.resolved_path().to_path_buf(),
        file_identity: app.session.identity_opt(),
        disk_identity: app.editor_state.disk_identity,
        document_key: app.editor_state.document_key,
        path_key: app.editor_state.path_key.clone(),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        notification: app.notification.clone(),
        last_outcome: app.editor_state.last_outcome.clone(),
        history: app.editor_state.document.history().clone(),
        modal_mode: app.modal_editing.mode,
        active_tab: app.tabs.active,
        parked_tabs: app.tabs.parked.len(),
        doctor_open: app.doctor_report.is_some(),
        audit_report: app.audit_report.clone(),
        disk_bytes: std::fs::read(session_path).expect("fixture session file readable"),
        save_in_flight: app.save_worker.in_flight(),
        parked_save_count: usize::from(app.parked_save.is_some()),
    }
}

fn normalize_twin_snapshot(reference: &DoctorCloseSnapshot, twin: &mut DoctorCloseSnapshot) {
    twin.resolved_path.clone_from(&reference.resolved_path);
    twin.file_identity = reference.file_identity;
    twin.disk_identity = reference.disk_identity;
    twin.document_key = reference.document_key;
    twin.path_key.clone_from(&reference.path_key);
}

fn frame_text(frame: &Frame) -> String {
    (0..frame.height().saturating_sub(1))
        .map(|row| {
            (0..frame.width())
                .filter_map(|col| frame.cell(CellPosition { row, col }))
                .filter(|cell| cell.width != 0)
                .map(|cell| cell.glyph.as_str())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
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

fn send_via_loop_step(app: &mut EditorApp, event: &Event, viewport: (u16, u16)) -> InputEvent {
    let decoded = decode_event(event).expect("expected terminal event to decode");
    let ret = decoded.clone();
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
    ret
}

fn sample_unicode_report(prefix: &str, count: usize) -> String {
    (0..count)
        .map(|idx| format!("{prefix} café e\u{301} 漢字 界 👩\u{200d}💻 🚀 line {idx:02}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn open_doctor_via_palette(app: &mut EditorApp) {
    app.handle_key("ctrl+p");
    for ch in "doctor".chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
    assert!(
        app.doctor_report.is_some(),
        "precondition: doctor report should open via Command Palette"
    );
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

fn seeded_doctor_fixture(
    custom_report: Option<String>,
    scroll_down_steps: usize,
    in_modal_insert: bool,
    with_parked_tab: bool,
    viewport: (u16, u16),
) -> (EditorApp, ScratchDir) {
    let (mut app, dir) = create_test_app(SEEDED_DOC);
    if with_parked_tab {
        let other = dir.write("parked.md", b"parked tab content\n");
        app.handle_key("ctrl+p");
        app.command_palette.set_query("open document");
        app.handle_key("enter");
        for ch in other.to_str().unwrap().chars() {
            app.handle_key(&ch.to_string());
        }
        app.handle_key("enter");
        app.handle_key("ctrl+page-up");
        assert_eq!(app.tabs.parked.len(), 1);
    }
    if in_modal_insert {
        enable_modal_insert(&mut app);
    } else if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("down");
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    app.cursor_row = 0;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(6);
    assert!(app.add_secondary_cursor_at(1, 1));
    app.scroll_offset = 1;
    app.viewport = viewport;
    app.clipboard.set_internal_buffer(SEEDED_CLIPBOARD);
    let _ = app.render_frame(viewport.0, viewport.1);

    if let Some(report) = custom_report {
        app.doctor_report = Some(report);
    } else {
        open_doctor_via_palette(&mut app);
    }
    app.notification = Some("Doctor report active notice".to_owned());
    for _ in 0..scroll_down_steps {
        app.handle_key("down");
    }
    assert!(app.doctor_report.is_some());
    assert_eq!(app.view_offsets.overlay_scroll, scroll_down_steps);
    (app, dir)
}

fn dispatch_close_pair(
    alias_app: &mut EditorApp,
    esc_twin: &mut EditorApp,
    kind: KeyEventKind,
    use_loop_step: bool,
    viewport: (u16, u16),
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
            InputEvent::Key("ctrl+[".to_owned()),
            "{label}"
        );
        assert_eq!(
            send_via_loop_step(esc_twin, &esc_ev, viewport),
            InputEvent::Key("esc".to_owned()),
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
    custom_report: Option<String>,
    scroll_steps: usize,
    in_modal_insert: bool,
    kind: KeyEventKind,
    use_loop_step: bool,
    viewport: (u16, u16),
) {
    let (mut alias_app, _adir) = seeded_doctor_fixture(
        custom_report.clone(),
        scroll_steps,
        in_modal_insert,
        false,
        viewport,
    );
    let (mut esc_twin, _edir) = seeded_doctor_fixture(
        custom_report,
        scroll_steps,
        in_modal_insert,
        false,
        viewport,
    );

    let before = capture_snapshot(&alias_app);
    assert!(before.dirty && before.doctor_open, "{label}");
    assert!(
        before.history.can_undo() && before.history.can_redo(),
        "{label}"
    );
    assert_eq!(before.overlay_scroll, scroll_steps, "{label}");

    dispatch_close_pair(
        &mut alias_app,
        &mut esc_twin,
        kind,
        use_loop_step,
        viewport,
        label,
    );

    assert!(
        alias_app.doctor_report.is_none(),
        "{label}: expected doctor_report cancellation to None (Esc-parity) after ctrl+["
    );
    assert_eq!(
        alias_app.doctor_report, esc_twin.doctor_report,
        "{label}: expected Esc parity on doctor_report"
    );
    assert_eq!(
        alias_app.notification, None,
        "{label}: expected notification to clear to None after ctrl+["
    );
    assert_eq!(
        alias_app.view_offsets.overlay_scroll, 0,
        "{label}: expected view_offsets.overlay_scroll to reset to 0 after ctrl+["
    );

    let mut expected_after = before;
    expected_after.doctor_open = false;
    expected_after.notification = None;
    expected_after.overlay_scroll = 0;
    let after_alias = capture_snapshot(&alias_app);
    let mut after_esc = capture_snapshot(&esc_twin);
    normalize_twin_snapshot(&after_alias, &mut after_esc);
    assert_eq!(
        after_alias, expected_after,
        "{label}: only doctor_report, notification, and overlay_scroll may change"
    );
    assert_eq!(
        after_alias, after_esc,
        "{label}: full state after ctrl+[ must match Esc twin"
    );
    assert_eq!(
        frame_text(&alias_app.render_frame(viewport.0, viewport.1)),
        frame_text(&esc_twin.render_frame(viewport.0, viewport.1)),
        "{label}: rendered frame after ctrl+[ close must match Esc twin"
    );
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::try_doctor_key (M1: remove "ctrl+[" from the scoped real cancel arm; M3: consume "ctrl+[" without cancelling doctor_report, clearing notification, or resetting overlay_scroll).
// traceability: untraced - DRC-01 (#253) while doctor_report owns input, decoded Ctrl+[ (Press and Repeat) closes it identically to Esc (doctor_report = None, notification = None, view_offsets.overlay_scroll = 0).
#[test]
fn drc_01_alias_matches_escape() {
    for (label, report, scroll_steps, in_modal_insert, kind, use_loop, viewport) in [
        (
            "palette doctor press direct",
            None,
            3usize,
            false,
            KeyEventKind::Press,
            false,
            (60u16, 12u16),
        ),
        (
            "palette doctor repeat direct",
            None,
            2,
            true,
            KeyEventKind::Repeat,
            false,
            (24, 8),
        ),
        (
            "short unicode press loop",
            Some("Doctor: single line café 漢字 🚀".to_owned()),
            0,
            true,
            KeyEventKind::Press,
            true,
            (60, 12),
        ),
        (
            "long unicode repeat loop",
            Some(sample_unicode_report("Doctor:", 28)),
            5,
            true,
            KeyEventKind::Repeat,
            true,
            (60, 12),
        ),
    ] {
        assert_bracket_matches_esc_twin(
            label,
            report,
            scroll_steps,
            in_modal_insert,
            kind,
            use_loop,
            viewport,
        );
    }
}

fn assert_state_and_parent_identity_preserved() {
    for (report, scroll_steps, kind) in [
        (
            sample_unicode_report("Doctor:", 26),
            5usize,
            KeyEventKind::Press,
        ),
        (
            sample_unicode_report("Doctor:", 26),
            4,
            KeyEventKind::Repeat,
        ),
        (
            "Doctor: short 1-line café 漢字".to_owned(),
            0,
            KeyEventKind::Press,
        ),
    ] {
        let (mut app, _dir) =
            seeded_doctor_fixture(Some(report.clone()), scroll_steps, true, true, (60, 12));
        let (mut esc_app, _edir) =
            seeded_doctor_fixture(Some(report), scroll_steps, true, true, (60, 12));
        // Seed an underlying audit_report to prove closing doctor_report does not cancel sibling/parent state (kills M4).
        let seeded_audit = Some(sample_unicode_report("[Approved]", 6));
        app.audit_report.clone_from(&seeded_audit);
        esc_app.audit_report.clone_from(&seeded_audit);

        let before = capture_snapshot(&app);
        assert!(before.dirty && before.doctor_open);
        assert_eq!(before.modal_mode, Mode::Insert);
        assert_eq!(before.audit_report, seeded_audit);

        dispatch_decoded(&mut app, KeyCode::Char('['), KeyModifiers::CONTROL, kind);
        dispatch_decoded(&mut esc_app, KeyCode::Esc, KeyModifiers::NONE, kind);

        assert!(
            app.doctor_report.is_none(),
            "retained-state/parent-identity: Ctrl+[ ({kind:?}) must set doctor_report to None"
        );
        assert_eq!(
            app.notification, None,
            "retained-state/parent-identity: Ctrl+[ ({kind:?}) must clear notification to None"
        );
        assert_eq!(
            app.view_offsets.overlay_scroll, 0,
            "retained-state/parent-identity: Ctrl+[ ({kind:?}) must reset overlay_scroll to 0"
        );
        assert_eq!(
            app.modal_editing.mode,
            Mode::Insert,
            "retained-state/parent-identity: closing doctor_report on Ctrl+[ must preserve underlying Mode::Insert"
        );
        assert_eq!(
            app.audit_report, seeded_audit,
            "retained-state/parent-identity: closing doctor_report on Ctrl+[ must not clear sibling/parent audit_report"
        );

        let mut expected_after = before;
        expected_after.doctor_open = false;
        expected_after.notification = None;
        expected_after.overlay_scroll = 0;
        let after = capture_snapshot(&app);
        let mut after_esc = capture_snapshot(&esc_app);
        normalize_twin_snapshot(&after, &mut after_esc);
        assert_eq!(
            after, expected_after,
            "retained-state/parent-identity: Ctrl+[ ({kind:?}) must preserve full document, history, clipboard, tabs, and parent state"
        );
        assert_eq!(after, after_esc);
    }
}

fn assert_printable_bracket_and_scroll_controls() {
    let (mut app, _dir) = seeded_doctor_fixture(
        Some(sample_unicode_report("Doctor:", 24)),
        3,
        true,
        false,
        (60, 10),
    );
    let before = capture_snapshot(&app);

    // Printable '[' (Press and Repeat) remains owned and swallowed without cancelling or scrolling (kills M2).
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let key = dispatch_decoded(&mut app, KeyCode::Char('['), KeyModifiers::NONE, kind);
        assert_eq!(key, "[");
        assert!(
            app.doctor_report.is_some(),
            "printable-key owner-preserved: printable '[' ({kind:?}) must keep doctor_report open"
        );
        assert_eq!(
            capture_snapshot(&app),
            before,
            "printable-key owner-preserved: printable '[' ({kind:?}) must not mutate doctor_report, overlay_scroll, or document state"
        );
    }

    // Existing overlay scroll controls remain intact while doctor_report owns input.
    app.handle_key("home");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    app.handle_key("down");
    assert_eq!(app.view_offsets.overlay_scroll, 1);
    app.handle_key("j");
    assert_eq!(app.view_offsets.overlay_scroll, 2);
    app.handle_key("k");
    assert_eq!(app.view_offsets.overlay_scroll, 1);
    app.handle_key("up");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    app.handle_key("page-down");
    assert!(app.view_offsets.overlay_scroll > 0);
    app.handle_key("page-up");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    app.handle_key("end");
    let bottom = app.view_offsets.overlay_scroll;
    assert!(bottom > 0);
    app.handle_key("ctrl+home");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    app.handle_key("ctrl+end");
    assert_eq!(app.view_offsets.overlay_scroll, bottom);

    // Close with Ctrl+[, then verify existing Esc, Ctrl+G, and Ctrl+C cancellation controls still work.
    dispatch_decoded(
        &mut app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert!(app.doctor_report.is_none());
    assert_eq!(app.notification, None);
    assert_eq!(app.view_offsets.overlay_scroll, 0);

    for (code, modifiers, expected_key) in [
        (KeyCode::Esc, KeyModifiers::NONE, "esc"),
        (KeyCode::Char('g'), KeyModifiers::CONTROL, "ctrl+g"),
        (KeyCode::Char('c'), KeyModifiers::CONTROL, "ctrl+c"),
    ] {
        app.doctor_report = Some(sample_unicode_report("Doctor:", 20));
        app.notification = Some("Doctor reopened".to_owned());
        app.view_offsets.overlay_scroll = 2;
        let k = dispatch_decoded(&mut app, code, modifiers, KeyEventKind::Press);
        assert_eq!(k, expected_key);
        assert!(app.doctor_report.is_none());
        assert_eq!(app.notification, None);
        assert_eq!(app.view_offsets.overlay_scroll, 0);
    }
}

fn assert_closed_owner_modal_routing_and_stop_chord() {
    // 1. With doctor_report open over modal Insert, first Ctrl+[ closes doctor_report and keeps Mode::Insert;
    //    when doctor_report is None, try_doctor_key("ctrl+[") returns false and handle_key("ctrl+[") transitions Mode::Insert -> Mode::Normal.
    let (mut modal_app, _mdir) = seeded_doctor_fixture(
        Some(sample_unicode_report("Doctor:", 16)),
        2,
        true,
        false,
        (60, 12),
    );
    assert!(modal_app.doctor_report.is_some());
    assert_eq!(modal_app.modal_editing.mode, Mode::Insert);

    dispatch_decoded(
        &mut modal_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert!(modal_app.doctor_report.is_none());
    assert_eq!(modal_app.notification, None);
    assert_eq!(modal_app.view_offsets.overlay_scroll, 0);
    assert_eq!(
        modal_app.modal_editing.mode,
        Mode::Insert,
        "first Ctrl+[ must only close doctor_report and leave Mode::Insert"
    );

    assert!(
        !modal_app.try_doctor_key("ctrl+["),
        "closed doctor_report must return false from try_doctor_key"
    );
    dispatch_decoded(
        &mut modal_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert_eq!(
        modal_app.modal_editing.mode,
        Mode::Normal,
        "closed-owner Ctrl+[ must follow normal modal Insert -> Normal routing"
    );

    // 2. Global Ctrl+Shift+Esc stop chord precedence runs before doctor_report and keeps it open.
    let (mut stop_app, _sdir) = seeded_doctor_fixture(
        Some(sample_unicode_report("Doctor:", 16)),
        3,
        false,
        false,
        (60, 12),
    );
    stop_app.handle_key("ctrl+shift+esc");
    assert_eq!(stop_app.notification.as_deref(), Some("No agents running"));
    assert!(stop_app.doctor_report.is_some());
    assert_eq!(stop_app.view_offsets.overlay_scroll, 3);
}

fn assert_higher_priority_owners_shield_doctor() {
    // Higher-priority owners (trust_prompt, recovery_modal, conflict_modal, DirtyExit, context_menu,
    // consent_preview, intent_input_active, command_palette, save_as_destination, find_query) shield open doctor_report.
    let (mut trust_app, _tdir) = seeded_doctor_fixture(None, 2, false, false, (60, 12));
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
    assert!(trust_app.doctor_report.is_some());
    assert_eq!(trust_app.view_offsets.overlay_scroll, 2);

    let (mut rec_app, rdir) = seeded_doctor_fixture(None, 2, false, false, (60, 12));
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
    assert!(rec_app.doctor_report.is_some());
    assert_eq!(rec_app.view_offsets.overlay_scroll, 2);

    let (mut conf_app, _cfdir) = seeded_doctor_fixture(None, 2, false, false, (60, 12));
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
    assert!(conf_app.doctor_report.is_some());
    assert_eq!(conf_app.view_offsets.overlay_scroll, 2);

    let (mut exit_app, _exdir) = seeded_doctor_fixture(None, 2, false, false, (60, 12));
    exit_app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    dispatch_decoded(
        &mut exit_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert!(exit_app.doctor_report.is_some());
    assert_eq!(exit_app.view_offsets.overlay_scroll, 2);

    let (mut menu_app, _mndir) = seeded_doctor_fixture(None, 2, false, false, (60, 12));
    let saved_doctor = menu_app.doctor_report.take();
    menu_app.handle_key("shift+f10");
    assert!(menu_app.context_menu.is_some());
    menu_app.doctor_report = saved_doctor;
    menu_app.view_offsets.overlay_scroll = 2;
    dispatch_decoded(
        &mut menu_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert!(menu_app.doctor_report.is_some());
    assert_eq!(menu_app.view_offsets.overlay_scroll, 2);

    assert_prompt_owners_shield_doctor();
}

fn assert_prompt_owners_shield_doctor() {
    let (mut layered_app, _ldir) = seeded_doctor_fixture(None, 2, false, false, (60, 12));
    // Intent prompt shields Doctor
    layered_app.intent_input_active = true;
    layered_app.intent_prompt_buffer = "heading".to_owned();
    dispatch_decoded(
        &mut layered_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert!(!layered_app.intent_input_active);
    assert!(layered_app.doctor_report.is_some());
    assert_eq!(layered_app.view_offsets.overlay_scroll, 2);

    // CommandPalette shields Doctor
    layered_app.open_command_palette();
    assert!(layered_app.command_palette.is_open());
    dispatch_decoded(
        &mut layered_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert!(layered_app.doctor_report.is_some());
    assert_eq!(layered_app.view_offsets.overlay_scroll, 2);
    layered_app.command_palette.close();

    // Save As prompt shields Doctor
    layered_app.save_as_destination = Some("copy.md".to_owned());
    dispatch_decoded(
        &mut layered_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert!(layered_app.save_as_destination.is_none());
    assert!(layered_app.doctor_report.is_some());
    assert_eq!(layered_app.view_offsets.overlay_scroll, 2);

    // Find prompt shields Doctor
    layered_app.find_query = Some("alpha".to_owned());
    dispatch_decoded(
        &mut layered_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert!(layered_app.doctor_report.is_some());
    assert_eq!(layered_app.view_offsets.overlay_scroll, 2);
    layered_app.find_query = None;

    // Uncovered Doctor closes on next Ctrl+[
    dispatch_decoded(
        &mut layered_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert!(layered_app.doctor_report.is_none());
    assert_eq!(layered_app.view_offsets.overlay_scroll, 0);
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::try_doctor_key (M2: treat printable "[" as the cancellation alias; M4: cancel sibling/parent modal state or clear canonical document state when closing doctor_report).
// traceability: untraced - DRC-02 and DRC-03 (#253) closing doctor_report on Ctrl+[ preserves canonical bytes, revisions, dirty state, undo/redo history, caret, selection, scroll, clipboard, tabs, modal Mode::Insert, and sibling overlay state, ignores Release, swallows printable "[" without cancelling, preserves higher-priority owners and Ctrl+Shift+Esc precedence, and routes closed-owner Ctrl+[ to modal editing.
#[test]
fn drc_02_state_and_controls() {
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

    assert_state_and_parent_identity_preserved();
    assert_printable_bracket_and_scroll_controls();
    assert_closed_owner_modal_routing_and_stop_chord();
    assert_higher_priority_owners_shield_doctor();
}
