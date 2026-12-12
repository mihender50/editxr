//! Tests for ADR-036: a bracketed paste enters as one event and commits as one
//! transaction (editxr #267, F-007-EVT-02, F-004-STA-01 by construction).
//!
//! Every paste here is a real `crossterm::event::Event::Paste`, run through the
//! real `editxr_terminal::decode_event` and the real interactive `loop_step`,
//! so none of them can pass by calling the handler they exercise.
//!
//! Where the bytes come from: a terminal frames a paste as
//! `ESC [ 2 0 0 ~ <text> ESC [ 2 0 1 ~`, and crossterm's own parser
//! (`parse_csi_bracketed_paste`, crate-private) turns exactly that sequence into
//! `Event::Paste(<text>)`. That is the first point editxr code sees, so it is
//! where these tests enter (ADR-036 decision 1; DEP-004 enables the feature).

use super::tests::create_test_app;
use super::*;
use crossterm::event::Event;

fn doc_text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).expect("the fixtures are UTF-8")
}

/// One pass of the real interactive loop with `event` as the next terminal
/// event, decoded by the real `decode_event`.
fn step(app: &mut EditorApp, event: &Event) {
    let mut screen = Screen::default();
    let mut paint = |_: &Frame| Ok(());
    let decoded = editxr_terminal::decode_event(event);
    let mut once = Some(decoded);
    let mut next = |_: std::time::Duration| Ok(once.take().flatten());
    loop_step(app, &mut screen, (80, 24), &mut paint, &mut next).expect("one loop pass");
}

fn paste(app: &mut EditorApp, text: &str) {
    step(app, &Event::Paste(text.to_owned()));
}

/// Ids of the transactions the document has applied, oldest first.
fn applied_ids(app: &EditorApp) -> Vec<String> {
    app.editor_state()
        .document
        .history()
        .applied()
        .iter()
        .map(|entry| entry.forward.id.0.clone())
        .collect()
}

fn revision(app: &EditorApp) -> u64 {
    app.editor_state().document.revision().get()
}

/// F-007-EVT-02 and the F-007 scenario "Paste does not fire triggers", made
/// non-vacuous (editxr #267; replaces `paste_does_not_fire_triggers`, whose
/// paste branch was a hard-coded `None`).
///
/// A real bracketed paste, sent while a prompt owns the keyboard and then
/// again from the document, must:
/// 1. under a modal (Find), be refused with a notice and change nothing;
/// 2. from the document, land exactly once, byte for byte (terminal CR LF
///    normalised to LF), as ONE transaction, which ONE undo step removes;
/// 3. never reach the per-key insertion path (`insert_char`/`insert_newline`,
///    transaction ids `ins-*`/`enter-*`). That path is where trigger
///    recognition belongs, so a paste cannot fire a trigger (F-004-STA-01, by
///    construction).
///
/// DEFERRED, named on purpose: the issue also asked to show that the SAME
/// bytes typed interactively DO convert. In this source-canonical editor no
/// trigger recognition is wired on the typing path either: F-004-EVT-01's
/// `editxr_core::input_trigger` has no caller, and typed and pasted `# Title`
/// give identical bytes and an identical rendered heading. What "convert" means
/// here is a spec question the Coordinator filed as editxr #281
/// (ADR-036, "Not covered by #267"). The typed-vs-pasted contrast lands with
/// that wiring, not here.
#[test]
fn a_bracketed_paste_lands_literally_once_as_one_transaction_and_never_on_the_typing_path() {
    let (mut app, _dir) = create_test_app("");
    let _ = app.render_frame(80, 24);
    // What a terminal sends: Enter is CR inside a paste.
    let from_terminal = "# Title\r\n- item\r\n";

    // 1. Under a modal the paste is refused, visibly, and changes nothing.
    app.handle_key("ctrl+f");
    assert!(app.find_query.is_some(), "Ctrl+F opened Find");
    let query_before = app.find_query.clone();
    let rev_before = revision(&app);
    paste(&mut app, from_terminal);
    assert_eq!(
        doc_text(&app),
        "",
        "a paste under a modal must not reach the document"
    );
    assert_eq!(revision(&app), rev_before, "nor advance the revision");
    assert_eq!(app.find_query, query_before, "nor be typed into the prompt");
    assert!(
        app.notification
            .as_deref()
            .is_some_and(|n| n.contains("close the open prompt")),
        "the refusal is visible, not a silent drop: {:?}",
        app.notification
    );
    app.handle_key("esc");
    assert!(app.find_query.is_none(), "Esc closed Find");

    // 2. From the document: literal bytes, once, one transaction.
    let history_before = applied_ids(&app);
    let rev_before = revision(&app);
    paste(&mut app, from_terminal);
    assert_eq!(
        doc_text(&app),
        "# Title\n- item\n",
        "the pasted bytes land exactly once and literally, with the terminal's CR LF as LF; \
         a source-canonical paste keeps its markdown (F-007 'Paste preserves literal content')"
    );
    assert!(
        !doc_text(&app).contains('\u{1b}'),
        "no raw escape reaches the document"
    );
    assert_eq!(
        revision(&app),
        rev_before + 1,
        "one paste is one revision (F-007-EVT-02)"
    );
    let history_after = applied_ids(&app);
    assert_eq!(
        history_after.len(),
        history_before.len() + 1,
        "one paste is one transaction: {history_after:?}"
    );
    let last = history_after.last().expect("the paste committed");
    assert!(
        last.starts_with("paste-"),
        "committed by the paste path, got {last}"
    );
    assert_eq!(
        app.editor_state()
            .document
            .history()
            .applied()
            .last()
            .map(|e| &e.origin),
        Some(&MutationOrigin::HumanInput),
        "a human paste is HumanInput"
    );
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (2, 0),
        "the caret lands after the pasted text"
    );

    // 3. The per-key path, where trigger recognition belongs, was never used.
    assert!(
        history_after
            .iter()
            .all(|id| !id.starts_with("ins-") && !id.starts_with("enter-")),
        "a paste must not be typed key by key: {history_after:?}"
    );

    // One undo step removes the whole paste.
    app.handle_key("ctrl+z");
    assert_eq!(doc_text(&app), "", "one undo step removes the whole paste");
}

/// F-007-EVT-02: a bracketed paste replaces the selection, still as one
/// transaction (the Ctrl+V shape, ADR-036 decision 3).
#[test]
fn a_bracketed_paste_replaces_the_selection_as_one_transaction() {
    let (mut app, _dir) = create_test_app("abc\n");
    let _ = app.render_frame(80, 24);
    app.handle_key("shift+right");
    app.handle_key("shift+right");
    let before = applied_ids(&app).len();
    paste(&mut app, "XY\r");
    assert_eq!(
        doc_text(&app),
        "XY\nc\n",
        "the selected `ab` is replaced, CR read as LF"
    );
    assert_eq!(
        applied_ids(&app).len(),
        before + 1,
        "replacing is still one transaction"
    );
}

// traceability: untraced - ADR-036 decision 3 (read-only refusal); F-007-UNW-04
// names Ctrl+X and Ctrl+V, not a bracketed paste, and claiming it would widen it
#[test]
fn a_bracketed_paste_in_a_read_only_document_is_refused_with_a_notice() {
    let (mut app, _dir) = create_test_app("keep\n");
    let _ = app.render_frame(80, 24);
    app.readonly = true;
    let rev = revision(&app);
    paste(&mut app, "x");
    assert_eq!(doc_text(&app), "keep\n");
    assert_eq!(revision(&app), rev);
    assert!(app
        .notification
        .as_deref()
        .is_some_and(|n| n.contains("read-only")));
}

// traceability: untraced - INV-011 bound on pasted input (ADR-036 decision 6,
// 1 MiB default); no F-007 clause states a size bound
#[test]
fn a_bracketed_paste_over_the_limit_is_refused_whole_and_one_at_the_limit_lands() {
    let (mut app, _dir) = create_test_app("");
    let _ = app.render_frame(80, 24);
    assert_eq!(app.paste_limit_bytes, text_input::DEFAULT_PASTE_LIMIT_BYTES);
    app.paste_limit_bytes = 8;
    paste(&mut app, "123456789");
    assert_eq!(
        doc_text(&app),
        "",
        "never truncated: the whole paste is refused"
    );
    assert!(
        app.notification
            .as_deref()
            .is_some_and(|n| n.contains("9 bytes") && n.contains("8 byte")),
        "the refusal names the size and the limit: {:?}",
        app.notification
    );
    paste(&mut app, "12345678");
    assert_eq!(
        doc_text(&app),
        "12345678",
        "a paste exactly at the limit lands"
    );
}

// traceability: untraced - ADR-036 decision 6 configuration (EDITXR_PASTE_LIMIT)
#[test]
fn the_paste_limit_is_1_mib_unless_editxr_paste_limit_names_a_positive_byte_count() {
    use text_input::{paste_limit_of, DEFAULT_PASTE_LIMIT_BYTES};
    assert_eq!(
        DEFAULT_PASTE_LIMIT_BYTES,
        1024 * 1024,
        "the Coordinator's default"
    );
    assert_eq!(paste_limit_of(None), DEFAULT_PASTE_LIMIT_BYTES);
    assert_eq!(paste_limit_of(Some("65536")), 65536);
    assert_eq!(paste_limit_of(Some(" 2048 ")), 2048);
    for bad in ["", "0", "-1", "1MiB", "lots"] {
        assert_eq!(
            paste_limit_of(Some(bad)),
            DEFAULT_PASTE_LIMIT_BYTES,
            "{bad:?} falls back"
        );
    }
}
