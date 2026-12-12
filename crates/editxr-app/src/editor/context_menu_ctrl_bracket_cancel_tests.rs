//! CMB-01..03 (`r1192-253-context-menu-ctrl-bracket-cancel`, #253):
//! Decoded `Ctrl+[` (`Press` and `Repeat`) dismisses an open context menu and clears
//! `notification` identically to `Esc` without executing the selected action, while
//! preserving canonical Unicode source, revisions, history, caret/selection, scroll,
//! clipboard, and tabs/path/session state, ignoring `Release`, keeping printable `[`
//! swallowed when open, and retaining closed/shielded owner routing.

use std::path::PathBuf;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use editxr_core::command::{InputEvent, MouseInput};
use editxr_core::context_menu::ContextActionId;
use editxr_core::state::DocumentKey;
use editxr_document::{BufferRevision, History};
use editxr_terminal::decode_event;

use super::super::modal_editing::Mode;
use super::super::tests::create_test_app;
use super::super::*;

#[derive(Debug, PartialEq, Eq)]
struct StateSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    is_clean: bool,
    history: History,
    caret: (usize, usize),
    byte_offset: usize,
    selection: (Option<usize>, Option<usize>),
    secondary_cursors: Vec<multi_cursor::SecondaryCursor>,
    scroll: (usize, usize),
    viewport: (u16, u16),
    clipboard: Option<String>,
    pending_graphics: Vec<u8>,
    tabs: (usize, usize, u64),
    modal_mode: Mode,
    readonly: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct IdentitySnapshot {
    document_key: Option<DocumentKey>,
    workspace_id: Option<String>,
    resolved_path: PathBuf,
}

fn state_snapshot(app: &EditorApp) -> StateSnapshot {
    StateSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision(),
        saved_revision: app.editor_state.document.saved_revision(),
        is_clean: app.editor_state.document.is_clean(),
        history: app.editor_state.document.history().clone(),
        caret: (app.cursor_row, app.cursor_col),
        byte_offset: app.current_byte_offset(),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        secondary_cursors: app.secondary_cursors().to_vec(),
        scroll: (app.scroll_offset, app.view_offsets.hscroll),
        viewport: app.viewport,
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        pending_graphics: app.pending_graphics.clone(),
        tabs: (app.tabs.active, app.tabs.parked.len(), app.tabs.generation),
        modal_mode: app.modal_editing.mode,
        readonly: app.readonly,
    }
}

fn identity_snapshot(app: &EditorApp) -> IdentitySnapshot {
    IdentitySnapshot {
        document_key: app.editor_state.document_key,
        workspace_id: app.editor_state.workspace_id.clone(),
        resolved_path: app.session.resolved_path().to_path_buf(),
    }
}

fn send_decoded_at(app: &mut EditorApp, event: &Event, viewport: (u16, u16)) -> InputEvent {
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
    .expect("loop_step succeeds");
    ret
}

fn send_right_click(app: &mut EditorApp, row: u16, column: u16) {
    let event = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    });
    let decoded = send_decoded_at(app, &event, (80, 24));
    assert!(matches!(
        decoded,
        InputEvent::Mouse(MouseInput::RightClick { .. })
    ));
}

fn decoded_ctrl_bracket(kind: KeyEventKind) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        kind,
    ));
    let Some(InputEvent::Key(key)) = decode_event(&event) else {
        panic!("expected Ctrl+[ ({kind:?}) to decode to InputEvent::Key");
    };
    assert_eq!(key, "ctrl+[");
    key
}

fn send_ctrl_bracket_loop(app: &mut EditorApp, kind: KeyEventKind, viewport: (u16, u16)) {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        kind,
    ));
    let decoded = send_decoded_at(app, &event, viewport);
    assert_eq!(decoded, InputEvent::Key("ctrl+[".to_owned()));
}

fn send_esc_loop(app: &mut EditorApp, viewport: (u16, u16)) {
    let event = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let decoded = send_decoded_at(app, &event, viewport);
    assert_eq!(decoded, InputEvent::Key("esc".to_owned()));
}

fn select_unicode_word_on_row_0(app: &mut EditorApp) {
    app.cursor_row = 0;
    app.cursor_col = 0;
    app.selection_anchor_row = None;
    app.selection_anchor_col = None;
    for _ in 0..6 {
        app.handle_key("shift+right");
    }
    assert_eq!(app.selection_anchor_row, Some(0));
    assert_eq!(app.selection_anchor_col, Some(0));
    assert_eq!(app.cursor_col, "hé👩\u{200d}💻llo".len());
}

fn seed_dirty_unicode_history_clipboard_scroll(app: &mut EditorApp) {
    app.handle_key("down");
    app.handle_key("down");
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());

    app.handle_mouse(&MouseInput::CursorPosition { row: 2, col: 1 });
    app.handle_mouse(&MouseInput::SelectionRange {
        start_row: 2,
        start_col: 1,
        end_row: 2,
        end_col: 9,
    });
    app.handle_key("ctrl+c");
    assert_eq!(app.clipboard.internal_buffer(), Some("sentinel"));
    assert!(!app.pending_graphics.is_empty());

    select_unicode_word_on_row_0(app);
    app.scroll_offset = 1;
    app.view_offsets.hscroll = 3;
    assert_ne!(app.clipboard.internal_buffer(), Some("hé👩\u{200d}💻llo"));
}

fn assert_release_and_printable_bracket_controls(fixture: &str) {
    let release = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Release,
    ));
    assert_eq!(decode_event(&release), None);

    let (mut app, _dir) = create_test_app(fixture);
    let _ = app.render_frame(80, 24);
    seed_dirty_unicode_history_clipboard_scroll(&mut app);
    send_right_click(&mut app, 0, 2);
    app.notification = Some("keep-notice".into());
    let before = state_snapshot(&app);

    let mut screen = Screen::default();
    let mut none_ev = decode_event(&release);
    loop_step(
        &mut app,
        &mut screen,
        (80, 24),
        &mut |_: &Frame| Ok(()),
        &mut |_| Ok(none_ev.take()),
    )
    .expect("loop_step succeeds on Release");
    assert!(app.context_menu.is_some());
    assert_eq!(app.notification.as_deref(), Some("keep-notice"));
    assert_eq!(state_snapshot(&app), before);

    let bracket_ev = Event::Key(KeyEvent::new(KeyCode::Char('['), KeyModifiers::NONE));
    let decoded_bracket = send_decoded_at(&mut app, &bracket_ev, (80, 24));
    assert_eq!(decoded_bracket, InputEvent::Key("[".to_owned()));
    assert!(
        app.context_menu.is_some(),
        "printable '[' must remain swallowed while context menu owns input"
    );
    assert_eq!(app.notification.as_deref(), Some("keep-notice"));
    assert_eq!(state_snapshot(&app), before);
}

fn assert_modal_and_owner_precedence_controls(fixture: &str) {
    // Closed menu does not steal modal Insert -> Normal Ctrl+[ or printable '['.
    let (mut closed_app, _cdir) = create_test_app(fixture);
    let _ = closed_app.render_frame(80, 24);
    closed_app.notification = Some("keep-closed".into());
    assert!(
        !closed_app.try_context_menu_key("ctrl+["),
        "closed context menu must return false on ctrl+["
    );
    assert_eq!(closed_app.notification.as_deref(), Some("keep-closed"));

    closed_app.handle_key("[");
    assert!(String::from_utf8(closed_app.document_bytes())
        .unwrap()
        .starts_with("[hé"));

    let (mut modal_app, _mdir) = create_test_app(fixture);
    let _ = modal_app.render_frame(80, 24);
    if !modal_app.raw_view {
        modal_app.handle_key("ctrl+r");
    }
    modal_app.open_command_palette();
    modal_app
        .command_palette
        .set_query("Edit: Toggle modal editing subset");
    modal_app.handle_key("enter");
    assert_eq!(modal_app.modal_editing.mode, Mode::Normal);
    modal_app.handle_key("i");
    assert_eq!(modal_app.modal_editing.mode, Mode::Insert);
    modal_app.handle_key("shift+f10");
    assert!(modal_app.context_menu.is_some());
    let modal_before = modal_app.document_bytes();

    let cb_key = decoded_ctrl_bracket(KeyEventKind::Press);
    modal_app.handle_key(&cb_key);
    assert!(modal_app.context_menu.is_none());
    assert_eq!(
        modal_app.modal_editing.mode,
        Mode::Insert,
        "first Ctrl+[ closes context menu without transitioning Mode::Insert"
    );
    modal_app.handle_key(&cb_key);
    assert_eq!(
        modal_app.modal_editing.mode,
        Mode::Normal,
        "closed context menu lets Ctrl+[ transition modal Insert to Normal"
    );
    assert_eq!(modal_app.document_bytes(), modal_before);

    // Higher-priority Global Stop and trust_prompt take precedence over context_menu.
    let (mut stop_app, _sdir) = create_test_app(fixture);
    let _ = stop_app.render_frame(80, 24);
    send_right_click(&mut stop_app, 0, 2);
    assert!(stop_app.context_menu.is_some());
    let stop_ev = Event::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    let decoded_stop = send_decoded_at(&mut stop_app, &stop_ev, (80, 24));
    assert_eq!(decoded_stop, InputEvent::Key("ctrl+shift+esc".to_owned()));
    assert_eq!(stop_app.notification.as_deref(), Some("No agents running"));

    let (mut trust_app, _tdir) = create_test_app(fixture);
    let _ = trust_app.render_frame(80, 24);
    send_right_click(&mut trust_app, 0, 2);
    assert!(trust_app.context_menu.is_some());
    trust_app.trust_prompt = Some((
        OpenOptions {
            path: trust_app.session.resolved_path().to_path_buf(),
            readonly: false,
            line: None,
            workspace_root: None,
        },
        crate::config_loader::ConfigEnv::default(),
    ));
    trust_app.handle_key(&cb_key);
    assert!(trust_app.trust_prompt.is_none());
    assert!(
        trust_app.context_menu.is_some(),
        "higher-priority trust_prompt consumes Ctrl+[ while underlying context_menu stays open"
    );

    // Context menu opened over Intent prompt dismisses first, keeping Intent prompt intact.
    let (mut intent_app, _idir) = create_test_app(fixture);
    let _ = intent_app.render_frame(80, 24);
    intent_app.handle_key("ctrl+i");
    intent_app.handle_key("q");
    assert!(intent_app.intent_input_active);
    send_right_click(&mut intent_app, 0, 2);
    assert!(intent_app.context_menu.is_some());

    intent_app.handle_key(&cb_key);
    assert!(intent_app.context_menu.is_none());
    assert!(intent_app.intent_input_active);
    assert_eq!(intent_app.intent_prompt_buffer, "q");

    intent_app.handle_key(&cb_key);
    assert!(!intent_app.intent_input_active);
}

fn assert_existing_menu_navigation_and_cancel_routes(fixture: &str) {
    let (mut nav_app, _ndir) = create_test_app(fixture);
    let _ = nav_app.render_frame(80, 24);
    select_unicode_word_on_row_0(&mut nav_app);
    send_right_click(&mut nav_app, 0, 2);
    nav_app.handle_key("down");
    assert_eq!(
        nav_app.context_menu.as_ref().map(|m| m.selected_index),
        Some(1)
    );
    nav_app.handle_key("enter");
    assert!(nav_app.context_menu.is_none());
    assert_eq!(
        nav_app.clipboard.internal_buffer(),
        Some("hé👩\u{200d}💻llo")
    );

    for cancel_key in ["esc", "ctrl+g", "ctrl+c"] {
        send_right_click(&mut nav_app, 0, 2);
        nav_app.notification = Some("stale".into());
        nav_app.handle_key(cancel_key);
        assert!(nav_app.context_menu.is_none());
        assert_eq!(nav_app.notification, None);
    }
}

// traceability: untraced - CMB-01 (#253) decoded Ctrl+[ Press and Repeat dismiss an open context menu and clear notification identically to Esc without executing the selected action.
// mutant: M1 omit "ctrl+[" from the cancel arm in EditorApp::try_context_menu_key so Ctrl+[ is swallowed with the context menu still open.
#[test]
fn cmb_01_decoded_cancel_matches_esc() {
    let fixture = "hé👩\u{200d}💻llo world\n- [ ] task item\nsentinel line\n";

    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        for use_loop_step in [true, false] {
            for (click_row, down_steps, expected_action) in [
                (0_u16, 0_usize, ContextActionId::TextCut),
                (0_u16, 1_usize, ContextActionId::TextCopy),
                (0_u16, 2_usize, ContextActionId::TextPaste),
                (1_u16, 3_usize, ContextActionId::TaskToggleComplete),
            ] {
                let mut pair = Vec::new();
                for use_ctrl_bracket in [false, true] {
                    let (mut app, _dir) = create_test_app(fixture);
                    let _ = app.render_frame(80, 24);
                    seed_dirty_unicode_history_clipboard_scroll(&mut app);

                    send_right_click(&mut app, click_row, 2);
                    for _ in 0..down_steps {
                        app.handle_key("down");
                    }
                    let menu = app
                        .context_menu
                        .as_ref()
                        .expect("right-click must open context menu");
                    assert_eq!(
                        menu.selected_action().map(|a| (a.id.clone(), a.enabled)),
                        Some((expected_action.clone(), true))
                    );

                    app.notification = Some("stale notice".into());
                    let before = state_snapshot(&app);
                    let id_before = identity_snapshot(&app);

                    if use_ctrl_bracket {
                        if use_loop_step {
                            send_ctrl_bracket_loop(&mut app, kind, (80, 24));
                        } else {
                            let key = decoded_ctrl_bracket(kind);
                            app.handle_key(&key);
                        }
                    } else if use_loop_step {
                        send_esc_loop(&mut app, (80, 24));
                    } else {
                        app.handle_key("esc");
                    }

                    assert!(
                        app.context_menu.is_none(),
                        "Ctrl+[ ({kind:?}, loop_step={use_loop_step}, {expected_action:?}) must dismiss open context menu"
                    );
                    assert_eq!(app.notification, None);
                    assert_eq!(state_snapshot(&app), before);
                    assert_eq!(identity_snapshot(&app), id_before);
                    assert_eq!(app.clipboard.internal_buffer(), Some("sentinel"));
                    pair.push(state_snapshot(&app));
                }
                assert_eq!(pair[0], pair[1]);
            }
        }
    }
}

// traceability: untraced - CMB-02 (#253) cancelling the context menu via Ctrl+[ preserves dirty Unicode bytes, revisions, full History, caret/selection, scroll, clipboard, and tabs/path/session state across many, one, zero, readonly, and disabled actions.
// mutant: M2 route "ctrl+[" to the Enter/execute arm in EditorApp::try_context_menu_key instead of cancelling without action execution.
#[test]
fn cmb_02_menu_sizes_and_full_state() {
    let (mut twin_a, _da) = create_test_app("alpha\n");
    let (mut twin_b, _db) = create_test_app("alpha\n");
    for key in ["x", "!", "ctrl+z"] {
        twin_a.handle_key(key);
    }
    for key in ["x", "?", "ctrl+z"] {
        twin_b.handle_key(key);
    }
    assert_ne!(state_snapshot(&twin_a), state_snapshot(&twin_b));

    let fixture = "hé👩\u{200d}💻llo world\n- [ ] task item\nsentinel line\n";

    for (readonly, disable_selected) in [(false, false), (true, false), (false, true), (true, true)]
    {
        let (mut app, _dir) = create_test_app(fixture);
        let _ = app.render_frame(80, 24);
        seed_dirty_unicode_history_clipboard_scroll(&mut app);
        app.readonly = readonly;

        send_right_click(&mut app, 0, 2);
        app.handle_key("down");
        if disable_selected {
            let menu = app.context_menu.as_mut().expect("menu open");
            let idx = menu.selected_index;
            menu.actions[idx].enabled = false;
        }
        app.notification = Some("readonly-or-disabled".into());
        let before = state_snapshot(&app);
        let id_before = identity_snapshot(&app);

        send_ctrl_bracket_loop(&mut app, KeyEventKind::Press, (80, 24));

        assert!(app.context_menu.is_none());
        assert_eq!(app.notification, None);
        assert_eq!(state_snapshot(&app), before);
        assert_eq!(identity_snapshot(&app), id_before);
    }

    for viewport in [(80_u16, 24_u16), (24_u16, 6_u16), (3_u16, 2_u16)] {
        for size_case in ["empty-selection", "many", "one", "zero"] {
            let (mut app, _dir) = create_test_app(fixture);
            let _ = app.render_frame(viewport.0, viewport.1);
            seed_dirty_unicode_history_clipboard_scroll(&mut app);
            if size_case == "empty-selection" {
                app.handle_mouse(&MouseInput::CursorPosition { row: 0, col: 0 });
                assert_eq!(app.selection_anchor_row, None);
            }

            app.handle_key("shift+f10");
            {
                let menu = app.context_menu.as_mut().expect("context menu open");
                match size_case {
                    "empty-selection" | "many" => {
                        assert!(menu.actions.len() >= 2);
                        menu.selected_index = 1;
                    }
                    "one" => menu.actions.truncate(1),
                    "zero" => menu.actions.clear(),
                    _ => unreachable!(),
                }
            }
            app.notification = Some(format!("notice-{size_case}"));
            let before = state_snapshot(&app);
            let id_before = identity_snapshot(&app);

            let cb_key = decoded_ctrl_bracket(KeyEventKind::Repeat);
            app.handle_key(&cb_key);

            assert!(app.context_menu.is_none(), "{size_case} at {viewport:?}");
            assert_eq!(app.notification, None, "{size_case} at {viewport:?}");
            assert_eq!(state_snapshot(&app), before, "{size_case} at {viewport:?}");
            assert_eq!(
                identity_snapshot(&app),
                id_before,
                "{size_case} at {viewport:?}"
            );
        }
    }
}

// traceability: untraced - CMB-03 (#253) KeyEventKind::Release decodes to None, printable "[" remains swallowed while open and types when closed, and higher/lower-priority owners, modal Insert-to-Normal Ctrl+[, and Global Stop keep existing routing.
// mutant: M3 include printable "[" in the cancel arm of EditorApp::try_context_menu_key or consume "ctrl+[" when context_menu is None.
#[test]
fn cmb_03_printable_release_closed_and_owner_controls() {
    let fixture = "hé👩\u{200d}💻llo world\nsecond line\nsentinel line\n";
    assert_release_and_printable_bracket_controls(fixture);
    assert_modal_and_owner_precedence_controls(fixture);
    assert_existing_menu_navigation_and_cancel_routes(fixture);
}
