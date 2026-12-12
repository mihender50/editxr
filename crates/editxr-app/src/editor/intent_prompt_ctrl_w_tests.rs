//! R1076-253-IPCW-01..04: Intent input Ctrl+W deletes trailing whitespace clusters
//! and the preceding maximal run of non-whitespace clusters without splitting
//! combining/ZWJ/multibyte clusters, keeps empty/whitespace-only prompts active,
//! preserves document/history/selection/tab state, and retains closed-prompt tab-close
//! and higher-owner routing.

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::{EditorApp, ExitPhase, InputEvent};

fn decode_key_kind(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> Option<String> {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    match decode_event(&event) {
        Some(InputEvent::Key(name)) => Some(name),
        _ => None,
    }
}

fn decode_key(code: KeyCode, modifiers: KeyModifiers) -> String {
    decode_key_kind(code, modifiers, KeyEventKind::Press)
        .unwrap_or_else(|| panic!("expected decode_event Key for {code:?} {modifiers:?}"))
}

fn send_char(app: &mut EditorApp, ch: char) {
    let key = decode_key(KeyCode::Char(ch), KeyModifiers::NONE);
    app.handle_key(&key);
}

fn send_text(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        send_char(app, ch);
    }
}

fn send_ctrl_w(app: &mut EditorApp, kind: KeyEventKind) {
    let key = decode_key_kind(KeyCode::Char('w'), KeyModifiers::CONTROL, kind)
        .expect("Press/Repeat Ctrl+W must decode to ctrl+w");
    assert_eq!(key, "ctrl+w");
    app.handle_key(&key);
}

fn open_from_palette(app: &mut EditorApp, path: &Path) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query("open document");
    app.handle_key("enter");
    for ch in path.to_str().unwrap().chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
    assert_eq!(
        app.session.resolved_path(),
        std::fs::canonicalize(path).unwrap(),
        "validated File Open must activate the chosen document"
    );
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IntentStateSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    dirty: bool,
    path: PathBuf,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    undo_len: usize,
    redo_len: usize,
    active_tab: usize,
    parked_tabs: usize,
}

fn snapshot(app: &EditorApp) -> IntentStateSnapshot {
    IntentStateSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        saved_revision: app.editor_state.document.saved_revision().get(),
        dirty: !app.editor_state.document.is_clean(),
        path: app.session.resolved_path().to_path_buf(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        undo_len: app.editor_state.document.history().applied().len(),
        redo_len: app.editor_state.document.history().redoable().len(),
        active_tab: app.tabs.active,
        parked_tabs: app.tabs.parked.len(),
    }
}

// mutant: crates/editxr-app/src/editor.rs::handle_intent_input_key (M1 ignoring "ctrl+w", M2 clearing the whole prompt buffer, or M3 submitting/closing on "ctrl+w" fails this test).
// traceability: untraced - R1076-253-IPCW-01 R1076-253-IPCW-03 (#253) Ctrl+W in active Intent input removes trailing whitespace clusters and the preceding non-whitespace word while preserving prefix, active prompt, document, history, selection, and tabs.
#[test]
fn r1076_253_ipcw_01_03_delete_preceding_word_and_preserve_document_and_tab_state() {
    assert_eq!(
        decode_key_kind(
            KeyCode::Char('w'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release
        ),
        None,
        "Release Ctrl+W must be ignored by decode_event"
    );
    assert_eq!(
        decode_key_kind(
            KeyCode::Char('w'),
            KeyModifiers::CONTROL,
            KeyEventKind::Press
        ),
        Some("ctrl+w".to_string())
    );
    assert_eq!(
        decode_key_kind(
            KeyCode::Char('w'),
            KeyModifiers::CONTROL,
            KeyEventKind::Repeat
        ),
        Some("ctrl+w".to_string())
    );

    let initial = "- Item A: 10\n- Item B: 20\n";
    let (mut app, dir) = create_test_app(initial);
    let _ = app.render_frame(80, 24);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }

    // Open a second tab and switch back so we can prove Ctrl+W in Intent input never closes or switches tabs.
    let second = dir.write("second.md", b"Second tab\n");
    open_from_palette(&mut app, &second);
    assert_eq!(app.tabs.parked.len(), 1);
    app.handle_key("ctrl+page-up");
    assert_eq!(app.tabs.active, 0);

    // Seed dirty state, non-empty undo and redo history, mid-line caret, and selection.
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    assert!(!app.editor_state.document.is_clean());
    assert!(!app.editor_state.document.history().applied().is_empty());
    assert!(!app.editor_state.document.history().redoable().is_empty());
    app.cursor_row = 1;
    app.cursor_col = 4;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(2);

    let before = snapshot(&app);

    // Open Intent prompt via decoded Ctrl+I.
    let ctrl_i = decode_key(KeyCode::Char('i'), KeyModifiers::CONTROL);
    assert_eq!(ctrl_i, "ctrl+i");
    app.handle_key(&ctrl_i);
    assert!(app.intent_input_active);

    // Gherkin Scenario 1: Given intent input "alpha beta  " (alpha + space + beta + two spaces)
    send_text(&mut app, "alpha beta  ");
    assert_eq!(app.intent_prompt_buffer, "alpha beta  ");
    assert_eq!(
        app.notification.as_deref(),
        Some("Intent prompt: alpha beta  █")
    );

    // When decoded Ctrl+W is dispatched through handle_key
    send_ctrl_w(&mut app, KeyEventKind::Press);

    // Then only beta and its trailing spaces disappear and alpha plus its separator remains, with the prompt still open
    assert!(
        app.intent_input_active,
        "Intent prompt must remain open after Ctrl+W"
    );
    assert_eq!(
        app.intent_prompt_buffer, "alpha ",
        "Ctrl+W must remove trailing spaces and 'beta', leaving 'alpha '"
    );
    assert_eq!(
        app.notification.as_deref(),
        Some("Intent prompt: alpha █"),
        "Prompt notification must reflect remaining 'alpha ' text"
    );
    assert!(
        app.consent_preview.is_none(),
        "Ctrl+W must never submit intent or stage consent preview"
    );
    assert!(
        app.exit_phase == ExitPhase::Editing && !app.should_quit(),
        "Ctrl+W inside Intent prompt must never trigger tab close or quit"
    );
    assert_eq!(
        snapshot(&app),
        before,
        "Ctrl+W must preserve document bytes, revision, dirty state, path, caret, selection, history, and tabs"
    );

    // Second Ctrl+W removes the remaining word "alpha" and its trailing space, leaving an empty open prompt.
    send_ctrl_w(&mut app, KeyEventKind::Repeat);
    assert!(app.intent_input_active);
    assert_eq!(app.intent_prompt_buffer, "");
    assert_eq!(app.notification.as_deref(), Some("Intent prompt: █"));
    assert_eq!(snapshot(&app), before);

    // Multi-word with non-ASCII Unicode whitespace separators (NBSP \u{00a0} and ideographic space \u{3000}):
    send_text(&mut app, "first  second\u{00a0}\u{3000}third   ");
    send_ctrl_w(&mut app, KeyEventKind::Press);
    assert_eq!(app.intent_prompt_buffer, "first  second\u{00a0}\u{3000}");
    assert_eq!(
        app.notification.as_deref(),
        Some("Intent prompt: first  second\u{00a0}\u{3000}█")
    );
    send_ctrl_w(&mut app, KeyEventKind::Press);
    assert_eq!(app.intent_prompt_buffer, "first  ");
    assert_eq!(app.notification.as_deref(), Some("Intent prompt: first  █"));
    assert_eq!(snapshot(&app), before);
}

// mutant: crates/editxr-app/src/editor.rs::handle_intent_input_key (M2 splitting a combining/ZWJ cluster or treating a space+combining-mark cluster as whitespace, or M3 closing on empty/whitespace-only input fails this test).
// traceability: untraced - R1076-253-IPCW-01 R1076-253-IPCW-02 (#253) Ctrl+W on empty or whitespace-only input yields empty active input, and preserves combining, ZWJ, CJK, and space+combining clusters without splitting.
#[test]
fn r1076_253_ipcw_02_unicode_clusters_and_empty_or_whitespace_only_bounds() {
    let (mut app, _dir) = create_test_app("line one\nline two\n");
    let _ = app.render_frame(80, 24);
    let before = snapshot(&app);

    let ctrl_i = decode_key(KeyCode::Char('i'), KeyModifiers::CONTROL);
    app.handle_key(&ctrl_i);
    assert!(app.intent_input_active);

    // 1. Empty prompt: Ctrl+W keeps prompt open and empty with "Intent prompt: █".
    for _ in 0..2 {
        send_ctrl_w(&mut app, KeyEventKind::Press);
        assert!(
            app.intent_input_active,
            "Ctrl+W on empty prompt must keep prompt open"
        );
        assert_eq!(app.intent_prompt_buffer, "");
        assert_eq!(app.notification.as_deref(), Some("Intent prompt: █"));
        assert!(app.consent_preview.is_none());
        assert_eq!(snapshot(&app), before);
    }

    // 2. Whitespace-only prompt (ASCII spaces + ideographic space \u{3000}):
    //    Ctrl+W clears to empty without closing or submitting.
    send_text(&mut app, "   \u{3000}  ");
    assert_eq!(app.intent_prompt_buffer, "   \u{3000}  ");
    send_ctrl_w(&mut app, KeyEventKind::Press);
    assert!(
        app.intent_input_active,
        "Ctrl+W on whitespace-only prompt must keep prompt open"
    );
    assert_eq!(app.intent_prompt_buffer, "");
    assert_eq!(app.notification.as_deref(), Some("Intent prompt: █"));
    assert!(app.consent_preview.is_none());
    assert_eq!(snapshot(&app), before);

    // 3. Unicode words: combining mark word ("cafe\u{0301}"), ZWJ emoji word ("👨\u{200d}👩\u{200d}👧\u{200d}👦"),
    //    and CJK + multi-mark combining word ("漢字a\u{0300}\u{0301}").
    let combining_word = "cafe\u{0301}";
    let zwj_word = "👨\u{200d}👩\u{200d}👧\u{200d}👦";
    let cjk_combining_word = "漢字a\u{0300}\u{0301}";
    send_text(
        &mut app,
        &format!("keep {combining_word} {zwj_word} {cjk_combining_word}  "),
    );

    // First Ctrl+W deletes cjk_combining_word + trailing spaces, leaving ZWJ word intact.
    send_ctrl_w(&mut app, KeyEventKind::Press);
    let expected_after_1 = format!("keep {combining_word} {zwj_word} ");
    assert_eq!(app.intent_prompt_buffer, expected_after_1);
    assert_eq!(
        app.notification.as_deref(),
        Some(format!("Intent prompt: {expected_after_1}█").as_str())
    );

    // Second Ctrl+W deletes the entire ZWJ family word in one chord, leaving combining_word intact.
    send_ctrl_w(&mut app, KeyEventKind::Press);
    let expected_after_2 = format!("keep {combining_word} ");
    assert_eq!(app.intent_prompt_buffer, expected_after_2);
    assert_eq!(
        app.notification.as_deref(),
        Some(format!("Intent prompt: {expected_after_2}█").as_str())
    );

    // 4. Cluster whitespace rule (R1076-253-IPCW-01: "A cluster is whitespace only when every scalar
    //    in it is Unicode whitespace"): a space with a combining acute (" \u{0301}") is a single
    //    non-whitespace grapheme cluster, so "pre \u{0301}post" is deleted as one word without
    //    splitting the space from its combining mark.
    send_text(&mut app, "pre \u{0301}post");
    assert_eq!(
        app.intent_prompt_buffer,
        format!("{expected_after_2}pre \u{0301}post")
    );
    send_ctrl_w(&mut app, KeyEventKind::Press);
    assert_eq!(
        app.intent_prompt_buffer, expected_after_2,
        "cluster ' \\u{{0301}}' contains a non-whitespace scalar and must not act as a word separator or be split"
    );

    // Third Ctrl+W deletes combining_word ("cafe\u{0301}"), leaving "keep ".
    send_ctrl_w(&mut app, KeyEventKind::Press);
    assert_eq!(app.intent_prompt_buffer, "keep ");
    assert_eq!(app.notification.as_deref(), Some("Intent prompt: keep █"));
    assert!(app.intent_input_active);
    assert_eq!(snapshot(&app), before);
}

// mutant: crates/editxr-app/src/editor.rs::handle_intent_input_key (M3 breaking sibling Backspace/Ctrl+U/Enter/Esc arms or claiming Ctrl+W when Intent input is closed or covered fails this test).
// traceability: untraced - R1076-253-IPCW-04 (#253) Outside Intent input Ctrl+W retains tab-close and higher-owner routes while Backspace, Ctrl+U, Enter, Esc, and printable input inside Intent input remain unchanged.
#[test]
fn r1076_253_ipcw_04_outside_owners_and_sibling_prompt_keys_preserved() {
    let initial = "- Item A: 10\n- Item B: 20\n";
    let (mut app, dir) = create_test_app(initial);
    let _ = app.render_frame(80, 24);

    // 1. Sibling keys inside active Intent input: printable, Ctrl+W, Backspace, Ctrl+U, Enter, Esc.
    let ctrl_i = decode_key(KeyCode::Char('i'), KeyModifiers::CONTROL);
    app.handle_key(&ctrl_i);
    assert!(app.intent_input_active);

    send_text(&mut app, "convert to table extra");
    send_ctrl_w(&mut app, KeyEventKind::Press);
    assert_eq!(app.intent_prompt_buffer, "convert to table ");

    let backspace = decode_key(KeyCode::Backspace, KeyModifiers::NONE);
    app.handle_key(&backspace);
    assert_eq!(app.intent_prompt_buffer, "convert to table");

    let ctrl_u = decode_key(KeyCode::Char('u'), KeyModifiers::CONTROL);
    app.handle_key(&ctrl_u);
    assert!(app.intent_input_active);
    assert_eq!(app.intent_prompt_buffer, "");
    assert_eq!(app.notification.as_deref(), Some("Intent prompt: █"));

    send_text(&mut app, "convert to table");
    let enter = decode_key(KeyCode::Enter, KeyModifiers::NONE);
    app.handle_key(&enter);
    assert!(
        !app.intent_input_active,
        "Enter must close Intent input and submit"
    );
    assert!(
        app.consent_preview.is_some(),
        "Enter on a valid intent must still stage consent preview"
    );

    let esc = decode_key(KeyCode::Esc, KeyModifiers::NONE);
    app.handle_key(&esc);
    assert!(
        app.consent_preview.is_none(),
        "Esc must reject the consent preview"
    );

    // Re-open Intent input and verify Esc cancels it cleanly.
    app.handle_key(&ctrl_i);
    send_text(&mut app, "draft");
    app.handle_key(&esc);
    assert!(!app.intent_input_active);
    assert_eq!(app.intent_prompt_buffer, "");
    assert_eq!(app.notification, None);

    // 2. Higher-priority owner over Intent input (context menu opened via Shift+F10 while
    //    intent_input_active is true) and another modal owner when Intent input is closed
    //    (Command Palette): Ctrl+W must not mutate intent_prompt_buffer or close a tab.
    app.handle_key(&ctrl_i);
    send_text(&mut app, "covered words");
    app.handle_key("shift+f10");
    assert!(
        app.context_menu.is_some(),
        "Shift+F10 opens context menu above active Intent input"
    );
    send_ctrl_w(&mut app, KeyEventKind::Press);
    assert!(
        app.context_menu.is_some(),
        "context menu remains open on Ctrl+W"
    );
    assert_eq!(
        app.intent_prompt_buffer, "covered words",
        "covered Intent input buffer must remain untouched when a higher-priority owner holds input"
    );
    app.handle_key(&esc);
    assert!(app.context_menu.is_none());
    app.handle_key(&esc);
    assert!(!app.intent_input_active);

    app.open_command_palette();
    assert!(app.command_palette.is_open());
    send_ctrl_w(&mut app, KeyEventKind::Press);
    assert!(
        app.command_palette.is_open() && !app.intent_input_active && !app.should_quit(),
        "Command Palette owns Ctrl+W when Intent input is closed"
    );
    app.command_palette.close();

    // 3. Closed-prompt Ctrl+W preserves the existing tab-close route (try_tab_chord):
    //    With 2 tabs open, Ctrl+W closes the active tab; with 1 clean tab open, Ctrl+W requests quit.
    let second = dir.write("second.md", b"Second tab\n");
    open_from_palette(&mut app, &second);
    assert_eq!(app.tabs.parked.len(), 1);
    send_ctrl_w(&mut app, KeyEventKind::Press);
    assert_eq!(
        app.tabs.parked.len(),
        0,
        "closed-prompt Ctrl+W must close the active tab when multiple tabs are open"
    );
    assert!(!app.should_quit());

    send_ctrl_w(&mut app, KeyEventKind::Press);
    assert!(
        app.should_quit(),
        "closed-prompt Ctrl+W on the final clean tab must request quit"
    );
}
