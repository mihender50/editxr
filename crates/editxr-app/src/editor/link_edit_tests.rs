use super::tests::create_test_app;
use super::*;
use editxr_core::history::HistoryIntent;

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
        "the palette must expose the edit-existing-link route"
    );
    app.handle_key("enter");
    assert!(
        !app.command_palette.is_open(),
        "Edit Existing Link must dispatch to its form"
    );
}

fn clear_field(app: &mut EditorApp, old: &str) {
    for _ in old.chars() {
        app.handle_key("backspace");
    }
}

// traceability: F-039-UBI-01 - the palette edit route uses one canonical reducer transaction and one Undo restores the original link.
// traceability: untraced - issue #426 adds app-level F-039 witnesses; the protected feature manifest is unchanged.
#[test]
fn link_edit_palette_route_commits_one_transaction_and_undo_restores_source() {
    let original = "Read [Docs](https://example.test)\n";
    let (mut app, _dir) = create_test_app(original);
    let workspace = app.editor_state.workspace_id.clone();

    open_edit_link(&mut app, 8);
    clear_field(&mut app, "Docs");
    type_text(&mut app, "Guide");
    app.handle_key("tab");
    clear_field(&mut app, "https://example.test");
    type_text(&mut app, "https://new.example/path");
    app.handle_key("enter");

    assert_eq!(app.editor_state.document.revision().get(), 1);
    assert_eq!(app.editor_state.workspace_id, workspace);
    assert_eq!(
        app.editor_state.document.rope().to_bytes(),
        b"Read [Guide](https://new.example/path)\n"
    );

    app.apply_history(HistoryIntent::Undo);
    assert_eq!(app.editor_state.document.revision().get(), 2);
    assert_eq!(
        app.editor_state.document.rope().to_bytes(),
        original.as_bytes()
    );
}

// traceability: F-039-UNW-01 - unsafe target, stale revision, and overlong label attempts preserve canonical source and revision.
// traceability: untraced - issue #426 adds app-level F-039 witnesses; the protected feature manifest is unchanged.
#[test]
fn link_edit_rejections_preserve_source_revision_and_workspace() {
    let original = "Read [Docs](https://example.test)\n";
    let (mut unsafe_app, _dir) = create_test_app(original);
    let workspace = unsafe_app.editor_state.workspace_id.clone();
    open_edit_link(&mut unsafe_app, 8);
    unsafe_app.handle_key("tab");
    clear_field(&mut unsafe_app, "https://example.test");
    type_text(&mut unsafe_app, "javascript:alert");
    unsafe_app.handle_key("enter");
    assert_eq!(unsafe_app.editor_state.document.revision().get(), 0);
    assert_eq!(unsafe_app.editor_state.workspace_id, workspace);
    assert_eq!(
        unsafe_app.editor_state.document.rope().to_bytes(),
        original.as_bytes()
    );
    assert!(unsafe_app
        .notification
        .as_deref()
        .is_some_and(|message| message.contains("scheme")));

    let (mut stale_app, _dir) = create_test_app(original);
    open_edit_link(&mut stale_app, 8);
    assert!(stale_app.commit_replace(0, 0, "!", "linkedit-test"));
    stale_app.handle_key("tab");
    stale_app.handle_key("enter");
    assert_eq!(stale_app.editor_state.document.revision().get(), 1);
    assert_eq!(
        stale_app.editor_state.document.rope().to_bytes(),
        b"!Read [Docs](https://example.test)\n"
    );
    assert!(stale_app
        .notification
        .as_deref()
        .is_some_and(|message| message.contains("changed")));

    let (mut workspace_app, _dir) = create_test_app(original);
    open_edit_link(&mut workspace_app, 8);
    workspace_app.editor_state.workspace_id = Some("replacement-workspace".into());
    workspace_app.handle_key("enter");
    assert_eq!(workspace_app.editor_state.document.revision().get(), 0);
    assert_eq!(
        workspace_app.editor_state.document.rope().to_bytes(),
        original.as_bytes()
    );
    assert_eq!(
        workspace_app.editor_state.workspace_id.as_deref(),
        Some("replacement-workspace")
    );
    assert!(workspace_app
        .notification
        .as_deref()
        .is_some_and(|message| message.contains("changed")));

    let (mut bounded_app, _dir) = create_test_app(original);
    open_edit_link(&mut bounded_app, 8);
    clear_field(&mut bounded_app, "Docs");
    type_text(&mut bounded_app, &"a".repeat(256));
    bounded_app.handle_key("a");
    assert_eq!(bounded_app.editor_state.document.revision().get(), 0);
    assert!(bounded_app
        .notification
        .as_deref()
        .is_some_and(|message| message.contains("256")));
}

// traceability: F-039-UNW-01 - no-link, readonly, and Markdown-delimiter cases are refused before a canonical mutation.
// traceability: untraced - issue #426 adds app-level F-039 witnesses; the protected feature manifest is unchanged.
#[test]
fn link_edit_palette_refuses_missing_link_readonly_and_unsafe_label() {
    let (mut missing_app, _dir) = create_test_app("plain text\n");
    open_edit_link(&mut missing_app, 0);
    assert_eq!(missing_app.editor_state.document.revision().get(), 0);
    assert!(missing_app
        .notification
        .as_deref()
        .is_some_and(|message| message.contains("no link")));

    let (mut readonly_app, _dir) = create_test_app("Read [Docs](https://example.test)\n");
    readonly_app.readonly = true;
    open_edit_link(&mut readonly_app, 8);
    assert_eq!(readonly_app.editor_state.document.revision().get(), 0);
    assert_eq!(
        readonly_app.editor_state.document.rope().to_bytes(),
        b"Read [Docs](https://example.test)\n"
    );
    assert!(readonly_app
        .notification
        .as_deref()
        .is_some_and(|message| message.contains("read-only")));

    let (mut label_app, _dir) = create_test_app("Read [Docs](https://example.test)\n");
    open_edit_link(&mut label_app, 8);
    clear_field(&mut label_app, "Docs");
    type_text(&mut label_app, "bad]");
    label_app.handle_key("enter");
    assert_eq!(label_app.editor_state.document.revision().get(), 0);
    assert_eq!(
        label_app.editor_state.document.rope().to_bytes(),
        b"Read [Docs](https://example.test)\n"
    );
    assert!(label_app
        .notification
        .as_deref()
        .is_some_and(|message| message.contains("label")));

    let (mut exact_label_app, _dir) = create_test_app("Read [Docs](https://example.test)\n");
    open_edit_link(&mut exact_label_app, 8);
    clear_field(&mut exact_label_app, "Docs");
    let label = "a".repeat(256);
    type_text(&mut exact_label_app, &label);
    exact_label_app.handle_key("enter");
    assert_eq!(exact_label_app.editor_state.document.revision().get(), 1);
    assert!(
        String::from_utf8_lossy(&exact_label_app.editor_state.document.rope().to_bytes())
            .contains(&format!("[{label}]"))
    );
}

// traceability: F-039-UBI-01 - Unicode is retained while UTF-8 byte limits are enforced atomically.
// traceability: untraced - issue #426 adds app-level F-039 witnesses; the protected feature manifest is unchanged.
#[test]
fn link_edit_accepts_unicode_and_refuses_target_over_byte_limit() {
    let original = "Read [Docs](https://example.test)\n";
    let (mut unicode_app, _dir) = create_test_app(original);
    open_edit_link(&mut unicode_app, 8);
    clear_field(&mut unicode_app, "Docs");
    type_text(&mut unicode_app, "設計");
    unicode_app.handle_key("tab");
    clear_field(&mut unicode_app, "https://example.test");
    let target = format!("https://{}", "a".repeat(512 - "https://".len()));
    type_text(&mut unicode_app, &target);
    unicode_app.handle_key("enter");
    assert_eq!(unicode_app.editor_state.document.revision().get(), 1);
    assert_eq!(
        unicode_app.editor_state.document.rope().to_bytes(),
        format!("Read [設計]({target})\n").as_bytes()
    );

    let (mut bounded_app, _dir) = create_test_app(original);
    open_edit_link(&mut bounded_app, 8);
    bounded_app.handle_key("tab");
    clear_field(&mut bounded_app, "https://example.test");
    let below_limit_target = format!("https://{}", "a".repeat(511 - "https://".len()));
    type_text(&mut bounded_app, &below_limit_target);
    bounded_app.handle_key("enter");
    assert_eq!(bounded_app.editor_state.document.revision().get(), 1);

    let (mut over_limit_app, _dir) = create_test_app(original);
    open_edit_link(&mut over_limit_app, 8);
    over_limit_app.handle_key("tab");
    clear_field(&mut over_limit_app, "https://example.test");
    type_text(&mut over_limit_app, &format!("https://{}", "a".repeat(512)));
    over_limit_app.handle_key("enter");
    assert_eq!(over_limit_app.editor_state.document.revision().get(), 0);
    assert_eq!(
        over_limit_app.editor_state.document.rope().to_bytes(),
        original.as_bytes()
    );
    assert!(over_limit_app
        .notification
        .as_deref()
        .is_some_and(|message| message.contains("target")));
}

// traceability: F-039-UNW-01 - cancel and non-single-cursor/selection preconditions never publish edits;
// traceability: untraced - issue #426 adds app-level F-039 witnesses; the protected feature manifest is unchanged.
#[test]
fn link_edit_cancel_selection_and_multicursor_refuse_without_source_change() {
    let original = "Read [Docs](https://example.test)\nsecond line\n";
    let (mut cancelled, _dir) = create_test_app(original);
    open_edit_link(&mut cancelled, 8);
    cancelled.handle_key("esc");
    assert_eq!(cancelled.editor_state.document.revision().get(), 0);
    assert_eq!(
        cancelled.editor_state.document.rope().to_bytes(),
        original.as_bytes()
    );
    assert!(cancelled.link_edit_prompt.is_none());

    let (mut selected, _dir) = create_test_app(original);
    selected.selection_anchor_row = Some(0);
    open_edit_link(&mut selected, 8);
    assert!(selected.link_edit_prompt.is_none());
    assert_eq!(selected.editor_state.document.revision().get(), 0);
    assert!(selected
        .notification
        .as_deref()
        .is_some_and(|message| message.contains("selection")));

    let (mut multi, _dir) = create_test_app(original);
    multi.add_cursor_below();
    assert!(multi.has_secondary_cursors());
    open_edit_link(&mut multi, 8);
    assert!(multi.link_edit_prompt.is_none());
    assert_eq!(multi.editor_state.document.revision().get(), 0);
    assert_eq!(
        multi.editor_state.document.rope().to_bytes(),
        original.as_bytes()
    );
    assert!(multi
        .notification
        .as_deref()
        .is_some_and(|message| message.contains("selection")));
}

// traceability: untraced - R1062-253-LECU-01 R1062-253-LECU-02 Ctrl+U clears the active Label or Target field without touching the other field
// mutant: crates/editxr-app/src/editor.rs::handle_link_edit_key (clearing both fields or popping only one char on ctrl+u fails r1062_253_lecu_01_04_ctrl_u_clears_active_field_and_keeps_other_field_and_document)
#[test]
fn r1062_253_lecu_01_04_ctrl_u_clears_active_field_and_keeps_other_field_and_document() {
    let original = "Read [Old Label](https://old.example/path)\n";
    let (mut app, _dir) = create_test_app(original);
    let rev_before = app.editor_state.document.revision();

    open_edit_link(&mut app, 8);
    assert_eq!(
        app.link_edit_prompt_lines(),
        vec![
            "Edit Existing Link",
            "Label*: Old Label",
            "Target: https://old.example/path",
            "Tab switches field · Enter applies · Esc cancels",
        ]
    );

    app.handle_key("ctrl+u");
    assert_eq!(
        app.link_edit_prompt_lines(),
        vec![
            "Edit Existing Link",
            "Label*: ",
            "Target: https://old.example/path",
            "Tab switches field · Enter applies · Esc cancels",
        ]
    );
    assert_eq!(app.editor_state.document.revision(), rev_before);
    assert_eq!(
        app.editor_state.document.rope().to_bytes(),
        original.as_bytes()
    );

    type_text(&mut app, "New Guide");
    app.handle_key("tab");
    app.handle_key("ctrl+u");
    assert_eq!(
        app.link_edit_prompt_lines(),
        vec![
            "Edit Existing Link",
            "Label: New Guide",
            "Target*: ",
            "Tab switches field · Enter applies · Esc cancels",
        ]
    );

    type_text(&mut app, "https://new.example/doc");
    app.handle_key("enter");
    assert!(app.link_edit_prompt.is_none());
    assert_eq!(app.editor_state.document.revision(), rev_before.next());
    assert_eq!(
        app.editor_state.document.rope().to_bytes(),
        b"Read [New Guide](https://new.example/doc)\n"
    );
}

// traceability: untraced - R1062-253-LECU-01 R1062-253-LECU-03 Ctrl+U clears a standing invalid-delimiter refusal and stays open on an empty field
// mutant: crates/editxr-app/src/editor.rs::handle_link_edit_key (leaving prompt.invalid set or closing link_edit_prompt on ctrl+u fails r1062_253_lecu_01_03_ctrl_u_clears_invalid_state_and_empty_ctrl_u_keeps_prompt_open)
#[test]
fn r1062_253_lecu_01_03_ctrl_u_clears_invalid_state_and_empty_ctrl_u_keeps_prompt_open() {
    let original = "Read [Old Label](https://old.example/path)\n";
    let (mut app, _dir) = create_test_app(original);

    open_edit_link(&mut app, 8);
    app.handle_key("[");
    assert!(app
        .link_edit_prompt
        .as_ref()
        .is_some_and(|p| p.invalid.is_some()));
    assert!(app.notification.is_some());

    app.handle_key("ctrl+u");
    assert!(app
        .link_edit_prompt
        .as_ref()
        .is_some_and(|p| p.label.is_empty()
            && p.target == "https://old.example/path"
            && p.invalid.is_none()));
    assert!(app.notification.is_none());

    // Second Ctrl+U on an already empty field keeps the prompt open on Label without cancelling or committing.
    app.handle_key("ctrl+u");
    assert!(app
        .link_edit_prompt
        .as_ref()
        .is_some_and(|p| p.label.is_empty() && p.field == LinkEditField::Label));

    type_text(&mut app, "Clean");
    app.handle_key("enter");
    assert_eq!(app.editor_state.document.revision().get(), 1);
    assert_eq!(
        app.editor_state.document.rope().to_bytes(),
        b"Read [Clean](https://old.example/path)\n"
    );
}

// traceability: untraced - R1062-253-LECU-04 Ctrl+U leaves document bytes, caret and buffer revision untouched while the prompt is open
// mutant: crates/editxr-app/src/editor.rs::handle_link_edit_key (closing link_edit_prompt on ctrl+u or mutating document revision before enter fails r1062_253_lecu_04_ctrl_u_preserves_document_caret_and_revision_when_cancelled)
#[test]
fn r1062_253_lecu_04_ctrl_u_preserves_document_caret_and_revision_when_cancelled() {
    let original = "Read [Docs](https://example.test)\n";
    let (mut app, _dir) = create_test_app(original);
    open_edit_link(&mut app, 8);
    let caret_before = (app.cursor_row, app.cursor_col);
    let rev_before = app.editor_state.document.revision();

    app.handle_key("ctrl+u");
    app.handle_key("tab");
    app.handle_key("ctrl+u");
    assert_eq!((app.cursor_row, app.cursor_col), caret_before);
    assert_eq!(app.editor_state.document.revision(), rev_before);
    assert_eq!(
        app.editor_state.document.rope().to_bytes(),
        original.as_bytes()
    );

    app.handle_key("esc");
    assert!(app.link_edit_prompt.is_none());
    assert_eq!((app.cursor_row, app.cursor_col), caret_before);
    assert_eq!(app.editor_state.document.revision(), rev_before);
    assert_eq!(
        app.editor_state.document.rope().to_bytes(),
        original.as_bytes()
    );
}
