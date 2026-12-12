//! `FQW-01..03` (`r1176-253-find-ctrl-w-delete-query-word`, issue `#253`):
//! Find Ctrl+W deletes the trailing query word (whitespace clusters then one
//! non-whitespace cluster run) without editing the document.

use std::time::Duration;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::find::{self, FindStep};
use editxr_core::Frame;
use editxr_document::History;
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::{loop_step, EditorApp, Screen};

fn decode_key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> Option<String> {
    match decode_event(&Event::Key(KeyEvent::new_with_kind(code, modifiers, kind))) {
        Some(InputEvent::Key(name)) => Some(name),
        None => None,
        other => panic!("unexpected decoded input for {code:?} {modifiers:?} {kind:?}: {other:?}"),
    }
}

fn dispatch_decoded_kind(
    app: &mut EditorApp,
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
) -> String {
    let name = decode_key(code, modifiers, kind).unwrap_or_else(|| {
        panic!("decode_event produced no key for {code:?} {modifiers:?} {kind:?}")
    });
    let mut screen = Screen::default();
    let mut paint = |_: &Frame| Ok(());
    let mut event = Some(InputEvent::Key(name.clone()));
    let mut next_event = |_: Duration| Ok(event.take());
    loop_step(app, &mut screen, (80, 24), &mut paint, &mut next_event)
        .expect("headless loop_step must succeed");
    name
}

fn press_decoded(app: &mut EditorApp, code: KeyCode, modifiers: KeyModifiers) -> String {
    dispatch_decoded_kind(app, code, modifiers, KeyEventKind::Press)
}

fn type_decoded(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        press_decoded(app, KeyCode::Char(ch), KeyModifiers::NONE);
    }
}

fn open_find_with_query(app: &mut EditorApp, query: &str) {
    assert_eq!(
        press_decoded(app, KeyCode::Char('f'), KeyModifiers::CONTROL),
        "ctrl+f"
    );
    type_decoded(app, query);
    assert_eq!(app.find_query.as_deref(), Some(query));
}

#[derive(Debug, PartialEq, Eq)]
struct DocSnapshot {
    bytes: Vec<u8>,
    revision: editxr_document::BufferRevision,
    clean: bool,
    caret: (usize, usize),
    selection: Option<(usize, usize)>,
    history: History,
}

fn doc_snapshot(app: &EditorApp) -> DocSnapshot {
    DocSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision(),
        clean: app.editor_state.document.is_clean(),
        caret: (app.cursor_row, app.cursor_col),
        selection: match (app.selection_anchor_row, app.selection_anchor_col) {
            (Some(r), Some(c)) => Some((r, c)),
            _ => None,
        },
        history: app.editor_state.document.history().clone(),
    }
}

// mutant: M1 return Ignore for ctrl+w; M2 clear the whole query; M3 remove only trailing whitespace or one character; M4 classify/slice by byte or scalar (SPACE+U+0301 must become empty).
// traceability: untraced - FQW-01 (#253) Find Ctrl+W removes trailing whitespace clusters and one preceding maximal non-whitespace cluster run without splitting a grapheme; post-v1 roadmap slice outside features.yaml.
#[test]
fn fqw_01_removes_one_query_word_grapheme_safely() {
    assert_eq!(
        find::prompt_step_for_key("ctrl+w", "alpha beta!!!  "),
        FindStep::Edit("alpha ".to_owned())
    );
    // Spec example: alpha + space + é + woman-technologist emoji.
    let zwj_word = "e\u{0301}\u{1F469}\u{200D}\u{1F4BB}";
    assert_eq!(
        find::prompt_step_for_key("ctrl+w", &format!("alpha {zwj_word}")),
        FindStep::Edit("alpha ".to_owned()),
        "combining accent + ZWJ emoji is one trailing non-whitespace run"
    );
    // Explicit edge: SPACE + U+0301 is one non-whitespace cluster under whole-cluster classification.
    assert_eq!(
        find::prompt_step_for_key("ctrl+w", "alpha \u{0301}beta"),
        FindStep::Edit(String::new()),
        "SPACE+U+0301 is not a whitespace-only cluster; the whole query is one non-whitespace run"
    );
    assert_eq!(
        find::prompt_step_for_key("ctrl+w", "one"),
        FindStep::Edit(String::new())
    );
    let at_bound = format!("{}!", "x".repeat(255));
    assert_eq!(at_bound.len(), 256);
    assert_eq!(
        find::prompt_step_for_key("ctrl+w", &at_bound),
        FindStep::Edit(String::new())
    );

    let (mut app, _dir) = create_test_app("alpha beta!!!  kept\n");
    app.cursor_row = 0;
    app.cursor_col = 6;
    open_find_with_query(&mut app, "alpha beta!!!  ");
    let before = doc_snapshot(&app);
    assert_eq!(
        press_decoded(&mut app, KeyCode::Char('w'), KeyModifiers::CONTROL),
        "ctrl+w"
    );
    assert_eq!(app.find_query.as_deref(), Some("alpha "));
    assert_eq!(doc_snapshot(&app), before);
    assert!(app.find_query.is_some(), "Find stays open after Edit");

    // Combining/ZWJ path through the real decoded Press route.
    let query = format!("alpha {zwj_word}");
    let (mut app, _dir) = create_test_app("doc\n");
    open_find_with_query(&mut app, &query);
    assert_eq!(
        press_decoded(&mut app, KeyCode::Char('w'), KeyModifiers::CONTROL),
        "ctrl+w"
    );
    assert_eq!(app.find_query.as_deref(), Some("alpha "));

    // Repeat also edits (same disposition); Release decodes to None.
    assert_eq!(
        dispatch_decoded_kind(
            &mut app,
            KeyCode::Char('w'),
            KeyModifiers::CONTROL,
            KeyEventKind::Repeat
        ),
        "ctrl+w"
    );
    assert_eq!(app.find_query.as_deref(), Some(""));
    assert_eq!(
        decode_key(
            KeyCode::Char('w'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release
        ),
        None
    );
}

// mutant: M5 return Confirm on empty Ctrl+W instead of Edit("").
// traceability: untraced - FQW-02 (#253) Ctrl+W on empty or all-whitespace query yields an empty Edit, keeps Find open, clears a stale notice, and never searches or mutates the document; post-v1 roadmap slice outside features.yaml.
#[test]
fn fqw_02_empty_whitespace_and_notice() {
    assert_eq!(
        find::prompt_step_for_key("ctrl+w", ""),
        FindStep::Edit(String::new())
    );
    assert_eq!(
        find::prompt_step_for_key("ctrl+w", "   \t"),
        FindStep::Edit(String::new())
    );
    assert_ne!(find::prompt_step_for_key("ctrl+w", ""), FindStep::Confirm);

    let (mut app, _dir) = create_test_app("alpha beta\n");
    app.cursor_row = 0;
    app.cursor_col = 3;
    open_find_with_query(&mut app, "beta");
    press_decoded(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.find_notice.as_deref(), Some("Match 1 of 1"));
    let before = doc_snapshot(&app);

    assert_eq!(
        press_decoded(&mut app, KeyCode::Char('w'), KeyModifiers::CONTROL),
        "ctrl+w"
    );
    assert_eq!(app.find_query.as_deref(), Some(""));
    assert_eq!(
        app.find_notice, None,
        "stale match notice must clear on Edit"
    );
    assert_eq!(doc_snapshot(&app), before);

    assert_eq!(
        press_decoded(&mut app, KeyCode::Char('w'), KeyModifiers::CONTROL),
        "ctrl+w"
    );
    assert_eq!(app.find_query.as_deref(), Some(""));
    assert_eq!(app.find_notice, None);
    assert_eq!(doc_snapshot(&app), before);

    // Tab is a named Find key (Ignore); type printable whitespace only (spaces + NBSP).
    type_decoded(&mut app, "  \u{00A0}");
    assert_eq!(app.find_query.as_deref(), Some("  \u{00A0}"));
    assert_eq!(
        press_decoded(&mut app, KeyCode::Char('w'), KeyModifiers::CONTROL),
        "ctrl+w"
    );
    assert_eq!(app.find_query.as_deref(), Some(""));
    assert_eq!(doc_snapshot(&app), before);
}

// mutant: M1 leave ctrl+w as Ignore so the editor route never edits; or change non-Find Ctrl+W disposition.
// traceability: untraced - FQW-03 (#253) decoded Ctrl+W Press/Repeat edits only while Find owns input; outside Find and under higher owners the established route is unchanged; post-v1 roadmap slice outside features.yaml.
#[test]
fn fqw_03_real_route_and_other_owners() {
    let (mut app, _dir) = create_test_app("plain text\n");
    app.cursor_row = 0;
    app.cursor_col = 5;
    let name = press_decoded(&mut app, KeyCode::Char('w'), KeyModifiers::CONTROL);
    assert_eq!(name, "ctrl+w");
    assert_eq!(
        app.find_query, None,
        "Ctrl+W outside Find must not open the Find prompt"
    );

    let (mut app, _dir) = create_test_app("plain text\n");
    press_decoded(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);
    assert!(app.command_palette.is_open());
    let palette_query_before = app.command_palette.query().to_owned();
    press_decoded(&mut app, KeyCode::Char('w'), KeyModifiers::CONTROL);
    assert!(app.command_palette.is_open());
    assert_eq!(app.find_query, None);
    assert_eq!(app.command_palette.query(), palette_query_before);

    assert_eq!(
        find::prompt_step_for_key("ctrl+s", "alpha beta"),
        FindStep::Ignore
    );
    assert_eq!(
        find::prompt_step_for_key("ctrl+u", "alpha beta"),
        FindStep::Edit(String::new())
    );
    assert_eq!(
        find::prompt_step_for_key("down", "alpha beta"),
        FindStep::Confirm
    );
}
