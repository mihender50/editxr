//! R1084-253-PCHE-01..03: Command Palette `Ctrl+Home` and `Ctrl+End` select the first
//! and last filtered commands identically to `Home` and `End` while keeping the palette
//! open and query intact, preserving document/caret/selection/clipboard/history state,
//! empty-filter safety, small-viewport (`!palette_fits`) blocking, closed-palette buffer
//! start/end motion, and `Enter` execution of the selected edge command.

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

fn type_query(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        if ch == ' ' {
            app.handle_key("space");
        } else {
            app.handle_key(&ch.to_string());
        }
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

// mutant: crates/editxr-app/src/editor.rs::handle_command_palette_key (omitting "ctrl+home" or "ctrl+end", swapping first/last selection, or closing/clearing query on ctrl+home/ctrl+end fails this test).
// traceability: untraced - R1084-253-PCHE-01 (#253) decoded Ctrl+Home and Ctrl+End (Press and Repeat) select the first and last filtered commands identically to Home and End across unfiltered and filtered palettes while keeping the palette open and query unchanged, and Release yields None.
#[test]
fn r1084_253_pche_01_ctrl_home_and_ctrl_end_select_first_and_last_like_home_and_end() {
    for code in [KeyCode::Home, KeyCode::End] {
        assert_eq!(
            decode_event(&Event::Key(KeyEvent::new_with_kind(
                code,
                KeyModifiers::CONTROL,
                KeyEventKind::Release,
            ))),
            None
        );
    }

    let doc = "alpha line\nbeta line\ngamma line\n";
    for query in ["", "tab", "save"] {
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            let ctrl_home = decoded_key(KeyCode::Home, KeyModifiers::CONTROL, kind, "ctrl+home");
            let ctrl_end = decoded_key(KeyCode::End, KeyModifiers::CONTROL, kind, "ctrl+end");
            let home = decoded_key(KeyCode::Home, KeyModifiers::NONE, kind, "home");
            let end = decoded_key(KeyCode::End, KeyModifiers::NONE, kind, "end");

            let (mut app, _dir) = prepare_dirty_app(doc);
            let (mut twin, _twin_dir) = prepare_dirty_app(doc);
            for target in [&mut app, &mut twin] {
                target.handle_key("ctrl+p");
                if !query.is_empty() {
                    type_query(target, query);
                }
                assert!(target.command_palette.filtered_commands().len() >= 2);
                target.handle_key("down");
                assert_eq!(selected_index(&target.command_palette), Some(1));
            }

            let count = app.command_palette.filtered_commands().len();
            let first_id = app.command_palette.filtered_commands()[0].id.clone();
            let last_id = app.command_palette.filtered_commands()[count - 1]
                .id
                .clone();

            app.handle_key(&ctrl_end);
            twin.handle_key(&end);
            assert!(app.command_palette.is_open());
            assert_eq!(app.command_palette.query(), query);
            assert_eq!(selected_index(&app.command_palette), Some(count - 1));
            assert_eq!(
                selected_index(&app.command_palette),
                selected_index(&twin.command_palette)
            );
            assert_eq!(
                app.command_palette
                    .selected_command()
                    .map(|c| c.id.as_str()),
                Some(last_id.as_str())
            );

            // Idempotent at bottom edge.
            app.handle_key(&ctrl_end);
            assert_eq!(selected_index(&app.command_palette), Some(count - 1));

            app.handle_key(&ctrl_home);
            twin.handle_key(&home);
            assert!(app.command_palette.is_open());
            assert_eq!(app.command_palette.query(), query);
            assert_eq!(selected_index(&app.command_palette), Some(0));
            assert_eq!(
                selected_index(&app.command_palette),
                selected_index(&twin.command_palette)
            );
            assert_eq!(
                app.command_palette
                    .selected_command()
                    .map(|c| c.id.as_str()),
                Some(first_id.as_str())
            );

            // Idempotent at top edge.
            app.handle_key(&ctrl_home);
            assert_eq!(selected_index(&app.command_palette), Some(0));
        }
    }
}

// mutant: crates/editxr-app/src/editor.rs::handle_command_palette_key (mutating document/history/query, panicking on empty filtered_commands, or bypassing !palette_fits on ctrl+home/ctrl+end fails this test).
// traceability: untraced - R1084-253-PCHE-02 (#253) Ctrl+Home and Ctrl+End preserve document bytes, revisions, dirty flag, caret, selection, clipboard, and full History, act as a safe no-op on empty filtered_commands, and remain blocked with the resize notification when !palette_fits.
#[test]
fn r1084_253_pche_02_preserves_state_empty_filter_noop_and_small_viewport_guard() {
    let doc = "first line\nsecond line\nthird line\n";
    let (mut app, _dir) = prepare_dirty_app(doc);
    let before = snapshot_editor(&app);
    assert!(before.dirty);
    assert!(before.clipboard.is_some());
    assert!(!before.history.applied().is_empty());
    assert!(!before.history.redoable().is_empty());

    // 1. Open palette navigation preserves full EditorSnapshot and query.
    app.handle_key("ctrl+p");
    type_query(&mut app, "file");
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let ctrl_end = decoded_key(KeyCode::End, KeyModifiers::CONTROL, kind, "ctrl+end");
        let ctrl_home = decoded_key(KeyCode::Home, KeyModifiers::CONTROL, kind, "ctrl+home");
        app.handle_key(&ctrl_end);
        assert_eq!(app.command_palette.query(), "file");
        assert_eq!(snapshot_editor(&app), before);
        app.handle_key(&ctrl_home);
        assert_eq!(app.command_palette.query(), "file");
        assert_eq!(snapshot_editor(&app), before);
    }

    // 2. Empty filtered_commands() is a safe no-op on Ctrl+Home and Ctrl+End.
    app.command_palette.set_query("zzzz-no-match");
    assert!(app.command_palette.filtered_commands().is_empty());
    for key in ["ctrl+home", "ctrl+end"] {
        app.handle_key(key);
        assert!(app.command_palette.is_open());
        assert_eq!(app.command_palette.query(), "zzzz-no-match");
        assert!(app.command_palette.selected_command().is_none());
        assert_eq!(snapshot_editor(&app), before);
    }

    // 3. Small viewport below palette_fits blocks Ctrl+Home and Ctrl+End with resize notice.
    app.command_palette.set_query("");
    app.handle_key("down");
    assert_eq!(selected_index(&app.command_palette), Some(1));
    app.viewport = (20, 4);
    assert!(!palette_fits(app.viewport.0, app.viewport.1));
    for key in ["ctrl+end", "ctrl+home"] {
        app.notification = None;
        app.handle_key(key);
        assert!(app.command_palette.is_open());
        assert_eq!(selected_index(&app.command_palette), Some(1));
        assert_eq!(
            app.notification.as_deref(),
            Some("Enlarge the terminal to use the palette (Esc closes)")
        );
        assert_eq!(snapshot_editor(&app), before);
    }
}

// mutant: crates/editxr-app/src/editor.rs::handle_command_palette_key (claiming ctrl+home/ctrl+end when closed or failing to select the edge command executed by Enter fails this test).
// traceability: untraced - R1084-253-PCHE-03 (#253) closed Command Palette preserves buffer start/end Ctrl+Home and Ctrl+End caret motion, and Enter after Ctrl+Home/Ctrl+End executes the selected edge command.
#[test]
fn r1084_253_pche_03_closed_palette_buffer_motion_and_enter_executes_edge_command() {
    let ctrl_home = decoded_key(
        KeyCode::Home,
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+home",
    );
    let ctrl_end = decoded_key(
        KeyCode::End,
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+end",
    );

    // 1. Closed palette: Ctrl+End moves caret to buffer end, Ctrl+Home moves caret to (0, 0).
    let (mut app, _dir) = create_test_app("alpha\nbeta\ngamma");
    app.viewport = (80, 24);
    assert!(!app.command_palette.is_open());
    app.handle_key(&ctrl_end);
    assert!(!app.command_palette.is_open());
    assert_eq!((app.cursor_row, app.cursor_col), (2, 5));
    app.handle_key(&ctrl_home);
    assert!(!app.command_palette.is_open());
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));

    // 2. Open filtered palette ("save" -> ["file.save", "file.save_as"]):
    //    Ctrl+End selects "file.save_as" and Enter opens Save As.
    app.handle_key("!");
    assert_ne!(
        app.editor_state.document.revision(),
        app.editor_state.document.saved_revision()
    );
    app.handle_key("ctrl+p");
    type_query(&mut app, "save");
    assert_eq!(
        app.command_palette
            .selected_command()
            .map(|c| c.id.as_str()),
        Some("file.save")
    );
    app.handle_key(&ctrl_end);
    assert_eq!(
        app.command_palette
            .selected_command()
            .map(|c| c.id.as_str()),
        Some("file.save_as")
    );
    app.handle_key("enter");
    assert!(!app.command_palette.is_open());
    assert_eq!(app.save_as_destination.as_deref(), Some(""));
    app.handle_key("esc");
    assert!(app.save_as_destination.is_none());

    // 3. Reopen with query "save", move to "file.save_as", Ctrl+Home selects "file.save",
    //    and Enter executes file.save.
    app.handle_key("ctrl+p");
    type_query(&mut app, "save");
    app.handle_key(&ctrl_end);
    assert_eq!(
        app.command_palette
            .selected_command()
            .map(|c| c.id.as_str()),
        Some("file.save_as")
    );
    app.handle_key(&ctrl_home);
    assert_eq!(
        app.command_palette
            .selected_command()
            .map(|c| c.id.as_str()),
        Some("file.save")
    );
    app.handle_key("enter");
    assert!(!app.command_palette.is_open());
    assert!(app.save_as_destination.is_none());
}
