//! IBC-01..03 (`r1164-253-intent-prompt-ctrl-bracket-cancel`, issue #253):
//! While the Intent input prompt (`intent_input_active`) owns input, decoded
//! `Ctrl+[` (`Press` and `Repeat`) cancels it identically to `Esc`:
//! `intent_input_active` becomes `false`, `intent_prompt_buffer` clears, and
//! `notification` becomes `None`, with no intent evaluation, submit, or
//! `consent_preview` staging, while preserving canonical document bytes,
//! revisions, dirty state, undo/redo history, caret, selection, secondary
//! cursors, scroll offsets, viewport, clipboard, tabs, disk state, underlying
//! modal editing mode (`Mode::Insert` remains `Mode::Insert` for that event),
//! printable `'['` text entry, closed-owner modal `Insert -> Normal` routing,
//! and higher-priority input owners.

use std::path::{Path, PathBuf};

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use editxr_core::command::{InputEvent, MouseInput};
use editxr_core::state::{
    ConflictModal, CoreOutcome, DirtyExit, DiskIdentity, DocumentKey, ExitPhase, PathKey,
    RecoveryDiskMatch, RecoveryModal,
};
use editxr_document::{BufferRevision, History};
use editxr_terminal::decode_event;

use super::modal_editing::Mode;
use super::multi_cursor::SecondaryCursor;
use super::tests::create_test_app;
use super::{loop_step, EditorApp, Frame, Screen};
use crate::cli::OpenOptions;
use crate::config_loader::ConfigEnv;
use crate::testutil::ScratchDir;

const SEEDED_DOC: &str = "hello world e\u{301}cole 漢字\nsecond line café 界\nthird line 🚀\n";
const SEEDED_CLIPBOARD: &str = "keep-seeded-clipboard-café-漢字";

#[derive(Debug, Clone, PartialEq, Eq)]
struct IntentCancelSnapshot {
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
    intent_input_active: bool,
    intent_prompt_buffer: String,
    has_consent_preview: bool,
    disk_bytes: Vec<u8>,
    save_in_flight: usize,
    parked_save_count: usize,
}

fn capture_snapshot(app: &EditorApp) -> IntentCancelSnapshot {
    let session_path = app.session.path();
    IntentCancelSnapshot {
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
        intent_input_active: app.intent_input_active,
        intent_prompt_buffer: app.intent_prompt_buffer.clone(),
        has_consent_preview: app.consent_preview.is_some(),
        disk_bytes: std::fs::read(session_path).expect("fixture session file readable"),
        save_in_flight: app.save_worker.in_flight(),
        parked_save_count: usize::from(app.parked_save.is_some()),
    }
}

fn normalize_twin_snapshot(reference: &IntentCancelSnapshot, twin: &mut IntentCancelSnapshot) {
    twin.resolved_path.clone_from(&reference.resolved_path);
    twin.file_identity = reference.file_identity;
    twin.disk_identity = reference.disk_identity;
    twin.document_key = reference.document_key;
    twin.path_key.clone_from(&reference.path_key);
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

fn type_into_intent(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        if ch == ' ' {
            app.handle_key("space");
        } else {
            let ev = Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
            let _ = send_via_loop_step(app, &ev, (80, 24));
        }
    }
}

fn seeded_intent_fixture(
    prompt_text: &str,
    in_modal_insert: bool,
    with_parked_tab: bool,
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
    app.selection_anchor_col = Some(5);
    assert!(app.add_secondary_cursor_at(1, 1));
    app.scroll_offset = 1;
    app.viewport = (80, 24);
    app.clipboard.set_internal_buffer(SEEDED_CLIPBOARD);
    let _ = app.render_frame(80, 24);

    let open_key = dispatch_decoded(
        &mut app,
        KeyCode::Char('i'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert_eq!(open_key, "ctrl+i");
    assert!(app.intent_input_active);
    assert_eq!(app.notification.as_deref(), Some("Intent prompt: █"));
    if !prompt_text.is_empty() {
        type_into_intent(&mut app, prompt_text);
        assert_eq!(app.intent_prompt_buffer, prompt_text);
        assert_eq!(
            app.notification.as_deref(),
            Some(format!("Intent prompt: {prompt_text}█").as_str())
        );
    }
    (app, dir)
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
            InputEvent::Key("ctrl+[".to_owned()),
            "{label}"
        );
        assert_eq!(
            send_via_loop_step(esc_twin, &esc_ev, (80, 24)),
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
    prompt_text: &str,
    in_modal_insert: bool,
    kind: KeyEventKind,
    use_loop_step: bool,
) {
    let (mut alias_app, _adir) = seeded_intent_fixture(prompt_text, in_modal_insert, false);
    let (mut esc_twin, _edir) = seeded_intent_fixture(prompt_text, in_modal_insert, false);

    let before = capture_snapshot(&alias_app);
    assert!(before.dirty && before.intent_input_active, "{label}");
    assert!(
        before.history.can_undo() && before.history.can_redo(),
        "{label}"
    );

    dispatch_cancel_pair(&mut alias_app, &mut esc_twin, kind, use_loop_step, label);

    assert!(
        !alias_app.intent_input_active,
        "{label}: expected intent_input_active cancellation to false (Esc-parity) after ctrl+["
    );
    assert_eq!(
        alias_app.intent_input_active, esc_twin.intent_input_active,
        "{label}: expected Esc parity on intent_input_active"
    );
    assert!(
        alias_app.intent_prompt_buffer.is_empty(),
        "{label}: expected intent_prompt_buffer to clear after ctrl+["
    );
    assert_eq!(
        alias_app.notification, None,
        "{label}: expected notification to become None after ctrl+["
    );
    assert!(
        alias_app.consent_preview.is_none(),
        "{label}: cancel must never stage consent_preview"
    );

    let mut expected_after = before;
    expected_after.intent_input_active = false;
    expected_after.intent_prompt_buffer.clear();
    expected_after.notification = None;
    let after_alias = capture_snapshot(&alias_app);
    let mut after_esc = capture_snapshot(&esc_twin);
    normalize_twin_snapshot(&after_alias, &mut after_esc);
    assert_eq!(
        after_alias, expected_after,
        "{label}: only intent_input_active, intent_prompt_buffer, and notification may change"
    );
    assert_eq!(
        after_alias, after_esc,
        "{label}: full state after ctrl+[ must match Esc twin"
    );
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::handle_intent_input_key (M1: remove "ctrl+[" from the real cancel arm; M3: consume "ctrl+[" but keep the Intent prompt active).
// traceability: untraced - IBC-01 (#253) while intent_input_active owns input, decoded Ctrl+[ (Press and Repeat) cancels it identically to Esc (intent_input_active = false, intent_prompt_buffer cleared, notification = None) with no evaluation, submit, or consent preview.
#[test]
fn ibc_01_alias_matches_escape() {
    for (label, prompt_text, in_modal_insert, kind, use_loop) in [
        ("empty press direct", "", false, KeyEventKind::Press, false),
        (
            "ascii repeat direct",
            "make heading",
            false,
            KeyEventKind::Repeat,
            false,
        ),
        (
            "unicode press direct",
            "réécrire e\u{301} 👩\u{200d}💻 日本語",
            true,
            KeyEventKind::Press,
            false,
        ),
        (
            "unicode repeat direct",
            "réécrire e\u{301} 👩\u{200d}💻 日本語",
            true,
            KeyEventKind::Repeat,
            false,
        ),
        ("empty press loop", "", true, KeyEventKind::Press, true),
        (
            "actionable repeat loop",
            "make heading",
            true,
            KeyEventKind::Repeat,
            true,
        ),
    ] {
        assert_bracket_matches_esc_twin(label, prompt_text, in_modal_insert, kind, use_loop);
    }
}

fn assert_no_submit_and_exact_state_preserved() {
    // Positive control: Enter on "make heading" stages consent_preview via submit_intent_prompt.
    let (mut enter_ctrl, _dctrl) = seeded_intent_fixture("make heading", false, false);
    dispatch_decoded(
        &mut enter_ctrl,
        KeyCode::Enter,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert!(
        enter_ctrl.consent_preview.is_some(),
        "control: Enter on 'make heading' must invoke submit_intent_prompt and stage consent_preview"
    );

    // Candidate: Ctrl+[ (Press and Repeat) on actionable, unmapped, Unicode, and empty prompts never evaluates or submits (kills M2).
    for (prompt_text, kind) in [
        ("make heading", KeyEventKind::Press),
        ("make heading", KeyEventKind::Repeat),
        ("unmapped zzz", KeyEventKind::Press),
        ("heading 👩\u{200d}💻 日本語", KeyEventKind::Repeat),
        ("", KeyEventKind::Press),
    ] {
        let (mut app, _dir) = seeded_intent_fixture(prompt_text, true, true);
        let (mut esc_app, _edir) = seeded_intent_fixture(prompt_text, true, true);

        let before = capture_snapshot(&app);
        dispatch_decoded(&mut app, KeyCode::Char('['), KeyModifiers::CONTROL, kind);
        dispatch_decoded(&mut esc_app, KeyCode::Esc, KeyModifiers::NONE, kind);

        assert!(
            app.consent_preview.is_none(),
            "no-command/no-write/no-submit: Ctrl+[ ({kind:?}) on {prompt_text:?} must never stage consent_preview"
        );
        assert!(
            !app.intent_input_active,
            "no-command/no-write/no-submit: Ctrl+[ ({kind:?}) must set intent_input_active to false"
        );
        assert!(
            app.intent_prompt_buffer.is_empty(),
            "no-command/no-write/no-submit: Ctrl+[ ({kind:?}) must clear intent_prompt_buffer"
        );
        assert_eq!(
            app.notification, None,
            "no-command/no-write/no-submit: Ctrl+[ ({kind:?}) must clear notification to None"
        );
        assert_eq!(
            app.modal_editing.mode,
            Mode::Insert,
            "cancelling Intent prompt over modal Insert must leave Mode::Insert for that event"
        );

        let mut expected_after = before;
        expected_after.intent_input_active = false;
        expected_after.intent_prompt_buffer.clear();
        expected_after.notification = None;
        let after = capture_snapshot(&app);
        let mut after_esc = capture_snapshot(&esc_app);
        normalize_twin_snapshot(&after, &mut after_esc);
        assert_eq!(after, expected_after);
        assert_eq!(after, after_esc);
    }
}

fn assert_printable_bracket_and_edit_controls() {
    let (mut app, _dir) = seeded_intent_fixture("draft-", false, false);
    let before = capture_snapshot(&app);

    // Printable '[' (Press and Repeat) appends to intent_prompt_buffer without cancelling (kills M4).
    let mut expected = "draft-".to_owned();
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let key = dispatch_decoded(&mut app, KeyCode::Char('['), KeyModifiers::NONE, kind);
        assert_eq!(key, "[");
        expected.push('[');
        assert!(
            app.intent_input_active,
            "printable '[' ({kind:?}) must keep Intent prompt active without cancelling"
        );
        assert_eq!(
            app.intent_prompt_buffer, expected,
            "printable '[' ({kind:?}) must append to intent_prompt_buffer"
        );
        assert_eq!(
            app.notification.as_deref(),
            Some(format!("Intent prompt: {expected}█").as_str())
        );
    }

    // Backspace, Ctrl+H, Ctrl+W, Ctrl+U editing controls remain intact.
    dispatch_decoded(
        &mut app,
        KeyCode::Backspace,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(app.intent_prompt_buffer, "draft-[");
    dispatch_decoded(
        &mut app,
        KeyCode::Char('h'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert_eq!(app.intent_prompt_buffer, "draft-");
    type_into_intent(&mut app, " word");
    assert_eq!(app.intent_prompt_buffer, "draft- word");
    dispatch_decoded(
        &mut app,
        KeyCode::Char('w'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert_eq!(app.intent_prompt_buffer, "draft- ");
    dispatch_decoded(
        &mut app,
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert_eq!(app.intent_prompt_buffer, "");
    assert!(app.intent_input_active);

    // Cancel with Ctrl+[, then verify Ctrl+G and Ctrl+C cancellation controls remain intact.
    dispatch_decoded(
        &mut app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert!(!app.intent_input_active);
    assert!(app.intent_prompt_buffer.is_empty());
    assert_eq!(app.notification, None);

    let mut expected_after = before;
    expected_after.intent_input_active = false;
    expected_after.intent_prompt_buffer.clear();
    expected_after.notification = None;
    assert_eq!(capture_snapshot(&app), expected_after);

    for (code, expected_key) in [
        (KeyCode::Char('g'), "ctrl+g"),
        (KeyCode::Char('c'), "ctrl+c"),
    ] {
        app.handle_key("ctrl+i");
        assert!(app.intent_input_active);
        type_into_intent(&mut app, "make heading");
        let k = dispatch_decoded(&mut app, code, KeyModifiers::CONTROL, KeyEventKind::Press);
        assert_eq!(k, expected_key);
        assert!(!app.intent_input_active);
        assert!(app.intent_prompt_buffer.is_empty());
        assert_eq!(app.notification, None);
    }
}

fn assert_modal_insert_and_stop_chord_controls() {
    // 1. With Intent prompt over modal Insert, first Ctrl+[ cancels the prompt while Mode::Insert remains Insert;
    //    subsequent distinct Ctrl+[ follows normal editor routing (Mode::Insert -> Mode::Normal).
    let (mut modal_app, _mdir) = seeded_intent_fixture("make heading", true, false);
    assert!(modal_app.intent_input_active);
    assert_eq!(modal_app.modal_editing.mode, Mode::Insert);

    dispatch_decoded(
        &mut modal_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert!(!modal_app.intent_input_active);
    assert!(modal_app.intent_prompt_buffer.is_empty());
    assert_eq!(modal_app.notification, None);
    assert_eq!(
        modal_app.modal_editing.mode,
        Mode::Insert,
        "first Ctrl+[ must only cancel Intent prompt and keep Mode::Insert"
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
        "subsequent distinct Ctrl+[ with closed Intent prompt must transition Mode::Insert -> Mode::Normal"
    );

    // 2. Global Ctrl+Shift+Esc stop chord precedence runs before Intent prompt and leaves it active.
    let (mut stop_app, _sdir) = seeded_intent_fixture("keep intent buffer", false, false);
    stop_app.handle_key("ctrl+shift+esc");
    assert_eq!(stop_app.notification.as_deref(), Some("No agents running"));
    assert!(stop_app.intent_input_active);
    assert_eq!(stop_app.intent_prompt_buffer, "keep intent buffer");
}

fn assert_higher_priority_modal_shielding() {
    // Higher-priority owners (trust_prompt, recovery_modal, conflict_modal, DirtyExit, context_menu) shield open Intent prompt.
    let (mut trust_app, _tdir) = seeded_intent_fixture("trust-shield", false, false);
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
    assert!(trust_app.intent_input_active);
    assert_eq!(trust_app.intent_prompt_buffer, "trust-shield");

    let (mut rec_app, rdir) = seeded_intent_fixture("recovery-shield", false, false);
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
    assert!(rec_app.intent_input_active);
    assert_eq!(rec_app.intent_prompt_buffer, "recovery-shield");

    let (mut conf_app, _cfdir) = seeded_intent_fixture("conflict-shield", false, false);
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
    assert!(conf_app.intent_input_active);
    assert_eq!(conf_app.intent_prompt_buffer, "conflict-shield");

    let (mut exit_app, _exdir) = seeded_intent_fixture("dirty-exit-shield", false, false);
    exit_app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    dispatch_decoded(
        &mut exit_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert!(exit_app.intent_input_active);
    assert_eq!(exit_app.intent_prompt_buffer, "dirty-exit-shield");

    let (mut menu_app, _mndir) = seeded_intent_fixture("context-menu-shield", false, false);
    let right_click = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        column: 2,
        row: 0,
        modifiers: KeyModifiers::NONE,
    });
    let decoded_rc = send_via_loop_step(&mut menu_app, &right_click, (80, 24));
    assert!(matches!(
        decoded_rc,
        InputEvent::Mouse(MouseInput::RightClick { .. })
    ));
    assert!(menu_app.context_menu.is_some());
    dispatch_decoded(
        &mut menu_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert!(menu_app.intent_input_active);
    assert_eq!(menu_app.intent_prompt_buffer, "context-menu-shield");
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::handle_intent_input_key (M2: interpret "ctrl+[" as Enter/confirm instead of cancel; M4: handle printable "[" as Intent prompt cancellation).
// traceability: untraced - IBC-02 and IBC-03 (#253) Ctrl+[ never evaluates, submits, or stages a consent preview, preserves full document, history, clipboard, tabs, path, and modal state (leaving Mode::Insert for that event before a subsequent distinct Ctrl+[ transitions to Mode::Normal), ignores Release, keeps printable "[" as prompt text without cancelling, and preserves higher-priority owners.
#[test]
fn ibc_02_owner_controls_and_state() {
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
    assert_modal_insert_and_stop_chord_controls();
    assert_higher_priority_modal_shielding();
}
