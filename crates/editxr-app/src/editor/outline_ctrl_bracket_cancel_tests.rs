//! `OBC-01..03` (`r1143-661-outline-picker-ctrl-bracket-cancel`): decoded `Ctrl+[`
//! (`Press` and `Repeat`) dismisses the topmost drawable LSP Document Outline picker
//! identically to `Esc`, `Ctrl+G`, and `Ctrl+C`.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command_palette::PaletteContext;
use editxr_document::BufferRevision;
use editxr_terminal::decode_event;

use super::lsp_client::{LspSymbolEntry, LspSymbolsOverlay, LspSymbolsResult};
use super::modal_editing::Mode;
use super::tests::create_test_app;
use super::{loop_step, DirtyExit, EditorApp, ExitPhase, Frame, InputEvent, Screen};

fn decode_key_kind(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    let Some(InputEvent::Key(name)) = decode_event(&event) else {
        panic!(
            "expected decode_event to produce InputEvent::Key for {code:?} {modifiers:?} {kind:?}"
        );
    };
    name
}

fn decoded_ctrl_bracket(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::Char('['), KeyModifiers::CONTROL, kind);
    assert_eq!(key, "ctrl+[");
    key
}

fn decoded_esc(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::Esc, KeyModifiers::NONE, kind);
    assert_eq!(key, "esc");
    key
}

fn decoded_ctrl_g(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::Char('g'), KeyModifiers::CONTROL, kind);
    assert_eq!(key, "ctrl+g");
    key
}

fn decoded_ctrl_c(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::Char('c'), KeyModifiers::CONTROL, kind);
    assert_eq!(key, "ctrl+c");
    key
}

fn decoded_left_bracket(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::Char('['), KeyModifiers::NONE, kind);
    assert_eq!(key, "[");
    key
}

fn send_via_loop_step(app: &mut EditorApp, kind: KeyEventKind) {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        kind,
    ));
    let decoded = decode_event(&event).expect("Ctrl+[ Press/Repeat decodes");
    let mut screen = Screen::default();
    let mut pending = Some(decoded);
    loop_step(
        app,
        &mut screen,
        (80, 24),
        &mut |_: &Frame| Ok(()),
        &mut |_| Ok(pending.take()),
    )
    .expect("loop_step succeeds");
}

fn sample_unicode_doc_35_lines() -> String {
    let mut out = (1..=35)
        .map(|n| format!("line {n:02} café 🦀 漢字 alpha beta gamma"))
        .collect::<Vec<_>>()
        .join("\n");
    out.push('\n');
    out
}

fn three_symbol_overlay(revision: BufferRevision, truncated: bool) -> LspSymbolsOverlay {
    LspSymbolsOverlay::new(LspSymbolsResult {
        revision,
        symbols: vec![
            LspSymbolEntry {
                name: "first_sym".to_owned(),
                kind: "fn",
                depth: 0,
                line: 9,
                character: 2,
            },
            LspSymbolEntry {
                name: "second_sym".to_owned(),
                kind: "fn",
                depth: 1,
                line: 19,
                character: 4,
            },
            LspSymbolEntry {
                name: "third_sym".to_owned(),
                kind: "struct",
                depth: 0,
                line: 29,
                character: 1,
            },
        ],
        truncated,
    })
}

fn counted_symbol_overlay(
    revision: BufferRevision,
    count: usize,
    truncated: bool,
) -> LspSymbolsOverlay {
    LspSymbolsOverlay::new(LspSymbolsResult {
        revision,
        symbols: (0..count)
            .map(|idx| LspSymbolEntry {
                name: format!("sym_{idx}"),
                kind: "fn",
                depth: 0,
                line: u32::try_from((idx + 1) * 5).expect("bounded fixture"),
                character: 3,
            })
            .collect(),
        truncated,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AppStateSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    is_clean: bool,
    canonical_path: Option<std::path::PathBuf>,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    clipboard: Option<String>,
    scroll_offset: usize,
    overlay_scroll: usize,
    history: editxr_document::History,
    notification: Option<String>,
    modal_mode: Mode,
    lsp_flags: (bool, bool, bool, bool),
}

fn snapshot_state(app: &EditorApp) -> AppStateSnapshot {
    AppStateSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        saved_revision: app.editor_state.document.saved_revision().get(),
        is_clean: app.editor_state.document.is_clean(),
        canonical_path: app
            .editor_state
            .path_key
            .as_ref()
            .map(|pk| pk.canonical_path.clone()),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        scroll_offset: app.scroll_offset,
        overlay_scroll: app.view_offsets.overlay_scroll,
        history: app.editor_state.document.history().clone(),
        notification: app.notification.clone(),
        modal_mode: app.modal_editing.mode,
        lsp_flags: (
            app.lsp_symbols_overlay.is_some(),
            app.lsp_definition_overlay.is_some(),
            app.lsp_client.has_pending_symbols(),
            app.lsp_client.has_pending_definition(),
        ),
    }
}

fn snapshot_without_path(app: &EditorApp) -> AppStateSnapshot {
    let mut snap = snapshot_state(app);
    snap.canonical_path = None;
    snap
}

fn seed_rich_editor_state(app: &mut EditorApp) {
    let _ = app.render_frame(80, 24);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());
    assert!(!app.editor_state.document.is_clean());
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.scroll_offset = 1;
    app.clipboard
        .set_internal_buffer("seeded-outline-clipboard");
}

fn enable_modal_insert(app: &mut EditorApp) {
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    app.handle_key("enter");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    app.handle_key("i");
    assert_eq!(app.modal_editing.mode, Mode::Insert);
}

fn assert_retained_outline_controls(app: &mut EditorApp) {
    let rev = app.editor_state.document.revision();
    app.lsp_symbols_overlay = Some(three_symbol_overlay(rev, false));
    app.handle_key("j");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
    app.handle_key("ctrl+end");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 2);
    app.handle_key("ctrl+home");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 0);
    app.handle_key("down");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
    app.handle_key("enter");
    assert!(app.lsp_symbols_overlay.is_none());
    assert_eq!((app.cursor_row, app.cursor_col), (19, 4));
    assert_eq!(app.selection_range(), None);

    // Stale revision on Enter refuses to jump and sets the stale notice.
    let stale_rev = app.editor_state.document.revision();
    app.handle_key("i");
    app.handle_key("!");
    assert_ne!(app.editor_state.document.revision(), stale_rev);
    app.lsp_symbols_overlay = Some(three_symbol_overlay(stale_rev, false));
    app.handle_key("enter");
    assert!(app.lsp_symbols_overlay.is_none());
    assert_eq!(
        app.notification.as_deref(),
        Some("LSP outline stale: document changed")
    );
    assert_eq!((app.cursor_row, app.cursor_col), (19, 5));

    let rev = app.editor_state.document.revision();
    // Existing Esc, Ctrl+G, Ctrl+C cancellation aliases still dismiss.
    for key in ["esc", "ctrl+g", "ctrl+c"] {
        app.lsp_symbols_overlay = Some(three_symbol_overlay(rev, false));
        app.notification = Some("LSP: outline ready".to_owned());
        app.handle_key(key);
        assert!(app.lsp_symbols_overlay.is_none());
        assert_eq!(app.notification, None);
    }

    // Reserved Ctrl+P, Ctrl+S, Ctrl+Q dismiss the outline and forward once.
    app.lsp_symbols_overlay = Some(three_symbol_overlay(rev, false));
    app.handle_key("ctrl+p");
    assert!(app.lsp_symbols_overlay.is_none());
    assert!(app.command_palette.is_open());
    app.handle_key("esc");
    assert!(!app.command_palette.is_open());

    app.lsp_symbols_overlay = Some(three_symbol_overlay(rev, false));
    app.handle_key("ctrl+s");
    assert!(app.lsp_symbols_overlay.is_none());

    app.handle_key("!");
    app.lsp_symbols_overlay = Some(three_symbol_overlay(
        app.editor_state.document.revision(),
        false,
    ));
    app.handle_key("ctrl+q");
    assert!(app.lsp_symbols_overlay.is_none());
    assert_eq!(app.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));
}

fn assert_outline_boundary_counts(doc: &str) {
    for (count, truncated, kind) in [
        (0usize, false, KeyEventKind::Press),
        (1, false, KeyEventKind::Repeat),
        (5, false, KeyEventKind::Press),
        (3, true, KeyEventKind::Repeat),
    ] {
        let (mut bracket_app, _dir_b) = create_test_app(doc);
        let (mut esc_app, _dir_e) = create_test_app(doc);
        for app in [&mut bracket_app, &mut esc_app] {
            seed_rich_editor_state(app);
            let rev = app.editor_state.document.revision();
            app.lsp_symbols_overlay = Some(counted_symbol_overlay(rev, count, truncated));
            app.notification = Some("LSP: outline boundary".to_owned());
            if truncated {
                for _ in 0..6 {
                    app.handle_key("down");
                }
                assert_eq!(
                    app.lsp_symbols_overlay.as_ref().unwrap().selected(),
                    count - 1,
                    "truncation footer must remain non-selectable"
                );
            }
        }

        send_via_loop_step(&mut bracket_app, kind);
        esc_app.handle_key(&decoded_esc(kind));

        assert!(
            bracket_app.lsp_symbols_overlay.is_none(),
            "Ctrl+[ must dismiss outline for count={count} truncated={truncated}"
        );
        assert_eq!(bracket_app.notification, None);
        assert_eq!(
            snapshot_without_path(&bracket_app),
            snapshot_without_path(&esc_app)
        );
    }
}

// mutant: M1 omit "ctrl+[" from EditorApp::try_lsp_symbols_key cancel arm in crates/editxr-app/src/editor.rs
// traceability: untraced - OBC-01 (#661) decoded Ctrl+[ (Press and Repeat) dismisses the topmost drawable LSP Document Outline overlay identically to Esc, Ctrl+G, and Ctrl+C across empty, singleton, multi-entry, non-first selection, and truncated-footer states while Release decodes to None.
#[test]
fn obc_01_alias_matches_cancel() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('['),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None,
        "terminal Release for Ctrl+[ must decode to None"
    );

    let doc = sample_unicode_doc_35_lines();

    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let (mut bracket_app, _dir_b) = create_test_app(&doc);
        let (mut esc_app, _dir_e) = create_test_app(&doc);
        let (mut abort_app, _dir_g) = create_test_app(&doc);
        let (mut copy_app, _dir_c) = create_test_app(&doc);
        for app in [
            &mut bracket_app,
            &mut esc_app,
            &mut abort_app,
            &mut copy_app,
        ] {
            seed_rich_editor_state(app);
            let rev = app.editor_state.document.revision();
            app.lsp_symbols_overlay = Some(three_symbol_overlay(rev, false));
            app.notification = Some("LSP: outline ready".to_owned());
            app.handle_key("down");
            assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
            assert!(app.lsp_symbols_owns_input());
        }

        let path_before = bracket_app
            .editor_state
            .path_key
            .as_ref()
            .map(|pk| pk.canonical_path.clone());
        bracket_app.handle_key(&decoded_ctrl_bracket(kind));
        esc_app.handle_key(&decoded_esc(kind));
        abort_app.handle_key(&decoded_ctrl_g(kind));
        copy_app.handle_key(&decoded_ctrl_c(kind));

        assert!(
            bracket_app.lsp_symbols_overlay.is_none(),
            "Ctrl+[ ({kind:?}) must dismiss lsp_symbols_overlay"
        );
        assert_eq!(bracket_app.notification, None);
        assert_eq!((bracket_app.cursor_row, bracket_app.cursor_col), (1, 2));
        assert_eq!(snapshot_state(&bracket_app).canonical_path, path_before);

        let snap_bracket = snapshot_without_path(&bracket_app);
        assert_eq!(snap_bracket, snapshot_without_path(&esc_app));
        assert_eq!(snap_bracket, snapshot_without_path(&abort_app));
        assert_eq!(snap_bracket, snapshot_without_path(&copy_app));
    }

    assert_outline_boundary_counts(&doc);
}

// mutant: M2 jump via self.jump_to_lsp_symbol(line, character) on "ctrl+[" in EditorApp::try_lsp_symbols_key in crates/editxr-app/src/editor.rs
// traceability: untraced - OBC-02 (#661) dismissing the outline overlay on Ctrl+[ preserves canonical bytes, buffer/saved revision, dirty flag, full undo/redo history, caret, selection, scroll, clipboard, modal mode, and unrelated LSP state without target selection or jump.
#[test]
fn obc_02_state_and_no_action() {
    let doc = sample_unicode_doc_35_lines();
    let (mut app, _dir) = create_test_app(&doc);
    let _ = app.render_frame(80, 24);
    enable_modal_insert(&mut app);
    app.handle_key("!");
    app.handle_key("?");
    let bytes_after_two_edits = app.document_bytes();
    app.handle_key("ctrl+z");
    let rev_after_one_undo = app.editor_state.document.revision().get();
    let bytes_after_one_undo = app.document_bytes();

    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.scroll_offset = 1;
    app.clipboard
        .set_internal_buffer("seeded-outline-clipboard");
    app.notification = None;

    let before = snapshot_state(&app);
    assert_eq!(before.caret, (1, 2));
    assert_eq!(before.selection, (Some(0), Some(1)));
    assert_eq!(before.modal_mode, Mode::Insert);
    assert!(app.selection_range().is_some());
    assert!(!before.is_clean);
    assert!(before.history.can_undo() && before.history.can_redo());

    for (kind, truncated) in [(KeyEventKind::Press, false), (KeyEventKind::Repeat, true)] {
        let rev = app.editor_state.document.revision();
        app.lsp_symbols_overlay = Some(three_symbol_overlay(rev, truncated));
        app.notification = Some("LSP: outline ready".to_owned());
        app.handle_key("down");
        assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);

        let ctrl_bracket = decoded_ctrl_bracket(kind);
        app.handle_key(&ctrl_bracket);

        assert!(
            app.lsp_symbols_overlay.is_none(),
            "Ctrl+[ ({kind:?}) must close the outline overlay"
        );
        assert_eq!(
            (app.cursor_row, app.cursor_col),
            (1, 2),
            "Ctrl+[ ({kind:?}) must never jump caret to highlighted symbol at (19, 4)"
        );
        assert_eq!(
            app.modal_editing.mode,
            Mode::Insert,
            "Ctrl+[ outline dismissal must not flip underlying Mode::Insert to Mode::Normal"
        );
        assert_eq!(
            app.clipboard.internal_buffer(),
            Some("seeded-outline-clipboard"),
            "Ctrl+[ ({kind:?}) outline dismissal must not touch clipboard"
        );
        assert_eq!(
            snapshot_state(&app),
            before,
            "Ctrl+[ ({kind:?}) dismissal must preserve full document, caret, selection, scroll, history, modal, and LSP state"
        );
    }

    // Undo/redo history replay remains intact after dismissal.
    app.handle_key("ctrl+y");
    assert_eq!(
        app.editor_state.document.revision().get(),
        rev_after_one_undo + 1
    );
    assert_eq!(app.document_bytes(), bytes_after_two_edits);
    app.handle_key("ctrl+z");
    assert_eq!(
        app.editor_state.document.revision().get(),
        rev_after_one_undo + 2
    );
    assert_eq!(app.document_bytes(), bytes_after_one_undo);
}

// mutant: M3 handle "ctrl+[" before the self.lsp_symbols_owns_input() guard in EditorApp::try_lsp_symbols_key in crates/editxr-app/src/editor.rs
// traceability: untraced - OBC-03 (#661) printable "[" stays swallowed while the outline owns input, non-owning (hidden/undersized/shielded/closed) outline preserves false-return/forwarding including Intent-prompt shielding and modal Insert-to-Normal routing, and existing navigation, Enter, cancel, and reserved Ctrl+S/Q/P controls retain their guards.
#[test]
fn obc_03_controls_and_routing() {
    let doc = sample_unicode_doc_35_lines();
    let (mut app, _dir) = create_test_app(&doc);
    seed_rich_editor_state(&mut app);
    enable_modal_insert(&mut app);

    let rev = app.editor_state.document.revision();
    app.lsp_symbols_overlay = Some(three_symbol_overlay(rev, true));
    app.notification = Some("LSP: outline active".to_owned());
    app.handle_key("down");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
    let open_before = snapshot_state(&app);

    // 1. Printable "[" (Press and Repeat) is swallowed while the read-only outline owns input.
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let left_bracket = decoded_left_bracket(kind);
        app.handle_key(&left_bracket);
        assert!(
            app.lsp_symbols_overlay.is_some(),
            "printable '[' ({kind:?}) must not dismiss the outline picker"
        );
        assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
        assert_eq!(snapshot_state(&app), open_before);
    }

    let ctrl_bracket = decoded_ctrl_bracket(KeyEventKind::Press);

    // 2. Higher-priority owner: CommandPalette shields the covered outline on Ctrl+[.
    app.command_palette.open(PaletteContext::default());
    assert!(!app.lsp_symbols_owns_input());
    assert!(
        !app.try_lsp_symbols_key(&ctrl_bracket),
        "covered outline picker must not claim Ctrl+[ while CommandPalette is open"
    );
    app.handle_key(&ctrl_bracket);
    assert!(
        app.lsp_symbols_overlay.is_some(),
        "covered outline picker must remain open while CommandPalette owns input"
    );
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
    app.command_palette.close();

    // 3. Higher-priority owner: Intent owner cancellation shields the covered outline and Mode::Insert for that event on Ctrl+[.
    app.intent_input_active = true;
    assert!(!app.lsp_symbols_owns_input());
    assert!(
        !app.try_lsp_symbols_key(&ctrl_bracket),
        "covered outline picker must not claim Ctrl+[ while Intent prompt owns input"
    );
    app.handle_key(&ctrl_bracket);
    assert!(!app.intent_input_active);
    assert_eq!(app.modal_editing.mode, Mode::Insert);
    assert!(app.lsp_symbols_overlay.is_some());
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
    app.intent_input_active = false;

    // 4. Higher-priority owner: Find prompt shields the covered outline on Ctrl+[.
    app.find_query = Some("alpha".to_owned());
    assert!(!app.lsp_symbols_owns_input());
    assert!(!app.try_lsp_symbols_key(&ctrl_bracket));
    app.handle_key(&ctrl_bracket);
    assert!(app.lsp_symbols_overlay.is_some());
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
    app.find_query = None;

    // 5. Undrawable/undersized viewport (1, 1) does not allow try_lsp_symbols_key to claim Ctrl+[.
    app.viewport = (1, 1);
    assert!(!app.lsp_symbols_owns_input());
    assert!(
        !app.try_lsp_symbols_key(&ctrl_bracket),
        "undersized outline picker must return false on Ctrl+["
    );
    assert!(app.lsp_symbols_overlay.is_some());
    app.viewport = (80, 24);
    assert!(app.lsp_symbols_owns_input());

    // 6. Now topmost and drawable: Ctrl+[ dismisses the outline while keeping Mode::Insert.
    app.handle_key(&ctrl_bracket);
    assert!(app.lsp_symbols_overlay.is_none());
    assert_eq!(app.notification, None);
    assert_eq!(app.modal_editing.mode, Mode::Insert);

    // 7. Closed outline picker: try_lsp_symbols_key returns false, and full-route Ctrl+[ transitions Mode::Insert -> Mode::Normal.
    let closed_before = snapshot_state(&app);
    assert!(!app.try_lsp_symbols_key(&ctrl_bracket));
    assert_eq!(snapshot_state(&app), closed_before);

    app.handle_key(&ctrl_bracket);
    assert_eq!(
        app.modal_editing.mode,
        Mode::Normal,
        "closed outline must forward Ctrl+[ to modal editing Insert -> Normal"
    );

    assert_retained_outline_controls(&mut app);
}
