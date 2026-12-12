//! F-004-EVT-01 / F-004-STA-01 through the real interactive loop (editxr #281,
//! ADR-037, ADR-390-008): a completed block-start delimiter that a human TYPED
//! installs the reducer-owned typed-input mode; the same bytes PASTED do not.
//!
//! Every event is a real `crossterm` event decoded by the real
//! `editxr_terminal::decode_event` and applied by the real `loop_step`.

use super::tests::create_test_app;
use super::*;
use crate::testutil::ScratchDir;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use editxr_core::input_trigger::BlockTriggerKind;

fn step(app: &mut EditorApp, event: &Event) {
    let mut screen = Screen::default();
    let mut paint = |_: &Frame| Ok(());
    let mut once = Some(editxr_terminal::decode_event(event));
    let mut next = |_: std::time::Duration| Ok(once.take().flatten());
    loop_step(app, &mut screen, (80, 24), &mut paint, &mut next).expect("one loop pass");
}

fn type_text(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        let code = if ch == '\n' {
            KeyCode::Enter
        } else {
            KeyCode::Char(ch)
        };
        step(app, &Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    }
}

fn doc_text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).expect("UTF-8 fixture")
}

fn mode(app: &EditorApp) -> Option<(BlockTriggerKind, String, usize)> {
    app.editor_state()
        .active_typed_trigger()
        .map(|m| (m.trigger.kind, m.trigger.delimiter.clone(), m.row))
}

fn applied_ids(app: &EditorApp) -> Vec<String> {
    app.editor_state()
        .document
        .history()
        .applied()
        .iter()
        .map(|e| e.forward.id.0.clone())
        .collect()
}

fn fresh() -> (EditorApp, ScratchDir) {
    let (mut app, dir) = create_test_app("");
    let _ = app.render_frame(80, 24);
    (app, dir)
}

/// F-004-EVT-01 (typed) and F-004-STA-01 (pasted), same bytes.
#[test]
fn typed_delimiters_install_the_reducer_mode_and_the_same_bytes_pasted_do_not() {
    let cases = [
        ("# ", BlockTriggerKind::Heading(1)),
        ("### ", BlockTriggerKind::Heading(3)),
        ("- ", BlockTriggerKind::UnorderedList),
        ("1. ", BlockTriggerKind::OrderedList(1)),
        ("> ", BlockTriggerKind::Blockquote),
    ];
    for (delimiter, kind) in cases {
        let (mut typed, _typed_dir) = fresh();
        type_text(&mut typed, delimiter);
        assert_eq!(doc_text(&typed), delimiter, "source keeps the bytes");
        assert_eq!(
            mode(&typed),
            Some((kind, delimiter.to_owned(), 0)),
            "typing {delimiter:?} installs the mode"
        );
        let ids = applied_ids(&typed);
        assert!(
            ids.iter().all(|id| id.starts_with("ins-")),
            "per-key commits only, no extra trigger transaction: {ids:?}"
        );
        assert_eq!(ids.len(), delimiter.chars().count());

        let (mut pasted, _pasted_dir) = fresh();
        step(&mut pasted, &Event::Paste(delimiter.to_owned()));
        assert_eq!(doc_text(&pasted), delimiter, "paste lands literally");
        assert_eq!(mode(&pasted), None, "paste never installs the mode");
        assert_eq!(applied_ids(&pasted).len(), 1, "one paste transaction");
    }
}

/// F-004-UNW-01 and the block-start rule: nothing installs mid-line, inside a
/// code fence, or after the delimiter is no longer the current revision.
#[test]
fn ineligible_or_stale_contexts_leave_no_mode() {
    let (mut mid_line, _mid_line_dir) = fresh();
    type_text(&mut mid_line, "x# ");
    assert_eq!(mode(&mid_line), None, "not at a block start");

    let (mut fenced, _fenced_dir) = fresh();
    type_text(&mut fenced, "```\n- ");
    assert_eq!(doc_text(&fenced), "```\n- ");
    assert_eq!(mode(&fenced), None, "inside a code fence stays literal");

    let (mut after_fence, _after_fence_dir) = fresh();
    type_text(&mut after_fence, "```\n```\n- ");
    assert_eq!(
        mode(&after_fence).map(|m| m.0),
        Some(BlockTriggerKind::UnorderedList),
        "a closed fence no longer suppresses"
    );

    let (mut stale, _stale_dir) = fresh();
    type_text(&mut stale, "# ");
    assert!(mode(&stale).is_some());
    type_text(&mut stale, "T");
    assert_eq!(doc_text(&stale), "# T");
    assert_eq!(
        mode(&stale).map(|m| m.0),
        Some(BlockTriggerKind::Heading(1)),
        "a further TYPED character in the block keeps its conversion"
    );
    step(&mut stale, &Event::Paste("U".to_owned()));
    assert_eq!(doc_text(&stale), "# TU");
    assert_eq!(
        mode(&stale),
        None,
        "a later non-typed commit makes the mode stale"
    );

    let (mut undone, _undone_dir) = fresh();
    type_text(&mut undone, "# ");
    step(
        &mut undone,
        &Event::Key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL)),
    );
    assert_eq!(doc_text(&undone), "#");
    assert_eq!(mode(&undone), None, "undo leaves no mode");

    // Retain the candidate and matching revision while changing only the
    // document lifetime, as a reopen does. No edit clears the candidate first.
    let (mut reopened, _reopened_dir) = fresh();
    type_text(&mut reopened, "# ");
    let candidate = reopened
        .editor_state
        .typed_trigger
        .clone()
        .expect("typed mode");
    assert!(mode(&reopened).is_some());
    let mut key = candidate.document_key;
    key.open_generation += 1;
    reopened.editor_state.document_key = Some(key);
    assert_eq!(
        reopened.editor_state.document.revision(),
        candidate.revision
    );
    assert_eq!(reopened.editor_state.typed_trigger, Some(candidate));
    assert_eq!(
        mode(&reopened),
        None,
        "a different document lifetime rejects the retained candidate"
    );
}

/// Pins one `ins-*` transaction per character and scoped fixture cleanup.
#[test]
fn typing_without_a_trigger_is_unchanged() {
    let (mut app, app_dir) = fresh();
    type_text(&mut app, "ab");
    assert_eq!(doc_text(&app), "ab");
    assert_eq!(applied_ids(&app).len(), 2);
    assert_eq!(mode(&app), None);
    let path = app
        .session
        .path()
        .parent()
        .expect("fixture directory")
        .to_owned();
    assert!(path.is_dir(), "fixture survives while the app is in use");
    drop(app);
    drop(app_dir);
    assert!(!path.exists(), "fixture is removed when its guard drops");
}

// ---------------------------------------------------------------------------
// The consumer (editxr #281, #400 F-004): what the mode DOES in the frame.
// ---------------------------------------------------------------------------

/// The frame the real `loop_step` paints for the app's current state (no input
/// event is delivered, so this pass only renders).
fn painted(app: &mut EditorApp) -> Frame {
    let mut screen = Screen::default();
    let mut captured: Option<Frame> = None;
    let mut paint = |frame: &Frame| {
        captured = Some(frame.clone());
        Ok(())
    };
    let mut next = |_: std::time::Duration| Ok(None);
    loop_step(app, &mut screen, (80, 24), &mut paint, &mut next).expect("one loop pass");
    captured.expect("the first pass paints a frame")
}

fn row0(frame: &Frame) -> String {
    row_n(frame, 0)
}

fn row_n(frame: &Frame, row: u16) -> String {
    (0..80u16)
        .map(|col| {
            frame
                .cell(CellPosition { row, col })
                .map_or(String::new(), |cell| cell.glyph.clone())
        })
        .collect::<String>()
        .trim_end()
        .to_owned()
}

fn press(app: &mut EditorApp, code: KeyCode) {
    step(app, &Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
}

/// F-004-EVT-01 vs F-004-STA-01 in the frame: the same bytes `# x`, typed and
/// bracketed-pasted, leave the SAME source and DIFFERENT screens. The typed
/// block is converted (marker hidden, rendered as a heading); the pasted one
/// stays the literal text.
#[test]
fn typed_hash_x_renders_as_a_heading_and_pasted_hash_x_stays_literal() {
    let (mut typed, _typed_dir) = fresh();
    type_text(&mut typed, "# x");
    let (mut pasted, _pasted_dir) = fresh();
    step(&mut pasted, &Event::Paste("# x".to_owned()));
    assert_eq!(doc_text(&typed), "# x");
    assert_eq!(doc_text(&pasted), "# x", "same bytes either way");

    let typed_frame = painted(&mut typed);
    let pasted_frame = painted(&mut pasted);
    assert_eq!(
        row0(&typed_frame),
        "x",
        "typed: marker hidden, block converted"
    );
    assert_eq!(row0(&pasted_frame), "# x", "pasted: literal text, revealed");
    assert_ne!(typed_frame, pasted_frame);
    assert_eq!(
        typed_frame.cursor().map(|c| c.col),
        Some(1),
        "caret sits after the typed text, at its first intuitive position"
    );
}

/// The conversion exists for every delimiter kind the mode recognises.
#[test]
fn every_typed_delimiter_kind_converts_its_block_and_the_paste_does_not() {
    // An ordered item has no presentation of its own in the projection (it draws
    // as its literal text), so only the kinds it can draw differently are
    // asserted. A blockquote bar replaces the `>`; its caret-free row is `\u{2502} x`.
    for (typed_bytes, shown) in [("- x", "\u{2022} x"), ("### x", "x"), ("> x", "\u{2502} x")] {
        let (mut typed, _typed_dir) = fresh();
        type_text(&mut typed, typed_bytes);
        let (mut pasted, _pasted_dir) = fresh();
        step(&mut pasted, &Event::Paste(typed_bytes.to_owned()));
        let t = row0(&painted(&mut typed));
        let p = row0(&painted(&mut pasted));
        assert_eq!(p, typed_bytes, "paste is literal for {typed_bytes:?}");
        assert_eq!(t, shown, "typing {typed_bytes:?} converts the block");
    }
}

/// UNW / UNW-01 stale conversion: every later edit or movement ends it.
#[test]
fn a_later_edit_undo_redo_or_navigation_leaves_no_stale_conversion() {
    // Undo: the character just typed goes away; nothing stays converted.
    let (mut undone, _undone_dir) = fresh();
    type_text(&mut undone, "# x");
    step(
        &mut undone,
        &Event::Key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL)),
    );
    assert_eq!(doc_text(&undone), "# ");
    assert_eq!(
        row0(&painted(&mut undone)),
        "#",
        "after undo the row is literal again (trailing blank trimmed)"
    );
    // Redo brings the text back but the mode is not resurrected.
    step(
        &mut undone,
        &Event::Key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL)),
    );
    assert_eq!(doc_text(&undone), "# x");
    assert_eq!(
        row0(&painted(&mut undone)),
        "# x",
        "redo does not re-convert"
    );

    // A paste after typing: another commit, so literal again.
    let (mut then_pasted, _then_pasted_dir) = fresh();
    type_text(&mut then_pasted, "# x");
    step(&mut then_pasted, &Event::Paste("y".to_owned()));
    assert_eq!(doc_text(&then_pasted), "# xy");
    assert_eq!(row0(&painted(&mut then_pasted)), "# xy");

    // Type, paste, type: the paste ended the conversion and the next typed
    // character must not resurrect it.
    let (mut gap, _gap_dir) = fresh();
    type_text(&mut gap, "# x");
    step(&mut gap, &Event::Paste("y".to_owned()));
    type_text(&mut gap, "z");
    assert_eq!(doc_text(&gap), "# xyz");
    assert_eq!(
        row0(&painted(&mut gap)),
        "# xyz",
        "a gap in revisions is not bridged"
    );

    // Navigation with NO commit in between: type `# x` on row 1, leave the row,
    // come back. Only the abandoned mode keeps it from converting again.
    let (mut moved, _moved_dir) = fresh();
    type_text(&mut moved, "y\n# x");
    assert!(mode(&moved).is_some(), "row 1 is converted before leaving");
    press(&mut moved, KeyCode::Up);
    let _ = painted(&mut moved);
    assert!(
        moved.editor_state().active_typed_trigger().is_none(),
        "the reducer mode is gone, not merely hidden"
    );
    press(&mut moved, KeyCode::Down);
    press(&mut moved, KeyCode::End);
    let back = painted(&mut moved);
    assert_eq!(
        row_n(&back, 1),
        "# x",
        "returning does not re-convert the block"
    );

    // Home enters the marker (revealed); End again does not re-convert.
    let (mut into_marker, _into_marker_dir) = fresh();
    type_text(&mut into_marker, "# x");
    press(&mut into_marker, KeyCode::Home);
    assert_eq!(row0(&painted(&mut into_marker)), "# x");
    press(&mut into_marker, KeyCode::End);
    assert_eq!(row0(&painted(&mut into_marker)), "# x");
}

/// Typing continues inside the converted block and stays converted (the gap
/// case, where another commit intervenes, is pinned in the stale-conversion test).
#[test]
fn conversion_persists_across_typed_text_in_the_block_only() {
    let (mut app, _app_dir) = fresh();
    type_text(&mut app, "## hello");
    assert_eq!(row0(&painted(&mut app)), "hello");
    assert_eq!(
        mode(&app).map(|m| m.0),
        Some(BlockTriggerKind::Heading(2)),
        "mode is retained across typed characters"
    );
}

/// F-004-EVT-02: Backspace on the empty converted block removes the whole
/// marker; with text present it is an ordinary one-character delete.
#[test]
fn backspace_on_an_empty_converted_block_removes_the_marker() {
    let (mut empty, _empty_dir) = fresh();
    type_text(&mut empty, "# ");
    assert_eq!(row0(&painted(&mut empty)), "", "converted and empty");
    press(&mut empty, KeyCode::Backspace);
    assert_eq!(
        doc_text(&empty),
        "",
        "the whole marker is gone, a paragraph remains"
    );
    assert_eq!(
        (empty.cursor_row, empty.cursor_col),
        (0, 0),
        "the caret follows the removal to the start of the empty paragraph"
    );
    assert_eq!(applied_ids(&empty).len(), 3, "one extra transaction");
    assert!(empty.editor_state().active_typed_trigger().is_none());

    let (mut with_text, _with_text_dir) = fresh();
    type_text(&mut with_text, "# x");
    press(&mut with_text, KeyCode::Backspace);
    assert_eq!(
        doc_text(&with_text),
        "# ",
        "text is deleted one character at a time"
    );
    // That delete is a non-typed commit, so the conversion ends and the marker
    // shows again; the next Backspace is then an ordinary one-character delete.
    assert_eq!(row0(&painted(&mut with_text)), "#");
    press(&mut with_text, KeyCode::Backspace);
    assert_eq!(doc_text(&with_text), "#");

    let (mut pasted, _pasted_dir) = fresh();
    step(&mut pasted, &Event::Paste("# ".to_owned()));
    press(&mut pasted, KeyCode::Backspace);
    assert_eq!(doc_text(&pasted), "#", "a pasted marker is ordinary text");
}
