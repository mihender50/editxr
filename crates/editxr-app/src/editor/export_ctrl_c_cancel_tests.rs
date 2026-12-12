//! R1084-664-EXCC-01..03: `Ctrl+C` cancels the Export prompt (`ExportFormat::Pdf`
//! and `ExportFormat::Docx`) identically to `Esc` and `Ctrl+G` without starting
//! an export job, creating any artifact, or mutating document, clipboard, or
//! history state, while preserving printable `'c'`, closed-prompt `Ctrl+C`
//! selection copy, and higher-priority owner (`CommandPalette`, `DirtyExit`)
//! shielding.

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::export::ExportFormat;
use editxr_core::state::{DirtyExit, ExitPhase};
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::*;

#[derive(Debug, PartialEq, Eq)]
struct ExportCancelSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    dirty: bool,
    caret: (usize, usize),
    byte_offset: usize,
    selection: (Option<usize>, Option<usize>),
    scroll: usize,
    clipboard: Option<String>,
    undo_depth: usize,
    redo_depth: usize,
    notification: Option<String>,
    export_prompt: Option<(ExportFormat, String)>,
    worker_busy: bool,
    has_receipt: bool,
}

fn snapshot(app: &EditorApp) -> ExportCancelSnapshot {
    let rev = app.editor_state.document.revision().get();
    let saved = app.editor_state.document.saved_revision().get();
    ExportCancelSnapshot {
        bytes: app.document_bytes(),
        revision: rev,
        saved_revision: saved,
        dirty: rev != saved,
        caret: (app.cursor_row, app.cursor_col),
        byte_offset: app.current_byte_offset(),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        scroll: app.scroll_offset,
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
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

// mutant: crates/editxr-app/src/editor.rs::handle_export_key (M1 omit "ctrl+c" from cancel alias; M2 map "ctrl+c" to "enter").
// traceability: untraced - R1084-664-EXCC-01 (#664) decoded Ctrl+C (Press and Repeat) cancels PDF and DOCX Export prompts identically to Esc and Ctrl+G across empty and typed destinations without invoking start_export; Release yields None.
#[test]
fn r1084_664_excc_01_ctrl_c_cancels_export_prompt_like_esc_and_ctrl_g() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None
    );

    let doc = "# Export Title\n\nBody with café 界 text.\n";
    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");
    let emacs_cancel_key = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
    );

    for format in [ExportFormat::Pdf, ExportFormat::Docx] {
        for destination in ["", "fixture/export-文"] {
            for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
                let cancel_key =
                    decoded_key(KeyCode::Char('c'), KeyModifiers::CONTROL, kind, "ctrl+c");
                let (mut ctrl_c_app, _ctrl_c_dir) = create_test_app(doc);
                let (mut esc_app, _esc_dir) = create_test_app(doc);
                let (mut emacs_app, _emacs_dir) = create_test_app(doc);

                for app in [&mut ctrl_c_app, &mut esc_app, &mut emacs_app] {
                    app.cursor_row = 2;
                    app.cursor_col = 3;
                    app.clipboard.set_internal_buffer("seeded-clip");
                    app.open_export_prompt(format);
                    assert_eq!(app.export_prompt, Some((format, String::new())));
                    if !destination.is_empty() {
                        type_destination(app, destination);
                        assert_eq!(app.export_prompt, Some((format, destination.to_string())));
                    }
                }

                ctrl_c_app.handle_key(&cancel_key);
                esc_app.handle_key(&esc_key);
                emacs_app.handle_key(&emacs_cancel_key);

                assert!(
                    ctrl_c_app.export_prompt.is_none(),
                    "Ctrl+C ({kind:?}) must close Export prompt (format={format:?}, destination={destination:?})"
                );
                assert_eq!(
                    ctrl_c_app.notification.as_deref(),
                    Some("Export cancelled"),
                    "Ctrl+C ({kind:?}) must set Export cancelled notice"
                );
                assert!(
                    !ctrl_c_app.export_worker.is_busy(),
                    "Ctrl+C must leave export worker idle"
                );
                assert!(
                    ctrl_c_app.last_export_receipt.is_none(),
                    "Ctrl+C must not record an export receipt"
                );
                assert_eq!(
                    snapshot(&ctrl_c_app),
                    snapshot(&esc_app),
                    "Ctrl+C cancellation must match Esc twin (format={format:?}, destination={destination:?})"
                );
                assert_eq!(
                    snapshot(&ctrl_c_app),
                    snapshot(&emacs_app),
                    "Ctrl+C cancellation must match Ctrl+G twin (format={format:?}, destination={destination:?})"
                );
            }
        }
    }
}

// mutant: crates/editxr-app/src/editor.rs::handle_export_key (M1 omit "ctrl+c" from cancel alias; M2 map "ctrl+c" to "enter").
// traceability: untraced - R1084-664-EXCC-02 (#664) Ctrl+C cancellation preserves document bytes, revision, saved revision, dirty flag, caret, selection, seeded clipboard, and full History without creating any exported artifact.
#[test]
fn r1084_664_excc_02_ctrl_c_cancel_preserves_document_clipboard_history_and_disk() {
    let ctrl_c_key = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+c",
    );

    let (mut app, dir) = create_test_app("# Heading café\nmiddle 界 line\nthird line\n");
    app.handle_key("down");
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    app.cursor_row = 1;
    app.cursor_col = 4;
    app.selection_anchor_row = Some(1);
    app.selection_anchor_col = Some(7);
    app.clipboard.set_internal_buffer("keep-seeded-clipboard");
    app.notification = None;

    let mut expected_after = snapshot(&app);
    expected_after.notification = Some("Export cancelled".into());
    let path_before: Option<PathBuf> = app.session.resolved_path_opt().map(Path::to_path_buf);
    let identity_before = app.session.identity_opt();
    let path_key_before = app.editor_state.path_key.clone();
    let bytes_before = app.document_bytes();

    assert!(expected_after.dirty, "fixture must start dirty");
    assert!(expected_after.undo_depth > 0);
    assert!(expected_after.redo_depth > 0);
    assert!(expected_after.selection.0.is_some());
    assert_eq!(
        expected_after.clipboard.as_deref(),
        Some("keep-seeded-clipboard")
    );

    // 1. Empty destination boundary: cancels cleanly instead of "Export needs a destination".
    for format in [ExportFormat::Pdf, ExportFormat::Docx] {
        app.open_export_prompt(format);
        assert_eq!(app.export_prompt, Some((format, String::new())));
        app.handle_key(&ctrl_c_key);
        assert!(app.export_prompt.is_none());
        assert_eq!(app.notification.as_deref(), Some("Export cancelled"));
        assert!(!app.export_worker.is_busy());
        assert!(app.last_export_receipt.is_none());
        assert_eq!(
            app.clipboard.internal_buffer(),
            Some("keep-seeded-clipboard"),
            "Ctrl+C while Export owns input must not overwrite seeded clipboard"
        );
        assert_eq!(snapshot(&app), expected_after);
    }

    // 2. Nonempty Unicode destination under private ScratchDir: no export launched, no file on disk.
    for (format, file_name) in [
        (ExportFormat::Pdf, "export-ctrl-c-文.pdf"),
        (ExportFormat::Docx, "export-ctrl-c-文.docx"),
    ] {
        let dest = dir.path().join(file_name);
        let dest_str = dest.to_str().expect("UTF-8 temp path");
        assert!(!dest.exists());

        app.open_export_prompt(format);
        type_destination(&mut app, dest_str);
        assert_eq!(app.export_prompt, Some((format, dest_str.to_string())));

        app.handle_key(&ctrl_c_key);
        app.drain_export_worker();

        assert!(app.export_prompt.is_none());
        assert_eq!(app.notification.as_deref(), Some("Export cancelled"));
        assert!(!app.export_worker.is_busy());
        assert!(app.last_export_receipt.is_none());
        assert!(
            !dest.exists(),
            "Ctrl+C cancellation must not create export artifact {dest:?}"
        );
        assert_eq!(
            app.session.resolved_path_opt().map(Path::to_path_buf),
            path_before
        );
        assert_eq!(app.session.identity_opt(), identity_before);
        assert_eq!(app.editor_state.path_key, path_key_before);
        assert_eq!(
            app.clipboard.internal_buffer(),
            Some("keep-seeded-clipboard")
        );
        assert_eq!(snapshot(&app), expected_after);
    }

    // 3. Full undo/redo history replays identically after cancellation.
    app.handle_key("ctrl+y");
    assert_ne!(app.document_bytes(), bytes_before);
    app.handle_key("ctrl+z");
    assert_eq!(app.document_bytes(), bytes_before);
}

// mutant: crates/editxr-app/src/editor.rs::handle_export_key (M3 map "c" to "esc" fails printable-c destination typing).
// traceability: untraced - R1084-664-EXCC-03 (#664) printable "c" appends to Export destination, closed-prompt Ctrl+C preserves editor selection copy, and higher-priority CommandPalette and DirtyExit shield open Export.
#[test]
fn r1084_664_excc_03_printable_c_closed_copy_and_higher_priority_shielding() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('c'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ))),
        None
    );

    let ctrl_c_key = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+c",
    );

    // 1. Ordinary printable "c" (Press and Repeat) appends 'c' to Export destination rather than cancelling.
    for format in [ExportFormat::Pdf, ExportFormat::Docx] {
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            let plain_c = decoded_key(KeyCode::Char('c'), KeyModifiers::NONE, kind, "c");
            let (mut type_app, _type_dir) = create_test_app("sample\n");
            type_app.open_export_prompt(format);
            type_destination(&mut type_app, "out-do");
            type_app.handle_key(&plain_c);
            assert_eq!(
                type_app.export_prompt,
                Some((format, "out-doc".to_string())),
                "printable c ({kind:?}) must append to Export destination rather than cancel"
            );
            type_app.handle_key("backspace");
            assert_eq!(
                type_app.export_prompt,
                Some((format, "out-do".to_string())),
                "backspace must edit typed Export destination normally"
            );
            type_app.handle_key(&ctrl_c_key);
            assert!(
                type_app.export_prompt.is_none(),
                "Ctrl+C must close Export prompt after printable c typing"
            );
            assert_eq!(type_app.notification.as_deref(), Some("Export cancelled"));
            assert!(!type_app.export_worker.is_busy());
        }
    }

    // 2. Closed Export prompt: direct gate returns false and full-route Ctrl+C copies active selection.
    let (mut copy_app, _copy_dir) = create_test_app("hello world\n");
    let _ = copy_app.render_frame(80, 24);
    copy_app.clipboard.set_internal_buffer("old-clip");
    copy_app.cursor_row = 0;
    copy_app.cursor_col = 0;
    copy_app.selection_anchor_row = Some(0);
    copy_app.selection_anchor_col = Some(5);
    assert!(
        !copy_app.try_export_key(&ctrl_c_key),
        "closed Export must return false on ctrl+c"
    );
    copy_app.handle_key(&ctrl_c_key);
    assert!(copy_app.export_prompt.is_none());
    assert_eq!(
        copy_app.clipboard.internal_buffer(),
        Some("hello"),
        "closed-prompt Ctrl+C must copy active selection into clipboard"
    );

    // 3. Higher-priority owner: CommandPalette shields open Export prompt on Ctrl+C.
    let (mut pal_app, _pal_dir) = create_test_app("alpha\nbeta\n");
    let _ = pal_app.render_frame(80, 24);
    pal_app.open_export_prompt(ExportFormat::Pdf);
    type_destination(&mut pal_app, "fixture/export-文");
    pal_app.open_command_palette();
    pal_app.command_palette.set_query("Export");
    let pal_bytes = pal_app.document_bytes();
    let pal_rev = pal_app.editor_state.document.revision().get();

    pal_app.handle_key(&ctrl_c_key);
    assert!(!pal_app.command_palette.is_open());
    assert_eq!(
        pal_app.export_prompt,
        Some((ExportFormat::Pdf, "fixture/export-文".to_string())),
        "higher-priority CommandPalette must keep Export prompt intact on Ctrl+C"
    );
    assert!(!pal_app.export_worker.is_busy());
    assert_eq!(pal_app.document_bytes(), pal_bytes);
    assert_eq!(pal_app.editor_state.document.revision().get(), pal_rev);

    // 4. Higher-priority owner: DirtyExit shields open Export prompt on Ctrl+C.
    let (mut exit_app, _exit_dir) = create_test_app("alpha\nbeta\n");
    let _ = exit_app.render_frame(80, 24);
    exit_app.handle_key("x");
    assert!(!exit_app.editor_state.document.is_clean());
    exit_app.open_export_prompt(ExportFormat::Docx);
    type_destination(&mut exit_app, "fixture/export-文");
    exit_app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    let exit_bytes = exit_app.document_bytes();
    let exit_rev = exit_app.editor_state.document.revision().get();

    exit_app.handle_key(&ctrl_c_key);
    assert_eq!(exit_app.exit_phase, ExitPhase::Editing);
    assert_eq!(
        exit_app.export_prompt,
        Some((ExportFormat::Docx, "fixture/export-文".to_string())),
        "higher-priority DirtyExit must keep Export prompt intact on Ctrl+C"
    );
    assert!(!exit_app.export_worker.is_busy());
    assert_eq!(exit_app.document_bytes(), exit_bytes);
    assert_eq!(exit_app.editor_state.document.revision().get(), exit_rev);
}
