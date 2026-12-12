//! R1074-253-FNCG-01..03: Ctrl+G cancels the Find prompt with Escape-equivalent
//! cleanup without jumping to a match or mutating the document, while preserving
//! printable `g`, closed-prompt Insert Image Ctrl+G, and higher-priority owners.

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::*;

#[derive(Debug, PartialEq, Eq)]
struct FindSnapshot {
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
    find_query: Option<String>,
    find_notice: Option<String>,
}

fn snapshot(app: &EditorApp) -> FindSnapshot {
    let rev = app.editor_state.document.revision().get();
    let saved = app.editor_state.document.saved_revision().get();
    FindSnapshot {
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
        find_query: app.find_query.clone(),
        find_notice: app.find_notice.clone(),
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

// mutant: crates/editxr-app/src/editor.rs::handle_find_key (ignoring "ctrl+g" while Find owns input fails this test).
// traceability: untraced - R1074-253-FNCG-01 (#253) decoded Ctrl+G (Press and Repeat) cancels Find with Escape-equivalent query and notice cleanup across empty, ASCII, and Unicode fixtures.
#[test]
fn r1074_253_fncg_01_cancel() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None
    );

    let doc = "fox one\ncafé 界 fox middle\nfox two\n";
    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");

    for query in ["", "fox", "café 界 fox"] {
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            let cancel_key = decoded_key(KeyCode::Char('g'), KeyModifiers::CONTROL, kind, "ctrl+g");
            let (mut alias_app, _alias_dir) = create_test_app(doc);
            let (mut ref_app, _ref_dir) = create_test_app(doc);

            for app in [&mut alias_app, &mut ref_app] {
                app.cursor_row = 1;
                app.cursor_col = 2;
                app.handle_key("ctrl+f");
                assert!(app.find_query.is_some());
                type_query(app, query);
                if !query.is_empty() {
                    app.find_notice = Some("1 of 2 matches".into());
                }
            }

            let byte_before = alias_app.current_byte_offset();
            alias_app.handle_key(&cancel_key);
            ref_app.handle_key(&esc_key);

            assert!(
                alias_app.find_query.is_none(),
                "Ctrl+G must cancel Find (query={query:?})"
            );
            assert!(
                alias_app.find_notice.is_none(),
                "Ctrl+G must clear find_notice (query={query:?})"
            );
            assert_eq!(alias_app.current_byte_offset(), byte_before);
            assert_eq!(
                snapshot(&alias_app),
                snapshot(&ref_app),
                "Ctrl+G cancellation state must match Esc (query={query:?})"
            );
        }
    }
}

// mutant: crates/editxr-app/src/editor.rs::handle_find_key (confirming the search on "ctrl+g" jumps to the next match and leaves Find open, failing this test).
// traceability: untraced - R1074-253-FNCG-02 (#253) Ctrl+G cancellation preserves document bytes, revision, dirty state, path, caret byte offset, selection, and undo/redo history without jumping to a match, while Enter/Up search remains intact.
#[test]
fn r1074_253_fncg_02_no_action() {
    let cancel_key = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
    );

    let (mut app, _dir) = create_test_app("fox one\nmiddle line\nfox two\n");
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

    // Open Find with query "fox" and a prior match notice while caret sits between both matches.
    app.handle_key("ctrl+f");
    type_query(&mut app, "fox");
    app.find_notice = Some("Match 1 of 2".into());

    app.handle_key(&cancel_key);

    assert!(app.find_query.is_none());
    assert!(app.find_notice.is_none());
    assert_eq!(
        app.session.resolved_path_opt().map(Path::to_path_buf),
        path_before
    );
    assert_eq!(
        snapshot(&app),
        before,
        "Ctrl+G cancellation must not jump to a match or mutate editor/history state"
    );

    // Retain Enter (next) and Up (previous) search behavior after reopening Find.
    app.clear_selection();
    app.handle_key("ctrl+f");
    type_query(&mut app, "fox");
    app.handle_key("enter");
    assert_eq!(app.cursor_row, 2, "Enter must jump to the next fox match");
    assert!(app.find_query.is_some());
    assert!(app.find_notice.is_some());
    app.handle_key("up");
    assert_eq!(app.cursor_row, 0, "Up must jump to the previous fox match");
    app.handle_key(&cancel_key);
    assert!(app.find_query.is_none());
    assert!(app.find_notice.is_none());
}

// mutant: crates/editxr-app/src/editor.rs::handle_find_key (cancelling on ordinary printable "g" while Find owns input fails this test).
// traceability: untraced - R1074-253-FNCG-03 (#253) printable `g` keeps typing into Find, closed Find returns false and preserves ordinary Insert Image Ctrl+G, and higher-priority owners shield Find.
#[test]
fn r1074_253_fncg_03_owner_route() {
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

    // 1. Ordinary printable `g` while Find owns input types 'g' into the query instead of cancelling.
    let (mut type_app, _type_dir) = create_test_app("foggy\n");
    type_app.handle_key("ctrl+f");
    type_query(&mut type_app, "fo");
    type_app.handle_key(&plain_g);
    assert_eq!(
        type_app.find_query.as_deref(),
        Some("fog"),
        "printable g must append to Find query rather than cancel"
    );

    // 2. Closed Find: direct owner gate returns false with no state change.
    let (mut closed_app, _closed_dir) = create_test_app("fox one\nmiddle\nfox two\n");
    closed_app.notification = Some("keep-me".into());
    let closed_before = snapshot(&closed_app);
    assert!(
        !closed_app.try_find_key(&cancel_key),
        "closed Find must return false on ctrl+g"
    );
    assert_eq!(snapshot(&closed_app), closed_before);

    // 3. Closed Find full-route Ctrl+G preserves ordinary Insert Image behavior (matching Ctrl+Shift+I).
    let (mut fallback_app, _fallback_dir) = create_test_app("fox one\nmiddle\nfox two\n");
    let (mut primary_app, _primary_dir) = create_test_app("fox one\nmiddle\nfox two\n");
    let _ = fallback_app.render_frame(80, 24);
    let _ = primary_app.render_frame(80, 24);
    fallback_app.cursor_row = 1;
    primary_app.cursor_row = 1;

    fallback_app.handle_key(&cancel_key);
    primary_app.handle_key("ctrl+shift+i");
    assert!(fallback_app.find_query.is_none());
    assert_eq!(fallback_app.document_bytes(), primary_app.document_bytes());
    assert!(
        String::from_utf8(fallback_app.document_bytes())
            .expect("UTF-8")
            .contains("![image]("),
        "closed-Find Ctrl+G must run ordinary Insert Image"
    );
    assert_eq!(
        fallback_app.editor_state.document.revision(),
        primary_app.editor_state.document.revision()
    );
    assert_eq!(fallback_app.notification, primary_app.notification);

    // 4. Higher-priority owner (Command Palette) over open Find shields Find from Ctrl+G.
    let (mut pal_app, _pal_dir) = create_test_app("fox one\nfox two\n");
    pal_app.handle_key("ctrl+f");
    type_query(&mut pal_app, "fox");
    pal_app.open_command_palette();
    pal_app.command_palette.set_query("Find");
    let pal_bytes = pal_app.document_bytes();
    let pal_rev = pal_app.editor_state.document.revision().get();

    pal_app.handle_key(&cancel_key);
    // r1074-253-palette-ctrl-g-cancel: Command Palette cancels on Ctrl+G while shielding Find underneath.
    assert!(!pal_app.command_palette.is_open());
    assert_eq!(pal_app.command_palette.query(), "");
    assert_eq!(
        pal_app.find_query.as_deref(),
        Some("fox"),
        "higher-priority palette must keep Find query intact"
    );
    assert_eq!(pal_app.document_bytes(), pal_bytes);
    assert_eq!(pal_app.editor_state.document.revision().get(), pal_rev);
}
