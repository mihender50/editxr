//! R1117-253-CHBS-01..04: `Ctrl+H` in active Intent prompt aliases existing
//! `Backspace` across `Press` and `Repeat` while leaving `Release`, printable
//! `'h'`, closed prompt, higher-priority owners, document, clipboard, tabs,
//! history, and disk state untouched.

use std::path::PathBuf;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use editxr_core::command::{InputEvent, MouseInput};
use editxr_terminal::decode_event;

use super::multi_cursor::SecondaryCursor;
use super::tests::create_test_app;
use super::{loop_step, EditorApp, ExitPhase, Frame, Screen};

#[derive(Debug, Clone, PartialEq, Eq)]
struct StateSnapshot {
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
    clipboard: Option<String>,
    has_consent_preview: bool,
}

fn snapshot(app: &EditorApp) -> StateSnapshot {
    StateSnapshot {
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
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        has_consent_preview: app.consent_preview.is_some(),
    }
}

fn send_decoded_key(app: &mut EditorApp, event: &Event) -> InputEvent {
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

fn send_ctrl_h(app: &mut EditorApp, kind: KeyEventKind) {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('h'),
        KeyModifiers::CONTROL,
        kind,
    ));
    let decoded = send_decoded_key(app, &event);
    assert_eq!(decoded, InputEvent::Key("ctrl+h".to_owned()));
}

fn send_backspace(app: &mut EditorApp, kind: KeyEventKind) {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Backspace,
        KeyModifiers::NONE,
        kind,
    ));
    let decoded = send_decoded_key(app, &event);
    assert_eq!(decoded, InputEvent::Key("backspace".to_owned()));
}

fn open_intent_via_ctrl_i(app: &mut EditorApp) {
    let event = Event::Key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::CONTROL));
    let decoded = send_decoded_key(app, &event);
    assert_eq!(decoded, InputEvent::Key("ctrl+i".to_owned()));
    assert!(app.intent_input_active);
}

fn type_into_intent(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        let code = if ch == ' ' {
            KeyCode::Char(' ')
        } else {
            KeyCode::Char(ch)
        };
        let event = Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        let _ = send_decoded_key(app, &event);
    }
}

// mutant: crates/editxr-app/src/editor.rs::handle_intent_input_key (M1 removing "ctrl+h" from the "backspace" arm causes r1117_253_chbs_01_decoded_alias_matches_backspace expected ASCII deletion assertion to fail).
// traceability: untraced - R1117-253-CHBS-01 (#253) decoded Ctrl+H Press and Repeat match Backspace while Release yields None.
#[test]
fn r1117_253_chbs_01_decoded_alias_matches_backspace() {
    let release = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('h'),
        KeyModifiers::CONTROL,
        KeyEventKind::Release,
    ));
    assert_eq!(decode_event(&release), None);

    let (mut ctrl_h_app, _dir_h) = create_test_app("alpha\nbeta\n");
    let (mut bs_app, _dir_b) = create_test_app("alpha\nbeta\n");
    let _ = ctrl_h_app.render_frame(80, 24);
    let _ = bs_app.render_frame(80, 24);

    open_intent_via_ctrl_i(&mut ctrl_h_app);
    open_intent_via_ctrl_i(&mut bs_app);
    type_into_intent(&mut ctrl_h_app, "hello");
    type_into_intent(&mut bs_app, "hello");

    send_ctrl_h(&mut ctrl_h_app, KeyEventKind::Press);
    send_backspace(&mut bs_app, KeyEventKind::Press);
    assert_eq!(ctrl_h_app.intent_prompt_buffer, "hell");
    assert_eq!(ctrl_h_app.intent_prompt_buffer, bs_app.intent_prompt_buffer);
    assert_eq!(ctrl_h_app.notification, bs_app.notification);
    assert_eq!(
        ctrl_h_app.notification.as_deref(),
        Some("Intent prompt: hell█")
    );

    send_ctrl_h(&mut ctrl_h_app, KeyEventKind::Repeat);
    send_backspace(&mut bs_app, KeyEventKind::Repeat);
    assert_eq!(ctrl_h_app.intent_prompt_buffer, "hel");
    assert_eq!(ctrl_h_app.intent_prompt_buffer, bs_app.intent_prompt_buffer);
    assert_eq!(ctrl_h_app.notification, bs_app.notification);
    assert!(ctrl_h_app.intent_input_active);

    assert_eq!(decode_event(&release), None);
    assert_eq!(ctrl_h_app.intent_prompt_buffer, "hel");
}

// mutant: crates/editxr-app/src/editor.rs::handle_intent_input_key (M2 mapping "ctrl+h" to "enter" or invoke confirm causes r1117_253_chbs_02_boundaries_and_preservation prompt-remains-open and no-side-effect assertions to fail).
// traceability: untraced - R1117-253-CHBS-02 R1117-253-CHBS-04 (#253) empty and Unicode grapheme boundaries match Backspace without confirming or mutating document, clipboard, tabs, history, or disk.
#[test]
fn r1117_253_chbs_02_boundaries_and_preservation() {
    let initial = "- Item A: 10\n- Item B: 20\n";
    let (mut ctrl_h_app, _dir_h) = create_test_app(initial);
    let (mut bs_app, _dir_b) = create_test_app(initial);

    for app in [&mut ctrl_h_app, &mut bs_app] {
        let _ = app.render_frame(80, 24);
        if !app.raw_view {
            app.handle_key("ctrl+r");
        }
        app.handle_key("!");
        app.handle_key("ctrl+z");
        assert!(app.editor_state.document.history().can_redo());
        app.cursor_row = 1;
        app.cursor_col = 4;
        app.selection_anchor_row = Some(0);
        app.selection_anchor_col = Some(2);
        app.clipboard.set_internal_buffer("KEEP_CLIP");
    }

    let snap_h = snapshot(&ctrl_h_app);
    let snap_b = snapshot(&bs_app);
    let disk_before = std::fs::read(&snap_h.path).expect("fixture file readable");

    open_intent_via_ctrl_i(&mut ctrl_h_app);
    open_intent_via_ctrl_i(&mut bs_app);

    // Empty prompt stays active with identical notice and zero side effects.
    send_ctrl_h(&mut ctrl_h_app, KeyEventKind::Press);
    send_backspace(&mut bs_app, KeyEventKind::Press);
    assert!(ctrl_h_app.intent_input_active);
    assert_eq!(ctrl_h_app.intent_prompt_buffer, "");
    assert_eq!(ctrl_h_app.notification.as_deref(), Some("Intent prompt: █"));
    assert_eq!(ctrl_h_app.notification, bs_app.notification);

    // Seed ASCII + CJK + combining + ZWJ emoji + trailing ASCII and render at narrow width 3.
    let combining = "e\u{0301}";
    let zwj_family = "👨\u{200d}👩\u{200d}👧\u{200d}👦";
    for app in [&mut ctrl_h_app, &mut bs_app] {
        type_into_intent(app, "a漢");
        type_into_intent(app, combining);
        type_into_intent(app, zwj_family);
        type_into_intent(app, "z");
    }
    let _ = ctrl_h_app.render_frame(3, 10);
    let _ = ctrl_h_app.render_frame(80, 24);

    for expected in [
        format!("a漢{combining}{zwj_family}"),
        format!("a漢{combining}"),
        "a漢".to_owned(),
        "a".to_owned(),
        String::new(),
        String::new(),
    ] {
        send_ctrl_h(&mut ctrl_h_app, KeyEventKind::Press);
        send_backspace(&mut bs_app, KeyEventKind::Press);
        assert!(ctrl_h_app.intent_input_active);
        assert_eq!(ctrl_h_app.intent_prompt_buffer, expected);
        assert_eq!(ctrl_h_app.intent_prompt_buffer, bs_app.intent_prompt_buffer);
        assert_eq!(ctrl_h_app.notification, bs_app.notification);
    }

    assert_eq!(snapshot(&ctrl_h_app), snap_h);
    assert_eq!(snapshot(&bs_app), snap_b);
    assert_eq!(
        std::fs::read(&snap_h.path).expect("fixture file still readable"),
        disk_before
    );
}

// mutant: crates/editxr-app/src/editor.rs::handle_intent_input_key (M3 mapping printable "h" to backspace causes r1117_253_chbs_03_closed_and_shielded_routes printable-h append assertion to fail).
// traceability: untraced - R1117-253-CHBS-03 (#253) printable h/H, closed-prompt Ctrl+H, and higher-priority owners remain unchanged while unshielded Ctrl+H deletes.
#[test]
fn r1117_253_chbs_03_closed_and_shielded_routes() {
    // Closed Intent prompt leaves Ctrl+H on existing editor route (no-op, no state mutation).
    let (mut closed_app, _dir_c) = create_test_app("abc\ndef\n");
    let _ = closed_app.render_frame(80, 24);
    closed_app.handle_key("!");
    closed_app.cursor_row = 0;
    closed_app.cursor_col = 2;
    closed_app.selection_anchor_row = Some(0);
    closed_app.selection_anchor_col = Some(1);
    closed_app.clipboard.set_internal_buffer("CB");
    let closed_snap = snapshot(&closed_app);
    assert!(!closed_app.intent_input_active);
    send_ctrl_h(&mut closed_app, KeyEventKind::Press);
    assert!(!closed_app.intent_input_active);
    assert_eq!(snapshot(&closed_app), closed_snap);

    // Printable h/H append ordinary characters without cancelling or deleting.
    let (mut app, _dir) = create_test_app("first line\nsecond line\n");
    let _ = app.render_frame(80, 24);
    app.handle_key("!");
    open_intent_via_ctrl_i(&mut app);
    type_into_intent(&mut app, "wit");
    type_into_intent(&mut app, "h");
    assert_eq!(app.intent_prompt_buffer, "with");
    type_into_intent(&mut app, "H");
    assert_eq!(app.intent_prompt_buffer, "withH");
    let h_rel = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('h'),
        KeyModifiers::NONE,
        KeyEventKind::Release,
    ));
    assert_eq!(decode_event(&h_rel), None);

    // Higher-priority ContextMenu shields open Intent prompt from Ctrl+H; closing returns focus to prompt.
    let right_click = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        column: 1,
        row: 0,
        modifiers: KeyModifiers::NONE,
    });
    let decoded_rc = send_decoded_key(&mut app, &right_click);
    assert!(matches!(
        decoded_rc,
        InputEvent::Mouse(MouseInput::RightClick { .. })
    ));
    assert!(app.context_menu.is_some());
    send_ctrl_h(&mut app, KeyEventKind::Press);
    assert_eq!(app.intent_prompt_buffer, "withH");
    app.handle_key("esc");
    assert!(app.context_menu.is_none());
    assert!(app.intent_input_active);

    // Higher-priority DirtyExit shields open Intent prompt from Ctrl+H.
    let (mut dirty_app, _dir_d) = create_test_app("dirty\n");
    let _ = dirty_app.render_frame(80, 24);
    dirty_app.handle_key("!");
    dirty_app.handle_key("ctrl+q");
    assert!(matches!(dirty_app.exit_phase, ExitPhase::DirtyExit(_)));
    dirty_app.intent_input_active = true;
    dirty_app.intent_prompt_buffer = "shield".to_owned();
    send_ctrl_h(&mut dirty_app, KeyEventKind::Press);
    assert!(matches!(dirty_app.exit_phase, ExitPhase::DirtyExit(_)));
    assert_eq!(dirty_app.intent_prompt_buffer, "shield");
    dirty_app.handle_key("esc");
    assert!(!matches!(dirty_app.exit_phase, ExitPhase::DirtyExit(_)));
    assert!(dirty_app.intent_input_active);

    // Once higher-priority shields clear, Ctrl+H deletes one trailing grapheme in Intent prompt.
    send_ctrl_h(&mut app, KeyEventKind::Press);
    assert_eq!(app.intent_prompt_buffer, "with");
}
