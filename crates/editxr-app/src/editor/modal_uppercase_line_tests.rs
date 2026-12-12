//! Bare ASCII line uppercase in the opt-in modal subset (#663).

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::CoreOutcome;
use editxr_document::{BufferRevision, History};

use super::super::tests::create_test_app;
use super::super::EditorApp;
use super::Mode;

fn press(app: &mut EditorApp, code: KeyCode) {
    let modifiers = match code {
        KeyCode::Char(ch) if ch.is_ascii_uppercase() => KeyModifiers::SHIFT,
        _ => KeyModifiers::NONE,
    };
    let event = Event::Key(KeyEvent::new_with_kind(
        code,
        modifiers,
        KeyEventKind::Press,
    ));
    let Some(InputEvent::Key(key)) = editxr_terminal::decode_event(&event) else {
        panic!("failed to decode {code:?}");
    };
    app.handle_key(&key);
}

fn keys(app: &mut EditorApp, sequence: &str) {
    for ch in sequence.chars() {
        press(app, KeyCode::Char(ch));
    }
}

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
    app.notification = None;
    (app, dir)
}

#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    history: History,
    caret: (usize, usize),
    secondary: Vec<super::super::multi_cursor::SecondaryCursor>,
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

// traceability: untraced - MUL-01/02 post-v1 #663 contract has no authorized F-id.
// mutant: omit the gU dispatch branch
#[test]
fn mul_01_02_uppercase_exact_bytes_and_one_step_history() {
    for (source, expected, row, col) in [
        ("aBz é中\r\nNext", "ABZ é中\r\nNext", 0, 1),
        (
            "before\nabC e\u{301}👩\u{200d}💻\nend",
            "before\nABC E\u{301}👩\u{200d}💻\nend",
            1,
            2,
        ),
        ("first\nzAé中", "first\nZAé中", 1, 1),
    ] {
        let (mut app, _dir) = normal_app(source);
        app.cursor_row = row;
        app.cursor_col = col;
        assert!(app.add_secondary_cursor_at(0, 0) || app.add_secondary_cursor_at(row, 0));
        let revision = app.editor_state.document.revision().get();
        let history = app.editor_state.document.history().applied().len();
        keys(&mut app, "gUU");
        assert_eq!(app.document_bytes(), expected.as_bytes(), "{source:?}");
        assert_eq!((app.cursor_row, app.cursor_col), (row, col));
        assert_eq!(app.modal_editing.mode, Mode::Normal);
        assert!(app.secondary_cursors().is_empty());
        assert_eq!(app.editor_state.document.revision().get(), revision + 1);
        assert_eq!(
            app.editor_state.document.history().applied().len(),
            history + 1
        );
        keys(&mut app, "u");
        assert_eq!(app.document_bytes(), source.as_bytes());
        app.handle_key("ctrl+y");
        assert_eq!(app.document_bytes(), expected.as_bytes());
    }
}

// traceability: untraced - MUL-03 post-v1 #663 no-op preserves history and cursors.
// mutant: remove unchanged-line early return and commit no-op
#[test]
fn mul_03_unchanged_lines_preserve_existing_history() {
    for source in ["ABZ é中\nxyz", "123 👩\u{200d}💻\nxyz", "\nxyz", ""] {
        let (mut app, _dir) = normal_app(source);
        if !source.is_empty() {
            app.cursor_row = 1;
            keys(&mut app, "x");
            app.cursor_row = 0;
            assert!(app.add_secondary_cursor_at(1, 0));
        }
        let before = snapshot(&app);
        keys(&mut app, "gUU");
        assert_eq!(snapshot(&app), before, "{source:?}");
        assert_eq!(app.modal_editing.mode, Mode::Normal);
    }
}

// traceability: untraced - MUL-03 post-v1 #663 readonly and reducer denial preserve state.
// mutant: omit the gU dispatch branch
#[test]
fn mul_03_readonly_and_transaction_denial_preserve_state() {
    for reducer_denial in [false, true] {
        let (mut app, _dir) = normal_app("aBc\nnext");
        app.cursor_col = 1;
        assert!(app.add_secondary_cursor_at(1, 1));
        if reducer_denial {
            app.editor_state.set_read_only(true);
        } else {
            app.readonly = true;
        }
        let before = snapshot(&app);
        keys(&mut app, "gUU");
        assert_eq!(snapshot(&app), before);
        assert_eq!(app.modal_editing.mode, Mode::Normal);
        if reducer_denial {
            assert!(matches!(
                app.editor_state.last_outcome,
                Some(CoreOutcome::ReadOnlyDenied)
            ));
        } else {
            assert_eq!(
                app.notification.as_deref(),
                Some("Cannot edit: document is read-only")
            );
        }
    }
}

// traceability: untraced - MUL-04 post-v1 #663 partial sequences cancel and refuse.
// mutant: omit the gU dispatch branch
#[test]
fn mul_04_prefixes_cancel_and_unsupported_continuations() {
    for prefix in ["g", "gU"] {
        let (mut app, _dir) = normal_app("aBc\n");
        let before = snapshot(&app);
        keys(&mut app, prefix);
        assert!(app.modal_editing.pending.is_some(), "{prefix}");
        assert_eq!(snapshot(&app), before);
        press(&mut app, KeyCode::Esc);
        assert!(app.modal_editing.pending.is_none());
        assert_eq!(snapshot(&app), before);
        assert_eq!(app.modal_editing.mode, Mode::Normal);
    }
    for sequence in ["gq", "gUx", "gUu", "guU"] {
        let (mut app, _dir) = normal_app("aBc\n");
        let before = snapshot(&app);
        keys(&mut app, sequence);
        assert_eq!(snapshot(&app), before, "{sequence}");
        assert!(app.modal_editing.pending.is_none());
        assert_eq!(
            app.notification.as_deref(),
            Some("Unsupported modal subset sequence")
        );
    }
}

// traceability: untraced - MUL-04 post-v1 #663 counts, operators and Visual refuse conversion.
// mutant: omit the gU dispatch branch
#[test]
fn mul_04_count_operator_and_visual_do_not_convert() {
    assert_uppercase_available();
    for prefix in ["1", "3", "99", "d", "c", "2d", "2c", "v"] {
        let (mut app, _dir) = normal_app("aBc\n");
        keys(&mut app, prefix);
        let before = snapshot(&app);
        keys(&mut app, "gUU");
        assert_eq!(snapshot(&app), before, "{prefix}");
        assert_ne!(app.modal_editing.mode, Mode::Insert);
        assert!(app
            .notification
            .as_deref()
            .unwrap_or("")
            .contains("Unsupported modal subset"));
    }
}

// traceability: untraced - MUL-04 post-v1 #663 preserves input owners and neighboring g commands.
// mutant: omit the gU dispatch branch
#[test]
fn mul_04_other_modes_and_neighbor_commands_keep_routing() {
    assert_uppercase_available();
    let (mut lower, _dir) = normal_app("aBc");
    keys(&mut lower, "guu");
    assert_eq!(lower.document_bytes(), b"abc");

    let (mut insert, _dir) = normal_app("abc");
    keys(&mut insert, "igUU");
    assert_eq!(insert.document_bytes(), b"gUUabc");

    let (mut disabled, _dir) = create_test_app("abc");
    if !disabled.raw_view {
        disabled.handle_key("ctrl+r");
    }
    keys(&mut disabled, "gUU");
    assert_eq!(disabled.document_bytes(), b"gUUabc");

    let (mut prompt, _dir) = normal_app("abc");
    app_open_palette(&mut prompt);
    keys(&mut prompt, "gUU");
    assert_eq!(prompt.document_bytes(), b"abc");
    assert!(prompt.modal_editing.pending.is_none());

    let (mut app, _dir) = normal_app("  abc def\nNext\n");
    app.cursor_row = 1;
    keys(&mut app, "gg");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    keys(&mut app, "g_");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 8));
    keys(&mut app, "ge");
    assert_eq!(app.cursor_col, 4);
    app.cursor_col = 8;
    keys(&mut app, "gE");
    assert_eq!(app.cursor_col, 4);
    app.cursor_col = 0;
    keys(&mut app, "gJ");
    assert_eq!(app.document_bytes(), b"  abc defNext\n");
    keys(&mut app, "u");
    assert_eq!(app.document_bytes(), b"  abc def\nNext\n");
}

fn app_open_palette(app: &mut EditorApp) {
    app.handle_key("ctrl+p");
}

fn assert_uppercase_available() {
    let (mut app, _dir) = normal_app("aBc");
    keys(&mut app, "gUU");
    assert_eq!(app.document_bytes(), b"ABC");
}
