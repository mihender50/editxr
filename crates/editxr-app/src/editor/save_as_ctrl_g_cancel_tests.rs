//! R1074-253-SACG-01..03: Ctrl+G cancels the Save As destination prompt with
//! Escape-equivalent cleanup without writing a destination file, rebinding the
//! session or file watcher path, or mutating document/history state, while
//! preserving ordinary printable `g`, closed-prompt Insert Image Ctrl+G, and
//! higher-priority input owners.

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::CoreOutcome;
use editxr_terminal::decode_event;

use super::tests::{create_test_app, settle_saves};
use super::*;

#[derive(Debug, PartialEq, Eq)]
struct SaveAsSnapshot {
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
    save_as_destination: Option<String>,
    reducer_save_as_modal_open: bool,
    last_outcome: Option<CoreOutcome>,
}

fn snapshot(app: &EditorApp) -> SaveAsSnapshot {
    let rev = app.editor_state.document.revision().get();
    let saved = app.editor_state.document.saved_revision().get();
    SaveAsSnapshot {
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
        save_as_destination: app.save_as_destination.clone(),
        reducer_save_as_modal_open: app.editor_state.save_as_modal.is_some(),
        last_outcome: app.editor_state.last_outcome.clone(),
    }
}

fn frame_text(app: &mut EditorApp, width: u16, height: u16) -> String {
    let frame = app.render_frame(width, height);
    let mut out = String::new();
    for r in 0..height {
        for c in 0..width {
            if let Some(cell) = frame.cell(CellPosition { row: r, col: c }) {
                out.push_str(&cell.glyph);
            }
        }
        out.push('\n');
    }
    out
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

fn assert_cancel_matches_esc_case(
    doc: &str,
    suffix: &str,
    open_key: &str,
    cancel_key: &str,
    esc_key: &str,
) {
    let (mut alias_app, alias_dir) = create_test_app(doc);
    let (mut ref_app, ref_dir) = create_test_app(doc);
    std::fs::create_dir_all(alias_dir.path().join("fixture")).expect("alias fixture dir");
    std::fs::create_dir_all(ref_dir.path().join("fixture")).expect("ref fixture dir");

    let alias_dest_path = alias_dir.path().join("fixture/new-文.md");
    let ref_dest_path = ref_dir.path().join("fixture/new-文.md");
    let alias_typed = if suffix.trim().is_empty() {
        suffix.to_owned()
    } else {
        alias_dir.path().join(suffix).to_string_lossy().into_owned()
    };
    let ref_typed = if suffix.trim().is_empty() {
        suffix.to_owned()
    } else {
        ref_dir.path().join(suffix).to_string_lossy().into_owned()
    };

    let alias_orig_path = alias_app.session.path().to_path_buf();
    let alias_orig_canonical = alias_app
        .editor_state
        .path_key
        .as_ref()
        .expect("path_key")
        .canonical_path
        .clone();
    let alias_orig_identity = alias_app.editor_state.disk_identity;

    for (app, typed) in [(&mut alias_app, &alias_typed), (&mut ref_app, &ref_typed)] {
        app.cursor_row = 1;
        app.cursor_col = 3;
        app.handle_key(open_key);
        assert_eq!(app.save_as_destination.as_deref(), Some(""));
        type_destination(app, typed);
        assert_eq!(app.save_as_destination.as_deref(), Some(typed.as_str()));
    }
    assert!(frame_text(&mut alias_app, 80, 24).contains("Save As"));

    let byte_before = alias_app.current_byte_offset();
    alias_app.handle_key(cancel_key);
    ref_app.handle_key(esc_key);

    assert!(
        alias_app.save_as_destination.is_none(),
        "Ctrl+G must cancel Save As (suffix={suffix:?})"
    );
    assert_eq!(
        alias_app.notification.as_deref(),
        Some("Save As cancelled"),
        "Ctrl+G must report Save As cancelled (suffix={suffix:?})"
    );
    assert!(!frame_text(&mut alias_app, 80, 24).contains("Save As"));
    assert!(!alias_dest_path.exists());
    assert!(!ref_dest_path.exists());
    assert_eq!(alias_app.current_byte_offset(), byte_before);
    assert_eq!(alias_app.session.path(), alias_orig_path.as_path());
    assert_eq!(
        alias_app
            .editor_state
            .path_key
            .as_ref()
            .expect("path_key")
            .canonical_path,
        alias_orig_canonical
    );
    assert_eq!(alias_app.editor_state.disk_identity, alias_orig_identity);
    assert_eq!(
        snapshot(&alias_app),
        snapshot(&ref_app),
        "Ctrl+G cancellation state must match Esc (suffix={suffix:?})"
    );
}

// mutant: crates/editxr-app/src/editor.rs::handle_save_as_key (ignoring "ctrl+g" while Save As owns input leaves save_as_destination open and fails this test).
// traceability: untraced - R1074-253-SACG-01 (#253) decoded Ctrl+G (Press and Repeat) cancels Save As with Escape-equivalent prompt and notification cleanup across empty, whitespace, ASCII, and Unicode destination fixtures.
#[test]
fn r1074_253_sacg_01_cancel() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('g'),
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

    for suffix in ["", "   ", "fixture/copy.md", "fixture/new-文.md"] {
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            let cancel_key = decoded_key(KeyCode::Char('g'), KeyModifiers::CONTROL, kind, "ctrl+g");
            assert_cancel_matches_esc_case(doc, suffix, &open_key, &cancel_key, &esc_key);
        }
    }
}

fn prepare_dirty_save_as_fixture(app: &mut EditorApp, canonical: &Path) -> SaveAsSnapshot {
    app.handle_key("down");
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    app.cursor_row = 1;
    app.cursor_col = 4;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(2);
    app.scroll_offset = 1;
    app.notification = None;
    app.file_watcher = Some(editxr_fs::PollingWatcher::new(std::time::Duration::ZERO));
    app.file_watcher.as_mut().expect("watcher").track(canonical);
    app.file_watcher_path = Some(canonical.to_path_buf());

    let before = snapshot(app);
    assert!(before.dirty, "expected dirty document state");
    assert!(before.undo_depth > 0, "expected non-empty undo history");
    assert!(before.redo_depth > 0, "expected non-empty redo history");
    assert!(before.selection.0.is_some(), "expected active selection");
    before
}

// mutant: crates/editxr-app/src/editor.rs::handle_save_as_key (confirming the destination on "ctrl+g" writes the file, rebinds path/watcher identity, or reports Save As needs a destination, failing this test).
// traceability: untraced - R1074-253-SACG-02 (#253) Ctrl+G cancellation preserves document bytes, revision, saved revision, dirty state, caret, selection, undo/redo history, session/canonical path, and file watcher path without writing or rebinding a destination.
#[test]
fn r1074_253_sacg_02_no_action() {
    let open_key = decoded_key(
        KeyCode::Char('S'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        KeyEventKind::Press,
        "ctrl+shift+s",
    );
    let cancel_key = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
    );

    let (mut app, dir) = create_test_app("line one\nmiddle 文 line\nline three\n");
    let fixture_dir = dir.path().join("fixture");
    std::fs::create_dir_all(&fixture_dir).expect("create private fixture dir");
    let dest_path = fixture_dir.join("new-文.md");
    assert!(dest_path.ends_with(Path::new("fixture/new-文.md")));

    let original_session_path = app.session.path().to_path_buf();
    let original_resolved_path: Option<PathBuf> =
        app.session.resolved_path_opt().map(Path::to_path_buf);
    let original_canonical_path = app
        .editor_state
        .path_key
        .as_ref()
        .expect("path_key")
        .canonical_path
        .clone();
    let original_disk_identity = app.editor_state.disk_identity;
    let original_disk_bytes = std::fs::read(&original_session_path).expect("original file bytes");
    let before = prepare_dirty_save_as_fixture(&mut app, &original_canonical_path);

    // Scenario 1: Open Save As with private destination ending in fixture/new-文.md and cancel via Ctrl+G.
    app.handle_key(&open_key);
    let dest_str = dest_path.to_string_lossy().into_owned();
    type_destination(&mut app, &dest_str);
    assert_eq!(app.save_as_destination.as_deref(), Some(dest_str.as_str()));

    app.handle_key(&cancel_key);

    assert!(app.save_as_destination.is_none());
    assert_eq!(app.notification.as_deref(), Some("Save As cancelled"));
    assert!(!dest_path.exists(), "Ctrl+G must not write destination");
    assert_eq!(
        std::fs::read(&original_session_path).expect("original readable"),
        original_disk_bytes
    );
    assert_eq!(app.session.path(), original_session_path.as_path());
    assert_eq!(
        app.session.resolved_path_opt().map(Path::to_path_buf),
        original_resolved_path
    );
    assert_eq!(
        app.editor_state
            .path_key
            .as_ref()
            .expect("path_key")
            .canonical_path,
        original_canonical_path
    );
    assert_eq!(
        app.file_watcher_path.as_deref(),
        Some(original_canonical_path.as_path())
    );
    assert_eq!(app.editor_state.disk_identity, original_disk_identity);

    let mut expected_after = before;
    expected_after.notification = Some("Save As cancelled".into());
    expected_after.reducer_save_as_modal_open = app.editor_state.save_as_modal.is_some();
    assert_eq!(snapshot(&app), expected_after);

    // Scenario 2: Boundary empty destination cancels rather than producing "Save As needs a destination".
    app.handle_key(&open_key);
    assert_eq!(app.save_as_destination.as_deref(), Some(""));
    app.handle_key(&cancel_key);
    assert!(app.save_as_destination.is_none());
    assert_eq!(app.notification.as_deref(), Some("Save As cancelled"));
    assert!(!dest_path.exists());

    // Subsequent Enter confirmation after reopening Save As still writes and rebinds normally.
    let confirm_dest = fixture_dir.join("confirmed-文.md");
    let confirm_str = confirm_dest.to_string_lossy().into_owned();
    app.handle_key(&open_key);
    type_destination(&mut app, &confirm_str);
    app.handle_key("enter");
    settle_saves(&mut app);
    assert!(app.save_as_destination.is_none());
    assert_eq!(
        std::fs::read(&confirm_dest).expect("confirmed Save As writes destination"),
        app.document_bytes()
    );
    assert_eq!(
        app.editor_state
            .path_key
            .as_ref()
            .expect("path_key")
            .canonical_path,
        confirm_dest
    );
}

// mutant: crates/editxr-app/src/editor.rs::handle_save_as_key (cancelling on ordinary printable "g" while Save As owns input fails this test).
// traceability: untraced - R1074-253-SACG-03 (#253) ordinary printable `g` appends to the Save As destination, closed Save As returns false from try_save_as_key and preserves ordinary Insert Image Ctrl+G, and higher-priority owners shield Save As.
#[test]
fn r1074_253_sacg_03_owner_route() {
    let open_key = decoded_key(
        KeyCode::Char('S'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        KeyEventKind::Press,
        "ctrl+shift+s",
    );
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

    // 1. Ordinary printable `g` while Save As owns input appends 'g' to the destination instead of cancelling.
    let (mut type_app, type_dir) = create_test_app("alpha\n");
    let prefix = type_dir.path().join("lo").to_string_lossy().into_owned();
    let expected_with_g = format!("{prefix}g");
    let expected_full = format!("{prefix}g.md");
    type_app.handle_key(&open_key);
    type_destination(&mut type_app, &prefix);
    type_app.handle_key(&plain_g);
    assert_eq!(
        type_app.save_as_destination.as_deref(),
        Some(expected_with_g.as_str()),
        "printable g must append to Save As destination rather than cancel"
    );
    type_destination(&mut type_app, ".md");
    assert_eq!(
        type_app.save_as_destination.as_deref(),
        Some(expected_full.as_str())
    );
    type_app.handle_key("backspace");
    assert_eq!(
        type_app.save_as_destination.as_deref(),
        Some(format!("{prefix}g.m").as_str())
    );
    type_app.handle_key("ctrl+u");
    assert_eq!(type_app.save_as_destination.as_deref(), Some(""));
    type_app.handle_key(&cancel_key);
    assert!(type_app.save_as_destination.is_none());

    // 2. Closed Save As: direct owner gate returns false with no state change.
    let (mut closed_app, _closed_dir) = create_test_app("alpha\nbeta\ngamma\n");
    closed_app.notification = Some("keep-me".into());
    let closed_before = snapshot(&closed_app);
    assert!(
        !closed_app.try_save_as_key(&cancel_key),
        "closed Save As must return false on ctrl+g"
    );
    assert_eq!(snapshot(&closed_app), closed_before);

    // 3. Closed Save As full-route Ctrl+G preserves ordinary Insert Image behavior (matching Ctrl+Shift+I).
    let (mut fallback_app, _fallback_dir) = create_test_app("alpha\nbeta\ngamma\n");
    let (mut primary_app, _primary_dir) = create_test_app("alpha\nbeta\ngamma\n");
    let _ = fallback_app.render_frame(80, 24);
    let _ = primary_app.render_frame(80, 24);
    fallback_app.cursor_row = 1;
    primary_app.cursor_row = 1;

    fallback_app.handle_key(&cancel_key);
    primary_app.handle_key("ctrl+shift+i");
    assert!(fallback_app.save_as_destination.is_none());
    assert_eq!(fallback_app.document_bytes(), primary_app.document_bytes());
    assert!(
        String::from_utf8(fallback_app.document_bytes())
            .expect("UTF-8")
            .contains("![image]("),
        "closed-Save-As Ctrl+G must run ordinary Insert Image"
    );
    assert_eq!(
        fallback_app.editor_state.document.revision(),
        primary_app.editor_state.document.revision()
    );
    assert_eq!(fallback_app.notification, primary_app.notification);

    // 4. Higher-priority owner (Command Palette) over open Save As shields Save As from Ctrl+G.
    let (mut pal_app, pal_dir) = create_test_app("alpha\nbeta\n");
    let pending_dest = pal_dir
        .path()
        .join("fixture/pending-文.md")
        .to_string_lossy()
        .into_owned();
    pal_app.handle_key(&open_key);
    type_destination(&mut pal_app, &pending_dest);
    pal_app.open_command_palette();
    pal_app.command_palette.set_query("Save As");
    let pal_bytes = pal_app.document_bytes();
    let pal_rev = pal_app.editor_state.document.revision().get();

    pal_app.handle_key(&cancel_key);
    // r1074-253-palette-ctrl-g-cancel: Command Palette cancels on Ctrl+G while shielding Save As underneath.
    assert!(!pal_app.command_palette.is_open());
    assert_eq!(pal_app.command_palette.query(), "");
    assert_eq!(
        pal_app.save_as_destination.as_deref(),
        Some(pending_dest.as_str()),
        "higher-priority palette must keep Save As destination intact"
    );
    assert_eq!(pal_app.document_bytes(), pal_bytes);
    assert_eq!(pal_app.editor_state.document.revision().get(), pal_rev);
}
