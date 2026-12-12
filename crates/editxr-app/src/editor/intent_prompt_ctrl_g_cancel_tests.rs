//! R1077-253-IPCG-01..03: Intent prompt `Ctrl+G` cancels like `Esc` and `Ctrl+C` without
//! submitting or mutating document state, while preserving printable `'g'`/`'G'` typing inside
//! the prompt, closed-prompt `Ctrl+G` Insert Image routing, and higher-priority owners.

use std::path::PathBuf;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use editxr_core::command::{InputEvent, MouseInput};
use editxr_terminal::decode_event;

use super::multi_cursor::SecondaryCursor;
use super::tests::create_test_app;
use super::{loop_step, EditorApp, Frame, Screen};

#[derive(Debug, Clone, PartialEq, Eq)]
struct IntentCancelSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    is_clean: bool,
    path: PathBuf,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    secondary_cursors: Vec<SecondaryCursor>,
    history: editxr_document::History,
    active_tab: usize,
    parked_tabs: usize,
    has_consent_preview: bool,
}

fn snapshot(app: &EditorApp) -> IntentCancelSnapshot {
    IntentCancelSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        saved_revision: app.editor_state.document.saved_revision().get(),
        is_clean: app.editor_state.document.is_clean(),
        path: app.session.resolved_path().to_path_buf(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        secondary_cursors: app.secondary_cursors().to_vec(),
        history: app.editor_state.document.history().clone(),
        active_tab: app.tabs.active,
        parked_tabs: app.tabs.parked.len(),
        has_consent_preview: app.consent_preview.is_some(),
    }
}

fn send_decoded_event(app: &mut EditorApp, event: &Event) -> InputEvent {
    let decoded = decode_event(event).expect("expected terminal event to decode");
    let ret = decoded.clone();
    let mut screen = Screen::default();
    let mut pending = Some(decoded);
    loop_step(
        app,
        &mut screen,
        (80, 24),
        &mut |_: &Frame| Ok(()),
        &mut |_| Ok(pending.take()),
    )
    .expect("loop_step succeeds");
    ret
}

fn send_ctrl_g(app: &mut EditorApp, kind: KeyEventKind) {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        kind,
    ));
    let decoded = send_decoded_event(app, &event);
    assert_eq!(decoded, InputEvent::Key("ctrl+g".to_owned()));
}

fn send_esc(app: &mut EditorApp, kind: KeyEventKind) {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Esc,
        KeyModifiers::NONE,
        kind,
    ));
    let decoded = send_decoded_event(app, &event);
    assert_eq!(decoded, InputEvent::Key("esc".to_owned()));
}

fn send_ctrl_c(app: &mut EditorApp, kind: KeyEventKind) {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        kind,
    ));
    let decoded = send_decoded_event(app, &event);
    assert_eq!(decoded, InputEvent::Key("ctrl+c".to_owned()));
}

fn type_into_intent(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        if ch == ' ' {
            app.handle_key("space");
        } else {
            let event = Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
            let _ = send_decoded_event(app, &event);
        }
    }
}

fn seed_rich_document_state(app: &mut EditorApp) {
    let _ = app.render_frame(80, 24);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("down");
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());
    assert!(!app.editor_state.document.is_clean());
    app.cursor_row = 0;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(5);
}

fn assert_higher_owner_and_prompt_editing_preserved() {
    let (mut app, _dir) = create_test_app("hello world\nsecond line\n");
    seed_rich_document_state(&mut app);
    app.handle_key("ctrl+i");
    type_into_intent(&mut app, "alpha beta🚀");
    app.handle_key("backspace");
    assert_eq!(app.intent_prompt_buffer, "alpha beta");
    app.handle_key("ctrl+w");
    assert_eq!(app.intent_prompt_buffer, "alpha ");
    app.handle_key("ctrl+u");
    assert!(app.intent_prompt_buffer.is_empty());
    assert!(app.intent_input_active);

    // Context menu opened over active Intent prompt takes first Ctrl+G, then second Ctrl+G cancels Intent.
    type_into_intent(&mut app, "draft");
    let right_click = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        column: 2,
        row: 0,
        modifiers: KeyModifiers::NONE,
    });
    let decoded_rc = send_decoded_event(&mut app, &right_click);
    assert!(matches!(
        decoded_rc,
        InputEvent::Mouse(MouseInput::RightClick { .. })
    ));
    assert!(app.context_menu.is_some());
    let before_menu_cancel = snapshot(&app);

    send_ctrl_g(&mut app, KeyEventKind::Press);
    assert!(app.context_menu.is_none());
    assert!(app.intent_input_active);
    assert_eq!(app.intent_prompt_buffer, "draft");
    assert_eq!(snapshot(&app), before_menu_cancel);

    send_ctrl_g(&mut app, KeyEventKind::Press);
    assert!(!app.intent_input_active);
    assert!(app.intent_prompt_buffer.is_empty());
    assert_eq!(app.notification, None);
    assert_eq!(snapshot(&app), before_menu_cancel);
}

// mutant: crates/editxr-app/src/editor.rs::handle_intent_input_key (M1 omitting "ctrl+g" from the cancel arm or M2 leaving intent_prompt_buffer/notification non-empty fails this test).
// traceability: untraced - R1077-253-IPCG-01 (#253) while intent_input_active owns input, decoded Ctrl+G Press and Repeat cancel identically to Esc and Ctrl+C across empty, ASCII, and Unicode buffers while Release is ignored.
#[test]
fn r1077_253_ipcg_01_ctrl_g_press_and_repeat_cancel_like_esc_and_ctrl_c() {
    let release_event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Release,
    ));
    assert_eq!(decode_event(&release_event), None);

    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        for prompt_text in ["", "make heading", "réécrire é\u{301} 👩\u{200d}💻 日本語"] {
            let (mut candidate_app, _dir_cand) = create_test_app("hello world\nsecond line\n");
            let (mut esc_app, _dir_esc) = create_test_app("hello world\nsecond line\n");
            let (mut copy_chord_app, _dir_copy) = create_test_app("hello world\nsecond line\n");

            for app in [&mut candidate_app, &mut esc_app, &mut copy_chord_app] {
                seed_rich_document_state(app);
                app.handle_key("ctrl+i");
                assert!(app.intent_input_active);
                type_into_intent(app, prompt_text);
                assert_eq!(app.intent_prompt_buffer, prompt_text);
                assert!(app.notification.is_some());
            }

            let before_cand = snapshot(&candidate_app);
            let before_esc = snapshot(&esc_app);
            let before_copy = snapshot(&copy_chord_app);
            send_ctrl_g(&mut candidate_app, kind);
            send_esc(&mut esc_app, kind);
            send_ctrl_c(&mut copy_chord_app, kind);

            for (label, app, before) in [
                ("ctrl+g", &candidate_app, &before_cand),
                ("esc", &esc_app, &before_esc),
                ("ctrl+c", &copy_chord_app, &before_copy),
            ] {
                assert!(!app.intent_input_active, "{label} ({kind:?})");
                assert!(app.intent_prompt_buffer.is_empty(), "{label} ({kind:?})");
                assert_eq!(app.notification, None, "{label} ({kind:?})");
                assert!(app.consent_preview.is_none(), "{label} ({kind:?})");
                assert_eq!(&snapshot(app), before, "{label} ({kind:?})");
            }
            let norm_cand = snapshot(&candidate_app);
            let mut norm_esc = snapshot(&esc_app);
            let mut norm_copy = snapshot(&copy_chord_app);
            norm_esc.path.clone_from(&norm_cand.path);
            norm_copy.path.clone_from(&norm_cand.path);
            assert_eq!(norm_cand, norm_esc);
            assert_eq!(norm_cand, norm_copy);
        }
    }
}

// mutant: crates/editxr-app/src/editor.rs::handle_intent_input_key (M2 calling submit_intent_prompt on "ctrl+g" or mutating document/history/selection/tabs, or M1 omitting "ctrl+g", fails this test).
// traceability: untraced - R1077-253-IPCG-02 (#253) cancelling on Ctrl+G never calls submit_intent_prompt or modifies document bytes, revision, dirty state, caret, selection, secondary cursors, full History, or tabs.
#[test]
fn r1077_253_ipcg_02_ctrl_g_never_submits_or_mutates_document_history_selection_or_tabs() {
    let (mut twin_a, _da) = create_test_app("alpha\n");
    let (mut twin_b, _db) = create_test_app("alpha\n");
    for key in ["x", "!", "ctrl+z"] {
        twin_a.handle_key(key);
    }
    for key in ["x", "?", "ctrl+z"] {
        twin_b.handle_key(key);
    }
    assert_ne!(snapshot(&twin_a), snapshot(&twin_b));

    // Positive control: Enter on "make heading" over "hello world" stages consent_preview via submit_intent_prompt.
    let (mut enter_ctrl, _dctrl) = create_test_app("hello world\nsecond line\n");
    seed_rich_document_state(&mut enter_ctrl);
    enter_ctrl.handle_key("ctrl+i");
    type_into_intent(&mut enter_ctrl, "make heading");
    enter_ctrl.handle_key("enter");
    assert!(
        enter_ctrl.consent_preview.is_some(),
        "control: Enter on 'make heading' must invoke submit_intent_prompt and stage consent_preview"
    );

    // Candidate: Ctrl+G (Press and Repeat) on actionable, unmapped, Unicode, and empty prompts never submits.
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        for prompt_text in ["make heading", "unmapped zzz", "heading 👩\u{200d}💻", ""] {
            let (mut app, dir) = create_test_app("hello world\nsecond line\n");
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

            seed_rich_document_state(&mut app);
            assert!(app.add_secondary_cursor_at(1, 1));
            app.handle_key("ctrl+i");
            type_into_intent(&mut app, prompt_text);
            let before = snapshot(&app);

            // Release does nothing while active.
            let rel = Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('g'),
                KeyModifiers::CONTROL,
                KeyEventKind::Release,
            ));
            assert_eq!(decode_event(&rel), None);
            assert!(app.intent_input_active);

            send_ctrl_g(&mut app, kind);
            assert!(!app.intent_input_active);
            assert!(app.intent_prompt_buffer.is_empty());
            assert_eq!(app.notification, None);
            assert!(app.consent_preview.is_none());
            assert_eq!(snapshot(&app), before);
        }
    }
}

// mutant: crates/editxr-app/src/editor.rs::handle_intent_input_key (M3 cancelling on printable "g", or breaking closed-prompt Ctrl+G Insert Image / higher-priority owners, fails this test).
// traceability: untraced - R1077-253-IPCG-03 (#253) printable "g"/"G" appends to intent_prompt_buffer while active, and closed-prompt Ctrl+G preserves Insert Image routing matching Ctrl+Shift+I.
#[test]
fn r1077_253_ipcg_03_printable_g_appends_when_open_and_closed_ctrl_g_preserves_insert_image() {
    // 1. Printable 'g' and 'G' (Press and Repeat) append to intent_prompt_buffer instead of cancelling.
    let (mut open_app, _do) = create_test_app("hello world\nsecond line\n");
    seed_rich_document_state(&mut open_app);
    open_app.handle_key("ctrl+i");
    let before_typing = snapshot(&open_app);

    for (ch, kind) in [
        ('g', KeyEventKind::Press),
        ('g', KeyEventKind::Repeat),
        ('G', KeyEventKind::Press),
    ] {
        let ev = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char(ch),
            KeyModifiers::NONE,
            kind,
        ));
        let decoded = send_decoded_event(&mut open_app, &ev);
        assert_eq!(decoded, InputEvent::Key(ch.to_string()));
    }
    assert!(
        open_app.intent_input_active,
        "printable g/G must keep Intent prompt active"
    );
    assert_eq!(open_app.intent_prompt_buffer, "ggG");
    assert_eq!(
        open_app.notification.as_deref(),
        Some("Intent prompt: ggG█")
    );
    assert_eq!(snapshot(&open_app), before_typing);

    // 2. Closed-prompt Ctrl+G preserves Insert Image routing identically to Ctrl+Shift+I.
    let (mut ctrl_g_closed, _dcg) = create_test_app("hello world\nsecond line\n");
    let (mut primary_img, _dpi) = create_test_app("hello world\nsecond line\n");
    let _ = ctrl_g_closed.render_frame(80, 24);
    let _ = primary_img.render_frame(80, 24);
    assert!(!ctrl_g_closed.intent_input_active);

    send_ctrl_g(&mut ctrl_g_closed, KeyEventKind::Press);
    primary_img.handle_key("ctrl+shift+i");

    assert!(!ctrl_g_closed.intent_input_active);
    assert_eq!(
        ctrl_g_closed.image_generation.modal(),
        primary_img.image_generation.modal()
    );
    assert_eq!(ctrl_g_closed.notification, primary_img.notification);
    assert_eq!(ctrl_g_closed.document_bytes(), primary_img.document_bytes());
    assert_eq!(
        ctrl_g_closed.editor_state.document.revision(),
        primary_img.editor_state.document.revision()
    );

    // 3. Prompt editing keys (Backspace, Ctrl+W, Ctrl+U) and higher-priority context-menu shielding remain intact.
    assert_higher_owner_and_prompt_editing_preserved();
}
