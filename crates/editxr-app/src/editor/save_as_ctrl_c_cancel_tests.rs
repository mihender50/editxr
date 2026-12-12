//! R1085-253-SACC-01..03: `Ctrl+C` cancels the Save As prompt identically to
//! `Esc` and `Ctrl+G` without writing a file or rebinding the session path or
//! watcher, preserving document, clipboard, and history state, while keeping
//! printable `'c'` destination typing, closed-prompt `Ctrl+C` selection copy,
//! and higher-priority owner (`CommandPalette`, `DirtyExit`) shielding.

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{DirtyExit, ExitPhase};
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::*;

#[derive(Debug, PartialEq, Eq)]
struct SaveAsCancelSnapshot {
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
    save_as_destination: Option<String>,
}

fn snapshot(app: &EditorApp) -> SaveAsCancelSnapshot {
    let rev = app.editor_state.document.revision().get();
    let saved = app.editor_state.document.saved_revision().get();
    SaveAsCancelSnapshot {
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
        save_as_destination: app.save_as_destination.clone(),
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

// mutant: crates/editxr-app/src/editor.rs::handle_save_as_key (M1 omit "ctrl+c" from cancel alias; M2 map "ctrl+c" to "enter").
// traceability: untraced - R1085-253-SACC-01 (#253) decoded Ctrl+C (Press and Repeat) cancels Save As identically to Esc and Ctrl+G across empty and typed Unicode destinations without dispatching SaveAsChoice::Confirm; Release yields None.
#[test]
fn r1085_253_sacc_01_ctrl_c_cancels_save_as_like_esc_and_ctrl_g() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None
    );

    let doc = "alpha line\ncafé 文 middle\nomega line\n";
    let open_key = decoded_key(
        KeyCode::Char('S'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        KeyEventKind::Press,
        "ctrl+shift+s",
    );
    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");
    let emacs_cancel_key = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
    );

    for suffix in ["", "copy-文.md"] {
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            let cancel_key = decoded_key(KeyCode::Char('c'), KeyModifiers::CONTROL, kind, "ctrl+c");
            let (mut ctrl_c_app, ctrl_c_dir) = create_test_app(doc);
            let (mut esc_app, esc_dir) = create_test_app(doc);
            let (mut emacs_app, emacs_dir) = create_test_app(doc);

            let dests = [
                if suffix.is_empty() {
                    String::new()
                } else {
                    ctrl_c_dir
                        .path()
                        .join(suffix)
                        .to_string_lossy()
                        .into_owned()
                },
                if suffix.is_empty() {
                    String::new()
                } else {
                    esc_dir.path().join(suffix).to_string_lossy().into_owned()
                },
                if suffix.is_empty() {
                    String::new()
                } else {
                    emacs_dir.path().join(suffix).to_string_lossy().into_owned()
                },
            ];

            for (app, typed) in [
                (&mut ctrl_c_app, &dests[0]),
                (&mut esc_app, &dests[1]),
                (&mut emacs_app, &dests[2]),
            ] {
                app.cursor_row = 1;
                app.cursor_col = 3;
                app.clipboard.set_internal_buffer("seeded-clip");
                app.handle_key(&open_key);
                assert_eq!(app.save_as_destination.as_deref(), Some(""));
                if !typed.is_empty() {
                    type_destination(app, typed);
                    assert_eq!(app.save_as_destination.as_deref(), Some(typed.as_str()));
                }
            }

            ctrl_c_app.handle_key(&cancel_key);
            esc_app.handle_key(&esc_key);
            emacs_app.handle_key(&emacs_cancel_key);

            assert!(
                ctrl_c_app.save_as_destination.is_none(),
                "Ctrl+C ({kind:?}) must close Save As prompt (suffix={suffix:?})"
            );
            assert_eq!(
                ctrl_c_app.notification.as_deref(),
                Some("Save As cancelled"),
                "Ctrl+C ({kind:?}) must set Save As cancelled notice"
            );
            if !suffix.is_empty() {
                assert!(
                    !ctrl_c_dir.path().join(suffix).exists(),
                    "Ctrl+C cancel must not write destination file"
                );
            }
            assert_eq!(
                snapshot(&ctrl_c_app),
                snapshot(&esc_app),
                "Ctrl+C cancellation must match Esc twin (suffix={suffix:?})"
            );
            assert_eq!(
                snapshot(&ctrl_c_app),
                snapshot(&emacs_app),
                "Ctrl+C cancellation must match Ctrl+G twin (suffix={suffix:?})"
            );
        }
    }
}

// mutant: crates/editxr-app/src/editor.rs::handle_save_as_key (M1 omit "ctrl+c" from cancel alias; M2 map "ctrl+c" to "enter").
// traceability: untraced - R1085-253-SACC-02 (#253) Ctrl+C cancellation writes no file and preserves resolved path, disk identity, path_key, document bytes, revision, saved revision, dirty flag, caret, selection, seeded clipboard, and full History.
#[test]
fn r1085_253_sacc_02_ctrl_c_cancel_preserves_path_document_clipboard_history_and_disk() {
    let open_key = decoded_key(
        KeyCode::Char('S'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        KeyEventKind::Press,
        "ctrl+shift+s",
    );
    let cancel_key = decoded_key(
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
    expected_after.notification = Some("Save As cancelled".into());
    let path_before: Option<PathBuf> = app.session.resolved_path_opt().map(Path::to_path_buf);
    let identity_before = app.session.identity_opt();
    let disk_identity_before = app.editor_state.disk_identity;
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

    // 1. Empty destination boundary: cancels cleanly instead of "Save As needs a destination".
    app.handle_key(&open_key);
    assert_eq!(app.save_as_destination.as_deref(), Some(""));
    app.handle_key(&cancel_key);
    assert!(app.save_as_destination.is_none());
    assert_eq!(app.notification.as_deref(), Some("Save As cancelled"));
    assert_eq!(
        app.clipboard.internal_buffer(),
        Some("keep-seeded-clipboard"),
        "Ctrl+C while Save As owns input must not overwrite seeded clipboard"
    );
    assert_eq!(snapshot(&app), expected_after);

    // 2. Nonempty writable Unicode destination under private ScratchDir: no file created, no path rebind.
    let dest = dir.path().join("save-as-ctrl-c-文.md");
    let dest_str = dest.to_str().expect("UTF-8 temp path");
    assert!(!dest.exists());

    app.handle_key(&open_key);
    type_destination(&mut app, dest_str);
    assert_eq!(app.save_as_destination.as_deref(), Some(dest_str));

    app.handle_key(&cancel_key);
    assert!(app.save_as_destination.is_none());
    assert_eq!(app.notification.as_deref(), Some("Save As cancelled"));
    assert!(
        !dest.exists(),
        "Ctrl+C cancellation must not create Save As target {dest:?}"
    );
    assert_eq!(
        app.session.resolved_path_opt().map(Path::to_path_buf),
        path_before
    );
    assert_eq!(app.session.identity_opt(), identity_before);
    assert_eq!(app.editor_state.disk_identity, disk_identity_before);
    assert_eq!(app.editor_state.path_key, path_key_before);
    assert_eq!(
        app.clipboard.internal_buffer(),
        Some("keep-seeded-clipboard")
    );
    assert_eq!(snapshot(&app), expected_after);

    // 3. Full undo/redo history replays identically after cancellation.
    app.handle_key("ctrl+y");
    assert_ne!(app.document_bytes(), bytes_before);
    app.handle_key("ctrl+z");
    assert_eq!(app.document_bytes(), bytes_before);
}

fn assert_higher_priority_owners_shield_save_as(open_key: &str, cancel_key: &str) {
    // Higher-priority owner: CommandPalette shields open Save As prompt on Ctrl+C.
    let (mut pal_app, _pal_dir) = create_test_app("alpha\nbeta\n");
    let _ = pal_app.render_frame(80, 24);
    pal_app.handle_key(open_key);
    type_destination(&mut pal_app, "fixture/save-文.md");
    pal_app.open_command_palette();
    pal_app.command_palette.set_query("Save");
    let pal_bytes = pal_app.document_bytes();
    let pal_rev = pal_app.editor_state.document.revision().get();

    pal_app.handle_key(cancel_key);
    assert!(!pal_app.command_palette.is_open());
    assert_eq!(
        pal_app.save_as_destination.as_deref(),
        Some("fixture/save-文.md"),
        "higher-priority CommandPalette must keep Save As prompt intact on Ctrl+C"
    );
    assert_eq!(pal_app.document_bytes(), pal_bytes);
    assert_eq!(pal_app.editor_state.document.revision().get(), pal_rev);

    // Higher-priority owner: DirtyExit shields open Save As prompt on Ctrl+C.
    let (mut exit_app, _exit_dir) = create_test_app("alpha\nbeta\n");
    let _ = exit_app.render_frame(80, 24);
    exit_app.handle_key("x");
    assert!(!exit_app.editor_state.document.is_clean());
    exit_app.handle_key(open_key);
    type_destination(&mut exit_app, "fixture/save-文.md");
    exit_app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    let exit_bytes = exit_app.document_bytes();
    let exit_rev = exit_app.editor_state.document.revision().get();

    exit_app.handle_key(cancel_key);
    assert_eq!(exit_app.exit_phase, ExitPhase::Editing);
    assert_eq!(
        exit_app.save_as_destination.as_deref(),
        Some("fixture/save-文.md"),
        "higher-priority DirtyExit must keep Save As prompt intact on Ctrl+C"
    );
    assert_eq!(exit_app.document_bytes(), exit_bytes);
    assert_eq!(exit_app.editor_state.document.revision().get(), exit_rev);
}

// mutant: crates/editxr-app/src/editor.rs::handle_save_as_key (M1 omit "ctrl+c" from cancel alias; M3 map "c" to "esc").
// traceability: untraced - R1085-253-SACC-03 (#253) printable "c" appends to Save As destination, closed-prompt Ctrl+C preserves editor selection copy, and higher-priority CommandPalette and DirtyExit shield open Save As.
#[test]
fn r1085_253_sacc_03_printable_c_closed_copy_and_higher_priority_shielding() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('c'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ))),
        None
    );

    let open_key = decoded_key(
        KeyCode::Char('S'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        KeyEventKind::Press,
        "ctrl+shift+s",
    );
    let cancel_key = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+c",
    );

    // 1. Ordinary printable "c" (Press and Repeat) appends 'c' to Save As destination, then Ctrl+C closes.
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let plain_c = decoded_key(KeyCode::Char('c'), KeyModifiers::NONE, kind, "c");
        let (mut type_app, type_dir) = create_test_app("sample\n");
        let prefix = type_dir
            .path()
            .join("save-do")
            .to_string_lossy()
            .into_owned();
        let with_c = format!("{prefix}c");
        type_app.handle_key(&open_key);
        type_destination(&mut type_app, &prefix);
        type_app.handle_key(&plain_c);
        assert_eq!(
            type_app.save_as_destination.as_deref(),
            Some(with_c.as_str()),
            "printable c ({kind:?}) must append to Save As destination rather than cancel"
        );
        type_app.handle_key("backspace");
        assert_eq!(
            type_app.save_as_destination.as_deref(),
            Some(prefix.as_str()),
            "backspace must edit typed Save As destination normally"
        );
        type_app.handle_key(&cancel_key);
        assert!(
            type_app.save_as_destination.is_none(),
            "Ctrl+C must close Save As prompt after printable c typing"
        );
        assert_eq!(type_app.notification.as_deref(), Some("Save As cancelled"));
        assert!(!type_dir.path().join("save-do").exists());
    }

    // 2. Closed Save As prompt: direct gate returns false and full-route Ctrl+C copies active selection.
    let (mut copy_app, _copy_dir) = create_test_app("hello world\n");
    let _ = copy_app.render_frame(80, 24);
    copy_app.clipboard.set_internal_buffer("old-clip");
    copy_app.cursor_row = 0;
    copy_app.cursor_col = 0;
    copy_app.selection_anchor_row = Some(0);
    copy_app.selection_anchor_col = Some(5);
    assert!(
        !copy_app.try_save_as_key(&cancel_key),
        "closed Save As must return false on ctrl+c"
    );
    copy_app.handle_key(&cancel_key);
    assert!(copy_app.save_as_destination.is_none());
    assert_eq!(
        copy_app.clipboard.internal_buffer(),
        Some("hello"),
        "closed-prompt Ctrl+C must copy active selection into clipboard"
    );

    // 3. Higher-priority owners shield an open Save As prompt on Ctrl+C.
    assert_higher_priority_owners_shield_save_as(&open_key, &cancel_key);
}
