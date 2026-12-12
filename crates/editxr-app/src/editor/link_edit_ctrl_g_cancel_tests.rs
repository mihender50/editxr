//! R1073-253-LECG-01..03: Ctrl+G cancels the Edit Link prompt in both Label and Target
//! fields with Escape-equivalent notice and cleanup, preserves editor state and history,
//! and keeps closed-prompt and higher-priority Ctrl+G routing intact.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::*;

#[derive(Debug, PartialEq, Eq)]
struct LinkEditSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    scroll: usize,
    undo_depth: usize,
    redo_depth: usize,
    notification: Option<String>,
    prompt_open: bool,
}

fn snapshot(app: &EditorApp) -> LinkEditSnapshot {
    LinkEditSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        saved_revision: app.editor_state.document.saved_revision().get(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        scroll: app.scroll_offset,
        undo_depth: app.editor_state.document.history().applied().len(),
        redo_depth: app.editor_state.document.history().redoable().len(),
        notification: app.notification.clone(),
        prompt_open: app.link_edit_prompt.is_some(),
    }
}

fn type_text(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        if ch == ' ' {
            app.handle_key("space");
        } else {
            app.handle_key(&ch.to_string());
        }
    }
}

fn open_edit_link(app: &mut EditorApp, caret: usize) {
    app.cursor_row = 0;
    app.cursor_col = caret;
    app.open_command_palette();
    type_text(app, "Edit Existing Link");
    assert_eq!(
        app.command_palette
            .selected_command()
            .map(|command| command.id.as_str()),
        Some("link.edit"),
        "palette must expose link.edit"
    );
    app.handle_key("enter");
    assert!(!app.command_palette.is_open());
    assert!(
        app.link_edit_prompt.is_some(),
        "Edit Existing Link must open link_edit_prompt"
    );
}

fn decoded_ctrl_g(kind: KeyEventKind) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        kind,
    ));
    let Some(InputEvent::Key(key)) = decode_event(&event) else {
        panic!("expected decode_event to produce InputEvent::Key for Ctrl+G");
    };
    assert_eq!(key, "ctrl+g");
    key
}

fn decoded_esc() -> String {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Esc,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    ));
    let Some(InputEvent::Key(key)) = decode_event(&event) else {
        panic!("expected decode_event to produce InputEvent::Key for Esc");
    };
    assert_eq!(key, "esc");
    key
}

// mutant: crates/editxr-app/src/editor.rs::handle_link_edit_key (ignoring "ctrl+g" or committing the pending link on "ctrl+g" fails this test).
// traceability: untraced - R1073-253-LECG-01 (#253) decoded Ctrl+G (Press and Repeat) cancels Edit Link in both Label and Target fields with Escape-equivalent notice and without committing edits.
#[test]
fn r1073_253_lecg_01_ctrl_g_cancels_both_label_and_target_fields_like_esc() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None
    );

    let original = "Read [Docs](https://example.test)\n";
    let esc_key = decoded_esc();

    for target_field in [false, true] {
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            let cancel_key = decoded_ctrl_g(kind);
            let (mut alias_app, _alias_dir) = create_test_app(original);
            let (mut ref_app, _ref_dir) = create_test_app(original);

            for app in [&mut alias_app, &mut ref_app] {
                open_edit_link(app, 8);
                if target_field {
                    app.handle_key("tab");
                    app.handle_key("ctrl+u");
                    type_text(app, "https://edited.example/path");
                    assert_eq!(
                        app.link_edit_prompt.as_ref().map(|p| p.field),
                        Some(LinkEditField::Target)
                    );
                } else {
                    app.handle_key("ctrl+u");
                    type_text(app, "Guide");
                    assert_eq!(
                        app.link_edit_prompt.as_ref().map(|p| p.field),
                        Some(LinkEditField::Label)
                    );
                }
            }

            alias_app.handle_key(&cancel_key);
            ref_app.handle_key(&esc_key);

            assert!(
                alias_app.link_edit_prompt.is_none(),
                "Ctrl+G must dismiss Edit Link (target_field={target_field})"
            );
            assert_eq!(
                alias_app.notification.as_deref(),
                Some("Edit Link cancelled")
            );
            assert_eq!(alias_app.document_bytes(), original.as_bytes());
            assert_eq!(
                snapshot(&alias_app),
                snapshot(&ref_app),
                "Ctrl+G cancellation state must match Esc (target_field={target_field})"
            );
        }
    }
}

// mutant: crates/editxr-app/src/editor.rs::handle_link_edit_key (committing pending edits on "ctrl+g" or ignoring "ctrl+g" fails this test).
// traceability: untraced - R1073-253-LECG-02 (#253) Ctrl+G cancellation preserves source bytes, revision, caret, selection, and undo/redo history across valid, edited, and invalid field buffers without opening a URL or inserting an image.
#[test]
fn r1073_253_lecg_02_ctrl_g_preserves_document_history_and_discards_invalid_buffers() {
    let cancel_key = decoded_ctrl_g(KeyEventKind::Press);

    for scenario in ["valid_edit", "invalid_label", "invalid_target"] {
        let (mut app, _dir) = create_test_app("Read [Docs](https://example.test)\nsecond line\n");
        // Seed both undo and redo history on line 1 while preserving line 0 link.
        app.handle_key("down");
        app.handle_key("!");
        app.handle_key("?");
        app.handle_key("ctrl+z");
        app.cursor_row = 0;
        app.cursor_col = 8;
        app.clear_selection();
        app.notification = None;

        let before = snapshot(&app);
        assert!(before.undo_depth > 0);
        assert!(before.redo_depth > 0);
        assert_eq!(before.selection, (None, None));

        open_edit_link(&mut app, 8);
        match scenario {
            "valid_edit" => {
                app.handle_key("ctrl+u");
                type_text(&mut app, "Updated");
            }
            "invalid_label" => {
                app.handle_key("[");
                assert!(app
                    .link_edit_prompt
                    .as_ref()
                    .and_then(|p| p.invalid)
                    .is_some());
            }
            "invalid_target" => {
                app.handle_key("tab");
                app.handle_key("ctrl+u");
                type_text(&mut app, "javascript:alert");
                app.handle_key(")");
                assert!(app
                    .link_edit_prompt
                    .as_ref()
                    .and_then(|p| p.invalid)
                    .is_some());
            }
            _ => unreachable!(),
        }

        app.handle_key(&cancel_key);

        assert!(app.link_edit_prompt.is_none(), "{scenario}");
        assert_eq!(
            app.notification.as_deref(),
            Some("Edit Link cancelled"),
            "{scenario}"
        );
        assert_eq!(app.document_bytes(), before.bytes, "{scenario}");
        assert_eq!(
            app.editor_state.document.revision().get(),
            before.revision,
            "{scenario}"
        );
        assert_eq!(
            app.editor_state.document.saved_revision().get(),
            before.saved_revision,
            "{scenario}"
        );
        assert_eq!((app.cursor_row, app.cursor_col), before.caret, "{scenario}");
        assert_eq!(
            (app.selection_anchor_row, app.selection_anchor_col),
            before.selection,
            "{scenario}"
        );
        assert_eq!(app.scroll_offset, before.scroll, "{scenario}");
        assert_eq!(
            app.editor_state.document.history().applied().len(),
            before.undo_depth,
            "{scenario}"
        );
        assert_eq!(
            app.editor_state.document.history().redoable().len(),
            before.redo_depth,
            "{scenario}"
        );
    }
}

// mutant: crates/editxr-app/src/editor.rs::try_link_edit_key (swallowing "ctrl+g" when link_edit_prompt is None breaks closed-prompt and Insert Image controls).
// traceability: untraced - R1073-253-LECG-03 (#253) closed Edit Link returns false for Ctrl+G and preserves the ordinary Insert Image Ctrl+G route and higher-priority owners.
#[test]
fn r1073_253_lecg_03_closed_prompt_and_higher_owners_preserve_ctrl_g_route() {
    let cancel_key = decoded_ctrl_g(KeyEventKind::Press);

    // 1. Closed Edit Link: direct handler returns false without changing state.
    let (mut closed_app, _closed_dir) = create_test_app("Read [Docs](https://example.test)\n");
    closed_app.notification = Some("keep-notice".into());
    let closed_before = snapshot(&closed_app);
    assert!(
        !closed_app.try_link_edit_key(&cancel_key),
        "closed Edit Link must not consume ctrl+g"
    );
    assert_eq!(snapshot(&closed_app), closed_before);

    // 2. Gherkin Scenario 2: closed Edit Link preserves ordinary Insert Image Ctrl+G route
    //    (matching Ctrl+Shift+I rather than assuming a no-op).
    let (mut fallback_app, _fallback_dir) =
        create_test_app("Read [Docs](https://example.test)\nsecond line\n");
    let (mut primary_app, _primary_dir) =
        create_test_app("Read [Docs](https://example.test)\nsecond line\n");
    let _ = fallback_app.render_frame(80, 24);
    let _ = primary_app.render_frame(80, 24);
    fallback_app.cursor_row = 1;
    primary_app.cursor_row = 1;

    fallback_app.handle_key(&cancel_key);
    primary_app.handle_key("ctrl+shift+i");

    assert!(fallback_app.link_edit_prompt.is_none());
    assert_eq!(fallback_app.document_bytes(), primary_app.document_bytes());
    assert!(
        String::from_utf8(fallback_app.document_bytes())
            .expect("UTF-8")
            .contains("![image]("),
        "closed-prompt Ctrl+G must run Insert Image"
    );
    assert_eq!(
        fallback_app.editor_state.document.revision(),
        primary_app.editor_state.document.revision()
    );
    assert_eq!(fallback_app.notification, primary_app.notification);

    // 3. Higher-priority owner active (Command Palette over Edit Link):
    //    Ctrl+G stays with the palette and leaves Edit Link intact underneath.
    let (mut pal_app, _pal_dir) = create_test_app("Read [Docs](https://example.test)\n");
    open_edit_link(&mut pal_app, 8);
    pal_app.open_command_palette();
    pal_app.command_palette.set_query("Edit");
    let pal_bytes = pal_app.document_bytes();
    let pal_rev = pal_app.editor_state.document.revision().get();

    pal_app.handle_key(&cancel_key);

    // r1074-253-palette-ctrl-g-cancel: Command Palette cancels on Ctrl+G while shielding Edit Link underneath.
    assert!(!pal_app.command_palette.is_open());
    assert_eq!(pal_app.command_palette.query(), "");
    assert!(
        pal_app.link_edit_prompt.is_some(),
        "higher-priority palette must shield Edit Link from Ctrl+G"
    );
    assert_eq!(pal_app.document_bytes(), pal_bytes);
    assert_eq!(pal_app.editor_state.document.revision().get(), pal_rev);
}
