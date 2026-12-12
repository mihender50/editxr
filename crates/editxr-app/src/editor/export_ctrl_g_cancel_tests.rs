//! R1074-664-EXCG-01..03: Ctrl+G cancels the Export prompt (PDF and DOCX) with
//! Escape-equivalent cleanup without starting an export job or mutating editor
//! state, while preserving printable `g`, closed-prompt Insert Image Ctrl+G,
//! and higher-priority owners.

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::export::ExportFormat;
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::*;

#[derive(Debug, PartialEq, Eq)]
struct ExportSnapshot {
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
    export_prompt: Option<(ExportFormat, String)>,
    worker_busy: bool,
    has_receipt: bool,
}

fn snapshot(app: &EditorApp) -> ExportSnapshot {
    let rev = app.editor_state.document.revision().get();
    let saved = app.editor_state.document.saved_revision().get();
    ExportSnapshot {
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
        export_prompt: app.export_prompt.clone(),
        worker_busy: app.export_worker.is_busy(),
        has_receipt: app.last_export_receipt.is_some(),
    }
}

fn type_destination(app: &mut EditorApp, text: &str) {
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

// mutant: crates/editxr-app/src/editor.rs::handle_export_key (ignoring "ctrl+g" while Export owns input leaves export_prompt open, failing this test).
// traceability: untraced - R1074-664-EXCG-01 (#664) decoded Ctrl+G (Press and Repeat) cancels PDF and DOCX Export prompts with Escape-equivalent notice and cleanup across empty and Unicode/nonempty destinations.
#[test]
fn r1074_664_excg_01_cancel() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None
    );

    let doc = "# Export Title\n\nBody with café 界 text.\n";
    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");

    for format in [ExportFormat::Pdf, ExportFormat::Docx] {
        for destination in ["", "fixture/export-文"] {
            for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
                let cancel_key =
                    decoded_key(KeyCode::Char('g'), KeyModifiers::CONTROL, kind, "ctrl+g");
                let (mut alias_app, _alias_dir) = create_test_app(doc);
                let (mut ref_app, _ref_dir) = create_test_app(doc);

                for app in [&mut alias_app, &mut ref_app] {
                    app.cursor_row = 2;
                    app.cursor_col = 3;
                    app.open_export_prompt(format);
                    assert_eq!(app.export_prompt, Some((format, String::new())));
                    if !destination.is_empty() {
                        type_destination(app, destination);
                        // Exercise typing and backspace preservation before cancelling.
                        app.handle_key("x");
                        app.handle_key("backspace");
                        assert_eq!(app.export_prompt, Some((format, destination.to_string())));
                    }
                }

                alias_app.handle_key(&cancel_key);
                ref_app.handle_key(&esc_key);

                assert!(
                    alias_app.export_prompt.is_none(),
                    "Ctrl+G must close Export prompt (format={format:?}, destination={destination:?})"
                );
                assert_eq!(
                    alias_app.notification.as_deref(),
                    Some("Export cancelled"),
                    "Ctrl+G must set Escape-equivalent Export cancelled notice"
                );
                assert!(
                    !alias_app.export_worker.is_busy(),
                    "Ctrl+G must leave export worker idle"
                );
                assert!(
                    alias_app.last_export_receipt.is_none(),
                    "Ctrl+G must not record an export receipt"
                );
                assert_eq!(
                    snapshot(&alias_app),
                    snapshot(&ref_app),
                    "Ctrl+G cancellation state must match Esc (format={format:?}, destination={destination:?})"
                );
            }
        }
    }
}

// mutant: crates/editxr-app/src/editor.rs::handle_export_key (confirming/starting export on "ctrl+g" emits empty-destination error or launches an export job, failing this test).
// traceability: untraced - R1074-664-EXCG-02 (#664) Ctrl+G cancellation preserves document bytes, revision, dirty state, path/identity, caret, selection, scroll, and undo/redo history without starting an export or creating any artifact.
#[test]
fn r1074_664_excg_02_no_action() {
    let cancel_key = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
    );

    let (mut app, dir) = create_test_app("# Heading\nmiddle line\nthird line\n");
    // Build dirty state with both undo and redo history plus active selection.
    app.handle_key("down");
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    app.cursor_row = 1;
    app.cursor_col = 4;
    app.selection_anchor_row = Some(1);
    app.selection_anchor_col = Some(7);
    app.notification = None;

    let mut expected_after = snapshot(&app);
    expected_after.notification = Some("Export cancelled".into());
    let path_before: Option<PathBuf> = app.session.resolved_path_opt().map(Path::to_path_buf);
    let identity_before = app.session.identity_opt();
    let path_key_before = app.editor_state.path_key.clone();

    assert!(expected_after.dirty, "expected dirty document state");
    assert!(expected_after.undo_depth > 0);
    assert!(expected_after.redo_depth > 0);
    assert!(expected_after.selection.0.is_some());

    // 1. Boundary: empty destination cancels cleanly rather than emitting "Export needs a destination".
    for format in [ExportFormat::Pdf, ExportFormat::Docx] {
        app.open_export_prompt(format);
        assert_eq!(app.export_prompt, Some((format, String::new())));
        app.handle_key(&cancel_key);
        assert!(app.export_prompt.is_none());
        assert_eq!(app.notification.as_deref(), Some("Export cancelled"));
        assert!(!app.export_worker.is_busy());
        assert!(app.last_export_receipt.is_none());
        assert_eq!(snapshot(&app), expected_after);
    }

    // 2. Nonempty Unicode destination under private ScratchDir: cancels with idle worker and no artifact.
    for (format, file_name) in [
        (ExportFormat::Pdf, "export-文.pdf"),
        (ExportFormat::Docx, "export-文.docx"),
    ] {
        let dest = dir.path().join(file_name);
        let dest_str = dest.to_str().expect("UTF-8 temp path");
        assert!(!dest.exists());

        app.open_export_prompt(format);
        type_destination(&mut app, dest_str);
        assert_eq!(app.export_prompt, Some((format, dest_str.to_string())));

        app.handle_key(&cancel_key);
        app.drain_export_worker();

        assert!(app.export_prompt.is_none());
        assert_eq!(app.notification.as_deref(), Some("Export cancelled"));
        assert!(!app.export_worker.is_busy());
        assert!(app.last_export_receipt.is_none());
        assert!(
            !dest.exists(),
            "Ctrl+G cancellation must not create export artifact {dest:?}"
        );
        assert_eq!(
            app.session.resolved_path_opt().map(Path::to_path_buf),
            path_before
        );
        assert_eq!(app.session.identity_opt(), identity_before);
        assert_eq!(app.editor_state.path_key, path_key_before);
        assert_eq!(
            snapshot(&app),
            expected_after,
            "Ctrl+G cancellation must preserve editor, history, and worker state"
        );
    }
}

// mutant: crates/editxr-app/src/editor.rs::handle_export_key (cancelling on ordinary printable "g" while Export owns input fails this test).
// traceability: untraced - R1074-664-EXCG-03 (#664) printable `g` keeps typing into Export, closed Export returns false and preserves ordinary Insert Image Ctrl+G, and higher-priority owners shield Export.
#[test]
fn r1074_664_excg_03_owner_route() {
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

    // 1. Ordinary printable `g` while Export owns input appends 'g' and backspace edits normally.
    for format in [ExportFormat::Pdf, ExportFormat::Docx] {
        let (mut type_app, _type_dir) = create_test_app("sample\n");
        type_app.open_export_prompt(format);
        type_destination(&mut type_app, "out-lo");
        type_app.handle_key(&plain_g);
        assert_eq!(
            type_app.export_prompt,
            Some((format, "out-log".to_string())),
            "printable g must append to Export destination rather than cancel"
        );
        type_app.handle_key("backspace");
        assert_eq!(
            type_app.export_prompt,
            Some((format, "out-lo".to_string())),
            "backspace must remove typed character from Export destination"
        );
        assert!(!type_app.export_worker.is_busy());
    }

    // 2. Closed Export: direct owner gate returns false with no state change.
    let (mut closed_app, _closed_dir) = create_test_app("alpha\nbeta\n");
    closed_app.notification = Some("keep-me".into());
    let closed_before = snapshot(&closed_app);
    assert!(
        !closed_app.try_export_key(&cancel_key),
        "closed Export must return false on ctrl+g"
    );
    assert_eq!(snapshot(&closed_app), closed_before);

    // 3. Closed Export full-route Ctrl+G preserves ordinary Insert Image behavior (matching Ctrl+Shift+I).
    let (mut fallback_app, _fallback_dir) = create_test_app("alpha\nbeta\n");
    let (mut primary_app, _primary_dir) = create_test_app("alpha\nbeta\n");
    let _ = fallback_app.render_frame(80, 24);
    let _ = primary_app.render_frame(80, 24);
    fallback_app.cursor_row = 1;
    primary_app.cursor_row = 1;

    fallback_app.handle_key(&cancel_key);
    primary_app.handle_key("ctrl+shift+i");
    assert!(fallback_app.export_prompt.is_none());
    assert!(!fallback_app.export_worker.is_busy());
    assert_eq!(fallback_app.document_bytes(), primary_app.document_bytes());
    assert!(
        String::from_utf8(fallback_app.document_bytes())
            .expect("UTF-8")
            .contains("![image]("),
        "closed-Export Ctrl+G must run ordinary Insert Image"
    );
    assert_eq!(
        fallback_app.editor_state.document.revision(),
        primary_app.editor_state.document.revision()
    );
    assert_eq!(fallback_app.notification, primary_app.notification);

    // 4. Higher-priority owner (Command Palette) over open Export shields Export from Ctrl+G.
    let (mut pal_app, _pal_dir) = create_test_app("alpha\nbeta\n");
    pal_app.open_export_prompt(ExportFormat::Pdf);
    type_destination(&mut pal_app, "fixture/export-文");
    pal_app.open_command_palette();
    pal_app.command_palette.set_query("Export");
    let pal_bytes = pal_app.document_bytes();
    let pal_rev = pal_app.editor_state.document.revision().get();

    pal_app.handle_key(&cancel_key);
    // r1074-253-palette-ctrl-g-cancel: Command Palette cancels on Ctrl+G while shielding Export underneath.
    assert!(!pal_app.command_palette.is_open());
    assert_eq!(pal_app.command_palette.query(), "");
    assert_eq!(
        pal_app.export_prompt,
        Some((ExportFormat::Pdf, "fixture/export-文".to_string())),
        "higher-priority palette must keep Export prompt intact"
    );
    assert!(!pal_app.export_worker.is_busy());
    assert_eq!(pal_app.document_bytes(), pal_bytes);
    assert_eq!(pal_app.editor_state.document.revision().get(), pal_rev);
}
