//! R1080-253-DECG-01..03 (with DECG-02 Esc-parity amendment):
//! `DirtyExit::Prompt` and `DirtyExit::DiscardConfirm` cancel on decoded
//! `Ctrl+G` (`Press` and `Repeat`) identically to `Esc` (`ExitPhase::Editing`
//! via `exit::modal_choice_for_key` -> `ModalChoice::Cancel`) across fitting
//! and sub-threshold (`!overlay_fits`) viewports without losing dirty bytes,
//! undo/redo history, or recovery records, while printable `'g'` stays
//! swallowed and higher-priority `link_confirmation` shielding stays unchanged.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{DirtyExit, ExitPhase};
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::*;

#[derive(Debug, PartialEq, Eq)]
struct DirtyExitSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    caret: (usize, usize),
    byte_offset: usize,
    selection: (Option<usize>, Option<usize>),
    scroll: usize,
    undo_depth: usize,
    redo_depth: usize,
    exit_phase: ExitPhase,
    close_after_save: CloseAfterSave,
    notification: Option<String>,
    should_quit: bool,
    link_confirmation_open: bool,
    image_modal_open: bool,
}

fn snapshot(app: &EditorApp) -> DirtyExitSnapshot {
    DirtyExitSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        saved_revision: app.editor_state.document.saved_revision().get(),
        caret: (app.cursor_row, app.cursor_col),
        byte_offset: app.current_byte_offset(),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        scroll: app.scroll_offset,
        undo_depth: app.editor_state.document.history().applied().len(),
        redo_depth: app.editor_state.document.history().redoable().len(),
        exit_phase: app.exit_phase,
        close_after_save: app.close_after_save,
        notification: app.notification.clone(),
        should_quit: app.should_quit(),
        link_confirmation_open: app.link_confirmation.is_some(),
        image_modal_open: app.image_generation.modal(),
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

fn dirty_fixture(initial: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(initial);
    app.handle_key("x");
    assert!(
        !app.editor_state.document.is_clean(),
        "fixture must start dirty"
    );
    (app, dir)
}

// mutant: crates/editxr-app/src/editor.rs::handle_dirty_exit_key (M1 omit "ctrl+g" from key mapping; M2 omit "ctrl+g" from !overlay_fits guard; M3 apply DiscardRequested on "ctrl+g").
// traceability: untraced - R1080-253-DECG-01 (#253) decoded Ctrl+G (Press and Repeat) cancels DirtyExit::Prompt identically to Esc across fitting and sub-threshold (!overlay_fits) viewports; Release yields None.
#[test]
fn r1080_253_decg_01_ctrl_g_cancels_prompt_like_esc_across_fitting_and_small_viewports() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None
    );

    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");

    for (width, height) in [(80, 24), (9, 3), (10, 2), (8, 2)] {
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            let ctrl_g = decoded_key(KeyCode::Char('g'), KeyModifiers::CONTROL, kind, "ctrl+g");
            let (mut cg_app, _dir_cg) = dirty_fixture("Alpha\nBeta\n");
            let (mut esc_app, _dir_esc) = dirty_fixture("Alpha\nBeta\n");

            for app in [&mut cg_app, &mut esc_app] {
                let _ = app.render_frame(width, height);
                app.handle_key("ctrl+q");
                assert_eq!(
                    app.exit_phase,
                    ExitPhase::DirtyExit(DirtyExit::Prompt),
                    "ctrl+q must open DirtyExit::Prompt at {width}x{height}"
                );
                app.close_after_save = CloseAfterSave::Waiting;
            }

            cg_app.handle_key(&ctrl_g);
            esc_app.handle_key(&esc_key);

            assert_eq!(
                cg_app.exit_phase,
                ExitPhase::Editing,
                "Ctrl+G ({kind:?}) must cancel DirtyExit::Prompt at {width}x{height}"
            );
            assert_eq!(cg_app.close_after_save, CloseAfterSave::No);
            assert_eq!(
                cg_app.notification.as_deref(),
                Some("Quit cancelled; editing resumed")
            );
            assert!(!cg_app.should_quit());
            assert!(!cg_app.editor_state.document.is_clean());
            assert_eq!(
                snapshot(&cg_app),
                snapshot(&esc_app),
                "Ctrl+G must match Esc twin identically at {width}x{height}"
            );
        }
    }
}

// mutant: crates/editxr-app/src/editor.rs::handle_dirty_exit_key (M1 omit "ctrl+g" from key mapping; M2 omit "ctrl+g" from !overlay_fits guard; M3 apply DiscardRequested on "ctrl+g").
// traceability: untraced - R1080-253-DECG-02 (amended: Esc parity governs) (#253) decoded Ctrl+G cancels DirtyExit::DiscardConfirm identically to Esc (ExitPhase::Editing via exit.rs ModalChoice::Cancel) without discarding edits or deleting recovery records.
#[test]
fn r1080_253_decg_02_ctrl_g_cancels_discard_confirm_like_esc() {
    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");

    for (width, height) in [(80, 24), (9, 2)] {
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            let ctrl_g = decoded_key(KeyCode::Char('g'), KeyModifiers::CONTROL, kind, "ctrl+g");
            let (mut cg_app, dir_cg) = dirty_fixture("Alpha\nBeta\n");
            let (mut esc_app, dir_esc) = dirty_fixture("Alpha\nBeta\n");

            let rec_cg = dir_cg.write("recovery-cg.rec", b"unsaved-recovery");
            let rec_esc = dir_esc.write("recovery-esc.rec", b"unsaved-recovery");
            cg_app.recovery_record = Some(rec_cg.clone());
            esc_app.recovery_record = Some(rec_esc.clone());

            for app in [&mut cg_app, &mut esc_app] {
                // Enter DiscardConfirm on a fitting viewport, then apply the test viewport size.
                let _ = app.render_frame(80, 24);
                app.handle_key("ctrl+q");
                app.handle_key("d");
                assert_eq!(
                    app.exit_phase,
                    ExitPhase::DirtyExit(DirtyExit::DiscardConfirm)
                );
                let _ = app.render_frame(width, height);
            }

            let bytes_before = cg_app.document_bytes();
            let rev_before = cg_app.editor_state.document.revision();

            cg_app.handle_key(&ctrl_g);
            esc_app.handle_key(&esc_key);

            assert_eq!(
                cg_app.exit_phase,
                ExitPhase::Editing,
                "Ctrl+G ({kind:?}) must cancel DiscardConfirm like Esc -> Editing at {width}x{height}"
            );
            assert_eq!(cg_app.close_after_save, CloseAfterSave::No);
            assert_eq!(
                cg_app.notification.as_deref(),
                Some("Quit cancelled; editing resumed")
            );
            assert!(!cg_app.should_quit());
            assert_eq!(cg_app.document_bytes(), bytes_before);
            assert_eq!(cg_app.editor_state.document.revision(), rev_before);
            assert!(
                rec_cg.exists(),
                "cancelling DiscardConfirm on Ctrl+G must not delete recovery record"
            );
            assert_eq!(cg_app.recovery_record.as_ref(), Some(&rec_cg));
            assert_eq!(
                snapshot(&cg_app),
                snapshot(&esc_app),
                "DiscardConfirm Ctrl+G must match Esc twin identically at {width}x{height}"
            );
        }
    }
}

// mutant: crates/editxr-app/src/editor.rs::handle_dirty_exit_key (M1 omit "ctrl+g" from key mapping; M3 apply DiscardRequested on "ctrl+g").
// traceability: untraced - R1080-253-DECG-03 (#253) DirtyExit Ctrl+G preserves unsaved bytes/dirty/revision/caret/selection/undo-redo history, swallows printable g, and preserves link_confirmation precedence behavior.
#[test]
fn r1080_253_decg_03_preserves_dirty_state_swallows_printable_g_and_keeps_link_confirm_shield() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('g'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ))),
        None
    );

    let (mut app, _dir) = create_test_app("alpha\nbeta\n");
    let _ = app.render_frame(80, 24);
    app.handle_key("a");
    app.handle_key("b");
    app.handle_key("ctrl+z");
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(0);

    app.handle_key("ctrl+q");
    assert_eq!(app.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));

    let before_g = snapshot(&app);
    assert_ne!(before_g.revision, before_g.saved_revision);
    assert!(before_g.undo_depth > 0);
    assert!(before_g.redo_depth > 0);

    // 1. Printable "g" (Press and Repeat) stays swallowed in DirtyExit::Prompt.
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let plain_g = decoded_key(KeyCode::Char('g'), KeyModifiers::NONE, kind, "g");
        app.handle_key(&plain_g);
        assert_eq!(
            snapshot(&app),
            before_g,
            "printable g ({kind:?}) must stay swallowed in DirtyExit::Prompt"
        );
    }

    // 2. Ctrl+G cancels DirtyExit::Prompt while preserving bytes, dirty flag, revision, caret, selection, and history.
    let ctrl_g = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
    );
    app.handle_key(&ctrl_g);
    let after = snapshot(&app);
    assert_eq!(after.exit_phase, ExitPhase::Editing);
    assert_eq!(after.close_after_save, CloseAfterSave::No);
    assert_eq!(
        after.notification.as_deref(),
        Some("Quit cancelled; editing resumed")
    );
    assert!(!after.should_quit);
    assert_eq!(after.bytes, before_g.bytes);
    assert_eq!(after.revision, before_g.revision);
    assert_eq!(after.saved_revision, before_g.saved_revision);
    assert_ne!(after.revision, after.saved_revision);
    assert_eq!(after.caret, before_g.caret);
    assert_eq!(after.byte_offset, before_g.byte_offset);
    assert_eq!(after.selection, before_g.selection);
    assert_eq!(after.scroll, before_g.scroll);
    assert_eq!(after.undo_depth, before_g.undo_depth);
    assert_eq!(after.redo_depth, before_g.redo_depth);

    // Undo and redo history replay identically after dismissal.
    app.handle_key("ctrl+y");
    assert_eq!(app.document_bytes(), b"abalpha\nbeta\n");
    app.handle_key("ctrl+z");
    assert_eq!(app.document_bytes(), before_g.bytes);
    app.handle_key("ctrl+z");
    assert_eq!(app.document_bytes(), b"alpha\nbeta\n");

    // 3. Unchanged link_confirmation behavior: when link_confirmation owns input in Editing,
    //    link_confirmation handles Ctrl+G identically to Esc (cancelling Open Link without
    //    opening Insert Image or editing bytes); when DirtyExit is open,
    //    cancel_superseded_link_confirmation + Ctrl+G matches the Esc twin identically.
    let (mut lc_app, _dir_lc) = create_test_app("hello\n");
    let (mut esc_lc_app, _dir_elc) = create_test_app("hello\n");
    for twin in [&mut lc_app, &mut esc_lc_app] {
        let _ = twin.render_frame(80, 24);
        let r = twin.editor_state.document.revision();
        twin.link_confirmation = Some(("https://example.com".to_owned(), r));
    }
    lc_app.handle_key(&ctrl_g);
    esc_lc_app.handle_key("esc");
    assert!(lc_app.link_confirmation.is_none());
    assert!(!lc_app.image_generation.modal());
    assert_eq!(lc_app.document_bytes(), b"hello\n");
    assert_eq!(
        snapshot(&lc_app),
        snapshot(&esc_lc_app),
        "link_confirmation in Editing must handle Ctrl+G identically to Esc and shield Insert Image"
    );

    let (mut cg_preempt, _dir_p1) = dirty_fixture("hello\n");
    let (mut esc_preempt, _dir_p2) = dirty_fixture("hello\n");
    for twin in [&mut cg_preempt, &mut esc_preempt] {
        let _ = twin.render_frame(80, 24);
        twin.handle_key("ctrl+q");
        let r = twin.editor_state.document.revision();
        twin.link_confirmation = Some(("https://example.com".to_owned(), r));
    }
    cg_preempt.handle_key(&ctrl_g);
    esc_preempt.handle_key("esc");
    assert_eq!(
        snapshot(&cg_preempt),
        snapshot(&esc_preempt),
        "DirtyExit preemption of link_confirmation must match Esc identically"
    );
}
