//! R1076-253-CMCC-01..03: Ctrl+C dismisses an open context menu equivalently to Esc
//! without copying or executing any menu action, while preserving closed-menu copy,
//! higher-priority prompt/modal owners, the emergency stop chord, and existing menu routes.

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use editxr_core::command::{InputEvent, MouseInput};
use editxr_core::context_menu::ContextActionId;
use editxr_terminal::decode_event;

use super::super::tests::create_test_app;
use super::super::*;

#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    is_clean: bool,
    history: editxr_document::History,
    caret: (usize, usize),
    selection_anchor: (Option<usize>, Option<usize>),
    secondary_cursors: Vec<multi_cursor::SecondaryCursor>,
    internal_clipboard: Option<String>,
    pending_graphics: Vec<u8>,
    readonly: bool,
}

fn snapshot(app: &EditorApp) -> Snapshot {
    Snapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        saved_revision: app.editor_state.document.saved_revision().get(),
        is_clean: app.editor_state.document.is_clean(),
        history: app.editor_state.document.history().clone(),
        caret: (app.cursor_row, app.cursor_col),
        selection_anchor: (app.selection_anchor_row, app.selection_anchor_col),
        secondary_cursors: app.secondary_cursors().to_vec(),
        internal_clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        pending_graphics: app.pending_graphics.clone(),
        readonly: app.readonly,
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

fn send_right_click(app: &mut EditorApp, row: u16, column: u16) {
    let event = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    });
    let decoded = send_decoded_event(app, &event);
    assert!(matches!(
        decoded,
        InputEvent::Mouse(MouseInput::RightClick { .. })
    ));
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

fn send_esc(app: &mut EditorApp) {
    let event = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let decoded = send_decoded_event(app, &event);
    assert_eq!(decoded, InputEvent::Key("esc".to_owned()));
}

/// Selects the exact 6 whole grapheme clusters `"hé👩\u{200d}💻llo"` (8 Rust `char`s) on row 0.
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

/// Seeds undo + redo history, seeds clipboard + OSC 52 `pending_graphics` with `"sentinel"`,
/// and then selects the distinct Unicode whole-cluster span `"hé👩\u{200d}💻llo"` on row 0 so any
/// accidental copy or action execution on `Ctrl+C` mutates clipboard, graphics queue, or source.
fn seed_history_clipboard_and_unicode_selection(app: &mut EditorApp) {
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
    assert_ne!(app.clipboard.internal_buffer(), Some("hé👩\u{200d}💻llo"));
}

fn assert_release_ignored_when_menu_open(fixture: &str) {
    let (mut rel_app, _rdir) = create_test_app(fixture);
    let _ = rel_app.render_frame(80, 24);
    seed_history_clipboard_and_unicode_selection(&mut rel_app);
    send_right_click(&mut rel_app, 0, 2);
    rel_app.notification = Some("keep-on-release".into());
    let before_rel = snapshot(&rel_app);

    let release_event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Release,
    ));
    assert_eq!(decode_event(&release_event), None);
    let mut screen = Screen::default();
    let mut none_event = decode_event(&release_event);
    loop_step(
        &mut rel_app,
        &mut screen,
        (80, 24),
        &mut |_: &Frame| Ok(()),
        &mut |_| Ok(none_event.take()),
    )
    .expect("loop_step succeeds on Release");
    assert!(rel_app.context_menu.is_some());
    assert_eq!(rel_app.notification.as_deref(), Some("keep-on-release"));
    assert_eq!(snapshot(&rel_app), before_rel);
}

fn assert_open_menu_navigation_and_existing_actions(fixture: &str, unicode_word: &str) {
    let (mut nav_app, _ndir) = create_test_app(fixture);
    let _ = nav_app.render_frame(80, 24);
    select_unicode_word_on_row_0(&mut nav_app);
    send_right_click(&mut nav_app, 0, 2);
    let nav_before = snapshot(&nav_app);
    nav_app.handle_key("c");
    assert!(
        nav_app.context_menu.is_some(),
        "printable 'c' must not dismiss open context menu"
    );
    assert_eq!(snapshot(&nav_app), nav_before);

    nav_app.handle_key("down");
    assert_eq!(
        nav_app.context_menu.as_ref().map(|m| m.selected_index),
        Some(1)
    );
    nav_app.handle_key("up");
    assert_eq!(
        nav_app.context_menu.as_ref().map(|m| m.selected_index),
        Some(0)
    );
    nav_app.handle_key("end");
    let last_idx = nav_app.context_menu.as_ref().unwrap().actions.len() - 1;
    assert_eq!(
        nav_app.context_menu.as_ref().map(|m| m.selected_index),
        Some(last_idx)
    );
    nav_app.handle_key("home");
    assert_eq!(
        nav_app.context_menu.as_ref().map(|m| m.selected_index),
        Some(0)
    );
    nav_app.handle_key("ctrl+end");
    assert_eq!(
        nav_app.context_menu.as_ref().map(|m| m.selected_index),
        Some(last_idx)
    );
    nav_app.handle_key("ctrl+home");
    assert_eq!(
        nav_app.context_menu.as_ref().map(|m| m.selected_index),
        Some(0)
    );
    nav_app.handle_key("2");
    assert_eq!(
        nav_app.context_menu.as_ref().map(|m| m.selected_index),
        Some(1)
    );
    nav_app.handle_key("enter");
    assert!(nav_app.context_menu.is_none());
    assert_eq!(nav_app.clipboard.internal_buffer(), Some(unicode_word));

    send_right_click(&mut nav_app, 0, 2);
    send_esc(&mut nav_app);
    assert!(nav_app.context_menu.is_none());

    send_right_click(&mut nav_app, 0, 2);
    nav_app.handle_key("ctrl+g");
    assert!(nav_app.context_menu.is_none());

    send_right_click(&mut nav_app, 0, 2);
    assert!(!nav_app.try_context_menu_key("ctrl+q"));
    assert!(nav_app.context_menu.is_none());
}

fn assert_three_stage_ctrl_c_precedence(fixture: &str, unicode_word: &str) {
    let (mut intent_menu_app, _idir) = create_test_app(fixture);
    let _ = intent_menu_app.render_frame(80, 24);
    select_unicode_word_on_row_0(&mut intent_menu_app);
    intent_menu_app.handle_key("ctrl+i");
    intent_menu_app.handle_key("d");
    assert!(intent_menu_app.intent_input_active);
    assert_eq!(intent_menu_app.intent_prompt_buffer, "d");
    send_right_click(&mut intent_menu_app, 0, 2);
    assert!(intent_menu_app.context_menu.is_some());
    let intent_before = snapshot(&intent_menu_app);

    send_ctrl_c(&mut intent_menu_app, KeyEventKind::Press);
    assert!(
        intent_menu_app.context_menu.is_none(),
        "Ctrl+C must close the context menu opened over Intent prompt"
    );
    assert!(intent_menu_app.intent_input_active);
    assert_eq!(intent_menu_app.intent_prompt_buffer, "d");
    assert_eq!(snapshot(&intent_menu_app), intent_before);
    assert_eq!(intent_menu_app.clipboard.internal_buffer(), None);

    send_ctrl_c(&mut intent_menu_app, KeyEventKind::Press);
    assert!(!intent_menu_app.intent_input_active);
    assert!(intent_menu_app.intent_prompt_buffer.is_empty());
    assert_eq!(intent_menu_app.clipboard.internal_buffer(), None);

    send_ctrl_c(&mut intent_menu_app, KeyEventKind::Press);
    assert_eq!(
        intent_menu_app.clipboard.internal_buffer(),
        Some(unicode_word),
        "closed-menu Ctrl+C must resume ordinary copy after menu and prompt dismissal"
    );
}

// mutant: keep Ctrl+C in the swallowed no-op arm or execute copy_selection / selected menu action while cancelling in try_context_menu_key.
// traceability: untraced - R1076-253-CMCC-01 (#253) Decoded Ctrl+C Press and Repeat dismiss an open context menu with Escape-equivalent cleanup and zero copy/cut/paste/action execution.
#[test]
fn r1076_253_cmcc_01_ctrl_c_press_and_repeat_dismiss_like_esc_without_copy_or_action() {
    let fixture = "hé👩\u{200d}💻llo world\n- [ ] task item\nsentinel line\n";

    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        for (click_row, down_steps, expected_action) in [
            (0_u16, 0_usize, ContextActionId::TextCut),
            (0_u16, 1_usize, ContextActionId::TextCopy),
            (0_u16, 2_usize, ContextActionId::TextPaste),
            (1_u16, 3_usize, ContextActionId::TaskToggleComplete),
        ] {
            let mut pair = Vec::new();
            for use_ctrl_c in [false, true] {
                let (mut app, _dir) = create_test_app(fixture);
                let _ = app.render_frame(80, 24);
                seed_history_clipboard_and_unicode_selection(&mut app);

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
                    Some((expected_action.clone(), true)),
                    "expected enabled {expected_action:?} highlighted at down_steps={down_steps}"
                );

                app.notification = Some("stale notice".into());
                let before = snapshot(&app);

                if use_ctrl_c {
                    send_ctrl_c(&mut app, kind);
                } else {
                    send_esc(&mut app);
                }

                assert!(
                    app.context_menu.is_none(),
                    "Ctrl+C ({kind:?}, {expected_action:?}) must dismiss open context menu like Esc"
                );
                assert_eq!(
                    app.notification, None,
                    "Ctrl+C ({kind:?}, {expected_action:?}) must match Esc notification cleanup"
                );
                assert_eq!(
                    snapshot(&app),
                    before,
                    "Ctrl+C ({kind:?}, {expected_action:?}) must neither copy selection nor execute menu action"
                );
                assert_eq!(app.clipboard.internal_buffer(), Some("sentinel"));
                pair.push(snapshot(&app));
            }
            assert_eq!(pair[0], pair[1], "Esc vs Ctrl+C ({kind:?}) cleanup parity");
        }
    }
}

// mutant: invoke copy_selection or mutate state on readonly/disabled/empty-selection/varied-size context menus or decode Release in try_context_menu_key.
// traceability: untraced - R1076-253-CMCC-02 (#253) Cancellation preserves document bytes, revision, dirty state, full History, caret/selection, clipboard, and effect queues across readonly, disabled-action, empty-selection, and many/one/zero menus, and Release remains ignored.
#[test]
fn r1076_253_cmcc_02_preserves_state_across_readonly_disabled_and_menu_sizes_and_ignores_release() {
    let (mut twin_a, _da) = create_test_app("alpha\n");
    let (mut twin_b, _db) = create_test_app("alpha\n");
    for key in ["x", "!", "ctrl+z"] {
        twin_a.handle_key(key);
    }
    for key in ["x", "?", "ctrl+z"] {
        twin_b.handle_key(key);
    }
    assert_ne!(snapshot(&twin_a), snapshot(&twin_b));

    let fixture = "hé👩\u{200d}💻llo world\n- [ ] task item\nsentinel line\n";

    for (readonly, disable_selected) in [(true, false), (false, true), (true, true)] {
        let (mut app, _dir) = create_test_app(fixture);
        let _ = app.render_frame(80, 24);
        seed_history_clipboard_and_unicode_selection(&mut app);
        app.readonly = readonly;

        send_right_click(&mut app, 0, 2);
        app.handle_key("down");
        if disable_selected {
            let menu = app.context_menu.as_mut().expect("menu open");
            let idx = menu.selected_index;
            menu.actions[idx].enabled = false;
        }
        app.notification = Some("readonly-or-disabled".into());
        let before = snapshot(&app);

        send_ctrl_c(&mut app, KeyEventKind::Press);

        assert!(app.context_menu.is_none());
        assert_eq!(app.notification, None);
        assert_eq!(snapshot(&app), before);
    }

    for size_case in ["empty-selection", "many", "one", "zero"] {
        let (mut app, _dir) = create_test_app(fixture);
        let _ = app.render_frame(80, 24);
        seed_history_clipboard_and_unicode_selection(&mut app);
        if size_case == "empty-selection" {
            app.handle_mouse(&MouseInput::CursorPosition { row: 0, col: 0 });
            assert_eq!(app.selection_anchor_row, None);
        }

        send_right_click(&mut app, 0, 2);
        {
            let menu = app.context_menu.as_mut().expect("context menu open");
            match size_case {
                "empty-selection" | "many" => assert!(menu.actions.len() >= 2),
                "one" => menu.actions.truncate(1),
                "zero" => menu.actions.clear(),
                _ => unreachable!(),
            }
        }
        app.notification = Some(format!("notice-{size_case}"));
        let before = snapshot(&app);

        send_ctrl_c(&mut app, KeyEventKind::Press);

        assert!(app.context_menu.is_none(), "{size_case}");
        assert_eq!(app.notification, None, "{size_case}");
        assert_eq!(snapshot(&app), before, "{size_case}");
    }

    assert_release_ignored_when_menu_open(fixture);
}

// mutant: consume Ctrl+C when context_menu is None, cancel on printable 'c', or alter higher-priority prompts, emergency stop, or existing menu navigation/Enter/Esc/Ctrl+G routes.
// traceability: untraced - R1076-253-CMCC-03 (#253) Closed-menu Ctrl+C copies normally, printable 'c' stays consumed when open and types when closed, higher-priority owners and Ctrl+Shift+Esc keep priority, and Enter/navigation/Esc/Ctrl+G remain intact.
#[test]
fn r1076_253_cmcc_03_closed_copy_higher_owners_emergency_stop_and_existing_menu_routes_preserved() {
    let fixture = "hé👩\u{200d}💻llo world\nsecond line\n";
    let unicode_word = "hé👩\u{200d}💻llo";

    let (mut closed_app, _cdir) = create_test_app(fixture);
    let _ = closed_app.render_frame(80, 24);
    closed_app.notification = Some("keep-me".into());
    let before_direct = snapshot(&closed_app);
    assert!(
        !closed_app.try_context_menu_key("ctrl+c"),
        "closed menu must return false on ctrl+c"
    );
    assert_eq!(closed_app.notification.as_deref(), Some("keep-me"));
    assert_eq!(snapshot(&closed_app), before_direct);

    select_unicode_word_on_row_0(&mut closed_app);
    let gfx_before_copy = closed_app.pending_graphics.len();
    send_ctrl_c(&mut closed_app, KeyEventKind::Press);
    assert_eq!(closed_app.clipboard.internal_buffer(), Some(unicode_word));
    assert!(closed_app.pending_graphics.len() > gfx_before_copy);
    assert_eq!(
        closed_app.notification.as_deref(),
        Some("Copied 8 characters")
    );

    closed_app.handle_mouse(&MouseInput::CursorPosition { row: 1, col: 0 });
    closed_app.handle_key("c");
    assert!(String::from_utf8(closed_app.document_bytes())
        .unwrap()
        .contains("\ncsecond line\n"));

    assert_open_menu_navigation_and_existing_actions(fixture, unicode_word);

    let (mut stop_app, _sdir) = create_test_app(fixture);
    let _ = stop_app.render_frame(80, 24);
    send_right_click(&mut stop_app, 0, 2);
    assert!(stop_app.context_menu.is_some());
    let stop_event = Event::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    let decoded_stop = send_decoded_event(&mut stop_app, &stop_event);
    assert_eq!(decoded_stop, InputEvent::Key("ctrl+shift+esc".to_owned()));
    assert_eq!(
        stop_app.notification.as_deref(),
        Some("No agents running"),
        "emergency stop chord must retain global precedence"
    );

    let (mut pal_app, _pdir) = create_test_app(fixture);
    let _ = pal_app.render_frame(80, 24);
    select_unicode_word_on_row_0(&mut pal_app);
    pal_app.open_command_palette();
    pal_app.command_palette.set_query("Copy");
    let pal_before = snapshot(&pal_app);
    send_ctrl_c(&mut pal_app, KeyEventKind::Press);
    assert!(
        !pal_app.command_palette.is_open(),
        "Command Palette retains its existing Ctrl+C cancel route"
    );
    assert!(pal_app.context_menu.is_none());
    assert_eq!(snapshot(&pal_app), pal_before);

    let (mut find_app, _fdir) = create_test_app(fixture);
    let _ = find_app.render_frame(80, 24);
    select_unicode_word_on_row_0(&mut find_app);
    find_app.handle_key("ctrl+f");
    find_app.handle_key("h");
    assert_eq!(find_app.find_query.as_deref(), Some("h"));
    let find_before = snapshot(&find_app);
    send_ctrl_c(&mut find_app, KeyEventKind::Press);
    assert!(
        find_app.find_query.is_none(),
        "Find prompt cancels on Ctrl+C identically to Esc (r1085-253-find-prompt-ctrl-c-cancel)"
    );
    assert!(find_app.find_notice.is_none());
    assert!(find_app.context_menu.is_none());
    assert_eq!(snapshot(&find_app), find_before);

    assert_three_stage_ctrl_c_precedence(fixture, unicode_word);
}
