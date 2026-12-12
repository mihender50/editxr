//! R1072-253-INTENT-PROMPT-BACKSPACE-GRAPHEME-01..03: Backspace in the active Intent
//! prompt removes one whole extended grapheme cluster, leaves an empty prompt active
//! without submitting or cancelling, and preserves document state and other routes.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::{EditorApp, InputEvent};

fn decode_key(code: KeyCode, modifiers: KeyModifiers) -> String {
    let event = Event::Key(KeyEvent::new(code, modifiers));
    let Some(InputEvent::Key(name)) = decode_event(&event) else {
        panic!("expected decode_event to produce InputEvent::Key for {code:?} {modifiers:?}");
    };
    name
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

fn send_backspace(app: &mut EditorApp) {
    let key = decode_key(KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(key, "backspace");
    app.handle_key(&key);
}

fn doc_text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).expect("UTF-8 fixture document")
}

// mutant: crates/editxr-app/src/editor.rs::handle_intent_input_key (keeping scalar pop, clearing the entire prompt, or cancelling/submitting on Backspace fails this test).
// traceability: untraced - R1072-253-INTENT-PROMPT-BACKSPACE-GRAPHEME-01 R1072-253-INTENT-PROMPT-BACKSPACE-GRAPHEME-03 (#253) Backspace in active Intent prompt removes the final extended grapheme cluster across ASCII, CJK, combining marks, and ZWJ emoji while preserving document state.
#[test]
fn r1072_253_intent_prompt_backspace_grapheme_01_03_removes_whole_grapheme_clusters_and_preserves_document_state(
) {
    let initial = "- Item A: 10\n- Item B: 20\n";
    let (mut app, _dir) = create_test_app(initial);
    let _ = app.render_frame(80, 24);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }

    // Seed undo and redo history, place caret mid-line on row 1, and set an active selection.
    app.handle_key("!");
    app.handle_key("ctrl+z");
    assert!(app.editor_state.document.history().can_redo());
    app.cursor_row = 1;
    app.cursor_col = 4;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(2);

    let snapshot_before = (
        app.document_bytes(),
        app.editor_state.document.revision(),
        (app.cursor_row, app.cursor_col),
        (app.selection_anchor_row, app.selection_anchor_col),
        app.editor_state.document.history().clone(),
    );

    // Open the Intent prompt through decoded Ctrl+I.
    let ctrl_i = decode_key(KeyCode::Char('i'), KeyModifiers::CONTROL);
    assert_eq!(ctrl_i, "ctrl+i");
    app.handle_key(&ctrl_i);
    assert!(app.intent_input_active);
    assert_eq!(app.intent_prompt_buffer, "");
    assert_eq!(app.notification.as_deref(), Some("Intent prompt: █"));

    // Type ASCII ("a"), CJK ("漢"), combining sequence ("e\u{0301}"),
    // multi-scalar ZWJ emoji ("👨\u{200d}👩\u{200d}👧\u{200d}👦"), and trailing ASCII ("z").
    let combining = "e\u{0301}";
    let zwj_family = "👨\u{200d}👩\u{200d}👧\u{200d}👦";
    send_text(&mut app, "a漢");
    send_text(&mut app, combining);
    send_text(&mut app, zwj_family);
    send_text(&mut app, "z");

    let full_expected = format!("a漢{combining}{zwj_family}z");
    assert_eq!(app.intent_prompt_buffer, full_expected);
    assert_eq!(
        app.notification.as_deref(),
        Some(format!("Intent prompt: {full_expected}█").as_str())
    );

    // 1. Backspace removes trailing ASCII "z".
    send_backspace(&mut app);
    let after_z = format!("a漢{combining}{zwj_family}");
    assert!(app.intent_input_active);
    assert!(app.consent_preview.is_none());
    assert_eq!(app.intent_prompt_buffer, after_z);
    assert_eq!(
        app.notification.as_deref(),
        Some(format!("Intent prompt: {after_z}█").as_str())
    );

    // 2. Backspace removes the entire 25-byte ZWJ family emoji cluster in one press.
    send_backspace(&mut app);
    let after_zwj = format!("a漢{combining}");
    assert!(app.intent_input_active);
    assert!(app.consent_preview.is_none());
    assert_eq!(
        app.intent_prompt_buffer, after_zwj,
        "one Backspace must remove the entire ZWJ emoji cluster"
    );
    assert_eq!(
        app.notification.as_deref(),
        Some(format!("Intent prompt: {after_zwj}█").as_str())
    );

    // Mid-prompt edit after ZWJ removal: type "!" then backspace it and the combining cluster.
    send_char(&mut app, '!');
    assert_eq!(app.intent_prompt_buffer, format!("{after_zwj}!"));
    send_backspace(&mut app);
    assert_eq!(app.intent_prompt_buffer, after_zwj);

    // 3. Backspace removes the entire combining cluster "e\u{0301}" (base + combining acute) in one press.
    send_backspace(&mut app);
    assert!(app.intent_input_active);
    assert!(app.consent_preview.is_none());
    assert_eq!(
        app.intent_prompt_buffer, "a漢",
        "one Backspace must remove base + combining mark together"
    );
    assert_eq!(app.notification.as_deref(), Some("Intent prompt: a漢█"));

    // 4. Backspace removes the 3-byte CJK cluster "漢".
    send_backspace(&mut app);
    assert!(app.intent_input_active);
    assert_eq!(app.intent_prompt_buffer, "a");
    assert_eq!(app.notification.as_deref(), Some("Intent prompt: a█"));

    // 5. Backspace removes the initial ASCII "a", leaving the prompt active and empty.
    send_backspace(&mut app);
    assert!(app.intent_input_active);
    assert!(app.consent_preview.is_none());
    assert_eq!(app.intent_prompt_buffer, "");
    assert_eq!(app.notification.as_deref(), Some("Intent prompt: █"));

    // Document bytes, revision, caret, selection, and history are completely untouched.
    assert_eq!(
        (
            app.document_bytes(),
            app.editor_state.document.revision(),
            (app.cursor_row, app.cursor_col),
            (app.selection_anchor_row, app.selection_anchor_col),
            app.editor_state.document.history().clone(),
        ),
        snapshot_before
    );
}

// mutant: crates/editxr-app/src/editor.rs::handle_intent_input_key (keeping scalar pop, clearing the entire prompt, or submitting/cancelling on Backspace fails this test).
// traceability: untraced - R1072-253-INTENT-PROMPT-BACKSPACE-GRAPHEME-02 R1072-253-INTENT-PROMPT-BACKSPACE-GRAPHEME-03 (#253) Backspace on an empty Intent prompt keeps it empty and active without submitting or cancelling, and preserves other prompt and editor routes.
#[test]
fn r1072_253_intent_prompt_backspace_grapheme_02_03_empty_prompt_and_other_routes_preserve_contracts(
) {
    let initial = "- Item A: 10\n- Item B: 20\n";
    let (mut app, _dir) = create_test_app(initial);
    let _ = app.render_frame(80, 24);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.cursor_row = 0;
    app.cursor_col = 6;

    let snapshot_before = (
        app.document_bytes(),
        app.editor_state.document.revision(),
        (app.cursor_row, app.cursor_col),
        (app.selection_anchor_row, app.selection_anchor_col),
        app.editor_state.document.history().clone(),
    );

    // Open Intent prompt and press decoded Backspace twice while empty.
    let ctrl_i = decode_key(KeyCode::Char('i'), KeyModifiers::CONTROL);
    app.handle_key(&ctrl_i);
    assert!(app.intent_input_active);

    for _ in 0..2 {
        send_backspace(&mut app);
        assert!(
            app.intent_input_active,
            "Backspace on empty Intent prompt must keep prompt active"
        );
        assert_eq!(app.intent_prompt_buffer, "");
        assert_eq!(app.notification.as_deref(), Some("Intent prompt: █"));
        assert!(
            app.consent_preview.is_none(),
            "Backspace must never submit or stage a consent preview"
        );
        assert_eq!(
            (
                app.document_bytes(),
                app.editor_state.document.revision(),
                (app.cursor_row, app.cursor_col),
                (app.selection_anchor_row, app.selection_anchor_col),
                app.editor_state.document.history().clone(),
            ),
            snapshot_before
        );
    }

    // Type a valid intent followed by a multi-mark combining cluster and a ZWJ emoji cluster,
    // then backspace twice so the valid intent prefix remains intact without premature submission.
    send_text(&mut app, "convert to table");
    send_text(&mut app, "a\u{0300}\u{0301}");
    send_text(&mut app, "👩\u{200d}💻");
    assert_eq!(
        app.intent_prompt_buffer,
        "convert to tablea\u{0300}\u{0301}👩\u{200d}💻"
    );

    send_backspace(&mut app);
    assert_eq!(
        app.intent_prompt_buffer, "convert to tablea\u{0300}\u{0301}",
        "first Backspace must remove the whole ZWJ technologist cluster"
    );
    assert!(app.intent_input_active);
    assert!(app.consent_preview.is_none());

    send_backspace(&mut app);
    assert_eq!(
        app.intent_prompt_buffer, "convert to table",
        "second Backspace must remove the whole multi-mark combining cluster and preserve prefix"
    );
    assert_eq!(
        app.notification.as_deref(),
        Some("Intent prompt: convert to table█")
    );
    assert!(app.intent_input_active);
    assert!(app.consent_preview.is_none());

    // Preserved Ctrl+U clears the active prompt buffer without closing the prompt.
    let ctrl_u = decode_key(KeyCode::Char('u'), KeyModifiers::CONTROL);
    app.handle_key(&ctrl_u);
    assert!(app.intent_input_active);
    assert_eq!(app.intent_prompt_buffer, "");
    assert_eq!(app.notification.as_deref(), Some("Intent prompt: █"));

    // Preserved Esc cancels and closes the prompt.
    let esc = decode_key(KeyCode::Esc, KeyModifiers::NONE);
    app.handle_key(&esc);
    assert!(!app.intent_input_active);
    assert_eq!(app.intent_prompt_buffer, "");
    assert_eq!(app.notification, None);

    // Preserved Enter submits a non-empty prompt and opens the consent preview.
    app.handle_key(&ctrl_i);
    send_text(&mut app, "convert to table");
    let enter = decode_key(KeyCode::Enter, KeyModifiers::NONE);
    app.handle_key(&enter);
    assert!(!app.intent_input_active);
    assert!(app.consent_preview.is_some());
    app.handle_key(&esc);
    assert!(app.consent_preview.is_none());

    // When the Intent prompt is closed, Backspace edits the document at the caret as usual.
    assert_eq!(doc_text(&app), initial);
    send_backspace(&mut app);
    assert_eq!(doc_text(&app), "- Ite A: 10\n- Item B: 20\n");
}
