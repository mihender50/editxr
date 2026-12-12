//! R1072-253-CONTEXT-MENU-CTRL-HOME-END-01..03: Ctrl+Home and Ctrl+End select
//! first and last context-menu actions without executing, and pass through to
//! document motion when the context menu is closed.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::{InputEvent, MouseInput};
use editxr_terminal::decode_event;

use crate::editor::tests::create_test_app;
use crate::editor::EditorApp;

fn doc_text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).expect("fixtures are valid UTF-8")
}

fn revision(app: &EditorApp) -> u64 {
    app.editor_state.document.revision().get()
}

fn keys(app: &mut EditorApp, names: &[&str]) {
    for name in names {
        app.handle_key(name);
    }
}

fn app_at(text: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(text);
    let _ = app.render_frame(80, 24);
    (app, dir)
}

fn drag(app: &mut EditorApp, from: (usize, usize), to: (usize, usize)) {
    app.handle_mouse(&MouseInput::CursorPosition {
        row: from.0,
        col: from.1,
    });
    app.handle_mouse(&MouseInput::SelectionRange {
        start_row: to.0,
        start_col: to.1,
        end_row: to.0,
        end_col: to.1,
    });
}

fn right_click(app: &mut EditorApp, row: usize, col: usize) {
    app.handle_mouse(&MouseInput::RightClick { row, col });
}

fn selected(app: &EditorApp) -> Option<String> {
    let rope = app.editor_state.document.rope();
    let at = |row: usize, col: usize| rope.byte_of_row(row) + col;
    let anchor = at(app.selection_anchor_row?, app.selection_anchor_col?);
    let caret = at(app.cursor_row, app.cursor_col);
    if anchor == caret {
        return None;
    }
    rope.slice_to_string(anchor.min(caret)..anchor.max(caret))
        .ok()
}

fn clipboard_bytes_queued(app: &EditorApp) -> String {
    String::from_utf8_lossy(&app.pending_graphics).into_owned()
}

fn send_decoded_ctrl_key(
    app: &mut EditorApp,
    code: KeyCode,
    kind: KeyEventKind,
    expected_canonical: &str,
) {
    let event = Event::Key(KeyEvent::new_with_kind(code, KeyModifiers::CONTROL, kind));
    let Some(InputEvent::Key(name)) = decode_event(&event) else {
        panic!("expected decode_event to produce InputEvent::Key for {code:?}");
    };
    assert_eq!(name, expected_canonical);
    app.handle_key(&name);
}

// mutant: crates/editxr-app/src/editor/text_input.rs::try_context_menu_key (ignoring ctrl+home or ctrl+end aliases or swapping their directions fails this test).
// traceability: untraced - R1072-253-CONTEXT-MENU-CTRL-HOME-END-01 R1072-253-CONTEXT-MENU-CTRL-HOME-END-02 (#253) are backlog-only extensions of F-010 absent from the canonical manifest: Ctrl+Home selects the first action and Ctrl+End the last action across multi-action, single-action, and empty context menus through decode_event.
#[test]
fn r1072_253_cm_ctrl_home_end_01_selects_edge_actions_for_many_one_and_empty() {
    let table_src = "| a | b |\n| --- | --- |\n| x | y |\n";
    let (mut app, _dir) = app_at(table_src);
    right_click(&mut app, 2, 2);
    assert!(app.context_menu.is_some());
    app.context_menu.as_mut().unwrap().actions.truncate(4);
    app.handle_key("down");
    assert_eq!(app.context_menu.as_ref().map(|m| m.selected_index), Some(1));

    for (code, kind, canonical, want) in [
        (KeyCode::End, KeyEventKind::Press, "ctrl+end", 3usize),
        (KeyCode::End, KeyEventKind::Repeat, "ctrl+end", 3),
        (KeyCode::Home, KeyEventKind::Press, "ctrl+home", 0),
        (KeyCode::Home, KeyEventKind::Repeat, "ctrl+home", 0),
    ] {
        let want_action = app.context_menu.as_ref().unwrap().actions[want].clone();
        send_decoded_ctrl_key(&mut app, code, kind, canonical);
        let menu = app
            .context_menu
            .as_ref()
            .expect("Ctrl+Home and Ctrl+End keep the context menu open");
        assert_eq!(menu.selected_index, want, "{canonical} selected_index");
        assert_eq!(
            menu.selected_action(),
            Some(&want_action),
            "{canonical} action"
        );
    }

    // Single-action menu stays bounded at index 0.
    app.context_menu.as_mut().unwrap().actions.truncate(1);
    app.context_menu.as_mut().unwrap().selected_index = 0;
    let only_action = app.context_menu.as_ref().unwrap().actions[0].clone();
    for (code, canonical) in [(KeyCode::End, "ctrl+end"), (KeyCode::Home, "ctrl+home")] {
        send_decoded_ctrl_key(&mut app, code, KeyEventKind::Press, canonical);
        let menu = app
            .context_menu
            .as_ref()
            .expect("single-action menu remains open");
        assert_eq!(menu.selected_index, 0, "{canonical} on single-action menu");
        assert_eq!(menu.selected_action(), Some(&only_action));
    }

    // Empty action list remains safe at index 0 with no selected action.
    app.context_menu.as_mut().unwrap().actions.clear();
    app.context_menu.as_mut().unwrap().selected_index = 0;
    for (code, canonical) in [(KeyCode::End, "ctrl+end"), (KeyCode::Home, "ctrl+home")] {
        send_decoded_ctrl_key(&mut app, code, KeyEventKind::Press, canonical);
        let menu = app.context_menu.as_ref().expect("empty menu remains open");
        assert_eq!(menu.selected_index, 0, "{canonical} on empty menu");
        assert_eq!(menu.selected_action(), None);
    }
}

// mutant: crates/editxr-app/src/editor/text_input.rs::try_context_menu_key (executing the selected action, closing the menu, or mutating document/caret/selection/clipboard/history on ctrl+home or ctrl+end fails this test).
// traceability: untraced - R1072-253-CONTEXT-MENU-CTRL-HOME-END-02 R1072-253-CONTEXT-MENU-CTRL-HOME-END-03 (#253) are backlog-only preservation contracts absent from the canonical manifest: Ctrl+Home and Ctrl+End keep the context menu open without executing an action or mutating document state, while Enter retains existing action/enabled-state guards.
#[test]
fn r1072_253_cm_ctrl_home_end_02_keeps_menu_open_no_exec_and_enter_guards() {
    let (mut app, _dir) = app_at("hello world\nsecond line\n");
    keys(&mut app, &["X", "Y", "ctrl+z"]);
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());
    drag(&mut app, (0, 1), (0, 4));
    assert_eq!(selected(&app).as_deref(), Some("hel"));
    right_click(&mut app, 0, 2);
    assert_eq!(app.context_menu.as_ref().unwrap().actions.len(), 3);
    app.context_menu.as_mut().unwrap().selected_index = 1;

    let before = (
        app.document_bytes(),
        (app.cursor_row, app.cursor_col),
        revision(&app),
        app.editor_state.document.history().clone(),
        selected(&app),
        clipboard_bytes_queued(&app),
        app.notification.clone(),
    );

    for (code, canonical, expected_index) in [
        (KeyCode::End, "ctrl+end", 2usize),
        (KeyCode::Home, "ctrl+home", 0),
    ] {
        send_decoded_ctrl_key(&mut app, code, KeyEventKind::Press, canonical);
        let menu = app
            .context_menu
            .as_ref()
            .expect("edge selection keeps the context menu open");
        assert_eq!(
            (
                app.document_bytes(),
                (app.cursor_row, app.cursor_col),
                revision(&app),
                app.editor_state.document.history().clone(),
                selected(&app),
                clipboard_bytes_queued(&app),
                app.notification.clone(),
            ),
            before,
            "{canonical} must not execute an action or mutate document/view/history state"
        );
        assert_eq!(
            menu.selected_index, expected_index,
            "{canonical} highlighted index"
        );
    }

    // Enter retains existing enabled-state guard: disabling the first action selected by Ctrl+Home executes nothing.
    app.context_menu.as_mut().unwrap().actions[0].enabled = false;
    app.handle_key("enter");
    assert!(app.context_menu.is_none(), "Enter closes the menu");
    assert_eq!(
        (
            app.document_bytes(),
            (app.cursor_row, app.cursor_col),
            revision(&app),
            app.editor_state.document.history().clone(),
            selected(&app),
            clipboard_bytes_queued(&app),
        ),
        (
            before.0.clone(),
            before.1,
            before.2,
            before.3,
            before.4,
            before.5,
        ),
        "disabled edge action must not execute on Enter"
    );

    // Re-open menu, jump to last then first (enabled TextCut), and confirm Enter executes TextCut.
    right_click(&mut app, 0, 2);
    send_decoded_ctrl_key(&mut app, KeyCode::End, KeyEventKind::Press, "ctrl+end");
    assert_eq!(app.context_menu.as_ref().map(|m| m.selected_index), Some(2));
    send_decoded_ctrl_key(&mut app, KeyCode::Home, KeyEventKind::Press, "ctrl+home");
    assert_eq!(app.context_menu.as_ref().map(|m| m.selected_index), Some(0));
    app.handle_key("enter");
    assert!(app.context_menu.is_none());
    assert_eq!(doc_text(&app), "Xlo world\nsecond line\n");
}

// mutant: crates/editxr-app/src/editor/text_input.rs::try_context_menu_key (consuming ctrl+home or ctrl+end when no context menu is open fails this test).
// traceability: untraced - R1072-253-CONTEXT-MENU-CTRL-HOME-END-03 (#253) is a backlog-only preservation contract absent from the canonical manifest: when the context menu is closed, the existing document Ctrl+Home and Ctrl+End route remains unchanged and preserves source bytes, revision, and history.
#[test]
fn r1072_253_cm_ctrl_home_end_03_closed_menu_preserves_doc_ctrl_home_end() {
    let (mut app, _dir) = app_at("first line\nsecond line\nthird line");
    keys(&mut app, &["!", "ctrl+z"]);
    right_click(&mut app, 1, 3);
    assert!(app.context_menu.is_some());
    app.handle_key("esc");
    assert!(app.context_menu.is_none());

    assert!(!app.try_context_menu_key("ctrl+home"));
    assert!(!app.try_context_menu_key("ctrl+end"));

    let before = (
        app.document_bytes(),
        revision(&app),
        app.editor_state.document.history().clone(),
    );

    send_decoded_ctrl_key(&mut app, KeyCode::End, KeyEventKind::Press, "ctrl+end");
    assert!(app.context_menu.is_none());
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (2, 10),
        "closed-menu Ctrl+End moves caret to end of document"
    );
    assert_eq!(
        (
            app.document_bytes(),
            revision(&app),
            app.editor_state.document.history().clone(),
        ),
        before
    );

    send_decoded_ctrl_key(&mut app, KeyCode::Home, KeyEventKind::Press, "ctrl+home");
    assert!(app.context_menu.is_none());
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, 0),
        "closed-menu Ctrl+Home moves caret to start of document"
    );
    assert_eq!(
        (
            app.document_bytes(),
            revision(&app),
            app.editor_state.document.history().clone(),
        ),
        before
    );
}
