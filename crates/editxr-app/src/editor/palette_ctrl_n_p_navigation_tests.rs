//! R1226-253: decoded Ctrl+N/P command palette navigation.
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::command_palette::CommandPalette;
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::*;

#[derive(Debug, PartialEq, Eq)]
struct EditorSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    dirty: bool,
    caret: (usize, usize),
    byte_offset: usize,
    selection: (Option<usize>, Option<usize>),
    scroll_offset: usize,
    clipboard: Option<String>,
    history: editxr_document::History,
}

fn snapshot_editor(app: &EditorApp) -> EditorSnapshot {
    let rev = app.editor_state.document.revision().get();
    let saved = app.editor_state.document.saved_revision().get();
    EditorSnapshot {
        bytes: app.document_bytes(),
        revision: rev,
        saved_revision: saved,
        dirty: rev != saved,
        caret: (app.cursor_row, app.cursor_col),
        byte_offset: app.current_byte_offset(),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        scroll_offset: app.scroll_offset,
        clipboard: app.clipboard.paste().map(str::to_owned),
        history: app.editor_state.document.history().clone(),
    }
}

fn selected_index(palette: &CommandPalette) -> Option<usize> {
    let selected_id = &palette.selected_command()?.id;
    palette
        .filtered_commands()
        .iter()
        .position(|cmd| &cmd.id == selected_id)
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

fn prepare_dirty_app(doc: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(doc);
    app.viewport = (80, 24);
    app.handle_key("down");
    app.handle_key("right");
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    app.cursor_row = 1;
    app.cursor_col = 3;
    app.selection_anchor_row = Some(1);
    app.selection_anchor_col = Some(1);
    app.handle_key("ctrl+c");
    app.scroll_offset = 1;
    app.notification = None;
    (app, dir)
}

// mutant: omit ctrl+n, omit ctrl+p, or swap their palette navigation directions.
// traceability: untraced - post-v1 #253 PNAV-01..03 palette Ctrl+N/P navigation and ownership are not mapped in features.yaml.
#[test]
fn r1226_253_ctrl_n_p_navigate_palette_like_arrows() {
    for ch in ['n', 'p'] {
        assert_eq!(
            decode_event(&Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char(ch),
                KeyModifiers::CONTROL,
                KeyEventKind::Release,
            ))),
            None
        );
    }
    let doc = "alpha line\nbeta line\ngamma line\n";
    for query in ["", "save", "zzzz-no-match", "switch tab"] {
        let (mut app, _dir) = prepare_dirty_app(doc);
        let (mut twin, _twin_dir) = prepare_dirty_app(doc);
        let before = snapshot_editor(&app);
        for target in [&mut app, &mut twin] {
            target.handle_key("ctrl+p");
            assert!(target.command_palette.is_open());
            target.command_palette.set_query(query);
        }
        let count = app.command_palette.filtered_commands().len();
        match query {
            "zzzz-no-match" => assert_eq!(count, 0),
            "switch tab" => assert_eq!(count, 1),
            _ => assert!(count >= 2),
        }
        for (ch, arrow, kind) in [
            ('p', KeyCode::Up, KeyEventKind::Press),
            ('n', KeyCode::Down, KeyEventKind::Press),
            ('n', KeyCode::Down, KeyEventKind::Repeat),
            ('p', KeyCode::Up, KeyEventKind::Repeat),
        ] {
            let alias = decoded_key(
                KeyCode::Char(ch),
                KeyModifiers::CONTROL,
                kind,
                &format!("ctrl+{ch}"),
            );
            let arrow_name = if arrow == KeyCode::Up { "up" } else { "down" };
            let reference = decoded_key(arrow, KeyModifiers::NONE, kind, arrow_name);
            app.handle_key(&alias);
            twin.handle_key(&reference);
            assert!(app.command_palette.is_open());
            assert_eq!(app.command_palette.query(), query);
            assert_eq!(
                selected_index(&app.command_palette),
                selected_index(&twin.command_palette)
            );
            assert_eq!(
                app.command_palette.selected_command().map(|c| &c.id),
                twin.command_palette.selected_command().map(|c| &c.id)
            );
            assert_eq!(snapshot_editor(&app), before);
        }
    }

    assert_guard_and_closed_routing(doc);
}

fn assert_guard_and_closed_routing(doc: &str) {
    // An earlier confirmation prompt owns the shortcuts while the palette remains open.
    let (mut app, _dir) = prepare_dirty_app(doc);
    app.handle_key("ctrl+p");
    app.command_palette.set_query("save");
    let initial = selected_index(&app.command_palette);
    app.link_confirmation = Some((
        "https://example.com".to_owned(),
        app.editor_state.document.revision(),
    ));
    for ch in ['n', 'p'] {
        let alias = decoded_key(
            KeyCode::Char(ch),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
            &format!("ctrl+{ch}"),
        );
        app.handle_key(&alias);
        assert!(app.link_confirmation.is_some());
        assert_eq!(selected_index(&app.command_palette), initial);
        assert_eq!(app.command_palette.query(), "save");
    }
    app.link_confirmation = None;
    app.viewport = (20, 4);
    assert!(!palette_fits(app.viewport.0, app.viewport.1));
    for ch in ['n', 'p'] {
        app.notification = None;
        let alias = decoded_key(
            KeyCode::Char(ch),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
            &format!("ctrl+{ch}"),
        );
        app.handle_key(&alias);
        assert_eq!(selected_index(&app.command_palette), initial);
        assert_eq!(
            app.notification.as_deref(),
            Some("Enlarge the terminal to use the palette (Esc closes)")
        );
        assert!(app.command_palette.is_open());
    }

    // With the palette closed Ctrl+P retains its existing open action.
    let (mut closed, _closed_dir) = prepare_dirty_app(doc);
    let ctrl_n = decoded_key(
        KeyCode::Char('n'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+n",
    );
    let ctrl_p = decoded_key(
        KeyCode::Char('p'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+p",
    );
    closed.handle_key(&ctrl_n);
    assert!(!closed.command_palette.is_open());
    closed.handle_key(&ctrl_p);
    assert!(closed.command_palette.is_open());
}
