//! VBR-01..03 (`r1139-253-consent-preview-ctrl-bracket-reject`): While the visual
//! transformation consent preview (`consent_preview.is_some()`) owns input, decoded
//! `Ctrl+[` (`Press` and `Repeat`) rejects the preview identically to
//! `Esc`/`n`/`N`/`Ctrl+C`/`Ctrl+G`, clearing `consent_preview` and
//! `consent_flush_overflowed` and setting
//! `"Transformation rejected by user; no changes committed"` without committing
//! or mutating dirty Unicode document state, history, caret, selection, or scroll,
//! while preserving printable `"["`, `y` approval/overflow guards, DirtyExit/trust/recovery
//! shielding, and closed-preview modal `Ctrl+[` and Intent-prompt routing.

use std::path::PathBuf;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{CoreOutcome, DirtyExit, ExitPhase, RecoveryDiskMatch, RecoveryModal};
use editxr_core::WorkspaceTrust;
use editxr_document::{BufferRevision, History};
use editxr_ipc::AuditCategory;
use editxr_terminal::decode_event;

use super::modal_editing::Mode;
use super::tests::create_test_app;
use super::EditorApp;
use crate::cli::OpenOptions;
use crate::config_loader::ConfigEnv;

const REJECTED_MSG: &str = "Transformation rejected by user; no changes committed";

fn decoded_key(
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
    expected: &str,
) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    let Some(InputEvent::Key(name)) = decode_event(&event) else {
        panic!(
            "expected decode_event to produce InputEvent::Key({expected:?}) for {code:?} {modifiers:?} {kind:?}"
        );
    };
    assert_eq!(name, expected);
    name
}

fn enable_modal(app: &mut EditorApp) {
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    app.handle_key("enter");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
}

fn seed_dirty_unicode_state(app: &mut EditorApp) {
    let _ = app.render_frame(60, 12);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    assert!(
        app.editor_state.document.history().can_undo(),
        "precondition: undo history should be non-empty"
    );
    assert!(
        app.editor_state.document.history().can_redo(),
        "precondition: redo history should be non-empty"
    );
    assert_ne!(
        app.editor_state.document.revision(),
        app.editor_state.document.saved_revision(),
        "precondition: document should be dirty"
    );
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.scroll_offset = 1;
    let _ = app.render_frame(60, 12);
}

#[derive(Debug, PartialEq, Eq)]
struct ConsentSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    dirty: bool,
    caret: (usize, usize),
    byte_offset: usize,
    selection: (Option<usize>, Option<usize>),
    doc_scroll: usize,
    hscroll: usize,
    history: History,
    notification: Option<String>,
    consent_open: bool,
    consent_overflowed: bool,
    modal_mode: Mode,
    approval_actions: Vec<String>,
}

fn snapshot(app: &EditorApp) -> ConsentSnapshot {
    let revision = app.editor_state.document.revision().get();
    let saved_revision = app.editor_state.document.saved_revision().get();
    ConsentSnapshot {
        bytes: app.document_bytes(),
        revision,
        saved_revision,
        dirty: revision != saved_revision,
        caret: (app.cursor_row, app.cursor_col),
        byte_offset: app.current_byte_offset(),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        doc_scroll: app.scroll_offset,
        hscroll: app.view_offsets.hscroll,
        history: app.editor_state.document.history().clone(),
        notification: app.notification.clone(),
        consent_open: app.consent_preview.is_some(),
        consent_overflowed: app.consent_flush_overflowed,
        modal_mode: app.modal_editing.mode,
        approval_actions: app
            .audit_manager
            .get_records(AuditCategory::ApprovalDecision)
            .iter()
            .map(|r| r.action.clone())
            .collect(),
    }
}

fn assert_rejection_parity(
    before: &ConsentSnapshot,
    after: &ConsentSnapshot,
    oracle: &ConsentSnapshot,
) {
    assert!(!after.consent_open, "Ctrl+[ must close consent_preview");
    assert!(
        !after.consent_overflowed,
        "Ctrl+[ rejection must clear consent_flush_overflowed"
    );
    assert_eq!(after.notification.as_deref(), Some(REJECTED_MSG));
    assert_eq!(after.approval_actions, oracle.approval_actions);
    assert!(
        !after.approval_actions.is_empty()
            && after
                .approval_actions
                .iter()
                .all(|a| a.to_ascii_lowercase().contains("reject")),
        "Ctrl+[ rejection must record explicit denial/rejection, got {:?}",
        after.approval_actions
    );
    assert_eq!(after.bytes, before.bytes);
    assert_eq!(after.revision, before.revision);
    assert_eq!(after.saved_revision, before.saved_revision);
    assert!(after.dirty);
    assert_eq!(after.caret, before.caret);
    assert_eq!(after.byte_offset, before.byte_offset);
    assert_eq!(after.selection, before.selection);
    assert_eq!(after.doc_scroll, before.doc_scroll);
    assert_eq!(after.hscroll, before.hscroll);
    assert_eq!(after.history, before.history);
    assert_eq!(after, oracle);
}

fn assert_higher_priority_shields_preserve_open_preview(app: &mut EditorApp, ctrl_bracket: &str) {
    let shielded_bytes = app.document_bytes();
    let shielded_rev = app.editor_state.document.revision();

    app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    app.handle_key(ctrl_bracket);
    assert!(
        app.consent_preview.is_some(),
        "ExitPhase::DirtyExit must shield underlying consent_preview on Ctrl+["
    );
    assert_ne!(app.notification.as_deref(), Some(REJECTED_MSG));
    assert_eq!(app.document_bytes(), shielded_bytes);
    assert_eq!(app.editor_state.document.revision(), shielded_rev);
    app.exit_phase = ExitPhase::Editing;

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
    app.handle_key(ctrl_bracket);
    assert!(
        app.consent_preview.is_some(),
        "active WorkspaceTrust prompt must shield underlying consent_preview on Ctrl+["
    );
    assert_ne!(app.notification.as_deref(), Some(REJECTED_MSG));
    app.trust_prompt = None;

    app.editor_state.recovery_modal = Some(RecoveryModal {
        canonical_path: PathBuf::from("/tmp/recovery.md"),
        recovered_revision: BufferRevision::INITIAL,
        disk_status: RecoveryDiskMatch::DiskUnchanged,
        record_path: PathBuf::from("/tmp/recovery.json"),
        recovered_content: "recovered\n".to_owned(),
        disk_content: None,
    });
    app.handle_key(ctrl_bracket);
    assert!(
        app.consent_preview.is_some(),
        "active RecoveryModal must shield underlying consent_preview on Ctrl+["
    );
    assert_ne!(app.notification.as_deref(), Some(REJECTED_MSG));
    app.editor_state.recovery_modal = None;
}

// mutant: crates/editxr-app/src/editor.rs::handle_consent_preview_key (M1 removing "ctrl+[" from the reject match arm fails dismissal and Esc/Ctrl+C/Ctrl+G rejection parity assertions).
// traceability: untraced - VBR-01 (#253) decoded Ctrl+[ (Press and Repeat) rejects an open consent preview identically to Esc, n, N, Ctrl+C, and Ctrl+G while Release decodes to None.
#[test]
fn vbr_01_alias_matches_existing_cancel() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('['),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None,
        "terminal decoder must ignore KeyEventKind::Release for Ctrl+["
    );

    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");
    let abort_key = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+c",
    );
    let bell_key = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
    );

    for (kind, viewport) in [
        (KeyEventKind::Press, (60u16, 12u16)),
        (KeyEventKind::Repeat, (24u16, 8u16)),
    ] {
        let ctrl_bracket = decoded_key(KeyCode::Char('['), KeyModifiers::CONTROL, kind, "ctrl+[");
        let initial = "- Item café e\u{301} 漢字 🚀: 10\n- Item B: 20\n";
        let (mut primary_app, _dir_primary) = create_test_app(initial);
        let (mut escape_twin, _dir_escape) = create_test_app(initial);
        let (mut abort_twin, _dir_abort) = create_test_app(initial);
        let (mut bell_twin, _dir_bell) = create_test_app(initial);

        for app in [
            &mut primary_app,
            &mut escape_twin,
            &mut abort_twin,
            &mut bell_twin,
        ] {
            seed_dirty_unicode_state(app);
            let _ = app.render_frame(viewport.0, viewport.1);
            app.submit_intent_prompt("convert to table".to_owned());
            assert!(
                app.consent_preview.is_some(),
                "precondition: consent_preview must be staged"
            );
        }

        primary_app.handle_key(&ctrl_bracket);
        escape_twin.handle_key(&esc_key);
        abort_twin.handle_key(&abort_key);
        bell_twin.handle_key(&bell_key);

        assert!(
            primary_app.consent_preview.is_none(),
            "decoded ctrl+[ ({kind:?}) must dismiss consent_preview"
        );
        assert!(!primary_app.consent_flush_overflowed);
        assert_eq!(primary_app.notification.as_deref(), Some(REJECTED_MSG));
        assert_eq!(snapshot(&primary_app), snapshot(&escape_twin));
        assert_eq!(snapshot(&primary_app), snapshot(&abort_twin));
        assert_eq!(snapshot(&primary_app), snapshot(&bell_twin));
    }
}

// mutant: crates/editxr-app/src/editor.rs::handle_consent_preview_key (M2 calling commit_consent_preview on "ctrl+[" fails explicit denial, no-grant/no-commit, overflow-reject, and document/history state parity assertions).
// traceability: untraced - VBR-02 (#253) rejecting via Ctrl+[ (normal and consent_flush_overflowed) preserves dirty Unicode bytes, revision, saved/dirty state, full undo/redo history, caret, selection, scroll, and no-grant audit state with complete Esc parity.
#[test]
fn vbr_02_no_grant_and_state_parity() {
    let initial = "- first café 界: 10\n- second e\u{301} 🚀: 20\n";
    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");

    let (mut app, _dir1) = create_test_app(initial);
    let (mut esc_oracle, _dir_esc1) = create_test_app(initial);
    for a in [&mut app, &mut esc_oracle] {
        seed_dirty_unicode_state(a);
        a.submit_intent_prompt("convert to table".to_owned());
    }
    let before = snapshot(&app);
    assert!(before.consent_open && !before.consent_overflowed && before.dirty);

    let ctrl_bracket_press = decoded_key(
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+[",
    );
    app.handle_key(&ctrl_bracket_press);
    esc_oracle.handle_key(&esc_key);
    assert_rejection_parity(&before, &snapshot(&app), &snapshot(&esc_oracle));

    let (mut overflow_app, _dir2) = create_test_app(initial);
    let (mut overflow_esc, _dir_esc2) = create_test_app(initial);
    for a in [&mut overflow_app, &mut overflow_esc] {
        seed_dirty_unicode_state(a);
        a.submit_intent_prompt("convert to table".to_owned());
        a.consent_flush_overflowed = true;
    }
    let overflow_before = snapshot(&overflow_app);
    assert!(overflow_before.consent_open && overflow_before.consent_overflowed);

    let ctrl_bracket_repeat = decoded_key(
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Repeat,
        "ctrl+[",
    );
    overflow_app.handle_key(&ctrl_bracket_repeat);
    overflow_esc.handle_key(&esc_key);
    assert_rejection_parity(
        &overflow_before,
        &snapshot(&overflow_app),
        &snapshot(&overflow_esc),
    );
}

// mutant: crates/editxr-app/src/editor.rs::handle_consent_preview_key (M3 rejecting on printable "[" fails the printable-key preservation assertion while consent_preview owns input).
// traceability: untraced - VBR-03 (#253) printable [ remains a non-rejecting no-op, y approves non-overflowed and is refused on overflowed previews, DirtyExit/trust/recovery shield an open preview, and closed-preview Ctrl+[ preserves modal Ctrl+[ and Intent-prompt ownership.
#[test]
fn vbr_03_controls_and_owner_precedence() {
    let plain_bracket_press = decoded_key(
        KeyCode::Char('['),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "[",
    );
    let plain_bracket_repeat = decoded_key(
        KeyCode::Char('['),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
        "[",
    );
    let ctrl_bracket = decoded_key(
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+[",
    );

    let (mut app, _dir1) = create_test_app("- Item café: 10\n- Item 漢字: 20\n");
    seed_dirty_unicode_state(&mut app);
    app.submit_intent_prompt("convert to table".to_owned());
    let before_bracket = snapshot(&app);

    app.handle_key(&plain_bracket_press);
    app.handle_key(&plain_bracket_repeat);
    assert!(
        app.consent_preview.is_some(),
        "printable [ (Press and Repeat) must keep consent_preview open"
    );
    assert_eq!(snapshot(&app), before_bracket);

    app.consent_flush_overflowed = true;
    app.handle_key("y");
    assert!(
        app.consent_preview.is_some(),
        "overflowed consent_preview must refuse y commit"
    );
    app.consent_flush_overflowed = false;

    let (mut commit_app, _dir_commit) = create_test_app("- Item A: 10\n- Item B: 20\n");
    commit_app.submit_intent_prompt("convert to table".to_owned());
    commit_app.handle_key("y");
    assert!(commit_app.consent_preview.is_none());
    assert!(matches!(
        commit_app.editor_state().last_outcome,
        Some(CoreOutcome::Committed(_))
    ));

    assert_higher_priority_shields_preserve_open_preview(&mut app, &ctrl_bracket);

    app.handle_key(&ctrl_bracket);
    assert!(
        app.consent_preview.is_none(),
        "uncovered consent_preview must reject on subsequent Ctrl+["
    );
    assert_eq!(app.notification.as_deref(), Some(REJECTED_MSG));

    let (mut modal_app, _dir_modal) = create_test_app("alpha beta\n");
    enable_modal(&mut modal_app);
    modal_app.handle_key("i");
    assert_eq!(modal_app.modal_editing.mode, Mode::Insert);
    modal_app.handle_key("ctrl+i");
    assert!(modal_app.intent_input_active);
    modal_app.handle_key(&ctrl_bracket);
    assert!(
        !modal_app.intent_input_active,
        "open Intent prompt must cancel on Ctrl+[ when consent_preview is closed"
    );
    assert_eq!(modal_app.modal_editing.mode, Mode::Insert);

    modal_app.handle_key("esc");
    assert!(!modal_app.intent_input_active);
    modal_app.handle_key(&ctrl_bracket);
    assert_eq!(modal_app.modal_editing.mode, Mode::Normal);
}
