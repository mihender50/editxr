//! LBC-01..03 (#426): While the Edit Link two-field prompt (`link_edit_prompt`)
//! owns input, decoded `Ctrl+[` (`"ctrl+["`, Press and Repeat) cancels it
//! identically to `Esc`, setting `link_edit_prompt = None` and
//! `notification = Some("Edit Link cancelled")` without invoking
//! `commit_link_edit`, transforming, launching, or rewriting the link, while
//! preserving canonical document bytes, revision, saved revision, dirty state,
//! undo/redo history, caret, selection, scroll, clipboard, document/path
//! identity, tabs, and modal editing mode across Label and Target fields,
//! empty/nonempty Unicode buffers, pending invalid input, and new/existing link
//! forms; and preserving printable `"["` field-specific validation/text-entry,
//! higher-priority modal and Global Stop precedence, existing Enter/Tab/Ctrl+G/C
//! controls, and closed-owner `Ctrl+[` modal Insert-to-Normal routing.

use std::path::PathBuf;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::history::HistoryIntent;
use editxr_core::state::{DirtyExit, DocumentKey, ExitPhase};
use editxr_document::{BufferRevision, History};
use editxr_terminal::decode_event;

use super::modal_editing::Mode;
use super::tests::create_test_app;
use super::*;

#[derive(Debug, PartialEq, Eq)]
struct AppStateSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    dirty: bool,
    caret: (usize, usize),
    byte_offset: usize,
    selection: (Option<usize>, Option<usize>),
    scroll: (usize, usize),
    history: History,
    notification: Option<String>,
    prompt_open: bool,
    clipboard: Option<String>,
    tabs: (usize, usize, u64),
    modal_mode: Mode,
    modal_pending: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct IdentitySnapshot {
    document_key: Option<DocumentKey>,
    workspace_id: Option<String>,
    resolved_path: PathBuf,
}

fn snapshot(app: &EditorApp) -> AppStateSnapshot {
    let revision = app.editor_state.document.revision();
    let saved_revision = app.editor_state.document.saved_revision();
    AppStateSnapshot {
        bytes: app.document_bytes(),
        revision,
        saved_revision,
        dirty: revision != saved_revision,
        caret: (app.cursor_row, app.cursor_col),
        byte_offset: app.current_byte_offset(),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        scroll: (app.scroll_offset, app.view_offsets.hscroll),
        history: app.editor_state.document.history().clone(),
        notification: app.notification.clone(),
        prompt_open: app.link_edit_prompt.is_some(),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        tabs: (app.tabs.active, app.tabs.parked.len(), app.tabs.generation),
        modal_mode: app.modal_editing.mode,
        modal_pending: app.modal_editing.pending.is_some(),
    }
}

fn identity_snapshot(app: &EditorApp) -> IdentitySnapshot {
    IdentitySnapshot {
        document_key: app.editor_state.document_key,
        workspace_id: app.editor_state.workspace_id.clone(),
        resolved_path: app.session.resolved_path().to_path_buf(),
    }
}

fn decoded_key(
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
    expected: &str,
) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    let Some(InputEvent::Key(name)) = decode_event(&event) else {
        panic!(
            "expected decode_event to produce InputEvent::Key({expected:?}) for {code:?} {modifiers:?} {kind:?}"
        );
    };
    assert_eq!(name, expected);
    name
}

fn send_key_via_loop_step(app: &mut EditorApp, key_name: &str) {
    let mut screen = Screen::default();
    let mut pending = Some(InputEvent::Key(key_name.to_owned()));
    loop_step(
        app,
        &mut screen,
        (80, 24),
        &mut |_: &Frame| Ok(()),
        &mut |_| Ok(pending.take()),
    )
    .expect("loop_step succeeds");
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

fn enable_modal_insert(app: &mut EditorApp) {
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.open_command_palette();
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    app.handle_key("enter");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    app.handle_key("i");
    assert_eq!(app.modal_editing.mode, Mode::Insert);
}

fn open_edit_link_at(app: &mut EditorApp, row: usize, col: usize) {
    app.cursor_row = row;
    app.cursor_col = col;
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

fn seed_dirty_state_with_new_and_existing_links(app: &mut EditorApp) {
    let _ = app.render_frame(80, 24);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    // Insert a newly authored link on line 1, then create redo history so both undo and redo are populated.
    app.cursor_row = 1;
    app.cursor_col = 0;
    type_text(app, "[New 🚀](https://new.example/a) ");
    app.handle_key("!");
    app.apply_history(HistoryIntent::Undo);
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());
    assert_ne!(
        app.editor_state.document.revision(),
        app.editor_state.document.saved_revision()
    );
    app.clipboard.set_internal_buffer("preserved-clipboard-426");
    app.scroll_offset = 1;
    let _ = app.render_frame(80, 24);
}

#[derive(Clone, Copy, Debug)]
enum PromptCase {
    ExistingLabelEditedUnicode,
    ExistingLabelEmpty,
    ExistingLabelInvalidDelimiter,
    ExistingTargetEditedUnicode,
    ExistingTargetEmpty,
    ExistingTargetInvalidDelimiter,
    NewLinkLabelEdited,
    NewLinkTargetEdited,
}

const ALL_CASES: [PromptCase; 8] = [
    PromptCase::ExistingLabelEditedUnicode,
    PromptCase::ExistingLabelEmpty,
    PromptCase::ExistingLabelInvalidDelimiter,
    PromptCase::ExistingTargetEditedUnicode,
    PromptCase::ExistingTargetEmpty,
    PromptCase::ExistingTargetInvalidDelimiter,
    PromptCase::NewLinkLabelEdited,
    PromptCase::NewLinkTargetEdited,
];

fn configure_prompt_case(app: &mut EditorApp, case: PromptCase) {
    match case {
        PromptCase::ExistingLabelEditedUnicode => {
            open_edit_link_at(app, 0, 8);
            app.handle_key("ctrl+u");
            type_text(app, "Guide café e\u{301} 漢字 🚀");
            assert_eq!(
                app.link_edit_prompt.as_ref().map(|p| p.field),
                Some(LinkEditField::Label)
            );
        }
        PromptCase::ExistingLabelEmpty => {
            open_edit_link_at(app, 0, 8);
            app.handle_key("ctrl+u");
            assert!(app
                .link_edit_prompt
                .as_ref()
                .is_some_and(|p| p.label.is_empty() && p.field == LinkEditField::Label));
        }
        PromptCase::ExistingLabelInvalidDelimiter => {
            open_edit_link_at(app, 0, 8);
            app.handle_key("]");
            assert_eq!(
                app.link_edit_prompt.as_ref().and_then(|p| p.invalid),
                Some("invalid label")
            );
        }
        PromptCase::ExistingTargetEditedUnicode => {
            open_edit_link_at(app, 0, 8);
            app.handle_key("tab");
            app.handle_key("ctrl+u");
            type_text(app, "https://edited.example/café-漢字");
            assert_eq!(
                app.link_edit_prompt.as_ref().map(|p| p.field),
                Some(LinkEditField::Target)
            );
        }
        PromptCase::ExistingTargetEmpty => {
            open_edit_link_at(app, 0, 8);
            app.handle_key("tab");
            app.handle_key("ctrl+u");
            assert!(app
                .link_edit_prompt
                .as_ref()
                .is_some_and(|p| p.target.is_empty() && p.field == LinkEditField::Target));
        }
        PromptCase::ExistingTargetInvalidDelimiter => {
            open_edit_link_at(app, 0, 8);
            app.handle_key("tab");
            app.handle_key(")");
            assert_eq!(
                app.link_edit_prompt.as_ref().and_then(|p| p.invalid),
                Some("invalid target")
            );
        }
        PromptCase::NewLinkLabelEdited => {
            open_edit_link_at(app, 1, 2);
            app.handle_key("ctrl+u");
            type_text(app, "Fresh Label 漢字");
            assert_eq!(
                app.link_edit_prompt.as_ref().map(|p| p.field),
                Some(LinkEditField::Label)
            );
        }
        PromptCase::NewLinkTargetEdited => {
            open_edit_link_at(app, 1, 2);
            app.handle_key("tab");
            app.handle_key("ctrl+u");
            type_text(app, "https://fresh.example/target");
            assert_eq!(
                app.link_edit_prompt.as_ref().map(|p| p.field),
                Some(LinkEditField::Target)
            );
        }
    }
}

fn assert_printable_bracket_behavior(initial: &str) {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('['),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ))),
        None,
        "terminal decoder must ignore KeyEventKind::Release for printable ["
    );

    // 1. Printable "[" in Label triggers delimiter refusal without cancelling the prompt.
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let plain_bracket = decoded_key(KeyCode::Char('['), KeyModifiers::NONE, kind, "[");
        let (mut label_app, _dir) = create_test_app(initial);
        open_edit_link_at(&mut label_app, 0, 8);
        label_app.handle_key(&plain_bracket);
        let prompt = label_app
            .link_edit_prompt
            .as_ref()
            .expect("printable [ in Label must not cancel link_edit_prompt");
        assert_eq!(prompt.field, LinkEditField::Label);
        assert_eq!(prompt.label, "Docs café");
        assert_eq!(prompt.invalid, Some("invalid label"));
        assert_eq!(
            label_app.notification.as_deref(),
            Some("Edit Link refused: unsupported Markdown delimiter or control")
        );
    }

    // 2. Printable "[" in Target appends '[' to target buffer without cancelling or setting invalid.
    let (mut target_app, _t_dir) = create_test_app(initial);
    open_edit_link_at(&mut target_app, 0, 8);
    target_app.handle_key("tab");
    target_app.handle_key("ctrl+u");
    type_text(&mut target_app, "https://");
    for (kind, expected_target) in [
        (KeyEventKind::Press, "https://["),
        (KeyEventKind::Repeat, "https://[["),
    ] {
        let plain_bracket = decoded_key(KeyCode::Char('['), KeyModifiers::NONE, kind, "[");
        target_app.handle_key(&plain_bracket);
        let prompt = target_app
            .link_edit_prompt
            .as_ref()
            .expect("printable [ in Target must not cancel link_edit_prompt");
        assert_eq!(prompt.field, LinkEditField::Target);
        assert_eq!(prompt.target, expected_target);
        assert_eq!(prompt.invalid, None);
        assert_eq!(target_app.notification, None);
    }
}

fn assert_existing_controls_and_closed_modal_route(initial: &str, ctrl_bracket_press: &str) {
    // 1. Existing Ctrl+G, Ctrl+C, Tab/Shift+Tab, and Enter controls remain intact.
    for cancel_alias in ["ctrl+g", "ctrl+c"] {
        let (mut alias_app, _a_dir) = create_test_app(initial);
        open_edit_link_at(&mut alias_app, 0, 8);
        alias_app.handle_key(cancel_alias);
        assert!(alias_app.link_edit_prompt.is_none());
        assert_eq!(
            alias_app.notification.as_deref(),
            Some("Edit Link cancelled")
        );
        assert_eq!(alias_app.document_bytes(), initial.as_bytes());
    }

    let (mut commit_app, _c_dir) = create_test_app(initial);
    open_edit_link_at(&mut commit_app, 0, 8);
    commit_app.handle_key("ctrl+u");
    type_text(&mut commit_app, "Updated");
    commit_app.handle_key("tab");
    assert_eq!(
        commit_app.link_edit_prompt.as_ref().map(|p| p.field),
        Some(LinkEditField::Target)
    );
    commit_app.handle_key("shift+tab");
    assert_eq!(
        commit_app.link_edit_prompt.as_ref().map(|p| p.field),
        Some(LinkEditField::Label)
    );
    commit_app.handle_key("tab");
    commit_app.handle_key("ctrl+u");
    type_text(&mut commit_app, "https://updated.example/doc");
    commit_app.handle_key("enter");
    assert!(commit_app.link_edit_prompt.is_none());
    assert_eq!(commit_app.notification.as_deref(), Some("Link updated"));
    assert_eq!(
        commit_app.document_bytes(),
        b"Read [Updated](https://updated.example/doc)\nsecond line\n"
    );

    // 2. Closed-owner Ctrl+[ routes to modal Insert -> Normal without triggering Edit Link cancellation.
    let (mut modal_app, _m_dir) = create_test_app(initial);
    enable_modal_insert(&mut modal_app);
    open_edit_link_at(&mut modal_app, 0, 8);
    assert_eq!(modal_app.modal_editing.mode, Mode::Insert);
    send_key_via_loop_step(&mut modal_app, ctrl_bracket_press);
    assert!(
        modal_app.link_edit_prompt.is_none(),
        "first Ctrl+[ must cancel open Edit Link prompt"
    );
    assert_eq!(
        modal_app.notification.as_deref(),
        Some("Edit Link cancelled")
    );
    assert_eq!(
        modal_app.modal_editing.mode,
        Mode::Insert,
        "cancelling Edit Link must not flip underlying modal Insert mode"
    );
    send_key_via_loop_step(&mut modal_app, ctrl_bracket_press);
    assert_eq!(
        modal_app.modal_editing.mode,
        Mode::Normal,
        "second Ctrl+[ with Edit Link closed must transition modal Insert to Normal"
    );
}

fn assert_higher_priority_owners_shield_link_edit(initial: &str, ctrl_bracket_press: &str) {
    // 1. Closed prompt direct call: try_link_edit_key("ctrl+[") returns false.
    let (mut closed_app, _closed_dir) = create_test_app(initial);
    closed_app.notification = Some("keep-notice".into());
    let closed_before = snapshot(&closed_app);
    assert!(!closed_app.try_link_edit_key(ctrl_bracket_press));
    assert_eq!(snapshot(&closed_app), closed_before);

    // 2. CommandPalette outranks open Edit Link on Ctrl+[.
    let (mut pal_app, _pal_dir) = create_test_app(initial);
    open_edit_link_at(&mut pal_app, 0, 8);
    pal_app.open_command_palette();
    pal_app.command_palette.set_query("Edit");
    pal_app.handle_key(ctrl_bracket_press);
    assert!(
        pal_app.link_edit_prompt.is_some(),
        "CommandPalette must shield underlying Edit Link prompt from Ctrl+["
    );

    // 3. DirtyExit::Prompt outranks open Edit Link on Ctrl+[.
    let (mut dirty_app, _dirty_dir) = create_test_app(initial);
    open_edit_link_at(&mut dirty_app, 0, 8);
    dirty_app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    dirty_app.handle_key(ctrl_bracket_press);
    assert!(
        dirty_app.link_edit_prompt.is_some(),
        "DirtyExit::Prompt must shield underlying Edit Link prompt from Ctrl+["
    );

    // 4. Global Stop (ctrl+shift+esc) outranks open Edit Link without cancelling or committing it.
    let (mut stop_app, _stop_dir) = create_test_app(initial);
    open_edit_link_at(&mut stop_app, 0, 8);
    let ctrl_shift_esc = decoded_key(
        KeyCode::Esc,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        KeyEventKind::Press,
        "ctrl+shift+esc",
    );
    stop_app.handle_key(&ctrl_shift_esc);
    assert!(
        stop_app.link_edit_prompt.is_some(),
        "Global Stop must not cancel or commit the open Edit Link prompt"
    );
}

// mutant: crates/editxr-app/src/editor.rs::handle_link_edit_key (M1 removing "ctrl+[" from the cancel arm or M3 consuming "ctrl+[" while leaving link_edit_prompt open fails prompt-closed and Esc-parity assertions).
// traceability: untraced - LBC-01 (#426) decoded Ctrl+[ (Press and Repeat) cancels the Edit Link two-field prompt in both Label and Target fields with Escape-equivalent notice and cleanup while Release decodes to None.
#[test]
fn lbc_01_alias_matches_escape() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('['),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None,
        "terminal decoder must ignore KeyEventKind::Release for Ctrl+["
    );

    let initial = "Read [Docs café](https://example.test/old)\nsecond line\n";
    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");

    for case in ALL_CASES {
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            let ctrl_bracket =
                decoded_key(KeyCode::Char('['), KeyModifiers::CONTROL, kind, "ctrl+[");

            let (mut alias_app, _alias_dir) = create_test_app(initial);
            let (mut esc_app, _esc_dir) = create_test_app(initial);
            seed_dirty_state_with_new_and_existing_links(&mut alias_app);
            seed_dirty_state_with_new_and_existing_links(&mut esc_app);

            configure_prompt_case(&mut alias_app, case);
            configure_prompt_case(&mut esc_app, case);
            assert!(alias_app.link_edit_prompt.is_some());
            assert!(esc_app.link_edit_prompt.is_some());

            send_key_via_loop_step(&mut alias_app, &ctrl_bracket);
            send_key_via_loop_step(&mut esc_app, &esc_key);

            assert!(
                alias_app.link_edit_prompt.is_none(),
                "Ctrl+[ ({kind:?}) must clear link_edit_prompt for {case:?}"
            );
            assert_eq!(
                alias_app.notification.as_deref(),
                Some("Edit Link cancelled"),
                "Ctrl+[ ({kind:?}) must set 'Edit Link cancelled' for {case:?}"
            );
            assert_eq!(
                snapshot(&alias_app),
                snapshot(&esc_app),
                "Ctrl+[ ({kind:?}) post-cancel snapshot must match Esc for {case:?}"
            );
        }
    }
}

// mutant: crates/editxr-app/src/editor.rs::handle_link_edit_key (M2 routing "ctrl+[" to commit_link_edit or M4 cancelling on printable "[" fails no-commit, state-preservation, and field-specific printable "[" assertions).
// traceability: untraced - LBC-02 LBC-03 (#426) cancelling Edit Link via Ctrl+[ preserves canonical bytes, revision, dirty state, undo/redo history, caret, selection, scroll, clipboard, disk identity, and modal mode while preserving printable "[", Enter/Tab/Ctrl+G/C controls, higher-priority owner shielding, and closed-owner modal Insert-to-Normal routing.
#[test]
fn lbc_02_owner_controls_and_state() {
    let initial = "Read [Docs café](https://example.test/old)\nsecond line\n";
    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");
    assert_printable_bracket_behavior(initial);

    for case in ALL_CASES {
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            let ctrl_bracket =
                decoded_key(KeyCode::Char('['), KeyModifiers::CONTROL, kind, "ctrl+[");
            let (mut app, dir) = create_test_app(initial);
            let (mut esc_twin, _esc_dir) = create_test_app(initial);
            let disk_before =
                std::fs::read(app.session.resolved_path()).expect("read initial session file");

            seed_dirty_state_with_new_and_existing_links(&mut app);
            seed_dirty_state_with_new_and_existing_links(&mut esc_twin);
            let side_note = dir.path().join("untouched.txt");
            std::fs::write(&side_note, b"keep-disk-bytes\n").expect("write side note");

            let id_before = identity_snapshot(&app);
            configure_prompt_case(&mut app, case);
            configure_prompt_case(&mut esc_twin, case);
            let before_cancel = snapshot(&app);
            assert!(before_cancel.prompt_open && before_cancel.dirty);
            assert!(before_cancel.history.can_undo() && before_cancel.history.can_redo());

            app.handle_key(&ctrl_bracket);
            esc_twin.handle_key(&esc_key);

            let after = snapshot(&app);
            assert!(!after.prompt_open, "{case:?} ({kind:?})");
            assert_eq!(
                after.notification.as_deref(),
                Some("Edit Link cancelled"),
                "{case:?} ({kind:?}) must report cancellation, never 'Link updated'"
            );
            assert_eq!(after.bytes, before_cancel.bytes, "{case:?} ({kind:?})");
            assert_eq!(
                after.revision, before_cancel.revision,
                "{case:?} ({kind:?})"
            );
            assert_eq!(
                after.saved_revision, before_cancel.saved_revision,
                "{case:?} ({kind:?})"
            );
            assert!(after.dirty);
            assert_eq!(after.caret, before_cancel.caret, "{case:?} ({kind:?})");
            assert_eq!(
                after.byte_offset, before_cancel.byte_offset,
                "{case:?} ({kind:?})"
            );
            assert_eq!(
                after.selection, before_cancel.selection,
                "{case:?} ({kind:?})"
            );
            assert_eq!(after.scroll, before_cancel.scroll, "{case:?} ({kind:?})");
            assert_eq!(after.history, before_cancel.history, "{case:?} ({kind:?})");
            assert_eq!(
                after.clipboard, before_cancel.clipboard,
                "{case:?} ({kind:?})"
            );
            assert_eq!(
                identity_snapshot(&app),
                id_before,
                "{case:?} ({kind:?}) must preserve document_key, workspace_id, and resolved_path"
            );
            assert_eq!(after.tabs, before_cancel.tabs, "{case:?} ({kind:?})");
            assert_eq!(
                after.modal_mode, before_cancel.modal_mode,
                "{case:?} ({kind:?})"
            );
            assert_eq!(after, snapshot(&esc_twin), "{case:?} ({kind:?})");
            assert_eq!(
                std::fs::read(app.session.resolved_path()).expect("read session file"),
                disk_before
            );
            assert_eq!(
                std::fs::read(&side_note).expect("read side note"),
                b"keep-disk-bytes\n"
            );
        }
    }

    let ctrl_bracket_press = decoded_key(
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+[",
    );
    assert_existing_controls_and_closed_modal_route(initial, &ctrl_bracket_press);
    assert_higher_priority_owners_shield_link_edit(initial, &ctrl_bracket_press);
}
