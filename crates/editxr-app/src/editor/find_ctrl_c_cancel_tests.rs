//! R1085-253-FNCC-01..03: Decoded Ctrl+C (Press and Repeat) cancels the open
//! Find prompt identically to Esc/Ctrl+G, clearing `find_query` and
//! `find_notice` without jumping to a match or mutating document, clipboard,
//! selection, scroll, or `editxr_document::History`, while Release yields `None`,
//! printable `"c"` appends `'c'` to `find_query`, higher-priority owners
//! (`CommandPalette`, `DirtyExit`) shield the open Find prompt, and
//! closed-prompt Ctrl+C preserves normal editor selection copy.

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_document::History;
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
struct FindCancelSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    dirty: bool,
    caret: (usize, usize),
    byte_offset: usize,
    selection: (Option<usize>, Option<usize>),
    scroll: usize,
    clipboard: Option<String>,
    history: History,
    notification: Option<String>,
    find_query: Option<String>,
    find_notice: Option<String>,
}

fn snapshot(app: &EditorApp) -> FindCancelSnapshot {
    let rev = app.editor_state.document.revision().get();
    let saved = app.editor_state.document.saved_revision().get();
    FindCancelSnapshot {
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
        panic!("expected decode_event to produce InputEvent::Key for {expected} ({kind:?})");
    };
    assert_eq!(key, expected);
    key
}

// mutant: M1 omit "ctrl+c" from handle_find_key (key == "ctrl+g"); M2 map "ctrl+c" to "enter" in handle_find_key
// traceability: untraced - R1085-253-FNCC-01 (#253) decoded Ctrl+C (Press and Repeat) cancels Find with Escape/Ctrl+G-equivalent find_query and find_notice cleanup across empty/ASCII/Unicode queries with and without notice, while Release yields None.
#[test]
fn r1085_253_fncc_01_ctrl_c_press_and_repeat_cancel_find_like_esc_and_ctrl_g() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None,
        "terminal Release for Ctrl+C must decode to None"
    );

    let doc = "fox one\ncafé 界 fox middle\nfox two\n";
    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");

    for query in ["", "fox", "café 界 fox"] {
        for notice in [None, Some("1 of 2 matches")] {
            for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
                let cancel_key =
                    decoded_key(KeyCode::Char('c'), KeyModifiers::CONTROL, kind, "ctrl+c");
                let abort_key =
                    decoded_key(KeyCode::Char('g'), KeyModifiers::CONTROL, kind, "ctrl+g");

                let (mut cancel_app, _dir_c) = create_test_app(doc);
                let (mut esc_app, _dir_e) = create_test_app(doc);
                let (mut abort_app, _dir_g) = create_test_app(doc);

                for app in [&mut cancel_app, &mut esc_app, &mut abort_app] {
                    app.cursor_row = 1;
                    app.cursor_col = 2;
                    app.clipboard.set_internal_buffer("seeded-find-clipboard");
                    app.handle_key("ctrl+f");
                    assert!(app.find_query.is_some());
                    type_query(app, query);
                    app.find_notice = notice.map(str::to_owned);
                }

                let byte_before = cancel_app.current_byte_offset();
                cancel_app.handle_key(&cancel_key);
                esc_app.handle_key(&esc_key);
                abort_app.handle_key(&abort_key);

                assert!(
                    cancel_app.find_query.is_none(),
                    "Ctrl+C ({kind:?}) must clear find_query for query={query:?} notice={notice:?}"
                );
                assert!(
                    cancel_app.find_notice.is_none(),
                    "Ctrl+C ({kind:?}) must clear find_notice for query={query:?} notice={notice:?}"
                );
                assert_eq!(
                    cancel_app.current_byte_offset(),
                    byte_before,
                    "Ctrl+C ({kind:?}) must not jump caret for query={query:?}"
                );
                assert_eq!(
                    snapshot(&cancel_app),
                    snapshot(&esc_app),
                    "Ctrl+C ({kind:?}) state must match Esc twin (query={query:?}, notice={notice:?})"
                );
                assert_eq!(
                    snapshot(&cancel_app),
                    snapshot(&abort_app),
                    "Ctrl+C ({kind:?}) state must match Ctrl+G twin (query={query:?}, notice={notice:?})"
                );
            }
        }
    }
}

// mutant: M1 omit "ctrl+c" from handle_find_key (key == "ctrl+g"); M2 map "ctrl+c" to "enter" in handle_find_key
// traceability: untraced - R1085-253-FNCC-02 (#253) cancelling Find on Ctrl+C does not jump to a matching later occurrence and preserves dirty Unicode document bytes, revision, saved_revision, dirty flag, caret, selection, scroll, seeded clipboard, and full editxr_document::History.
#[test]
fn r1085_253_fncc_02_ctrl_c_cancel_no_jump_and_preserves_state_clipboard_and_history() {
    let doc = "alpha head\ncafé 🦀 middle line\nfox later match\n";
    let (mut app, _dir) = create_test_app(doc);
    let _ = app.render_frame(80, 24);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }

    // Build dirty Unicode state with both undo and redo history.
    app.handle_key("down");
    app.handle_key("!");
    app.handle_key("?");
    let bytes_after_two_edits = app.document_bytes();
    app.handle_key("ctrl+z");
    let rev_after_one_undo = app.editor_state.document.revision().get();
    let bytes_after_one_undo = app.document_bytes();

    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(1);
    app.selection_anchor_col = Some(6);
    app.scroll_offset = 1;
    app.clipboard.set_internal_buffer("seeded-find-clipboard");
    app.notification = None;

    let path_before: Option<PathBuf> = app.session.resolved_path_opt().map(Path::to_path_buf);
    let before = snapshot(&app);
    assert!(before.dirty, "expected dirty document state");
    assert!(!before.history.applied().is_empty());
    assert!(!before.history.redoable().is_empty());
    assert!(app.selection_range().is_some());
    assert_eq!(before.clipboard.as_deref(), Some("seeded-find-clipboard"));

    // Query "fox" matches line 2 later in the buffer, so M2 ("enter") would jump there.
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        app.handle_key("ctrl+f");
        type_query(&mut app, "fox");
        app.find_notice = Some("Match 1 of 1".into());

        let ctrl_c_key = decoded_key(KeyCode::Char('c'), KeyModifiers::CONTROL, kind, "ctrl+c");
        app.handle_key(&ctrl_c_key);

        assert!(
            app.find_query.is_none(),
            "Ctrl+C ({kind:?}) must clear find_query"
        );
        assert!(
            app.find_notice.is_none(),
            "Ctrl+C ({kind:?}) must clear find_notice"
        );
        assert_eq!(
            (app.cursor_row, app.cursor_col),
            (1, 2),
            "Ctrl+C ({kind:?}) must not jump caret to match on line 2"
        );
        assert_eq!(
            app.clipboard.internal_buffer(),
            Some("seeded-find-clipboard"),
            "Ctrl+C ({kind:?}) Find cancel must not copy active selection into clipboard"
        );
        assert_eq!(
            app.session.resolved_path_opt().map(Path::to_path_buf),
            path_before
        );
        assert_eq!(
            snapshot(&app),
            before,
            "Ctrl+C ({kind:?}) Find cancel must preserve full document, caret, selection, scroll, clipboard, and History"
        );
    }

    // Undo and redo history replay remains intact after Find cancellation.
    app.handle_key("ctrl+y");
    assert_eq!(
        app.editor_state.document.revision().get(),
        rev_after_one_undo + 1
    );
    assert_eq!(app.document_bytes(), bytes_after_two_edits);
    app.handle_key("ctrl+z");
    assert_eq!(
        app.editor_state.document.revision().get(),
        rev_after_one_undo + 2
    );
    assert_eq!(app.document_bytes(), bytes_after_one_undo);

    // Preserved Enter (next) and Up (previous) Find search controls.
    app.clear_selection();
    app.cursor_row = 0;
    app.cursor_col = 0;
    app.handle_key("ctrl+f");
    type_query(&mut app, "fox");
    app.handle_key("enter");
    assert_eq!(
        app.cursor_row, 2,
        "Enter must still jump to the later fox match"
    );
    assert!(app.find_query.is_some());
    assert!(app.find_notice.is_some());
    app.handle_key("esc");
    assert!(app.find_query.is_none());
}

// mutant: M3 map "c" to "esc" in handle_find_key; M1 omit "ctrl+c" from handle_find_key (key == "ctrl+g")
// traceability: untraced - R1085-253-FNCC-03 (#253) printable "c" appends 'c' to find_query, higher-priority CommandPalette and DirtyExit shield open Find, closed-prompt try_find_key("ctrl+c") returns false, and closed-prompt full-route Ctrl+C copies active selection into clipboard.
#[test]
fn r1085_253_fncc_03_printable_c_higher_owners_shield_and_closed_ctrl_c_copies_selection() {
    let ctrl_c_press = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+c",
    );

    // 1. Ordinary printable "c" (Press and Repeat) appends 'c' to find_query and keeps Find open.
    let (mut type_app, _type_dir) = create_test_app("cobalt cat\n");
    type_app.handle_key("ctrl+f");
    type_app.find_notice = Some("No matches".into());
    for (idx, kind) in [KeyEventKind::Press, KeyEventKind::Repeat]
        .into_iter()
        .enumerate()
    {
        let plain_c = decoded_key(KeyCode::Char('c'), KeyModifiers::NONE, kind, "c");
        type_app.handle_key(&plain_c);
        let expected = if idx == 0 { "c" } else { "cc" };
        assert_eq!(
            type_app.find_query.as_deref(),
            Some(expected),
            "printable 'c' ({kind:?}) must append to find_query rather than cancel"
        );
    }

    // 2. Higher-priority owner: CommandPalette open over Find shields Find from Ctrl+C.
    let (mut pal_app, _pal_dir) = create_test_app("cobalt one\ncobalt two\n");
    pal_app.handle_key("ctrl+f");
    type_query(&mut pal_app, "cobalt");
    pal_app.find_notice = Some("1 of 2 matches".into());
    pal_app.open_command_palette();
    pal_app.command_palette.set_query("Find");
    let pal_bytes = pal_app.document_bytes();
    let pal_rev = pal_app.editor_state.document.revision().get();

    pal_app.handle_key(&ctrl_c_press);
    assert!(
        !pal_app.command_palette.is_open(),
        "CommandPalette must close on first Ctrl+C"
    );
    assert_eq!(
        pal_app.find_query.as_deref(),
        Some("cobalt"),
        "CommandPalette must shield underlying Find query from Ctrl+C"
    );
    assert_eq!(pal_app.find_notice.as_deref(), Some("1 of 2 matches"));
    assert_eq!(pal_app.document_bytes(), pal_bytes);
    assert_eq!(pal_app.editor_state.document.revision().get(), pal_rev);

    // Now unshielded Find cancels cleanly on Ctrl+C.
    pal_app.handle_key(&ctrl_c_press);
    assert!(pal_app.find_query.is_none());
    assert!(pal_app.find_notice.is_none());

    // 3. Higher-priority owner: DirtyExit prompt over Find shields Find from Ctrl+C.
    let (mut exit_app, _exit_dir) = create_test_app("cobalt one\n");
    let _ = exit_app.render_frame(80, 24);
    if !exit_app.raw_view {
        exit_app.handle_key("ctrl+r");
    }
    exit_app.handle_key("!");
    exit_app.handle_key("ctrl+f");
    type_query(&mut exit_app, "cobalt");
    exit_app.find_notice = Some("keep-find".into());
    exit_app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);

    exit_app.handle_key(&ctrl_c_press);
    assert_eq!(
        exit_app.exit_phase,
        ExitPhase::Editing,
        "DirtyExit must consume Ctrl+C and cancel quit"
    );
    assert_eq!(
        exit_app.find_query.as_deref(),
        Some("cobalt"),
        "DirtyExit must shield underlying Find query from Ctrl+C"
    );
    assert_eq!(exit_app.find_notice.as_deref(), Some("keep-find"));

    // 4. Closed Find: try_find_key returns false, and full-route Ctrl+C copies active selection.
    let (mut copy_app, _copy_dir) = create_test_app("cobalt sky\nsecond line\n");
    let _ = copy_app.render_frame(80, 24);
    copy_app.clipboard.set_internal_buffer("before-copy");
    for _ in 0..6 {
        copy_app.handle_key("shift+right");
    }
    assert_eq!(copy_app.selection_range(), Some((0, 6)));
    assert!(copy_app.find_query.is_none());
    assert!(
        !copy_app.try_find_key(&ctrl_c_press),
        "closed Find must return false from try_find_key(\"ctrl+c\")"
    );
    assert_eq!(copy_app.clipboard.internal_buffer(), Some("before-copy"));

    copy_app.handle_key(&ctrl_c_press);
    assert!(copy_app.find_query.is_none());
    assert_eq!(
        copy_app.clipboard.internal_buffer(),
        Some("cobalt"),
        "closed-prompt Ctrl+C must copy the active selection into clipboard"
    );
}
