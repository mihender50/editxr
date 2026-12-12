//! R1085-253-CCCC-01..03: `Ctrl+G` and `Ctrl+C` cancel the conflict
//! Save-as-copy destination prompt (`conflict_copy_dest`) identically to `Esc`
//! while keeping `conflict_modal` open and preserving document, clipboard,
//! history, and disk state, without interfering with printable `'g'`/`'c'`
//! typing or backspace editing.

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{ConflictModal, DiskIdentity};
use editxr_document::{BufferRevision, History};
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::EditorApp;

#[derive(Debug, PartialEq, Eq)]
struct ConflictCopyCancelSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    dirty: bool,
    caret: (usize, usize),
    byte_offset: usize,
    selection: (Option<usize>, Option<usize>),
    scroll: usize,
    clipboard: Option<String>,
    history: History,
    notification: Option<String>,
    conflict_modal_present: bool,
    conflict_modal_local_revision: Option<BufferRevision>,
    conflict_diff_lines: Option<Vec<String>>,
    conflict_copy_dest: Option<String>,
    copy_pending_revision: Option<BufferRevision>,
    copy_modal_stash_revision: Option<BufferRevision>,
}

fn snapshot(app: &EditorApp) -> ConflictCopyCancelSnapshot {
    let rev = app.editor_state.document.revision();
    let saved = app.editor_state.document.saved_revision();
    ConflictCopyCancelSnapshot {
        bytes: app.document_bytes(),
        revision: rev,
        saved_revision: saved,
        dirty: rev != saved,
        caret: (app.cursor_row, app.cursor_col),
        byte_offset: app.current_byte_offset(),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        scroll: app.scroll_offset,
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        history: app.editor_state.document.history().clone(),
        notification: app.notification.clone(),
        conflict_modal_present: app.editor_state.conflict_modal.is_some(),
        conflict_modal_local_revision: app
            .editor_state
            .conflict_modal
            .as_ref()
            .map(|modal| modal.local_revision),
        conflict_diff_lines: app.conflict_diff_lines.clone(),
        conflict_copy_dest: app.conflict_copy_dest.clone(),
        copy_pending_revision: app.copy_pending.as_ref().map(|modal| modal.local_revision),
        copy_modal_stash_revision: app
            .copy_modal_stash
            .as_ref()
            .map(|modal| modal.local_revision),
    }
}

fn arm_conflict_modal(app: &mut EditorApp) {
    app.editor_state.conflict_modal = Some(ConflictModal {
        local_revision: app.editor_state.document.revision(),
        disk_identity: DiskIdentity {
            len: 1,
            modified: None,
            unix_ids: None,
            content_sha256: None,
        },
        path_key: app
            .editor_state
            .path_key
            .clone()
            .expect("the test app opens a file, so path_key is set"),
    });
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

fn setup_conflict_copy_twin(
    doc: &str,
    suffix: &str,
    open_key: &str,
) -> (
    EditorApp,
    crate::testutil::ScratchDir,
    Option<ConflictModal>,
) {
    let (mut app, dir) = create_test_app(doc);
    let typed = if suffix.is_empty() {
        String::new()
    } else {
        dir.path().join(suffix).to_string_lossy().into_owned()
    };
    app.handle_key("x");
    app.cursor_row = 1;
    app.cursor_col = 3;
    app.selection_anchor_row = Some(1);
    app.selection_anchor_col = Some(6);
    app.clipboard.set_internal_buffer("seeded-clip");
    app.notification = None;
    arm_conflict_modal(&mut app);
    assert!(app.conflict_diff_lines.is_none());
    let modal = app.editor_state.conflict_modal.clone();
    app.handle_key(open_key);
    assert_eq!(app.conflict_copy_dest.as_deref(), Some(""));
    if !typed.is_empty() {
        type_destination(&mut app, &typed);
        assert_eq!(app.conflict_copy_dest.as_deref(), Some(typed.as_str()));
    }
    (app, dir, modal)
}

fn assert_cancel_matches_esc_twin(
    doc: &str,
    suffix: &str,
    open_key: &str,
    kind: KeyEventKind,
    esc_key: &str,
) {
    let (mut esc_app, _esc_dir, esc_modal) = setup_conflict_copy_twin(doc, suffix, open_key);
    esc_app.handle_key(esc_key);
    assert!(esc_app.conflict_copy_dest.is_none());
    assert_eq!(esc_app.editor_state.conflict_modal, esc_modal);
    let esc_snap = snapshot(&esc_app);

    for (code, expected_name) in [
        (KeyCode::Char('g'), "ctrl+g"),
        (KeyCode::Char('c'), "ctrl+c"),
    ] {
        let cancel_key = decoded_key(code, KeyModifiers::CONTROL, kind, expected_name);
        let (mut app, dir, modal_before) = setup_conflict_copy_twin(doc, suffix, open_key);
        app.handle_key(&cancel_key);

        assert!(
            app.conflict_copy_dest.is_none(),
            "{expected_name} ({kind:?}) must clear conflict_copy_dest (suffix={suffix:?})"
        );
        assert_eq!(
            app.editor_state.conflict_modal, modal_before,
            "{expected_name} ({kind:?}) must keep conflict_modal open and untouched"
        );
        assert_eq!(app.copy_pending, None);
        assert_eq!(app.copy_modal_stash, None);
        assert_ne!(
            app.notification.as_deref(),
            Some("Save copy needs a destination")
        );
        if !suffix.is_empty() {
            assert!(
                !dir.path().join(suffix).exists(),
                "{expected_name} cancel must not write destination file"
            );
        }
        assert_eq!(
            snapshot(&app),
            esc_snap,
            "{expected_name} ({kind:?}) cancellation must match Esc twin (suffix={suffix:?})"
        );
    }
}

// mutant: crates/editxr-app/src/editor.rs::handle_conflict_copy_key (M1 omit "ctrl+g" or "ctrl+c" from cancel alias; M2 map "ctrl+g"/"ctrl+c" to "enter").
// traceability: untraced - R1085-253-CCCC-01 (#253) decoded Ctrl+G and Ctrl+C (Press and Repeat) cancel conflict_copy_dest identically to Esc across empty and Unicode typed destinations while keeping conflict_modal open; Release yields None.
#[test]
fn r1085_253_cccc_01_ctrl_g_and_ctrl_c_cancel_conflict_copy_like_esc() {
    for code in [KeyCode::Char('g'), KeyCode::Char('c')] {
        assert_eq!(
            decode_event(&Event::Key(KeyEvent::new_with_kind(
                code,
                KeyModifiers::CONTROL,
                KeyEventKind::Release,
            ))),
            None
        );
    }

    let doc = "alpha line\ncafé 文 middle\nomega line\n";
    let open_c = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "c",
    );
    let open_s = decoded_key(
        KeyCode::Char('s'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "s",
    );
    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");

    for (suffix, open_key) in [
        ("", open_c.as_str()),
        ("conflict-copy-文.md", open_s.as_str()),
    ] {
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            assert_cancel_matches_esc_twin(doc, suffix, open_key, kind, &esc_key);
        }
    }
}

struct PreservedIdentity {
    modal: Option<ConflictModal>,
    history: History,
    resolved_path: Option<PathBuf>,
    identity: Option<editxr_fs::FileIdentity>,
    disk_identity: Option<DiskIdentity>,
    path_key: Option<editxr_core::state::PathKey>,
    session_path: PathBuf,
    original_disk: Vec<u8>,
}

fn assert_cancel_preserves_all_state(
    app: &mut EditorApp,
    dir: &crate::testutil::ScratchDir,
    expected_after: &ConflictCopyCancelSnapshot,
    preserved: &PreservedIdentity,
    cancel_key: &str,
    filename: &str,
) {
    let open_c = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "c",
    );
    let open_s = decoded_key(
        KeyCode::Char('s'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "s",
    );

    // 1. Empty destination boundary: cancels cleanly with no error notice.
    app.handle_key(&open_c);
    assert_eq!(app.conflict_copy_dest.as_deref(), Some(""));
    app.handle_key(cancel_key);
    assert!(app.conflict_copy_dest.is_none());
    assert_ne!(
        app.notification.as_deref(),
        Some("Save copy needs a destination")
    );
    assert_eq!(app.editor_state.conflict_modal, preserved.modal);
    assert_eq!(app.copy_pending, None);
    assert_eq!(app.copy_modal_stash, None);
    assert_eq!(
        app.clipboard.internal_buffer(),
        Some("keep-seeded-clipboard"),
        "{cancel_key} while conflict_copy_dest owns input must not overwrite seeded clipboard"
    );
    assert_eq!(app.editor_state.document.history(), &preserved.history);
    assert_eq!(&snapshot(app), expected_after);

    // 2. Nonempty writable Unicode destination under private ScratchDir: no file written, no SaveAsCopy.
    let dest = dir.path().join(filename);
    let dest_str = dest.to_str().expect("UTF-8 temp path");
    assert!(!dest.exists());

    app.handle_key(&open_s);
    type_destination(app, dest_str);
    assert_eq!(app.conflict_copy_dest.as_deref(), Some(dest_str));

    app.handle_key(cancel_key);
    assert!(app.conflict_copy_dest.is_none());
    assert_ne!(
        app.notification.as_deref(),
        Some("Save copy needs a destination")
    );
    assert!(
        !dest.exists(),
        "{cancel_key} cancellation must not create conflict copy target {dest:?}"
    );
    assert_eq!(app.editor_state.conflict_modal, preserved.modal);
    assert_eq!(app.copy_pending, None);
    assert_eq!(app.copy_modal_stash, None);
    assert_eq!(
        app.session.resolved_path_opt().map(Path::to_path_buf),
        preserved.resolved_path
    );
    assert_eq!(app.session.identity_opt(), preserved.identity);
    assert_eq!(app.editor_state.disk_identity, preserved.disk_identity);
    assert_eq!(app.editor_state.path_key, preserved.path_key);
    assert_eq!(
        std::fs::read(&preserved.session_path).expect("session file readable"),
        preserved.original_disk
    );
    assert_eq!(
        app.clipboard.internal_buffer(),
        Some("keep-seeded-clipboard")
    );
    assert_eq!(app.editor_state.document.history(), &preserved.history);
    assert_eq!(&snapshot(app), expected_after);
}

// mutant: crates/editxr-app/src/editor.rs::handle_conflict_copy_key (M1 omit "ctrl+g" or "ctrl+c" from cancel alias; M2 map "ctrl+g"/"ctrl+c" to "enter").
// traceability: untraced - R1085-253-CCCC-02 (#253) cancelling conflict_copy_dest on Ctrl+G or Ctrl+C emits no destination-required error, writes no file, dispatches no SaveAsCopy, and preserves conflict_modal, document, caret, selection, seeded clipboard, and full History.
#[test]
fn r1085_253_cccc_02_ctrl_g_and_ctrl_c_cancel_preserve_modal_doc_clipboard_history_and_disk() {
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
    arm_conflict_modal(&mut app);

    let expected_after = snapshot(&app);
    let session_path = app.session.path().to_path_buf();
    let preserved = PreservedIdentity {
        modal: app.editor_state.conflict_modal.clone(),
        history: app.editor_state.document.history().clone(),
        resolved_path: app.session.resolved_path_opt().map(Path::to_path_buf),
        identity: app.session.identity_opt(),
        disk_identity: app.editor_state.disk_identity,
        path_key: app.editor_state.path_key.clone(),
        original_disk: std::fs::read(&session_path).expect("test fixture file exists"),
        session_path,
    };

    assert!(expected_after.dirty, "fixture must start dirty");
    assert!(expected_after.conflict_modal_present);
    assert!(expected_after.conflict_diff_lines.is_none());
    assert!(!preserved.history.applied().is_empty());
    assert!(!preserved.history.redoable().is_empty());
    assert!(expected_after.selection.0.is_some());
    assert_eq!(
        expected_after.clipboard.as_deref(),
        Some("keep-seeded-clipboard")
    );

    for (code, expected_name, filename) in [
        (KeyCode::Char('g'), "ctrl+g", "conflict-ctrl-g-文.md"),
        (KeyCode::Char('c'), "ctrl+c", "conflict-ctrl-c-文.md"),
    ] {
        let cancel_key = decoded_key(
            code,
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
            expected_name,
        );
        assert_cancel_preserves_all_state(
            &mut app,
            &dir,
            &expected_after,
            &preserved,
            &cancel_key,
            filename,
        );
    }
}

fn assert_printable_g_c_edit_and_cancel(cancel_key: &str, kind: KeyEventKind) {
    let open_c = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "c",
    );
    let open_s = decoded_key(
        KeyCode::Char('s'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "s",
    );
    let backspace = decoded_key(
        KeyCode::Backspace,
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "backspace",
    );
    let plain_g = decoded_key(KeyCode::Char('g'), KeyModifiers::NONE, kind, "g");
    let plain_c = decoded_key(KeyCode::Char('c'), KeyModifiers::NONE, kind, "c");

    let (mut app, dir) = create_test_app("sample café\nsecond line\n");
    app.handle_key("x");
    app.clipboard.set_internal_buffer("seeded-clip");
    app.notification = None;
    arm_conflict_modal(&mut app);

    let modal_before = app.editor_state.conflict_modal.clone();
    let bytes_before = app.document_bytes();
    let rev_before = app.editor_state.document.revision();
    let history_before = app.editor_state.document.history().clone();
    let session_path = app.session.path().to_path_buf();
    let disk_before = std::fs::read(&session_path).expect("fixture file exists");

    let prefix = dir
        .path()
        .join("copy-draft-")
        .to_string_lossy()
        .into_owned();
    let with_g = format!("{prefix}g");
    let with_gc = format!("{prefix}gc");

    app.handle_key(&open_c);
    assert_eq!(app.conflict_copy_dest.as_deref(), Some(""));
    type_destination(&mut app, &prefix);
    assert_eq!(app.conflict_copy_dest.as_deref(), Some(prefix.as_str()));

    app.handle_key(&plain_g);
    assert_eq!(
        app.conflict_copy_dest.as_deref(),
        Some(with_g.as_str()),
        "printable g ({kind:?}) must append to conflict_copy_dest rather than cancel"
    );
    assert_eq!(app.editor_state.conflict_modal, modal_before);

    app.handle_key(&plain_c);
    assert_eq!(
        app.conflict_copy_dest.as_deref(),
        Some(with_gc.as_str()),
        "printable c ({kind:?}) must append to conflict_copy_dest rather than cancel"
    );
    assert_eq!(app.editor_state.conflict_modal, modal_before);

    app.handle_key(&backspace);
    assert_eq!(app.conflict_copy_dest.as_deref(), Some(with_g.as_str()));
    app.handle_key(&backspace);
    assert_eq!(app.conflict_copy_dest.as_deref(), Some(prefix.as_str()));

    app.handle_key(cancel_key);
    assert!(
        app.conflict_copy_dest.is_none(),
        "{cancel_key} must close conflict_copy_dest after printable g/c typing"
    );
    assert_eq!(
        app.editor_state.conflict_modal, modal_before,
        "{cancel_key} must leave conflict_modal active without resolving Keep or Overwrite"
    );
    assert_eq!(app.notification, None);
    assert_eq!(app.copy_pending, None);
    assert_eq!(app.copy_modal_stash, None);
    assert_eq!(app.document_bytes(), bytes_before);
    assert_eq!(app.editor_state.document.revision(), rev_before);
    assert!(!app.editor_state.document.is_clean());
    assert_eq!(app.editor_state.document.history(), &history_before);
    assert_eq!(app.clipboard.internal_buffer(), Some("seeded-clip"));
    assert_eq!(
        std::fs::read(&session_path).expect("session file readable"),
        disk_before
    );
    assert!(!dir.path().join("copy-draft-").exists());
    assert!(!dir.path().join("copy-draft-gc").exists());

    // Conflict modal remains active and accepts 's' to reopen conflict_copy_dest.
    app.handle_key(&open_s);
    assert_eq!(app.conflict_copy_dest.as_deref(), Some(""));
    assert_eq!(app.editor_state.conflict_modal, modal_before);
}

// mutant: crates/editxr-app/src/editor.rs::handle_conflict_copy_key (M1 omit "ctrl+g" or "ctrl+c" from cancel alias; M3 map "g" or "c" to "esc").
// traceability: untraced - R1085-253-CCCC-03 (#253) printable "g" and "c" append to conflict_copy_dest, backspace edits normally, and cancelling returns to an active conflict_modal without resolving Keep or Overwrite.
#[test]
fn r1085_253_cccc_03_printable_g_and_c_append_backspace_edits_and_modal_stays_active() {
    for code in [KeyCode::Char('g'), KeyCode::Char('c')] {
        assert_eq!(
            decode_event(&Event::Key(KeyEvent::new_with_kind(
                code,
                KeyModifiers::NONE,
                KeyEventKind::Release,
            ))),
            None
        );
    }

    for (cancel_code, cancel_name) in [
        (KeyCode::Char('g'), "ctrl+g"),
        (KeyCode::Char('c'), "ctrl+c"),
    ] {
        let cancel_key = decoded_key(
            cancel_code,
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
            cancel_name,
        );
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            assert_printable_g_c_edit_and_cancel(&cancel_key, kind);
        }
    }
}
