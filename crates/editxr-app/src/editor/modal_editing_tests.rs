//! Post-v1 #663 input-route controls; no existing F-id mapping is claimed.
use super::modal_editing::{cluster_class, word_end, word_next, word_prev, WordClass};
use super::tests::create_test_app;
use super::*;
use crate::testutil::ScratchDir;

fn text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).unwrap()
}

// mutant: consume Ctrl+C in the character-operand branch instead of forwarding it.
// traceability: untraced - MPC-01/02 post-v1 pending operand copy route (EX-663).
#[test]
fn modal_pending_character_candidate_ctrl_c_uses_copy_route() {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
    use editxr_core::command::InputEvent;
    use editxr_terminal::decode_event;
    for operand in ["r", "f", "F", "t", "T"] {
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            for dirty in [false, true] {
                for readonly in [false, true] {
                    let (mut app, _dir) = create_test_app("abc\n");
                    if dirty {
                        app.handle_key("Z");
                    }
                    app.handle_key("ctrl+r");
                    toggle(&mut app);
                    app.readonly = readonly;
                    app.cursor_col = 2;
                    app.clipboard.set_internal_buffer("sentinel");
                    app.handle_key(operand);
                    assert!(
                        app.modal_editing.pending.is_some(),
                        "{operand} must be pending"
                    );
                    let before = (
                        app.document_bytes(),
                        app.editor_state.document.revision(),
                        app.editor_state.document.saved_revision(),
                        app.editor_state.document.history().clone(),
                        (app.cursor_row, app.cursor_col),
                    );
                    let event = Event::Key(KeyEvent {
                        code: KeyCode::Char('c'),
                        modifiers: KeyModifiers::CONTROL,
                        kind,
                        state: KeyEventState::NONE,
                    });
                    let Some(InputEvent::Key(key)) = decode_event(&event) else {
                        panic!("decode Ctrl+C")
                    };
                    app.handle_key(&key);
                    assert_eq!(
                        app.notification.as_deref(),
                        Some("Nothing selected to copy"),
                        "{operand} must preserve Ctrl+C copy route"
                    );
                    assert!(app.modal_editing.pending.is_none());
                    assert_eq!(app.clipboard.internal_buffer(), Some("sentinel"));
                    assert_eq!(
                        (
                            app.document_bytes(),
                            app.editor_state.document.revision(),
                            app.editor_state.document.saved_revision(),
                            app.editor_state.document.history().clone(),
                            (app.cursor_row, app.cursor_col)
                        ),
                        before
                    );
                    app.handle_key("0");
                    assert_eq!(app.cursor_col, 0, "next key must be fresh");
                }
            }
        }
    }
    let (mut app, _dir) = normal_app("abc\n");
    app.handle_key("r");
    app.handle_key("ctrl+p");
    assert!(app.command_palette.is_open());
    app.handle_key("ctrl+c");
    assert!(!app.command_palette.is_open());
    assert_ne!(
        app.notification.as_deref(),
        Some("Nothing selected to copy")
    );
    app.handle_key("i");
    app.handle_key("ctrl+c");
    assert_eq!(
        app.notification.as_deref(),
        Some("Nothing selected to copy")
    );
    let (mut disabled, _dir) = create_test_app("abc\n");
    disabled.handle_key("ctrl+c");
    assert_eq!(
        disabled.notification.as_deref(),
        Some("Nothing selected to copy")
    );
}

// mutant: invoke copy once before forwarding, causing two clipboard publications.
// traceability: untraced - MPC-01 copy dispatch count with a synthetic selection (EX-663).
#[test]
fn mpc_copy_dispatches_once_with_synthetic_selection() {
    let (mut control, _control_dir) = normal_app("abc\n");
    let (mut app, _dir) = normal_app("abc\n");
    for item in [&mut control, &mut app] {
        item.selection_anchor_row = Some(0);
        item.selection_anchor_col = Some(0);
        item.cursor_col = 2;
        assert_eq!(item.selection_range(), Some((0, 2)));
        item.pending_graphics.clear();
    }
    control.handle_key("ctrl+c");
    assert_eq!(control.clipboard.internal_buffer(), Some("ab"));
    assert!(
        !control.pending_graphics.is_empty(),
        "copy emits its clipboard sequence"
    );
    app.handle_key("r");
    app.handle_key("ctrl+c");
    assert_eq!(app.clipboard.internal_buffer(), Some("ab"));
    assert_eq!(app.pending_graphics, control.pending_graphics);
}
fn toggle(app: &mut EditorApp) {
    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    let rows = app.command_palette.filtered_commands();
    assert_eq!(rows.len(), 1, "explicit opt-in must be discoverable");
    assert_eq!(rows[0].id, "edit.toggle_modal_subset");
    app.handle_key("enter");
}

fn msa_press(
    app: &mut EditorApp,
    code: crossterm::event::KeyCode,
    modifiers: crossterm::event::KeyModifiers,
) {
    use crossterm::event::{Event, KeyEvent, KeyEventKind};
    let event = Event::Key(KeyEvent::new_with_kind(
        code,
        modifiers,
        KeyEventKind::Press,
    ));
    let mut pending = Some(editxr_terminal::decode_event(&event).expect("decoded Press"));
    loop_step(
        app,
        &mut Screen::default(),
        (80, 24),
        &mut |_: &Frame| Ok(()),
        &mut |_| Ok(pending.take()),
    )
    .unwrap();
}

fn msa_char(app: &mut EditorApp, ch: char) {
    msa_press(
        app,
        crossterm::event::KeyCode::Char(ch),
        crossterm::event::KeyModifiers::NONE,
    );
}

fn msa_save_as(app: &mut EditorApp) {
    msa_press(
        app,
        crossterm::event::KeyCode::Char('S'),
        crossterm::event::KeyModifiers::CONTROL | crossterm::event::KeyModifiers::SHIFT,
    );
}

#[derive(Debug, PartialEq, Eq)]
struct MsaSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved: BufferRevision,
    history: editxr_document::History,
    caret: (usize, usize),
    selection: Option<(usize, usize)>,
    clipboard: Option<String>,
    mode: modal_editing::Mode,
}

fn msa_snapshot(app: &EditorApp) -> MsaSnapshot {
    MsaSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision(),
        saved: app.editor_state.document.saved_revision(),
        history: app.editor_state.document.history().clone(),
        caret: (app.cursor_row, app.cursor_col),
        selection: app.selection_range(),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        mode: app.modal_editing.mode,
    }
}

fn msa_app(dirty: bool) -> (EditorApp, ScratchDir) {
    let (mut app, dir) = normal_app("0a0b0c0\n");
    // Seed both history directions through real editing before enabling readonly.
    app.handle_key("i");
    app.handle_key("Z");
    app.handle_key("enter");
    app.handle_key("esc");
    app.handle_key("ctrl+z");
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());
    if !dirty {
        app.handle_key("ctrl+s");
        super::tests::settle_saves(&mut app);
    }
    assert_eq!(!app.editor_state.document.is_clean(), dirty);
    app.cursor_row = 0;
    app.cursor_col = 4;
    app.clipboard.set_internal_buffer("msa-preserved");
    app.notification = None;
    (app, dir)
}

// traceability: untraced - MSA-01/02 read-only denial through decoded route, post-v1 #663 (EX-663).
// mutant: retain pending operand, duplicate record_readonly_denial, or bypass readonly guard in try_save_as_key.
#[test]
fn msa_readonly_denial_retires_all_operands_once_without_document_changes() {
    for dirty in [false, true] {
        for operand in ['r', 'f', 'F', 't', 'T'] {
            let (mut app, _dir) = msa_app(dirty);
            app.readonly = true;
            msa_char(&mut app, operand);
            assert!(app.modal_editing.pending.is_some(), "{operand}");
            let before = msa_snapshot(&app);
            let audit_before = app
                .audit_manager
                .get_records(AuditCategory::SecurityAudit)
                .len();
            msa_save_as(&mut app);
            assert!(
                app.modal_editing.pending.is_none(),
                "stale {operand}, dirty={dirty}"
            );
            assert_eq!(msa_snapshot(&app), before);
            assert!(app.save_as_destination.is_none());
            assert!(app.editor_state.save_as_modal.is_none());
            assert_eq!(
                app.notification.as_deref(),
                Some("Cannot save: document is read-only")
            );
            let records = app.audit_manager.get_records(AuditCategory::SecurityAudit);
            assert_eq!(records.len(), audit_before + 1);
            let record = records.last().unwrap();
            assert_eq!(record.action, "CAPABILITY_DENIED");
            assert_eq!(record.details, "capability=edit, command=file.save_as");
            assert_eq!(record.buffer_revision, Some(before.revision.get()));
            msa_char(&mut app, '0');
            assert_eq!(
                (app.cursor_row, app.cursor_col),
                (0, 0),
                "fresh 0 after {operand}"
            );
            let mut after_motion = msa_snapshot(&app);
            after_motion.caret = before.caret;
            assert_eq!(after_motion, before);
            assert_eq!(
                app.audit_manager
                    .get_records(AuditCategory::SecurityAudit)
                    .len(),
                audit_before + 1
            );
        }
    }
}

// traceability: untraced - MSA-03 writable Save As retains prompt ownership (EX-663).
// mutant: suppress writable save_as_destination creation in try_save_as_key.
#[test]
fn msa_writable_save_as_owns_following_printable_keys() {
    for dirty in [false, true] {
        for operand in ['r', 'f', 'F', 't', 'T'] {
            let (mut app, _dir) = msa_app(dirty);
            msa_char(&mut app, operand);
            assert!(app.modal_editing.pending.is_some());
            let before = msa_snapshot(&app);
            let audit_before = app
                .audit_manager
                .get_records(AuditCategory::SecurityAudit)
                .len();
            msa_save_as(&mut app);
            assert_eq!(app.save_as_destination.as_deref(), Some(""));
            assert!(app.editor_state.save_as_modal.is_some());
            assert!(app.modal_editing.pending.is_none());
            msa_char(&mut app, '0');
            assert_eq!(app.save_as_destination.as_deref(), Some("0"));
            assert_eq!(msa_snapshot(&app), before);
            assert_eq!(
                app.audit_manager
                    .get_records(AuditCategory::SecurityAudit)
                    .len(),
                audit_before
            );
        }
    }
}

// traceability: untraced - MSA-03 higher input owners and other modes keep existing denial rules (EX-663).
// mutant: dispatch readonly Save As before the command palette owner, or clear Visual pending state on denial.
#[test]
fn msa_readonly_save_as_preserves_palette_owner_and_visual_mode() {
    let (mut app, _dir) = msa_app(false);
    app.readonly = true;
    msa_char(&mut app, 'f');
    // Establish the real owner without exercising the separate pending Ctrl+P row.
    app.open_command_palette();
    assert!(app.command_palette.is_open());
    app.command_palette.set_query("help");
    let before = msa_snapshot(&app);
    let audits = app
        .audit_manager
        .get_records(AuditCategory::SecurityAudit)
        .len();
    msa_save_as(&mut app);
    assert!(app.command_palette.is_open());
    assert_eq!(app.command_palette.query(), "help");
    assert!(app.save_as_destination.is_none());
    assert_eq!(
        app.audit_manager
            .get_records(AuditCategory::SecurityAudit)
            .len(),
        audits
    );
    assert_eq!(msa_snapshot(&app), before);
    app.handle_key("esc");
    msa_char(&mut app, 'v');
    msa_char(&mut app, '2');
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Visual);
    assert!(app.modal_editing.pending.is_some());
    let before = msa_snapshot(&app);
    msa_save_as(&mut app);
    assert_eq!(msa_snapshot(&app), before);
    assert!(app.modal_editing.pending.is_some());
    assert_eq!(
        app.notification.as_deref(),
        Some("Cannot save: document is read-only")
    );
    assert_eq!(
        app.audit_manager
            .get_records(AuditCategory::SecurityAudit)
            .len(),
        audits + 1
    );
}

// traceability: untraced - R1051-MODAL-A-01/06 real-route grapheme append, post-v1 without an authorized manifest row (EX-663).
#[test]
fn r1051_modal_a_advances_one_whole_grapheme_without_editing() {
    let source = "e\u{301}界👩‍💻!\r\nnext";
    for (start, end) in [
        (0, "e\u{301}".len()),
        ("e\u{301}".len(), "e\u{301}界".len()),
        ("e\u{301}界".len(), "e\u{301}界👩‍💻".len()),
    ] {
        let (mut app, _dir) = create_test_app(source);
        app.handle_key("ctrl+r");
        toggle(&mut app);
        app.cursor_col = start;
        app.goal_screen_col = Some(99);
        let revision = app.editor_state.document.revision();
        let history = app.editor_state.document.history().applied().len();
        app.handle_key("a");
        assert_eq!(app.modal_editing.mode, modal_editing::Mode::Insert);
        assert_eq!((app.cursor_row, app.cursor_col), (0, end));
        assert_eq!(app.goal_screen_col, None);
        assert_eq!(text(&app), source);
        assert_eq!(app.editor_state.document.revision(), revision);
        assert_eq!(app.editor_state.document.history().applied().len(), history);
    }
}

// traceability: untraced - R1051-MODAL-A-02/03 endpoint and history controls, post-v1 mapping not authorized (EX-663).
#[test]
fn r1051_modal_a_clamps_before_terminators_and_uses_insert_history() {
    for (source, column, expected) in [
        ("ab\ncd", 2, "abX\ncd"),
        ("ab\r\ncd", 2, "abX\r\ncd"),
        ("\r\ncd", 0, "X\r\ncd"),
        ("ab", 2, "abX"),
        ("", 0, "X"),
        ("界e\u{301}\r\n", 0, "界Xe\u{301}\r\n"),
    ] {
        let (mut app, _dir) = create_test_app(source);
        app.handle_key("ctrl+r");
        toggle(&mut app);
        app.cursor_col = column;
        let revision = app.editor_state.document.revision();
        let history = app.editor_state.document.history().applied().len();
        app.handle_key("a");
        assert_eq!(app.modal_editing.mode, modal_editing::Mode::Insert);
        assert_eq!(app.cursor_row, 0);
        assert_eq!(text(&app), source);
        assert_eq!(app.editor_state.document.revision(), revision);
        assert_eq!(app.editor_state.document.history().applied().len(), history);
        app.handle_key("X");
        assert_eq!(text(&app), expected);
        assert_eq!(
            app.editor_state.document.revision().get(),
            revision.get() + 1
        );
        app.handle_key("ctrl+z");
        assert_eq!(text(&app), source);
        app.handle_key("ctrl+y");
        assert_eq!(text(&app), expected);
    }
}

// traceability: untraced - R1051-MODAL-A-04/05 default, prompt, Visual and pending-grammar controls (EX-663).
#[test]
fn r1051_modal_a_preserves_input_owners_and_refuses_sequence_suffixes() {
    let (mut app, _dir) = create_test_app("bc");
    app.handle_key("a");
    assert_eq!(text(&app), "abc");
    app.handle_key("ctrl+r");
    toggle(&mut app);
    app.handle_key("i");
    app.handle_key("a");
    assert_eq!(text(&app), "aabc");
    app.handle_key("esc");
    app.handle_key("ctrl+shift+s");
    app.handle_key("a");
    assert_eq!(app.save_as_destination.as_deref(), Some("a"));
    assert_eq!(text(&app), "aabc");
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Normal);

    for keys in ["2a", "da", "ca", "ga", "100a", "vla"] {
        let (mut app, _dir) = create_test_app("abc\r\n");
        app.handle_key("ctrl+r");
        toggle(&mut app);
        for key in keys[..keys.len() - 1].chars() {
            app.handle_key(&key.to_string());
        }
        let position = (app.cursor_row, app.cursor_col);
        let selection = app.selection_range();
        let revision = app.editor_state.document.revision();
        app.handle_key("a");
        assert_eq!((app.cursor_row, app.cursor_col), position, "{keys}");
        assert_eq!(app.selection_range(), selection, "{keys}");
        assert_ne!(
            app.modal_editing.mode,
            modal_editing::Mode::Insert,
            "{keys}"
        );
        assert_eq!(text(&app), "abc\r\n", "{keys}");
        assert_eq!(app.editor_state.document.revision(), revision, "{keys}");
        app.handle_key("esc");
        app.handle_key("0");
        app.handle_key("a");
        assert_eq!(app.modal_editing.mode, modal_editing::Mode::Insert);
        app.handle_key("X");
        assert_eq!(text(&app), "aXbc\r\n", "no suffix replay: {keys}");
    }
}

// traceability: untraced - R1051-MODAL-A-03/06 read-only denial and bounded narrow status after append entry (EX-663).
#[test]
fn r1051_modal_a_grants_no_write_authority_and_keeps_narrow_frames_bounded() {
    let source = "界e\u{301}👩‍💻\r\n";
    let (mut app, _dir) = create_test_app(source);
    app.handle_key("ctrl+r");
    toggle(&mut app);
    app.readonly = true;
    let revision = app.editor_state.document.revision();
    let history = app.editor_state.document.history().applied().len();
    app.handle_key("a");
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Insert);
    app.handle_key("X");
    assert_eq!(text(&app), source);
    assert_eq!(app.editor_state.document.revision(), revision);
    assert_eq!(app.editor_state.document.history().applied().len(), history);
    assert!(app
        .notification
        .as_deref()
        .unwrap_or("")
        .contains("read-only"));
    for width in [1, 2, 3, 80, 2] {
        let frame = app.render_frame(width, 5);
        assert_eq!(frame.width(), width);
        assert!(text_columns(&app.status_line(width).0) <= usize::from(width));
    }
}

// traceability: untraced - R935-MODAL-01/02/09 post-v1 subset has no authorized manifest row (EX-663).
#[test]
fn modal_subset_default_palette_opt_in_and_disabled_roundtrip() {
    let (mut app, _dir) = create_test_app("abc\n");
    app.handle_key("z");
    assert_eq!(text(&app), "zabc\n");
    app.handle_key("ctrl+r");
    let rev = app.editor_state.document.revision();
    toggle(&mut app);
    assert_eq!(app.editor_state.document.revision(), rev);
    for key in ["q", ":", "!", "2", "@", "\""] {
        app.handle_key(key);
    }
    assert_eq!(text(&app), "zabc\n");
    assert!(app.status_line(80).0.contains("Normal"));
    toggle(&mut app);
    app.handle_key("y");
    assert_eq!(text(&app), "zyabc\n");
}

// traceability: untraced - R935-MODAL-03/04 atomic whole-grapheme operators, post-v1 mapping unavailable (EX-663).
#[test]
fn modal_subset_grapheme_delete_history_and_change_use_real_keys() {
    let source = "e\u{301}界👩‍💻!\r\n";
    let (mut app, _dir) = create_test_app(source);
    app.handle_key("ctrl+r");
    toggle(&mut app);
    let rev = app.editor_state.document.revision().get();
    app.handle_key("d");
    app.handle_key("l");
    assert_eq!(text(&app), "界👩‍💻!\r\n");
    assert_eq!(app.editor_state.document.revision().get(), rev + 1);
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), source);
    app.handle_key("ctrl+y");
    assert_eq!(text(&app), "界👩‍💻!\r\n");
    app.handle_key("c");
    app.handle_key("l");
    app.handle_key("Z");
    app.handle_key("esc");
    assert_eq!(text(&app), "Z👩‍💻!\r\n");
    app.handle_key("$");
    let rev = app.editor_state.document.revision();
    app.handle_key("x");
    app.handle_key("c");
    app.handle_key("l");
    assert_eq!(app.editor_state.document.revision(), rev);
    app.handle_key("q");
    assert_eq!(text(&app), "Z👩‍💻!\r\n");
}

// traceability: untraced - R935-MODAL-03/04 Visual anchor survives shared router, post-v1 (EX-663).
#[test]
fn modal_subset_visual_retains_anchor_and_complete_crlf() {
    let source = "ab\r\ncd\r\nef";
    let (mut app, _dir) = create_test_app(source);
    app.handle_key("ctrl+r");
    toggle(&mut app);
    for key in ["v", "l", "j", "h"] {
        app.handle_key(key);
    }
    assert_eq!(app.selection_range(), Some((0, 4)));
    app.handle_key("d");
    assert_eq!(text(&app), "cd\r\nef");
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), source);
}

// traceability: untraced - R935-MODAL-01/07 context admission and prompt priority, post-v1 (EX-663).
#[test]
fn modal_subset_palette_context_and_prompt_priority() {
    let (mut app, _dir) = create_test_app("abc");
    app.handle_key("ctrl+p");
    app.command_palette.set_query("Toggle modal");
    let rows = app.command_palette.filtered_commands();
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].is_enabled);
    assert_eq!(
        rows[0].disabled_reason.as_deref(),
        Some("Switch to raw source (Ctrl+R) first")
    );
    app.handle_key("enter");
    assert!(app.command_palette.is_open());
    app.handle_key("esc");
    app.handle_key("ctrl+r");
    toggle(&mut app);
    app.handle_key("d");
    app.handle_key("ctrl+shift+s");
    for key in ["i", "v", "d", "c"] {
        app.handle_key(key);
    }
    assert_eq!(app.save_as_destination.as_deref(), Some("ivdc"));
    assert_eq!(text(&app), "abc");
    app.handle_key("esc");
    app.handle_key("l");
    assert_eq!(text(&app), "abc");
    let mut restricted = CommandPalette::new();
    restricted.set_raw_source(true);
    restricted.open(PaletteContext {
        in_conflict_modal: true,
        ..PaletteContext::default()
    });
    restricted.set_query("Toggle modal");
    assert!(restricted.filtered_commands().is_empty());
}

// traceability: untraced - R935-MODAL-04/07 readonly and reducer conflict denial, post-v1 (EX-663).
#[test]
fn modal_subset_readonly_delete_keeps_bytes_revision_and_history() {
    let (mut app, _dir) = create_test_app("e\u{301}界");
    app.handle_key("ctrl+r");
    toggle(&mut app);
    app.readonly = true;
    let rev = app.editor_state.document.revision();
    let history = app.editor_state.document.history().applied().len();
    for key in ["x", "d", "l", "v", "h", "c", "Z"] {
        app.handle_key(key);
    }
    assert_eq!(text(&app), "e\u{301}界");
    assert_eq!(app.editor_state.document.revision(), rev);
    assert_eq!(app.editor_state.document.history().applied().len(), history);
    assert!(!app.status_line(80).0.contains("Insert"));
}

// traceability: untraced - R935-MODAL-05 stale revision must not retarget an operator (EX-663).
#[test]
fn modal_subset_stale_operator_and_changed_lifetime_do_not_mutate() {
    let (mut app, _dir) = create_test_app("abc");
    app.handle_key("ctrl+r");
    toggle(&mut app);
    app.handle_key("d");
    // Existing semantic publication route changes revision between the two input events.
    assert!(app.commit_replace(3, 3, "!", "external"));
    app.cursor_col = 0;
    app.handle_key("l");
    assert_eq!(text(&app), "abc!");
    app.handle_key("d");
    let mut key = app.editor_state.document_key.unwrap();
    key.open_generation += 1;
    app.editor_state.document_key = Some(key);
    app.handle_key("z");
    assert_eq!(text(&app), "zabc!");
    assert!(!app.status_line(80).0.contains("Normal"));
}

// traceability: untraced - R935-MODAL-06 actual decoded bracketed paste and cut denial (EX-663).
#[test]
fn modal_subset_bracketed_paste_is_only_data_in_insert() {
    let (mut app, _dir) = create_test_app("abc");
    app.handle_key("ctrl+r");
    toggle(&mut app);
    app.handle_key("d");
    let payload = "i:!rm -rf /\n";
    let mut screen = Screen::default();
    let decoded = editxr_terminal::decode_event(&crossterm::event::Event::Paste(payload.into()));
    let mut event = Some(decoded);
    loop_step(
        &mut app,
        &mut screen,
        (80, 24),
        &mut |_: &Frame| Ok(()),
        &mut |_| Ok(event.take().flatten()),
    )
    .unwrap();
    assert_eq!(text(&app), "abc");
    app.handle_key("l");
    assert_eq!(text(&app), "abc");
    app.handle_key("v");
    app.handle_key("l");
    app.handle_key("ctrl+x");
    assert_eq!(text(&app), "abc");
    app.handle_key("esc");
    app.handle_key("i");
    app.handle_paste(payload);
    assert_eq!(text(&app), format!("ab{payload}c"));
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "abc");
}

fn status_cells_and_text(frame: &Frame, width: u16) -> (String, Vec<Color>) {
    assert_eq!(frame.width(), width);
    let row = frame.height().saturating_sub(1);
    let mut rendered = String::new();
    let mut cell_fgs = Vec::new();
    let mut col = 0u16;
    while col < width {
        let cell = frame
            .cell(CellPosition { row, col })
            .expect("status cell within frame width");
        assert_ne!(
            cell.target,
            CellTarget::Padding,
            "unexpected leading padding at col {col}"
        );
        assert!(
            cell.width == 1 || cell.width == 2,
            "invalid cluster width {} at col {col}",
            cell.width
        );
        rendered.push_str(&cell.glyph);
        for _ in 0..cell.width {
            cell_fgs.push(cell.fg);
        }
        if cell.width == 2 {
            assert!(
                col + 1 < width,
                "wide cluster clipped at right edge {width}"
            );
            let pad = frame
                .cell(CellPosition { row, col: col + 1 })
                .expect("wide-cluster continuation cell");
            assert_eq!(pad.width, 0);
            assert_eq!(pad.target, CellTarget::Padding);
            col += 2;
        } else {
            col += 1;
        }
    }
    assert_eq!(text_columns(&rendered), usize::from(width));
    assert_eq!(cell_fgs.len(), usize::from(width));
    (rendered, cell_fgs)
}

fn assert_visible_error_cells(frame: &Frame, width: u16, msg: &str) -> String {
    let expected_error_fg = editxr_core::theme::rgb_to_color(
        editxr_core::theme::Theme::charmtone_pantera().notice_error,
        editxr_core::theme::ColorMode::TrueColor,
    );
    let (rendered, cell_fgs) = status_cells_and_text(frame, width);
    assert!(
        rendered.contains(msg),
        "width {width} final status cells lost error {msg:?}: {rendered:?}"
    );
    let byte_start = rendered.find(msg).expect("error substring present");
    let col_start = text_columns(&rendered[..byte_start]);
    let col_end = col_start + text_columns(msg);
    for (col, fg) in cell_fgs.iter().enumerate().take(col_end).skip(col_start) {
        assert_eq!(
            *fg, expected_error_fg,
            "width {width} col {col} in {rendered:?} lacks error accent styling"
        );
    }
    assert_ne!(
        cell_fgs[0], expected_error_fg,
        "width {width} leading document cell should not have error accent"
    );
    rendered
}

fn set_modal_mode_for_test(app: &mut EditorApp, mode_label: &str) {
    match mode_label {
        "Normal" => app.handle_key("esc"),
        "Insert" => {
            app.handle_key("esc");
            app.handle_key("i");
        }
        "Visual" => {
            app.handle_key("esc");
            app.handle_key("v");
        }
        _ => unreachable!(),
    }
    app.cursor_row = 0;
    app.cursor_col = 0;
}

fn assert_modal_error_priority_mode(case_app: &mut EditorApp, mode_label: &str) {
    set_modal_mode_for_test(case_app, mode_label);
    case_app.notification = Some("Cannot save: denied".into());

    for width in 45..=54 {
        let (line, severity, notice) = case_app.status_line(width);
        assert!(
            text_columns(&line) <= usize::from(width),
            "{mode_label}@{width}: {line:?}"
        );
        assert_eq!(severity, Some(NotificationSeverity::Error));
        assert_eq!(notice.as_deref(), Some("Cannot save: denied"));
        let frame = case_app.render_frame(width, 5);
        let rendered = assert_visible_error_cells(&frame, width, "Cannot save: denied");
        assert!(
            rendered.contains("Ln 1, Col 1"),
            "{mode_label}@{width}: {rendered:?}"
        );
        if width < 54 {
            assert!(
                !rendered.starts_with(&format!("{mode_label} | ")),
                "{mode_label}@{width} must omit mode tag when it would hide error: {rendered:?}"
            );
        } else {
            assert!(
                rendered.starts_with(&format!("{mode_label} | ")),
                "{mode_label}@54 fits both mode tag and error: {rendered:?}"
            );
        }
    }

    let frame_80 = case_app.render_frame(80, 5);
    let rendered_80 = assert_visible_error_cells(&frame_80, 80, "Cannot save: denied");
    assert!(rendered_80.starts_with(&format!("{mode_label} | ")));
    assert!(rendered_80.contains("case.md [+]") && rendered_80.contains("Ln 1, Col 1"));

    case_app.notification = None;
    for width in [45, 50, 54, 80] {
        let frame = case_app.render_frame(width, 5);
        let (rendered, _) = status_cells_and_text(&frame, width);
        assert!(
            rendered.starts_with(&format!("{mode_label} | ")),
            "{mode_label}@{width} without error must keep mode tag: {rendered:?}"
        );
    }

    case_app.line_numbers.toggle();
    case_app.notification = Some("Cannot save: denied".into());
    let frame_ln_52 = case_app.render_frame(52, 5);
    let rendered_ln_52 = assert_visible_error_cells(&frame_ln_52, 52, "Cannot save: denied");
    assert!(
        rendered_ln_52.starts_with("LN | "),
        "{mode_label}@52 with LN must preserve LN and error while omitting modal tag: {rendered_ln_52:?}"
    );
    let frame_ln_80 = case_app.render_frame(80, 5);
    let rendered_ln_80 = assert_visible_error_cells(&frame_ln_80, 80, "Cannot save: denied");
    assert!(
        rendered_ln_80.starts_with(&format!("{mode_label} LN | ")),
        "{mode_label}@80 with LN must show both tags and error: {rendered_ln_80:?}"
    );
    case_app.line_numbers.toggle();
}

fn assert_modal_unicode_error_priority(case_app: &mut EditorApp) {
    let unicode_msg = "Cannot save: 界e\u{301}👩‍💻";
    case_app.session.retarget_save_as(
        std::path::Path::new("/private/long-directory-界e\u{301}👩‍💻/case-界e\u{301}👩‍💻.md"),
        &editxr_core::state::DiskIdentity {
            len: 12,
            modified: None,
            unix_ids: None,
            content_sha256: Some([2; 32]),
        },
    );
    case_app.notification = Some(unicode_msg.into());
    let disabled_unicode_shows: Vec<(u16, bool)> = (45..=54)
        .chain(std::iter::once(80))
        .map(|w| {
            let frame = case_app.render_frame(w, 5);
            let (rendered, _) = status_cells_and_text(&frame, w);
            (w, rendered.contains(unicode_msg))
        })
        .collect();

    toggle(case_app);
    for mode_label in ["Normal", "Insert", "Visual"] {
        set_modal_mode_for_test(case_app, mode_label);
        case_app.notification = Some(unicode_msg.into());
        for &(width, disabled_has_err) in &disabled_unicode_shows {
            let (line, severity, notice) = case_app.status_line(width);
            assert!(text_columns(&line) <= usize::from(width));
            assert_eq!(severity, Some(NotificationSeverity::Error));
            assert_eq!(notice.as_deref(), Some(unicode_msg));
            let frame = case_app.render_frame(width, 5);
            if disabled_has_err {
                let rendered = assert_visible_error_cells(&frame, width, unicode_msg);
                if width == 80 {
                    assert!(rendered.starts_with(&format!("{mode_label} | ")));
                }
            } else {
                let _ = status_cells_and_text(&frame, width);
            }
        }
    }
}

// traceability: untraced - R935-MODAL-02/03 bounded Unicode frames and logical line motion (EX-663).
#[test]
fn modal_subset_logical_motion_narrow_status_and_error_priority() {
    let (mut app, _dir) = create_test_app("界e\u{301}👩‍💻\r\nx\r\n界e\u{301}👩‍💻");
    app.handle_key("ctrl+r");
    toggle(&mut app);
    app.handle_key("l");
    app.handle_key("l");
    assert_eq!(app.cursor_col, "界e\u{301}".len());
    app.handle_key("j");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 1));
    app.handle_key("j");
    assert_eq!(app.cursor_col, "界e\u{301}".len());
    app.handle_key("0");
    app.handle_key("h");
    assert_eq!(app.cursor_col, 0);
    app.handle_key("$");
    app.handle_key("l");
    assert_eq!(app.cursor_col, "界e\u{301}👩‍💻".len());
    app.notification = Some("Cannot save: denied".into());
    for width in [1, 2, 3, 24, 80] {
        let (line, severity, notice) = app.status_line(width);
        assert!(
            text_columns(&line) <= usize::from(width),
            "{width}: {line:?}"
        );
        assert_eq!(severity, Some(NotificationSeverity::Error));
        assert_eq!(notice.as_deref(), Some("Cannot save: denied"));
        assert_eq!(app.render_frame(width, 5).width(), width);
    }

    let (mut case_app, _case_dir) = create_test_app("alpha\nbeta\n");
    case_app.test_color_mode = Some(editxr_core::theme::ColorMode::TrueColor);
    case_app.session.retarget_save_as(
        std::path::Path::new("/private/long-directory-name-for-review/case.md"),
        &editxr_core::state::DiskIdentity {
            len: 12,
            modified: None,
            unix_ids: None,
            content_sha256: Some([1; 32]),
        },
    );
    case_app.handle_key("ctrl+r");
    assert!(case_app.commit_replace(0, 0, "!", "dirty"));
    case_app.cursor_row = 0;
    case_app.cursor_col = 0;
    case_app.notification = Some("Cannot save: denied".into());

    let mut disabled_lines = Vec::new();
    for width in (45..=54).chain(std::iter::once(80)) {
        let (line, severity, notice) = case_app.status_line(width);
        assert!(text_columns(&line) <= usize::from(width));
        assert_eq!(severity, Some(NotificationSeverity::Error));
        assert_eq!(notice.as_deref(), Some("Cannot save: denied"));
        let frame = case_app.render_frame(width, 5);
        let rendered = assert_visible_error_cells(&frame, width, "Cannot save: denied");
        assert!(rendered.contains("[+]") && rendered.contains("Ln 1, Col 1"));
        disabled_lines.push((width, line));
    }

    toggle(&mut case_app);
    case_app.notification = Some("Cannot save: denied".into());
    let frame_50 = case_app.render_frame(50, 5);
    assert_visible_error_cells(&frame_50, 50, "Cannot save: denied");

    for mode_label in ["Normal", "Insert", "Visual"] {
        assert_modal_error_priority_mode(&mut case_app, mode_label);
    }

    case_app.handle_key("esc");
    toggle(&mut case_app);
    case_app.notification = Some("Cannot save: denied".into());
    for (width, expected_line) in &disabled_lines {
        assert_eq!(&case_app.status_line(*width).0, expected_line);
    }

    assert_modal_unicode_error_priority(&mut case_app);
}

// traceability: untraced - R935-MODAL-03/05 mouse and partial-cluster origins (EX-663).
#[test]
fn modal_subset_mouse_selection_and_partial_cluster_origin_are_safe() {
    let (mut app, _dir) = create_test_app("e\u{301}界👩‍💻!");
    app.handle_key("ctrl+r");
    toggle(&mut app);
    // Existing source caret can be a scalar boundary inside an extended cluster.
    app.cursor_col = 1;
    app.handle_key("x");
    assert_eq!(text(&app), "界👩‍💻!");
    app.handle_key("i");
    app.handle_mouse(&MouseInput::SelectionRange {
        start_row: 0,
        start_col: 0,
        end_row: 0,
        end_col: 2,
    });
    assert!(app.status_line(80).0.contains("Visual"));
    let selected = app.selection_range();
    app.handle_mouse(&MouseInput::RightClick { row: 0, col: 0 });
    assert_eq!(
        app.selection_range(),
        selected,
        "right click inside selection retains it"
    );
    app.handle_key("esc");
    app.handle_key("d");
    assert_eq!(text(&app), "👩‍💻!");
    app.handle_key("d");
    app.handle_mouse(&MouseInput::CursorPosition { row: 0, col: 0 });
    app.handle_key("l");
    assert_eq!(text(&app), "👩‍💻!");
}

// traceability: untraced - R935-MODAL-05/08 view/history/suspension lifecycle (EX-663).
#[test]
fn modal_subset_history_view_and_suspend_cancel_pending() {
    let (mut app, _dir) = create_test_app("abc");
    app.handle_key("ctrl+r");
    toggle(&mut app);
    app.handle_key("d");
    app.handle_key("ctrl+z");
    app.handle_key("l");
    assert_eq!(text(&app), "abc");
    app.handle_key("d");
    app.cancel_modal_operator();
    app.handle_key("l");
    assert_eq!(text(&app), "abc");
    app.handle_key("d");
    app.handle_key("ctrl+r");
    assert!(!app.raw_view);
    app.handle_key("x");
    assert_eq!(text(&app), "abxc");
}

// traceability: untraced - R935-MODAL-04/07 conflict route and reducer denial (EX-663).
#[test]
fn modal_subset_conflict_and_transaction_denial_cannot_publish() {
    let (mut app, _dir) = create_test_app("abc");
    app.handle_key("ctrl+r");
    toggle(&mut app);
    app.handle_key("d");
    app.editor_state.conflict_modal = Some(editxr_core::state::ConflictModal {
        local_revision: app.editor_state.document.revision(),
        disk_identity: editxr_core::state::DiskIdentity {
            len: 1,
            modified: None,
            unix_ids: None,
            content_sha256: None,
        },
        path_key: app.editor_state.path_key.clone().unwrap(),
    });
    let rev = app.editor_state.document.revision();
    for key in ["l", "x", "v", "c"] {
        app.handle_key(key);
    }
    assert_eq!(text(&app), "abc");
    assert_eq!(app.editor_state.document.revision(), rev);
    assert!(app.editor_state.conflict_modal.is_some());
    // Exercise the reducer boundary too, independent of prompt routing.
    assert!(!app.commit_replace(0, 1, "", "modal-denial"));
    assert_eq!(text(&app), "abc");
    app.editor_state.conflict_modal = None;
    app.handle_key("l");
    assert_eq!(text(&app), "abc");
}

// traceability: untraced - R935-MODAL-04 empty ranges and LF/CRLF endpoints (EX-663).
#[test]
fn modal_subset_empty_ranges_and_line_end_do_not_delete_terminators() {
    for source in ["", "\nabc", "\r\nabc", "abc\r\n"] {
        let (mut app, _dir) = create_test_app(source);
        app.handle_key("ctrl+r");
        toggle(&mut app);
        let rev = app.editor_state.document.revision();
        let history = app.editor_state.document.history().applied().len();
        for key in ["$", "x", "d", "l", "c", "l", "v", "c"] {
            app.handle_key(key);
        }
        assert_eq!(text(&app), source);
        assert_eq!(app.editor_state.document.revision(), rev);
        assert_eq!(app.editor_state.document.history().applied().len(), history);
        assert!(app.status_line(80).0.contains("Normal"));
    }
}

// traceability: untraced - R935-MODAL-05/09 bounded unsupported sequences and one-motion operator (EX-663).
#[test]
fn modal_subset_unsupported_sequences_are_consumed_without_replay() {
    let (mut app, _dir) = create_test_app("abc");
    app.handle_key("ctrl+r");
    toggle(&mut app);
    let rev = app.editor_state.document.revision();
    for _ in 0..100 {
        for key in ["2", "@", "\"", ":", "!", "q", "d", "i", "c", "j"] {
            app.handle_key(key);
        }
    }
    assert_eq!(text(&app), "abc");
    assert_eq!(app.editor_state.document.revision(), rev);
    assert!(app.modal_editing.pending.is_none());
    app.handle_key("l");
    assert_eq!(app.cursor_col, 1);
    app.handle_key("h");
    app.handle_key("x");
    assert_eq!(text(&app), "bc");
}

struct ModalBackend;
impl InteractiveBackend for ModalBackend {
    fn viewport_size(&self) -> io::Result<(u16, u16)> {
        Ok((80, 24))
    }
    fn render(&mut self, _: &Frame) -> io::Result<()> {
        Ok(())
    }
    fn invalidate(&mut self) {}
    fn write_raw(&mut self, _: &[u8]) -> io::Result<()> {
        Ok(())
    }
    fn suspend(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn resume(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn restore(self) -> io::Result<()> {
        Ok(())
    }
}
struct ModalJob(Option<JobControlAction>);
impl JobControlSource for ModalJob {
    fn take(&mut self) -> JobControlAction {
        self.0.take().unwrap_or(JobControlAction::None)
    }
    fn stop_self(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// traceability: untraced - R935-MODAL-05 real drive suspension/resume dispatch, no actual signals (EX-663).
#[test]
fn modal_subset_real_drive_suspend_and_resume_do_not_replay_operator() {
    for action in [JobControlAction::Suspend, JobControlAction::Resume] {
        let (mut app, _dir) = create_test_app("abc");
        app.handle_key("ctrl+r");
        toggle(&mut app);
        app.handle_key("d");
        let mut events = ["l", "ctrl+q"].into_iter();
        // An erroneously retained d-l would dirty the document and prevent clean quit.
        run_interactive_drive(
            app,
            Screen::default(),
            ModalBackend,
            ModalJob(Some(action)),
            |_| {
                events
                    .next()
                    .map(|k| Some(InputEvent::Key(k.into())))
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::UnexpectedEof, "clean quit was prevented")
                    })
            },
        )
        .expect("motion after lifecycle cancellation leaves bytes clean and quits");
    }
}

fn keys(app: &mut EditorApp, seq: &str) {
    for ch in seq.chars() {
        app.handle_key(&ch.to_string());
    }
}

fn normal_app(source: &str) -> (EditorApp, ScratchDir) {
    let (mut app, dir) = create_test_app(source);
    app.handle_key("ctrl+r");
    toggle(&mut app);
    (app, dir)
}

// traceability: untraced - R935-MODAL2-01/02 counted motion through the real key route (EX-672).
#[test]
fn modal_counts_digits_are_text_when_disabled_or_insert_and_motions_clamp() {
    let (mut app, _dir) = create_test_app("abc\n");
    app.handle_key("ctrl+r");
    keys(&mut app, "12");
    assert_eq!(text(&app), "12abc\n");
    toggle(&mut app);
    app.handle_key("i");
    keys(&mut app, "3");
    assert_eq!(text(&app), "123abc\n");
    app.handle_key("esc");

    let line = "e\u{301}界👩‍💻".repeat(10) + "\r\nnext\r\n";
    let (mut app, _dir) = normal_app(&line);
    let rev = app.editor_state.document.revision();
    keys(&mut app, "1l");
    assert_eq!(app.cursor_col, "e\u{301}".len());
    keys(&mut app, "3l");
    assert_eq!(app.cursor_col, "e\u{301}界👩‍💻e\u{301}".len());
    keys(&mut app, "0");
    assert_eq!(app.cursor_col, 0, "bare 0 stays line start");
    keys(&mut app, "10l");
    assert_eq!(
        app.cursor_col,
        "e\u{301}界👩‍💻".repeat(3).len() + "e\u{301}".len()
    );
    keys(&mut app, "99l");
    assert_eq!(
        app.cursor_col,
        "e\u{301}界👩‍💻".repeat(10).len(),
        "clamped at line end"
    );
    keys(&mut app, "99h");
    assert_eq!(app.cursor_col, 0);
    keys(&mut app, "99j");
    assert_eq!(app.cursor_row, 2, "clamped at the last logical row");
    keys(&mut app, "99k");
    assert_eq!(app.cursor_row, 0);
    assert_eq!(app.editor_state.document.revision(), rev);
    assert_eq!(text(&app), line);
}

// traceability: untraced - R935-MODAL2-03 counted delete is one history operation (EX-672).
#[test]
fn modal_counts_delete_is_one_range_one_revision_and_never_eats_terminator() {
    let source = "e\u{301}界👩‍💻!x\r\nnext";
    for seq in ["3x", "3dl"] {
        let (mut app, _dir) = normal_app(source);
        let rev = app.editor_state.document.revision().get();
        let applied = app.editor_state.document.history().applied().len();
        keys(&mut app, seq);
        assert_eq!(text(&app), "!x\r\nnext", "{seq}");
        assert_eq!(app.editor_state.document.revision().get(), rev + 1, "{seq}");
        assert_eq!(
            app.editor_state.document.history().applied().len(),
            applied + 1,
            "{seq}"
        );
        app.handle_key("ctrl+z");
        assert_eq!(text(&app), source, "{seq}");
        app.handle_key("ctrl+y");
        assert_eq!(text(&app), "!x\r\nnext", "{seq}");
    }
    let (mut app, _dir) = normal_app("ab\r\ncd");
    keys(&mut app, "99x");
    assert_eq!(text(&app), "\r\ncd", "LF/CRLF terminator is never deleted");
    let (mut app, _dir) = normal_app("abcdef");
    keys(&mut app, "$3dh");
    assert_eq!(text(&app), "abc");
    let (mut app, _dir) = normal_app("abcdef");
    keys(&mut app, "3cl");
    assert!(app.status_line(80).0.contains("Insert"));
    keys(&mut app, "Z");
    app.handle_key("esc");
    assert_eq!(text(&app), "Zdef");
    let (mut app, _dir) = normal_app("abc");
    keys(&mut app, "$2cl");
    assert!(
        app.status_line(80).0.contains("Normal"),
        "empty range: no Insert"
    );
}

// traceability: untraced - R935-MODAL2-02 Visual anchor and goal column survive counted motion (EX-672).
#[test]
fn modal_counts_visual_anchor_and_goal_column_survive() {
    let source = "abcdef\nxy\nabcdef\nabcdef";
    let (mut app, _dir) = normal_app(source);
    keys(&mut app, "3lv");
    let anchor = (app.selection_anchor_row, app.selection_anchor_col);
    keys(&mut app, "2j");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (2, 3),
        "goal column restored"
    );
    keys(&mut app, "2k");
    assert_eq!(app.cursor_row, 0);
    keys(&mut app, "3l");
    assert_eq!((app.selection_anchor_row, app.selection_anchor_col), anchor);
    assert!(app.status_line(80).0.contains("Visual"));
    let (start, end) = app.selection_range().unwrap();
    assert_eq!((start, end), (3, 6));
    let rev = app.editor_state.document.revision().get();
    app.handle_key("d");
    assert_eq!(text(&app), "abc\nxy\nabcdef\nabcdef");
    assert_eq!(app.editor_state.document.revision().get(), rev + 1);
}

// traceability: untraced - R935-MODAL2-04 exact bounds and unsupported terminators (EX-672).
#[test]
fn modal_counts_boundary_overflow_and_unsupported_terminators_refuse() {
    let long = "a".repeat(120);
    let (mut app, _dir) = normal_app(&long);
    keys(&mut app, "99x");
    assert_eq!(text(&app), "a".repeat(21));
    let rev = app.editor_state.document.revision();
    for seq in ["100x", "100l", "100d", &format!("{}x", "7".repeat(5000))] {
        keys(&mut app, seq);
        assert_eq!(text(&app), "a".repeat(21), "{seq:.8}");
        assert_eq!(app.editor_state.document.revision(), rev);
        assert_eq!(app.cursor_col, 0);
        assert!(
            app.modal_editing.pending.is_none(),
            "rejecting state clears"
        );
    }
    keys(&mut app, "x");
    assert_eq!(text(&app), "a".repeat(20), "next independent x is ordinary");
    for seq in ["2i", "2v", "2$", "c2", "d2", "2d2", "2q", "2\u{663}"] {
        keys(&mut app, seq);
        assert!(app.status_line(80).0.contains("Normal"), "{seq}");
        assert_eq!(text(&app), "a".repeat(20), "{seq}");
        assert_eq!(app.cursor_col, 0, "{seq}");
        assert!(app.modal_editing.pending.is_none(), "{seq}");
    }
    app.handle_key("esc");
    keys(&mut app, "5");
    app.handle_key("esc");
    keys(&mut app, "x");
    assert_eq!(text(&app), "a".repeat(19), "Esc cancels a pending count");
    keys(&mut app, "v2d");
    assert!(app.status_line(80).0.contains("Visual"));
    assert_eq!(text(&app), "a".repeat(19));
    app.handle_key("esc");
    // Zero is part of a started count; 10 is a count, not 1 then line-start.
    keys(&mut app, "10x");
    assert_eq!(text(&app), "a".repeat(9));
}

// traceability: untraced - R935-MODAL2-05 stale counts cannot target a later context (EX-672).
#[test]
fn modal_counts_context_changes_invalidate_without_replay() {
    let (mut app, _dir) = normal_app("abcdef");
    keys(&mut app, "3");
    assert!(app.commit_replace(6, 6, "!", "external"));
    keys(&mut app, "x");
    assert_eq!(text(&app), "abcdef!", "stale count consumed its terminator");
    app.cursor_col = 0;
    keys(&mut app, "x");
    assert_eq!(text(&app), "bcdef!");

    let (mut app, _dir) = normal_app("abcdef");
    keys(&mut app, "3");
    app.cursor_col = 2;
    keys(&mut app, "x");
    assert_eq!(text(&app), "abcdef", "caret moved outside this operation");
    keys(&mut app, "2");
    app.modal_editing.mode = super::modal_editing::Mode::Visual;
    keys(&mut app, "l");
    assert_eq!(app.cursor_col, 2, "mode change invalidates the count");

    let (mut app, _dir) = normal_app("abcdef");
    keys(&mut app, "2d");
    app.handle_mouse(&MouseInput::CursorPosition { row: 0, col: 3 });
    keys(&mut app, "l");
    assert_eq!(text(&app), "abcdef");

    let (mut app, _dir) = normal_app("abcdef");
    keys(&mut app, "4");
    let mut key = app.editor_state.document_key.unwrap();
    key.open_generation += 1;
    app.editor_state.document_key = Some(key);
    keys(&mut app, "x");
    assert_eq!(
        text(&app),
        "xabcdef",
        "reopened document: plain text, no replay"
    );

    let (mut app, _dir) = normal_app("abcdef");
    keys(&mut app, "3");
    app.handle_key("ctrl+z");
    keys(&mut app, "x");
    assert_eq!(text(&app), "bcdef", "history clears the count");

    let (mut app, _dir) = normal_app("abcdef");
    keys(&mut app, "3");
    app.handle_key("ctrl+shift+s");
    app.handle_key("esc");
    keys(&mut app, "x");
    assert_eq!(text(&app), "bcdef", "prompt takeover clears the count");

    let (mut app, _dir) = normal_app("abcdef");
    keys(&mut app, "3");
    app.handle_paste("zz");
    keys(&mut app, "x");
    assert_eq!(text(&app), "bcdef", "paste refusal clears the count");

    let (mut app, _dir) = normal_app("abcdef");
    keys(&mut app, "3");
    app.handle_key("ctrl+r");
    app.handle_key("ctrl+r");
    keys(&mut app, "x");
    assert_eq!(text(&app), "xabcdef", "view switch disables the subset");
}

// traceability: untraced - R935-MODAL2-06/07 denial keeps state and status stays bounded (EX-672).
#[test]
fn modal_counts_denial_paste_and_narrow_status() {
    let (mut app, _dir) = normal_app("abcdef");
    app.readonly = true;
    let rev = app.editor_state.document.revision();
    let history = app.editor_state.document.history().applied().len();
    keys(&mut app, "3x3dl3cl");
    assert_eq!(text(&app), "abcdef");
    assert_eq!(app.editor_state.document.revision(), rev);
    assert_eq!(app.editor_state.document.history().applied().len(), history);
    assert!(!app.status_line(80).0.contains("Insert"));

    let (mut app, _dir) = normal_app("abcdef");
    keys(&mut app, "3");
    assert!(
        app.status_line(80).0.contains("Normal 3"),
        "pending value shown"
    );
    keys(&mut app, "00");
    assert!(
        app.status_line(80).0.contains("Normal ?"),
        "invalid state shown"
    );
    for width in [1, 2, 3, 5, 80] {
        assert!(text_columns(&app.status_line(width).0) <= usize::from(width));
        assert_eq!(app.render_frame(width, 5).width(), width);
    }
    keys(&mut app, "x");
    assert_eq!(text(&app), "abcdef");
    assert!(app.status_line(80).0.contains("Normal"));
    assert!(!app.status_line(80).0.contains("Normal ?"));

    keys(&mut app, "3");
    let payload = "x:!";
    let mut screen = Screen::default();
    let decoded = editxr_terminal::decode_event(&crossterm::event::Event::Paste(payload.into()));
    let mut event = Some(decoded);
    loop_step(
        &mut app,
        &mut screen,
        (80, 24),
        &mut |_: &Frame| Ok(()),
        &mut |_| Ok(event.take().flatten()),
    )
    .unwrap();
    assert_eq!(text(&app), "abcdef");
    keys(&mut app, "x");
    assert_eq!(text(&app), "bcdef");
}

fn stops(app: &mut EditorApp, key: &str, n: usize) -> Vec<usize> {
    (0..n)
        .map(|_| {
            app.handle_key(key);
            app.cursor_col
        })
        .collect()
}

const WORD_LINE: &str = "foo, bar  e\u{301}界 👩\u{200d}💻x";

// traceability: untraced - R935-MODAL3-01 same-line word motions over ASCII, punctuation, whitespace and Unicode clusters (EX-678).
#[test]
fn modal_words_motions_stop_on_cluster_boundaries_and_keep_anchor() {
    let source = format!("{WORD_LINE}\r\nnext");
    let (mut app, _dir) = normal_app(&source);
    let len = WORD_LINE.len();
    assert_eq!(len, 29);
    let rev = app.editor_state.document.revision();
    assert_eq!(stops(&mut app, "w", 6), [3, 5, 10, 17, 29, 29]);
    assert_eq!(app.cursor_row, 0, "w never wraps to the next line");
    assert_eq!(stops(&mut app, "b", 6), [17, 10, 5, 3, 0, 0]);
    assert_eq!(stops(&mut app, "e", 7), [2, 3, 7, 13, 28, 29, 29]);
    assert_eq!(app.cursor_row, 0);
    app.goal_screen_col = Some(3);
    app.handle_key("w");
    assert_eq!(app.goal_screen_col, None, "word motion clears the goal");
    assert_eq!(app.editor_state.document.revision(), rev);
    assert_eq!(text(&app), source);

    app.cursor_col = 0;
    app.handle_key("v");
    for (key, col) in [("w", 3), ("e", 7), ("w", 10), ("b", 5)] {
        app.handle_key(key);
        assert_eq!(app.cursor_col, col, "{key}");
        assert_eq!(app.selection_anchor_col, Some(0), "anchor survives {key}");
        assert!(app.status_line(80).0.contains("Visual"));
    }
    keys(&mut app, "2w");
    assert_eq!(app.cursor_col, 17);
    keys(&mut app, "5b");
    assert_eq!(app.cursor_col, 0);
    keys(&mut app, "99w");
    assert_eq!(app.cursor_col, 29);
    assert_eq!(app.selection_anchor_col, Some(0));
    app.handle_key("esc");
    app.cursor_col = 0;
    keys(&mut app, "2w");
    assert_eq!(app.cursor_col, 5);
    keys(&mut app, "3e");
    assert_eq!(app.cursor_col, 28);
    keys(&mut app, "5b");
    assert_eq!(app.cursor_col, 0);
    let rev_before = app.editor_state.document.revision();
    keys(&mut app, "100w");
    assert_eq!(app.cursor_col, 0, "overflow count moves nothing");
    assert_eq!(app.editor_state.document.revision(), rev_before);
}

// traceability: untraced - R935-MODAL3-02 word operators publish one transaction with inclusive de/ce and undo/redo (EX-678).
#[test]
fn modal_words_operators_are_one_transaction_with_inclusive_end() {
    let cases: [(&str, usize, &str, &str); 3] = [
        ("foo bar baz\r\n", 0, "dw", "bar baz\r\n"),
        ("foo bar baz\r\n", 8, "db", "foo baz\r\n"),
        ("foo bar baz\r\n", 0, "de", " bar baz\r\n"),
    ];
    for (source, col, seq, want) in cases {
        let (mut app, _dir) = normal_app(source);
        app.cursor_col = col;
        let rev = app.editor_state.document.revision().get();
        let history = app.editor_state.document.history().applied().len();
        keys(&mut app, seq);
        assert_eq!(text(&app), want, "{seq}");
        assert_eq!(app.editor_state.document.revision().get(), rev + 1, "{seq}");
        assert_eq!(
            app.editor_state.document.history().applied().len(),
            history + 1,
            "{seq}"
        );
        assert!(app.status_line(80).0.contains("Normal"), "{seq}");
        app.handle_key("ctrl+z");
        assert_eq!(text(&app), source, "{seq} undo is one step");
        app.handle_key("ctrl+y");
        assert_eq!(text(&app), want, "{seq} redo is one step");
    }
    // The final cluster of the word is whole: a combining mark and a CJK char are not split.
    let (mut app, _dir) = normal_app("ae\u{301}界 z\r\n");
    keys(&mut app, "de");
    assert_eq!(text(&app), " z\r\n");
    // Last word on the line: de stops before the terminator.
    let (mut app, _dir) = normal_app("ab cd\r\nnext");
    app.cursor_col = 3;
    keys(&mut app, "de");
    assert_eq!(text(&app), "ab \r\nnext");
    let (mut app, _dir) = normal_app("ab cd\r\nnext");
    app.cursor_col = 3;
    keys(&mut app, "dw");
    assert_eq!(text(&app), "ab \r\nnext");

    for (source, col, seq, want) in [
        ("foo bar", 0, "cw", "Xbar"),
        ("foo bar", 4, "cb", "Xbar"),
        ("foo bar", 0, "ce", "X bar"),
    ] {
        let (mut app, _dir) = normal_app(source);
        app.cursor_col = col;
        let rev = app.editor_state.document.revision().get();
        keys(&mut app, seq);
        assert!(app.status_line(80).0.contains("Insert"), "{seq}");
        assert_eq!(app.editor_state.document.revision().get(), rev + 1, "{seq}");
        app.handle_key("X");
        app.handle_key("esc");
        assert_eq!(text(&app), want, "{seq}");
    }
}

// traceability: untraced - R935-MODAL3-01/02 counted word motions and operators are one range transaction (EX-678).
#[test]
fn modal_words_counted_operators_are_single_range_transactions() {
    let (mut app, _dir) = normal_app("a b c d e\n");
    let rev = app.editor_state.document.revision().get();
    let history = app.editor_state.document.history().applied().len();
    keys(&mut app, "2dw");
    assert_eq!(text(&app), "c d e\n");
    assert_eq!(app.editor_state.document.revision().get(), rev + 1);
    assert_eq!(
        app.editor_state.document.history().applied().len(),
        history + 1
    );
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "a b c d e\n");

    let (mut app, _dir) = normal_app("foo bar baz\n");
    let rev = app.editor_state.document.revision().get();
    keys(&mut app, "2ce");
    assert_eq!(text(&app), " baz\n");
    assert_eq!(app.editor_state.document.revision().get(), rev + 1);
    assert!(app.status_line(80).0.contains("Insert"));
    app.handle_key("esc");
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "foo bar baz\n");

    let (mut app, _dir) = normal_app("foo bar baz\n");
    app.cursor_col = 11;
    keys(&mut app, "2db");
    assert_eq!(text(&app), "foo \n");
    // Counts beyond the line clamp to the line and still delete one range.
    let (mut app, _dir) = normal_app("foo bar\nnext\n");
    keys(&mut app, "99dw");
    assert_eq!(text(&app), "\nnext\n");
    assert_eq!(app.editor_state.document.history().applied().len(), 1);

    let (mut app, _dir) = normal_app("foo bar\n");
    let rev = app.editor_state.document.revision();
    for seq in ["100dw", "100w", "100cw"] {
        keys(&mut app, seq);
        assert_eq!(text(&app), "foo bar\n", "{seq}");
        assert_eq!(app.editor_state.document.revision(), rev, "{seq}");
        assert!(app.status_line(80).0.contains("Normal"), "{seq}");
        app.cursor_col = 0;
    }
}

// traceability: untraced - R935-MODAL3-03 endpoint no-ops, read-only, stale context and unsupported pairs never mutate (EX-678).
#[test]
fn modal_words_noops_denial_and_stale_context_do_not_mutate() {
    let (mut app, _dir) = normal_app("foo bar\r\nnext");
    let rev = app.editor_state.document.revision();
    let history = app.editor_state.document.history().applied().len();
    for (col, seq) in [
        (0, "db"),
        (0, "cb"),
        (7, "dw"),
        (7, "de"),
        (7, "cw"),
        (7, "ce"),
    ] {
        app.cursor_col = col;
        keys(&mut app, seq);
        assert_eq!(text(&app), "foo bar\r\nnext", "{seq}");
        assert_eq!(app.editor_state.document.revision(), rev, "{seq}");
        assert_eq!(app.editor_state.document.history().applied().len(), history);
        assert!(app.status_line(80).0.contains("Normal"), "{seq}");
        assert_eq!(app.cursor_row, 0, "{seq}");
    }
    app.cursor_col = 0;
    for seq in ["dj", "dk"] {
        keys(&mut app, seq);
        assert_eq!(text(&app), "foo bar\r\nnext", "{seq}");
        assert_eq!(app.editor_state.document.revision(), rev, "{seq}");
        assert!(app.modal_editing.pending.is_none(), "{seq}");
        assert!(app.status_line(80).0.contains("Normal"), "{seq}");
    }

    let (mut app, _dir) = normal_app("foo bar");
    app.readonly = true;
    let rev = app.editor_state.document.revision();
    for seq in ["dw", "de", "cw", "ce", "2dw", "2cw"] {
        keys(&mut app, seq);
        assert_eq!(text(&app), "foo bar", "{seq}");
        assert_eq!(app.editor_state.document.revision(), rev, "{seq}");
        assert!(!app.status_line(80).0.contains("Insert"), "{seq}");
    }

    let (mut app, _dir) = normal_app("foo bar");
    keys(&mut app, "d");
    assert!(app.commit_replace(7, 7, "!", "external"));
    keys(&mut app, "w");
    assert_eq!(text(&app), "foo bar!", "stale revision cancels d");
    keys(&mut app, "c");
    app.cursor_col = 2;
    keys(&mut app, "e");
    assert_eq!(text(&app), "foo bar!", "moved caret cancels c");
    assert!(!app.status_line(80).0.contains("Insert"));
    assert!(app.modal_editing.pending.is_none());
}

// traceability: untraced - R935-MODAL3-04 w b e are plain text when Disabled or in Insert (EX-678).
#[test]
fn modal_words_keys_are_text_when_disabled_or_insert() {
    let (mut app, _dir) = create_test_app("");
    app.handle_key("ctrl+r");
    keys(&mut app, "web");
    assert_eq!(text(&app), "web");
    toggle(&mut app);
    app.handle_key("i");
    keys(&mut app, "web");
    assert_eq!(text(&app), "webweb");
    app.handle_key("esc");
    app.cursor_col = 0;
    keys(&mut app, "w");
    assert_eq!(app.cursor_col, 6, "Normal w clamps to the line end");
}

// traceability: untraced - R935-MODAL3-05 open prompt owns paste before the Normal/Visual refusal (EX-678).
#[test]
fn modal_words_prompt_paste_refusal_precedes_normal_visual_refusal() {
    let prompt = "Paste goes to the document: close the open prompt first";
    let subset = "Paste/cut unavailable in Normal/Visual subset; use Insert";
    for visual in [false, true] {
        let (mut app, _dir) = normal_app("abc def");
        if visual {
            app.handle_key("v");
        } else {
            keys(&mut app, "d");
        }
        app.handle_key("ctrl+shift+s");
        assert!(app.save_as_destination.is_some());
        let dest = app.save_as_destination.clone();
        app.notification = None;
        app.handle_paste("zz");
        assert_eq!(app.notification.as_deref(), Some(prompt), "visual={visual}");
        assert!(app.modal_editing.pending.is_none());
        assert_eq!(app.save_as_destination, dest, "prompt untouched");
        assert_eq!(text(&app), "abc def");
        app.handle_key("esc");
        app.notification = None;
        app.handle_paste("zz");
        assert_eq!(app.notification.as_deref(), Some(subset), "visual={visual}");
        assert_eq!(text(&app), "abc def");
    }
}

fn pristine(app: &EditorApp) -> (BufferRevision, usize) {
    (
        app.editor_state.document.revision(),
        app.editor_state.document.history().applied().len(),
    )
}

// traceability: untraced - R935-MODAL4-01 gg and G through the real router (EX-663).
#[test]
fn modal_subset_gg_and_g_move_to_document_ends_and_keep_visual_anchor() {
    let (mut app, _dir) = normal_app("one\ntwo\nthree\nfour\nfive");
    let before = pristine(&app);
    keys(&mut app, "jjl");
    assert_eq!((app.cursor_row, app.cursor_col), (2, 1));
    keys(&mut app, "G");
    assert_eq!((app.cursor_row, app.cursor_col), (4, 0));
    keys(&mut app, "jl");
    keys(&mut app, "gg");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert!(app.goal_screen_col.is_none());
    assert_eq!(pristine(&app), before);
    assert!(app.modal_editing.pending.is_none());

    keys(&mut app, "jjv");
    assert_eq!(app.selection_anchor_row, Some(2));
    keys(&mut app, "G");
    assert_eq!((app.cursor_row, app.cursor_col), (4, 0));
    assert_eq!(app.selection_anchor_row, Some(2));
    assert_eq!(app.selection_anchor_col, Some(0));
    let (start, end) = app.selection_range().unwrap();
    assert_eq!((start, end), (8, 19), "half-open range reaches last row");
    keys(&mut app, "gg");
    assert_eq!(app.selection_anchor_row, Some(2));
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert!(app.status_line(80).0.contains("Visual"));
    assert_eq!(pristine(&app), before);
}

// traceability: untraced - R935-MODAL4-02 dd LF and CRLF terminators (EX-663).
#[test]
fn modal_subset_dd_deletes_line_with_lf_and_crlf_terminators() {
    for (source, after, row) in [
        ("ab\ncd\nef\n", "ab\nef\n", 1),
        ("ab\r\ncd\r\nef\r\n", "ab\r\nef\r\n", 1),
        ("ab\r\n\r\ncd", "ab\r\ncd", 1),
        ("ab\n\ncd\n", "ab\ncd\n", 1),
        ("x\r\ny\n", "y\n", 0),
    ] {
        let (mut app, _dir) = normal_app(source);
        let target = usize::from(!source.starts_with('x'));
        keys(&mut app, &"j".repeat(target));
        app.cursor_col = app.current_line_content().len().min(1);
        keys(&mut app, "dd");
        assert_eq!(text(&app), after, "{source:?}");
        assert_eq!((app.cursor_row, app.cursor_col), (row, 0), "{source:?}");
        assert!(app.status_line(80).0.contains("Normal"));
    }
    // A mixed document keeps every untouched terminator exactly.
    let (mut app, _dir) = normal_app("a\r\nb\nc\r\n");
    keys(&mut app, "jdd");
    assert_eq!(text(&app), "a\r\nc\r\n");
}

// traceability: untraced - R935-MODAL4-02 final unterminated line (EX-663).
#[test]
fn modal_subset_dd_on_unterminated_final_line_removes_previous_terminator() {
    for (source, after) in [
        ("ab\ncd", "ab"),
        ("ab\r\ncd", "ab"),
        ("ab\r\ncd\r\nef", "ab\r\ncd"),
    ] {
        let (mut app, _dir) = normal_app(source);
        keys(&mut app, "G");
        keys(&mut app, "dd");
        assert_eq!(text(&app), after, "{source:?}");
        assert_eq!(app.cursor_col, 0, "{source:?}");
        assert_eq!(app.cursor_row, after.matches('\n').count(), "{source:?}");
        app.handle_key("ctrl+z");
        assert_eq!(text(&app), source, "undo restores exact bytes");
        app.handle_key("ctrl+y");
        assert_eq!(text(&app), after);
    }
}

// traceability: untraced - R935-MODAL4-02 single-line and empty documents (EX-663).
#[test]
fn modal_subset_dd_single_line_and_empty_document_contracts() {
    let (mut app, _dir) = normal_app("only line");
    keys(&mut app, "dd");
    assert_eq!(text(&app), "");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "only line");

    let (mut app, _dir) = normal_app("");
    let before = pristine(&app);
    keys(&mut app, "dd");
    assert_eq!(text(&app), "");
    assert_eq!(pristine(&app), before, "empty document dd is a no-op");
    assert!(app.status_line(80).0.contains("Normal"));

    let (mut app, _dir) = normal_app("\n");
    keys(&mut app, "dd");
    assert_eq!(text(&app), "", "terminator-only line is deleted whole");
    let (mut app, _dir) = normal_app("\r\n");
    keys(&mut app, "dd");
    assert_eq!(text(&app), "");
}

// traceability: untraced - R935-MODAL4-02 one revision, one undo (EX-663).
#[test]
fn modal_subset_dd_is_one_revision_and_one_undo() {
    let source = "e\u{301}界👩‍💻\r\nsecond\r\nthird";
    let (mut app, _dir) = normal_app(source);
    let (rev, hist) = (app.editor_state.document.revision().get(), pristine(&app).1);
    keys(&mut app, "dd");
    assert_eq!(text(&app), "second\r\nthird");
    assert_eq!(app.editor_state.document.revision().get(), rev + 1);
    assert_eq!(pristine(&app).1, hist + 1);
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), source);
    app.handle_key("ctrl+y");
    assert_eq!(text(&app), "second\r\nthird");
    assert_eq!(app.editor_state.document.revision().get(), rev + 3);
}

// traceability: untraced - R935-MODAL4-03 cc content only (EX-663).
#[test]
fn modal_subset_cc_deletes_content_only_and_enters_insert_after_success() {
    for (source, after) in [
        ("ab\ncd\nef", "ab\n!\nef"),
        ("ab\r\ncd\r\nef", "ab\r\n!\r\nef"),
    ] {
        let (mut app, _dir) = normal_app(source);
        let rev = app.editor_state.document.revision().get();
        keys(&mut app, "jlcc");
        assert!(app.status_line(80).0.contains("Insert"));
        assert_eq!(app.editor_state.document.revision().get(), rev + 1);
        assert_eq!((app.cursor_row, app.cursor_col), (1, 0));
        keys(&mut app, "!");
        assert_eq!(text(&app), after);
        app.handle_key("esc");
        app.handle_key("ctrl+z");
        assert_eq!(
            text(&app),
            source.replace("cd", ""),
            "typing undoes separately"
        );
        app.handle_key("ctrl+z");
        assert_eq!(text(&app), source);
    }
    let (mut app, _dir) = normal_app("e\u{301}界👩‍💻\r\nx");
    keys(&mut app, "cc");
    assert_eq!(text(&app), "\r\nx", "grapheme content removed, CRLF kept");
    app.handle_key("esc");
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "e\u{301}界👩‍💻\r\nx");
    // Final line without terminator.
    let (mut app, _dir) = normal_app("ab\ncd");
    keys(&mut app, "Gcc");
    assert_eq!(text(&app), "ab\n");
}

// traceability: untraced - R935-MODAL4-03 cc on empty line (EX-663).
#[test]
fn modal_subset_cc_on_empty_line_is_noop() {
    for source in ["\nabc", "\r\nabc", "abc\n"] {
        let (mut app, _dir) = normal_app(source);
        if source.starts_with("abc") {
            keys(&mut app, "G");
        }
        let before = pristine(&app);
        keys(&mut app, "cc");
        assert_eq!(text(&app), source);
        assert_eq!(pristine(&app), before);
        assert!(app.status_line(80).0.contains("Normal"), "{source:?}");
    }
}

// traceability: untraced - R935-MODAL4-04 o and O terminators (EX-663).
#[test]
fn modal_subset_o_and_upper_o_insert_matching_terminator_and_enter_insert() {
    for (source, below, above) in [
        ("ab\ncd\n", "ab\ncd\n\n", "ab\n\ncd\n"),
        ("ab\r\ncd\r\n", "ab\r\ncd\r\n\r\n", "ab\r\n\r\ncd\r\n"),
    ] {
        let (mut app, _dir) = normal_app(source);
        keys(&mut app, "jo");
        assert_eq!(text(&app), below, "{source:?}");
        assert_eq!((app.cursor_row, app.cursor_col), (2, 0));
        assert!(app.status_line(80).0.contains("Insert"));
        keys(&mut app, "z");
        app.handle_key("esc");
        app.handle_key("ctrl+z");
        app.handle_key("ctrl+z");
        assert_eq!(text(&app), source, "undo restores exact bytes");
        let (mut app, _dir) = normal_app(source);
        keys(&mut app, "jlO");
        assert_eq!(text(&app), above, "{source:?}");
        assert_eq!((app.cursor_row, app.cursor_col), (1, 0));
        assert!(app.status_line(80).0.contains("Insert"));
        assert!(!text(&app).contains("\r\r"));
    }
    // Final line without a terminator takes the first terminator found.
    let (mut app, _dir) = normal_app("a\r\nb");
    keys(&mut app, "Go");
    assert_eq!(text(&app), "a\r\nb\r\n");
    assert_eq!((app.cursor_row, app.cursor_col), (2, 0));
    let (mut app, _dir) = normal_app("a\r\nb");
    keys(&mut app, "GO");
    assert_eq!(text(&app), "a\r\n\r\nb");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 0));
    // Empty document and a lone-LF document.
    let (mut app, _dir) = normal_app("");
    keys(&mut app, "o");
    assert_eq!(text(&app), "\n");
    // Mixed document: never a lone CR, and the terminator rule is explicit.
    let (app, _dir) = normal_app("a\nb\r\nc");
    assert_eq!(app.open_line_terminator(0), "\n");
    assert_eq!(app.open_line_terminator(1), "\r\n");
    assert_eq!(
        app.open_line_terminator(2),
        "\n",
        "first terminator in the document"
    );
    let (app, _dir) = normal_app("a\r\nb\nc");
    assert_eq!(app.open_line_terminator(2), "\r\n");
    let (mut app, _dir) = normal_app("a\r\nb\nc\r\n");
    keys(&mut app, "jo");
    assert!(!text(&app).replace("\r\n", "").contains('\r'));
    // The sniff is bounded to the first 64 KiB.
    let far = format!("{}\r\nz", "x".repeat(70_000));
    let (app, _dir) = normal_app(&far);
    assert_eq!(app.open_line_terminator(1), "\n");
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_pending_key (accepting 3gg, 2o, dG or other refused linewise sequences fails modal_subset_counted_and_malformed_linewise_sequences_are_consumed).
// traceability: untraced - R935-MODAL4-05 refused sequences (EX-663).
#[test]
fn modal_subset_counted_and_malformed_linewise_sequences_are_consumed() {
    let (mut app, _dir) = normal_app("ab\ncd\nef");
    let before = pristine(&app);
    for seq in [
        "2dd", "2cc", "3gg", "2o", "2O", "gx", "dc", "cd", "dgg", "dG", "dj", "dk", "yy", "g2",
        "gd",
    ] {
        keys(&mut app, seq);
        assert_eq!(text(&app), "ab\ncd\nef", "{seq}");
        assert_eq!(pristine(&app), before, "{seq}");
        assert!(app.modal_editing.pending.is_none(), "{seq} left pending");
        assert!(app.status_line(80).0.contains("Normal"), "{seq}");
        assert_eq!((app.cursor_row, app.cursor_col), (0, 0), "{seq}");
        assert!(
            app.notification.is_some(),
            "{seq} must show the unsupported notice"
        );
        app.notification = None;
    }
    // The following independent key follows the ordinary route.
    keys(&mut app, "gxl");
    assert_eq!(app.cursor_col, 1);
    keys(&mut app, "ggx");
    assert_eq!(text(&app), "b\ncd\nef");
}

// traceability: untraced - R935-MODAL4-06 stale pending g, d and c (EX-663).
#[test]
fn modal_subset_pending_g_and_operators_cancel_on_every_boundary() {
    for first in ["g", "d", "c"] {
        let (mut app, _dir) = normal_app("ab\ncd\nef");
        keys(&mut app, "j");
        keys(&mut app, first);
        assert!(app.modal_editing.pending.is_some());
        assert!(app.commit_replace(0, 0, "Z", "external"));
        (app.cursor_row, app.cursor_col) = (1, 0);
        let rev = app.editor_state.document.revision();
        let after = text(&app);
        keys(&mut app, if first == "g" { "g" } else { first });
        assert_eq!(text(&app), after, "{first}: stale revision");
        assert_eq!(app.editor_state.document.revision(), rev);
        assert!(app.modal_editing.pending.is_none());
        assert_eq!(app.cursor_row, 1, "{first}: stale gg must not move");

        let (mut app, _dir) = normal_app("ab\ncd\nef");
        keys(&mut app, first);
        app.cursor_col = 1;
        keys(&mut app, if first == "g" { "g" } else { first });
        assert_eq!(text(&app), "ab\ncd\nef", "{first}: moved caret");
        assert_eq!(app.cursor_row, 0);

        for boundary in ["esc", "ctrl+z", "ctrl+p"] {
            let (mut app, _dir) = normal_app("ab\ncd\nef");
            keys(&mut app, "j");
            keys(&mut app, first);
            app.handle_key(boundary);
            if boundary == "ctrl+p" {
                app.handle_key("esc");
            }
            assert!(app.modal_editing.pending.is_none(), "{first} {boundary}");
            keys(&mut app, if first == "g" { "g" } else { first });
            assert_eq!(text(&app), "ab\ncd\nef", "{first} {boundary}");
        }
    }
    // Disabling and re-enabling the subset drops pending g.
    let (mut app, _dir) = normal_app("ab\ncd");
    keys(&mut app, "jg");
    toggle(&mut app);
    toggle(&mut app);
    keys(&mut app, "g");
    assert_eq!(
        app.cursor_row, 1,
        "a lone g after re-enable only starts pending"
    );
    // Mouse caret move cancels pending.
    let (mut app, _dir) = normal_app("ab\ncd");
    keys(&mut app, "jg");
    app.modal_after_mouse();
    keys(&mut app, "g");
    assert_eq!(app.cursor_row, 1);
}

// traceability: untraced - R935-MODAL4-07 denial paths (EX-663).
#[test]
fn modal_subset_linewise_edits_respect_readonly_conflict_and_commit_denial() {
    let source = "ab\ncd\nef";
    let (mut app, _dir) = normal_app(source);
    app.readonly = true;
    let before = pristine(&app);
    for seq in ["dd", "cc", "o", "O", "jdd", "Gdd"] {
        keys(&mut app, seq);
        assert_eq!(text(&app), source, "{seq}");
        assert_eq!(pristine(&app), before, "{seq}");
        assert!(!app.status_line(80).0.contains("Insert"), "{seq}");
        assert!(app.modal_editing.pending.is_none());
    }
    // Injected semantic denial: the reducer is read-only while the app-level flag is
    // clear, so the modal handler decides to edit and the commit is refused.
    let (mut app, _dir) = normal_app(source);
    app.editor_state.set_read_only(true);
    assert!(!app.commit_replace(0, 1, "", "probe"), "denial is injected");
    let before = pristine(&app);
    for seq in ["dd", "cc", "o", "O", "jdd", "Gdd"] {
        keys(&mut app, seq);
        assert_eq!(text(&app), source, "{seq}");
        assert_eq!(pristine(&app), before, "{seq}");
        assert!(!app.status_line(80).0.contains("Insert"), "{seq}");
        assert!(app.modal_editing.pending.is_none(), "{seq}");
    }
    // Conflict prompt priority: nothing reaches the modal handler.
    let (mut app, _dir) = normal_app(source);
    app.editor_state.conflict_modal = Some(editxr_core::state::ConflictModal {
        local_revision: app.editor_state.document.revision(),
        disk_identity: editxr_core::state::DiskIdentity {
            len: 1,
            modified: None,
            unix_ids: None,
            content_sha256: None,
        },
        path_key: app.editor_state.path_key.clone().unwrap(),
    });
    let before = pristine(&app);
    for seq in ["dd", "cc", "o", "O"] {
        keys(&mut app, seq);
        assert_eq!(text(&app), source, "{seq}");
        assert_eq!(pristine(&app), before, "{seq}");
        assert!(!app.status_line(80).0.contains("Insert"), "{seq}");
    }
}

// traceability: untraced - R935-MODAL4-01..04 keys are text when Disabled or in Insert (EX-663).
#[test]
fn modal_subset_linewise_keys_are_text_in_insert_and_modeless() {
    let (mut app, _dir) = create_test_app("");
    app.handle_key("ctrl+r");
    keys(&mut app, "ggGddccoO");
    assert_eq!(text(&app), "ggGddccoO");
    toggle(&mut app);
    keys(&mut app, "i");
    keys(&mut app, "ggGddccoO");
    assert_eq!(text(&app), "ggGddccoOggGddccoO");
    assert!(app.status_line(80).0.contains("Insert"));
}

fn modal_app(source: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(source);
    let _ = app.render_frame(80, 24);
    app.handle_key("ctrl+r");
    toggle(&mut app);
    (app, dir)
}

fn word_motion_work(key: &str, len: usize) -> usize {
    let line = "a".repeat(len);
    let source = if matches!(key, "j" | "k") {
        format!("{line}\n{line}\n")
    } else {
        format!("{line}\n")
    };
    let (mut app, _dir) = modal_app(&source);
    if key == "j" {
        app.handle_key("g");
        app.handle_key("g");
    }
    if key == "k" {
        app.handle_key("G");
        app.handle_key("k");
    }
    if matches!(key, "b" | "j" | "k") {
        app.handle_key("$");
    }
    modal_editing::reset_motion_work();
    app.handle_key(key);
    let work = modal_editing::motion_work();
    match key {
        "j" => assert_eq!((app.cursor_row, app.cursor_col), (1, len)),
        "k" => assert_eq!((app.cursor_row, app.cursor_col), (0, len)),
        _ => {}
    }
    work
}

// traceability: untraced - AUD-EDITING-01 linear word motions (#663).
#[test]
fn aud_editing_01_word_motions_over_a_long_word_are_linear() {
    for key in ["w", "b", "e", "j", "k"] {
        let (small, large) = (word_motion_work(key, 5_000), word_motion_work(key, 10_000));
        assert!(
            small > 0 && large <= small * 3,
            "`{key}`: 2x input work {large} against {small}"
        );
        let big = word_motion_work(key, 40_000);
        assert!(
            big > 0 && big <= small * 9,
            "`{key}`: 8x input work {big} against {small}"
        );
    }
}

// traceability: untraced - AUD-EDITING-01 destinations equal the old cluster-stepping result.
#[test]
fn aud_editing_01_word_destinations_keep_unicode_and_class_boundaries() {
    let line = "foo  e\u{301}x.bar 界界 👩\u{200d}💻!? tail";
    let stepped_next = |col: usize| {
        let class = |at: usize| {
            let end = next_cluster_boundary(line, at).min(line.len());
            cluster_class(&line[at..end])
        };
        let mut pos = col;
        if pos < line.len() && class(pos) != WordClass::Whitespace {
            let c = class(pos);
            while pos < line.len() && class(pos) == c {
                pos = next_cluster_boundary(line, pos).min(line.len());
            }
        }
        while pos < line.len() && class(pos) == WordClass::Whitespace {
            pos = next_cluster_boundary(line, pos).min(line.len());
        }
        pos
    };
    let mut col = 0;
    while col < line.len() {
        assert_eq!(word_next(line, col), stepped_next(col), "w from {col}");
        col = next_cluster_boundary(line, col).min(line.len());
    }
    let class_at = |at: usize| {
        let end = next_cluster_boundary(line, at).min(line.len());
        cluster_class(&line[at..end])
    };
    let stepped_end = |col: usize| {
        let mut pos = next_cluster_boundary(line, col.min(line.len())).min(line.len());
        while pos < line.len() && class_at(pos) == WordClass::Whitespace {
            pos = next_cluster_boundary(line, pos).min(line.len());
        }
        if pos >= line.len() {
            return line.len();
        }
        let class = class_at(pos);
        loop {
            let next = next_cluster_boundary(line, pos).min(line.len());
            if next >= line.len() || class_at(next) != class {
                return pos;
            }
            pos = next;
        }
    };
    let stepped_prev = |col: usize| {
        let mut pos = prev_cluster_boundary(line, col.min(line.len()));
        while pos > 0 && class_at(pos) == WordClass::Whitespace {
            pos = prev_cluster_boundary(line, pos);
        }
        if class_at(pos) == WordClass::Whitespace {
            return 0;
        }
        let class = class_at(pos);
        while pos > 0 {
            let before = prev_cluster_boundary(line, pos);
            if class_at(before) != class {
                break;
            }
            pos = before;
        }
        pos
    };
    let mut col = 0;
    loop {
        assert_eq!(word_end(line, col), stepped_end(col), "e from {col}");
        assert_eq!(word_prev(line, col), stepped_prev(col), "b from {col}");
        if col >= line.len() {
            break;
        }
        col = next_cluster_boundary(line, col).min(line.len());
    }
    assert_eq!(word_next(line, 0), 5);
    assert_eq!(word_end(line, 0), 2);
    assert_eq!(word_prev(line, line.len()), line.len() - 4);
    assert_eq!(word_prev(line, 0), 0);
    assert_eq!(word_next("", 0), 0);
    assert_eq!(word_prev("", 0), 0);
    assert_eq!(word_end("", 0), 0);
    assert_eq!(word_prev("   ", 3), 0);
}

// traceability: untraced - AUD-EDITING-02 dd on the empty phantom last row.
#[test]
fn aud_editing_02_dd_on_empty_phantom_last_row_is_a_noop() {
    let (mut app, _dir) = modal_app("a\nb\n");
    app.handle_key("G");
    assert_eq!(app.cursor_row, 2);
    let rev = app.editor_state.document.revision();
    app.handle_key("d");
    app.handle_key("d");
    assert_eq!(text(&app), "a\nb\n");
    assert_eq!(app.editor_state.document.revision(), rev);
    // A nonempty final unterminated row keeps the existing contract.
    let (mut app, _dir) = modal_app("a\nb");
    app.handle_key("G");
    app.handle_key("d");
    app.handle_key("d");
    assert_eq!(text(&app), "a");
}

// traceability: untraced - AUD-EDITING-03 navigation keys pass through Normal and Visual.
#[test]
fn aud_editing_03_navigation_keys_move_the_caret_in_normal_and_visual() {
    let (mut app, _dir) = modal_app("abc\ndef\n");
    app.handle_key("g");
    app.handle_key("g");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    app.handle_key("down");
    assert_eq!(app.cursor_row, 1);
    app.handle_key("home");
    app.handle_key("right");
    assert_eq!(app.cursor_col, 1);
    app.handle_key("end");
    assert_eq!(app.cursor_col, 3);
    app.handle_key("home");
    assert_eq!(app.cursor_col, 0);
    app.handle_key("up");
    assert_eq!(app.cursor_row, 0);
    app.handle_key("left");
    assert_eq!(text(&app), "abc\ndef\n");
    assert!(app.status_line(80).0.contains("Normal"));
    // Visual keeps its anchor across the passed-through keys.
    app.handle_key("g");
    app.handle_key("g");
    app.handle_key("v");
    app.handle_key("right");
    app.handle_key("right");
    assert_eq!(app.selection_range(), Some((0, 2)));
    app.handle_key("down");
    let (start, end) = app.selection_range().unwrap();
    assert_eq!(start, 0);
    assert!(end > 4, "selection extends across rows: {end}");
    assert!(app.status_line(80).0.contains("Visual"));
    // Delete acts like `d` in Visual and like `x` in Normal.
    app.handle_key("delete");
    let rest = "abc\ndef\n"[end..].to_owned();
    assert_eq!(text(&app), rest);
    app.handle_key("delete");
    let after_x = if rest.starts_with('\n') {
        rest.clone()
    } else {
        rest[1..].to_owned()
    };
    assert_eq!(text(&app), after_x);
    // A pending operator is cleared, not replayed.
    let kept = text(&app);
    app.handle_key("d");
    app.handle_key("right");
    assert!(app.modal_editing.pending.is_none());
    assert_eq!(text(&app), kept);
}

// traceability: untraced - AUD-EDITING-03 read-only keeps bytes.
#[test]
fn aud_editing_03_enter_tab_backspace_stay_refused_in_normal() {
    let (mut app, _dir) = modal_app("abc\n");
    let rev = app.editor_state.document.revision();
    for key in ["enter", "tab", "backspace", "shift+right"] {
        app.handle_key(key);
    }
    assert_eq!(text(&app), "abc\n");
    assert_eq!(app.editor_state.document.revision(), rev);
    assert_eq!(app.cursor_col, 0);
}

// traceability: untraced - AUD-EDITING-04/05 modal edits retire secondary cursors.
#[test]
fn aud_editing_04_modal_open_line_and_delete_retire_secondary_cursors() {
    let (mut app, _dir) = create_test_app("ab\ncd\n");
    let _ = app.render_frame(80, 24);
    app.handle_key("ctrl+r");
    assert!(app.add_secondary_cursor_at(1, 1));
    toggle(&mut app);
    app.handle_key("o");
    assert_eq!(text(&app), "ab\n\ncd\n");
    assert!(!app.has_secondary_cursors());
    let rev = app.editor_state.document.revision();
    app.handle_key("x");
    assert_ne!(app.editor_state.document.revision(), rev);
    assert_eq!(text(&app), "ab\nx\ncd\n");
    app.handle_key("esc");
    app.handle_key("0");
    assert!(app.add_secondary_cursor_at(2, 1));
    app.handle_key("x");
    assert_eq!(text(&app), "ab\n\ncd\n");
    assert!(!app.has_secondary_cursors());
}

// traceability: untraced - AUD-EDITING-05 Esc clears secondary cursors in modal mode.
#[test]
fn aud_editing_05_modal_esc_clears_secondary_cursors_without_mutation() {
    let (mut app, _dir) = create_test_app("ab\ncd\n");
    let _ = app.render_frame(80, 24);
    app.handle_key("ctrl+r");
    assert!(app.add_secondary_cursor_at(1, 1));
    toggle(&mut app);
    let rev = app.editor_state.document.revision();
    app.handle_key("esc");
    assert!(!app.has_secondary_cursors());
    assert_eq!(app.editor_state.document.revision(), rev);
    assert_eq!(text(&app), "ab\ncd\n");
}

// ---- PV-MODFN (#663): `^` moves to the first nonblank grapheme of the line ----

// D9: reading the raw LF/CRLF terminator is an equivalent mutant: its cluster
// starts at content.len(), the same result as an all-blank trimmed line. It is
// not claimed killed; scanning into the next line is the distinct fault below.

fn caret_motion_work(len: usize) -> usize {
    let source = format!("{}tail\n", " \t".repeat(len / 2));
    let (mut app, _dir) = modal_app(&source);
    app.handle_key("$");
    modal_editing::reset_motion_work();
    app.handle_key("^");
    let work = modal_editing::motion_work();
    assert_eq!((app.cursor_row, app.cursor_col), (0, len));
    work
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_motion (treating all Unicode whitespace as blank, scanning bytes instead of display_clusters, or changing cursor_row fails pv_modfn_01_02_03_first_nonblank_grapheme_lf_crlf_and_linear_indentation).
// traceability: untraced - PV-MODFN-01, PV-MODFN-02, PV-MODFN-03 (#663) `^` moves to first non-space/non-tab display cluster on LF and CRLF lines in linear time
#[test]
fn pv_modfn_01_02_03_first_nonblank_grapheme_lf_crlf_and_linear_indentation() {
    let cases: &[(&str, usize)] = &[
        ("\t  hello", 3),
        ("", 0),
        ("   \t ", 5),
        ("\u{a0}x", 0),
        ("  \u{3000}x", 2),
        (" \u{301}x", 0),
        ("  \t \u{301}x", 3),
        ("  界x", 2),
        (" \t👩\u{200d}💻x", 2),
    ];
    for &(line, expected_col) in cases {
        for term in ["\n", "\r\n", ""] {
            let doc = format!("prefix\n{line}{term}");
            let (mut app, _dir) = normal_app(&doc);
            app.handle_key("j");
            app.handle_key("$");
            app.notification = None;
            let before = pristine(&app);
            app.handle_key("^");
            assert_eq!(
                (app.cursor_row, app.cursor_col, app.notification.as_deref()),
                (1, expected_col, None),
                "from end on {line:?} with {term:?}"
            );
            // Pressing `^` again when already at the target cluster is a no-op (PV-MODFN-03 / D7).
            app.handle_key("^");
            assert_eq!((app.cursor_row, app.cursor_col), (1, expected_col));
            // Pressing `^` from column 0 also lands on expected_col.
            app.handle_key("0");
            app.handle_key("^");
            assert_eq!((app.cursor_row, app.cursor_col), (1, expected_col));
            assert_eq!(text(&app), doc);
            assert_eq!(pristine(&app), before);
        }
    }
    let (small, large) = (caret_motion_work(5_000), caret_motion_work(10_000));
    assert!(
        small > 0 && large <= small * 3,
        "`^`: 2x input work {large} against {small}"
    );
    let big = caret_motion_work(40_000);
    assert!(
        big > 0 && big <= small * 9,
        "`^`: 8x input work {big} against {small}"
    );
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_motion (clearing Visual selection anchor, keeping goal_screen_col set, or mutating document/secondary cursors on `^` fails pv_modfn_04_05_visual_anchor_goal_col_secondary_cursors_and_nonmutation).
// traceability: untraced - PV-MODFN-04, PV-MODFN-05 (#663) `^` preserves Visual anchor, clears vertical goal column, sets caret focus and never mutates document state
#[test]
fn pv_modfn_04_05_visual_anchor_goal_col_secondary_cursors_and_nonmutation() {
    let source = "0123456789\n  \tabc\n  def\n";
    let (mut app, _dir) = create_test_app(source);
    let _ = app.render_frame(80, 24);
    app.handle_key("ctrl+r");
    // Build undo/redo history before entering Normal mode.
    app.handle_key("Z");
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), source);
    assert!(app.add_secondary_cursor_at(2, 2));
    app.clipboard.set_internal_buffer("preserved-clip");
    toggle(&mut app);

    // Move to end of row 0, then `j` to row 1 so `goal_screen_col` is populated.
    keys(&mut app, "$j");
    assert_eq!(app.cursor_row, 1);
    assert!(app.goal_screen_col.is_some());
    assert!(app.has_secondary_cursors());
    let before = pristine(&app);
    let clean_before = app.editor_state.document.is_clean();
    app.caret_focus = None;
    app.notification = None;

    app.handle_key("^");
    assert_eq!(
        (app.cursor_row, app.cursor_col, app.notification.as_deref()),
        (1, 3, None)
    );
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(app.caret_focus, Some(1));
    assert_eq!(app.selection_range(), None);
    assert!(app.has_secondary_cursors());
    assert_eq!(pristine(&app), before);
    assert_eq!(app.editor_state.document.is_clean(), clean_before);
    assert_eq!(text(&app), source);
    assert_eq!(app.clipboard.internal_buffer(), Some("preserved-clip"));

    // Visual mode from end of "  \tabc" (row 1, col 6): `^` moves caret to col 3 ("a"), keeping anchor at (1, 6).
    app.handle_key("$");
    app.handle_key("v");
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(1), Some(6))
    );
    app.goal_screen_col = Some(6);
    app.handle_key("^");
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Visual);
    assert_eq!((app.cursor_row, app.cursor_col), (1, 3));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(1), Some(6))
    );
    let row1_start = "0123456789\n".len();
    assert_eq!(
        app.selection_range(),
        Some((row1_start + 3, row1_start + 6))
    );
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(pristine(&app), before);
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_pending_key (accepting `3^`, `d^`, `c^` or `g^` or consuming `^` in Insert/Disabled/prompt contexts fails pv_modfn_06_07_pending_refusals_and_disabled_insert_prompt_contexts).
// traceability: untraced - PV-MODFN-06, PV-MODFN-07 (#663) pending counts/operators refuse `^` and Disabled/Insert/prompt contexts plus existing motions remain unchanged
#[test]
fn pv_modfn_06_07_pending_refusals_and_disabled_insert_prompt_contexts() {
    for seq in ["3^", "12^", "d^", "c^", "g^", "2d^", "2c^", "v3^", "vg^"] {
        let source = "  abc\n  def\n";
        let (mut app, _dir) = normal_app(source);
        app.handle_key("$");
        let before = pristine(&app);
        for ch in seq[..seq.len() - 1].chars() {
            app.handle_key(&ch.to_string());
        }
        let pos = (app.cursor_row, app.cursor_col);
        app.notification = None;
        app.handle_key("^");
        assert_eq!(
            app.notification.as_deref(),
            Some("Unsupported modal subset sequence"),
            "{seq}"
        );
        assert_eq!((app.cursor_row, app.cursor_col), pos, "{seq}");
        assert!(app.modal_editing.pending.is_none(), "{seq}");
        assert_eq!(text(&app), source, "{seq}");
        assert_eq!(pristine(&app), before, "{seq}");
        // Subsequent `^` works cleanly without suffix replay.
        app.handle_key("^");
        assert_eq!((app.cursor_row, app.cursor_col), (0, 2), "{seq}");
    }

    // Disabled (rendered and raw), Insert mode, and Save-As / Palette prompts.
    let (mut app, _dir) = create_test_app("  abc\n");
    app.handle_key("^");
    assert_eq!(text(&app), "^  abc\n");
    app.handle_key("ctrl+r");
    app.handle_key("^");
    assert_eq!(text(&app), "^^  abc\n");
    toggle(&mut app);
    app.handle_key("i");
    app.handle_key("^");
    assert_eq!(text(&app), "^^^  abc\n");
    app.handle_key("esc");
    app.handle_key("0");
    app.handle_key("ctrl+shift+s");
    app.handle_key("^");
    assert_eq!(app.save_as_destination.as_deref(), Some("^"));
    assert_eq!(app.cursor_col, 0);
    assert_eq!(text(&app), "^^^  abc\n");
    app.handle_key("esc");

    // Existing motions (0, $, w, b, e, G, gg) and operators remain intact.
    let (mut app, _dir) = normal_app("  one two\n  three\n");
    keys(&mut app, "$^w$b0$G^gg^");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
}

// mutant: clearing secondary cursors or committing an edit in the ^ arm changes these exact snapshots.
// traceability: untraced - PV-MODFN-04/05 preserve applied and redo history and every secondary cursor (EX-663).
#[test]
fn pv_modfn_05_exact_history_secondary_and_visual_snapshots() {
    for undo_edit in [false, true] {
        let (mut app, _dir) = create_test_app("  abc\n  def\n  ghi\n");
        app.handle_key("ctrl+r");
        app.handle_key("Z");
        if undo_edit {
            app.handle_key("ctrl+z");
            assert!(app.editor_state.document.history().can_redo());
        } else {
            assert!(app.editor_state.document.history().can_undo());
        }
        toggle(&mut app);
        assert!(app.add_secondary_cursor_at(1, 3));
        assert!(app.add_secondary_cursor_at(2, 4));
        app.clipboard.set_internal_buffer("unchanged");
        let history = app.editor_state.document.history().clone();
        let secondary = app.secondary_cursors().to_vec();
        let revision = app.editor_state.document.revision();
        let clean = app.editor_state.document.is_clean();
        let bytes = text(&app);
        let target = if undo_edit { 2 } else { 0 };

        // Normal, Visual from the right, then Visual from the left: the same
        // motion shrinks or extends a range without altering either history branch.
        for prefix in ["$", "$v", "0"] {
            keys(&mut app, prefix);
            let anchor = (app.selection_anchor_row, app.selection_anchor_col);
            app.handle_key("^");
            assert_eq!((app.cursor_row, app.cursor_col), (0, target));
            assert_eq!((app.selection_anchor_row, app.selection_anchor_col), anchor);
            assert_eq!(app.editor_state.document.history(), &history);
            assert_eq!(app.secondary_cursors(), secondary.as_slice());
            assert_eq!(app.editor_state.document.revision(), revision);
            assert_eq!(app.editor_state.document.is_clean(), clean);
            assert_eq!(text(&app), bytes);
            assert_eq!(app.clipboard.internal_buffer(), Some("unchanged"));
        }
    }
}

// mutant: moving the row in the ^ arm fails the resumed ordinary-route assertion after owner dismissal.
// traceability: untraced - PV-MODFN-07 palette and Find own ^ before ordinary modal motion resumes (EX-663).
#[test]
fn pv_modfn_07_palette_and_find_keep_input_ownership() {
    for owner in ["ctrl+p", "ctrl+f"] {
        let (mut app, _dir) = normal_app("  abc\n  def\n");
        app.handle_key("$");
        let before = (app.cursor_row, app.cursor_col, pristine(&app), text(&app));
        app.handle_key(owner);
        app.handle_key("^");
        if owner == "ctrl+p" {
            assert!(app.command_palette.is_open());
            assert_eq!(app.command_palette.query(), "^");
        } else {
            assert_eq!(app.find_query.as_deref(), Some("^"));
        }
        assert_eq!(
            (app.cursor_row, app.cursor_col, pristine(&app), text(&app)),
            before
        );
        app.handle_key("esc");
        app.handle_key("^");
        assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    }
}

// mutant: concatenate the next line into the ^ scan; the blank row must not use its neighbor's first nonblank offset.
// traceability: untraced - PV-MODFN-02/03 and D9 keep a blank line's ^ motion before the next indented line, for LF/CRLF (EX-663).
#[test]
fn pv_modfn_03_blank_line_does_not_scan_into_next_indented_line() {
    for terminator in ["\n", "\r\n"] {
        let source = format!("prefix{terminator} \t {terminator}  next{terminator}");
        let (mut app, _dir) = normal_app(&source);
        app.handle_key("j");
        app.handle_key("0");
        let before = pristine(&app);
        app.notification = None;
        app.handle_key("^");
        assert_eq!(
            (app.cursor_row, app.cursor_col, app.notification.as_deref()),
            (1, 3, None),
            "blank row above an indented row: {terminator:?}"
        );
        app.handle_key("$");
        assert_eq!((app.cursor_row, app.cursor_col), (1, 3));
        app.handle_key("^");
        assert_eq!((app.cursor_row, app.cursor_col), (1, 3));
        assert_eq!(pristine(&app), before);
        assert_eq!(text(&app), source);
    }
}

// ---- R1052-663-PAR (#663): modal `{` and `}` paragraph motions ----

// mutant: crates/editxr-app/src/editor/modal_editing.rs::is_blank_line (checking only empty content without spaces/tabs or failing to move to the end of the last line when no trailing blank line exists fails r1052_663_par_01_03_forward_brace_jumps_to_blank_line_or_end_of_last_line_and_handles_spaces_tabs).
// traceability: untraced - R1052-663-PAR-01, R1052-663-PAR-03 (#663) `}` jumps to column 0 of the first blank line after the paragraph or after the next paragraph from a blank row, and to the end of the last line when none exists
#[test]
fn r1052_663_par_01_03_forward_brace_jumps_to_blank_line_or_end_of_last_line_and_handles_spaces_tabs(
) {
    // Scenario: } jumps to the blank line after the paragraph [R1052-663-PAR-01]
    let (mut app, _dir) = normal_app("a\nb\n\nc\n");
    let before = pristine(&app);
    app.goal_screen_col = Some(7);
    app.notification = None;
    app.handle_key("}");
    assert_eq!(
        (app.cursor_row, app.cursor_col, app.notification.as_deref()),
        (2, 0, None)
    );
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(app.caret_focus, Some(2));
    assert_eq!(pristine(&app), before);

    // Scenario: from a blank row the motion crosses the next paragraph [R1052-663-PAR-03]
    let (mut app, _dir) = normal_app("a\n\n\nb\n\nc\n");
    app.handle_key("j");
    assert_eq!(app.cursor_row, 1);
    app.notification = None;
    app.handle_key("}");
    assert_eq!(
        (app.cursor_row, app.cursor_col, app.notification.as_deref()),
        (4, 0, None)
    );

    // Blank lines with spaces and tabs (LF and CRLF) are recognized as blank boundaries;
    // non-ASCII whitespace (\u{a0}) is non-blank paragraph content.
    let (mut app, _dir) = normal_app("alpha\r\n\u{a0}still_para\r\n  \t \r\nomega\r\n");
    app.handle_key("l");
    app.handle_key("}");
    assert_eq!((app.cursor_row, app.cursor_col), (2, 0));

    // When no blank line exists after the paragraph, `}` moves to the end of the last line.
    let (mut app, _dir) = normal_app("first\nsecond_line");
    app.handle_key("}");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (1, "second_line".len()),
        "must land at the end of the last line when no blank line follows"
    );
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_paragraph_motion (off-by-one at row 0 or choosing the first blank row in a blank run instead of the nearest blank row before the paragraph fails r1052_663_par_02_03_backward_brace_jumps_to_nearest_blank_line_or_first_line_start).
// traceability: untraced - R1052-663-PAR-02, R1052-663-PAR-03 (#663) `{` jumps to column 0 of the nearest blank line before the paragraph or before the previous paragraph from a blank row, and to column 0 of the first line when none exists
#[test]
fn r1052_663_par_02_03_backward_brace_jumps_to_nearest_blank_line_or_first_line_start() {
    // Scenario: { jumps to the blank line before the paragraph [R1052-663-PAR-02]
    let (mut app, _dir) = normal_app("a\n\nb\nc\n");
    keys(&mut app, "jjj");
    assert_eq!(app.cursor_row, 3);
    app.goal_screen_col = Some(4);
    app.notification = None;
    app.handle_key("{");
    assert_eq!(
        (app.cursor_row, app.cursor_col, app.notification.as_deref()),
        (1, 0, None)
    );
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(app.caret_focus, Some(1));

    // Nearest blank line before paragraph when multiple blank lines (including space/tab blank lines) precede it,
    // and crossing the previous paragraph when starting on a blank row [R1052-663-PAR-03].
    let (mut app, _dir) = normal_app("top\n\n \t \nmid1\nmid2\n   \n\nbot");
    app.handle_key("G");
    assert_eq!(app.cursor_row, 7);
    app.handle_key("{");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (6, 0),
        "nearest blank line before bot"
    );
    app.handle_key("{");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (2, 0),
        "from blank row 6, crosses mid1/mid2 to nearest blank line at row 2"
    );
    app.handle_key("{");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, 0),
        "from blank row 2, crosses top to column 0 of first line"
    );

    // From inside the first paragraph with no preceding blank line, `{` moves to (0, 0).
    let (mut app, _dir) = normal_app("first_line\nsecond_line\n");
    keys(&mut app, "j$");
    assert_eq!((app.cursor_row, app.cursor_col), (1, "second_line".len()));
    app.handle_key("{");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_pending_key (ignoring the count prefix on `{` or `}` or failing to stop quietly when a repeat cannot move fails r1052_663_par_04_counted_paragraph_motions_repeat_and_stop_quietly_at_boundaries).
// traceability: untraced - R1052-663-PAR-04 (#663) count N repeats `{` and `}` N times and stops quietly at the first repeat that cannot move
#[test]
fn r1052_663_par_04_counted_paragraph_motions_repeat_and_stop_quietly_at_boundaries() {
    // Scenario: a count repeats and stops quietly [R1052-663-PAR-04]
    let (mut app, _dir) = normal_app("a\n\nb\n");
    app.notification = None;
    keys(&mut app, "3}");
    let last_row = app.line_count() - 1;
    let last_col = app.current_line_content().len();
    assert_eq!((app.cursor_row, app.cursor_col), (last_row, last_col));
    assert_eq!(app.notification, None);

    // Also verify on an unterminated final line where last_col > 0.
    let (mut app, _dir) = normal_app("a\n\ntail");
    app.notification = None;
    keys(&mut app, "3}");
    assert_eq!((app.cursor_row, app.cursor_col), (2, "tail".len()));
    assert_eq!(app.notification, None);

    // Exact count N = 2 vs N = 3 across 4 paragraphs.
    let (mut app, _dir) = normal_app("p1\n\np2\n\np3\n\np4");
    app.notification = None;
    keys(&mut app, "2}");
    assert_eq!((app.cursor_row, app.cursor_col), (3, 0));
    keys(&mut app, "2}");
    assert_eq!((app.cursor_row, app.cursor_col), (6, 2));
    keys(&mut app, "2{");
    assert_eq!((app.cursor_row, app.cursor_col), (3, 0));
    keys(&mut app, "99{");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(app.notification, None);
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::handle_modal_subset_key (clearing selection in Visual mode, intercepting `{`/`}` in Insert or Disabled mode, or accepting operator-pending `d{`/`c}` fails r1052_663_par_05_visual_extends_selection_insert_and_disabled_type_literally_and_operators_refuse).
// traceability: untraced - R1052-663-PAR-05 (#663) Visual mode extends selection on `{` and `}`, Insert and Disabled modes insert literal characters, and operator-pending sequences are refused
#[test]
fn r1052_663_par_05_visual_extends_selection_insert_and_disabled_type_literally_and_operators_refuse(
) {
    // Scenario: Visual mode extends and Insert mode types [R1052-663-PAR-05]
    let (mut app, _dir) = normal_app("a\n\nb\n");
    app.handle_key("v");
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(0))
    );
    app.handle_key("}");
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Visual);
    assert_eq!((app.cursor_row, app.cursor_col), (1, 0));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(0))
    );
    assert_eq!(app.selection_range(), Some((0, 2)));

    // Counted Visual motion and backward Visual motion preserve anchor.
    app.handle_key("}");
    assert_eq!((app.cursor_row, app.cursor_col), (3, 0));
    assert_eq!(app.selection_range(), Some((0, 5)));
    app.handle_key("{");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 0));
    assert_eq!(app.selection_range(), Some((0, 2)));
    app.handle_key("esc");

    // In Insert mode the same keys insert literal "}" and "{".
    keys(&mut app, "ggi");
    app.handle_key("}");
    app.handle_key("{");
    assert_eq!(text(&app), "}{a\n\nb\n");
    app.handle_key("esc");

    // When modal subset is Disabled (both rendered and raw view), "{" and "}" insert literally.
    let (mut app, _dir) = create_test_app("x\n");
    app.handle_key("{");
    app.handle_key("}");
    assert_eq!(text(&app), "{}x\n");
    app.handle_key("ctrl+r");
    app.handle_key("{");
    app.handle_key("}");
    assert_eq!(text(&app), "{}{}x\n");

    // Operator-pending d{, d}, c{, c}, g{, g}, 2d} are refused without moving or editing.
    for seq in ["d{", "d}", "c{", "c}", "g{", "g}", "2d}", "2c{"] {
        let source = "a\n\nb\n";
        let (mut app, _dir) = normal_app(source);
        let before = pristine(&app);
        for ch in seq[..seq.len() - 1].chars() {
            app.handle_key(&ch.to_string());
        }
        let pos = (app.cursor_row, app.cursor_col);
        app.notification = None;
        app.handle_key(&seq[seq.len() - 1..]);
        assert_eq!(
            app.notification.as_deref(),
            Some("Unsupported modal subset sequence"),
            "{seq}"
        );
        assert_eq!((app.cursor_row, app.cursor_col), pos, "{seq}");
        assert_eq!(text(&app), source, "{seq}");
        assert_eq!(pristine(&app), before, "{seq}");
    }
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_paragraph_motion (removing the 65,536-row scan bound or omitting the scan-limit status notice fails r1052_663_par_06_scan_bound_stops_at_65536_rows_and_sets_status_notice).
// traceability: untraced - R1052-663-PAR-06 (#663) paragraph motion stops at the 65,536-row scan bound and sets the status text "Paragraph motion stopped at the scan limit"
#[test]
fn r1052_663_par_06_scan_bound_stops_at_65536_rows_and_sets_status_notice() {
    let source = "a\n".repeat(65_540);
    let (mut app, _dir) = normal_app(&source);
    app.notification = None;
    app.handle_key("}");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (65_536, 0),
        "forward paragraph motion must stop at the 65,536-row scan bound"
    );
    assert_eq!(
        app.notification.as_deref(),
        Some("Paragraph motion stopped at the scan limit")
    );
    assert!(app
        .status_line(80)
        .0
        .contains("Paragraph motion stopped at the scan limit"));

    // Backward motion from row 65_538 stops at row 2 (65_538 - 65_536) and sets the status notice.
    app.cursor_row = 65_538;
    app.cursor_col = 1;
    app.notification = None;
    app.handle_key("{");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (2, 0),
        "backward paragraph motion must stop at the 65,536-row scan bound"
    );
    assert_eq!(
        app.notification.as_deref(),
        Some("Paragraph motion stopped at the scan limit")
    );
}

// ---- R1052-672-G (#672): `{count}G` moves the caret to line `{count}` ----

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_pending_key (leaving `2G` refused, treating count as zero-based, dropping the last-row clamp, leaving goal_screen_col set, or changing document revision fails r1052_672_g_01_02_04_counted_goto_line_clamps_boundary_resets_goal_col_and_keeps_bare_g_gg).
// traceability: untraced - R1052-672-G-01, R1052-672-G-02, R1052-672-G-04 (#672) `{count}G` moves to 1-based logical row N at column 0 clamped to the last row, resets goal column and caret focus without mutating document state, and keeps bare `G` and `gg` unchanged
#[test]
fn r1052_672_g_01_02_04_counted_goto_line_clamps_boundary_resets_goal_col_and_keeps_bare_g_gg() {
    // Scenario: a count then G goes to that line [R1052-672-G-01]
    let (mut app, _dir) = normal_app("ab\ncd\nef");
    let before = pristine(&app);
    app.notification = None;
    keys(&mut app, "2G");
    assert_eq!(
        (app.cursor_row, app.cursor_col, app.notification.as_deref()),
        (1, 0, None)
    );
    assert_eq!(text(&app), "ab\ncd\nef");
    assert_eq!(pristine(&app), before);
    assert_eq!(app.caret_focus, Some(1));

    // Lines 1, 2, last (N == 3) and plus_one (N + 1 == 4) boundary pair from non-zero column.
    for (seq, want_row) in [("1G", 0), ("3G", 2), ("1G", 0), ("4G", 2)] {
        app.handle_key("l");
        keys(&mut app, seq);
        assert_eq!(
            (app.cursor_row, app.cursor_col, app.notification.as_deref()),
            (want_row, 0, None)
        );
        assert_eq!(app.caret_focus, Some(want_row));
    }

    // Scenario: a large count clamps to the last line [R1052-672-G-01]
    keys(&mut app, "1G");
    app.notification = None;
    keys(&mut app, "99G");
    assert_eq!(
        (app.cursor_row, app.cursor_col, app.notification.as_deref()),
        (2, 0, None)
    );
    assert_eq!(text(&app), "ab\ncd\nef");
    assert_eq!(pristine(&app), before);

    // Scenario: bare G and gg are unchanged [R1052-672-G-02]
    keys(&mut app, "1G");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    keys(&mut app, "G");
    assert_eq!((app.cursor_row, app.cursor_col), (2, 0));
    keys(&mut app, "gg");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    keys(&mut app, "2j");
    assert_eq!((app.cursor_row, app.cursor_col), (2, 0));
    keys(&mut app, "2k");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(pristine(&app), before);

    // Goal-column reset after a `j` [R1052-672-G-04].
    let (mut app, _dir) = normal_app("abcd\nefgh\nijkl");
    let before = pristine(&app);
    keys(&mut app, "$j");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 4));
    assert_eq!(app.goal_screen_col, Some(4));
    app.caret_focus = None;
    keys(&mut app, "1G");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(app.caret_focus, Some(0));
    app.handle_key("j");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (1, 0),
        "j after 1G uses column 0 because goal_screen_col was cleared"
    );
    assert_eq!(pristine(&app), before);

    // One-line and empty documents.
    for source in ["single", ""] {
        let (mut app, _dir) = normal_app(source);
        let before = pristine(&app);
        for seq in ["1G", "2G", "99G"] {
            app.cursor_col = source.len();
            app.notification = None;
            keys(&mut app, seq);
            assert_eq!(
                (app.cursor_row, app.cursor_col, app.notification.as_deref()),
                (0, 0, None),
                "{source:?} {seq}"
            );
            assert_eq!(text(&app), source);
            assert_eq!(pristine(&app), before);
        }
    }

    // CRLF terminators.
    let crlf = "ab\r\ncd\r\nef\r\n";
    let (mut app, _dir) = normal_app(crlf);
    let before = pristine(&app);
    keys(&mut app, "2G");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 0));
    keys(&mut app, "3G");
    assert_eq!((app.cursor_row, app.cursor_col), (2, 0));
    keys(&mut app, "99G");
    assert_eq!((app.cursor_row, app.cursor_col), (3, 0));
    keys(&mut app, "1G");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(text(&app), crlf);
    assert_eq!(pristine(&app), before);

    // Wrapped long line: row target is logical, not screen row.
    let wrapped = format!("{}\nsecond\nthird", "w".repeat(200));
    let (mut app, _dir) = normal_app(&wrapped);
    let _ = app.render_frame(20, 10);
    keys(&mut app, "2G");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 0));
    assert_eq!(app.current_line_content(), "second");
    keys(&mut app, "3G");
    assert_eq!((app.cursor_row, app.cursor_col), (2, 0));
    assert_eq!(app.current_line_content(), "third");
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_pending_key (dropping the Visual selection anchor or leaving mode/goal_screen_col wrong on `{count}G` fails r1052_672_g_03_visual_mode_counted_goto_line_preserves_anchor_and_extends_selection).
// traceability: untraced - R1052-672-G-03, R1052-672-G-04 (#672) in Visual mode `{count}G` preserves the selection anchor and extends the selection to logical row N column 0
#[test]
fn r1052_672_g_03_visual_mode_counted_goto_line_preserves_anchor_and_extends_selection() {
    // Scenario: Visual mode extends the selection [R1052-672-G-03]
    let (mut app, _dir) = normal_app("ab\ncd\nef");
    let before = pristine(&app);
    app.handle_key("v");
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(0))
    );
    app.goal_screen_col = Some(2);
    app.notification = None;
    keys(&mut app, "3G");
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Visual);
    assert!(app.status_line(80).0.contains("Visual"));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(0))
    );
    assert_eq!(
        (app.cursor_row, app.cursor_col, app.notification.as_deref()),
        (2, 0, None)
    );
    assert_eq!(app.selection_range(), Some((0, 6)));
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(app.caret_focus, Some(2));
    assert_eq!(text(&app), "ab\ncd\nef");
    assert_eq!(pristine(&app), before);

    // Visual mode move to line 2 and back to line 1, plus clamped 99G.
    keys(&mut app, "2G");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 0));
    assert_eq!(app.selection_range(), Some((0, 3)));
    keys(&mut app, "99G");
    assert_eq!((app.cursor_row, app.cursor_col), (2, 0));
    assert_eq!(app.selection_range(), Some((0, 6)));
    app.handle_key("esc");

    // Visual anchor on last line extended upward with `1G`.
    keys(&mut app, "Glv1G");
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Visual);
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(2), Some(1))
    );
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(app.selection_range(), Some((0, 7)));
    assert_eq!(pristine(&app), before);
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_pending_key (making `100G` jump, accepting `d3G`/`3dG`/`c2G`/`3gg`, or replaying a stale count after revision/caret/mode change fails r1052_672_g_05_06_07_overflow_operator_malformed_stale_cancellation_and_insert_disabled_literal).
// traceability: untraced - R1052-672-G-05, R1052-672-G-06, R1052-672-G-07 (#672) overflow counts (`100G`), operator/prefix combinations (`dG`, `d3G`, `3dG`, `c2G`, `3gg`, `2o`), and stale pending counts are refused without mutation, while Insert and Disabled modes type digits and `G` literally
#[test]
fn r1052_672_g_05_06_07_overflow_operator_malformed_stale_cancellation_and_insert_disabled_literal()
{
    // Scenario: operator and malformed forms stay refused [R1052-672-G-05 R1052-672-G-06]
    let source = "ab\ncd\nef";
    let (mut app, _dir) = normal_app(source);
    let before = pristine(&app);

    // 99G (valid max 2-digit count) vs 100G (3-digit overflow refused without jumping).
    keys(&mut app, "99G");
    assert_eq!((app.cursor_row, app.cursor_col), (2, 0));
    keys(&mut app, "1G");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    app.notification = None;
    keys(&mut app, "100G");
    assert_eq!(
        app.notification.as_deref(),
        Some("Invalid modal count: use 1-99")
    );
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert!(app.modal_editing.pending.is_none());
    assert_eq!(text(&app), source);
    assert_eq!(pristine(&app), before);

    for seq in ["dG", "d3G", "3dG", "c2G", "3gg", "2o", "2O", "2$", "3^"] {
        app.cursor_row = 0;
        app.cursor_col = 0;
        app.notification = None;
        keys(&mut app, seq);
        assert_eq!(
            app.notification.as_deref(),
            Some("Unsupported modal subset sequence"),
            "{seq}"
        );
        assert!(app.modal_editing.pending.is_none(), "{seq} left pending");
        assert!(app.status_line(80).0.contains("Normal"), "{seq}");
        assert_eq!(text(&app), source, "{seq}");
        assert_eq!(pristine(&app), before, "{seq}");
        if !matches!(seq, "d3G" | "c2G") {
            assert_eq!((app.cursor_row, app.cursor_col), (0, 0), "{seq}");
        }
    }

    // Pending count cancelled without replay when document, revision, caret or mode changes [R1052-672-G-05].
    let (mut app, _dir) = normal_app(source);
    keys(&mut app, "2");
    assert!(app.commit_replace(0, 0, "Z", "external"));
    (app.cursor_row, app.cursor_col) = (0, 0);
    let rev = app.editor_state.document.revision();
    app.notification = None;
    keys(&mut app, "G");
    assert_eq!(
        app.notification.as_deref(),
        Some("Modal operator cancelled: document/caret changed")
    );
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert!(app.modal_editing.pending.is_none());
    assert_eq!(app.editor_state.document.revision(), rev);

    let (mut app, _dir) = normal_app(source);
    keys(&mut app, "2");
    app.cursor_col = 1;
    app.notification = None;
    keys(&mut app, "G");
    assert_eq!(
        app.notification.as_deref(),
        Some("Modal operator cancelled: document/caret changed")
    );
    assert_eq!((app.cursor_row, app.cursor_col), (0, 1));
    assert!(app.modal_editing.pending.is_none());

    let (mut app, _dir) = normal_app(source);
    keys(&mut app, "2");
    app.modal_editing.mode = modal_editing::Mode::Visual;
    app.notification = None;
    keys(&mut app, "G");
    assert_eq!(
        app.notification.as_deref(),
        Some("Modal operator cancelled: document/caret changed")
    );
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert!(app.modal_editing.pending.is_none());

    // Scenario: Insert mode types the characters [R1052-672-G-07]
    let (mut app, _dir) = create_test_app("");
    keys(&mut app, "2G");
    assert_eq!(text(&app), "2G");
    app.handle_key("ctrl+r");
    keys(&mut app, "2G");
    assert_eq!(text(&app), "2G2G");
    toggle(&mut app);
    app.handle_key("i");
    keys(&mut app, "2G");
    assert_eq!(text(&app), "2G2G2G");
    assert!(app.status_line(80).0.contains("Insert"));
}

// ---- R1053-663-JOIN (#663): modal `J` joins the next line onto the caret line ----

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_join_line (inserting two spaces, keeping leading blanks of the next row, or leaving cursor_col off the join point fails r1053_663_join_01_joins_next_row_with_one_space_and_places_caret_on_join_point).
// traceability: untraced - R1053-663-JOIN-01 (#663) `J` in Normal mode replaces the caret row's terminator and the next row's leading blanks with one space and places the caret on the join point
#[test]
fn r1053_663_join_01_joins_next_row_with_one_space_and_places_caret_on_join_point() {
    // Scenario: J joins with one space [R1053-663-JOIN-01]
    let (mut app, _dir) = normal_app("foo\n   bar\nbaz\n");
    app.goal_screen_col = Some(7);
    app.caret_focus = None;
    app.notification = None;
    app.handle_key("J");
    assert_eq!(text(&app), "foo bar\nbaz\n");
    assert_eq!(
        (app.cursor_row, app.cursor_col, app.notification.as_deref()),
        (0, 3, None)
    );
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(app.caret_focus, Some(0));
    assert!(app.status_line(80).0.contains("Normal"));

    // Joining a second time joins the remaining row ("baz\n") onto row 0.
    app.handle_key("J");
    assert_eq!(text(&app), "foo bar baz\n");
    assert_eq!(
        (app.cursor_row, app.cursor_col, app.notification.as_deref()),
        (0, 7, None)
    );

    // Mixed spaces/tabs, non-zero starting column, CRLF, mixed terminators, unterminated next row, and UTF-8 clusters.
    for (source, start_col, want_text, want_col) in [
        ("alpha\n\t  \tbeta\ngamma", 2, "alpha beta\ngamma", 5),
        ("foo\r\n   bar\r\nbaz\r\n", 1, "foo bar\r\nbaz\r\n", 3),
        ("foo\r\n  bar\n", 0, "foo bar\n", 3),
        ("foo\n  bar\r\n", 0, "foo bar\r\n", 3),
        ("foo\n   bar", 2, "foo bar", 3),
        (
            "e\u{301}界👩‍💻\n \tβ\n",
            0,
            "e\u{301}界👩‍💻 β\n",
            "e\u{301}界👩‍💻".len(),
        ),
    ] {
        let (mut app, _dir) = normal_app(source);
        app.cursor_col = start_col;
        app.notification = None;
        app.handle_key("J");
        assert_eq!(text(&app), want_text, "{source:?}");
        assert_eq!(
            (app.cursor_row, app.cursor_col, app.notification.as_deref()),
            (0, want_col, None),
            "{source:?}"
        );
    }
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_join_line (inserting a space when the caret row is empty or ends in a blank or when the next row has only blanks fails r1053_663_join_02_no_space_inserted_when_caret_row_empty_or_blank_ended_or_next_row_blank).
// traceability: untraced - R1053-663-JOIN-02 (#663) `J` inserts no space when the caret row is empty or ends in a blank or when the next row has no text after its leading blanks
#[test]
fn r1053_663_join_02_no_space_inserted_when_caret_row_empty_or_blank_ended_or_next_row_blank() {
    // Scenario: no space next to blanks or empty lines [R1053-663-JOIN-02]
    for (source, want_text, want_col) in [
        ("foo \nbar\n", "foo bar\n", 4),
        ("foo \n   bar\n", "foo bar\n", 4),
        ("foo\t\n   bar\n", "foo\tbar\n", 4),
        ("\nbar\n", "bar\n", 0),
        ("\n   \tbar\n", "bar\n", 0),
        ("foo\n   \n", "foo\n", 3),
        ("foo\n\n", "foo\n", 3),
        ("foo\n   ", "foo", 3),
        ("  \n\t \n", "  \n", 2),
        ("\r\n\tbar\r\n", "bar\r\n", 0),
        ("foo\r\n \t \r\n", "foo\r\n", 3),
    ] {
        let (mut app, _dir) = normal_app(source);
        app.notification = None;
        app.handle_key("J");
        assert_eq!(text(&app), want_text, "{source:?}");
        assert_eq!(
            (app.cursor_row, app.cursor_col, app.notification.as_deref()),
            (0, want_col, None),
            "{source:?}"
        );
    }
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_join_line (dropping the last-row check or mutating the trailing newline on the last row fails r1053_663_join_03_last_row_is_quiet_noop_with_refusal_status).
// traceability: untraced - R1053-663-JOIN-03 (#663) `J` on the last row leaves the document unchanged and sets status "Nothing to join: last line"
#[test]
fn r1053_663_join_03_last_row_is_quiet_noop_with_refusal_status() {
    // Scenario: J on the last row is a quiet no-op [R1053-663-JOIN-03]
    for source in ["foo\n", "foo\r\n", "foo", "", "\n", "\r\n"] {
        let (mut app, _dir) = normal_app(source);
        let before = pristine(&app);
        app.notification = None;
        app.handle_key("J");
        assert_eq!(
            app.notification.as_deref(),
            Some("Nothing to join: last line"),
            "{source:?}"
        );
        assert_eq!(text(&app), source, "{source:?}");
        assert_eq!(pristine(&app), before, "{source:?}");
        assert_eq!((app.cursor_row, app.cursor_col), (0, 0), "{source:?}");
    }

    // Multi-line documents on the last text row (`j`) and on the phantom trailing row (`G`).
    for (source, move_keys, want_row) in [
        ("foo\nbar\n", "j", 1),
        ("foo\nbar\n", "G", 2),
        ("foo\r\nbar\r\n", "j", 1),
        ("foo\nbar", "j", 1),
    ] {
        let (mut app, _dir) = normal_app(source);
        keys(&mut app, move_keys);
        assert_eq!(app.cursor_row, want_row, "{source:?} {move_keys}");
        let before = pristine(&app);
        app.notification = None;
        app.handle_key("J");
        assert_eq!(
            app.notification.as_deref(),
            Some("Nothing to join: last line"),
            "{source:?} {move_keys}"
        );
        assert_eq!(text(&app), source, "{source:?} {move_keys}");
        assert_eq!(pristine(&app), before, "{source:?} {move_keys}");
        assert_eq!((app.cursor_row, app.cursor_col), (want_row, 0));
    }
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_join_line (dropping the 64 KiB joined-line limit or accepting a count prefix before `J` fails r1053_663_join_04_05_count_and_oversized_join_refused_without_mutation).
// traceability: untraced - R1053-663-JOIN-04, R1053-663-JOIN-05 (#663) `J` refuses counts with "J takes no count in this slice" and refuses joined lines exceeding 64 KiB with "Join refused: line exceeds 64 KiB"
#[test]
fn r1053_663_join_04_05_count_and_oversized_join_refused_without_mutation() {
    // Scenario: a count or an oversized join is refused [R1053-663-JOIN-04 R1053-663-JOIN-05]
    let (mut app, _dir) = normal_app("a\nb\n");
    let before = pristine(&app);
    for seq in ["1J", "2J", "99J"] {
        app.notification = None;
        keys(&mut app, seq);
        assert_eq!(
            app.notification.as_deref(),
            Some("J takes no count in this slice"),
            "{seq}"
        );
        assert!(app.modal_editing.pending.is_none(), "{seq}");
        assert_eq!(text(&app), "a\nb\n", "{seq}");
        assert_eq!(pristine(&app), before, "{seq}");
        assert_eq!((app.cursor_row, app.cursor_col), (0, 0), "{seq}");
    }
    app.notification = None;
    keys(&mut app, "100J");
    assert_eq!(
        app.notification.as_deref(),
        Some("Invalid modal count: use 1-99")
    );
    assert_eq!(text(&app), "a\nb\n");
    assert_eq!(pristine(&app), before);

    // Exact 64 KiB boundary pair: 65,536 bytes succeeds; 65,537 bytes is refused.
    let left = "a".repeat(32_768);
    let right_ok = "b".repeat(32_767);
    let at_limit = format!("{left}\n   {right_ok}\n");
    let (mut app, _dir) = normal_app(&at_limit);
    app.notification = None;
    app.handle_key("J");
    assert_eq!(app.notification, None);
    assert_eq!(app.current_line_content().len(), 65_536);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 32_768));

    let right_over = "b".repeat(32_768);
    let above_limit = format!("{left}\n   {right_over}\n");
    let (mut app, _dir) = normal_app(&above_limit);
    let before = pristine(&app);
    app.notification = None;
    app.handle_key("J");
    assert_eq!(
        app.notification.as_deref(),
        Some("Join refused: line exceeds 64 KiB")
    );
    assert_eq!(text(&app), above_limit);
    assert_eq!(pristine(&app), before);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));

    // Boundary pair when no space is inserted (caret row ends with a space).
    let no_sep_over = format!("{left} \n{right_over}\n");
    let (mut app, _dir) = normal_app(&no_sep_over);
    let before = pristine(&app);
    app.handle_key("J");
    assert_eq!(
        app.notification.as_deref(),
        Some("Join refused: line exceeds 64 KiB")
    );
    assert_eq!(text(&app), no_sep_over);
    assert_eq!(pristine(&app), before);
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_join_line (splitting `J` across two commits, omitting clear_secondary_cursors, or ignoring readonly fails r1053_663_join_06_single_undo_step_and_mode_preservation).
// traceability: untraced - R1053-663-JOIN-06 (#663) `J` commits one "modal-join" undo transaction, clears secondary cursors, respects readonly, and leaves Visual, Insert, Disabled, and operator-pending modes unchanged
#[test]
fn r1053_663_join_06_single_undo_step_and_mode_preservation() {
    // Scenario: one undo restores both lines [R1053-663-JOIN-06]
    let source = "foo\nbar\n";
    let (mut app, _dir) = normal_app(source);
    assert!(app.add_secondary_cursor_at(1, 1));
    assert!(app.has_secondary_cursors());
    let (rev, hist) = (app.editor_state.document.revision().get(), pristine(&app).1);
    app.handle_key("J");
    assert_eq!(text(&app), "foo bar\n");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 3));
    assert!(!app.has_secondary_cursors());
    assert_eq!(app.editor_state.document.revision().get(), rev + 1);
    assert_eq!(pristine(&app).1, hist + 1);
    let last_tx = &app
        .editor_state
        .document
        .history()
        .applied()
        .last()
        .expect("applied modal-join transaction")
        .forward
        .id
        .0;
    assert!(
        last_tx.starts_with("modal-join-"),
        "expected modal-join history label, got {last_tx:?}"
    );
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), source);
    app.handle_key("ctrl+y");
    assert_eq!(text(&app), "foo bar\n");

    // Read-only refusal leaves document and secondary cursors untouched.
    let (mut app, _dir) = normal_app(source);
    assert!(app.add_secondary_cursor_at(1, 1));
    app.readonly = true;
    let before = pristine(&app);
    app.handle_key("J");
    assert_eq!(
        app.notification.as_deref(),
        Some("Cannot edit: document is read-only")
    );
    assert_eq!(text(&app), source);
    assert_eq!(pristine(&app), before);
    assert!(app.has_secondary_cursors());

    // Visual mode and operator-pending d/c/g are unchanged.
    let (mut app, _dir) = normal_app(source);
    let before = pristine(&app);
    app.handle_key("v");
    app.handle_key("J");
    assert_eq!(
        app.notification.as_deref(),
        Some("Unsupported modal subset key")
    );
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Visual);
    assert_eq!(text(&app), source);
    assert_eq!(pristine(&app), before);
    app.handle_key("esc");

    for seq in ["dJ", "cJ", "2dJ", "2cJ"] {
        app.notification = None;
        keys(&mut app, seq);
        assert_eq!(
            app.notification.as_deref(),
            Some("Unsupported modal subset sequence"),
            "{seq}"
        );
        assert_eq!(text(&app), source, "{seq}");
        assert_eq!(pristine(&app), before, "{seq}");
    }

    // Insert and Disabled modes type `J` literally.
    let (mut app, _dir) = create_test_app("");
    keys(&mut app, "J");
    assert_eq!(text(&app), "J");
    app.handle_key("ctrl+r");
    keys(&mut app, "J");
    assert_eq!(text(&app), "JJ");
    toggle(&mut app);
    app.handle_key("i");
    keys(&mut app, "J2J");
    assert_eq!(text(&app), "JJJ2J");
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::handle_modal_subset_key (ignoring `u`, calling HistoryIntent::Redo, or leaving Mode::Insert on fails r1059_663_mund_01_03_u_undoes_last_normal_mode_edit_like_ctrl_z).
// traceability: untraced - R1059-663-MUND-01 R1059-663-MUND-03 (#663) `u` in Normal mode undoes the last edit identically to `ctrl+z`, keeps Normal mode, and does not insert `u`
#[test]
fn r1059_663_mund_01_03_u_undoes_last_normal_mode_edit_like_ctrl_z() {
    // Scenario: u undoes the last Normal-mode edit [R1059-663-MUND-01 R1059-663-MUND-03]
    let source = "alpha beta\n";
    let (mut app_u, _dir_u) = normal_app(source);
    let (mut app_ctrl_z, _dir_z) = normal_app(source);

    app_u.handle_key("x");
    app_ctrl_z.handle_key("x");
    assert_eq!(text(&app_u), "lpha beta\n");
    assert_eq!(text(&app_ctrl_z), "lpha beta\n");

    app_u.handle_key("u");
    app_ctrl_z.handle_key("ctrl+z");

    assert_eq!(text(&app_u), source);
    assert_eq!(text(&app_u), text(&app_ctrl_z));
    assert_eq!(app_u.modal_editing.mode, modal_editing::Mode::Normal);
    assert_eq!(app_u.modal_editing.mode, app_ctrl_z.modal_editing.mode);
    assert_eq!(
        (app_u.cursor_row, app_u.cursor_col),
        (app_ctrl_z.cursor_row, app_ctrl_z.cursor_col)
    );
    assert_eq!(
        app_u.editor_state.document.revision(),
        app_ctrl_z.editor_state.document.revision()
    );
    assert_eq!(app_u.notification, app_ctrl_z.notification);
    assert_eq!(app_u.selection_range(), None);

    // `ctrl+y` redoes the edit undone by `u`, and a second `u` undoes it again.
    app_u.handle_key("ctrl+y");
    app_ctrl_z.handle_key("ctrl+y");
    assert_eq!(text(&app_u), "lpha beta\n");
    assert_eq!(text(&app_u), text(&app_ctrl_z));

    app_u.handle_key("u");
    app_ctrl_z.handle_key("ctrl+z");
    assert_eq!(text(&app_u), source);
    assert_eq!(text(&app_u), text(&app_ctrl_z));
    assert_eq!(app_u.modal_editing.mode, modal_editing::Mode::Normal);

    // Other Normal-mode edits (`dd`, `J`) undo via `u` identically to `ctrl+z`.
    for edit_keys in ["dd", "J"] {
        let multi = "alpha\nbeta\n";
        let (mut u_app, _du) = normal_app(multi);
        let (mut z_app, _dz) = normal_app(multi);
        keys(&mut u_app, edit_keys);
        keys(&mut z_app, edit_keys);
        assert_ne!(text(&u_app), multi, "{edit_keys}");
        u_app.handle_key("u");
        z_app.handle_key("ctrl+z");
        assert_eq!(text(&u_app), multi, "{edit_keys}");
        assert_eq!(text(&u_app), text(&z_app), "{edit_keys}");
        assert_eq!(u_app.modal_editing.mode, modal_editing::Mode::Normal);
        assert_eq!(
            (u_app.cursor_row, u_app.cursor_col),
            (z_app.cursor_row, z_app.cursor_col),
            "{edit_keys}"
        );
        assert_eq!(
            u_app.editor_state.document.revision(),
            z_app.editor_state.document.revision(),
            "{edit_keys}"
        );
        assert_eq!(u_app.notification, z_app.notification, "{edit_keys}");
    }
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::handle_modal_subset_key (omitting `u` arm or omitting apply_history call fails r1059_663_mund_02_u_on_empty_history_shows_nothing_to_undo).
// traceability: untraced - R1059-663-MUND-02 (#663) `u` on an empty history shows "Nothing to undo" and leaves the document and revision unchanged
#[test]
fn r1059_663_mund_02_u_on_empty_history_shows_nothing_to_undo() {
    // Scenario: u on an empty history says so [R1059-663-MUND-02]
    let source = "alpha beta\n";
    let (mut app_u, _dir_u) = normal_app(source);
    let (mut app_ctrl_z, _dir_z) = normal_app(source);
    let before = pristine(&app_u);

    app_u.handle_key("u");
    app_ctrl_z.handle_key("ctrl+z");

    assert_eq!(app_u.notification.as_deref(), Some("Nothing to undo"));
    assert_eq!(app_u.notification, app_ctrl_z.notification);
    assert_eq!(text(&app_u), source);
    assert_eq!(pristine(&app_u), before);
    assert_eq!(app_u.modal_editing.mode, modal_editing::Mode::Normal);
    assert_eq!(
        (app_u.cursor_row, app_u.cursor_col),
        (app_ctrl_z.cursor_row, app_ctrl_z.cursor_col)
    );
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::handle_modal_subset_key (consuming `u` in Insert or Disabled mode fails r1059_663_mund_04_u_is_literal_text_in_insert_and_disabled_modes).
// traceability: untraced - R1059-663-MUND-04 (#663) `u` in Insert mode or Disabled mode inserts the literal letter `u`
#[test]
fn r1059_663_mund_04_u_is_literal_text_in_insert_and_disabled_modes() {
    // Scenario: u is literal text in Insert mode [R1059-663-MUND-04]
    let (mut app, _dir) = normal_app("alpha\n");
    app.handle_key("i");
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Insert);
    app.handle_key("u");
    assert_eq!(text(&app), "ualpha\n");
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Insert);

    // Returning to Normal mode and pressing `u` undoes the Insert-mode `u` just like `ctrl+z`.
    let (mut app_z, _dir_z) = normal_app("alpha\n");
    app_z.handle_key("i");
    app_z.handle_key("u");
    app.handle_key("esc");
    app_z.handle_key("esc");
    app.handle_key("u");
    app_z.handle_key("ctrl+z");
    assert_eq!(text(&app), "alpha\n");
    assert_eq!(text(&app), text(&app_z));
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Normal);

    // Disabled mode (projected and raw view) inserts literal `u`.
    let (mut disabled_app, _dir_d) = create_test_app("alpha\n");
    disabled_app.handle_key("u");
    assert_eq!(text(&disabled_app), "ualpha\n");
    disabled_app.handle_key("ctrl+r");
    disabled_app.handle_key("u");
    assert_eq!(text(&disabled_app), "uualpha\n");
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::handle_modal_subset_key (dropping the Mode::Normal guard on `u` so Visual mode undoes fails r1059_663_mund_05_u_is_refused_in_visual_mode_and_after_pending_sequence).
// traceability: untraced - R1059-663-MUND-05 (#663) `u` in Visual mode or after a pending count or operator sequence is refused without undoing anything
#[test]
fn r1059_663_mund_05_u_is_refused_in_visual_mode_and_after_pending_sequence() {
    // Scenario: u is refused in Visual mode and after a pending count [R1059-663-MUND-05]
    let source = "alpha beta\n";
    let (mut app, _dir) = normal_app(source);
    app.handle_key("x");
    assert_eq!(text(&app), "lpha beta\n");
    let after_edit = pristine(&app);

    // Visual mode with a selection refuses `u` and does not undo `x`.
    app.handle_key("v");
    app.handle_key("l");
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Visual);
    assert_eq!(app.selection_range(), Some((0, 1)));
    app.notification = None;
    app.handle_key("u");
    assert_eq!(
        app.notification.as_deref(),
        Some("Unsupported modal subset key")
    );
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Visual);
    assert_eq!(app.selection_range(), Some((0, 1)));
    assert_eq!(text(&app), "lpha beta\n");
    assert_eq!(pristine(&app), after_edit);

    // Pending count and operator sequences refuse `u` without undoing `x`.
    app.handle_key("esc");
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Normal);
    for seq in ["2u", "du", "cu", "2du"] {
        app.notification = None;
        keys(&mut app, seq);
        assert_eq!(
            app.notification.as_deref(),
            Some("Unsupported modal subset sequence"),
            "{seq}"
        );
        assert_eq!(app.modal_editing.mode, modal_editing::Mode::Normal, "{seq}");
        assert!(app.modal_editing.pending.is_none(), "{seq}");
        assert_eq!(text(&app), "lpha beta\n", "{seq}");
        assert_eq!(pristine(&app), after_edit, "{seq}");
    }

    // r1240: `gu` is the required partial prefix of the bare `guu` command.
    app.notification = None;
    keys(&mut app, "gu");
    assert!(app.notification.is_none());
    assert!(app.modal_editing.pending.is_some());
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Normal);
    assert_eq!(pristine(&app), after_edit);
    app.handle_key("esc");
    assert!(app.modal_editing.pending.is_none());
    assert_eq!(pristine(&app), after_edit);

    // Subsequent plain `u` in Normal mode still undoes `x` back to `source`.
    app.handle_key("u");
    assert_eq!(text(&app), source);
}

// ---- R1059-663-MDEL (#663): modal `D` deletes from the caret to the end of the line ----

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_delete_to_eol (deleting only one grapheme cluster on `D` or switching to Insert mode with change=true fails r1059_663_mdel_01_d_deletes_to_eol_in_one_undo_transaction_and_keeps_caret).
// traceability: untraced - R1059-663-MDEL-01, R1059-663-MDEL-03 (#663) `D` in Normal mode deletes from the caret to the end of the line content in one undo transaction and keeps the caret at the deletion point in Normal mode
#[test]
fn r1059_663_mdel_01_d_deletes_to_eol_in_one_undo_transaction_and_keeps_caret() {
    // Scenario: D deletes to the end of the line [R1059-663-MDEL-01 R1059-663-MDEL-03]
    let source = "alpha beta\nsecond\n";
    let (mut app, _dir) = normal_app(source);
    keys(&mut app, "w");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 6));
    assert!(app.add_secondary_cursor_at(1, 2));
    assert!(app.has_secondary_cursors());
    let (rev, hist) = (app.editor_state.document.revision().get(), pristine(&app).1);
    app.notification = None;

    app.handle_key("D");
    assert_eq!(text(&app), "alpha \nsecond\n");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 6));
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Normal);
    assert_eq!(app.notification, None);
    assert!(!app.has_secondary_cursors());
    assert_eq!(app.editor_state.document.revision().get(), rev + 1);
    assert_eq!(pristine(&app).1, hist + 1);

    app.handle_key("ctrl+z");
    assert_eq!(text(&app), source);
    app.handle_key("ctrl+y");
    assert_eq!(text(&app), "alpha \nsecond\n");

    // From column 0, `D` deletes the entire line content while preserving the LF terminator.
    app.handle_key("0");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    app.handle_key("D");
    assert_eq!(text(&app), "\nsecond\n");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Normal);

    // Wide, combining, and ZWJ grapheme clusters plus narrow terminal rendering.
    let cluster_source = "e\u{301}界👩‍💻!\r\nnext\r\n";
    let (mut app, _dir) = normal_app(cluster_source);
    app.handle_key("l");
    assert_eq!((app.cursor_row, app.cursor_col), (0, "e\u{301}".len()));
    app.handle_key("D");
    assert_eq!(text(&app), "e\u{301}\r\nnext\r\n");
    assert_eq!((app.cursor_row, app.cursor_col), (0, "e\u{301}".len()));
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Normal);
    for width in [1, 2, 3, 24, 80] {
        let frame = app.render_frame(width, 5);
        assert_eq!(frame.width(), width);
        assert!(text_columns(&app.status_line(width).0) <= usize::from(width));
    }
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_delete_to_eol (computing `D` end with raw rope line length including `\r\n`/`\n` or extending into the next line fails r1059_663_mdel_03_d_keeps_crlf_lf_and_unterminated_last_line).
// traceability: untraced - R1059-663-MDEL-03 (#663) `D` never deletes the line terminator or any text of another line for LF, CRLF, and unterminated last lines
#[test]
fn r1059_663_mdel_03_d_keeps_crlf_lf_and_unterminated_last_line() {
    // Scenario: D keeps the CRLF terminator and the last unterminated line [R1059-663-MDEL-03]
    let (mut app, _dir) = normal_app("one two\r\nthree four");
    keys(&mut app, "w");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 4));
    app.handle_key("D");
    assert_eq!(text(&app), "one \r\nthree four");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 4));
    assert_eq!(app.line_count(), 2);

    keys(&mut app, "j0w");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 6));
    app.handle_key("D");
    assert_eq!(text(&app), "one \r\nthree ");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 6));
    assert_eq!(app.line_count(), 2);

    // LF and CRLF from column 0 preserve exact line terminators and subsequent rows.
    for (source, want) in [
        ("abc\r\ndef\r\n", "\r\ndef\r\n"),
        ("abc\ndef\n", "\ndef\n"),
        ("abc\r\ndef", "\r\ndef"),
    ] {
        let (mut app, _dir) = normal_app(source);
        app.handle_key("D");
        assert_eq!(text(&app), want, "{source:?}");
        assert_eq!((app.cursor_row, app.cursor_col), (0, 0), "{source:?}");
    }
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_delete_to_eol (extending `D` by 1 byte when `col == line.len()` or committing an empty transaction fails r1059_663_mdel_02_d_at_end_of_line_is_noop).
// traceability: untraced - R1059-663-MDEL-02 (#663) when the caret is at the end of the line content, `D` leaves document bytes, revision, and undo history unchanged
#[test]
fn r1059_663_mdel_02_d_at_end_of_line_is_noop() {
    // Scenario: D at the end of the line is a no-op [R1059-663-MDEL-02]
    for (source, col) in [
        ("alpha\n", 5),
        ("alpha\r\n", 5),
        ("alpha", 5),
        ("alpha\n", 99),
        ("\n", 0),
        ("\r\n", 0),
        ("", 0),
    ] {
        let (mut app, _dir) = normal_app(source);
        app.cursor_col = col;
        let expected_col = col.min(5);
        let before = pristine(&app);
        app.notification = None;
        app.handle_key("D");
        assert_eq!(text(&app), source, "{source:?} col={col}");
        assert_eq!(pristine(&app), before, "{source:?} col={col}");
        assert_eq!(
            (app.cursor_row, app.cursor_col),
            (
                0,
                if source.starts_with("alpha") {
                    expected_col
                } else {
                    0
                }
            ),
            "{source:?} col={col}"
        );
        assert_eq!(app.modal_editing.mode, modal_editing::Mode::Normal);
        assert_eq!(app.notification, None, "{source:?} col={col}");
    }
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::handle_modal_subset_key (dropping `if self.modal_editing.mode == Mode::Normal` on `D` or ignoring `self.readonly` in `modal_delete` fails r1059_663_mdel_04_05_d_refused_on_readonly_visual_and_pending_sequences).
// traceability: untraced - R1059-663-MDEL-04, R1059-663-MDEL-05 (#663) `D` refuses on a read-only document and in Visual mode or after a pending count or operator sequence without editing or moving the caret
#[test]
fn r1059_663_mdel_04_05_d_refused_on_readonly_visual_and_pending_sequences() {
    // Scenario: D is refused on a read-only document and after a pending sequence [R1059-663-MDEL-04 R1059-663-MDEL-05]
    let source = "alpha beta\r\nsecond\r\n";

    // Read-only document refusal [R1059-663-MDEL-04]
    let (mut app, _dir) = normal_app(source);
    app.cursor_col = 2;
    app.readonly = true;
    let before = pristine(&app);
    app.notification = None;
    app.handle_key("D");
    assert_eq!(
        app.notification.as_deref(),
        Some("Cannot edit: document is read-only")
    );
    assert_eq!(text(&app), source);
    assert_eq!(pristine(&app), before);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Normal);

    // Visual mode refusal [R1059-663-MDEL-05]
    let (mut app, _dir) = normal_app(source);
    keys(&mut app, "vl");
    let before = pristine(&app);
    let sel = app.selection_range();
    app.notification = None;
    app.handle_key("D");
    assert_eq!(
        app.notification.as_deref(),
        Some("Unsupported modal subset key")
    );
    assert_eq!(text(&app), source);
    assert_eq!(pristine(&app), before);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 1));
    assert_eq!(app.selection_range(), sel);
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Visual);
    app.handle_key("esc");

    // Pending count and operator sequences refused [R1059-663-MDEL-05]
    for seq in ["2D", "99D", "dD", "cD", "gD", "2dD", "2cD"] {
        let (mut app, _dir) = normal_app(source);
        app.cursor_col = 3;
        let before = pristine(&app);
        app.notification = None;
        keys(&mut app, seq);
        assert_eq!(
            app.notification.as_deref(),
            Some("Unsupported modal subset sequence"),
            "{seq}"
        );
        assert!(app.modal_editing.pending.is_none(), "{seq}");
        assert_eq!(text(&app), source, "{seq}");
        assert_eq!(pristine(&app), before, "{seq}");
        assert_eq!((app.cursor_row, app.cursor_col), (0, 3), "{seq}");
        assert_eq!(app.modal_editing.mode, modal_editing::Mode::Normal, "{seq}");
    }

    let (mut app, _dir) = normal_app(source);
    let before = pristine(&app);
    keys(&mut app, "100D");
    assert_eq!(
        app.notification.as_deref(),
        Some("Invalid modal count: use 1-99")
    );
    assert!(app.modal_editing.pending.is_none());
    assert_eq!(text(&app), source);
    assert_eq!(pristine(&app), before);

    // Insert and Disabled modes type `D` literally.
    let (mut app, _dir) = create_test_app("");
    keys(&mut app, "D");
    assert_eq!(text(&app), "D");
    app.handle_key("ctrl+r");
    keys(&mut app, "D");
    assert_eq!(text(&app), "DD");
    toggle(&mut app);
    app.handle_key("i");
    keys(&mut app, "D2D");
    assert_eq!(text(&app), "DDD2D");
}

// ---- R1058-663-MILE (#663): Modal `I` and `A` enter Insert at line edges ----

// mutant: crates/editxr-app/src/editor/modal_editing.rs::handle_modal_subset_key (routing `I` to `0` instead of `^`, omitting the `^` motion, or mutating the document on `I` fails r1058_663_mile_01_upper_i_enters_insert_at_first_nonblank_and_clamps_blank_line).
// traceability: untraced - R1058-663-MILE-01, R1058-663-MILE-03 (#663) `I` in Normal mode moves to the first non-blank cluster via `^` and enters Insert without mutating the document
#[test]
fn r1058_663_mile_01_upper_i_enters_insert_at_first_nonblank_and_clamps_blank_line() {
    // Scenario: I enters Insert at the first non-blank column [R1058-663-MILE-01]
    let source = "  ab\ncd";
    let (mut app, _dir) = normal_app(source);
    app.clipboard.set_internal_buffer("preserved-clip-i");
    app.cursor_col = 3;
    app.goal_screen_col = Some(77);
    app.caret_focus = None;
    app.notification = None;
    let before = pristine(&app);
    let clean_before = app.editor_state.document.is_clean();

    app.handle_key("I");
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Insert);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(app.caret_focus, Some(0));
    assert_eq!(app.notification, None);
    assert_eq!(text(&app), source);
    assert_eq!(pristine(&app), before);
    assert_eq!(app.editor_state.document.is_clean(), clean_before);
    assert_eq!(app.clipboard.internal_buffer(), Some("preserved-clip-i"));

    app.handle_key("X");
    assert_eq!(text(&app), "  Xab\ncd");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 3));
    assert_eq!(
        app.editor_state.document.revision().get(),
        before.0.get() + 1
    );
    assert_eq!(pristine(&app).1, before.1 + 1);
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), source);
    app.handle_key("ctrl+y");
    assert_eq!(text(&app), "  Xab\ncd");

    // Secondary cursors are preserved by `I` itself (no mutation on mode entry).
    let (mut sec_app, _sec_dir) = normal_app(source);
    assert!(sec_app.add_secondary_cursor_at(1, 1));
    let sec_before = sec_app.secondary_cursors().to_vec();
    sec_app.handle_key("I");
    assert_eq!(sec_app.modal_editing.mode, modal_editing::Mode::Insert);
    assert_eq!(sec_app.secondary_cursors(), sec_before.as_slice());

    // Indented ASCII/Unicode and Scenario 3 blank/whitespace-only lines across LF, CRLF, and EOF.
    let cases: &[(&str, usize, &str)] = &[
        ("\t  hello", 3, "\t  Xhello"),
        ("  \t \u{301}x", 3, "  \tX \u{301}x"),
        ("  界x", 2, "  X界x"),
        (" \t👩\u{200d}💻x", 2, " \tX👩\u{200d}💻x"),
        ("\u{a0}x", 0, "X\u{a0}x"),
        ("  \u{3000}x", 2, "  X\u{3000}x"),
        ("", 0, "X"),
        ("   \t ", 5, "   \t X"),
    ];
    for &(line, expected_col, expected_after_x) in cases {
        for term in ["\n", "\r\n", ""] {
            let doc = format!("prefix\n{line}{term}");
            for start_at_end in [false, true] {
                let (mut app, _dir) = normal_app(&doc);
                app.handle_key("j");
                if start_at_end {
                    app.handle_key("$");
                } else {
                    app.handle_key("0");
                }
                let snap = pristine(&app);
                app.notification = None;
                app.handle_key("I");
                assert_eq!(app.modal_editing.mode, modal_editing::Mode::Insert);
                assert_eq!(
                    (app.cursor_row, app.cursor_col, app.notification.as_deref()),
                    (1, expected_col, None),
                    "line={line:?} term={term:?} start_at_end={start_at_end}"
                );
                assert_eq!(text(&app), doc);
                assert_eq!(pristine(&app), snap);
                app.handle_key("X");
                assert_eq!(
                    text(&app),
                    format!("prefix\n{expected_after_x}{term}"),
                    "line={line:?} term={term:?}"
                );
            }
        }
    }
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::handle_modal_subset_key (routing `A` to `l` instead of `$`, omitting the `$` motion, or advancing past LF/CRLF terminators fails r1058_663_mile_02_upper_a_enters_insert_at_end_of_line_before_terminators).
// traceability: untraced - R1058-663-MILE-02, R1058-663-MILE-03 (#663) `A` in Normal mode moves to the end of the line before LF/CRLF via `$` and enters Insert without mutating the document
#[test]
fn r1058_663_mile_02_upper_a_enters_insert_at_end_of_line_before_terminators() {
    // Scenario: A enters Insert at the end of the line before the terminator [R1058-663-MILE-02]
    let source = "ab\r\ncd";
    let (mut app, _dir) = normal_app(source);
    app.clipboard.set_internal_buffer("preserved-clip-a");
    app.cursor_col = 0;
    app.goal_screen_col = Some(42);
    app.caret_focus = None;
    app.notification = None;
    let before = pristine(&app);
    let clean_before = app.editor_state.document.is_clean();

    app.handle_key("A");
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Insert);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(app.caret_focus, Some(0));
    assert_eq!(app.notification, None);
    assert_eq!(text(&app), source);
    assert_eq!(pristine(&app), before);
    assert_eq!(app.editor_state.document.is_clean(), clean_before);
    assert_eq!(app.clipboard.internal_buffer(), Some("preserved-clip-a"));

    app.handle_key("Z");
    assert_eq!(text(&app), "abZ\r\ncd");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 3));
    assert_eq!(
        app.editor_state.document.revision().get(),
        before.0.get() + 1
    );
    assert_eq!(pristine(&app).1, before.1 + 1);
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), source);
    app.handle_key("ctrl+y");
    assert_eq!(text(&app), "abZ\r\ncd");

    // Secondary cursors are preserved by `A` itself (no mutation on mode entry).
    let (mut sec_app, _sec_dir) = normal_app(source);
    assert!(sec_app.add_secondary_cursor_at(1, 1));
    let sec_before = sec_app.secondary_cursors().to_vec();
    sec_app.handle_key("A");
    assert_eq!(sec_app.modal_editing.mode, modal_editing::Mode::Insert);
    assert_eq!(sec_app.secondary_cursors(), sec_before.as_slice());

    // Multi-grapheme, LF/CRLF, blank/whitespace-only, and empty lines from column 0 or mid-line.
    for (doc, start_col, expected_col, expected_after_z) in [
        ("ab\ncd", 0, 2, "abZ\ncd"),
        (
            "e\u{301}界👩‍💻!\r\nnext",
            0,
            "e\u{301}界👩‍💻!".len(),
            "e\u{301}界👩‍💻!Z\r\nnext",
        ),
        (
            "e\u{301}界👩‍💻!\nnext",
            "e\u{301}".len(),
            "e\u{301}界👩‍💻!".len(),
            "e\u{301}界👩‍💻!Z\nnext",
        ),
        ("\r\ncd", 0, 0, "Z\r\ncd"),
        ("\ncd", 0, 0, "Z\ncd"),
        ("   \t \r\ncd", 1, 5, "   \t Z\r\ncd"),
        ("unterminated", 3, 12, "unterminatedZ"),
        ("", 0, 0, "Z"),
    ] {
        let (mut app, _dir) = normal_app(doc);
        app.cursor_col = start_col;
        let snap = pristine(&app);
        app.notification = None;
        app.handle_key("A");
        assert_eq!(
            app.modal_editing.mode,
            modal_editing::Mode::Insert,
            "{doc:?}"
        );
        assert_eq!(
            (app.cursor_row, app.cursor_col, app.notification.as_deref()),
            (0, expected_col, None),
            "{doc:?}"
        );
        assert_eq!(text(&app), doc, "{doc:?}");
        assert_eq!(pristine(&app), snap, "{doc:?}");
        app.handle_key("Z");
        assert_eq!(text(&app), expected_after_z, "{doc:?}");
    }
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::handle_modal_subset_key (allowing `I` or `A` in Visual mode or mutating document state on read-only `I`/`A` entry fails r1058_663_mile_03_readonly_entry_and_visual_mode_refusal_preserve_state).
// traceability: untraced - R1058-663-MILE-03, R1058-663-MILE-04 (#663) read-only `I`/`A` enters Insert without write authority and Visual mode refuses `I`/`A` while preserving the selection anchor
#[test]
fn r1058_663_mile_03_readonly_entry_and_visual_mode_refusal_preserve_state() {
    // Read-only document: `I` and `A` enter Insert at target column; subsequent typing is refused.
    let source = "  e\u{301}界👩‍💻\r\n";
    let (mut app, _dir) = normal_app(source);
    app.readonly = true;
    app.cursor_col = "  e\u{301}界👩‍💻".len();
    let before = pristine(&app);

    app.handle_key("I");
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Insert);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    assert_eq!(text(&app), source);
    assert_eq!(pristine(&app), before);
    app.handle_key("X");
    assert_eq!(
        app.notification.as_deref(),
        Some("Cannot edit: document is read-only")
    );
    assert_eq!(text(&app), source);
    assert_eq!(pristine(&app), before);

    app.handle_key("esc");
    app.handle_key("0");
    app.notification = None;
    app.handle_key("A");
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Insert);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, "  e\u{301}界👩‍💻".len())
    );
    assert_eq!(text(&app), source);
    assert_eq!(pristine(&app), before);
    app.handle_key("Z");
    assert_eq!(
        app.notification.as_deref(),
        Some("Cannot edit: document is read-only")
    );
    assert_eq!(text(&app), source);
    assert_eq!(pristine(&app), before);
    for width in [1, 2, 3, 80] {
        let frame = app.render_frame(width, 5);
        assert_eq!(frame.width(), width);
        assert!(text_columns(&app.status_line(width).0) <= usize::from(width));
    }

    // Visual mode refuses `I` and `A` while preserving Mode::Visual and the selection anchor.
    let vis_source = "  abc\r\ndef";
    let (mut app, _dir) = normal_app(vis_source);
    keys(&mut app, "jlvh");
    let anchor = (app.selection_anchor_row, app.selection_anchor_col);
    let pos = (app.cursor_row, app.cursor_col);
    let sel = app.selection_range();
    let before = pristine(&app);
    for key in ["I", "A"] {
        app.notification = None;
        app.handle_key(key);
        assert_eq!(
            app.notification.as_deref(),
            Some("Unsupported modal subset key"),
            "{key}"
        );
        assert_eq!(app.modal_editing.mode, modal_editing::Mode::Visual, "{key}");
        assert_eq!(
            (app.selection_anchor_row, app.selection_anchor_col),
            anchor,
            "{key}"
        );
        assert_eq!((app.cursor_row, app.cursor_col), pos, "{key}");
        assert_eq!(app.selection_range(), sel, "{key}");
        assert_eq!(text(&app), vis_source, "{key}");
        assert_eq!(pristine(&app), before, "{key}");
    }
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_pending_key (accepting `2I`, `2A`, `dI`, `cA`, `gI`, or `100I` or intercepting `I`/`A` in Insert, Disabled, or prompt contexts fails r1058_663_mile_04_pending_counts_and_operators_refuse_and_non_normal_contexts_type_literally).
// traceability: untraced - R1058-663-MILE-04 (#663) pending counts and operators (`2I`, `2A`, `dI`, `dA`, `cI`, `cA`, `gI`, `gA`, `100I`, `100A`) are refused without entering Insert, while Insert, Disabled, and open prompts receive literal `I` and `A`
#[test]
fn r1058_663_mile_04_pending_counts_and_operators_refuse_and_non_normal_contexts_type_literally() {
    // Scenario: pending counts and operators refuse I and A [R1058-663-MILE-04]
    let source = "  abc\r\n";
    for (seq, expected_notice) in [
        ("2I", "Unsupported modal subset sequence"),
        ("2A", "Unsupported modal subset sequence"),
        ("99I", "Unsupported modal subset sequence"),
        ("99A", "Unsupported modal subset sequence"),
        ("dI", "Unsupported modal subset sequence"),
        ("dA", "Unsupported modal subset sequence"),
        ("cI", "Unsupported modal subset sequence"),
        ("cA", "Unsupported modal subset sequence"),
        ("gI", "Unsupported modal subset sequence"),
        ("gA", "Unsupported modal subset sequence"),
        ("2dI", "Unsupported modal subset sequence"),
        ("2cA", "Unsupported modal subset sequence"),
        ("100I", "Invalid modal count: use 1-99"),
        ("100A", "Invalid modal count: use 1-99"),
    ] {
        let (mut app, _dir) = normal_app(source);
        app.cursor_col = 3;
        let before = pristine(&app);
        for ch in seq[..seq.len() - 1].chars() {
            app.handle_key(&ch.to_string());
        }
        app.notification = None;
        app.handle_key(&seq[seq.len() - 1..]);
        assert_eq!(app.notification.as_deref(), Some(expected_notice), "{seq}");
        assert_eq!(app.modal_editing.mode, modal_editing::Mode::Normal, "{seq}");
        assert!(app.modal_editing.pending.is_none(), "{seq}");
        assert_eq!((app.cursor_row, app.cursor_col), (0, 3), "{seq}");
        assert_eq!(text(&app), source, "{seq}");
        assert_eq!(pristine(&app), before, "{seq}");

        // Subsequent bare I and A work cleanly without suffix replay.
        app.handle_key("I");
        assert_eq!(app.modal_editing.mode, modal_editing::Mode::Insert, "{seq}");
        assert_eq!((app.cursor_row, app.cursor_col), (0, 2), "{seq}");
        app.handle_key("esc");
        app.handle_key("A");
        assert_eq!(app.modal_editing.mode, modal_editing::Mode::Insert, "{seq}");
        assert_eq!((app.cursor_row, app.cursor_col), (0, 5), "{seq}");
    }

    // Disabled (rendered and raw view), Insert mode, and open prompts receive literal `I` and `A`.
    let (mut app, _dir) = create_test_app("  bc");
    keys(&mut app, "IA");
    assert_eq!(text(&app), "IA  bc");
    app.handle_key("ctrl+r");
    keys(&mut app, "IA");
    assert_eq!(text(&app), "IAIA  bc");
    toggle(&mut app);
    // Lowercase `i` and `a` remain unchanged.
    app.handle_key("i");
    keys(&mut app, "IA");
    assert_eq!(text(&app), "IAIAIA  bc");
    app.handle_key("esc");
    app.cursor_col = 0;
    app.handle_key("a");
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Insert);
    assert_eq!(app.cursor_col, 1);
    app.handle_key("esc");

    // Save-As, Command Palette, and Find prompts own `I` and `A`.
    app.handle_key("ctrl+shift+s");
    keys(&mut app, "IA");
    assert_eq!(app.save_as_destination.as_deref(), Some("IA"));
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Normal);
    app.handle_key("esc");

    app.handle_key("ctrl+p");
    keys(&mut app, "IA");
    assert_eq!(app.command_palette.query(), "IA");
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Normal);
    app.handle_key("esc");

    app.handle_key("ctrl+f");
    keys(&mut app, "IA");
    assert_eq!(app.find_query.as_deref(), Some("IA"));
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Normal);
    app.handle_key("esc");
    assert_eq!(text(&app), "IAIAIA  bc");
}

// mutant: dropping change=true or skipping modal_delete fails r1061_663_mchg_01_c_deletes_one_range_then_enters_insert.
// traceability: untraced - R1061-663-MCHG-01 (#663) C changes the line content in one transaction and enters Insert, post-v1 without an authorized F-id (EX-663).
#[test]
fn r1061_663_mchg_01_c_deletes_one_range_then_enters_insert() {
    let source = "alpha beta\nsecond\n";
    let (mut app, _dir) = normal_app(source);
    app.handle_key("w");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 6));
    assert!(app.add_secondary_cursor_at(1, 2));
    let (revision, history) = pristine(&app);
    app.notification = None;
    app.handle_key("C");
    assert_eq!(text(&app), "alpha \nsecond\n");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 6));
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Insert);
    assert_eq!(app.notification, None);
    assert!(!app.has_secondary_cursors());
    assert_eq!(
        (pristine(&app).0.get(), pristine(&app).1),
        (revision.get() + 1, history + 1)
    );
    app.handle_key("x");
    assert_eq!(text(&app), "alpha x\nsecond\n");
    assert_eq!(
        (pristine(&app).0.get(), pristine(&app).1),
        (revision.get() + 2, history + 2)
    );
    app.handle_key("esc");
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "alpha \nsecond\n");
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), source);
    app.handle_key("ctrl+y");
    assert_eq!(text(&app), "alpha \nsecond\n");

    let (mut app, _dir) = normal_app("abc\nnext");
    app.handle_key("C");
    assert_eq!(text(&app), "\nnext");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Insert);
}

// mutant: failing to enter Insert for the empty range, or committing an empty replacement, fails r1061_663_mchg_02_c_at_eol_enters_insert_without_a_transaction.
// traceability: untraced - R1061-663-MCHG-02 (#663) C at line-content end enters Insert without changing bytes, revision or history (EX-663).
#[test]
fn r1061_663_mchg_02_c_at_eol_enters_insert_without_a_transaction() {
    for (source, col, expected_col) in [
        ("alpha\n", 5, 5),
        ("alpha\r\nnext", 5, 5),
        ("alpha", 5, 5),
        ("alpha\n", 99, 5),
        ("\nnext", 0, 0),
        ("\r\nnext", 0, 0),
        ("", 0, 0),
    ] {
        let (mut app, _dir) = normal_app(source);
        app.cursor_col = col;
        let before = pristine(&app);
        app.notification = None;
        app.handle_key("C");
        assert_eq!(
            app.modal_editing.mode,
            modal_editing::Mode::Insert,
            "{source:?}"
        );
        assert_eq!(text(&app), source, "{source:?}");
        assert_eq!(pristine(&app), before, "{source:?}");
        assert_eq!((app.cursor_row, app.cursor_col), (0, expected_col));
        assert_eq!(app.notification, None);
        app.handle_key("X");
        assert_eq!(
            (pristine(&app).0.get(), pristine(&app).1),
            (before.0.get() + 1, before.1 + 1)
        );
        app.handle_key("ctrl+z");
        assert_eq!(text(&app), source);
    }
    let (mut app, _dir) = normal_app("alpha\n");
    keys(&mut app, "j0");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 0));
    let before = pristine(&app);
    app.handle_key("C");
    assert_eq!(text(&app), "alpha\n");
    assert_eq!(pristine(&app), before);
    assert_eq!((app.cursor_row, app.cursor_col), (1, 0));
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Insert);
}

// mutant: taking the end from the raw rope line including its terminator fails r1061_663_mchg_03_c_preserves_terminators_and_whole_graphemes.
// traceability: untraced - R1061-663-MCHG-03 (#663) C preserves LF, CRLF and following text, including Unicode and an unterminated last line (EX-663).
#[test]
fn r1061_663_mchg_03_c_preserves_terminators_and_whole_graphemes() {
    let (mut app, _dir) = normal_app("one two\r\nthree four");
    app.handle_key("w");
    app.handle_key("C");
    assert_eq!(text(&app), "one \r\nthree four");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 4));
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Insert);
    app.handle_key("esc");
    keys(&mut app, "j0w");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 6));
    app.handle_key("C");
    assert_eq!(text(&app), "one \r\nthree ");
    assert_eq!(app.line_count(), 2);
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Insert);
    for (source, wanted) in [
        ("abc\ndef\n", "\ndef\n"),
        ("abc\r\ndef\r\n", "\r\ndef\r\n"),
        ("abc\r\ndef", "\r\ndef"),
    ] {
        let (mut app, _dir) = normal_app(source);
        app.handle_key("C");
        assert_eq!(text(&app), wanted);
        assert_eq!(app.modal_editing.mode, modal_editing::Mode::Insert);
    }
    let (mut app, _dir) = normal_app("e\u{301}界👩‍💻!\r\nnext\r\n");
    app.handle_key("l");
    assert_eq!(app.cursor_col, "e\u{301}".len());
    app.handle_key("C");
    assert_eq!(text(&app), "e\u{301}\r\nnext\r\n");
    assert_eq!((app.cursor_row, app.cursor_col), (0, "e\u{301}".len()));
    for width in [1, 2, 3, 24, 80] {
        assert_eq!(app.render_frame(width, 5).width(), width);
        assert!(text_columns(&app.status_line(width).0) <= usize::from(width));
    }
}

// mutant: entering Insert before checking readonly, including the empty-range case, fails r1061_663_mchg_04_c_refuses_readonly_before_and_at_line_end.
// traceability: untraced - R1061-663-MCHG-04 (#663) read-only C preserves bytes, revision, history and Normal mode with the existing refusal (EX-663).
#[test]
fn r1061_663_mchg_04_c_refuses_readonly_before_and_at_line_end() {
    for (source, col) in [
        ("alpha beta\r\nnext", 2),
        ("alpha\n", 5),
        ("\r\n", 0),
        ("", 0),
    ] {
        let (mut app, _dir) = normal_app(source);
        app.cursor_col = col;
        app.readonly = true;
        app.notification = None;
        let before = pristine(&app);
        app.handle_key("C");
        assert_eq!(
            app.notification.as_deref(),
            Some("Cannot edit: document is read-only")
        );
        assert_eq!(text(&app), source);
        assert_eq!(pristine(&app), before);
        assert_eq!((app.cursor_row, app.cursor_col), (0, col));
        assert_eq!(app.modal_editing.mode, modal_editing::Mode::Normal);
    }
}

// mutant: dropping C's Normal guard or accepting it after a pending operator/count fails r1061_663_mchg_05_c_keeps_visual_pending_and_input_owner_rules.
// traceability: untraced - R1061-663-MCHG-05 (#663) Visual/pending C refuses unchanged; Insert, Disabled and prompt contexts retain literal input ownership (EX-663).
#[test]
fn r1061_663_mchg_05_c_keeps_visual_pending_and_input_owner_rules() {
    let (mut app, _dir) = normal_app("alpha beta\r\nnext");
    keys(&mut app, "vl");
    let before = pristine(&app);
    let selection = app.selection_range();
    let position = (app.cursor_row, app.cursor_col);
    app.notification = None;
    app.handle_key("C");
    assert_eq!(
        app.notification.as_deref(),
        Some("Unsupported modal subset key")
    );
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Visual);
    assert_eq!(app.selection_range(), selection);
    assert_eq!((app.cursor_row, app.cursor_col), position);
    assert_eq!(pristine(&app), before);
    assert_eq!(text(&app), "alpha beta\r\nnext");
    for sequence in ["2C", "99C", "dC", "cC", "gC", "2dC", "2cC", "100C"] {
        let (mut app, _dir) = normal_app("alpha beta\nnext");
        app.cursor_col = 3;
        let before = pristine(&app);
        app.notification = None;
        keys(&mut app, sequence);
        assert_eq!(
            app.notification.as_deref(),
            Some(if sequence == "100C" {
                "Invalid modal count: use 1-99"
            } else {
                "Unsupported modal subset sequence"
            }),
            "{sequence}"
        );
        assert!(app.modal_editing.pending.is_none());
        assert_eq!(app.modal_editing.mode, modal_editing::Mode::Normal);
        assert_eq!((app.cursor_row, app.cursor_col), (0, 3));
        assert_eq!(pristine(&app), before);
        assert_eq!(text(&app), "alpha beta\nnext");
    }
    let (mut app, _dir) = create_test_app("");
    app.handle_key("C");
    assert_eq!(text(&app), "C");
    app.handle_key("ctrl+r");
    toggle(&mut app);
    app.handle_key("i");
    app.handle_key("C");
    assert_eq!(text(&app), "CC");
    app.handle_key("esc");
    app.handle_key("ctrl+shift+s");
    app.handle_key("C");
    assert_eq!(app.save_as_destination.as_deref(), Some("C"));
    assert_eq!(text(&app), "CC");
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Normal);
}

// ---- R1065-663-MBKX (#663): modal `X` and `{count}X` delete graphemes before caret ----

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_delete_prev_clusters (deleting forward like `x`, stepping 1 byte instead of prev_cluster_boundary, ignoring `count`, or entering Insert mode fails r1065_663_mbkx_01_x_and_counted_x_delete_graphemes_before_caret).
// traceability: untraced - R1065-663-MBKX-01 (#663) `X` and `{count}X` in Normal mode delete up to `count` whole grapheme clusters before the caret on the current line in one undo transaction and stay in Normal mode (EX-663).
#[test]
fn r1065_663_mbkx_01_x_and_counted_x_delete_graphemes_before_caret() {
    // 1. Whole multi-codepoint flag grapheme deleted before caret in one undo transaction.
    let (mut app, _dir) = normal_app("a\u{1f1ef}\u{1f1f5}b\nsecond\n");
    keys(&mut app, "ll");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, "a\u{1f1ef}\u{1f1f5}".len())
    );
    let (rev0, hist0) = pristine(&app);
    app.handle_key("X");
    assert_eq!(text(&app), "ab\nsecond\n");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 1));
    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Normal);
    assert_eq!(
        pristine(&app),
        (
            editxr_document::BufferRevision::from_u64(rev0.get() + 1),
            hist0 + 1
        )
    );
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "a\u{1f1ef}\u{1f1f5}b\nsecond\n");

    // 2. Counted `2X` and clamp when count exceeds graphemes before caret (`9X`), in one undo step each.
    let (mut counted, _c_dir) = normal_app("abcd\n");
    counted.cursor_col = 3;
    let (crev0, chist0) = pristine(&counted);
    keys(&mut counted, "2X");
    assert_eq!(text(&counted), "ad\n");
    assert_eq!((counted.cursor_row, counted.cursor_col), (0, 1));
    assert_eq!(counted.modal_editing.mode, modal_editing::Mode::Normal);
    assert_eq!(
        pristine(&counted),
        (
            editxr_document::BufferRevision::from_u64(crev0.get() + 1),
            chist0 + 1
        )
    );
    counted.handle_key("ctrl+z");
    assert_eq!(text(&counted), "abcd\n");

    counted.cursor_col = 2;
    keys(&mut counted, "9X");
    assert_eq!(text(&counted), "cd\n");
    assert_eq!((counted.cursor_row, counted.cursor_col), (0, 0));

    // 3. Combining marks, CJK, and ZWJ emoji clusters with CRLF preserved.
    let (mut uni, _u_dir) = normal_app("a\u{301}界👩\u{200d}💻z\r\ntail\r\n");
    keys(&mut uni, "$h");
    assert_eq!(uni.cursor_col, "a\u{301}界👩\u{200d}💻".len());
    keys(&mut uni, "2X");
    assert_eq!(text(&uni), "a\u{301}z\r\ntail\r\n");
    assert_eq!((uni.cursor_row, uni.cursor_col), (0, "a\u{301}".len()));
    assert_eq!(uni.modal_editing.mode, modal_editing::Mode::Normal);
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_delete_prev_clusters (stepping backward in document bytes across line boundaries when cursor_col == 0 fails r1065_663_mbkx_02_x_at_column_zero_is_noop_and_keeps_previous_line).
// traceability: untraced - R1065-663-MBKX-02 (#663) `X` and `{count}X` at column 0 never delete any line terminator or previous line text and leave document bytes, caret, revision and history unchanged (EX-663).
#[test]
fn r1065_663_mbkx_02_x_at_column_zero_is_noop_and_keeps_previous_line() {
    for source in ["first\nsecond\n", "first\r\nsecond\r\n", "\n"] {
        let (mut app, _dir) = normal_app(source);
        if source.starts_with("first") {
            keys(&mut app, "j0");
            assert_eq!((app.cursor_row, app.cursor_col), (1, 0));
        } else {
            assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
        }
        let row = app.cursor_row;
        let before = pristine(&app);
        for seq in ["X", "3X", "99X"] {
            app.notification = None;
            keys(&mut app, seq);
            assert_eq!(app.notification, None, "{source:?} {seq}");
            assert_eq!(text(&app), source, "{source:?} {seq}");
            assert_eq!(
                (app.cursor_row, app.cursor_col),
                (row, 0),
                "{source:?} {seq}"
            );
            assert_eq!(pristine(&app), before, "{source:?} {seq}");
            assert_eq!(app.modal_editing.mode, modal_editing::Mode::Normal);
        }
    }
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::handle_modal_subset_key (allowing `X` in Visual mode, after pending operators `d`/`c`/`g`, or mutating a read-only document fails r1065_663_mbkx_03_04_x_refused_on_readonly_visual_and_operator).
// traceability: untraced - R1065-663-MBKX-03 R1065-663-MBKX-04 (#663) `X` is refused on a read-only document, in Visual mode, and after pending operators while preserving literal input in Insert, Disabled and prompt contexts (EX-663).
#[test]
fn r1065_663_mbkx_03_04_x_refused_on_readonly_visual_and_operator() {
    // 1. Read-only document after column 0 shows read-only notice and stays in Normal mode.
    for seq in ["X", "2X"] {
        let (mut ro, _dir) = normal_app("alpha\n");
        ro.cursor_col = 2;
        ro.readonly = true;
        ro.notification = None;
        let before = pristine(&ro);
        keys(&mut ro, seq);
        assert_eq!(
            ro.notification.as_deref(),
            Some("Cannot edit: document is read-only"),
            "{seq}"
        );
        assert_eq!(text(&ro), "alpha\n", "{seq}");
        assert_eq!(pristine(&ro), before, "{seq}");
        assert_eq!((ro.cursor_row, ro.cursor_col), (0, 2), "{seq}");
        assert_eq!(ro.modal_editing.mode, modal_editing::Mode::Normal, "{seq}");
    }

    // 2. Visual mode refuses `X` and `2X` without changing selection, caret, mode or bytes.
    let (mut vis, _v_dir) = normal_app("alpha beta\n");
    keys(&mut vis, "vl");
    let before = pristine(&vis);
    let selection = vis.selection_range();
    let position = (vis.cursor_row, vis.cursor_col);
    vis.notification = None;
    vis.handle_key("X");
    assert_eq!(
        vis.notification.as_deref(),
        Some("Unsupported modal subset key")
    );
    assert_eq!(vis.modal_editing.mode, modal_editing::Mode::Visual);
    assert_eq!(vis.selection_range(), selection);
    assert_eq!((vis.cursor_row, vis.cursor_col), position);
    assert_eq!(pristine(&vis), before);
    assert_eq!(text(&vis), "alpha beta\n");

    vis.notification = None;
    keys(&mut vis, "2X");
    assert_eq!(
        vis.notification.as_deref(),
        Some("Unsupported modal subset sequence")
    );
    assert_eq!(vis.modal_editing.mode, modal_editing::Mode::Visual);
    assert_eq!(vis.selection_range(), selection);
    assert_eq!((vis.cursor_row, vis.cursor_col), position);
    assert_eq!(pristine(&vis), before);

    // 3. Pending operator and invalid count sequences refuse `X`.
    for sequence in ["dX", "cX", "gX", "2dX", "2cX", "100X"] {
        let (mut app, _dir) = normal_app("alpha beta\n");
        app.cursor_col = 3;
        let before = pristine(&app);
        app.notification = None;
        keys(&mut app, sequence);
        assert_eq!(
            app.notification.as_deref(),
            Some(if sequence == "100X" {
                "Invalid modal count: use 1-99"
            } else {
                "Unsupported modal subset sequence"
            }),
            "{sequence}"
        );
        assert!(app.modal_editing.pending.is_none());
        assert_eq!(app.modal_editing.mode, modal_editing::Mode::Normal);
        assert_eq!((app.cursor_row, app.cursor_col), (0, 3));
        assert_eq!(pristine(&app), before);
        assert_eq!(text(&app), "alpha beta\n");
    }

    // 4. Insert, Disabled, and prompt contexts keep literal `X`.
    let (mut app, _dir) = create_test_app("");
    app.handle_key("X");
    assert_eq!(text(&app), "X");
    app.handle_key("ctrl+r");
    toggle(&mut app);
    app.handle_key("i");
    app.handle_key("X");
    assert_eq!(text(&app), "XX");
    app.handle_key("esc");
    app.handle_key("ctrl+shift+s");
    app.handle_key("X");
    assert_eq!(app.save_as_destination.as_deref(), Some("X"));
    assert_eq!(text(&app), "XX");
}

// traceability: untraced - MPO-01/02 reserved shortcuts interrupt pending character operands (EX-663).
// mutant: modal_editing.rs::handle_modal_subset_key consumes reserved Ctrl keys as pending operands.
#[test]
fn mpo_reserved_shortcuts_cancel_pending_character_operands() {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use editxr_core::command::InputEvent;
    use editxr_terminal::decode_event;
    for operand in ["r", "f", "F", "t", "T"] {
        for shortcut in ['s', 'q', 'p'] {
            for dirty in [false, true] {
                let (mut app, _dir) = create_test_app("alpha beta\n");
                if dirty {
                    app.handle_key("Z");
                }
                app.handle_key("ctrl+r");
                toggle(&mut app);
                app.handle_key(operand);
                assert!(app.modal_editing.pending.is_some(), "{operand}");
                let bytes = app.document_bytes();
                let revision = app.editor_state.document.revision();
                let history = app.editor_state.document.history().clone();
                let saved_revision = app.editor_state.document.saved_revision();
                let save_intents = app.save_intent_sequence;
                let caret = (app.cursor_row, app.cursor_col);
                let clipboard = app.clipboard.internal_buffer().map(str::to_owned);
                let event = Event::Key(KeyEvent::new(
                    KeyCode::Char(shortcut),
                    KeyModifiers::CONTROL,
                ));
                let Some(InputEvent::Key(key)) = decode_event(&event) else {
                    panic!("decode control key")
                };
                app.handle_key(&key);
                assert!(app.modal_editing.pending.is_none(), "{operand} {key}");
                match shortcut {
                    'p' => {
                        assert!(app.command_palette.is_open(), "{operand} {key}");
                        app.handle_key("esc");
                    }
                    'q' if dirty => {
                        assert!(
                            matches!(app.exit_phase, editxr_core::state::ExitPhase::DirtyExit(_)),
                            "{operand} {key}"
                        );
                        app.handle_key("esc");
                    }
                    'q' => assert!(app.should_quit(), "{operand} {key}"),
                    's' => {
                        assert_eq!(app.save_intent_sequence - save_intents, u64::from(dirty));
                        super::tests::settle_saves(&mut app);
                        assert!(app.editor_state.document.is_clean(), "{operand} {key}");
                        assert_eq!(std::fs::read(app.session.resolved_path()).unwrap(), bytes);
                    }
                    _ => unreachable!(),
                }
                assert_eq!(app.document_bytes(), bytes);
                assert_eq!(app.editor_state.document.revision(), revision);
                if shortcut != 's' {
                    assert_eq!(app.editor_state.document.saved_revision(), saved_revision);
                }
                assert_eq!(app.editor_state.document.history(), &history);
                assert_eq!((app.cursor_row, app.cursor_col), caret);
                assert_eq!(
                    app.clipboard.internal_buffer().map(str::to_owned),
                    clipboard
                );
                app.handle_key("x");
                assert!(
                    app.modal_editing.pending.is_none(),
                    "{operand} {key} replayed"
                );
                assert_ne!(
                    app.document_bytes(),
                    bytes,
                    "{operand} {key} swallowed subsequent command"
                );
            }
        }
    }
    // A prompt owns the input before the document and must retire the operand.
    for operand in ["r", "f", "F", "t", "T"] {
        let (mut app, _dir) = normal_app("alpha beta\n");
        app.handle_key(operand);
        app.save_as_destination = Some(String::new());
        app.handle_key("ctrl+p");
        assert!(app.save_as_destination.is_some());
        assert!(!app.command_palette.is_open());
        assert!(app.modal_editing.pending.is_none());
        app.handle_key("esc");
        app.handle_key("x");
        assert_eq!(text(&app), "lpha beta\n");

        let (mut app, _dir) = normal_app("alpha beta\n");
        app.readonly = true;
        app.handle_key(operand);
        app.handle_key("ctrl+s");
        assert!(app.modal_editing.pending.is_none());
        assert_eq!(
            app.notification.as_deref(),
            Some("Cannot save: document is read-only")
        );
        app.handle_key("x");
        assert_eq!(text(&app), "alpha beta\n");
    }
}

// traceability: untraced - MVT-01/02/03 pending character operands preserve the view toggle (EX-663).
// mutant: modal_editing.rs::handle_modal_subset_key consumes Ctrl+R as an operand instead of routing it.
#[test]
fn mvt_pending_character_operands_preserve_decoded_view_toggle() {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
    use editxr_core::command::InputEvent;
    use editxr_terminal::decode_event;
    for operand in ["r", "f", "F", "t", "T"] {
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            for dirty in [false, true] {
                for readonly in [false, true] {
                    let (mut app, _dir) = create_test_app("alpha beta\n");
                    if dirty {
                        app.handle_key("Z");
                    }
                    app.handle_key("ctrl+r");
                    toggle(&mut app);
                    app.readonly = readonly;
                    app.handle_key(operand);
                    assert!(app.modal_editing.pending.is_some());
                    let bytes = app.document_bytes();
                    let revision = app.editor_state.document.revision();
                    let saved = app.editor_state.document.saved_revision();
                    let history = app.editor_state.document.history().clone();
                    let caret = (app.cursor_row, app.cursor_col);
                    let clipboard = app.clipboard.internal_buffer().map(str::to_owned);
                    let e = Event::Key(KeyEvent::new_with_kind(
                        KeyCode::Char('r'),
                        KeyModifiers::CONTROL,
                        kind,
                    ));
                    let Some(InputEvent::Key(key)) = decode_event(&e) else {
                        panic!("control key must decode")
                    };
                    assert_eq!(key, "ctrl+r");
                    app.handle_key(&key);
                    assert!(!app.raw_view, "{operand} {kind:?} dirty={dirty}");
                    assert_eq!(app.modal_editing.mode, modal_editing::Mode::Disabled);
                    assert_eq!(
                        app.modal_editing.pending.is_some(),
                        operand == "F",
                        "{operand}"
                    );
                    assert_eq!(app.document_bytes(), bytes);
                    assert_eq!(app.editor_state.document.revision(), revision);
                    assert_eq!(app.editor_state.document.saved_revision(), saved);
                    assert_eq!(app.editor_state.document.history(), &history);
                    assert_eq!((app.cursor_row, app.cursor_col), caret);
                    assert_eq!(
                        app.clipboard.internal_buffer().map(str::to_owned),
                        clipboard
                    );
                    if operand == "F" {
                        app.handle_key("a");
                        assert!(app.modal_editing.pending.is_none());
                        assert_eq!(app.document_bytes(), bytes);
                        assert_eq!((app.cursor_row, app.cursor_col), caret);
                    }
                }
            }
        }
    }
    let (mut app, _dir) = normal_app("alpha\n");
    app.handle_key("r");
    let release = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('r'),
        KeyModifiers::CONTROL,
        KeyEventKind::Release,
    ));
    assert!(decode_event(&release).is_none());
    assert!(app.raw_view);
    assert!(app.modal_editing.pending.is_some());
    let (mut prompt, _dir) = normal_app("alpha\n");
    prompt.handle_key("r");
    prompt.save_as_destination = Some(String::new());
    prompt.handle_key("ctrl+r");
    assert!(prompt.raw_view);
    assert!(prompt.save_as_destination.is_some());
    assert!(prompt.modal_editing.pending.is_none());
    for insert in [false, true] {
        let (mut app, _dir) = create_test_app("alpha\n");
        app.handle_key("ctrl+r");
        if insert {
            toggle(&mut app);
            app.handle_key("i");
        }
        app.handle_key("ctrl+r");
        assert!(!app.raw_view);
        assert_eq!(app.modal_editing.mode, modal_editing::Mode::Disabled);
    }
}

fn mst_decoded_stop(app: &mut EditorApp, kind: crossterm::event::KeyEventKind) {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    let decoded = editxr_terminal::decode_event(&Event::Key(KeyEvent::new_with_kind(
        KeyCode::Esc,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        kind,
    )));
    if kind == crossterm::event::KeyEventKind::Release {
        assert_eq!(decoded, None, "release must not dispatch global stop");
    } else if let Some(editxr_core::command::InputEvent::Key(key)) = decoded {
        assert_eq!(key, "ctrl+shift+esc");
        app.handle_key(&key);
    } else {
        panic!("stop press/repeat must decode to a key");
    }
}

fn mst_app(history: u8) -> (EditorApp, ScratchDir) {
    let (mut app, dir) = create_test_app("l界e\u{301}--l---l\r\nnext");
    app.handle_key("ctrl+r");
    if history != 0 {
        app.handle_key("Z");
        if history == 2 {
            app.handle_key("ctrl+z");
            assert!(app.editor_state.document.history().can_redo());
        } else {
            assert!(app.editor_state.document.history().can_undo());
        }
    } else {
        assert!(app.editor_state.document.is_clean());
    }
    toggle(&mut app);
    app.clipboard.set_internal_buffer("mst clipboard");
    (app, dir)
}

// mutant: try_global_stop_key retains modal_editing.pending instead of retiring it.
// traceability: untraced - MST-01/02 decoded stop cancels all pending character operands without editing, including clean, applied/redo history and readonly state (EX-663).
#[test]
fn mst_stop_cancels_operands_and_next_key_is_fresh_without_document_changes() {
    use crossterm::event::KeyEventKind::{Press, Release, Repeat};
    let snapshot = |app: &EditorApp| {
        (
            app.document_bytes(),
            app.editor_state.document.revision(),
            app.editor_state.document.saved_revision(),
            app.editor_state.document.history().clone(),
            (app.cursor_row, app.cursor_col),
            app.clipboard.internal_buffer().map(str::to_owned),
            app.selection_range(),
            app.modal_editing.mode,
        )
    };
    for operand in ["r", "f", "F", "t", "T"] {
        for history in 0..3 {
            for readonly in [false, true] {
                for kind in [Press, Repeat] {
                    let (mut app, _dir) = mst_app(history);
                    let (mut fresh, _fresh_dir) = mst_app(history);
                    app.readonly = readonly;
                    fresh.readonly = readonly;
                    app.handle_key(operand);
                    assert!(app.modal_editing.pending.is_some(), "{operand}");
                    let before = snapshot(&app);
                    mst_decoded_stop(&mut app, Release);
                    assert!(app.modal_editing.pending.is_some());
                    assert_eq!(snapshot(&app), before);
                    mst_decoded_stop(&mut app, kind);
                    assert_eq!(app.notification.as_deref(), Some("No agents running"));
                    assert!(app.modal_editing.pending.is_none(), "{operand}");
                    assert_eq!(snapshot(&app), before, "stop must not edit {operand}");
                    app.handle_key("l");
                    fresh.handle_key("l");
                    assert_eq!(
                        snapshot(&app),
                        snapshot(&fresh),
                        "fresh key after {operand}"
                    );
                    assert!(app.modal_editing.pending.is_none());
                }
            }
        }
    }
}

// mutant: try_global_stop_key suppresses stop_agents or calls it twice (the second call loses the active-agents notice).
// traceability: untraced - MST-03 decoded stop retains single dispatch, notices and owner priority in disabled, Insert, Visual and prompt contexts (EX-663).
#[cfg(unix)]
#[test]
fn mst_stop_preserves_other_owners_and_dispatches_once() {
    use crossterm::event::KeyEventKind::{Press, Release, Repeat};
    for owner in ["disabled", "insert", "visual", "palette", "find", "save-as"] {
        for kind in [Press, Repeat] {
            let (mut app, _dir) = mst_app(2);
            match owner {
                "disabled" => toggle(&mut app),
                "insert" => app.handle_key("i"),
                "visual" => app.handle_key("v"),
                "palette" => app.handle_key("ctrl+p"),
                "find" => app.handle_key("ctrl+f"),
                "save-as" => app.handle_key("ctrl+shift+s"),
                _ => unreachable!(),
            }
            let (_sink, inbox) = std::sync::mpsc::sync_channel(1);
            let mut host = crate::ipc_host::IpcHost::new(None, inbox);
            host.set_write_grant_for_test();
            app.attach_ipc(host);
            let before = (
                app.document_bytes(),
                app.editor_state.document.revision(),
                app.editor_state.document.saved_revision(),
                app.editor_state.document.history().clone(),
                (app.cursor_row, app.cursor_col),
                app.selection_range(),
                app.modal_editing.mode,
                app.find_query.clone(),
                app.save_as_destination.clone(),
            );
            mst_decoded_stop(&mut app, Release);
            assert!(app.ipc.as_ref().unwrap().writes_enabled());
            mst_decoded_stop(&mut app, kind);
            assert!(!app.ipc.as_ref().unwrap().writes_enabled(), "{owner}");
            assert_eq!(app.notification.as_deref(), Some("Agent writes stopped"));
            assert!(!app.command_palette.is_open());
            assert_eq!(
                (
                    app.document_bytes(),
                    app.editor_state.document.revision(),
                    app.editor_state.document.saved_revision(),
                    app.editor_state.document.history().clone(),
                    (app.cursor_row, app.cursor_col),
                    app.selection_range(),
                    app.modal_editing.mode,
                    app.find_query.clone(),
                    app.save_as_destination.clone(),
                ),
                before,
                "{owner}"
            );
            assert_eq!(app.clipboard.internal_buffer(), Some("mst clipboard"));
        }
    }
}
