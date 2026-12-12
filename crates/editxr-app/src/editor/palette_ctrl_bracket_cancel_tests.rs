//! PBC-01..03 (#253): While the Command Palette owns input, decoded `Ctrl+[`
//! (`"ctrl+["`, Press and Repeat) cancels it identically to `Esc`, closing
//! `command_palette` and setting `notification = None` including below
//! `palette_fits` (such as a `1x1` or `20x4` viewport), without executing the
//! selected command or mutating canonical document bytes, revision, saved
//! revision, dirty state, undo/redo history, caret, selection, viewport,
//! scroll, clipboard, document/path identity, tabs, or modal editing mode;
//! while preserving printable `"["` query text entry, higher-priority modal and
//! Global Stop precedence, existing Enter/navigation/Ctrl+G/Ctrl+C controls,
//! and ordinary closed-owner `Ctrl+[` modal Insert-to-Normal routing.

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
    viewport: (u16, u16),
    scroll: (usize, usize),
    history: History,
    notification: Option<String>,
    palette_open: bool,
    save_as_destination: Option<String>,
    open_prompt: Option<String>,
    find_query: Option<String>,
    clipboard: Option<String>,
    tabs: (usize, usize, u64),
    modal_mode: Mode,
    modal_flags: (bool, bool, bool),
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
        viewport: app.viewport,
        scroll: (app.scroll_offset, app.view_offsets.hscroll),
        history: app.editor_state.document.history().clone(),
        notification: app.notification.clone(),
        palette_open: app.command_palette.is_open(),
        save_as_destination: app.save_as_destination.clone(),
        open_prompt: app.tabs.open_prompt.clone(),
        find_query: app.find_query.clone(),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        tabs: (app.tabs.active, app.tabs.parked.len(), app.tabs.generation),
        modal_mode: app.modal_editing.mode,
        modal_flags: (
            app.editor_state.save_as_modal.is_some(),
            app.intent_input_active,
            app.modal_editing.pending.is_some(),
        ),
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

fn send_key_via_loop_step_at(app: &mut EditorApp, key_name: &str, size: (u16, u16)) {
    let mut screen = Screen::default();
    let mut pending = Some(InputEvent::Key(key_name.to_owned()));
    loop_step(app, &mut screen, size, &mut |_: &Frame| Ok(()), &mut |_| {
        Ok(pending.take())
    })
    .expect("loop_step succeeds");
}

fn type_query(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        if ch == ' ' {
            app.handle_key("space");
        } else {
            app.handle_key(&ch.to_string());
        }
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

fn seed_dirty_unicode_state(app: &mut EditorApp) {
    let _ = app.render_frame(80, 24);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.cursor_row = 1;
    app.cursor_col = 0;
    type_query(app, "café e\u{301} 漢字 🚀 ");
    app.handle_key("!");
    app.apply_history(HistoryIntent::Undo);
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());
    assert_ne!(
        app.editor_state.document.revision(),
        app.editor_state.document.saved_revision()
    );
    app.cursor_row = 1;
    app.cursor_col = 3;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(2);
    app.scroll_offset = 1;
    app.clipboard
        .set_internal_buffer("preserved-palette-clipboard-253");
    app.notification = None;
}

#[derive(Clone, Copy, Debug)]
enum PaletteCase {
    EmptyQueryManyRows,
    SingleRowSaveAs,
    ManyRowsNonFirstSelectedSaveAs,
    UnicodeQueryBuffer,
    ZeroFilteredRows,
}

const ALL_CASES: [PaletteCase; 5] = [
    PaletteCase::SingleRowSaveAs,
    PaletteCase::ManyRowsNonFirstSelectedSaveAs,
    PaletteCase::EmptyQueryManyRows,
    PaletteCase::UnicodeQueryBuffer,
    PaletteCase::ZeroFilteredRows,
];

fn selected_id(app: &EditorApp) -> Option<&str> {
    app.command_palette
        .selected_command()
        .map(|cmd| cmd.id.as_str())
}

fn filtered_id(app: &EditorApp, idx: usize) -> Option<&str> {
    app.command_palette
        .filtered_commands()
        .get(idx)
        .map(|cmd| cmd.id.as_str())
}

fn configure_palette_case(app: &mut EditorApp, case: PaletteCase, viewport: (u16, u16)) {
    app.viewport = (80, 24);
    app.handle_key("ctrl+p");
    assert!(app.command_palette.is_open());

    match case {
        PaletteCase::EmptyQueryManyRows => {
            assert_eq!(app.command_palette.query(), "");
            assert!(app.command_palette.filtered_commands().len() > 1);
            assert_eq!(selected_id(app), filtered_id(app, 0));
        }
        PaletteCase::SingleRowSaveAs => {
            type_query(app, "File: Save As");
            assert_eq!(app.command_palette.filtered_commands().len(), 1);
            let selected = app
                .command_palette
                .selected_command()
                .expect("single filtered row must be selected");
            assert_eq!(selected.id, "file.save_as");
            assert!(selected.is_enabled);
        }
        PaletteCase::ManyRowsNonFirstSelectedSaveAs => {
            type_query(app, "save");
            assert!(app.command_palette.filtered_commands().len() > 1);
            app.handle_key("down");
            assert_eq!(selected_id(app), filtered_id(app, 1));
            let selected = app
                .command_palette
                .selected_command()
                .expect("non-first filtered row must be selected");
            assert_eq!(selected.id, "file.save_as");
            assert!(selected.is_enabled);
        }
        PaletteCase::UnicodeQueryBuffer => {
            type_query(app, "café e\u{301} 漢字 🚀");
            assert_eq!(app.command_palette.query(), "café e\u{301} 漢字 🚀");
        }
        PaletteCase::ZeroFilteredRows => {
            type_query(app, "zzzz-no-match");
            assert!(app.command_palette.filtered_commands().is_empty());
        }
    }

    app.viewport = viewport;
    if !palette_fits(viewport.0, viewport.1) {
        app.handle_key("enter");
        assert!(
            app.command_palette.is_open(),
            "Enter below palette_fits ({viewport:?}) must not close or execute"
        );
        assert!(
            app.save_as_destination.is_none(),
            "Enter below palette_fits ({viewport:?}) must not open Save As"
        );
        assert_eq!(
            app.notification.as_deref(),
            Some("Enlarge the terminal to use the palette (Esc closes)")
        );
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

    let (mut app, _dir) = create_test_app(initial);
    app.handle_key("ctrl+p");
    assert!(app.command_palette.is_open());
    type_query(&mut app, "save");
    assert_eq!(app.command_palette.query(), "save");
    let notice_before = app.notification.clone();

    for (kind, expected_query) in [
        (KeyEventKind::Press, "save["),
        (KeyEventKind::Repeat, "save[["),
    ] {
        let plain_bracket = decoded_key(KeyCode::Char('['), KeyModifiers::NONE, kind, "[");
        app.handle_key(&plain_bracket);
        assert!(
            app.command_palette.is_open(),
            "printable [ ({kind:?}) must not cancel Command Palette"
        );
        assert_eq!(
            app.command_palette.query(),
            expected_query,
            "printable [ ({kind:?}) must append to Command Palette query"
        );
        assert_eq!(app.notification, notice_before);
        assert!(app.save_as_destination.is_none());
    }
}

fn assert_existing_controls_and_closed_modal_route(initial: &str, ctrl_bracket_press: &str) {
    // 1. Existing Ctrl+G and Ctrl+C cancel aliases remain intact.
    for cancel_alias in ["ctrl+g", "ctrl+c"] {
        let (mut alias_app, _a_dir) = create_test_app(initial);
        alias_app.handle_key("ctrl+p");
        type_query(&mut alias_app, "save");
        alias_app.handle_key(cancel_alias);
        assert!(!alias_app.command_palette.is_open());
        assert!(alias_app.notification.is_none());
        assert!(alias_app.save_as_destination.is_none());
    }

    // 2. Existing navigation (Tab/Shift+Tab/Up/Down/PageDown/PageUp/Home/End/Ctrl+Home/Ctrl+End),
    //    query editing (Backspace, Ctrl+U), and Enter execution remain intact.
    let (mut nav_app, _n_dir) = create_test_app(initial);
    nav_app.handle_key("ctrl+p");
    let first_id = filtered_id(&nav_app, 0).expect("first command").to_owned();
    let second_id = filtered_id(&nav_app, 1).expect("second command").to_owned();
    let last_idx = nav_app.command_palette.filtered_commands().len() - 1;
    let last_id = filtered_id(&nav_app, last_idx)
        .expect("last command")
        .to_owned();
    assert_eq!(selected_id(&nav_app), Some(first_id.as_str()));
    nav_app.handle_key("tab");
    assert_eq!(selected_id(&nav_app), Some(second_id.as_str()));
    nav_app.handle_key("shift+tab");
    assert_eq!(selected_id(&nav_app), Some(first_id.as_str()));
    nav_app.handle_key("down");
    assert_eq!(selected_id(&nav_app), Some(second_id.as_str()));
    nav_app.handle_key("up");
    assert_eq!(selected_id(&nav_app), Some(first_id.as_str()));
    nav_app.handle_key("pagedown");
    let paged_id = selected_id(&nav_app).expect("paged command").to_owned();
    assert_ne!(paged_id, first_id);
    assert_ne!(paged_id, second_id);
    nav_app.handle_key("pageup");
    assert_eq!(selected_id(&nav_app), Some(first_id.as_str()));
    nav_app.handle_key("ctrl+end");
    assert_eq!(selected_id(&nav_app), Some(last_id.as_str()));
    nav_app.handle_key("ctrl+home");
    assert_eq!(selected_id(&nav_app), Some(first_id.as_str()));

    type_query(&mut nav_app, "save!");
    assert_eq!(nav_app.command_palette.query(), "save!");
    nav_app.handle_key("backspace");
    assert_eq!(nav_app.command_palette.query(), "save");
    nav_app.handle_key("ctrl+u");
    assert_eq!(nav_app.command_palette.query(), "");

    type_query(&mut nav_app, "File: Save As");
    assert_eq!(
        nav_app
            .command_palette
            .selected_command()
            .map(|c| c.id.as_str()),
        Some("file.save_as")
    );
    nav_app.handle_key("enter");
    assert!(!nav_app.command_palette.is_open());
    assert_eq!(nav_app.save_as_destination.as_deref(), Some(""));

    // 3. Closed-owner Ctrl+[ routes to modal Insert -> Normal after Command Palette closes.
    let (mut modal_app, _m_dir) = create_test_app(initial);
    enable_modal_insert(&mut modal_app);
    modal_app.open_command_palette();
    type_query(&mut modal_app, "save");
    assert!(modal_app.command_palette.is_open());
    assert_eq!(modal_app.modal_editing.mode, Mode::Insert);

    send_key_via_loop_step_at(&mut modal_app, ctrl_bracket_press, (80, 24));
    assert!(
        !modal_app.command_palette.is_open(),
        "first Ctrl+[ must close open Command Palette"
    );
    assert_eq!(
        modal_app.modal_editing.mode,
        Mode::Insert,
        "closing Command Palette must not flip underlying modal Insert mode"
    );

    send_key_via_loop_step_at(&mut modal_app, ctrl_bracket_press, (80, 24));
    assert_eq!(
        modal_app.modal_editing.mode,
        Mode::Normal,
        "second Ctrl+[ with Command Palette closed must transition modal Insert to Normal"
    );
}

fn assert_higher_priority_owners_and_global_stop(initial: &str, ctrl_bracket_press: &str) {
    // 1. Context menu (priority 0a) above open Command Palette cancels on Ctrl+[ before
    //    handle_command_palette_key and leaves the Command Palette open.
    let (mut layered_app, _l_dir) = create_test_app(initial);
    layered_app.handle_key("shift+f10");
    assert!(layered_app.context_menu.is_some());
    layered_app.open_command_palette();
    layered_app.command_palette.set_query("save");
    layered_app.handle_key(ctrl_bracket_press);
    assert!(
        layered_app.context_menu.is_none(),
        "higher-priority context menu must dismiss on Ctrl+["
    );
    assert!(
        layered_app.command_palette.is_open(),
        "Command Palette underneath context menu must remain open"
    );
    assert_eq!(layered_app.command_palette.query(), "save");
    layered_app.context_menu = None;

    // 2. DirtyExit::Prompt above open Command Palette shields the palette from Ctrl+[.
    layered_app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    layered_app.handle_key(ctrl_bracket_press);
    assert_eq!(layered_app.exit_phase, ExitPhase::Editing);
    assert!(
        layered_app.command_palette.is_open(),
        "Command Palette underneath DirtyExit::Prompt must remain open"
    );
    assert_eq!(layered_app.command_palette.query(), "save");
    layered_app.exit_phase = ExitPhase::Editing;

    // 3. Intent input above open Command Palette shields the palette from Ctrl+[.
    layered_app.intent_input_active = true;
    layered_app.intent_prompt_buffer = "rewrite".into();
    layered_app.handle_key(ctrl_bracket_press);
    assert!(
        layered_app.command_palette.is_open(),
        "Command Palette underneath intent prompt must remain open"
    );
    assert_eq!(layered_app.command_palette.query(), "save");

    // 4. Global Stop (ctrl+shift+esc) precedence remains intact when Command Palette is open.
    let (mut stop_app, _s_dir) = create_test_app(initial);
    stop_app.open_command_palette();
    type_query(&mut stop_app, "save");
    let ctrl_shift_esc = decoded_key(
        KeyCode::Esc,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        KeyEventKind::Press,
        "ctrl+shift+esc",
    );
    stop_app.handle_key(&ctrl_shift_esc);
    assert!(
        !stop_app.command_palette.is_open(),
        "Global Stop chord must close open Command Palette via global stop precedence"
    );
    assert!(stop_app.save_as_destination.is_none());
}

// mutant: crates/editxr-app/src/editor.rs::handle_command_palette_key (M1 removing "ctrl+[" from the cancel arm, M3 consuming "ctrl+[" while leaving command_palette open, or M5 omitting "ctrl+[" from the !palette_fits undersized-palette exemption fails prompt-closed, 1x1 viewport, and Esc-parity assertions).
// traceability: untraced - PBC-01 (#253) decoded Ctrl+[ (Press and Repeat) cancels the Command Palette identically to Esc across normal (80x24) and undersized (20x4 and 1x1) viewports below palette_fits and across empty, single-row, multi-row non-first, Unicode, and zero-row queries while Release decodes to None.
#[test]
fn pbc_01_alias_matches_escape() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('['),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None,
        "terminal decoder must ignore KeyEventKind::Release for Ctrl+["
    );

    assert!(palette_fits(80, 24), "80x24 must satisfy palette_fits");
    assert!(!palette_fits(20, 4), "20x4 must be below palette_fits");
    assert!(
        !palette_fits(1, 1),
        "1x1 undersized viewport must be below palette_fits"
    );

    let initial = "Alpha café line\nBeta 漢字 line\n";
    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");

    for viewport in [(80u16, 24u16), (1u16, 1u16), (20u16, 4u16)] {
        for case in ALL_CASES {
            for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
                let ctrl_bracket =
                    decoded_key(KeyCode::Char('['), KeyModifiers::CONTROL, kind, "ctrl+[");

                let (mut alias_app, _alias_dir) = create_test_app(initial);
                let (mut esc_app, _esc_dir) = create_test_app(initial);
                seed_dirty_unicode_state(&mut alias_app);
                seed_dirty_unicode_state(&mut esc_app);

                configure_palette_case(&mut alias_app, case, viewport);
                configure_palette_case(&mut esc_app, case, viewport);

                if viewport == (80, 24) {
                    send_key_via_loop_step_at(&mut alias_app, &ctrl_bracket, viewport);
                    send_key_via_loop_step_at(&mut esc_app, &esc_key, viewport);
                } else {
                    alias_app.handle_key(&ctrl_bracket);
                    esc_app.handle_key(&esc_key);
                }

                assert!(
                    !alias_app.command_palette.is_open(),
                    "Ctrl+[ ({kind:?}) must close Command Palette for {case:?} at viewport {viewport:?}"
                );
                assert!(
                    alias_app.notification.is_none(),
                    "Ctrl+[ ({kind:?}) must set notification = None for {case:?} at viewport {viewport:?}"
                );
                assert!(
                    alias_app.save_as_destination.is_none(),
                    "Ctrl+[ ({kind:?}) must not execute selected command for {case:?} at viewport {viewport:?}"
                );
                assert_eq!(
                    snapshot(&alias_app),
                    snapshot(&esc_app),
                    "Ctrl+[ ({kind:?}) post-cancel snapshot must match Esc for {case:?} at viewport {viewport:?}"
                );
            }
        }
    }
}

// mutant: crates/editxr-app/src/editor.rs::handle_command_palette_key (M2 routing "ctrl+[" to execute_selected_palette_command/Enter or M4 cancelling on printable "[" fails no-command, state-preservation, and printable "[" query-entry assertions).
// traceability: untraced - PBC-02 PBC-03 (#253) cancelling the Command Palette via Ctrl+[ preserves canonical bytes, revision, saved revision, dirty state, undo/redo history, caret, selection, viewport, scroll, clipboard, disk/path identity, tabs, and modal mode without executing the selected command, while preserving printable "[", Enter/navigation/Ctrl+G/Ctrl+C controls, higher-priority modal and Global Stop precedence, and closed-owner modal Insert-to-Normal routing.
#[test]
fn pbc_02_owner_controls_and_state() {
    let initial = "Alpha café line\nBeta 漢字 line\n";
    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");
    assert_printable_bracket_behavior(initial);

    for viewport in [(80u16, 24u16), (1u16, 1u16)] {
        for case in ALL_CASES {
            for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
                let ctrl_bracket =
                    decoded_key(KeyCode::Char('['), KeyModifiers::CONTROL, kind, "ctrl+[");
                let (mut app, dir) = create_test_app(initial);
                let (mut esc_twin, _esc_dir) = create_test_app(initial);
                let disk_before =
                    std::fs::read(app.session.resolved_path()).expect("read initial session file");

                seed_dirty_unicode_state(&mut app);
                seed_dirty_unicode_state(&mut esc_twin);
                let side_note = dir.path().join("untouched.txt");
                std::fs::write(&side_note, b"keep-disk-bytes\n").expect("write side note");

                let id_before = identity_snapshot(&app);
                configure_palette_case(&mut app, case, viewport);
                configure_palette_case(&mut esc_twin, case, viewport);
                let before_cancel = snapshot(&app);
                assert!(before_cancel.palette_open && before_cancel.dirty);
                assert!(before_cancel.history.can_undo() && before_cancel.history.can_redo());

                app.handle_key(&ctrl_bracket);
                esc_twin.handle_key(&esc_key);

                let after = snapshot(&app);
                assert!(!after.palette_open, "{case:?} ({kind:?}) at {viewport:?}");
                assert!(
                    after.save_as_destination.is_none() && !after.modal_flags.0,
                    "{case:?} ({kind:?}) at {viewport:?} must never execute file.save_as"
                );
                assert!(
                    after.notification.is_none(),
                    "{case:?} ({kind:?}) at {viewport:?} must clear notification"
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
                assert_eq!(
                    after.viewport, before_cancel.viewport,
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
    }

    let ctrl_bracket_press = decoded_key(
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+[",
    );
    assert_existing_controls_and_closed_modal_route(initial, &ctrl_bracket_press);
    assert_higher_priority_owners_and_global_stop(initial, &ctrl_bracket_press);
}
