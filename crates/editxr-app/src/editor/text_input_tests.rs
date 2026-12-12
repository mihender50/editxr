//! Tests for EX-253 lane A: typing of `+` and Space, Delete, a selection that
//! typing replaces, cut/copy/paste, and a context menu that owns the keyboard.
//!
//! Each test names the clause it witnesses in `features.yaml`. The tests press
//! keys through `handle_key` and `handle_mouse`, the two doors the terminal loop
//! uses, and read the document back from the rope, so none of them can pass by
//! asking the helper they exercise.
//!
//! Enumeration source, where a test states an invariant: the key names are the
//! ones `editxr-terminal`'s `canonical_key` produces (`space`, `delete`,
//! `shift+right`, `ctrl+x`), not names invented here.

use super::tests::create_test_app;
use super::*;

fn doc_text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).expect("the fixtures are UTF-8")
}

fn revision(app: &EditorApp) -> u64 {
    app.editor_state.document.revision().get()
}

fn keys(app: &mut EditorApp, names: &[&str]) {
    for name in names {
        app.handle_key(name);
    }
}

fn app_at(text: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(text);
    let _ = app.render_frame(80, 24);
    (app, dir)
}

/// What the terminal sends for a left drag: a press where it starts, then one
/// drag report naming the cell the pointer is on now (`start == end`).
fn drag(app: &mut EditorApp, from: (usize, usize), to: (usize, usize)) {
    app.handle_mouse(&MouseInput::CursorPosition {
        row: from.0,
        col: from.1,
    });
    app.handle_mouse(&MouseInput::SelectionRange {
        start_row: to.0,
        start_col: to.1,
        end_row: to.0,
        end_col: to.1,
    });
}

fn right_click(app: &mut EditorApp, row: usize, col: usize) {
    app.handle_mouse(&MouseInput::RightClick { row, col });
}

/// The span between the anchor and the caret, read from the fields and the rope
/// and not from the code under test: the text strictly between the two, in
/// whichever order, or `None` when there is no anchor or it is the caret.
fn selected(app: &EditorApp) -> Option<String> {
    let rope = app.editor_state.document.rope();
    let at = |row: usize, col: usize| rope.byte_of_row(row) + col;
    let anchor = at(app.selection_anchor_row?, app.selection_anchor_col?);
    let caret = at(app.cursor_row, app.cursor_col);
    if anchor == caret {
        return None;
    }
    rope.slice_to_string(anchor.min(caret)..anchor.max(caret))
        .ok()
}

fn clipboard_bytes_queued(app: &EditorApp) -> String {
    String::from_utf8_lossy(&app.pending_graphics).into_owned()
}

// ---------------------------------------------------------------------------
// F2: `+` and Space type everywhere text is typed
// ---------------------------------------------------------------------------

// traceability: F-049-EVT-01 - a key naming one printable character, `+` and Space included, inserts it at the caret.
#[test]
fn ti_plus_and_space_type_into_the_body() {
    let (mut app, _dir) = app_at("hello\n");
    keys(&mut app, &["a", "+", "space", "b"]);
    assert_eq!(doc_text(&app), "a+ bhello\n");
    assert_eq!(app.cursor_col, 4, "the caret is after the four typed bytes");
}

// traceability: F-049-EVT-01 - the same key arrives from the terminal as `+`, with or without Shift.
#[test]
fn ti_a_plus_from_the_terminal_reaches_the_document() {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    let (mut app, _dir) = app_at("x\n");
    for modifiers in [KeyModifiers::NONE, KeyModifiers::SHIFT] {
        let event = Event::Key(KeyEvent::new(KeyCode::Char('+'), modifiers));
        let Some(editxr_core::command::InputEvent::Key(name)) =
            editxr_terminal::decode_event(&event)
        else {
            panic!("a plus with {modifiers:?} produced no key event");
        };
        app.handle_key(&name);
    }
    assert_eq!(doc_text(&app), "++x\n", "both spellings of the plus insert");
}

// traceability: F-029-EVT-02 - the palette query takes a plus and a space like any other character.
#[test]
fn ti_plus_and_space_type_into_the_palette_query() {
    let (mut app, _dir) = app_at("hello\n");
    keys(&mut app, &["ctrl+p", "a", "+", "space", "b"]);
    assert_eq!(app.command_palette.query(), "a+ b");
    assert_eq!(doc_text(&app), "hello\n", "nothing reached the document");
}

// traceability: F-029-EVT-03 - the intent prompt takes a plus and a space like any other character.
#[test]
fn ti_plus_and_space_type_into_the_intent_prompt() {
    let (mut app, _dir) = app_at("hello\n");
    keys(&mut app, &["ctrl+i", "a", "+", "space", "b"]);
    assert!(app.intent_input_active, "the prompt is up");
    assert_eq!(app.intent_prompt_buffer, "a+ b");
    assert_eq!(doc_text(&app), "hello\n");
}

// traceability: F-029-UNW-02 - a named key is not text in the palette query or the intent prompt.
#[test]
fn ti_named_keys_are_not_typed_into_the_prompts() {
    let named = [
        "left", "right", "home", "end", "tab", "f1", "delete", "alt+x", "alt++",
    ];
    let (mut app, _dir) = app_at("hello\n");
    app.handle_key("ctrl+p");
    keys(&mut app, &named);
    assert_eq!(
        app.command_palette.query(),
        "",
        "no key name became the query"
    );
    app.handle_key("esc");

    app.handle_key("ctrl+i");
    keys(&mut app, &named);
    assert_eq!(
        app.intent_prompt_buffer, "",
        "no key name became the prompt"
    );
}

// traceability: F-035-EVT-01 - the Save As destination takes a Space like any other character.
#[test]
fn ti_space_types_into_the_save_as_destination() {
    let (mut app, _dir) = app_at("hello\n");
    keys(&mut app, &["ctrl+shift+s", "a", "space", "b", "+"]);
    assert_eq!(app.save_as_destination.as_deref(), Some("a b+"));
}

// traceability: F-036-EVT-01 - the Find query takes a Space like any other character.
#[test]
fn ti_space_types_into_the_find_query() {
    let (mut app, _dir) = app_at("hello\n");
    keys(&mut app, &["ctrl+f", "a", "space", "b", "+"]);
    assert_eq!(app.find_query.as_deref(), Some("a b+"));
}

// traceability: F-049-UNW-02 - a key that is a chord or a name inserts nothing into the document.
#[test]
fn ti_a_chord_or_a_named_key_types_nothing_into_the_body() {
    let (mut app, _dir) = app_at("hello\n");
    let before = revision(&app);
    keys(
        &mut app,
        &[
            "alt++",
            "alt+x",
            "ctrl+shift+x",
            "f5",
            "tab",
            "insert",
            "null",
        ],
    );
    assert_eq!(doc_text(&app), "hello\n");
    assert_eq!(revision(&app), before, "and no edit was committed");
}

// ---------------------------------------------------------------------------
// F4a: Delete
// ---------------------------------------------------------------------------

// traceability: F-049-EVT-02 - Delete removes the one character after the caret and leaves the caret in place.
#[test]
fn ti_delete_removes_the_character_after_the_caret() {
    let (mut app, _dir) = app_at("hello\n");
    app.handle_key("delete");
    assert_eq!(doc_text(&app), "ello\n");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    keys(&mut app, &["right", "delete"]);
    assert_eq!(
        doc_text(&app),
        "elo\n",
        "the second Delete is one character too"
    );
    assert_eq!(app.cursor_col, 1);
}

// traceability: F-049-EVT-02 - Delete removes a whole multi-byte character, never half of one.
#[test]
fn ti_delete_removes_a_whole_multibyte_character() {
    let (mut app, _dir) = app_at("a\u{e9}\u{4e2d}b\n");
    keys(&mut app, &["right", "delete"]);
    assert_eq!(
        doc_text(&app),
        "a\u{4e2d}b\n",
        "the two-byte e-acute is gone"
    );
    app.handle_key("delete");
    assert_eq!(doc_text(&app), "ab\n", "and the three-byte CJK character");
    assert_eq!(app.cursor_col, 1);
}

// traceability: F-049-EVT-03 - Delete at the end of a line removes the line break and joins the next line.
#[test]
fn ti_delete_at_line_end_joins_the_next_line() {
    let (mut app, _dir) = app_at("one\ntwo\n");
    keys(&mut app, &["end", "delete"]);
    assert_eq!(doc_text(&app), "onetwo\n");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, 3),
        "the caret stays at the seam"
    );
}

// traceability: F-049-EVT-03 - in a CRLF file the whole two-byte line break goes, not half of it.
#[test]
fn ti_delete_at_line_end_joins_across_a_crlf_break() {
    let (mut app, _dir) = app_at("one\r\ntwo\r\n");
    keys(&mut app, &["end", "delete"]);
    assert_eq!(doc_text(&app), "onetwo\r\n");
}

// traceability: F-049-EVT-04 - Delete at the end of the document changes nothing and commits nothing.
#[test]
fn ti_delete_at_the_end_of_the_document_changes_nothing() {
    let (mut app, _dir) = app_at("abc");
    keys(&mut app, &["end"]);
    let before = revision(&app);
    app.handle_key("delete");
    assert_eq!(doc_text(&app), "abc");
    assert_eq!(revision(&app), before, "the revision did not move");
}

// traceability: F-049-UNW-03 - Delete in a read-only document is refused with a notice and the document is unchanged.
#[test]
fn ti_delete_in_a_read_only_document_is_refused() {
    let (mut app, _dir) = app_at("hello\n");
    app.readonly = true;
    app.handle_key("delete");
    assert_eq!(doc_text(&app), "hello\n");
    assert_eq!(
        app.notification.as_deref(),
        Some("Cannot edit: document is read-only")
    );
}

// ---------------------------------------------------------------------------
// F4c: a selection is replaced or removed by an edit
// ---------------------------------------------------------------------------

// traceability: F-006-EVT-03 - a drag anchors at the cell the press landed on, and later drag reports keep that anchor.
#[test]
fn ti_a_drag_anchors_at_the_press_and_keeps_the_anchor() {
    let (mut app, _dir) = app_at("hello\nsecond\n");
    app.handle_mouse(&MouseInput::CursorPosition { row: 0, col: 1 });
    for end in [2, 3, 4] {
        app.handle_mouse(&MouseInput::SelectionRange {
            start_row: 0,
            start_col: end,
            end_row: 0,
            end_col: end,
        });
        assert_eq!(
            (app.selection_anchor_row, app.selection_anchor_col),
            (Some(0), Some(1)),
            "the anchor is the press cell after the report ending at column {end}"
        );
    }
    assert_eq!(
        selected(&app).as_deref(),
        Some("ell"),
        "the cell under the pointer at the end is not in the span"
    );
}

// traceability: F-006-STA-01 - typing over a selection replaces exactly the selected range, as one edit.
#[test]
fn ti_typing_replaces_the_selection_in_one_edit() {
    let (mut app, _dir) = app_at("hello\nsecond\n");
    drag(&mut app, (0, 1), (0, 4));
    let before = revision(&app);
    app.handle_key("Z");
    assert_eq!(doc_text(&app), "hZo\nsecond\n");
    assert_eq!(revision(&app), before + 1, "one transaction");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, 2),
        "the caret follows the Z"
    );
    assert!(
        app.selection_anchor_row.is_none(),
        "and the selection is gone"
    );
    app.handle_key("ctrl+z");
    assert_eq!(
        doc_text(&app),
        "hello\nsecond\n",
        "one Ctrl+Z restores it all"
    );
}

// traceability: F-006-STA-01 - a selection that crosses a line break is replaced whole, in either drag direction.
#[test]
fn ti_a_selection_across_lines_is_replaced_in_either_direction() {
    for (from, to) in [((0, 3), (1, 2)), ((1, 2), (0, 3))] {
        let (mut app, _dir) = app_at("hello\nsecond\n");
        drag(&mut app, from, to);
        app.handle_key("X");
        assert_eq!(doc_text(&app), "helXcond\n", "drag {from:?} to {to:?}");
        assert_eq!((app.cursor_row, app.cursor_col), (0, 4));
    }
}

// traceability: F-006-STA-01 - Space and Enter are typing too: they replace the selection.
#[test]
fn ti_space_and_enter_replace_the_selection() {
    let (mut app, _dir) = app_at("hello\n");
    drag(&mut app, (0, 1), (0, 4));
    app.handle_key("space");
    assert_eq!(doc_text(&app), "h o\n");
    let (mut app, _dir) = app_at("hello\n");
    drag(&mut app, (0, 1), (0, 4));
    app.handle_key("enter");
    assert_eq!(doc_text(&app), "h\no\n");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 0));
}

// traceability: F-006-EVT-02 - Backspace with a selection deletes exactly the selected range in one edit.
#[test]
fn ti_backspace_deletes_the_selection() {
    let (mut app, _dir) = app_at("hello\n");
    drag(&mut app, (0, 1), (0, 4));
    let before = revision(&app);
    app.handle_key("backspace");
    assert_eq!(
        doc_text(&app),
        "ho\n",
        "the range, not one character before it"
    );
    assert_eq!(revision(&app), before + 1);
    assert_eq!(app.cursor_col, 1);
}

// traceability: F-006-EVT-02 - Delete with a selection deletes exactly the selected range, not the character after it.
#[test]
fn ti_delete_deletes_the_selection() {
    let (mut app, _dir) = app_at("hello\n");
    drag(&mut app, (0, 1), (0, 4));
    app.handle_key("delete");
    assert_eq!(doc_text(&app), "ho\n");
    assert_eq!(app.cursor_col, 1);
}

// traceability: F-006-EVT-02 - a selection of multi-byte characters is removed whole.
#[test]
fn ti_a_multibyte_selection_is_removed_whole() {
    // Columns: a 0, \u{e9} 1, \u{4e2d} 2 and 3 (a wide character), b 4. The click
    // mapping counts columns, so the drag ends on `b` in column 4.
    let (mut app, _dir) = app_at("a\u{e9}\u{4e2d}b\n");
    drag(&mut app, (0, 1), (0, 4));
    app.handle_key("delete");
    assert_eq!(doc_text(&app), "ab\n");
}

// traceability: F-006-UNW-03 - in a read-only document an edit over a selection is refused and the selection stays.
#[test]
fn ti_edits_over_a_selection_in_a_read_only_document_are_refused() {
    for key in ["Z", "backspace", "delete", "ctrl+x", "enter"] {
        let (mut app, _dir) = app_at("hello\n");
        drag(&mut app, (0, 1), (0, 4));
        app.readonly = true;
        app.handle_key(key);
        assert_eq!(doc_text(&app), "hello\n", "key {key}");
        assert!(selected(&app).is_some(), "key {key} kept the selection");
        assert_eq!(
            app.notification.as_deref(),
            Some("Cannot edit: document is read-only"),
            "key {key} said why"
        );
    }
}

// traceability: F-006-EVT-04 - Shift+arrows move the caret as the plain arrow does and extend the selection from where it started.
#[test]
fn ti_shift_arrows_extend_the_selection() {
    let (mut app, _dir) = app_at("hello\nsecond\n");
    keys(
        &mut app,
        &["right", "shift+right", "shift+right", "shift+right"],
    );
    assert_eq!(selected(&app).as_deref(), Some("ell"));
    app.handle_key("shift+left");
    assert_eq!(
        selected(&app).as_deref(),
        Some("el"),
        "shrinks from the caret end"
    );
    app.handle_key("shift+down");
    assert_eq!(app.cursor_row, 1, "the caret moved down as Down does");
    assert_eq!(selected(&app).as_deref(), Some("ello\nsec"));
    app.handle_key("Z");
    assert_eq!(doc_text(&app), "hZond\n");
}

// traceability: F-006-EVT-04 - a Shift+arrow that cannot move leaves no selection behind.
#[test]
fn ti_shift_arrow_at_the_edge_selects_nothing() {
    let (mut app, _dir) = app_at("hello\n");
    app.handle_key("shift+left");
    assert_eq!(selected(&app), None, "anchor and caret are the same place");
    app.handle_key("x");
    assert_eq!(
        doc_text(&app),
        "xhello\n",
        "so the next key is plain typing"
    );
}

// traceability: F-006-EVT-05 - a plain movement key ends the selection.
#[test]
fn ti_plain_movement_ends_the_selection() {
    for key in [
        "left",
        "right",
        "up",
        "down",
        "home",
        "end",
        "page-up",
        "page-down",
    ] {
        let (mut app, _dir) = app_at("hello\nsecond\n");
        drag(&mut app, (0, 1), (0, 4));
        assert!(selected(&app).is_some());
        app.handle_key(key);
        assert_eq!(selected(&app), None, "after {key}");
        assert!(
            app.selection_anchor_row.is_none(),
            "after {key} the anchor is gone"
        );
    }
}

// traceability: F-006-EVT-06 - undo ends the selection, so a key typed after it never replaces text that is no longer there.
#[test]
fn ti_undo_ends_the_selection() {
    let (mut app, _dir) = app_at("hello\n");
    keys(&mut app, &["Z", "Z"]);
    // The anchor is away from column 0, where undo puts the caret, so a
    // selection that survived would span 0..4 and the next key would replace it.
    drag(&mut app, (0, 4), (0, 2));
    assert!(selected(&app).is_some());
    app.handle_key("ctrl+z");
    assert!(app.selection_anchor_row.is_none());
    app.handle_key("Q");
    assert_eq!(
        doc_text(&app),
        "QZhello\n",
        "Q was inserted, nothing was replaced"
    );
    // Undo with nothing to undo moves no caret and changes no revision, so
    // only the history branch itself can end the selection ("when undo arrives").
    let (mut app, _dir) = app_at("hello\n");
    drag(&mut app, (0, 1), (0, 4));
    app.handle_key("ctrl+z");
    assert!(
        app.selection_anchor_row.is_none(),
        "an empty undo still ends it"
    );
}

// traceability: F-006-EVT-06 - redo ends the selection too: the redo leg is its own branch of the history keys.
#[test]
fn ti_redo_ends_the_selection() {
    let (mut app, _dir) = app_at("hello\n");
    keys(&mut app, &["Z", "Z", "ctrl+z"]);
    assert_eq!(doc_text(&app), "Zhello\n", "positive control: the undo ran");
    drag(&mut app, (0, 4), (0, 2));
    assert!(selected(&app).is_some());
    app.handle_key("ctrl+y");
    assert_eq!(
        doc_text(&app),
        "ZZhello\n",
        "positive control: the redo ran"
    );
    assert!(
        app.selection_anchor_row.is_none(),
        "redo dropped the anchor"
    );
    assert_eq!(selected(&app), None);
    app.handle_key("Q");
    assert_eq!(
        doc_text(&app),
        "QZZhello\n",
        "Q was inserted, nothing was replaced"
    );
    // Redo with nothing to redo moves no caret and changes no revision, so
    // only the history branch itself can end the selection ("when redo arrives").
    let (mut app, _dir) = app_at("hello\n");
    drag(&mut app, (0, 1), (0, 4));
    app.handle_key("ctrl+y");
    assert!(
        app.selection_anchor_row.is_none(),
        "an empty redo still ends it"
    );
}

// ---------------------------------------------------------------------------
// F4e/F4f: cut, copy, paste
// ---------------------------------------------------------------------------

// traceability: F-007-EVT-03 - Ctrl+C copies the selected text through the clipboard chain and leaves the document and the selection alone.
#[test]
fn ti_ctrl_c_copies_the_selection_and_leaves_the_document() {
    let (mut app, _dir) = app_at("hello\nsecond\n");
    drag(&mut app, (0, 1), (0, 4));
    let before = revision(&app);
    app.handle_key("ctrl+c");
    assert_eq!(doc_text(&app), "hello\nsecond\n");
    assert_eq!(revision(&app), before);
    assert!(selected(&app).is_some(), "the selection survives a copy");
    keys(&mut app, &["down", "end", "ctrl+v"]);
    assert_eq!(
        doc_text(&app),
        "hello\nsecondell\n",
        "the clipboard holds the span"
    );
}

// traceability: F-007-EVT-01 - a copy is offered to the terminal as an OSC 52 sequence, which is written to the terminal and never to the document.
#[test]
fn ti_a_copy_queues_an_osc52_sequence_for_the_terminal() {
    let (mut app, _dir) = app_at("hello\n");
    drag(&mut app, (0, 1), (0, 4));
    app.handle_key("ctrl+c");
    // "ell" in base64 is "ZWxs".
    assert!(
        clipboard_bytes_queued(&app).contains("52;c;ZWxs"),
        "queued bytes: {:?}",
        clipboard_bytes_queued(&app)
    );
    assert_eq!(
        doc_text(&app),
        "hello\n",
        "and the document has no escape in it"
    );
}

// traceability: F-007-EVT-04 - Ctrl+X copies the selection and removes it in one edit.
#[test]
fn ti_ctrl_x_cuts_the_selection_in_one_edit() {
    let (mut app, _dir) = app_at("hello\nsecond\n");
    drag(&mut app, (0, 1), (0, 4));
    let before = revision(&app);
    app.handle_key("ctrl+x");
    assert_eq!(doc_text(&app), "ho\nsecond\n");
    assert_eq!(revision(&app), before + 1, "one transaction");
    assert_eq!(app.cursor_col, 1);
    app.handle_key("ctrl+v");
    assert_eq!(
        doc_text(&app),
        "hello\nsecond\n",
        "the clipboard holds the cut text"
    );
    keys(&mut app, &["ctrl+z", "ctrl+z"]);
    assert_eq!(
        doc_text(&app),
        "hello\nsecond\n",
        "undo steps back through paste and cut"
    );
}

// traceability: F-007-EVT-05 - Ctrl+V inserts the clipboard text at the caret as one edit and puts the caret after it.
#[test]
fn ti_ctrl_v_pastes_at_the_caret() {
    let (mut app, _dir) = app_at("hello\nsecond\n");
    drag(&mut app, (0, 1), (0, 4));
    keys(&mut app, &["ctrl+c", "down", "end"]);
    let before = revision(&app);
    app.handle_key("ctrl+v");
    assert_eq!(
        doc_text(&app),
        "hello\nsecondell\n",
        "pasted at the caret, not at the copy site"
    );
    assert_eq!(revision(&app), before + 1);
    assert_eq!((app.cursor_row, app.cursor_col), (1, 9));
}

// traceability: F-007-EVT-05 - Ctrl+V over a selection replaces it, and a multi-line paste lands the caret after its last line.
#[test]
fn ti_ctrl_v_replaces_the_selection_and_handles_a_multi_line_clipboard() {
    let (mut app, _dir) = app_at("one\ntwo\nthree\n");
    drag(&mut app, (0, 1), (1, 2));
    keys(&mut app, &["ctrl+x"]);
    assert_eq!(doc_text(&app), "oo\nthree\n");
    drag(&mut app, (1, 1), (1, 3));
    app.handle_key("ctrl+v");
    assert_eq!(doc_text(&app), "oo\ntne\ntwee\n");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (2, 2),
        "after the last pasted line"
    );
}

// traceability: F-007-EVT-05 - the pasted line break takes the file's own line ending, and the caret still lands after the text.
#[test]
fn ti_ctrl_v_in_a_crlf_file_keeps_the_caret_after_the_pasted_text() {
    let (mut app, _dir) = app_at("x\r\ny\r\nab\r\n");
    drag(&mut app, (0, 0), (1, 1));
    keys(&mut app, &["ctrl+c", "down", "end", "ctrl+v"]);
    assert_eq!(doc_text(&app), "x\r\ny\r\nabx\r\ny\r\n");
    assert_eq!((app.cursor_row, app.cursor_col), (3, 1));
}

// traceability: F-007-UNW-04 - in a read-only document Ctrl+X and Ctrl+V leave the document and the clipboard as they were and say so.
#[test]
fn ti_cut_and_paste_in_a_read_only_document_are_refused() {
    let (mut app, _dir) = app_at("hello\nsecond\n");
    drag(&mut app, (0, 0), (0, 2));
    app.handle_key("ctrl+c"); // the clipboard holds "he"
    drag(&mut app, (1, 0), (1, 3)); // "sec" is selected
    app.readonly = true;
    app.handle_key("ctrl+x");
    assert_eq!(doc_text(&app), "hello\nsecond\n", "a cut is refused");
    app.handle_key("ctrl+v");
    assert_eq!(
        doc_text(&app),
        "hello\nsecond\n",
        "a paste over the selection is refused"
    );
    app.handle_mouse(&MouseInput::CursorPosition { row: 0, col: 5 });
    app.handle_key("ctrl+v");
    assert_eq!(
        doc_text(&app),
        "hello\nsecond\n",
        "and so is a paste with no selection"
    );
    assert_eq!(
        app.notification.as_deref(),
        Some("Cannot edit: document is read-only")
    );
    app.readonly = false;
    app.handle_key("ctrl+v");
    assert_eq!(
        doc_text(&app),
        "hellohe\nsecond\n",
        "the refused cut did not replace the clipboard: it still holds the earlier copy"
    );
}

// traceability: F-007-UNW-06 - Ctrl+V with nothing copied changes nothing and says so.
#[test]
fn ti_ctrl_v_with_an_empty_clipboard_changes_nothing() {
    let (mut app, _dir) = app_at("hello\n");
    let before = revision(&app);
    app.handle_key("ctrl+v");
    assert_eq!(doc_text(&app), "hello\n");
    assert_eq!(revision(&app), before);
    assert_eq!(app.notification.as_deref(), Some("Clipboard is empty"));
}

// traceability: F-007-UNW-03 - Ctrl+C with no selection changes nothing, puts nothing on the clipboard and says so.
#[test]
fn ti_copy_without_a_selection_changes_nothing() {
    let (mut app, _dir) = app_at("hello\n");
    let before = revision(&app);
    app.handle_key("ctrl+c");
    assert_eq!(
        app.notification.as_deref(),
        Some("Nothing selected to copy")
    );
    assert_eq!(doc_text(&app), "hello\n");
    assert_eq!(revision(&app), before);
    assert_eq!(clipboard_bytes_queued(&app), "", "no OSC 52 was queued");
    app.handle_key("ctrl+v");
    assert_eq!(
        doc_text(&app),
        "hello\n",
        "and nothing was put on the clipboard"
    );
}

// traceability: F-007-UNW-05 - Ctrl+X with no selection changes nothing, puts nothing on the clipboard and says so.
#[test]
fn ti_cut_without_a_selection_changes_nothing() {
    let (mut app, _dir) = app_at("hello\n");
    let before = revision(&app);
    app.handle_key("ctrl+x");
    assert_eq!(app.notification.as_deref(), Some("Nothing selected to cut"));
    assert_eq!(doc_text(&app), "hello\n");
    assert_eq!(revision(&app), before);
    assert_eq!(clipboard_bytes_queued(&app), "", "no OSC 52 was queued");
    app.handle_key("ctrl+v");
    assert_eq!(
        doc_text(&app),
        "hello\n",
        "and nothing was put on the clipboard"
    );
}

// traceability: F-007-UNW-01 - a copy the chain refuses leaves the document and the selection as they were, and F-007-UNW-02 says why.
#[test]
fn ti_a_refused_copy_leaves_the_document_and_the_selection() {
    let line = "a".repeat(100_001);
    let (mut app, _dir) = app_at(&format!("{line}\n"));
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(0);
    app.cursor_col = line.len();
    let before = revision(&app);
    app.handle_key("ctrl+x");
    assert_eq!(revision(&app), before, "the document is untouched");
    assert!(selected(&app).is_some(), "the selection is kept");
    let notice = app.notification.clone().unwrap_or_default();
    app.handle_key("ctrl+v");
    assert_eq!(
        revision(&app),
        before,
        "and the clipboard took nothing to paste"
    );
    assert!(
        notice.contains("exceeds maximum limit"),
        "the notice names the reason: {notice:?}"
    );
}

// ---------------------------------------------------------------------------
// F3: the context menu owns the keyboard
// ---------------------------------------------------------------------------

// traceability: F-010-STA-02 - while the context menu is open every key but Up, Down, Enter, Esc and Ctrl+Q is consumed and edits nothing.
#[test]
fn ti_an_open_menu_consumes_the_keys_it_does_not_use() {
    let (mut app, _dir) = app_at("hello world\nsecond line\n");
    right_click(&mut app, 1, 3);
    assert!(app.context_menu.is_some());
    let before = (
        doc_text(&app),
        revision(&app),
        app.cursor_row,
        app.cursor_col,
    );
    for key in [
        "z",
        "+",
        "space",
        "backspace",
        "delete",
        "left",
        "right",
        "home",
        "end",
        "page-down",
        "shift+right",
        "ctrl+v",
        "ctrl+x",
        // r1076-253-context-menu-ctrl-c-cancel: Ctrl+C dismisses the open menu like Esc (context_menu_ctrl_c_cancel_tests.rs).
        "ctrl+z",
        "ctrl+t",
        "tab",
    ] {
        app.handle_key(key);
        assert!(app.context_menu.is_some(), "{key} must not close the menu");
        assert_eq!(
            (
                doc_text(&app),
                revision(&app),
                app.cursor_row,
                app.cursor_col
            ),
            before,
            "{key} must not reach the document or move the caret"
        );
    }
}

// traceability: F-010-EVT-03 - Enter runs the highlighted action and closes the menu, after Down (F-010-EVT-02) moved the highlight.
#[test]
fn ti_enter_closes_the_menu_and_the_other_keys_did_not() {
    let (mut app, _dir) = app_at("hello world\nsecond line\n");
    right_click(&mut app, 1, 3);
    keys(&mut app, &["z", "down"]);
    assert_eq!(
        app.context_menu.as_ref().map(|m| m.selected_index),
        Some(1),
        "Down moved the highlight to Copy"
    );
    app.handle_key("enter");
    assert!(app.context_menu.is_none(), "Enter closes the menu");
    assert_eq!(
        doc_text(&app),
        "hello world\nsecond line\n",
        "Copy with no selection edits nothing"
    );
}

// traceability: F-010-EVT-03 - choosing Paste from the menu pastes the clipboard at the click.
#[test]
fn ti_paste_from_the_menu_inserts_at_the_click() {
    let (mut app, _dir) = app_at("hello\nsecond\n");
    drag(&mut app, (0, 0), (0, 2));
    app.handle_key("ctrl+c");
    // A left click ends the selection; with one standing, Paste would replace
    // it (F-010-EVT-08 keeps it across a right-click).
    app.handle_mouse(&MouseInput::CursorPosition { row: 1, col: 0 });
    right_click(&mut app, 1, 3);
    keys(&mut app, &["down", "down", "enter"]);
    assert_eq!(doc_text(&app), "hello\nsecheond\n");
    assert!(app.context_menu.is_none());
}

// traceability: F-010-UNW-02 - an action nothing applies yet closes the menu with a notice naming it and edits nothing.
#[test]
fn ti_an_action_that_is_not_applied_yet_says_so() {
    let (mut app, _dir) = app_at("```rust\nlet x = 1;\n```\n");
    right_click(&mut app, 1, 3);
    app.handle_key("enter");
    assert!(app.context_menu.is_none());
    assert_eq!(doc_text(&app), "```rust\nlet x = 1;\n```\n");
    let notice = app.notification.clone().unwrap_or_default();
    assert!(
        notice.contains("Copy Code Block") && notice.contains("not available"),
        "{notice:?}"
    );
}

// traceability: F-010-EVT-04 - Esc closes the menu, and the keys after it are typing again.
#[test]
fn ti_esc_closes_the_menu_and_typing_resumes() {
    let (mut app, _dir) = app_at("hello world\nsecond line\n");
    right_click(&mut app, 1, 3);
    app.handle_key("z");
    assert_eq!(
        doc_text(&app),
        "hello world\nsecond line\n",
        "z was swallowed"
    );
    app.handle_key("esc");
    assert!(app.context_menu.is_none());
    app.handle_key("z");
    assert_eq!(
        doc_text(&app),
        "hello world\nseczond line\n",
        "z types once the menu is closed"
    );
}

// traceability: F-010-EVT-05 - a left press dismisses the menu and is then handled as a click, so a reader who clicks away is not left typing into it.
#[test]
fn ti_a_click_closes_the_menu() {
    let (mut app, _dir) = app_at("hello\nsecond\n");
    right_click(&mut app, 0, 1);
    assert!(app.context_menu.is_some());
    app.handle_mouse(&MouseInput::CursorPosition { row: 1, col: 2 });
    assert!(app.context_menu.is_none(), "a press closes it");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (1, 2),
        "and moves the caret"
    );
    app.handle_key("z");
    assert_eq!(doc_text(&app), "hello\nsezcond\n", "and the next key types");
}

// traceability: F-010-EVT-07 - a drag dismisses the menu and is then handled as a drag.
#[test]
fn ti_a_drag_closes_the_menu() {
    let (mut app, _dir) = app_at("hello\nsecond\n");
    right_click(&mut app, 0, 1);
    assert!(app.context_menu.is_some());
    drag(&mut app, (1, 1), (1, 4));
    assert!(app.context_menu.is_none(), "a drag closes it");
    assert_eq!(
        selected(&app).as_deref(),
        Some("eco"),
        "and selects the span"
    );
    app.handle_key("z");
    assert_eq!(doc_text(&app), "hello\nsznd\n", "and the next key types");
}

// traceability: F-010-EVT-06 - Ctrl+Q with the menu open closes the menu and then quits as it would without one.
#[test]
fn ti_ctrl_q_passes_through_an_open_menu() {
    let (mut app, _dir) = app_at("hello\n");
    right_click(&mut app, 0, 1);
    app.handle_key("ctrl+q");
    assert!(app.context_menu.is_none());
    assert!(app.should_quit(), "a clean document quits");
}

// traceability: F-010-EVT-06 - a menu opened over the intent prompt (which the open refusal does not list) takes the keys, and Ctrl+Q closes it and then reaches the prompt as it would with no menu.
#[test]
fn ti_a_menu_over_the_intent_prompt_takes_the_keys_and_ctrl_q_reaches_the_prompt() {
    let (mut app, _dir) = app_at("hello\n");
    keys(&mut app, &["ctrl+i", "a"]);
    assert_eq!(
        app.intent_prompt_buffer, "a",
        "positive control: the prompt takes a key"
    );
    right_click(&mut app, 0, 1);
    assert!(app.context_menu.is_some(), "the menu opens over the prompt");
    app.handle_key("b");
    assert_eq!(app.intent_prompt_buffer, "a", "the menu swallowed b");
    app.handle_key("ctrl+q");
    assert!(app.context_menu.is_none(), "Ctrl+Q closed the menu");
    assert!(app.intent_input_active, "the prompt is still up");
    assert!(
        !app.should_quit(),
        "and Ctrl+Q reached the prompt, which does not quit"
    );
    app.handle_key("c");
    assert_eq!(
        app.intent_prompt_buffer, "ac",
        "the prompt has the keyboard again"
    );
}

// traceability: F-055-EVT-34 - the menu branch of the key chain comes after the image gesture ends, so a key the menu consumes still ends it.
#[test]
fn ti_a_key_the_menu_consumes_still_ends_the_image_gesture() {
    let (mut app, _dir) = app_at("alpha\nbeta\n");
    app.handle_mouse(&MouseInput::InsertImage { row: 1, col: 0 });
    assert!(
        app.selected_image.is_some(),
        "the insert selected the new block"
    );
    app.open_context_menu(0, 0);
    assert!(app.context_menu.is_some());
    let text = doc_text(&app);
    app.handle_key("z");
    assert!(
        app.selected_image.is_none(),
        "the gesture ended before the menu took the key"
    );
    assert_eq!(doc_text(&app), text, "and the menu still consumed it");
}

// ---------------------------------------------------------------------------
// Repair after Sentinel (825a383): carets, selections and menus
// ---------------------------------------------------------------------------

/// Types `text` one key at a time, Space as its key name.
fn type_text(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        if ch == ' ' {
            app.handle_key("space");
        } else {
            app.handle_key(&ch.to_string());
        }
    }
}

// traceability: F-006-EVT-07 - a Find jump moves the caret, so it ends the selection; the key typed after it inserts at the match.
#[test]
fn ti_a_find_jump_ends_the_selection() {
    let text = "hello world\nfoo bar\n";
    // Both ways a selection is made: Shift+Right, and a mouse drag.
    for how in ["shift+right", "drag"] {
        let (mut app, _dir) = app_at(text);
        if how == "drag" {
            drag(&mut app, (0, 0), (0, 2));
        } else {
            keys(&mut app, &["shift+right", "shift+right"]);
        }
        assert_eq!(
            selected(&app).as_deref(),
            Some("he"),
            "{how}: positive control"
        );
        keys(&mut app, &["ctrl+f", "b", "a", "r"]);
        assert_eq!(
            selected(&app).as_deref(),
            Some("he"),
            "{how}: typing a query moves no caret"
        );
        app.handle_key("enter");
        assert_eq!((app.cursor_row, app.cursor_col), (1, 4), "{how}: the jump");
        assert_eq!(selected(&app), None, "{how}: the jump ended the selection");
        assert!(
            app.selection_anchor_row.is_none(),
            "{how}: and dropped the anchor"
        );
        app.handle_key("esc");
        app.handle_key("Z");
        assert_eq!(doc_text(&app), "hello world\nfoo Zbar\n", "{how}");
    }
}

// traceability: F-006-EVT-07 - a Find that matches nothing moves no caret, so the selection stands.
#[test]
fn ti_a_find_with_no_match_keeps_the_selection() {
    let (mut app, _dir) = app_at("hello world\nfoo bar\n");
    keys(&mut app, &["shift+right", "shift+right"]);
    keys(&mut app, &["ctrl+f", "q", "q", "enter", "esc"]);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, 2),
        "the caret did not move"
    );
    assert_eq!(selected(&app).as_deref(), Some("he"));
}

// traceability: F-006-EVT-09 - a palette command that changes the document ends the selection, so the key after it does not replace stale text.
#[test]
fn ti_a_palette_command_that_edits_ends_the_selection() {
    let (mut app, _dir) = app_at("- Item A: 10\n- Item B: 20\n");
    keys(&mut app, &["end", "shift+left", "shift+left"]);
    assert_eq!(selected(&app).as_deref(), Some("10"), "positive control");
    // The palette runs `intent.dispatch`, which opens the prompt; the prompt
    // stages a preview and `y` commits it as a transaction.
    keys(&mut app, &["ctrl+p"]);
    type_text(&mut app, "intent");
    app.handle_key("enter");
    assert!(
        app.intent_input_active,
        "the palette command opened the prompt"
    );
    type_text(&mut app, "convert to table");
    app.handle_key("enter");
    assert!(app.consent_preview.is_some(), "the preview is staged");
    let before = revision(&app);
    app.handle_key("y");
    assert!(
        revision(&app) > before,
        "positive control: the command edited"
    );
    assert!(
        app.selection_anchor_row.is_none(),
        "the edit dropped the anchor"
    );
    let len = doc_text(&app).len();
    app.handle_key("Z");
    assert_eq!(
        doc_text(&app).len(),
        len + 1,
        "Z was inserted, nothing was replaced"
    );
}

// traceability: F-006-EVT-08 - a press on an image block's corner ends the text selection, so the key typed after the resize inserts.
#[test]
fn ti_a_press_on_an_image_corner_ends_the_text_selection() {
    let text = "alpha\n![a](x.png){width=10c height=4c}\nafter\n";
    let (mut app, _dir) = app_at(text);
    drag(&mut app, (0, 1), (0, 4));
    assert_eq!(selected(&app).as_deref(), Some("lph"), "positive control");
    // The block is 10 by 4 at screen rows 1..=4, so its corner is row 4, col 9.
    app.handle_mouse(&MouseInput::CursorPosition { row: 4, col: 9 });
    assert!(
        app.selected_image.is_some(),
        "positive control: the corner was pressed"
    );
    assert_eq!(selected(&app), None, "the press ended the text selection");
    app.handle_key("alt+right");
    app.handle_key("Z");
    let result = doc_text(&app);
    assert!(
        result.starts_with("alphZa\n") && result.contains("width=11c"),
        "Z inserted at the caret and the block grew: {result:?}"
    );
}

// traceability: F-049-UNW-02 - a key name that is one control character types nothing, in the body or in a prompt.
#[test]
fn ti_a_control_character_key_types_nothing() {
    // U+0085 is what an unbracketed paste can deliver as a `Char`; the others
    // are the C0 range's edges and DEL.
    let controls = [
        "\u{85}", "\u{7}", "\u{1}", "\u{1b}", "\u{7f}", "\u{9f}", "\t", "\n", "\r",
    ];
    for key in controls {
        assert_eq!(text_input::printable(key), None, "{key:?} is not a glyph");
    }
    assert_eq!(
        text_input::printable("e"),
        Some('e'),
        "positive control: a glyph"
    );
    assert_eq!(
        text_input::printable("\u{301}"),
        Some('\u{301}'),
        "a combining mark is a glyph"
    );
    let (mut app, _dir) = app_at("hello\n");
    for key in controls {
        app.handle_key(key);
    }
    assert_eq!(
        doc_text(&app),
        "hello\n",
        "no control character reached the document"
    );
    app.handle_key("ctrl+p");
    for key in controls {
        app.handle_key(key);
    }
    assert_eq!(app.command_palette.query(), "", "nor the palette query");
}

// traceability: F-006-EVT-04 - Shift+Up and Shift+Down move the caret as Up and Down do and extend the selection.
#[test]
fn ti_shift_up_and_down_extend_the_selection() {
    let (mut app, _dir) = app_at("hello\nsecond\nthird\n");
    keys(&mut app, &["down", "right", "right"]);
    app.handle_key("shift+up");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, 2),
        "the caret moved up"
    );
    assert_eq!(selected(&app).as_deref(), Some("llo\nse"));
    app.handle_key("shift+down");
    assert_eq!(
        selected(&app),
        None,
        "back where it started: nothing selected"
    );
    app.handle_key("shift+down");
    assert_eq!(
        selected(&app).as_deref(),
        Some("cond\nth"),
        "down one row from there"
    );
    app.handle_key("Z");
    assert_eq!(doc_text(&app), "hello\nseZird\n");
}

// traceability: F-010-EVT-02 - Up moves the highlight to the previous action and wraps from the first to the last.
#[test]
fn ti_up_in_the_menu_moves_the_highlight() {
    let (mut app, _dir) = app_at("hello world\nsecond line\n");
    right_click(&mut app, 1, 3);
    let last = app.context_menu.as_ref().map_or(0, |m| m.actions.len() - 1);
    assert!(last >= 2, "Cut, Copy and Paste at least");
    assert_eq!(app.context_menu.as_ref().map(|m| m.selected_index), Some(0));
    app.handle_key("up");
    assert_eq!(
        app.context_menu.as_ref().map(|m| m.selected_index),
        Some(last),
        "Up from the first action wraps to the last"
    );
    app.handle_key("up");
    assert_eq!(
        app.context_menu.as_ref().map(|m| m.selected_index),
        Some(last - 1),
        "and Up again moves back one"
    );
    assert_eq!(doc_text(&app), "hello world\nsecond line\n");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (1, 3),
        "the caret did not move"
    );
}

// traceability: F-010-EVT-08 - a right-click inside a standing selection keeps the selection and the caret, and opens the menu at the click.
// mutant: replacing (start..end).contains(&click_offset) with !(start..end).contains(&click_offset) in handle_right_click clears the standing selection on inside right-click
#[test]
fn ti_a_right_click_keeps_the_selection() {
    let (mut app, _dir) = app_at("hello\nsecond\n");
    drag(&mut app, (0, 1), (0, 4));
    let caret = (app.cursor_row, app.cursor_col);
    // Every byte inside the half-open selection [1, 4): start (1), interior (2), and end - 1 (3).
    for (row, col) in [(0, 1), (0, 2), (0, 3)] {
        right_click(&mut app, row, col);
        assert!(
            app.context_menu.is_some(),
            "the menu opened at ({row}, {col})"
        );
        assert_eq!(
            selected(&app).as_deref(),
            Some("ell"),
            "click at ({row}, {col}) kept it"
        );
        assert_eq!(
            (app.cursor_row, app.cursor_col),
            caret,
            "and did not move the caret"
        );
        app.handle_key("esc");
    }
    // Right-to-left selection: caret is at start (0, 1), anchor at end (0, 4).
    drag(&mut app, (0, 4), (0, 1));
    assert_eq!((app.cursor_row, app.cursor_col), (0, 1));
    for (row, col) in [(0, 1), (0, 3)] {
        right_click(&mut app, row, col);
        assert!(app.context_menu.is_some());
        assert_eq!(selected(&app).as_deref(), Some("ell"));
        assert_eq!((app.cursor_row, app.cursor_col), (0, 1));
        app.handle_key("esc");
    }
    // With no selection the caret still goes to the click, as before.
    app.handle_mouse(&MouseInput::CursorPosition { row: 0, col: 0 });
    right_click(&mut app, 1, 3);
    assert_eq!((app.cursor_row, app.cursor_col), (1, 3));
    assert_eq!(selected(&app), None);
}

// traceability: F-010-EVT-09 - Cut from the menu cuts the selection as Ctrl+X does.
#[test]
fn ti_cut_from_the_menu_cuts_the_selection() {
    let (mut app, _dir) = app_at("hello\nsecond\n");
    drag(&mut app, (0, 1), (0, 4));
    right_click(&mut app, 0, 2);
    assert_eq!(
        app.context_menu.as_ref().map(|m| m.selected_index),
        Some(0),
        "Cut is first"
    );
    let before = revision(&app);
    app.handle_key("enter");
    assert!(app.context_menu.is_none());
    assert_eq!(doc_text(&app), "ho\nsecond\n");
    assert_eq!(revision(&app), before + 1, "one transaction");
    assert_eq!(app.notification.as_deref(), Some("Cut 3 characters"));
    assert!(
        clipboard_bytes_queued(&app).contains("]52;c;"),
        "and it reached the clipboard"
    );
    app.handle_key("ctrl+v");
    assert_eq!(
        doc_text(&app),
        "hello\nsecond\n",
        "Ctrl+V pastes what was cut"
    );
}

// traceability: F-010-EVT-10 - Copy from the menu copies the selection as Ctrl+C does and leaves the document.
#[test]
fn ti_copy_from_the_menu_copies_the_selection() {
    let (mut app, _dir) = app_at("hello\nsecond\n");
    drag(&mut app, (0, 1), (0, 4));
    right_click(&mut app, 0, 2);
    app.handle_key("down");
    let before = revision(&app);
    app.handle_key("enter");
    assert!(app.context_menu.is_none());
    assert_eq!(doc_text(&app), "hello\nsecond\n");
    assert_eq!(revision(&app), before);
    assert_eq!(app.notification.as_deref(), Some("Copied 3 characters"));
    // ZWxs is the base64 of `ell`.
    assert!(
        clipboard_bytes_queued(&app).contains("]52;c;ZWxs"),
        "OSC 52 carries the span"
    );
    assert_eq!(
        selected(&app).as_deref(),
        Some("ell"),
        "and the selection stands"
    );
}

// traceability: F-010-UNW-03 - Cut from the menu with no selection changes nothing and says nothing is selected.
#[test]
fn ti_cut_from_the_menu_without_a_selection_says_so() {
    let (mut app, _dir) = app_at("hello\nsecond\n");
    right_click(&mut app, 0, 2);
    let before = revision(&app);
    app.handle_key("enter");
    assert!(app.context_menu.is_none());
    assert_eq!(doc_text(&app), "hello\nsecond\n");
    assert_eq!(revision(&app), before);
    assert_eq!(app.notification.as_deref(), Some("Nothing selected to cut"));
}

// traceability: F-010-UNW-04 - Copy from the menu with no selection changes nothing and says nothing is selected.
#[test]
fn ti_copy_from_the_menu_without_a_selection_says_so() {
    let (mut app, _dir) = app_at("hello\nsecond\n");
    right_click(&mut app, 0, 2);
    app.handle_key("down");
    app.handle_key("enter");
    assert!(app.context_menu.is_none());
    assert_eq!(doc_text(&app), "hello\nsecond\n");
    assert_eq!(
        app.notification.as_deref(),
        Some("Nothing selected to copy")
    );
    assert_eq!(
        clipboard_bytes_queued(&app),
        "",
        "nothing reached the clipboard"
    );
}

// traceability: F-010-EVT-08 - with a selection standing, Paste from the menu replaces it, as Ctrl+V does.
#[test]
fn ti_paste_from_the_menu_replaces_a_standing_selection() {
    let (mut app, _dir) = app_at("hello\nsecond\n");
    drag(&mut app, (0, 0), (0, 2));
    app.handle_key("ctrl+c");
    drag(&mut app, (1, 1), (1, 4));
    right_click(&mut app, 1, 2);
    keys(&mut app, &["down", "down", "enter"]);
    assert_eq!(
        doc_text(&app),
        "hello\nshend\n",
        "`eco` was replaced by the copied `he`"
    );
}

// traceability: F-037-UBI-01 - Enter at the end of a non-empty bullet continues the list in one revision.
#[test]
fn ex390_red_enter_at_the_end_of_a_bullet_continues_the_list() {
    let (mut app, _dir) = app_at("- item\n");
    keys(&mut app, &["end"]);
    let before = revision(&app);
    app.handle_key("enter");
    assert_eq!(doc_text(&app), "- item\n- \n");
    assert_eq!(revision(&app), before + 1);
    assert_eq!((app.cursor_row, app.cursor_col), (1, 2));
}

// traceability: F-038-UBI-01 - Mark Complete from the context menu checks the task in one revision.
// mutant: replacing (start..end).contains(&click_offset) with !(start..end).contains(&click_offset) in handle_right_click clears the standing selection on inside right-click
#[test]
fn ti_task_toggle_uses_the_clicked_row_with_a_selection_and_undoes_once() {
    let (mut app, _dir) = app_at("hello\n- [x] task one\n");
    drag(&mut app, (1, 6), (0, 2));
    let before = revision(&app);
    right_click(&mut app, 1, 3);
    assert_eq!(app.cursor_row, 0);
    app.handle_key("enter");
    assert_eq!(doc_text(&app), "hello\n- [ ] task one\n");
    assert_eq!(revision(&app), before + 1);
    app.handle_key("ctrl+z");
    assert_eq!(doc_text(&app), "hello\n- [x] task one\n");
}

// traceability: F-038-UNW-01 - a read-only task toggle reports refusal without a partial mutation.
#[test]
fn ti_task_toggle_readonly_preserves_source_and_revision() {
    let (mut app, _dir) = app_at("- [ ] task one\n");
    app.readonly = true;
    let before = revision(&app);
    keys(&mut app, &["shift+f10", "enter"]);
    assert_eq!(doc_text(&app), "- [ ] task one\n");
    assert_eq!(revision(&app), before);
    assert!(app
        .notification
        .as_deref()
        .unwrap_or_default()
        .contains("read-only"));
}

// traceability: F-038-UBI-01 - Shift+F10 opens at a nonzero caret row without moving the caret.
#[test]
fn ti_shift_f10_opens_at_the_caret() {
    let (mut app, _dir) = app_at("hello\n- [ ] task one\n");
    keys(&mut app, &["down", "right", "shift+f10"]);
    assert_eq!(app.context_menu.as_ref().unwrap().click_position, (1, 1));
    assert_eq!((app.cursor_row, app.cursor_col), (1, 1));
    app.handle_key("enter");
    assert_eq!(doc_text(&app), "hello\n- [x] task one\n");
}

// traceability: F-038-UBI-01 - Mark Complete from the context menu checks the task in one revision.
#[test]
fn ex390_red_mark_complete_from_the_menu_checks_the_task_in_one_revision() {
    let (mut app, _dir) = app_at("- [ ] task one\n");
    let before = revision(&app);
    right_click(&mut app, 0, 3);
    app.handle_key("enter");
    assert_eq!(doc_text(&app), "- [x] task one\n");
    assert_eq!(revision(&app), before + 1);
}

// traceability: F-038-UBI-01 - Shift+F10 opens the context menu at the caret, so the toggle has a keyboard path.
#[test]
fn ex390_red_shift_f10_marks_a_task_complete_from_the_keyboard() {
    let (mut app, _dir) = app_at("- [ ] task one\n");
    keys(&mut app, &["shift+f10", "enter"]);
    assert_eq!(doc_text(&app), "- [x] task one\n");
}

// ---------------------------------------------------------------------------
// F-037: List / Indentation Editing (app-level wiring; the core helper is
// `editxr_core::list_editing`). These tests drive the keys through
// `handle_key` and read the rope back, so they witness the wiring, not the
// helper, and they are the reach witness for flipping F-037 reach: no.
// ---------------------------------------------------------------------------

// traceability: F-037-UBI-01 - pressing Enter on a non-empty unordered item
// continues the list with a new marker, in one revision.
#[test]
fn ti_enter_continues_an_unordered_list_item() {
    let (mut app, _dir) = app_at("- Alpha");
    keys(&mut app, &["end"]);
    let before = revision(&app);
    keys(&mut app, &["enter"]);
    let after = revision(&app);
    assert_eq!(
        doc_text(&app),
        "- Alpha\n- ",
        "Enter on a non-empty bullet inserts a new marker"
    );
    assert_eq!(after, before + 1, "buffer revision shall be before + 1");
    assert_eq!(app.cursor_row, 1, "the caret is on the new line");
    assert_eq!(
        app.cursor_col, 2,
        "the caret sits after the second list marker's editable position"
    );
}

// traceability: F-037-UBI-01 - pressing Enter on an EMPTY bullet exits the
// list: the marker is deleted and the line becomes blank, in one revision.
#[test]
fn ti_enter_on_an_empty_bullet_exits_the_list() {
    let (mut app, _dir) = app_at("- Alpha\n- ");
    keys(&mut app, &["down", "end"]);
    let before = revision(&app);
    keys(&mut app, &["enter"]);
    let after = revision(&app);
    assert_eq!(
        doc_text(&app),
        "- Alpha\n",
        "the empty marker is deleted and the line is blank"
    );
    assert_eq!(after, before + 1, "buffer revision shall be before + 1");
    assert_eq!(app.cursor_row, 1, "the caret remains on row 1");
    assert_eq!(app.cursor_col, 0, "the line is blank and caret is at col 0");

    // Single undo restores the empty bullet
    keys(&mut app, &["ctrl+z"]);
    assert_eq!(
        doc_text(&app),
        "- Alpha\n- ",
        "Undo shall restore '- Alpha\\n- ' in one undo operation"
    );
}

// traceability: F-037-UBI-01 - the ordered-list marker is continued too.
#[test]
fn ti_enter_continues_an_ordered_list_item() {
    let (mut app, _dir) = app_at("1. Alpha");
    keys(&mut app, &["end"]);
    let before = revision(&app);
    keys(&mut app, &["enter"]);
    let after = revision(&app);
    assert_eq!(
        doc_text(&app),
        "1. Alpha\n2. ",
        "the next number is written"
    );
    assert_eq!(after, before + 1, "buffer revision shall be before + 1");
    assert_eq!(app.cursor_row, 1, "the caret is on the new line");
    assert_eq!(app.cursor_col, 3, "the caret sits after the new marker");
}

// traceability: untraced - #560 extends F-037 Enter wiring to ordered-parenthesis markers.
#[test]
fn ti_enter_continues_an_ordered_parenthesis_item() {
    let (mut app, _dir) = app_at("1) Alpha");
    keys(&mut app, &["end"]);
    let before = revision(&app);
    keys(&mut app, &["enter"]);
    assert_eq!(doc_text(&app), "1) Alpha\n2) ");
    assert_eq!(revision(&app), before + 1);
    assert_eq!((app.cursor_row, app.cursor_col), (1, 3));
    keys(&mut app, &["ctrl+z"]);
    assert_eq!(doc_text(&app), "1) Alpha");
}

// traceability: untraced - #560 requires Tab to indent a recognised list item in one revision.
#[test]
fn ti_tab_indents_ordered_parenthesis_item_but_not_plain_text() {
    let (mut app, _dir) = app_at("1) Alpha");
    keys(&mut app, &["end"]);
    let before = revision(&app);
    keys(&mut app, &["tab"]);
    assert_eq!(doc_text(&app), "  1) Alpha");
    assert_eq!(revision(&app), before + 1);
    assert_eq!(app.cursor_col, "  1) Alpha".len());
    keys(&mut app, &["ctrl+z"]);
    assert_eq!(doc_text(&app), "1) Alpha");

    let (mut plain, _dir) = app_at("plain 1) Alpha");
    keys(&mut plain, &["end"]);
    let before = revision(&plain);
    keys(&mut plain, &["tab"]);
    assert_eq!(doc_text(&plain), "plain 1) Alpha");
    assert_eq!(revision(&plain), before);
}

// traceability: F-037-UNW-01 - a list line is not created from a paragraph:
// Enter on a plain line is a newline, not a marker.
#[test]
fn ti_enter_on_a_paragraph_is_a_plain_newline() {
    let (mut app, _dir) = app_at("plain text");
    keys(&mut app, &["end"]);
    let before = revision(&app);
    keys(&mut app, &["enter"]);
    let after = revision(&app);
    assert_eq!(doc_text(&app), "plain text\n");
    assert_eq!(after, before + 1, "buffer revision shall be before + 1");
    assert_eq!(app.cursor_row, 1, "caret is on the next line");
    assert_eq!(app.cursor_col, 0, "caret is at column 0");
}

// traceability: F-037-UNW-01 - the exit leaves the document revision advanced
// by exactly one, so the change is undoable as a single step.
#[test]
fn ti_list_exit_is_one_revision() {
    let (mut app, _dir) = app_at("- Alpha\n- ");
    keys(&mut app, &["down", "end"]);
    let before = revision(&app);
    keys(&mut app, &["enter"]);
    let after = revision(&app);
    assert_eq!(
        after,
        before + 1,
        "the exit is one committed revision, not a partial mutation"
    );
    assert_eq!(doc_text(&app), "- Alpha\n", "marker was removed");
    keys(&mut app, &["ctrl+z"]);
    assert_eq!(
        doc_text(&app),
        "- Alpha\n- ",
        "Undo shall restore '- Alpha\\n- ' in one undo operation"
    );
}

// traceability: F-037-UBI-01 - CRLF line endings are preserved when continuing a list item.
#[test]
fn ti_enter_crlf_continues_with_crlf() {
    let (mut app, _dir) = app_at("- Alpha\r\n- Beta\r\n");
    keys(&mut app, &["home", "end"]);
    let before = revision(&app);
    keys(&mut app, &["enter"]);
    assert_eq!(revision(&app), before + 1);
    assert_eq!(
        doc_text(&app),
        "- Alpha\r\n- \r\n- Beta\r\n",
        "Enter on CRLF bullet continues with CRLF"
    );
    assert_eq!(app.cursor_row, 1);
    assert_eq!(app.cursor_col, 2);
}

// traceability: F-037-UBI-01 - CRLF line endings are preserved when exiting a list item.
#[test]
fn ti_enter_crlf_empty_bullet_exits_preserving_crlf() {
    let (mut app, _dir) = app_at("- Alpha\r\n- \r\n");
    keys(&mut app, &["down", "end"]);
    let before = revision(&app);
    keys(&mut app, &["enter"]);
    assert_eq!(revision(&app), before + 1);
    assert_eq!(
        doc_text(&app),
        "- Alpha\r\n\r\n",
        "empty bullet is deleted, preserving CRLF"
    );
    assert_eq!(app.cursor_row, 1);
    assert_eq!(app.cursor_col, 0);

    // Single undo restores CRLF empty bullet
    keys(&mut app, &["ctrl+z"]);
    assert_eq!(
        doc_text(&app),
        "- Alpha\r\n- \r\n",
        "single undo restores CRLF bullet"
    );
}

// traceability: F-037-UBI-01 - mid-line enter on a final line without trailing newline preserves following text.
#[test]
fn ti_midline_enter_preserves_trailing_text_without_newline() {
    let (mut app, _dir) = app_at("- item");
    // Move caret after "- i": right, right, right
    keys(&mut app, &["right", "right", "right"]);
    let before = revision(&app);
    keys(&mut app, &["enter"]);
    assert_eq!(revision(&app), before + 1);
    assert_eq!(
        doc_text(&app),
        "- i\ntem",
        "mid-line Enter splits line and does not drop trailing text"
    );
}

// traceability: F-037-UBI-01 - non-ASCII list item ("- é") continues when cursor is at the end.
#[test]
fn ti_enter_continues_non_ascii_unordered_list_item() {
    let (mut app, _dir) = app_at("- é");
    keys(&mut app, &["end"]);
    let before = revision(&app);
    keys(&mut app, &["enter"]);
    assert_eq!(revision(&app), before + 1);
    assert_eq!(
        doc_text(&app),
        "- é\n- ",
        "Enter at end of non-ASCII bullet continues the list"
    );
    assert_eq!(app.cursor_row, 1);
    assert_eq!(app.cursor_col, 2);

    // Also verify arrow key movement through non-ASCII characters lands at the end
    let (mut app2, _dir) = app_at("- é");
    keys(&mut app2, &["home", "right", "right", "right"]);
    let before2 = revision(&app2);
    keys(&mut app2, &["enter"]);
    assert_eq!(revision(&app2), before2 + 1);
    assert_eq!(
        doc_text(&app2),
        "- é\n- ",
        "Enter after right-arrow navigation over non-ASCII bullet continues the list"
    );
    assert_eq!(app2.cursor_row, 1);
    assert_eq!(app2.cursor_col, 2);
}

// traceability: F-010-EVT-11 - a right-click outside a standing selection moves the caret to the click, ends the selection, and opens the menu at the click so Paste inserts there and undoes in one step.
// mutant: replacing (start..end).contains(&click_offset) with (start..=end).contains(&click_offset) in handle_right_click fails at exclusive selection end (0, 4)
#[test]
fn context_menu_right_click_outside_selection_moves_caret_and_paste_undoes_once() {
    let (mut app, _dir) = app_at("hello\nsecond\n");

    // 1. Exact boundary checks around half-open selection [1, 4) ("ell" on row 0):
    //    start - 1 = (0, 0) and end = (0, 4) are both outside the selection.
    for outside in [(0, 0), (0, 4), (1, 3)] {
        drag(&mut app, (0, 1), (0, 4));
        assert_eq!(selected(&app).as_deref(), Some("ell"));
        right_click(&mut app, outside.0, outside.1);
        assert!(app.context_menu.is_some(), "menu opened at {outside:?}");
        assert_eq!((app.cursor_row, app.cursor_col), outside);
        assert_eq!(selected(&app), None);
        assert!(app.selection_anchor_row.is_none() && app.selection_anchor_col.is_none());
        app.handle_key("esc");
    }

    // Right-to-left selection [1, 4) (anchor at (0, 4), caret at (0, 1)):
    // clicking at the upper bound (0, 4) is outside and moves the caret to (0, 4).
    drag(&mut app, (0, 4), (0, 1));
    assert_eq!(selected(&app).as_deref(), Some("ell"));
    right_click(&mut app, 0, 4);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 4));
    assert_eq!(selected(&app), None);
    assert!(app.selection_anchor_row.is_none());
    app.handle_key("esc");

    // 2. Measured OQ7 scenario: selection on row 0, copy, right-click row 1,
    //    Paste from context menu inserts at row 1 and leaves row 0 unchanged;
    //    one undo restores.
    drag(&mut app, (0, 1), (0, 4));
    app.handle_key("ctrl+c");
    assert_eq!(selected(&app).as_deref(), Some("ell"));
    let before = revision(&app);
    right_click(&mut app, 1, 3);
    assert!(app.context_menu.is_some());
    assert_eq!((app.cursor_row, app.cursor_col), (1, 3));
    assert_eq!(selected(&app), None);
    assert!(app.selection_anchor_row.is_none());

    keys(&mut app, &["down", "down", "enter"]);
    assert!(app.context_menu.is_none());
    assert_eq!(doc_text(&app), "hello\nsecellond\n");
    assert_eq!(revision(&app), before + 1);

    app.handle_key("ctrl+z");
    assert_eq!(doc_text(&app), "hello\nsecond\n");
    assert_eq!(revision(&app), before + 2);

    // 3. Wide CJK + emoji characters: 'a' (col 0, byte 0), '中' (cols 1..3, bytes 1..4),
    //    '😀' (cols 3..5, bytes 4..8), 'b' (col 5, byte 8).
    let (mut wide_app, _dir) = app_at("a\u{4e2d}\u{1f600}b\ntail\n");
    drag(&mut wide_app, (0, 1), (0, 3));
    assert_eq!(selected(&wide_app).as_deref(), Some("\u{4e2d}"));
    right_click(&mut wide_app, 0, 1);
    assert_eq!(selected(&wide_app).as_deref(), Some("\u{4e2d}"));
    wide_app.handle_key("esc");
    right_click(&mut wide_app, 0, 3);
    assert_eq!((wide_app.cursor_row, wide_app.cursor_col), (0, 4));
    assert_eq!(selected(&wide_app), None);
    wide_app.handle_key("esc");

    // 4. Narrow terminal with soft_wrap enabled: selection [0, 5) ("alpha") on visual row 0;
    //    right-clicking at exclusive end (0, 5) or wrapped visual row 1 (1, 0) moves caret and clears selection.
    let (mut wrap_app, _dir) = create_test_app("alpha beta gamma\nsecond\n");
    wrap_app.set_soft_wrap(true);
    let _ = wrap_app.render_frame(12, 8);
    drag(&mut wrap_app, (0, 0), (0, 5));
    assert_eq!(selected(&wrap_app).as_deref(), Some("alpha"));
    right_click(&mut wrap_app, 0, 2);
    assert_eq!(selected(&wrap_app).as_deref(), Some("alpha"));
    wrap_app.handle_key("esc");
    right_click(&mut wrap_app, 0, 5);
    assert_eq!(selected(&wrap_app), None);
    assert_eq!((wrap_app.cursor_row, wrap_app.cursor_col), (0, 5));
    wrap_app.handle_key("esc");
    drag(&mut wrap_app, (0, 0), (0, 5));
    right_click(&mut wrap_app, 1, 0);
    assert_eq!(selected(&wrap_app), None);
    assert_eq!(wrap_app.cursor_row, 0);
    assert!(wrap_app.cursor_col >= 6);
}

// traceability: F-010-EVT-11 - closed-menu control: dismissing the context menu with Esc after a right-click inside or outside a selection leaves the document and revision untouched, and subsequent typing acts at the resulting selection or moved caret.
// mutant: replacing (start..end).contains(&click_offset) with (start..=end).contains(&click_offset) in handle_right_click fails at exclusive selection end (0, 4)
#[test]
fn context_menu_right_click_closed_menu_control() {
    // Control A: right-click inside selection, close with Esc -> selection stands and typing replaces it.
    let (mut app, _dir) = app_at("hello\nsecond\n");
    drag(&mut app, (0, 1), (0, 4));
    let before = revision(&app);
    right_click(&mut app, 0, 2);
    assert!(app.context_menu.is_some());
    app.handle_key("esc");
    assert!(app.context_menu.is_none());
    assert_eq!(revision(&app), before);
    assert_eq!(doc_text(&app), "hello\nsecond\n");
    assert_eq!(selected(&app).as_deref(), Some("ell"));
    app.handle_key("Z");
    assert_eq!(doc_text(&app), "hZo\nsecond\n");

    // Control B1: right-click at exclusive selection end (0, 4), close with Esc -> selection cleared, typing inserts at (0, 4).
    let (mut end_app, _dir) = app_at("hello\nsecond\n");
    drag(&mut end_app, (0, 1), (0, 4));
    let before_end = revision(&end_app);
    right_click(&mut end_app, 0, 4);
    assert!(end_app.context_menu.is_some());
    end_app.handle_key("esc");
    assert!(end_app.context_menu.is_none());
    assert_eq!(revision(&end_app), before_end);
    assert_eq!(selected(&end_app), None);
    assert_eq!((end_app.cursor_row, end_app.cursor_col), (0, 4));
    end_app.handle_key("X");
    assert_eq!(doc_text(&end_app), "hellXo\nsecond\n");

    // Control B2: right-click outside selection on row 1, close with Esc -> selection cleared, typing inserts at (1, 3).
    let (mut app2, _dir) = app_at("hello\nsecond\n");
    drag(&mut app2, (0, 1), (0, 4));
    let before2 = revision(&app2);
    right_click(&mut app2, 1, 3);
    assert!(app2.context_menu.is_some());
    app2.handle_key("esc");
    assert!(app2.context_menu.is_none());
    assert_eq!(revision(&app2), before2);
    assert_eq!(doc_text(&app2), "hello\nsecond\n");
    assert_eq!(selected(&app2), None);
    assert_eq!((app2.cursor_row, app2.cursor_col), (1, 3));
    app2.handle_key("Z");
    assert_eq!(doc_text(&app2), "hello\nsecZond\n");
}

struct EventLoopHarness {
    app: EditorApp,
    screen: Screen,
    ansi_out: Vec<u8>,
}

impl EventLoopHarness {
    fn step(&mut self, ev: &crossterm::event::Event) -> Frame {
        let decoded = editxr_terminal::decode_event(ev);
        let mut once = Some(decoded);
        let mut next = |_: std::time::Duration| Ok(once.take().flatten());
        let mut last = Frame::blank(80, 24, AmbiguousWidth::Narrow);
        let mut paint = |frame: &Frame| {
            last = frame.clone();
            editxr_terminal::render_frame(&mut self.ansi_out, frame)
        };
        loop_step(
            &mut self.app,
            &mut self.screen,
            (80, 24),
            &mut paint,
            &mut next,
        )
        .expect("terminal loop step");
        let mut idle = |_: std::time::Duration| Ok(None);
        loop_step(
            &mut self.app,
            &mut self.screen,
            (80, 24),
            &mut paint,
            &mut idle,
        )
        .expect("post-event paint");
        self.ansi_out
            .extend_from_slice(&self.app.take_graphics_bytes());
        last
    }

    fn mouse(&mut self, kind: crossterm::event::MouseEventKind, row: u16, column: u16) -> Frame {
        let ev = crossterm::event::Event::Mouse(crossterm::event::MouseEvent {
            kind,
            column,
            row,
            modifiers: crossterm::event::KeyModifiers::NONE,
        });
        self.step(&ev)
    }

    fn key(
        &mut self,
        code: crossterm::event::KeyCode,
        modifiers: crossterm::event::KeyModifiers,
    ) -> Frame {
        let ev = crossterm::event::Event::Key(crossterm::event::KeyEvent::new(code, modifiers));
        self.step(&ev)
    }
}

// traceability: F-010-EVT-08 - soft-wrap None visual_to_source_point fallback preserves a standing selection and opens the menu at the caret.
// mutant: removing the self.selection_range().is_some() early-return branch in the soft_wrap None fallback of handle_right_click clears the standing selection when caret sits at the exclusive end (0, 5)
#[test]
fn context_menu_right_click_soft_wrap_unmapped_visual_point_keeps_selection() {
    let (mut app, _dir) = create_test_app("alpha beta gamma\nsecond\n");
    app.set_soft_wrap(true);
    let _ = app.render_frame(12, 8);
    // Left-to-right selection [0, 5) ("alpha"): caret sits at exclusive end (0, 5).
    drag(&mut app, (0, 0), (0, 5));
    assert_eq!(selected(&app).as_deref(), Some("alpha"));
    assert_eq!((app.cursor_row, app.cursor_col), (0, 5));

    // Force visual_to_source_point to return None on the cached ReflowLayout.
    app.reflow_layout_cache
        .as_mut()
        .expect("populated by render_frame")
        .visual_lines
        .clear();

    right_click(&mut app, 0, 2);
    assert!(app.context_menu.is_some());
    assert_eq!(selected(&app).as_deref(), Some("alpha"));
    assert_eq!((app.cursor_row, app.cursor_col), (0, 5));
}

// traceability: F-010-EVT-11 - terminal event-loop witness (decode_event, loop_step, render_frame): SGR mouse drag, right-click inside to Copy, right-click at exclusive end (0, 4) and row 1 (1, 3) to move caret and Paste, then Ctrl+Z undo through decode_event, loop_step, and render_frame.
// mutant: replacing (start..end).contains(&click_offset) with (start..=end).contains(&click_offset) in handle_right_click fails at exclusive selection end (0, 4)
#[test]
fn context_menu_right_click_outside_selection_moves_caret_on_event_loop() {
    use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEventKind};

    let (mut app, _dir) = create_test_app("hello\nsecond\n");
    let mut ansi_out: Vec<u8> = Vec::new();
    let initial = app.render_frame(80, 24);
    editxr_terminal::render_frame(&mut ansi_out, &initial).expect("initial terminal paint");
    let mut h = EventLoopHarness {
        app,
        screen: Screen::default(),
        ansi_out,
    };

    // 1. Drag-select "ell" on row 0 (cols 1..4).
    h.mouse(MouseEventKind::Down(MouseButton::Left), 0, 1);
    h.mouse(MouseEventKind::Drag(MouseButton::Left), 0, 4);
    assert_eq!(selected(&h.app).as_deref(), Some("ell"));

    // 2. Right-click inside selection at (0, 2), then Down + Enter to Copy.
    h.mouse(MouseEventKind::Down(MouseButton::Right), 0, 2);
    assert!(h.app.context_menu.is_some());
    assert_eq!(selected(&h.app).as_deref(), Some("ell"));
    h.key(KeyCode::Down, KeyModifiers::NONE);
    h.key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(String::from_utf8_lossy(&h.ansi_out).contains("\x1b]52;c;ZWxs\x07"));
    assert_eq!(selected(&h.app).as_deref(), Some("ell"));

    // 3. Right-click at exclusive selection end (0, 4): moves caret to (0, 4) and clears selection.
    h.mouse(MouseEventKind::Down(MouseButton::Right), 0, 4);
    assert!(h.app.context_menu.is_some());
    assert_eq!((h.app.cursor_row, h.app.cursor_col), (0, 4));
    assert_eq!(selected(&h.app), None);
    h.key(KeyCode::Esc, KeyModifiers::NONE);

    // 4. Re-select [1, 4) and right-click outside selection on row 1 col 3: moves caret to (1, 3), ends selection, opens menu.
    h.mouse(MouseEventKind::Down(MouseButton::Left), 0, 1);
    h.mouse(MouseEventKind::Drag(MouseButton::Left), 0, 4);
    assert_eq!(selected(&h.app).as_deref(), Some("ell"));
    let before = revision(&h.app);
    h.mouse(MouseEventKind::Down(MouseButton::Right), 1, 3);
    assert!(h.app.context_menu.is_some());
    assert_eq!((h.app.cursor_row, h.app.cursor_col), (1, 3));
    assert_eq!(selected(&h.app), None);

    // 5. Choose Paste from the context menu (Down, Down, Enter).
    let mut last_frame = initial;
    for code in [KeyCode::Down, KeyCode::Down, KeyCode::Enter] {
        last_frame = h.key(code, KeyModifiers::NONE);
    }
    assert!(h.app.context_menu.is_none());
    assert_eq!(doc_text(&h.app), "hello\nsecellond\n");
    assert_eq!(revision(&h.app), before + 1);
    let row0: String = (0..5)
        .filter_map(|col| last_frame.cell(CellPosition { row: 0, col }))
        .map(|c| c.glyph.as_str())
        .collect();
    let row1: String = (0..9)
        .filter_map(|col| last_frame.cell(CellPosition { row: 1, col }))
        .map(|c| c.glyph.as_str())
        .collect();
    assert_eq!(row0, "hello");
    assert_eq!(row1, "secellond");

    // 6. Single Ctrl+Z undo restores row 1.
    h.key(KeyCode::Char('z'), KeyModifiers::CONTROL);
    assert_eq!(doc_text(&h.app), "hello\nsecond\n");
    assert_eq!(revision(&h.app), before + 2);
}

// traceability: untraced - #253 OQ1: Tab and Shift+Tab on a plain-text line are inert (buffer, caret and status unchanged).
// mutant: removing the evaluate_list_enter(&line, line.len()).is_none() guard in EditorApp::try_tab_indent_list (or adding a fallback "tab" | "shift+tab" | "backtab" arm in EditorApp::handle_editor_key) mutates the plain-text buffer/caret on Tab
#[test]
fn tab_is_inert_on_plain_text() {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    let (mut app, _dir) = app_at("plain paragraph\nsecond line\n");
    keys(&mut app, &["right", "right"]);
    let before_doc = doc_text(&app);
    let before_rev = revision(&app);
    let before_caret = (app.cursor_row, app.cursor_col);
    let before_status = app.status_line(80);
    let before_notice = app.notification.clone();

    for key in ["tab", "shift+tab", "backtab"] {
        app.handle_key(key);
        assert_eq!(
            doc_text(&app),
            before_doc,
            "{key} on plain text must not change buffer"
        );
        assert_eq!(
            revision(&app),
            before_rev,
            "{key} on plain text must not advance revision"
        );
        assert_eq!(
            (app.cursor_row, app.cursor_col),
            before_caret,
            "{key} on plain text must not move caret"
        );
        assert_eq!(
            app.status_line(80),
            before_status,
            "{key} on plain text must not change status line"
        );
        assert_eq!(
            app.notification, before_notice,
            "{key} on plain text must not set a status notification"
        );
    }

    // Also verify decoded terminal events for Tab, Shift+Tab and BackTab.
    for event in [
        Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT)),
        Event::Key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)),
    ] {
        let Some(editxr_core::command::InputEvent::Key(name)) =
            editxr_terminal::decode_event(&event)
        else {
            panic!("expected key event for {event:?}");
        };
        app.handle_key(&name);
        assert_eq!(doc_text(&app), before_doc);
        assert_eq!(revision(&app), before_rev);
        assert_eq!((app.cursor_row, app.cursor_col), before_caret);
        assert_eq!(app.status_line(80), before_status);
        assert_eq!(app.notification, before_notice);
    }

    // Positive controls: table Tab (F-009) and list Tab (F-037) stay active.
    let (mut list_app, _list_dir) = app_at("- item\nplain\n");
    let list_rev = revision(&list_app);
    list_app.handle_key("tab");
    assert_eq!(doc_text(&list_app), "  - item\nplain\n");
    assert_eq!(revision(&list_app), list_rev + 1);

    let table_src = "| a | b |\n| --- | --- |\n| x | y |\n";
    let (mut table_app, _table_dir) = app_at(table_src);
    let _ = table_app.render_frame(80, 24);
    table_app.cursor_row = 2;
    table_app.cursor_col = table_app.current_line_content().find('x').expect("x cell");
    table_app.caret_focus = Some(2);
    let y_col = table_app.current_line_content().find('y').expect("y cell");
    table_app.handle_key("tab");
    assert_eq!((table_app.cursor_row, table_app.cursor_col), (2, y_col));
    assert_eq!(doc_text(&table_app), table_src);
}

// traceability: untraced - R1055-253-SHOME-01, R1055-253-SHOME-05: Shift+Home sets the selection anchor at the prior caret and moves the caret to column 0 without mutating the document or revision.
// mutant: mapping "shift+home" => Some("end") in plain_move moves the caret to column 10 instead of column 0 and selects (6, 10) instead of (0, 6)
#[test]
fn r1055_253_shome_01_05_shift_home_selects_to_column_zero_without_mutation() {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    let (mut app, _dir) = app_at("alpha beta\nsecond line\n");
    keys(
        &mut app,
        &["right", "right", "right", "right", "right", "right"],
    );
    assert_eq!((app.cursor_row, app.cursor_col), (0, 6));
    assert_eq!(app.selection_range(), None);
    let before_doc = doc_text(&app);
    let before_rev = revision(&app);
    assert!(app.editor_state().document.is_clean());

    let event = Event::Key(KeyEvent::new(KeyCode::Home, KeyModifiers::SHIFT));
    let Some(editxr_core::command::InputEvent::Key(decoded)) =
        editxr_terminal::decode_event(&event)
    else {
        panic!("expected decoded key for Shift+Home");
    };
    assert_eq!(decoded, "shift+home");

    app.handle_key(&decoded);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(6))
    );
    assert_eq!(app.selection_range(), Some((0, 6)));
    assert_eq!(selected(&app).as_deref(), Some("alpha "));
    assert_eq!(doc_text(&app), before_doc);
    assert_eq!(revision(&app), before_rev);
    assert!(app.editor_state().document.is_clean());

    // Shift+Home when already at column 0 with no prior selection leaves no selection behind.
    let (mut edge_app, _edge_dir) = app_at("alpha beta\n");
    edge_app.handle_key("shift+home");
    assert_eq!((edge_app.cursor_row, edge_app.cursor_col), (0, 0));
    assert_eq!(edge_app.selection_range(), None);
    assert_eq!(selected(&edge_app), None);
}

// traceability: untraced - R1055-253-SHOME-02, R1055-253-SHOME-05: Shift+End sets the selection anchor at the prior caret and moves the caret to the end of the current line without mutating the document or revision.
// mutant: mapping "shift+end" => Some("home") in plain_move moves the caret to column 0 instead of column 10 and selects (0, 6) instead of (6, 10)
#[test]
fn r1055_253_shome_02_05_shift_end_selects_to_line_end_without_mutation() {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    let (mut app, _dir) = app_at("alpha beta\nsecond line\n");
    keys(
        &mut app,
        &["right", "right", "right", "right", "right", "right"],
    );
    assert_eq!((app.cursor_row, app.cursor_col), (0, 6));
    assert_eq!(app.selection_range(), None);
    let before_doc = doc_text(&app);
    let before_rev = revision(&app);
    assert!(app.editor_state().document.is_clean());

    let event = Event::Key(KeyEvent::new(KeyCode::End, KeyModifiers::SHIFT));
    let Some(editxr_core::command::InputEvent::Key(decoded)) =
        editxr_terminal::decode_event(&event)
    else {
        panic!("expected decoded key for Shift+End");
    };
    assert_eq!(decoded, "shift+end");

    app.handle_key(&decoded);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 10));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(6))
    );
    assert_eq!(app.selection_range(), Some((6, 10)));
    assert_eq!(selected(&app).as_deref(), Some("beta"));
    assert_eq!(doc_text(&app), before_doc);
    assert_eq!(revision(&app), before_rev);
    assert!(app.editor_state().document.is_clean());

    // Shift+End when already at the end of the line with no prior selection leaves no selection behind.
    let (mut edge_app, _edge_dir) = app_at("alpha beta\n");
    edge_app.handle_key("end");
    assert_eq!((edge_app.cursor_row, edge_app.cursor_col), (0, 10));
    edge_app.handle_key("shift+end");
    assert_eq!((edge_app.cursor_row, edge_app.cursor_col), (0, 10));
    assert_eq!(edge_app.selection_range(), None);
    assert_eq!(selected(&edge_app), None);
}

// traceability: untraced - R1055-253-SHOME-03: when a selection already exists, Shift+Home and Shift+End preserve the existing selection anchor and move the caret to the corresponding line edge.
// mutant: overwriting selection_anchor_row/selection_anchor_col unconditionally with (self.cursor_row, self.cursor_col) in extend_selection moves the anchor from column 4 to column 6 on shift+end and to column 10 on shift+home
#[test]
fn r1055_253_shome_03_existing_selection_anchor_is_preserved_across_shift_home_and_shift_end() {
    let (mut app, _dir) = app_at("alpha beta\n");
    keys(&mut app, &["right", "right", "right", "right"]);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 4));
    keys(&mut app, &["shift+right", "shift+right"]);
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(4))
    );
    assert_eq!((app.cursor_row, app.cursor_col), (0, 6));
    assert_eq!(app.selection_range(), Some((4, 6)));

    app.handle_key("shift+end");
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(4)),
        "Shift+End must keep the existing selection anchor at column 4"
    );
    assert_eq!((app.cursor_row, app.cursor_col), (0, 10));
    assert_eq!(app.selection_range(), Some((4, 10)));
    assert_eq!(selected(&app).as_deref(), Some("a beta"));

    app.handle_key("shift+home");
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(4)),
        "Shift+Home must keep the existing selection anchor at column 4"
    );
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(app.selection_range(), Some((0, 4)));
    assert_eq!(selected(&app).as_deref(), Some("alph"));
}

// traceability: untraced - R1055-253-SHOME-04: typing a character, Backspace or Delete after Shift+Home or Shift+End replaces the selected line prefix or suffix in one undo transaction.
// mutant: omitting "shift+home" and "shift+end" from is_text_input_key leaves selection_range() None so typing X inserts at column 6 ("alpha Xbeta\n") instead of replacing (6, 10) ("alpha X\n")
#[test]
fn r1055_253_shome_04_typing_backspace_and_delete_replace_shift_home_end_selection_in_one_undo_step(
) {
    // 1. Typing a character after Shift+End replaces the suffix in one undo step.
    let (mut app, _dir) = app_at("alpha beta\n");
    keys(
        &mut app,
        &[
            "right",
            "right",
            "right",
            "right",
            "right",
            "right",
            "shift+end",
        ],
    );
    let rev0 = revision(&app);
    app.handle_key("X");
    assert_eq!(doc_text(&app), "alpha X\n");
    assert_eq!(revision(&app), rev0 + 1);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 7));
    assert_eq!(app.selection_range(), None);
    app.handle_key("ctrl+z");
    assert_eq!(doc_text(&app), "alpha beta\n");
    assert_eq!(revision(&app), rev0 + 2);

    // 2. Backspace after Shift+Home deletes the prefix in one undo step.
    let (mut app2, _dir2) = app_at("alpha beta\n");
    keys(
        &mut app2,
        &[
            "right",
            "right",
            "right",
            "right",
            "right",
            "right",
            "shift+home",
        ],
    );
    let rev2 = revision(&app2);
    app2.handle_key("backspace");
    assert_eq!(doc_text(&app2), "beta\n");
    assert_eq!(revision(&app2), rev2 + 1);
    assert_eq!((app2.cursor_row, app2.cursor_col), (0, 0));
    assert_eq!(app2.selection_range(), None);
    app2.handle_key("ctrl+z");
    assert_eq!(doc_text(&app2), "alpha beta\n");
    assert_eq!(revision(&app2), rev2 + 2);

    // 3. Delete after Shift+End deletes the suffix in one undo step.
    let (mut app3, _dir3) = app_at("alpha beta\n");
    keys(
        &mut app3,
        &[
            "right",
            "right",
            "right",
            "right",
            "right",
            "right",
            "shift+end",
        ],
    );
    let rev3 = revision(&app3);
    app3.handle_key("delete");
    assert_eq!(doc_text(&app3), "alpha \n");
    assert_eq!(revision(&app3), rev3 + 1);
    assert_eq!((app3.cursor_row, app3.cursor_col), (0, 6));
    assert_eq!(app3.selection_range(), None);
    app3.handle_key("ctrl+z");
    assert_eq!(doc_text(&app3), "alpha beta\n");
    assert_eq!(revision(&app3), rev3 + 2);
}

fn type_intent_str(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        if ch == ' ' {
            app.handle_key("space");
        } else {
            let s = ch.to_string();
            app.handle_key(&s);
        }
    }
}

// mutant: crates/editxr-app/src/editor.rs::handle_intent_input_key (ctrl+u pops only one character, closes intent_input_active, leaves the old notice text, or is ignored).
// traceability: untraced - R1062-253-INCU-01, R1062-253-INCU-04 (#253) Ctrl+U in the open Intent prompt clears the intent prompt buffer to the empty string, updates the notice to "Intent prompt: █", keeps the Intent prompt open, and leaves document bytes, caret, revision, undo history and consent preview unchanged.
#[test]
fn r1062_253_incu_01_04_ctrl_u_clears_intent_prompt_without_submitting_or_closing() {
    let (mut app, _dir) = app_at("hello world\n");
    app.cursor_row = 0;
    app.cursor_col = 3;
    app.handle_key("ctrl+i");
    assert!(app.intent_input_active);
    type_intent_str(&mut app, "wrong command");
    assert_eq!(app.intent_prompt_buffer, "wrong command");
    assert_eq!(
        app.notification.as_deref(),
        Some("Intent prompt: wrong command█")
    );
    let caret_before = (app.cursor_row, app.cursor_col);
    let bytes_before = app.document_bytes();
    let rev_before = app.editor_state.document.revision();
    let hist_before = app.editor_state.document.history().clone();

    app.handle_key("ctrl+u");
    assert!(app.intent_input_active);
    assert_eq!(app.intent_prompt_buffer, "");
    assert_eq!(app.notification.as_deref(), Some("Intent prompt: █"));
    assert!(app.consent_preview.is_none());
    assert_eq!((app.cursor_row, app.cursor_col), caret_before);
    assert_eq!(app.document_bytes(), bytes_before);
    assert_eq!(app.editor_state.document.revision(), rev_before);
    assert_eq!(app.editor_state.document.history(), &hist_before);

    // Other chords remain ignored and do not clear the buffer.
    type_intent_str(&mut app, "abc");
    for chord in ["ctrl+s", "ctrl+q", "tab", "up", "down"] {
        app.handle_key(chord);
        assert!(app.intent_input_active);
        assert_eq!(app.intent_prompt_buffer, "abc", "{chord} must be ignored");
        assert_eq!(app.notification.as_deref(), Some("Intent prompt: abc█"));
    }
}

// mutant: crates/editxr-app/src/editor.rs::handle_intent_input_key (ctrl+u on an empty Intent prompt cancels intent_input_active, clears notification to None, or submits).
// traceability: untraced - R1062-253-INCU-02 (#253) when the Intent prompt is open with empty text, Ctrl+U keeps the intent prompt buffer empty and keeps the Intent prompt open without cancelling or submitting.
#[test]
fn r1062_253_incu_02_ctrl_u_on_empty_intent_prompt_neither_cancels_nor_submits() {
    let (mut app, _dir) = app_at("hello world\n");
    app.handle_key("ctrl+i");
    assert!(app.intent_input_active);
    assert_eq!(app.intent_prompt_buffer, "");
    assert_eq!(app.notification.as_deref(), Some("Intent prompt: █"));

    app.handle_key("ctrl+u");
    assert!(app.intent_input_active);
    assert_eq!(app.intent_prompt_buffer, "");
    assert_eq!(app.notification.as_deref(), Some("Intent prompt: █"));
    assert!(app.consent_preview.is_none());
}

// mutant: crates/editxr-app/src/editor.rs::handle_intent_input_key (ctrl+u retains stale characters in intent_prompt_buffer so typing a new intent and pressing Enter evaluates stale text).
// traceability: untraced - R1062-253-INCU-03 (#253) typing a new intent after pressing Ctrl+U in the open Intent prompt and pressing Enter evaluates only the newly typed intent text.
#[test]
fn r1062_253_incu_03_typing_after_ctrl_u_submits_only_newly_typed_intent() {
    let (mut app, _dir) = app_at("alpha\n");
    app.handle_key("ctrl+i");
    type_intent_str(&mut app, "discard this draft");
    app.handle_key("ctrl+u");
    assert_eq!(app.intent_prompt_buffer, "");

    type_intent_str(&mut app, "convert to heading");
    app.handle_key("enter");
    assert!(!app.intent_input_active);
    let preview = app
        .consent_preview
        .as_ref()
        .expect("consent preview staged");
    assert_eq!(preview.prompt, "convert to heading");
    assert!(!preview.prompt.contains("discard this draft"));
}

// traceability: untraced - r1057-253-context-menu-home-end (R1057-CMHE-01, R1057-CMHE-02): Home and End in the open context menu select the first and last action and keep the menu open.
// mutant: making "home" select index 1, "end" select index 0, or "end" close the menu fails this test.
#[test]
fn r1057_cmhe_01_02_home_and_end_select_first_and_last_action_in_open_menu() {
    let table_src = "| a | b |\n| --- | --- |\n| x | y |\n";
    let (mut app, _dir) = app_at(table_src);
    right_click(&mut app, 2, 2);
    assert!(app.context_menu.is_some());
    // Use a 4-action menu with the second action selected (matching Gherkin scenario).
    app.context_menu.as_mut().unwrap().actions.truncate(4);
    app.handle_key("down");
    assert_eq!(app.context_menu.as_ref().map(|m| m.selected_index), Some(1));

    app.handle_key("end");
    assert!(app.context_menu.is_some(), "End must keep the menu open");
    assert_eq!(
        app.context_menu.as_ref().map(|m| m.selected_index),
        Some(3),
        "End must select the last action (index 3)"
    );

    app.handle_key("home");
    assert!(app.context_menu.is_some(), "Home must keep the menu open");
    assert_eq!(
        app.context_menu.as_ref().map(|m| m.selected_index),
        Some(0),
        "Home must select the first action (index 0)"
    );
}

// traceability: untraced - r1057-253-context-menu-home-end (R1057-CMHE-03, R1057-CMHE-04): Home and End on an empty open menu or over a document leave the menu and document untouched.
// mutant: letting "home" or "end" fall through to the document router or panicking on an empty action list fails this test.
#[test]
fn r1057_cmhe_03_04_empty_menu_and_document_untouched_by_home_and_end() {
    let (mut app, _dir) = app_at("hello world\nsecond line\n");
    app.cursor_row = 0;
    app.cursor_col = 2;
    right_click(&mut app, 0, 2);
    assert!(app.context_menu.is_some());
    let before = (
        doc_text(&app),
        revision(&app),
        app.cursor_row,
        app.cursor_col,
        selected(&app),
    );

    app.handle_key("home");
    app.handle_key("end");
    assert!(app.context_menu.is_some());
    assert_eq!(app.context_menu.as_ref().map(|m| m.selected_index), Some(2));

    // Also verify empty action list via handle_key("home") and handle_key("end").
    app.context_menu.as_mut().unwrap().actions.clear();
    app.context_menu.as_mut().unwrap().selected_index = 0;
    app.handle_key("home");
    app.handle_key("end");
    assert_eq!(app.context_menu.as_ref().map(|m| m.selected_index), Some(0));

    app.handle_key("esc");
    assert!(app.context_menu.is_none());
    assert_eq!(
        (
            doc_text(&app),
            revision(&app),
            app.cursor_row,
            app.cursor_col,
            selected(&app),
        ),
        before
    );
}

// ---------------------------------------------------------------------------
// R1061-253-CSHE-01..05: Ctrl+Shift+Home and Ctrl+Shift+End document-edge selection
// ---------------------------------------------------------------------------

// traceability: untraced - R1061-253-CSHE-01: Ctrl+Shift+Home sets the selection anchor at the prior caret, moves the caret to (0, 0), clears goal_screen_col, and focuses row 0 without mutating the document or revision.
// mutant: mapping "ctrl+shift+home" => Some("home") in plain_move keeps cursor_row at 2 instead of 0 and selects (12, 15) instead of (0, 15)
#[test]
fn r1061_253_cshe_01_ctrl_shift_home_selects_to_document_start_without_mutation() {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    let (mut app, _dir) = app_at("alpha\nbéta\ngamma\n");
    app.cursor_row = 2;
    app.cursor_col = 3;
    app.goal_screen_col = Some(3);
    app.caret_focus = Some(2);
    let before_doc = doc_text(&app);
    let before_rev = revision(&app);
    assert!(app.editor_state().document.is_clean());

    let event = Event::Key(KeyEvent::new(
        KeyCode::Home,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    let Some(editxr_core::command::InputEvent::Key(decoded)) =
        editxr_terminal::decode_event(&event)
    else {
        panic!("expected decoded key for Ctrl+Shift+Home");
    };
    assert_eq!(decoded, "ctrl+shift+home");

    app.handle_key(&decoded);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(2), Some(3))
    );
    assert_eq!(app.selection_range(), Some((0, 15)));
    assert_eq!(selected(&app).as_deref(), Some("alpha\nbéta\ngam"));
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(app.caret_focus, Some(0));
    assert_eq!(doc_text(&app), before_doc);
    assert_eq!(revision(&app), before_rev);
    assert!(app.editor_state().document.is_clean());

    // When already at (0, 0) with no prior selection, selection_range() is None.
    let (mut edge_app, _edge_dir) = app_at("alpha\nbéta\ngamma\n");
    edge_app.goal_screen_col = Some(2);
    edge_app.handle_key("ctrl+shift+home");
    assert_eq!((edge_app.cursor_row, edge_app.cursor_col), (0, 0));
    assert_eq!(edge_app.selection_range(), None);
    assert_eq!(selected(&edge_app), None);
    assert_eq!(edge_app.goal_screen_col, None);
    assert_eq!(edge_app.caret_focus, Some(0));
}

// traceability: untraced - R1061-253-CSHE-02: Ctrl+Shift+End sets the selection anchor at the prior caret, moves the caret to (last_row, last_line_len), clears goal_screen_col, and focuses last_row without mutating the document or revision.
// mutant: mapping "ctrl+shift+end" => Some("end") in plain_move keeps cursor_row at 0 instead of 2 and selects (2, 5) instead of (2, 22)
#[test]
fn r1061_253_cshe_02_ctrl_shift_end_selects_to_document_end_without_mutation() {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    for (source, want_caret, want_range, want_selected) in [
        (
            "alpha\nbéta\ngamma 🚀",
            (2, "gamma 🚀".len()),
            (2, 22),
            "pha\nbéta\ngamma 🚀",
        ),
        (
            "alpha\nbéta\ngamma 🚀\n",
            (3, 0),
            (2, 23),
            "pha\nbéta\ngamma 🚀\n",
        ),
    ] {
        let (mut app, _dir) = app_at(source);
        app.cursor_row = 0;
        app.cursor_col = 2;
        app.goal_screen_col = Some(2);
        app.caret_focus = Some(0);
        let before_doc = doc_text(&app);
        let before_rev = revision(&app);
        assert!(app.editor_state().document.is_clean());

        let event = Event::Key(KeyEvent::new(
            KeyCode::End,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ));
        let Some(editxr_core::command::InputEvent::Key(decoded)) =
            editxr_terminal::decode_event(&event)
        else {
            panic!("expected decoded key for Ctrl+Shift+End");
        };
        assert_eq!(decoded, "ctrl+shift+end");

        app.handle_key(&decoded);
        assert_eq!((app.cursor_row, app.cursor_col), want_caret);
        assert_eq!(
            (app.selection_anchor_row, app.selection_anchor_col),
            (Some(0), Some(2))
        );
        assert_eq!(app.selection_range(), Some(want_range));
        assert_eq!(selected(&app).as_deref(), Some(want_selected));
        assert_eq!(app.goal_screen_col, None);
        assert_eq!(app.caret_focus, Some(want_caret.0));
        assert_eq!(doc_text(&app), before_doc);
        assert_eq!(revision(&app), before_rev);
        assert!(app.editor_state().document.is_clean());
    }

    // When already at the end of the document with no prior selection, selection_range() is None.
    let (mut edge_app, _edge_dir) = app_at("alpha\nbéta\ngamma 🚀");
    edge_app.handle_key("ctrl+end");
    edge_app.goal_screen_col = Some(4);
    edge_app.handle_key("ctrl+shift+end");
    assert_eq!(
        (edge_app.cursor_row, edge_app.cursor_col),
        (2, "gamma 🚀".len())
    );
    assert_eq!(edge_app.selection_range(), None);
    assert_eq!(selected(&edge_app), None);
    assert_eq!(edge_app.goal_screen_col, None);
    assert_eq!(edge_app.caret_focus, Some(2));
}

// traceability: untraced - R1061-253-CSHE-03: when a selection anchor is already active, Ctrl+Shift+Home and Ctrl+Shift+End preserve the anchor and move only the caret to the document edge.
// mutant: dropping the prior selection_anchor_row/selection_anchor_col read in extend_selection overwrites the anchor at (1, 1) with (1, 3) on ctrl+shift+end and (2, 5) on ctrl+shift+home
#[test]
fn r1061_253_cshe_03_existing_selection_anchor_is_preserved_across_ctrl_shift_home_and_end() {
    let (mut app, _dir) = app_at("alpha\nbeta\ngamma");
    app.cursor_row = 1;
    app.cursor_col = 1;
    keys(&mut app, &["shift+right", "shift+right"]);
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(1), Some(1))
    );
    assert_eq!((app.cursor_row, app.cursor_col), (1, 3));
    assert_eq!(app.selection_range(), Some((7, 9)));

    app.handle_key("ctrl+shift+end");
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(1), Some(1)),
        "Ctrl+Shift+End must preserve the existing anchor at (1, 1)"
    );
    assert_eq!((app.cursor_row, app.cursor_col), (2, 5));
    assert_eq!(app.selection_range(), Some((7, 16)));
    assert_eq!(selected(&app).as_deref(), Some("eta\ngamma"));

    app.handle_key("ctrl+shift+home");
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(1), Some(1)),
        "Ctrl+Shift+Home must preserve the existing anchor at (1, 1)"
    );
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(app.selection_range(), Some((0, 7)));
    assert_eq!(selected(&app).as_deref(), Some("alpha\nb"));
}

// traceability: untraced - R1061-253-CSHE-04: selections formed by Ctrl+Shift+Home and Ctrl+Shift+End are consumed by Ctrl+C, Ctrl+X, Delete, Backspace, and printable replacement in one undo step.
// mutant: omitting "ctrl+shift+home" and "ctrl+shift+end" from is_text_input_key leaves selection_range() None so downstream consumers act on no selection
#[test]
fn r1061_253_cshe_04_downstream_consumers_replace_cut_copy_and_delete_document_edge_selection() {
    // 1. Ctrl+C copies the Ctrl+Shift+Home selection without mutating; Ctrl+V pastes it.
    let (mut app, _dir) = app_at("alpha\nbeta\ngamma");
    app.cursor_row = 1;
    app.cursor_col = 2;
    let rev0 = revision(&app);
    keys(&mut app, &["ctrl+shift+home", "ctrl+c"]);
    assert_eq!(revision(&app), rev0);
    assert_eq!(selected(&app).as_deref(), Some("alpha\nbe"));
    keys(&mut app, &["ctrl+end", "ctrl+v"]);
    assert_eq!(doc_text(&app), "alpha\nbeta\ngammaalpha\nbe");

    // 2. Ctrl+X cuts the Ctrl+Shift+End selection in one undo step.
    let (mut app2, _dir2) = app_at("alpha\nbeta\ngamma");
    app2.cursor_row = 1;
    app2.cursor_col = 2;
    let rev2 = revision(&app2);
    keys(&mut app2, &["ctrl+shift+end", "ctrl+x"]);
    assert_eq!(doc_text(&app2), "alpha\nbe");
    assert_eq!(revision(&app2), rev2 + 1);
    assert_eq!(app2.selection_range(), None);
    app2.handle_key("ctrl+z");
    assert_eq!(doc_text(&app2), "alpha\nbeta\ngamma");

    // 3. Delete and Backspace remove the selection in one undo step; printable key replaces it.
    let (mut app3, _dir3) = app_at("ab\ncd");
    app3.cursor_row = 0;
    app3.cursor_col = 1;
    keys(&mut app3, &["ctrl+shift+end", "backspace"]);
    assert_eq!(doc_text(&app3), "a");
    assert_eq!((app3.cursor_row, app3.cursor_col), (0, 1));
    app3.handle_key("ctrl+z");
    assert_eq!(doc_text(&app3), "ab\ncd");
    app3.cursor_row = 1;
    app3.cursor_col = 1;
    keys(&mut app3, &["ctrl+shift+home", "delete"]);
    assert_eq!(doc_text(&app3), "d");
    app3.handle_key("ctrl+z");
    assert_eq!(doc_text(&app3), "ab\ncd");
    app3.cursor_row = 0;
    app3.cursor_col = 1;
    keys(&mut app3, &["ctrl+shift+end", "X"]);
    assert_eq!(doc_text(&app3), "aX");
    assert_eq!((app3.cursor_row, app3.cursor_col), (0, 2));
}

// traceability: untraced - R1061-253-CSHE-05: non-default owners (modals/prompts, secondary cursors, modal editing, Emacs profile) keep Ctrl+Shift+Home and Ctrl+Shift+End from moving the caret or creating a selection, while plain Shift+Home and Shift+End stay line-local.
// mutant: removing the default_profile_owns_key() guard in extend_selection allows ctrl+shift+home or ctrl+shift+end to set selection_anchor_row or move the caret when another owner is active
#[test]
fn r1061_253_cshe_05_non_default_owners_ignore_ctrl_shift_home_and_end_while_shift_home_end_stay_line_local(
) {
    let source = "alpha\nbeta\ngamma\n";

    // 1. Find prompt and Command Palette own input.
    for open_key in ["ctrl+f", "ctrl+p"] {
        let (mut app, _dir) = app_at(source);
        app.cursor_row = 1;
        app.cursor_col = 2;
        app.handle_key(open_key);
        for key in ["ctrl+shift+home", "ctrl+shift+end"] {
            app.handle_key(key);
            assert_eq!((app.cursor_row, app.cursor_col), (1, 2), "{open_key} {key}");
            assert_eq!(
                (app.selection_anchor_row, app.selection_anchor_col),
                (None, None)
            );
            assert_eq!(app.selection_range(), None);
        }
    }

    // 2. Secondary cursors exist.
    let (mut app, _dir) = app_at(source);
    app.cursor_row = 0;
    app.cursor_col = 2;
    app.handle_key("ctrl+alt+down");
    assert!(app.has_secondary_cursors());
    let secondary_before = app.multi_cursor.secondary.clone();
    for key in ["ctrl+shift+home", "ctrl+shift+end"] {
        app.handle_key(key);
        assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
        assert_eq!(app.multi_cursor.secondary, secondary_before);
        assert_eq!(
            (app.selection_anchor_row, app.selection_anchor_col),
            (None, None)
        );
        assert_eq!(app.selection_range(), None);
    }

    // 3. Modal editing (Normal mode) and 4. Emacs subset.
    for use_emacs in [false, true] {
        let (mut app, _dir) = app_at(source);
        app.raw_view = true;
        if use_emacs {
            app.emacs_toggle();
            assert!(app.emacs.enabled);
        } else {
            app.toggle_modal_subset();
            assert_eq!(
                app.modal_editing.mode,
                crate::editor::modal_editing::Mode::Normal
            );
        }
        app.cursor_row = 1;
        app.cursor_col = 2;
        for key in ["ctrl+shift+home", "ctrl+shift+end"] {
            app.handle_key(key);
            assert_eq!((app.cursor_row, app.cursor_col), (1, 2));
            assert_eq!(
                (app.selection_anchor_row, app.selection_anchor_col),
                (None, None)
            );
            assert_eq!(app.selection_range(), None);
        }
    }

    // Plain Shift+Home and Shift+End remain line-local on row 1.
    let (mut app, _dir) = app_at(source);
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.handle_key("shift+home");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 0));
    assert_eq!(app.selection_range(), Some((6, 8)));
    app.handle_key("shift+end");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 4));
    assert_eq!(app.selection_range(), Some((8, 10)));
}

// ---------------------------------------------------------------------------
// R1061-253-CSAW-01..05: Ctrl+Shift+Left and Ctrl+Shift+Right word selection
// ---------------------------------------------------------------------------

// traceability: untraced - R1061-253-CSAW-01 R1061-253-CSAW-03: Ctrl+Shift+Right selects from the caret to the start of the next word, keeps the existing anchor across repeated presses, wraps at row edges, and stops at the document end.
// mutant: mapping "ctrl+shift+right" => Some("right") (one-grapheme step), swapping left/right in plain_move, or dropping anchor preservation in extend_selection fails this test
#[test]
fn r1061_253_csaw_01_ctrl_shift_right_grows_selection_word_by_word() {
    let (mut app, _dir) = app_at("alpha beta  gamma\n");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(app.selection_range(), None);

    app.handle_key("ctrl+shift+right");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 6));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(0))
    );
    assert_eq!(app.selection_range(), Some((0, 6)));
    assert_eq!(selected(&app).as_deref(), Some("alpha "));

    app.handle_key("ctrl+shift+right");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 12));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(0)),
        "the anchor stays at column 0 across repeated presses"
    );
    assert_eq!(app.selection_range(), Some((0, 12)));
    assert_eq!(selected(&app).as_deref(), Some("alpha beta  "));

    // Row-edge wrap and document-edge stop preserve the anchor as well.
    let (mut multi, _dir2) = app_at("one two\nthree");
    keys(
        &mut multi,
        &[
            "ctrl+shift+right",
            "ctrl+shift+right",
            "ctrl+shift+right",
            "ctrl+shift+right",
            "ctrl+shift+right",
        ],
    );
    assert_eq!(
        (multi.selection_anchor_row, multi.selection_anchor_col),
        (Some(0), Some(0))
    );
    assert_eq!((multi.cursor_row, multi.cursor_col), (1, 5));
    assert_eq!(selected(&multi).as_deref(), Some("one two\nthree"));
}

// traceability: untraced - R1061-253-CSAW-02 R1061-253-CSAW-03: Ctrl+Shift+Left selects backward to the start of the previous word, and a subsequent Ctrl+Shift+Right shrinks the selection while keeping the original anchor.
// mutant: swapping "ctrl+shift+left" and "ctrl+shift+right" in plain_move, replacing with "left"/"right", or resetting the anchor to cursor_col on the second press fails this test
#[test]
fn r1061_253_csaw_02_ctrl_shift_left_selects_backward_and_shrinks_again() {
    let (mut app, _dir) = app_at("alpha beta  gamma\n");
    app.cursor_row = 0;
    app.cursor_col = 17;

    app.handle_key("ctrl+shift+left");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 12));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(17))
    );
    assert_eq!(app.selection_range(), Some((12, 17)));
    assert_eq!(selected(&app).as_deref(), Some("gamma"));

    app.handle_key("ctrl+shift+left");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 6));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(17))
    );
    assert_eq!(app.selection_range(), Some((6, 17)));
    assert_eq!(selected(&app).as_deref(), Some("beta  gamma"));

    app.handle_key("ctrl+shift+right");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 12));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(17)),
        "anchor stays at column 17 when shrinking selection with ctrl+shift+right"
    );
    assert_eq!(app.selection_range(), Some((12, 17)));
    assert_eq!(selected(&app).as_deref(), Some("gamma"));

    // Backward row-edge wrap and document-start stop preserve the anchor.
    let (mut multi, _dir2) = app_at("one\ntwo three");
    multi.cursor_row = 1;
    multi.cursor_col = 9;
    keys(
        &mut multi,
        &[
            "ctrl+shift+left",
            "ctrl+shift+left",
            "ctrl+shift+left",
            "ctrl+shift+left",
            "ctrl+shift+left",
        ],
    );
    assert_eq!(
        (multi.selection_anchor_row, multi.selection_anchor_col),
        (Some(1), Some(9))
    );
    assert_eq!((multi.cursor_row, multi.cursor_col), (0, 0));
    assert_eq!(selected(&multi).as_deref(), Some("one\ntwo three"));
}

// traceability: untraced - R1061-253-CSAW-04: Ctrl+Shift+Right and Ctrl+Shift+Left leave document bytes, revision, undo history, and dirty state unchanged, clear goal_screen_col, and always land on grapheme cluster boundaries across combining marks and ZWJ sequences.
// mutant: stepping by byte or scalar instead of word_next/word_prev grapheme boundaries or mutating document state fails this test
#[test]
fn r1061_253_csaw_04_nothing_is_edited_and_clusters_stay_whole() {
    let line = "cafe\u{0301} e\u{0301}toile \u{1F468}\u{200D}\u{1F469} x";
    let expected_text = format!("{line}\n");
    let (mut app, _dir) = app_at(&expected_text);
    let rev0 = revision(&app);
    let clean0 = app.editor_state.document.is_clean();
    let undo0 = app.editor_state.document.history().len();
    let redo0 = app.editor_state.document.history().can_redo();
    app.goal_screen_col = Some(9);

    let valid_boundaries: Vec<usize> = editxr_core::markdown_projection::display_clusters(line)
        .map(|(start, _, _)| start)
        .chain(std::iter::once(line.len()))
        .collect();

    let mut forward_stops = Vec::new();
    while app.cursor_col < line.len() {
        let before = app.cursor_col;
        app.handle_key("ctrl+shift+right");
        assert!(
            app.cursor_col > before,
            "ctrl+shift+right must advance before line end (stuck at {before})"
        );
        assert!(
            valid_boundaries.contains(&app.cursor_col),
            "ctrl+shift+right landed inside grapheme cluster at byte {}",
            app.cursor_col
        );
        forward_stops.push(app.cursor_col);
    }
    assert_eq!(forward_stops, vec![7, 16, 28, 29]);
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(0))
    );
    assert_eq!(selected(&app).as_deref(), Some(line));

    let mut backward_stops = Vec::new();
    while app.cursor_col > 0 {
        let before = app.cursor_col;
        app.handle_key("ctrl+shift+left");
        assert!(
            app.cursor_col < before,
            "ctrl+shift+left must retreat after column 0 (stuck at {before})"
        );
        assert!(
            valid_boundaries.contains(&app.cursor_col),
            "ctrl+shift+left landed inside grapheme cluster at byte {}",
            app.cursor_col
        );
        backward_stops.push(app.cursor_col);
    }
    assert_eq!(backward_stops, vec![28, 16, 7, 0]);
    assert_eq!(app.selection_range(), None);
    assert_eq!(doc_text(&app), expected_text);
    assert_eq!(revision(&app), rev0);
    assert_eq!(app.editor_state.document.is_clean(), clean0);
    assert_eq!(app.editor_state.document.history().len(), undo0);
    assert_eq!(app.editor_state.document.history().can_redo(), redo0);
}

// traceability: untraced - R1061-253-CSAW-05: when secondary cursors exist, a modal or prompt owns input, or the modal or Emacs profile is active, Ctrl+Shift+Left and Ctrl+Shift+Right keep their current unhandled behaviour.
// mutant: dropping the default_profile_owns_key() guard in extend_selection sets selection_anchor_row/selection_anchor_col when secondary cursors, modal editing, or Emacs is active
#[test]
fn r1061_253_csaw_05_other_owners_keep_their_keys_unhandled() {
    let source = "alpha beta  gamma\nsecond line\n";

    // 1. Secondary cursors exist.
    let (mut mc, _d1) = app_at(source);
    mc.cursor_row = 0;
    mc.cursor_col = 6;
    mc.handle_key("ctrl+alt+down");
    assert!(
        mc.has_secondary_cursors(),
        "precondition: secondary cursor active"
    );
    let secondary_before = mc.multi_cursor.secondary.clone();
    for key in ["ctrl+shift+right", "ctrl+shift+left"] {
        mc.handle_key(key);
        assert_eq!((mc.cursor_row, mc.cursor_col), (0, 6), "mc {key}");
        assert_eq!(mc.multi_cursor.secondary, secondary_before, "mc {key}");
        assert_eq!(
            (mc.selection_anchor_row, mc.selection_anchor_col),
            (None, None),
            "mc {key} must not set a selection anchor"
        );
        assert_eq!(mc.selection_range(), None);
    }

    // 2. Open command palette and Find prompt.
    for open_key in ["ctrl+p", "ctrl+f"] {
        let (mut pal, _d2) = app_at(source);
        pal.cursor_row = 0;
        pal.cursor_col = 6;
        pal.handle_key(open_key);
        for key in ["ctrl+shift+right", "ctrl+shift+left"] {
            pal.handle_key(key);
            assert_eq!((pal.cursor_row, pal.cursor_col), (0, 6), "{open_key} {key}");
            assert_eq!(
                (pal.selection_anchor_row, pal.selection_anchor_col),
                (None, None),
                "{open_key} {key}"
            );
            assert_eq!(pal.selection_range(), None);
        }
    }

    // 3. Modal profile (Normal and Insert modes).
    let (mut modal_app, _d3) = app_at(source);
    modal_app.raw_view = true;
    modal_app.toggle_modal_subset();
    assert_eq!(
        modal_app.modal_editing.mode,
        crate::editor::modal_editing::Mode::Normal
    );
    modal_app.cursor_col = 6;
    for key in ["ctrl+shift+right", "ctrl+shift+left"] {
        modal_app.handle_key(key);
        assert_eq!((modal_app.cursor_row, modal_app.cursor_col), (0, 6));
        assert_eq!(
            (
                modal_app.selection_anchor_row,
                modal_app.selection_anchor_col
            ),
            (None, None),
            "modal Normal {key}"
        );
        assert_eq!(modal_app.selection_range(), None);
    }
    modal_app.handle_key("i");
    assert_eq!(
        modal_app.modal_editing.mode,
        crate::editor::modal_editing::Mode::Insert
    );
    for key in ["ctrl+shift+right", "ctrl+shift+left"] {
        modal_app.handle_key(key);
        assert_eq!((modal_app.cursor_row, modal_app.cursor_col), (0, 6));
        assert_eq!(
            (
                modal_app.selection_anchor_row,
                modal_app.selection_anchor_col
            ),
            (None, None),
            "modal Insert {key}"
        );
        assert_eq!(modal_app.selection_range(), None);
    }

    // 4. Emacs profile enabled.
    let (mut emacs_app, _d4) = app_at(source);
    emacs_app.raw_view = true;
    emacs_app.emacs_toggle();
    assert!(emacs_app.emacs.enabled);
    emacs_app.cursor_col = 6;
    for key in ["ctrl+shift+right", "ctrl+shift+left"] {
        emacs_app.handle_key(key);
        assert_eq!((emacs_app.cursor_row, emacs_app.cursor_col), (0, 6));
        assert_eq!(
            (
                emacs_app.selection_anchor_row,
                emacs_app.selection_anchor_col
            ),
            (None, None),
            "emacs {key}"
        );
        assert_eq!(emacs_app.selection_range(), None);
    }

    // Positive control: once Emacs is toggled off, Ctrl+Shift+Right and Ctrl+Shift+Left select by word.
    emacs_app.emacs_toggle();
    assert!(!emacs_app.emacs.enabled);
    emacs_app.handle_key("ctrl+shift+right");
    assert_eq!((emacs_app.cursor_row, emacs_app.cursor_col), (0, 12));
    assert_eq!(selected(&emacs_app).as_deref(), Some("beta  "));
}

// traceability: untraced - R1064-253-CMTK-01/02 (#253) are backlog-only extensions of F-010, absent from the canonical manifest: Tab and Shift+Tab step the highlighted action in opposite directions, including both wraps.
#[test]
fn r1064_253_cmtk_01_02_tab_and_shift_tab_step_with_wrap() {
    for (key, from_last) in [
        ("tab", false),
        ("tab", true),
        ("shift+tab", false),
        ("shift+tab", true),
    ] {
        let (mut app, _dir) = app_at("hello world\nsecond line\n");
        right_click(&mut app, 1, 3);
        let menu = app.context_menu.as_ref().expect("context menu opened");
        let last = menu.actions.len() - 1;
        assert!(last >= 2, "the fixture distinguishes forward and backward");
        if from_last {
            for _ in 0..last {
                app.handle_key("down");
            }
        }
        let expected = match (key, from_last) {
            ("tab", false) => 1,
            ("tab", true) => 0,
            ("shift+tab", false) => last,
            ("shift+tab", true) => last - 1,
            _ => unreachable!(),
        };
        let expected_action = app.context_menu.as_ref().unwrap().actions[expected].clone();
        app.handle_key(key);
        let menu = app
            .context_menu
            .as_ref()
            .expect("navigation keeps the menu open");
        assert_eq!(
            menu.selected_index, expected,
            "{key}, from_last={from_last}"
        );
        assert_eq!(menu.selected_action(), Some(&expected_action));
    }
}

// traceability: untraced - R1064-253-CMTK-03 (#253) is a backlog-only preservation contract, absent from the canonical manifest: Tab and Shift+Tab are consumed without executing an action, editing, moving the caret or changing undo/redo history.
#[test]
fn r1064_253_cmtk_03_tab_keeps_menu_and_document() {
    let (mut app, _dir) = app_at("hello world\nsecond line\n");
    keys(&mut app, &["X", "Y", "ctrl+z"]);
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());
    drag(&mut app, (0, 1), (0, 4));
    assert!(
        selected(&app).is_some(),
        "Cut and Copy have a real selection"
    );
    right_click(&mut app, 0, 2);
    let before = (
        app.document_bytes(),
        (app.cursor_row, app.cursor_col),
        revision(&app),
        app.editor_state.document.history().clone(),
        selected(&app),
        clipboard_bytes_queued(&app),
        app.notification.clone(),
    );
    for (key, expected) in [("tab", 1), ("shift+tab", 0)] {
        app.handle_key(key);
        let menu = app
            .context_menu
            .as_ref()
            .expect("Tab navigation keeps the menu open");
        assert_eq!(
            (
                app.document_bytes(),
                (app.cursor_row, app.cursor_col),
                revision(&app),
                app.editor_state.document.history().clone(),
                selected(&app),
                clipboard_bytes_queued(&app),
                app.notification.clone(),
            ),
            before,
            "{key} must be consumed without editing or running an action"
        );
        assert_eq!(menu.selected_index, expected, "the navigation key ran");
    }
}

// ---------------------------------------------------------------------------
// R1064-253-CMDS: context-menu digits highlight without executing an action
// ---------------------------------------------------------------------------

// traceability: untraced - R1064-253-CMDS-01/02 (#253) are backlog-only extensions of F-010, absent from the canonical manifest: digits 1..9 highlight an in-range action and leave an out-of-range highlight unchanged.
#[test]
fn r1064_253_cmds_01_02_digit_highlights_action_in_range() {
    for len in [0, 1, 2, 4, 9, 10] {
        let (mut app, _dir) = app_at("hello world\nsecond line\n");
        right_click(&mut app, 1, 3);
        let menu = app.context_menu.as_mut().expect("context menu opened");
        let template = menu.actions[0].clone();
        menu.actions = (0..len)
            .map(|index| {
                let mut action = template.clone();
                action.label = format!("Action {}", index + 1);
                action
            })
            .collect();
        for digit in 1..=9 {
            let before = if len == 0 { 0 } else { digit % len };
            app.context_menu.as_mut().unwrap().selected_index = before;
            app.handle_key(&digit.to_string());
            let menu = app
                .context_menu
                .as_ref()
                .expect("digits keep the menu open");
            let expected = if digit <= len { digit - 1 } else { before };
            assert_eq!(menu.selected_index, expected, "digit={digit}, len={len}");
            assert_eq!(menu.selected_action(), menu.actions.get(expected));
        }
        let before = app.context_menu.as_ref().unwrap().selected_index;
        for key in ["0", "10"] {
            app.handle_key(key);
            let menu = app.context_menu.as_ref().expect("other keys stay consumed");
            assert_eq!(menu.selected_index, before, "key={key}, len={len}");
            assert_eq!(doc_text(&app), "hello world\nsecond line\n");
        }
    }
}

// traceability: untraced - R1064-253-CMDS-03 (#253) is a backlog-only preservation contract, absent from the canonical manifest: digits only highlight, preserving the document, caret, revision, undo/redo history, selection, clipboard and notification.
#[test]
fn r1064_253_cmds_03_digit_does_not_run_action() {
    let (mut app, _dir) = app_at("hello world\nsecond line\n");
    keys(&mut app, &["X", "Y", "ctrl+z"]);
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());
    drag(&mut app, (0, 1), (0, 4));
    assert!(
        selected(&app).is_some(),
        "Cut and Copy have a real selection"
    );
    right_click(&mut app, 0, 2);
    assert_eq!(app.context_menu.as_ref().unwrap().actions.len(), 3);
    app.context_menu.as_mut().unwrap().selected_index = 1;
    let before = (
        app.document_bytes(),
        (app.cursor_row, app.cursor_col),
        revision(&app),
        app.editor_state.document.history().clone(),
        selected(&app),
        clipboard_bytes_queued(&app),
        app.notification.clone(),
    );
    for (key, expected) in [("1", 0), ("2", 1), ("3", 2)] {
        app.handle_key(key);
        let menu = app
            .context_menu
            .as_ref()
            .expect("digits keep the menu open");
        assert_eq!(
            (
                app.document_bytes(),
                (app.cursor_row, app.cursor_col),
                revision(&app),
                app.editor_state.document.history().clone(),
                selected(&app),
                clipboard_bytes_queued(&app),
                app.notification.clone(),
            ),
            before,
            "{key} must be consumed without editing or running an action"
        );
        assert_eq!(
            menu.selected_index, expected,
            "the digit highlighted its action"
        );
    }
}

// ---------------------------------------------------------------------------
// R1065-253-CMPG: context-menu Page Up / Page Down highlight first and last action
// ---------------------------------------------------------------------------

// mutant: crates/editxr-app/src/editor/text_input.rs::try_context_menu_key (swapping Page Up and Page Down, handling only the hyphenated spelling, wrapping Page Down to 0, or closing the menu on Page Up/Page Down fails r1065_253_cmpg_01_02_page_keys_highlight_first_and_last_in_both_spellings).
// traceability: untraced - R1065-253-CMPG-01 R1065-253-CMPG-02 (#253) are backlog-only extensions of F-010, absent from the canonical manifest: Page Up ("page-up" or "pageup") and Page Down ("page-down" or "pagedown") highlight the first and last action without wrapping and keep the context menu open.
#[test]
fn r1065_253_cmpg_01_02_page_keys_highlight_first_and_last_in_both_spellings() {
    let table_src = "| a | b |\n| --- | --- |\n| x | y |\n";
    let (mut app, _dir) = app_at(table_src);
    right_click(&mut app, 2, 2);
    assert!(app.context_menu.is_some());
    app.context_menu.as_mut().unwrap().actions.truncate(4);
    app.handle_key("down");
    assert_eq!(app.context_menu.as_ref().map(|m| m.selected_index), Some(1));

    for (key, want) in [
        ("page-down", 3usize),
        ("page-down", 3),
        ("page-up", 0),
        ("page-up", 0),
        ("pagedown", 3),
        ("pageup", 0),
    ] {
        let want_action = app.context_menu.as_ref().unwrap().actions[want].clone();
        app.handle_key(key);
        let menu = app
            .context_menu
            .as_ref()
            .expect("page navigation keeps the context menu open");
        assert_eq!(menu.selected_index, want, "{key} selected_index");
        assert_eq!(menu.selected_action(), Some(&want_action), "{key} action");
    }

    // Empty action list stays bounded at index 0 across both spellings.
    app.context_menu.as_mut().unwrap().actions.clear();
    app.context_menu.as_mut().unwrap().selected_index = 0;
    for key in ["page-down", "page-up", "pagedown", "pageup"] {
        app.handle_key(key);
        assert_eq!(
            app.context_menu.as_ref().map(|m| m.selected_index),
            Some(0),
            "{key} on empty menu"
        );
    }
}

// mutant: crates/editxr-app/src/editor/text_input.rs::try_context_menu_key (executing the highlighted action, closing the menu, or mutating document/caret/selection/clipboard/history on Page Up or Page Down fails r1065_253_cmpg_03_page_keys_keep_menu_and_document_state).
// traceability: untraced - R1065-253-CMPG-03 (#253) is a backlog-only preservation contract, absent from the canonical manifest: Page Up and Page Down in the open context menu do not run an action and preserve document bytes, caret position, buffer revision, undo history, text selection and clipboard queue.
#[test]
fn r1065_253_cmpg_03_page_keys_keep_menu_and_document_state() {
    let (mut app, _dir) = app_at("hello world\nsecond line\n");
    keys(&mut app, &["X", "Y", "ctrl+z"]);
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());
    drag(&mut app, (0, 1), (0, 4));
    assert!(
        selected(&app).is_some(),
        "Cut and Copy have a real selection"
    );
    right_click(&mut app, 0, 2);
    assert_eq!(app.context_menu.as_ref().unwrap().actions.len(), 3);
    app.context_menu.as_mut().unwrap().selected_index = 1;
    let before = (
        app.document_bytes(),
        (app.cursor_row, app.cursor_col),
        revision(&app),
        app.editor_state.document.history().clone(),
        selected(&app),
        clipboard_bytes_queued(&app),
        app.notification.clone(),
    );
    for (key, expected) in [
        ("page-down", 2usize),
        ("page-up", 0),
        ("pagedown", 2),
        ("pageup", 0),
    ] {
        app.handle_key(key);
        let menu = app
            .context_menu
            .as_ref()
            .expect("page navigation keeps the context menu open");
        assert_eq!(
            (
                app.document_bytes(),
                (app.cursor_row, app.cursor_col),
                revision(&app),
                app.editor_state.document.history().clone(),
                selected(&app),
                clipboard_bytes_queued(&app),
                app.notification.clone(),
            ),
            before,
            "{key} must be consumed without editing or running an action"
        );
        assert_eq!(menu.selected_index, expected, "{key} highlighted index");
    }

    app.handle_key("esc");
    assert!(app.context_menu.is_none());
    assert!(!app.try_context_menu_key("page-up"));
    assert!(!app.try_context_menu_key("pageup"));
    assert!(!app.try_context_menu_key("page-down"));
    assert!(!app.try_context_menu_key("pagedown"));
}

// ---------------------------------------------------------------------------
// R1067-253-CMJK: j and k step the context-menu highlight
// ---------------------------------------------------------------------------

// mutant: crates/editxr-app/src/editor/text_input.rs::try_context_menu_key (swapping j/k directions, making j select the last item rather than stepping, or consuming j/k when no context menu is open fails these tests).
// traceability: untraced - R1067-253-CMJK-01..03 (#253) are backlog-only extensions of F-010 absent from the canonical manifest: j/k step the open context-menu highlight without editing and pass through when the menu is closed.
#[test]
fn r1067_253_cmjk_01_02_j_and_k_step_context_menu_with_wrap() {
    let table_src = "| a | b |\n| --- | --- |\n| x | y |\n";
    let (mut app, _dir) = app_at(table_src);
    right_click(&mut app, 2, 2);
    assert!(app.context_menu.is_some());
    let last = app.context_menu.as_ref().unwrap().actions.len() - 1;
    assert!(last >= 1, "the fixture has at least two actions");
    let before = (
        doc_text(&app),
        revision(&app),
        app.cursor_row,
        app.cursor_col,
        selected(&app),
    );

    for (key, expected) in [("k", last), ("j", 0), ("j", 1), ("k", 0)] {
        app.handle_key(key);
        let menu = app
            .context_menu
            .as_ref()
            .expect("j and k keep the Context Menu open");
        assert_eq!(menu.selected_index, expected, "{key} highlighted index");
        assert_eq!(
            (
                doc_text(&app),
                revision(&app),
                app.cursor_row,
                app.cursor_col,
                selected(&app),
            ),
            before,
            "{key} does not edit the document or move the caret/selection"
        );
    }
}

// traceability: untraced - R1067-253-CMJK-03 (#253) is a backlog-only extension of F-010 absent from the canonical manifest: j/k navigate without edits in the open Context Menu and pass through after it closes.
#[test]
fn r1067_253_cmjk_03_j_and_k_preserve_document_and_pass_through_when_closed() {
    let (mut app, _dir) = app_at("hello\n");
    right_click(&mut app, 0, 0);
    assert!(app.context_menu.is_some());
    let before = (
        doc_text(&app),
        revision(&app),
        app.cursor_row,
        app.cursor_col,
        selected(&app),
    );

    for (key, expected_index) in [("j", 1), ("k", 0)] {
        app.handle_key(key);
        let menu = app
            .context_menu
            .as_ref()
            .expect("j and k keep the Context Menu open");
        assert_eq!(
            menu.selected_index, expected_index,
            "{key} moves the highlight"
        );
        assert_eq!(
            (
                doc_text(&app),
                revision(&app),
                app.cursor_row,
                app.cursor_col,
                selected(&app),
            ),
            before,
            "{key} does not edit the document or move the caret/selection"
        );
    }

    app.handle_key("esc");
    assert!(app.context_menu.is_none());
    for (key, expected, expected_revision) in [
        ("j", "jhello\n", before.1 + 1),
        ("k", "jkhello\n", before.1 + 2),
    ] {
        app.handle_key(key);
        assert!(app.context_menu.is_none());
        assert_eq!(doc_text(&app), expected, "closed-menu {key} reaches typing");
        assert_eq!(revision(&app), expected_revision);
    }
}
