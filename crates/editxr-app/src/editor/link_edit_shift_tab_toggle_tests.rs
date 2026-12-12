//! R1077-253-LEST-01..03: Shift+Tab and `BackTab` toggle between Label and Target in Edit Link.

use std::ops::Range;
use std::path::Path;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::history::HistoryIntent;
use editxr_core::state::DocumentKey;
use editxr_document::{BufferRevision, History};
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
    assert!(!app.command_palette.is_open());
    assert!(app.link_edit_prompt.is_some());
}

fn open_same_path_app(path: &Path) -> EditorApp {
    let (session, doc) = crate::session::Session::open(path).unwrap();
    let opts = crate::cli::OpenOptions {
        path: path.to_path_buf(),
        readonly: false,
        line: None,
        workspace_root: None,
    };
    EditorApp::new(session, &doc, &opts)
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
    scroll: usize,
    history: History,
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
        scroll: app.scroll_offset,
        history: app.editor_state.document.history().clone(),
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

// mutant: omit "backtab" or omit "shift+tab" from the field-toggle arm in EditorApp::handle_link_edit_key.
// traceability: untraced - R1077-253-LEST-01 (#253) Decoded BackTab ("backtab") and Shift+Tab ("shift+tab") (Press and Repeat) toggle prompt.field between LinkEditField::Label and LinkEditField::Target identically to Tab, while Release decodes to None; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1077_253_lest_01_backtab_and_shift_tab_toggle_focus_like_tab_press_and_repeat() {
    assert_eq!(
        decode_key(KeyCode::BackTab, KeyModifiers::NONE, KeyEventKind::Release),
        None
    );
    assert_eq!(
        decode_key(KeyCode::BackTab, KeyModifiers::SHIFT, KeyEventKind::Release),
        None
    );
    assert_eq!(
        decode_key(KeyCode::Tab, KeyModifiers::SHIFT, KeyEventKind::Release),
        None
    );

    let doc = "See [Caf\u{65}\u{301}](https://example.test/\u{754c})\n";
    let (mut app, _dir) = app_with_link(doc, 7);
    let (mut tab_twin, _tdir) = app_with_link(doc, 7);
    assert_eq!(
        app.link_edit_prompt.as_ref().map(|p| p.field),
        Some(LinkEditField::Label)
    );

    let sequence = [
        (
            KeyCode::Tab,
            KeyModifiers::SHIFT,
            KeyEventKind::Press,
            "shift+tab",
            LinkEditField::Target,
        ),
        (
            KeyCode::Tab,
            KeyModifiers::SHIFT,
            KeyEventKind::Repeat,
            "shift+tab",
            LinkEditField::Label,
        ),
        (
            KeyCode::BackTab,
            KeyModifiers::NONE,
            KeyEventKind::Press,
            "backtab",
            LinkEditField::Target,
        ),
        (
            KeyCode::BackTab,
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
            "backtab",
            LinkEditField::Label,
        ),
        (
            KeyCode::BackTab,
            KeyModifiers::NONE,
            KeyEventKind::Press,
            "backtab",
            LinkEditField::Target,
        ),
        (
            KeyCode::Tab,
            KeyModifiers::SHIFT,
            KeyEventKind::Press,
            "shift+tab",
            LinkEditField::Label,
        ),
    ];

    for (code, mods, kind, expected_key, expected_field) in sequence {
        let key = press_decoded_kind(&mut app, code, mods, kind);
        assert_eq!(key, expected_key);
        let tab_key = press_decoded_kind(&mut tab_twin, KeyCode::Tab, KeyModifiers::NONE, kind);
        assert_eq!(tab_key, "tab");

        assert_eq!(
            app.link_edit_prompt.as_ref().map(|p| p.field),
            Some(expected_field)
        );
        assert_eq!(
            app.link_edit_prompt
                .as_ref()
                .map(|p| (p.field, &p.label, &p.target, p.invalid)),
            tab_twin
                .link_edit_prompt
                .as_ref()
                .map(|p| (p.field, &p.label, &p.target, p.invalid)),
            "toggle via {expected_key} ({kind:?}) must match Tab twin"
        );
        assert_eq!(
            app.link_edit_prompt_lines(),
            tab_twin.link_edit_prompt_lines()
        );
    }
}

// mutant: commit or clear the active field on "backtab" or "shift+tab", clear prompt.invalid, or mutate document/history state in EditorApp::handle_link_edit_key.
// traceability: untraced - R1077-253-LEST-02 (#253) Toggling via Shift+Tab and BackTab keeps the Edit Link prompt open, preserves Unicode label/target strings and prompt.invalid, and leaves document bytes, revision, dirty state, caret, selection, and history unchanged; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1077_253_lest_02_toggle_preserves_open_prompt_unicode_invalid_and_document_state() {
    let doc = "See [Caf\u{65}\u{301} 漢字](https://example.test/\u{754c}/\u{1f469}\u{200d}\u{1f4bb})\nsecond line\n";
    let (mut app, dir) = create_test_app(doc);

    // Non-vacuous History equality control: equal (applied, redoable) lengths with distinct HistoryEntry contents must differ.
    let probe_path = dir.write("hist-probe.md", doc.as_bytes());
    let mut twin_a = open_same_path_app(&probe_path);
    let mut twin_b = open_same_path_app(&probe_path);
    twin_b.editor_state.document_key = twin_a.editor_state.document_key;
    for k in ["down", "!", "ctrl+z"] {
        twin_a.handle_key(k);
    }
    for k in ["down", "?", "ctrl+z"] {
        twin_b.handle_key(k);
    }
    open_link_edit(&mut twin_a, 7);
    open_link_edit(&mut twin_b, 7);
    assert_ne!(capture_state(&twin_a), capture_state(&twin_b));

    // Seed dirty document with both undo and redo entries, selection, scroll, and notification.
    app.handle_key("down");
    app.handle_key("!");
    app.handle_key("?");
    app.apply_history(HistoryIntent::Undo);
    app.scroll_offset = 1;
    open_link_edit(&mut app, 7);
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(2);
    app.notification = Some("standing notice".to_owned());

    let expected_label = "Caf\u{65}\u{301} 漢字".to_owned();
    let expected_target = "https://example.test/\u{754c}/\u{1f469}\u{200d}\u{1f4bb}".to_owned();

    // Trigger invalid label notice, then toggle across Shift+Tab and BackTab in both directions.
    app.handle_key("[");
    assert_eq!(
        app.link_edit_prompt.as_ref().and_then(|p| p.invalid),
        Some("invalid label")
    );
    let snap_before = capture_state(&app);
    assert!(!snap_before.clean);
    assert!(snap_before.history.can_undo() && snap_before.history.can_redo());

    for (code, mods, kind, want_field) in [
        (
            KeyCode::BackTab,
            KeyModifiers::NONE,
            KeyEventKind::Press,
            LinkEditField::Target,
        ),
        (
            KeyCode::BackTab,
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
            LinkEditField::Label,
        ),
        (
            KeyCode::Tab,
            KeyModifiers::SHIFT,
            KeyEventKind::Press,
            LinkEditField::Target,
        ),
        (
            KeyCode::Tab,
            KeyModifiers::SHIFT,
            KeyEventKind::Repeat,
            LinkEditField::Label,
        ),
    ] {
        press_decoded_kind(&mut app, code, mods, kind);
        let prompt = app
            .link_edit_prompt
            .as_ref()
            .expect("prompt must remain open");
        assert_eq!(prompt.field, want_field);
        assert_eq!(prompt.label, expected_label);
        assert_eq!(prompt.target, expected_target);
        assert_eq!(prompt.invalid, Some("invalid label"));
        assert_eq!(capture_state(&app), snap_before);
    }

    // Also verify invalid target state is preserved when toggling back to Label via BackTab and Shift+Tab.
    press_backtab(&mut app);
    app.handle_key(")");
    assert_eq!(
        app.link_edit_prompt.as_ref().and_then(|p| p.invalid),
        Some("invalid target")
    );
    press_shift_tab(&mut app);
    let prompt = app.link_edit_prompt.as_ref().unwrap();
    assert_eq!(prompt.field, LinkEditField::Label);
    assert_eq!(prompt.label, expected_label);
    assert_eq!(prompt.target, expected_target);
    assert_eq!(prompt.invalid, Some("invalid target"));
    assert_eq!(capture_state(&app), snap_before);
}

fn press_shift_tab(app: &mut EditorApp) {
    let key = press_decoded_kind(app, KeyCode::Tab, KeyModifiers::SHIFT, KeyEventKind::Press);
    assert_eq!(key, "shift+tab");
}

fn press_backtab(app: &mut EditorApp) {
    let key = press_decoded_kind(
        app,
        KeyCode::BackTab,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(key, "backtab");
}

// mutant: route typing after Shift+Tab or BackTab to the previous field, open a link prompt when closed, or bypass higher-priority owners.
// traceability: untraced - R1077-253-LEST-03 (#253) Typing after toggling via Shift+Tab or BackTab appends only to the newly focused field, and closed-prompt Shift+Tab/BackTab neither opens nor mutates any link prompt; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1077_253_lest_03_typing_targets_focused_field_and_closed_or_higher_owners_preserved() {
    // 1. Gherkin Scenario 1: toggle Label -> Target via Shift+Tab, type into Target; toggle Target -> Label via BackTab, type into Label; commit with Enter.
    let doc = "See [Caf\u{65}\u{301}](https://example.test/\u{754c})\n";
    let (mut app, _dir) = app_with_link(doc, 7);
    let rev0 = app.editor_state.document.revision();

    press_shift_tab(&mut app);
    assert_eq!(
        app.link_edit_prompt.as_ref().map(|p| p.field),
        Some(LinkEditField::Target)
    );
    type_text(&mut app, "/v2");
    assert_eq!(
        app.link_edit_prompt
            .as_ref()
            .map(|p| (p.label.as_str(), p.target.as_str())),
        Some(("Caf\u{65}\u{301}", "https://example.test/\u{754c}/v2"))
    );

    press_backtab(&mut app);
    assert_eq!(
        app.link_edit_prompt.as_ref().map(|p| p.field),
        Some(LinkEditField::Label)
    );
    type_text(&mut app, " Docs");
    assert_eq!(
        app.link_edit_prompt
            .as_ref()
            .map(|p| (p.label.as_str(), p.target.as_str())),
        Some(("Caf\u{65}\u{301} Docs", "https://example.test/\u{754c}/v2"))
    );
    assert_eq!(app.document_bytes(), doc.as_bytes());

    app.handle_key("enter");
    assert!(app.link_edit_prompt.is_none());
    assert_eq!(app.editor_state.document.revision().get(), rev0.get() + 1);
    assert_eq!(
        app.document_bytes(),
        "See [Caf\u{65}\u{301} Docs](https://example.test/\u{754c}/v2)\n".as_bytes()
    );
    app.apply_history(HistoryIntent::Undo);
    assert_eq!(app.document_bytes(), doc.as_bytes());

    // 2. Gherkin Scenario 2: closed prompt ignores Shift+Tab and BackTab in try_link_edit_key and remains closed under handle_key.
    assert!(!app.try_link_edit_key("shift+tab") && !app.try_link_edit_key("backtab"));
    let (closed_bytes, closed_rev) = (app.document_bytes(), app.editor_state.document.revision());
    press_shift_tab(&mut app);
    assert!(app.link_edit_prompt.is_none());
    press_backtab(&mut app);
    assert!(app.link_edit_prompt.is_none());
    assert_eq!(
        (app.document_bytes(), app.editor_state.document.revision()),
        (closed_bytes, closed_rev)
    );

    // 3. Higher-priority owner (Command Palette) shields open Edit Link prompt from Shift+Tab and BackTab.
    open_link_edit(&mut app, 7);
    assert_eq!(
        app.link_edit_prompt.as_ref().map(|p| p.field),
        Some(LinkEditField::Label)
    );
    app.open_command_palette();
    press_shift_tab(&mut app);
    press_backtab(&mut app);
    assert!(app.command_palette.is_open());
    assert_eq!(
        app.link_edit_prompt.as_ref().map(|p| p.field),
        Some(LinkEditField::Label),
        "higher-priority Command Palette must shield Edit Link field focus"
    );
    app.handle_key("esc");
    assert!(!app.command_palette.is_open());
    press_backtab(&mut app);
    assert_eq!(
        app.link_edit_prompt.as_ref().map(|p| p.field),
        Some(LinkEditField::Target)
    );
}
