//! R1084-661-OCC-01..03: Decoded Ctrl+C (Press and Repeat) dismisses the open
//! LSP Document Outline overlay like Esc/Ctrl+G without jumping to the
//! highlighted symbol or mutating document, clipboard, selection, scroll, or
//! undo/redo history, while Release yields `None`, printable `"c"` leaves the
//! overlay and notification intact, higher-priority owners (`CommandPalette`,
//! `Find`) shield the open outline overlay, and closed-overlay Ctrl+C copies
//! the active editor selection into the clipboard.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command_palette::PaletteContext;
use editxr_document::BufferRevision;
use editxr_terminal::decode_event;

use super::lsp_client::{LspSymbolEntry, LspSymbolsOverlay, LspSymbolsResult};
use super::tests::create_test_app;
use super::{DirtyExit, EditorApp, ExitPhase, InputEvent};

fn decode_key_kind(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    let Some(InputEvent::Key(name)) = decode_event(&event) else {
        panic!(
            "expected decode_event to produce InputEvent::Key for {code:?} {modifiers:?} {kind:?}"
        );
    };
    name
}

fn decoded_ctrl_c(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::Char('c'), KeyModifiers::CONTROL, kind);
    assert_eq!(key, "ctrl+c");
    key
}

fn decoded_ctrl_g(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::Char('g'), KeyModifiers::CONTROL, kind);
    assert_eq!(key, "ctrl+g");
    key
}

fn decoded_esc(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::Esc, KeyModifiers::NONE, kind);
    assert_eq!(key, "esc");
    key
}

fn decoded_c(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::Char('c'), KeyModifiers::NONE, kind);
    assert_eq!(key, "c");
    key
}

fn sample_unicode_doc_35_lines() -> String {
    let mut out = (1..=35)
        .map(|n| format!("line {n:02} café 🦀 alpha beta gamma"))
        .collect::<Vec<_>>()
        .join("\n");
    out.push('\n');
    out
}

fn three_symbol_overlay(revision: BufferRevision) -> LspSymbolsOverlay {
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
        truncated: false,
    })
}

fn counted_symbol_overlay(revision: BufferRevision, count: usize) -> LspSymbolsOverlay {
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
        truncated: false,
    })
}

#[allow(clippy::struct_excessive_bools)]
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
    outline_open: bool,
    definition_open: bool,
    pending_symbols: bool,
    pending_definition: bool,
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
        outline_open: app.lsp_symbols_overlay.is_some(),
        definition_open: app.lsp_definition_overlay.is_some(),
        pending_symbols: app.lsp_client.has_pending_symbols(),
        pending_definition: app.lsp_client.has_pending_definition(),
    }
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

// mutant: M1 omit "ctrl+c" from EditorApp::try_lsp_symbols_key dismiss arm in crates/editxr-app/src/editor.rs; M2 jump via self.jump_to_lsp_symbol(line, character) on "ctrl+c"
// traceability: untraced - R1084-661-OCC-01 (#661) decoded Ctrl+C (Press and Repeat) dismisses the open LSP outline overlay identically to Esc/Ctrl+G, clearing lsp_symbols_overlay and notification without jumping to the highlighted symbol, while Release yields None.
#[test]
fn r1084_661_occ_01_ctrl_c_press_and_repeat_dismiss_outline_like_esc_and_ctrl_g() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None,
        "terminal Release for Ctrl+C must decode to None"
    );

    let doc = sample_unicode_doc_35_lines();

    // 1. Gherkin Scenario 1: dirty Unicode document, active selection, seeded clipboard, and open
    //    lsp_symbols_overlay on a non-first symbol (index 1, line 19, character 4), across Press and Repeat.
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let (mut cancel_app, _dir_c) = create_test_app(&doc);
        let (mut esc_app, _dir_e) = create_test_app(&doc);
        let (mut abort_app, _dir_g) = create_test_app(&doc);
        seed_rich_editor_state(&mut cancel_app);
        seed_rich_editor_state(&mut esc_app);
        seed_rich_editor_state(&mut abort_app);

        for app in [&mut cancel_app, &mut esc_app, &mut abort_app] {
            let rev = app.editor_state.document.revision();
            app.lsp_symbols_overlay = Some(three_symbol_overlay(rev));
            app.notification = Some("LSP: outline ready".to_owned());
            app.handle_key("down");
            assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
            assert!(app.lsp_symbols_owns_input());
        }

        let ctrl_c_path_before = cancel_app
            .editor_state
            .path_key
            .as_ref()
            .map(|pk| pk.canonical_path.clone());
        let ctrl_c = decoded_ctrl_c(kind);
        let esc = decoded_esc(kind);
        let ctrl_g = decoded_ctrl_g(kind);

        cancel_app.handle_key(&ctrl_c);
        esc_app.handle_key(&esc);
        abort_app.handle_key(&ctrl_g);

        assert!(
            cancel_app.lsp_symbols_overlay.is_none(),
            "Ctrl+C ({kind:?}) must dismiss lsp_symbols_overlay"
        );
        assert_eq!(
            cancel_app.notification, None,
            "Ctrl+C ({kind:?}) must clear notification like Esc/Ctrl+G"
        );
        assert_eq!(
            (cancel_app.cursor_row, cancel_app.cursor_col),
            (1, 2),
            "Ctrl+C ({kind:?}) must not jump caret to highlighted symbol at (19, 4)"
        );

        let mut snap_c = snapshot_state(&cancel_app);
        let mut snap_e = snapshot_state(&esc_app);
        let mut snap_g = snapshot_state(&abort_app);
        assert_eq!(snap_c.canonical_path, ctrl_c_path_before);
        snap_c.canonical_path = None;
        snap_e.canonical_path = None;
        snap_g.canonical_path = None;
        assert_eq!(
            snap_c, snap_e,
            "Ctrl+C ({kind:?}) dismissal state must match Esc twin"
        );
        assert_eq!(
            snap_c, snap_g,
            "Ctrl+C ({kind:?}) dismissal state must match Ctrl+G twin"
        );
    }

    // 2. Empty symbol list (0) and singleton symbol list (1) dismiss identically to Esc on Ctrl+C.
    for count in [0usize, 1] {
        let (mut ctrl_c_app, _dir_c) = create_test_app(&doc);
        let (mut esc_app, _dir_e) = create_test_app(&doc);
        seed_rich_editor_state(&mut ctrl_c_app);
        seed_rich_editor_state(&mut esc_app);

        let rev_c = ctrl_c_app.editor_state.document.revision();
        let rev_e = esc_app.editor_state.document.revision();
        ctrl_c_app.lsp_symbols_overlay = Some(counted_symbol_overlay(rev_c, count));
        esc_app.lsp_symbols_overlay = Some(counted_symbol_overlay(rev_e, count));
        ctrl_c_app.notification = Some("LSP: outline boundary".to_owned());
        esc_app.notification = Some("LSP: outline boundary".to_owned());

        let ctrl_c = decoded_ctrl_c(KeyEventKind::Press);
        let esc = decoded_esc(KeyEventKind::Press);
        ctrl_c_app.handle_key(&ctrl_c);
        esc_app.handle_key(&esc);

        assert!(
            ctrl_c_app.lsp_symbols_overlay.is_none(),
            "Ctrl+C must close outline overlay for count={count}"
        );
        assert_eq!(ctrl_c_app.notification, None);
        let mut snap_c = snapshot_state(&ctrl_c_app);
        let mut snap_e = snapshot_state(&esc_app);
        snap_c.canonical_path = None;
        snap_e.canonical_path = None;
        assert_eq!(
            snap_c, snap_e,
            "boundary count={count} Ctrl+C state must match Esc"
        );
    }
}

// mutant: M1 omit "ctrl+c" from EditorApp::try_lsp_symbols_key dismiss arm in crates/editxr-app/src/editor.rs; M2 jump via self.jump_to_lsp_symbol(line, character) on "ctrl+c"
// traceability: untraced - R1084-661-OCC-02 (#661) dismissing the outline overlay on Ctrl+C leaves document bytes, revision, saved revision, dirty flag, caret, selection, clipboard (even with active selection), scroll, and full editxr_document::History unchanged.
#[test]
fn r1084_661_occ_02_ctrl_c_dismissal_preserves_document_clipboard_selection_scroll_and_history() {
    let doc = sample_unicode_doc_35_lines();
    let (mut app, _dir) = create_test_app(&doc);
    let _ = app.render_frame(80, 24);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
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
    assert!(app.selection_range().is_some());
    assert_eq!(
        before.clipboard.as_deref(),
        Some("seeded-outline-clipboard")
    );
    assert!(!before.is_clean);
    assert!(before.history.can_undo() && before.history.can_redo());

    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let rev = app.editor_state.document.revision();
        app.lsp_symbols_overlay = Some(three_symbol_overlay(rev));
        app.notification = Some("LSP: outline ready".to_owned());
        app.handle_key("down");
        assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);

        let ctrl_c = decoded_ctrl_c(kind);
        app.handle_key(&ctrl_c);

        assert!(
            app.lsp_symbols_overlay.is_none(),
            "Ctrl+C ({kind:?}) must close the outline overlay"
        );
        assert_eq!(
            (app.cursor_row, app.cursor_col),
            (1, 2),
            "Ctrl+C ({kind:?}) must never jump caret to highlighted symbol at (19, 4)"
        );
        assert_eq!(
            app.clipboard.internal_buffer(),
            Some("seeded-outline-clipboard"),
            "Ctrl+C ({kind:?}) outline dismissal must not copy active selection into clipboard"
        );
        assert_eq!(
            snapshot_state(&app),
            before,
            "Ctrl+C ({kind:?}) dismissal must preserve document bytes, revision, saved revision, dirty flag, caret, selection, clipboard, scroll, and full History"
        );
    }

    // Real redo and undo replay remain intact after Ctrl+C outline dismissal.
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

    // Preserved navigation, Enter jump, and reserved Ctrl+P / Ctrl+Q pass-through controls.
    let rev = app.editor_state.document.revision();
    app.lsp_symbols_overlay = Some(three_symbol_overlay(rev));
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

    app.lsp_symbols_overlay = Some(three_symbol_overlay(rev));
    app.handle_key("ctrl+p");
    assert!(app.lsp_symbols_overlay.is_none());
    assert!(app.command_palette.is_open());
    app.handle_key("esc");
    assert!(!app.command_palette.is_open());

    app.lsp_symbols_overlay = Some(three_symbol_overlay(rev));
    app.handle_key("ctrl+q");
    assert!(app.lsp_symbols_overlay.is_none());
    assert_eq!(app.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));
}

// mutant: M3 dismiss on printable "c" in EditorApp::try_lsp_symbols_key in crates/editxr-app/src/editor.rs; M1 omit "ctrl+c" from EditorApp::try_lsp_symbols_key dismiss arm
// traceability: untraced - R1084-661-OCC-03 (#661) printable "c" while the outline overlay is open leaves overlay and notification intact, higher-priority owners (CommandPalette, Find) shield the open outline overlay, and closed-overlay Ctrl+C copies the active selection into the clipboard.
#[test]
fn r1084_661_occ_03_printable_c_ignored_higher_priority_owners_shield_and_closed_ctrl_c_copies_selection(
) {
    let doc = sample_unicode_doc_35_lines();
    let (mut app, _dir) = create_test_app(&doc);
    seed_rich_editor_state(&mut app);

    let rev = app.editor_state.document.revision();
    app.lsp_symbols_overlay = Some(three_symbol_overlay(rev));
    app.notification = Some("LSP: outline active".to_owned());
    app.handle_key("down");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
    let open_before = snapshot_state(&app);

    // 1. Ordinary printable "c" (Press and Repeat) while the outline overlay owns input leaves
    //    the overlay, selection index, notification, and document/clipboard state intact.
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let c_key = decoded_c(kind);
        app.handle_key(&c_key);
        assert!(
            app.lsp_symbols_overlay.is_some(),
            "printable 'c' ({kind:?}) must not dismiss the outline overlay"
        );
        assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
        assert_eq!(
            app.notification.as_deref(),
            Some("LSP: outline active"),
            "printable 'c' ({kind:?}) must keep notification intact"
        );
        assert_eq!(snapshot_state(&app), open_before);
    }

    // 2. Higher-priority owner: CommandPalette open over the outline overlay shields it from Ctrl+C.
    app.command_palette.open(PaletteContext::default());
    assert!(!app.lsp_symbols_owns_input());
    let ctrl_c = decoded_ctrl_c(KeyEventKind::Press);
    assert!(
        !app.try_lsp_symbols_key(&ctrl_c),
        "covered outline overlay must not claim Ctrl+C while CommandPalette is open"
    );
    let c_key = decoded_c(KeyEventKind::Press);
    app.handle_key(&c_key);
    assert_eq!(
        app.command_palette.query(),
        "c",
        "CommandPalette must receive printable 'c' when open over outline"
    );
    app.handle_key(&ctrl_c);
    assert!(
        !app.command_palette.is_open(),
        "CommandPalette must close on the first Ctrl+C"
    );
    assert!(
        app.lsp_symbols_overlay.is_some(),
        "underlying outline overlay must remain open after CommandPalette consumes Ctrl+C"
    );
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);

    // 3. Higher-priority owner: Find open over the outline overlay shields it from Ctrl+C.
    let before_find_shield = snapshot_state(&app);
    for cancel_key in [ctrl_c.as_str(), "esc"] {
        app.find_query = Some("alpha".to_owned());
        app.find_notice = Some("1 of 2 matches".to_owned());
        assert!(!app.lsp_symbols_owns_input() && !app.try_lsp_symbols_key(&ctrl_c));
        app.handle_key(cancel_key);
        assert!(app.find_query.is_none() && app.find_notice.is_none());
        assert!(app.lsp_symbols_overlay.is_some() && app.lsp_symbols_owns_input());
        assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
        assert_eq!(snapshot_state(&app), before_find_shield);
    }

    // Now that the outline overlay is unshielded at the front, Ctrl+C dismisses it.
    app.notification = Some("LSP: outline active".to_owned());
    app.handle_key(&ctrl_c);
    assert!(
        app.lsp_symbols_overlay.is_none(),
        "unshielded outline overlay must dismiss on Ctrl+C"
    );
    assert_eq!(app.notification, None);

    // 4. Closed outline overlay with active text selection: Ctrl+C copies the selection into clipboard.
    let (mut copy_app, _copy_dir) = create_test_app("cobalt sky\nsecond line\n");
    let _ = copy_app.render_frame(80, 24);
    copy_app.clipboard.set_internal_buffer("before-copy");
    for _ in 0..6 {
        copy_app.handle_key("shift+right");
    }
    assert_eq!(copy_app.selection_range(), Some((0, 6)));
    assert!(copy_app.lsp_symbols_overlay.is_none());
    assert!(
        !copy_app.try_lsp_symbols_key(&ctrl_c),
        "closed outline overlay must return false on Ctrl+C"
    );

    copy_app.handle_key(&ctrl_c);
    assert!(copy_app.lsp_symbols_overlay.is_none());
    assert_eq!(
        copy_app.clipboard.internal_buffer(),
        Some("cobalt"),
        "closed-overlay Ctrl+C must copy the active selection into clipboard"
    );
}
