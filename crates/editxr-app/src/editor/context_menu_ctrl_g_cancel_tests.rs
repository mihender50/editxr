//! R1073-253-CMCG-01..03: Ctrl+G dismisses an open context menu equivalently to Esc
//! without executing highlighted actions, while preserving closed-menu and higher-priority
//! routing.

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use editxr_core::command::{InputEvent, MouseInput};
use editxr_core::context_menu::ContextActionId;
use editxr_terminal::decode_event;

use super::super::tests::create_test_app;
use super::super::*;

type Snapshot = (
    String,
    u64,
    (usize, usize),
    (Option<usize>, Option<usize>),
    Vec<u8>,
    editxr_document::History,
);

fn doc_text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).expect("UTF-8 fixture")
}

fn snapshot(app: &EditorApp) -> Snapshot {
    (
        doc_text(app),
        app.editor_state.document.revision().get(),
        (app.cursor_row, app.cursor_col),
        (app.selection_anchor_row, app.selection_anchor_col),
        app.pending_graphics.clone(),
        app.editor_state.document.history().clone(),
    )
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

fn send_ctrl_g(app: &mut EditorApp, kind: KeyEventKind) {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        kind,
    ));
    let decoded = send_decoded_event(app, &event);
    assert_eq!(decoded, InputEvent::Key("ctrl+g".to_owned()));
}

fn send_esc(app: &mut EditorApp) {
    let event = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let decoded = send_decoded_event(app, &event);
    assert_eq!(decoded, InputEvent::Key("esc".to_owned()));
}

fn setup_selection_and_history(app: &mut EditorApp) {
    // Seed both undo and redo history on line 1 while keeping line 0 "hello" intact.
    app.handle_key("down");
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());

    // Select "ell" on line 0 and queue a baseline clipboard entry so we prove
    // Ctrl+G dismissal leaves both clipboard queue and selection intact.
    app.handle_mouse(&MouseInput::CursorPosition { row: 0, col: 1 });
    app.handle_mouse(&MouseInput::SelectionRange {
        start_row: 0,
        start_col: 1,
        end_row: 0,
        end_col: 4,
    });
    app.handle_key("ctrl+c");
    assert!(!app.pending_graphics.is_empty());
}

// mutant: crates/editxr-app/src/editor/text_input.rs::try_context_menu_key (ignoring `"ctrl+g"` or running the selected menu action on cancel fails this test).
// traceability: untraced - R1073-253-CMCG-01 (#253) While an open context menu owns input, Ctrl+G (Press and Repeat) dismisses it with Escape-equivalent notification cleanup and no action execution.
#[test]
fn r1073_253_cmcg_01_ctrl_g_dismisses_open_menu_like_esc_without_executing() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None
    );

    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let mut results = Vec::new();
        for use_ctrl_g in [false, true] {
            let (mut app, _dir) = create_test_app("hello\nsecond\n");
            let _ = app.render_frame(80, 24);
            setup_selection_and_history(&mut app);

            send_right_click(&mut app, 0, 2);
            let menu = app
                .context_menu
                .as_ref()
                .expect("right-click must open context menu");
            assert_eq!(
                menu.selected_action().map(|a| (a.id.clone(), a.enabled)),
                Some((ContextActionId::TextCut, true)),
                "enabled Cut action must be highlighted"
            );
            app.notification = Some("prior notice".into());
            let before = snapshot(&app);

            if use_ctrl_g {
                send_ctrl_g(&mut app, kind);
            } else {
                send_esc(&mut app);
            }

            assert!(
                app.context_menu.is_none(),
                "Ctrl+G must dismiss the open context menu like Esc"
            );
            assert_eq!(
                app.notification, None,
                "Ctrl+G dismissal must match Esc notification cleanup"
            );
            assert_eq!(snapshot(&app), before, "highlighted Cut must not run");
            results.push(snapshot(&app));
        }
        assert_eq!(results[0], results[1], "Esc vs Ctrl+G cleanup parity");
    }
}

// mutant: crates/editxr-app/src/editor/text_input.rs::try_context_menu_key (ignoring `"ctrl+g"` or running selected action or panicking on empty/single-item menu fails this test).
// traceability: untraced - R1073-253-CMCG-02 (#253) Ctrl+G dismissal preserves document bytes, revision, caret, selection, clipboard queue, and undo/redo history across many, single, and zero actions.
#[test]
fn r1073_253_cmcg_02_ctrl_g_preserves_state_across_many_one_and_zero_actions() {
    for list_kind in ["many", "one", "zero"] {
        let (mut app, _dir) = create_test_app("hello\nsecond\n");
        let _ = app.render_frame(80, 24);
        setup_selection_and_history(&mut app);

        send_right_click(&mut app, 0, 2);
        {
            let menu = app.context_menu.as_mut().expect("context menu open");
            match list_kind {
                "many" => assert!(menu.actions.len() >= 2),
                "one" => menu.actions.truncate(1),
                "zero" => menu.actions.clear(),
                _ => unreachable!(),
            }
        }
        app.notification = Some(format!("notice-{list_kind}"));
        let before = snapshot(&app);

        send_ctrl_g(&mut app, KeyEventKind::Press);

        assert!(app.context_menu.is_none(), "{list_kind}");
        assert_eq!(app.notification, None, "{list_kind}");
        assert_eq!(snapshot(&app), before, "{list_kind}");
    }
}

// mutant: crates/editxr-app/src/editor/text_input.rs::try_context_menu_key (claiming `"ctrl+g"` when `self.context_menu` is `None` breaks closed-menu false and prior routing controls).
// traceability: untraced - R1073-253-CMCG-03 (#253) Closed context menus return false for Ctrl+G and preserve higher-priority owner and default editor Ctrl+G routing without opening a menu.
#[test]
fn r1073_253_cmcg_03_closed_menu_and_higher_priority_owners_preserve_routing() {
    // 1. Closed menu: direct handler returns false and preserves state cleanly.
    let (mut app, _dir) = create_test_app("hello\nsecond\n");
    let _ = app.render_frame(80, 24);
    setup_selection_and_history(&mut app);
    app.notification = Some("keep-me".into());
    let before = snapshot(&app);

    assert!(
        !app.try_context_menu_key("ctrl+g"),
        "closed menu must return false on ctrl+g"
    );
    assert!(app.context_menu.is_none());
    assert_eq!(app.notification.as_deref(), Some("keep-me"));
    assert_eq!(snapshot(&app), before);

    // 2. Other active input owners (Intent prompt and Command Palette) with no context menu:
    //    decoded Ctrl+G does not open a context menu or suppress the active owner.
    let (mut prompt_app, _p_dir) = create_test_app("hello\n");
    let _ = prompt_app.render_frame(80, 24);
    prompt_app.handle_key("ctrl+i");
    assert!(prompt_app.intent_input_active);
    let prompt_before = snapshot(&prompt_app);

    send_ctrl_g(&mut prompt_app, KeyEventKind::Press);
    // r1077-253-intent-prompt-ctrl-g-cancel: Intent prompt cancels on Ctrl+G while context menu stays closed.
    assert!(!prompt_app.intent_input_active);
    assert!(prompt_app.context_menu.is_none());
    assert_eq!(snapshot(&prompt_app), prompt_before);

    let (mut pal_app, _pal_dir) = create_test_app("hello\n");
    let _ = pal_app.render_frame(80, 24);
    pal_app.open_command_palette();
    pal_app.command_palette.set_query("Generate");
    let pal_before = snapshot(&pal_app);

    send_ctrl_g(&mut pal_app, KeyEventKind::Press);
    // r1074-253-palette-ctrl-g-cancel: Command Palette cancels on Ctrl+G while context menu stays closed.
    assert!(!pal_app.command_palette.is_open());
    assert_eq!(pal_app.command_palette.query(), "");
    assert!(pal_app.context_menu.is_none());
    assert_eq!(snapshot(&pal_app), pal_before);

    // 3. Default editor closed-menu route receives Ctrl+G identically to Ctrl+Shift+I
    //    (insert_image_at) rather than being swallowed by try_context_menu_key.
    let (mut fallback_app, _fallback_dir) = create_test_app("hello\nsecond\n");
    let (mut primary_app, _primary_dir) = create_test_app("hello\nsecond\n");
    let _ = fallback_app.render_frame(80, 24);
    let _ = primary_app.render_frame(80, 24);
    send_ctrl_g(&mut fallback_app, KeyEventKind::Press);
    primary_app.handle_key("ctrl+shift+i");
    assert!(fallback_app.context_menu.is_none());
    assert_eq!(doc_text(&fallback_app), doc_text(&primary_app));
    assert_eq!(
        fallback_app.editor_state.document.revision(),
        primary_app.editor_state.document.revision()
    );
}
