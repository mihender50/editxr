//! Bare `guu` lowercases ASCII on the current logical line (#663).

use super::super::multi_cursor::SecondaryCursor;
use super::super::tests::create_test_app;
use super::super::{loop_step, EditorApp, Screen};
use super::Mode;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::frame::Frame;
use editxr_document::{BufferRevision, History};

fn normal_app(source: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(source);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    app.handle_key("enter");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    (app, dir)
}

fn press(app: &mut EditorApp, code: KeyCode, modifiers: KeyModifiers) {
    let event = Event::Key(KeyEvent::new_with_kind(
        code,
        modifiers,
        KeyEventKind::Press,
    ));
    let mut pending = Some(editxr_terminal::decode_event(&event).expect("decoded Press"));
    loop_step(
        app,
        &mut Screen::default(),
        (80, 24),
        &mut |_: &Frame| Ok(()),
        &mut |_| Ok(pending.take()),
    )
    .unwrap();
}

fn keys(app: &mut EditorApp, sequence: &str) {
    for ch in sequence.chars() {
        press(app, KeyCode::Char(ch), KeyModifiers::NONE);
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    history: History,
    caret: (usize, usize),
    secondary: Vec<SecondaryCursor>,
}

fn snapshot(app: &EditorApp) -> Snapshot {
    Snapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision(),
        history: app.editor_state.document.history().clone(),
        caret: (app.cursor_row, app.cursor_col),
        secondary: app.secondary_cursors().to_vec(),
    }
}

// traceability: untraced - MLL-01/02 post-v1 #663 contract has no authorized F-id.
#[test]
fn mll_01_ascii_lines_are_one_undoable_edit() {
    for (source, row, col, expected) in [
        ("AbZ é中\r\nNext", 0, 1, "abz é中\r\nNext"),
        (
            "FIRST\nAé中e\u{301}👩\u{200d}💻Z\nLAST",
            1,
            1,
            "FIRST\naé中e\u{301}👩\u{200d}💻z\nLAST",
        ),
        ("FIRST\nA Bz", 1, 2, "FIRST\na bz"),
        ("A\r\r\nNext", 0, 0, "a\r\r\nNext"),
    ] {
        let (mut app, _dir) = normal_app(source);
        app.cursor_row = row;
        app.cursor_col = col;
        assert!(app.add_secondary_cursor_at(0, 0) || row == 0);
        let before = snapshot(&app);
        keys(&mut app, "guu");
        assert_eq!(app.document_bytes(), expected.as_bytes(), "{source:?}");
        assert_eq!((app.cursor_row, app.cursor_col), (row, col));
        assert_eq!(app.modal_editing.mode, Mode::Normal);
        assert!(app.secondary_cursors().is_empty());
        assert_eq!(
            app.editor_state.document.revision().get(),
            before.revision.get() + 1
        );
        assert_eq!(
            app.editor_state.document.history().applied().len(),
            before.history.applied().len() + 1
        );
        keys(&mut app, "u");
        assert_eq!(app.document_bytes(), source.as_bytes(), "single u undo");
        press(&mut app, KeyCode::Char('y'), KeyModifiers::CONTROL);
        assert_eq!(app.document_bytes(), expected.as_bytes(), "single redo");
    }
}

// traceability: untraced - MLL-03 post-v1 #663 contract has no authorized F-id.
#[test]
fn mll_03_noop_readonly_and_denial_preserve_full_state() {
    for source in ["", "\nNext"] {
        let (mut app, _dir) = normal_app(source);
        let before = snapshot(&app);
        keys(&mut app, "guu");
        assert_eq!(snapshot(&app), before, "{source:?}");
    }
    for source in ["abz é中", "123 ! 👩\u{200d}💻", "a\u{301}\r\n"] {
        let (mut app, _dir) = normal_app(source);
        assert!(app.commit_replace(0, 0, "!", "fixture"));
        app.cursor_col = 0;
        if source.len() > 1 {
            assert!(app.add_secondary_cursor_at(0, 1));
        }
        let before = snapshot(&app);
        keys(&mut app, "guu");
        assert_eq!(snapshot(&app), before, "{source:?}");
        assert_eq!(app.modal_editing.mode, Mode::Normal);
    }
    for denied in [false, true] {
        let (mut app, _dir) = normal_app("AbZ\nother");
        app.cursor_col = 1;
        assert!(app.add_secondary_cursor_at(1, 1));
        if denied {
            app.editor_state.set_read_only(true);
        } else {
            app.readonly = true;
        }
        let before = snapshot(&app);
        keys(&mut app, "guu");
        assert_eq!(snapshot(&app), before, "denied={denied}");
        assert!(app.notification.is_some(), "denial is surfaced");
    }
}

// traceability: untraced - MLL-04 post-v1 #663 contract has no authorized F-id.
#[test]
fn mll_04_prefixes_cancel_and_unsupported_sequences() {
    for prefix in ["g", "gu"] {
        let (mut app, _dir) = normal_app("AbZ\n");
        let before = snapshot(&app);
        keys(&mut app, prefix);
        assert_eq!(snapshot(&app), before);
        assert!(app.modal_editing.pending.is_some(), "{prefix}");
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(snapshot(&app), before);
        assert!(app.modal_editing.pending.is_none());
        assert_eq!(app.modal_editing.mode, Mode::Normal);
    }
    for sequence in ["gx", "gux", "3guu", "dguu", "cguu", "vguu"] {
        let (mut app, _dir) = normal_app("AbZ\n");
        assert!(app.commit_replace(0, 0, "!", "fixture"));
        app.cursor_col = 0;
        let before = snapshot(&app);
        keys(&mut app, sequence);
        assert_eq!(snapshot(&app), before, "{sequence}");
        assert!(app.modal_editing.pending.is_none(), "{sequence}");
        assert!(
            app.notification
                .as_deref()
                .unwrap_or("")
                .contains("Unsupported modal subset"),
            "{sequence}"
        );
    }
}

// traceability: untraced - MLL-04 post-v1 #663 input ownership and neighboring commands.
#[test]
fn mll_04_other_modes_owners_and_g_commands() {
    let (mut insert, _dir) = normal_app("AbZ");
    keys(&mut insert, "iguu");
    assert_eq!(insert.document_bytes(), b"guuAbZ");
    let (mut disabled, _dir) = create_test_app("AbZ");
    if !disabled.raw_view {
        disabled.handle_key("ctrl+r");
    }
    keys(&mut disabled, "guu");
    assert_eq!(disabled.document_bytes(), b"guuAbZ");
    let (mut owner, _dir) = normal_app("AbZ");
    owner.handle_key("ctrl+p");
    keys(&mut owner, "guu");
    assert_eq!(owner.document_bytes(), b"AbZ");
    assert!(owner.command_palette.is_open());

    let (mut app, _dir) = normal_app("Ab C \nNext");
    app.cursor_row = 1;
    keys(&mut app, "gg");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    keys(&mut app, "g_");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 3));
    keys(&mut app, "ge");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 1));
    keys(&mut app, "gE");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 1));
    keys(&mut app, "gJ");
    assert_eq!(app.document_bytes(), b"Ab C Next");
    keys(&mut app, "u");
    assert_eq!(app.document_bytes(), b"Ab C \nNext");
}
