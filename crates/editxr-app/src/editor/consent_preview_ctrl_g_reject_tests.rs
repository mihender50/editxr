//! R1080-253-CPCG-01..03: While the visual consent preview modal
//! (`consent_preview.is_some()`) owns input, decoded `Ctrl+G` (Press and Repeat)
//! rejects the transformation identically to `Esc`/`Ctrl+C`, clearing
//! `consent_preview` and `consent_flush_overflowed` and setting the rejection
//! notification `"Transformation rejected by user; no changes committed"`, while
//! leaving document bytes, revision, dirty state, caret, selection, and
//! undo/redo history unchanged (including overflowed state), and preserving
//! printable `"g"`, higher-priority owner (`ExitPhase::DirtyExit`) shielding,
//! and closed-preview `Ctrl+G` Insert Image routing.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{CoreOutcome, DirtyExit, ExitPhase};
use editxr_document::History;
use editxr_ipc::AuditCategory;
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::EditorApp;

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
        approval_actions: app
            .audit_manager
            .get_records(AuditCategory::ApprovalDecision)
            .iter()
            .map(|r| r.action.clone())
            .collect(),
    }
}

// mutant: crates/editxr-app/src/editor.rs::handle_consent_preview_key (M1 omitting "ctrl+g" from the reject match arm fails twin rejection assertions).
// traceability: untraced - R1080-253-CPCG-01 (#253) decoded Ctrl+G (Press and Repeat) rejects an open consent preview identically to Esc and Ctrl+C while Release decodes to None.
#[test]
fn r1080_253_cpcg_01_ctrl_g_rejects_consent_preview_like_esc_and_ctrl_c() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None,
        "terminal decoder must ignore KeyEventKind::Release for Ctrl+G"
    );

    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");
    let ctrl_c = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+c",
    );

    for (kind, viewport) in [
        (KeyEventKind::Press, (60u16, 12u16)),
        (KeyEventKind::Repeat, (24u16, 8u16)),
    ] {
        let ctrl_g = decoded_key(KeyCode::Char('g'), KeyModifiers::CONTROL, kind, "ctrl+g");
        let initial = "- Item café e\u{301} 漢字 🚀: 10\n- Item B: 20\n";
        let (mut primary_app, _dir_primary) = create_test_app(initial);
        let (mut escape_twin, _dir_escape) = create_test_app(initial);
        let (mut abort_twin, _dir_abort) = create_test_app(initial);

        for app in [&mut primary_app, &mut escape_twin, &mut abort_twin] {
            let _ = app.render_frame(viewport.0, viewport.1);
            app.submit_intent_prompt("convert to table".to_owned());
            assert!(
                app.consent_preview.is_some(),
                "precondition: consent_preview must be staged"
            );
        }

        primary_app.handle_key(&ctrl_g);
        escape_twin.handle_key(&esc_key);
        abort_twin.handle_key(&ctrl_c);

        assert!(
            primary_app.consent_preview.is_none(),
            "decoded ctrl+g ({kind:?}) must close consent_preview"
        );
        assert!(!primary_app.consent_flush_overflowed);
        assert_eq!(
            primary_app.notification.as_deref(),
            Some("Transformation rejected by user; no changes committed"),
            "decoded ctrl+g ({kind:?}) must set rejection notification"
        );
        assert_eq!(
            snapshot(&primary_app),
            snapshot(&escape_twin),
            "decoded ctrl+g ({kind:?}) state must match Esc twin"
        );
        assert_eq!(
            snapshot(&primary_app),
            snapshot(&abort_twin),
            "decoded ctrl+g ({kind:?}) state must match Ctrl+C twin"
        );
    }
}

// mutant: crates/editxr-app/src/editor.rs::handle_consent_preview_key (M1 omitting "ctrl+g" or M2 routing "ctrl+g" to commit_consent_preview fails no-commit, overflow-reject, and document/history preservation assertions).
// traceability: untraced - R1080-253-CPCG-02 (#253) rejecting via Ctrl+G preserves dirty Unicode bytes, revision, caret, selection, and history (including when consent_flush_overflowed is true) while retaining y approval control.
#[test]
fn r1080_253_cpcg_02_ctrl_g_rejects_overflowed_and_preserves_dirty_history_caret_and_selection() {
    let initial = "- first café 界: 10\n- second e\u{301} 🚀: 20\n";

    // 1. Normal consent_preview on dirty Unicode buffer + history: Ctrl+G Press rejects cleanly.
    let (mut app, _dir1) = create_test_app(initial);
    seed_dirty_unicode_state(&mut app);
    app.submit_intent_prompt("convert to table".to_owned());
    let before = snapshot(&app);
    assert!(before.consent_open && !before.consent_overflowed && before.dirty);

    let ctrl_g_press = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
    );
    app.handle_key(&ctrl_g_press);

    let after = snapshot(&app);
    assert!(
        !after.consent_open,
        "Ctrl+G Press must close consent_preview"
    );
    assert!(!after.consent_overflowed);
    assert_eq!(
        after.notification.as_deref(),
        Some("Transformation rejected by user; no changes committed")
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

    // 2. Overflowed consent_preview: `y` cannot commit, whereas Ctrl+G Repeat still rejects cleanly.
    let (mut overflow_app, _dir2) = create_test_app(initial);
    seed_dirty_unicode_state(&mut overflow_app);
    overflow_app.submit_intent_prompt("convert to table".to_owned());
    overflow_app.consent_flush_overflowed = true;
    let overflow_before = snapshot(&overflow_app);
    assert!(overflow_before.consent_open && overflow_before.consent_overflowed);

    overflow_app.handle_key("y");
    assert!(
        overflow_app.consent_preview.is_some(),
        "control: overflowed consent_preview blocks y commit"
    );

    let ctrl_g_repeat = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Repeat,
        "ctrl+g",
    );
    overflow_app.handle_key(&ctrl_g_repeat);
    let overflow_after = snapshot(&overflow_app);
    assert!(
        !overflow_after.consent_open,
        "Ctrl+G Repeat must still reject an overflowed consent_preview"
    );
    assert!(
        !overflow_after.consent_overflowed,
        "rejecting overflowed consent_preview must clear consent_flush_overflowed"
    );
    assert_eq!(
        overflow_after.notification.as_deref(),
        Some("Transformation rejected by user; no changes committed")
    );
    assert_eq!(overflow_after.bytes, overflow_before.bytes);
    assert_eq!(overflow_after.revision, overflow_before.revision);
    assert_eq!(overflow_after.history, overflow_before.history);

    // 3. Positive control: non-overflowed `y` still commits transformation to the reducer.
    let (mut commit_app, _dir3) = create_test_app("- Item A: 10\n- Item B: 20\n");
    commit_app.submit_intent_prompt("convert to table".to_owned());
    commit_app.handle_key("y");
    assert!(commit_app.consent_preview.is_none());
    assert!(matches!(
        commit_app.editor_state().last_outcome,
        Some(CoreOutcome::Committed(_))
    ));
}

// mutant: crates/editxr-app/src/editor.rs::handle_consent_preview_key (M3 rejecting on printable "g", or M1 omitting "ctrl+g" after higher-priority DirtyExit clears, fails this test).
// traceability: untraced - R1080-253-CPCG-03 (#253) printable g remains a non-rejecting no-op, higher-priority DirtyExit shields consent_preview, and closed-preview Ctrl+G preserves Insert Image routing.
#[test]
fn r1080_253_cpcg_03_printable_g_noop_dirty_exit_shield_and_closed_route_preserved() {
    let plain_g_press = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "g",
    );
    let plain_g_repeat = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
        "g",
    );
    let ctrl_g = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
    );

    // 1. Printable "g" while consent_preview owns input is a non-rejecting no-op.
    let (mut app, _dir1) = create_test_app("- Item A: 10\n- Item B: 20\n");
    seed_dirty_unicode_state(&mut app);
    app.submit_intent_prompt("convert to table".to_owned());
    let before_g = snapshot(&app);

    app.handle_key(&plain_g_press);
    app.handle_key(&plain_g_repeat);
    assert!(
        app.consent_preview.is_some(),
        "printable g (Press and Repeat) must keep consent_preview open"
    );
    assert_eq!(snapshot(&app), before_g);

    // 2. Higher-priority ExitPhase::DirtyExit shields an open consent_preview on Ctrl+G.
    app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    let shielded_bytes = app.document_bytes();
    let shielded_rev = app.editor_state.document.revision();
    app.handle_key(&ctrl_g);
    assert!(
        app.consent_preview.is_some(),
        "higher-priority ExitPhase::DirtyExit must shield underlying consent_preview on Ctrl+G"
    );
    assert_ne!(
        app.notification.as_deref(),
        Some("Transformation rejected by user; no changes committed"),
        "shielded Ctrl+G must not trigger reject_consent_preview"
    );
    assert_eq!(app.document_bytes(), shielded_bytes);
    assert_eq!(app.editor_state.document.revision(), shielded_rev);

    // Clear DirtyExit so consent_preview regains ownership, then verify Ctrl+G now rejects it.
    app.exit_phase = ExitPhase::Editing;
    app.handle_key(&ctrl_g);
    assert!(
        app.consent_preview.is_none(),
        "uncovered consent_preview must reject on subsequent Ctrl+G"
    );
    assert_eq!(
        app.notification.as_deref(),
        Some("Transformation rejected by user; no changes committed")
    );

    // 3. Closed consent_preview preserves ordinary Ctrl+G Insert Image routing.
    let (mut closed_cg, _dir2) = create_test_app("hello\n");
    let (mut closed_ref, _dir3) = create_test_app("hello\n");
    assert!(closed_cg.consent_preview.is_none());
    closed_cg.handle_key(&ctrl_g);
    closed_ref.handle_key("ctrl+shift+i");
    assert!(closed_cg.consent_preview.is_none());
    assert_eq!(closed_cg.document_bytes(), closed_ref.document_bytes());
    assert!(
        String::from_utf8_lossy(&closed_cg.document_bytes()).contains("![image]("),
        "closed-preview Ctrl+G must preserve Insert Image routing"
    );
    assert_eq!(
        closed_cg.editor_state.document.revision(),
        closed_ref.editor_state.document.revision()
    );
}
