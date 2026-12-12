//! R1074-253-PACG-01..03: Ctrl+G cancels the Command Palette with Escape-equivalent
//! cleanup (including viewports below `palette_fits` and empty filtered results)
//! without executing the selected command or mutating editor state/history, while
//! preserving printable `g`, closed-palette Insert Image Ctrl+G, and higher-priority owners.

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::*;

#[derive(Debug, PartialEq, Eq)]
struct PaletteSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    dirty: bool,
    caret: (usize, usize),
    byte_offset: usize,
    selection: (Option<usize>, Option<usize>),
    scroll: usize,
    undo_depth: usize,
    redo_depth: usize,
    notification: Option<String>,
    palette_open: bool,
    save_as_destination: Option<String>,
    save_as_modal_open: bool,
}

fn snapshot(app: &EditorApp) -> PaletteSnapshot {
    let rev = app.editor_state.document.revision().get();
    let saved = app.editor_state.document.saved_revision().get();
    PaletteSnapshot {
        bytes: app.document_bytes(),
        revision: rev,
        saved_revision: saved,
        dirty: rev != saved,
        caret: (app.cursor_row, app.cursor_col),
        byte_offset: app.current_byte_offset(),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        scroll: app.scroll_offset,
        undo_depth: app.editor_state.document.history().applied().len(),
        redo_depth: app.editor_state.document.history().redoable().len(),
        notification: app.notification.clone(),
        palette_open: app.command_palette.is_open(),
        save_as_destination: app.save_as_destination.clone(),
        save_as_modal_open: app.editor_state.save_as_modal.is_some(),
    }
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

// mutant: crates/editxr-app/src/editor.rs::handle_command_palette_key (ignoring "ctrl+g" in the cancellation arm or omitting "ctrl+g" from the !palette_fits small-terminal guard fails this test).
// traceability: untraced - R1074-253-PACG-01 (#253) decoded Ctrl+G (Press and Repeat) cancels the Command Palette with Escape-equivalent cleanup across empty query, highlighted file.save_as, empty filtered results, and 20x4 small viewports below palette_fits.
#[test]
fn r1074_253_pacg_01_cancel() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None
    );

    assert!(palette_fits(80, 24), "80x24 must satisfy palette_fits");
    assert!(
        !palette_fits(20, 4),
        "20x4 boundary fixture must be below palette_fits"
    );

    let doc = "Alpha line\nBeta line\n";
    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");

    for viewport in [(80u16, 24u16), (20u16, 4u16)] {
        for scenario in ["empty_query", "save_as_highlighted", "empty_filtered"] {
            for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
                let cancel_key =
                    decoded_key(KeyCode::Char('g'), KeyModifiers::CONTROL, kind, "ctrl+g");
                let (mut alias_app, _alias_dir) = create_test_app(doc);
                let (mut ref_app, _ref_dir) = create_test_app(doc);

                for app in [&mut alias_app, &mut ref_app] {
                    app.viewport = (80, 24);
                    app.handle_key("ctrl+p");
                    assert!(app.command_palette.is_open());

                    match scenario {
                        "empty_query" => {
                            assert_eq!(app.command_palette.query(), "");
                            assert!(!app.command_palette.filtered_commands().is_empty());
                        }
                        "save_as_highlighted" => {
                            type_query(app, "save");
                            app.handle_key("down");
                            let selected = app
                                .command_palette
                                .selected_command()
                                .expect("save query must have a selected command");
                            assert_eq!(selected.id, "file.save_as");
                            assert!(selected.is_enabled);
                        }
                        "empty_filtered" => {
                            type_query(app, "zzzz-no-match");
                            assert!(
                                app.command_palette.filtered_commands().is_empty(),
                                "zzzz-no-match must produce an empty filtered result"
                            );
                        }
                        _ => unreachable!(),
                    }

                    app.viewport = viewport;
                    if !palette_fits(viewport.0, viewport.1) {
                        // In a small terminal below palette_fits, Enter is refused unseen.
                        app.handle_key("enter");
                        assert!(
                            app.command_palette.is_open(),
                            "Enter in 20x4 viewport must not close or execute"
                        );
                        assert!(
                            app.save_as_destination.is_none(),
                            "Enter in 20x4 viewport must not open Save As"
                        );
                        assert_eq!(
                            app.notification.as_deref(),
                            Some("Enlarge the terminal to use the palette (Esc closes)")
                        );
                    }
                }

                alias_app.handle_key(&cancel_key);
                ref_app.handle_key(&esc_key);

                assert!(
                    !alias_app.command_palette.is_open(),
                    "Ctrl+G must close Command Palette (viewport={viewport:?}, scenario={scenario})"
                );
                assert!(
                    alias_app.notification.is_none(),
                    "Ctrl+G must clear palette notification (viewport={viewport:?}, scenario={scenario})"
                );
                assert!(
                    alias_app.save_as_destination.is_none(),
                    "Ctrl+G must not execute file.save_as (viewport={viewport:?}, scenario={scenario})"
                );
                assert_eq!(
                    snapshot(&alias_app),
                    snapshot(&ref_app),
                    "Ctrl+G cancellation state must match Esc (viewport={viewport:?}, scenario={scenario})"
                );
            }
        }
    }
}

// mutant: crates/editxr-app/src/editor.rs::handle_command_palette_key (executing the selected palette command on "ctrl+g" opens Save As and mutates state, failing this test).
// traceability: untraced - R1074-253-PACG-02 (#253) Ctrl+G cancellation with query `save` and enabled `file.save_as` highlighted preserves document bytes, revision, dirty state, path, caret, selection, and undo/redo history without opening Save As, while retaining Ctrl+C, Enter, typing, Tab, and page navigation.
#[test]
fn r1074_253_pacg_02_no_action() {
    let cancel_key = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
    );

    let (mut app, _dir) = create_test_app("first line\nmiddle line\nthird line\n");
    // Build dirty state and both undo and redo history on the middle line.
    app.handle_key("down");
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    app.cursor_row = 1;
    app.cursor_col = 4;
    app.selection_anchor_row = Some(1);
    app.selection_anchor_col = Some(7);
    app.notification = None;

    let before = snapshot(&app);
    let path_before: Option<PathBuf> = app.session.resolved_path_opt().map(Path::to_path_buf);
    assert!(before.dirty, "expected dirty document state");
    assert!(before.undo_depth > 0);
    assert!(before.redo_depth > 0);
    assert!(before.selection.0.is_some());

    // Open the palette with query "save" and highlight the enabled "file.save_as" command.
    app.handle_key("ctrl+p");
    type_query(&mut app, "save");
    app.handle_key("down");
    let selected = app
        .command_palette
        .selected_command()
        .expect("file.save_as must be selectable");
    assert_eq!(selected.id, "file.save_as");
    assert!(selected.is_enabled);

    app.handle_key(&cancel_key);

    assert!(!app.command_palette.is_open());
    assert!(app.notification.is_none());
    assert!(
        app.save_as_destination.is_none(),
        "Ctrl+G must not execute file.save_as"
    );
    assert!(
        app.editor_state.save_as_modal.is_none(),
        "Ctrl+G must not raise save_as_modal"
    );
    assert_eq!(
        app.session.resolved_path_opt().map(Path::to_path_buf),
        path_before
    );
    assert_eq!(
        snapshot(&app),
        before,
        "Ctrl+G cancellation must preserve document, revision, caret, selection, and history"
    );

    // Retain Tab, page navigation, Ctrl+C, and Enter behavior when reopening the palette.
    app.handle_key("ctrl+p");
    let first_id = app
        .command_palette
        .selected_command()
        .map(|c| c.id.clone())
        .expect("first command");
    app.handle_key("tab");
    let second_id = app
        .command_palette
        .selected_command()
        .map(|c| c.id.clone())
        .expect("second command");
    assert_ne!(second_id, first_id, "Tab must advance palette selection");
    app.handle_key("pagedown");
    let paged_id = app
        .command_palette
        .selected_command()
        .map(|c| c.id.clone())
        .expect("paged command");
    assert_ne!(paged_id, second_id, "PageDown must page palette selection");
    app.handle_key("pageup");
    assert_eq!(
        app.command_palette
            .selected_command()
            .map(|c| c.id.as_str()),
        Some(second_id.as_str()),
        "PageUp must return to the prior selection"
    );
    app.handle_key("ctrl+c");
    assert!(
        !app.command_palette.is_open(),
        "Ctrl+C must still cancel the palette"
    );

    app.handle_key("ctrl+p");
    type_query(&mut app, "save as");
    assert_eq!(
        app.command_palette
            .selected_command()
            .map(|c| c.id.as_str()),
        Some("file.save_as")
    );
    app.handle_key("enter");
    assert!(!app.command_palette.is_open());
    assert_eq!(
        app.save_as_destination.as_deref(),
        Some(""),
        "Enter on file.save_as must still open Save As"
    );
}

// mutant: crates/editxr-app/src/editor.rs::handle_command_palette_key (cancelling on ordinary printable "g" while the palette owns input fails this test).
// traceability: untraced - R1074-253-PACG-03 (#253) ordinary printable `g` appends to the palette query, closed palette preserves ordinary Insert Image Ctrl+G, and higher-priority owners shield the palette from Ctrl+G.
#[test]
fn r1074_253_pacg_03_owner_route() {
    let cancel_key = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
    );
    let plain_g = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "g",
    );

    // 1. Ordinary printable `g` while the palette is open types 'g' into the query instead of cancelling.
    let (mut type_app, _type_dir) = create_test_app("Alpha\n");
    type_app.handle_key("ctrl+p");
    type_query(&mut type_app, "ima");
    type_app.handle_key(&plain_g);
    assert!(
        type_app.command_palette.is_open(),
        "ordinary printable g must not close the Command Palette"
    );
    assert_eq!(
        type_app.command_palette.query(),
        "imag",
        "ordinary printable g must append to the Command Palette query"
    );

    // 2. Closed palette: owner gate is false and untouched before full-route dispatch.
    let (mut closed_app, _closed_dir) = create_test_app("Alpha\nBeta\n");
    closed_app.notification = Some("keep-me".into());
    let closed_before = snapshot(&closed_app);
    assert!(
        !closed_app.command_palette.is_open() && !closed_app.modal_owns_input(),
        "closed Command Palette must not claim modal input ownership"
    );
    assert_eq!(snapshot(&closed_app), closed_before);

    // 3. Closed palette full-route Ctrl+G preserves ordinary Insert Image behavior (matching Ctrl+Shift+I).
    let (mut fallback_app, _fallback_dir) = create_test_app("Alpha\nBeta\n");
    let (mut primary_app, _primary_dir) = create_test_app("Alpha\nBeta\n");
    let _ = fallback_app.render_frame(80, 24);
    let _ = primary_app.render_frame(80, 24);
    fallback_app.cursor_row = 1;
    primary_app.cursor_row = 1;

    fallback_app.handle_key(&cancel_key);
    primary_app.handle_key("ctrl+shift+i");
    assert!(!fallback_app.command_palette.is_open());
    assert_eq!(fallback_app.document_bytes(), primary_app.document_bytes());
    assert!(
        String::from_utf8(fallback_app.document_bytes())
            .expect("UTF-8")
            .contains("![image]("),
        "closed-palette Ctrl+G must run ordinary Insert Image"
    );
    assert_eq!(
        fallback_app.editor_state.document.revision(),
        primary_app.editor_state.document.revision()
    );
    assert_eq!(fallback_app.notification, primary_app.notification);

    // 4. Higher-priority owner (context menu at priority 0a, and intent input at priority 2)
    //    above an open Command Palette consumes Ctrl+G and leaves the palette unchanged.
    let (mut layered_app, _layered_dir) = create_test_app("Alpha\nBeta\n");
    layered_app.handle_key("shift+f10");
    assert!(
        layered_app.context_menu.is_some(),
        "context menu must open on shift+f10"
    );
    layered_app.open_command_palette();
    layered_app.command_palette.set_query("save");
    let layered_bytes = layered_app.document_bytes();
    let layered_rev = layered_app.editor_state.document.revision().get();

    layered_app.handle_key(&cancel_key);
    assert!(
        layered_app.context_menu.is_none(),
        "higher-priority context menu must consume Ctrl+G first"
    );
    assert!(
        layered_app.command_palette.is_open(),
        "Command Palette underneath higher-priority context menu must remain open"
    );
    assert_eq!(layered_app.command_palette.query(), "save");

    layered_app.intent_input_active = true;
    layered_app.intent_prompt_buffer = "rewrite".into();
    layered_app.handle_key(&cancel_key);
    assert!(
        layered_app.command_palette.is_open(),
        "Command Palette underneath higher-priority intent prompt must remain open"
    );
    assert_eq!(layered_app.command_palette.query(), "save");
    assert_eq!(layered_app.document_bytes(), layered_bytes);
    assert_eq!(
        layered_app.editor_state.document.revision().get(),
        layered_rev
    );
}
