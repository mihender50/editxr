//! R1076-253-LEBG-01..03: Link Edit Backspace removes one whole trailing grapheme cluster.

use std::ops::Range;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::history::HistoryIntent;
use editxr_core::state::DocumentKey;
use editxr_document::BufferRevision;
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::{EditorApp, LinkEditField};
use crate::testutil::ScratchDir;

fn decode_key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> Option<String> {
    match decode_event(&Event::Key(KeyEvent::new_with_kind(code, modifiers, kind))) {
        Some(InputEvent::Key(name)) => Some(name),
        None => None,
        other => panic!("unexpected decoded input for {code:?} {modifiers:?}: {other:?}"),
    }
}

fn press_decoded_kind(
    app: &mut EditorApp,
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
) -> String {
    let key = decode_key(code, modifiers, kind)
        .unwrap_or_else(|| panic!("expected key for {code:?} {modifiers:?} {kind:?}"));
    app.handle_key(&key);
    key
}

fn press_backspace(app: &mut EditorApp) {
    let key = press_decoded_kind(
        app,
        KeyCode::Backspace,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(key, "backspace");
}

fn type_text(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        let key = if ch == ' ' {
            "space".to_owned()
        } else {
            ch.to_string()
        };
        app.handle_key(&key);
    }
}

fn open_link_edit(app: &mut EditorApp, caret: usize) {
    app.cursor_row = 0;
    app.cursor_col = caret;
    app.open_command_palette();
    type_text(app, "Edit Existing Link");
    assert_eq!(
        app.command_palette
            .selected_command()
            .map(|c| c.id.as_str()),
        Some("link.edit")
    );
    app.handle_key("enter");
    assert!(app.link_edit_prompt.is_some());
}

fn app_with_link(text: &str, caret: usize) -> (EditorApp, ScratchDir) {
    let (mut app, dir) = create_test_app(text);
    open_link_edit(&mut app, caret);
    (app, dir)
}

#[derive(Debug, PartialEq, Eq)]
struct StateSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    clean: bool,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    undo_len: usize,
    redo_len: usize,
    notification: Option<String>,
    prompt_doc_key: Option<DocumentKey>,
    prompt_workspace: Option<String>,
    prompt_revision: BufferRevision,
    prompt_row: usize,
    prompt_line_start: usize,
    captured_text: String,
    captured_target: String,
    captured_range: Range<usize>,
}

fn capture_state(app: &EditorApp) -> StateSnapshot {
    let hist = app.editor_state.document.history();
    let prompt = app
        .link_edit_prompt
        .as_ref()
        .expect("link edit prompt open");
    StateSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision(),
        saved_revision: app.editor_state.document.saved_revision(),
        clean: app.editor_state.document.is_clean(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        undo_len: hist.applied().len(),
        redo_len: hist.redoable().len(),
        notification: app.notification.clone(),
        prompt_doc_key: prompt.document_key,
        prompt_workspace: prompt.workspace_id.clone(),
        prompt_revision: prompt.revision,
        prompt_row: prompt.row,
        prompt_line_start: prompt.line_start_byte,
        captured_text: prompt.link.text.clone(),
        captured_target: prompt.link.target.clone(),
        captured_range: prompt.link.span.clone(),
    }
}

// mutant: M1 retain scalar pop (value.pop()); M2 delete two clusters instead of one; M3 mutate inactive field or document.
// traceability: untraced - R1076-253-LEBG-01 R1076-253-LEBG-03 (#253) Backspace in Link Edit removes one whole trailing grapheme cluster (combining, ZWJ, emoji modifier, CJK, ASCII) in active Label or Target and keeps empty fields empty; spec/traceability/features.yaml is protected and unedited.
#[test]
fn r1076_253_lebg_01_combining_zwj_cjk_modifier_and_empty_backspace() {
    // 1. Gherkin Scenario 1: combining mark in label + family ZWJ emoji in target, driven via decode_event.
    let doc = "See [pre e\u{301}](https://example.test/\u{1f469}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{200d}\u{1f466})\n";
    let (mut app, _dir) = app_with_link(doc, 7);
    assert_eq!(
        decode_key(
            KeyCode::Backspace,
            KeyModifiers::NONE,
            KeyEventKind::Release
        ),
        None
    );

    let before_target = app.link_edit_prompt.as_ref().unwrap().target.clone();
    press_backspace(&mut app);
    {
        let p = app.link_edit_prompt.as_ref().unwrap();
        assert_eq!(p.field, LinkEditField::Label);
        assert_eq!(
            p.label, "pre ",
            "combining cluster e+U+0301 must be removed whole"
        );
        assert_eq!(p.target, before_target, "inactive target must stay intact");
    }

    // Switch to Target and remove the trailing family ZWJ cluster with Repeat kind.
    app.handle_key("tab");
    assert_eq!(
        press_decoded_kind(
            &mut app,
            KeyCode::Backspace,
            KeyModifiers::NONE,
            KeyEventKind::Repeat
        ),
        "backspace"
    );
    {
        let p = app.link_edit_prompt.as_ref().unwrap();
        assert_eq!(p.field, LinkEditField::Target);
        assert_eq!(
            p.target, "https://example.test/",
            "ZWJ family cluster must be removed in one Backspace"
        );
        assert_eq!(p.label, "pre ", "inactive label must stay intact");
    }
    assert_eq!(app.document_bytes(), doc.as_bytes());

    // 2. Two-cluster boundary (emoji+skin-tone modifier followed by combining sequence + CJK + ASCII): catches M2.
    {
        let p = app.link_edit_prompt.as_mut().unwrap();
        p.field = LinkEditField::Label;
        p.label = "a\u{754c}\u{1f44d}\u{1f3fd}e\u{301}".to_owned();
    }
    press_backspace(&mut app);
    assert_eq!(
        app.link_edit_prompt.as_ref().unwrap().label,
        "a\u{754c}\u{1f44d}\u{1f3fd}",
        "must remove only trailing combining cluster"
    );
    press_backspace(&mut app);
    assert_eq!(
        app.link_edit_prompt.as_ref().unwrap().label,
        "a\u{754c}",
        "must remove whole emoji+modifier cluster"
    );
    press_backspace(&mut app);
    assert_eq!(
        app.link_edit_prompt.as_ref().unwrap().label,
        "a",
        "must remove CJK cluster"
    );
    press_backspace(&mut app);
    assert_eq!(
        app.link_edit_prompt.as_ref().unwrap().label,
        "",
        "ASCII control removes final char"
    );
    // Empty field stays empty (no-op, no panic).
    press_backspace(&mut app);
    assert_eq!(app.link_edit_prompt.as_ref().unwrap().label, "");

    // Existing invalid-field cleanup on Backspace without broadening app.notification.
    app.link_edit_prompt.as_mut().unwrap().label = "x".to_owned();
    app.handle_key("[");
    assert_eq!(
        app.link_edit_prompt.as_ref().unwrap().invalid,
        Some("invalid label")
    );
    let notice_before = app.notification.clone();
    press_backspace(&mut app);
    assert_eq!(app.link_edit_prompt.as_ref().unwrap().label, "");
    assert_eq!(app.link_edit_prompt.as_ref().unwrap().invalid, None);
    assert_eq!(app.notification, notice_before);
}

// mutant: M3 modify inactive field or document bytes on Backspace.
// traceability: untraced - R1076-253-LEBG-02 R1076-253-LEBG-03 (#253) Link Edit Backspace preserves captured link identity, inactive field, document/history/selection, Esc cancel no-op, single undoable Enter commit, and readonly/stale guards; spec/traceability/features.yaml is protected and unedited.
#[test]
fn r1076_253_lebg_02_preserves_identity_document_history_and_commit_guards() {
    // 1. Dirty doc + non-empty undo/redo + selection snapshot: Backspace preserves full StateSnapshot.
    let (mut app, _dir) =
        create_test_app("See [Caf\u{65}\u{301}](https://example.test/\u{754c})\n");
    app.cursor_row = 0;
    app.cursor_col = "See [Caf\u{65}\u{301}](https://example.test/\u{754c})".len();
    app.handle_key("!");
    app.handle_key("space");
    app.handle_key("?");
    app.apply_history(HistoryIntent::Undo);
    open_link_edit(&mut app, 7);
    let snap = capture_state(&app);
    assert!(!snap.clean);
    assert!(snap.undo_len >= 1);
    assert!(snap.redo_len >= 1);

    press_backspace(&mut app);
    assert_eq!(app.link_edit_prompt.as_ref().unwrap().label, "Caf");
    assert_eq!(
        app.link_edit_prompt.as_ref().unwrap().target,
        "https://example.test/\u{754c}"
    );
    assert_eq!(capture_state(&app), snap);

    app.handle_key("tab");
    press_backspace(&mut app);
    assert_eq!(
        app.link_edit_prompt.as_ref().unwrap().target,
        "https://example.test/"
    );
    assert_eq!(app.link_edit_prompt.as_ref().unwrap().label, "Caf");
    assert_eq!(capture_state(&app), snap);

    // 2. Gherkin Scenario 2: Escape cancellation leaves canonical document untouched.
    app.handle_key("esc");
    assert!(app.link_edit_prompt.is_none());
    assert_eq!(app.document_bytes(), snap.bytes);
    assert_eq!(app.editor_state.document.revision(), snap.revision);

    // 3. Re-open, Backspace combining sequence, commit with Enter -> 1 transaction, 1 Undo restores original.
    let (mut commit_app, _cdir) = create_test_app("See [Caf\u{65}\u{301}](https://example.test)\n");
    open_link_edit(&mut commit_app, 7);
    let rev0 = commit_app.editor_state.document.revision();
    press_backspace(&mut commit_app);
    assert_eq!(commit_app.link_edit_prompt.as_ref().unwrap().label, "Caf");
    commit_app.handle_key("enter");
    assert!(commit_app.link_edit_prompt.is_none());
    assert_eq!(
        commit_app.editor_state.document.revision().get(),
        rev0.get() + 1
    );
    assert_eq!(
        commit_app.document_bytes(),
        b"See [Caf](https://example.test)\n"
    );
    commit_app.apply_history(HistoryIntent::Undo);
    assert_eq!(
        commit_app.document_bytes(),
        "See [Caf\u{65}\u{301}](https://example.test)\n".as_bytes()
    );

    // 4. Readonly and stale guards on Enter remain refused after Backspace.
    let (mut ro_app, _rdir) = app_with_link("See [Caf\u{65}\u{301}](https://example.test)\n", 7);
    ro_app.readonly = true;
    press_backspace(&mut ro_app);
    ro_app.handle_key("enter");
    assert!(ro_app
        .notification
        .as_deref()
        .is_some_and(|n| n.contains("read-only")));
    assert_eq!(
        ro_app.document_bytes(),
        "See [Caf\u{65}\u{301}](https://example.test)\n".as_bytes()
    );

    let (mut stale_app, _sdir) = app_with_link("See [Caf\u{65}\u{301}](https://example.test)\n", 7);
    press_backspace(&mut stale_app);
    stale_app.link_edit_prompt.as_mut().unwrap().revision = BufferRevision::from_u64(99);
    stale_app.handle_key("enter");
    assert!(stale_app
        .notification
        .as_deref()
        .is_some_and(|n| n.contains("changed")));
    assert_eq!(
        stale_app.document_bytes(),
        "See [Caf\u{65}\u{301}](https://example.test)\n".as_bytes()
    );
}

// traceability: untraced - R1076-253-LEBG-01 R1076-253-LEBG-02 R1076-253-LEBG-03 (#253) closed prompt and higher-priority owners keep Backspace routing, and non-Backspace Link Edit controls (ctrl+u, tab, invalid char refusal) remain unchanged; spec/traceability/features.yaml is protected and unedited.
#[test]
fn r1076_253_lebg_03_closed_and_higher_owners_preserved() {
    // 1. Closed prompt: Backspace edits the document normally and leaves link_edit_prompt None.
    let (mut app, _dir) = create_test_app("abc");
    app.cursor_row = 0;
    app.cursor_col = 3;
    assert!(app.link_edit_prompt.is_none());
    press_backspace(&mut app);
    assert_eq!(app.document_bytes(), b"ab");
    assert!(app.link_edit_prompt.is_none());

    // 2. Higher-priority owner (CommandPalette) shields open Link Edit prompt from Backspace.
    let (mut pal_app, _pdir) = app_with_link("See [Caf\u{65}\u{301}](https://example.test)\n", 7);
    let label_before = pal_app.link_edit_prompt.as_ref().unwrap().label.clone();
    pal_app.open_command_palette();
    pal_app.handle_key("x");
    pal_app.handle_key("y");
    press_backspace(&mut pal_app);
    assert!(pal_app.command_palette.is_open());
    assert_eq!(
        pal_app.link_edit_prompt.as_ref().unwrap().label,
        label_before,
        "CommandPalette must absorb Backspace before Link Edit"
    );
    pal_app.handle_key("esc");

    // 3. Ctrl+U and Tab controls inside Link Edit stay preserved.
    pal_app.handle_key("tab");
    assert_eq!(
        pal_app.link_edit_prompt.as_ref().unwrap().field,
        LinkEditField::Target
    );
    pal_app.handle_key("ctrl+u");
    assert_eq!(pal_app.link_edit_prompt.as_ref().unwrap().target, "");
    press_backspace(&mut pal_app);
    assert_eq!(pal_app.link_edit_prompt.as_ref().unwrap().target, "");
    assert_eq!(
        pal_app.link_edit_prompt.as_ref().unwrap().label,
        label_before
    );
    assert_eq!(
        pal_app.document_bytes(),
        "See [Caf\u{65}\u{301}](https://example.test)\n".as_bytes()
    );
}
