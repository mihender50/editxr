//! R1122-661-OSB-01..02: While the LSP Document Outline overlay owns input,
//! decoded `Space` (`"space"`) invokes its existing `PageDown` selection action
//! and decoded lowercase `b` (`"b"`) invokes its existing `PageUp` action
//! (including page size `LSP_PICKER_PAGE_ROWS` and boundary clamping), while
//! `Release` yields `None`, uppercase `B` remains swallowed without movement,
//! no symbol jump or document/history/clipboard/caret/selection mutation occurs
//! during paging, and closed-outline or higher-owner (`CommandPalette`,
//! `DirtyExit`, tiny-viewport) routing and existing `j`/`k`, `Enter`, edge keys,
//! and reserved `Ctrl+S`/`Ctrl+Q`/`Ctrl+P` forwarding remain unchanged.
#![allow(clippy::too_many_lines, clippy::similar_names)]

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command_palette::PaletteContext;
use editxr_document::BufferRevision;
use editxr_terminal::decode_event;

use super::lsp_client::{
    LspSymbolEntry, LspSymbolsOverlay, LspSymbolsResult, LSP_PICKER_PAGE_ROWS,
};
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

fn decoded_space(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::Char(' '), KeyModifiers::NONE, kind);
    assert_eq!(key, "space");
    key
}

fn decoded_b(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::Char('b'), KeyModifiers::NONE, kind);
    assert_eq!(key, "b");
    key
}

fn decoded_page_down(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::PageDown, KeyModifiers::NONE, kind);
    assert_eq!(key, "page-down");
    key
}

fn decoded_page_up(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::PageUp, KeyModifiers::NONE, kind);
    assert_eq!(key, "page-up");
    key
}

fn decoded_enter() -> String {
    let key = decode_key_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Press);
    assert_eq!(key, "enter");
    key
}

fn sample_doc_120_lines_with_unicode() -> String {
    let mut lines: Vec<String> = (0..120)
        .map(|idx| {
            if idx == 40 {
                "fn café_🚀(alpha: i32) {}".to_owned()
            } else {
                format!("line {:03} alpha beta gamma", idx + 1)
            }
        })
        .collect();
    lines.push(String::new());
    lines.join("\n")
}

fn counted_symbol_overlay(
    revision: BufferRevision,
    count: usize,
    truncated: bool,
) -> LspSymbolsOverlay {
    // At index 8 ("sym_08"), point to line 40 ("fn café_🚀(alpha: i32) {}"), where
    // prefix "fn café_🚀(" is 11 UTF-16 code units and 14 UTF-8 bytes.
    LspSymbolsOverlay::new(LspSymbolsResult {
        revision,
        symbols: (0..count)
            .map(|idx| {
                if idx == 8 {
                    LspSymbolEntry {
                        name: "café_🚀_sym_08".to_owned(),
                        kind: "fn",
                        depth: 1,
                        line: 40,
                        character: 11,
                    }
                } else {
                    LspSymbolEntry {
                        name: format!("sym_{idx:02}"),
                        kind: if idx % 2 == 0 { "fn" } else { "struct" },
                        depth: idx % 3,
                        line: u32::try_from((idx + 1).min(115)).expect("bounded fixture"),
                        character: 3,
                    }
                }
            })
            .collect(),
        truncated,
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
        .set_internal_buffer("seeded-outline-page-clipboard");
}

// mutant: crates/editxr-app/src/editor.rs::try_lsp_symbols_key (M-SPACE: omitting "space" from the "page-down" arm or M-B: mapping "b" to move_page(true) instead of move_page(false) diverges from PageDown/PageUp selection and fails this test).
// traceability: untraced - OSB-01 (#661) while the LSP outline owns input, decoded Space invokes its existing PageDown selection action and lowercase b its existing PageUp action, including page size LSP_PICKER_PAGE_ROWS and boundary clamping.
#[test]
fn osb_01_real_keys_match_existing_page_actions() {
    assert_eq!(LSP_PICKER_PAGE_ROWS, 8);
    for code in [KeyCode::Char(' '), KeyCode::Char('b')] {
        let release = Event::Key(KeyEvent::new_with_kind(
            code,
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        assert!(
            decode_event(&release).is_none(),
            "KeyEventKind::Release for {code:?} must decode to None"
        );
    }

    let doc = sample_doc_120_lines_with_unicode();

    // 1. Gherkin Scenario: outline longer than two existing selection pages (21 symbols > 2 * 8 = 16,
    //    with truncated = true to verify the non-selectable truncation footer is never selected).
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let (mut alias_app, _dir_a) = create_test_app(&doc);
        let (mut page_app, _dir_p) = create_test_app(&doc);
        seed_rich_editor_state(&mut alias_app);
        seed_rich_editor_state(&mut page_app);

        let rev_a = alias_app.editor_state.document.revision();
        let rev_p = page_app.editor_state.document.revision();
        alias_app.lsp_symbols_overlay = Some(counted_symbol_overlay(rev_a, 21, true));
        page_app.lsp_symbols_overlay = Some(counted_symbol_overlay(rev_p, 21, true));
        alias_app.notification = Some("LSP: outline ready".to_owned());
        page_app.notification = Some("LSP: outline ready".to_owned());

        let space_key = decoded_space(kind);
        let b_key = decoded_b(kind);
        let pgdn_key = decoded_page_down(kind);
        let pgup_key = decoded_page_up(kind);

        let before_alias = snapshot_state(&alias_app);

        // Sequence across > 2 pages (0 -> 8 -> 16 -> 20 clamped -> 20 clamped -> 12 -> 4 -> 0 clamped -> 0 clamped -> 8):
        let steps = [
            (&space_key, &pgdn_key, 8usize),
            (&space_key, &pgdn_key, 16usize),
            (&space_key, &pgdn_key, 20usize),
            (&space_key, &pgdn_key, 20usize),
            (&b_key, &pgup_key, 12usize),
            (&b_key, &pgup_key, 4usize),
            (&b_key, &pgup_key, 0usize),
            (&b_key, &pgup_key, 0usize),
            (&space_key, &pgdn_key, 8usize),
        ];

        for (alias_k, page_k, expected_idx) in steps {
            alias_app.handle_key(alias_k);
            page_app.handle_key(page_k);

            let alias_ov = alias_app
                .lsp_symbols_overlay
                .as_ref()
                .expect("outline remains open during Space/b paging");
            let page_ov = page_app
                .lsp_symbols_overlay
                .as_ref()
                .expect("outline remains open during PageDown/PageUp paging");

            assert_eq!(
                alias_ov.selected(),
                expected_idx,
                "Space/b ({kind:?}) selected index must equal {expected_idx}"
            );
            assert_eq!(
                alias_ov.selected(),
                page_ov.selected(),
                "Space/b ({kind:?}) selected index must match PageDown/PageUp twin"
            );
            assert_eq!(
                alias_ov.selected_symbol(),
                page_ov.selected_symbol(),
                "Space/b ({kind:?}) selected symbol identity must match PageDown/PageUp twin"
            );
            assert_eq!(
                alias_ov.render_lines(),
                page_ov.render_lines(),
                "Space/b ({kind:?}) rendered outline lines must match PageDown/PageUp twin"
            );
            assert_eq!(
                snapshot_state(&alias_app),
                before_alias,
                "Space/b ({kind:?}) paging must not jump caret or mutate document, revision, history, selection, or clipboard"
            );
        }
    }

    // 2. Boundary symbol counts: empty (0), single (1), exact page (8), page + 1 (9), and two pages + 1 (17).
    for count in [
        0usize,
        1,
        LSP_PICKER_PAGE_ROWS,
        LSP_PICKER_PAGE_ROWS + 1,
        LSP_PICKER_PAGE_ROWS * 2 + 1,
    ] {
        let (mut alias_app, _dir_a) = create_test_app(&doc);
        let (mut page_app, _dir_p) = create_test_app(&doc);
        seed_rich_editor_state(&mut alias_app);
        seed_rich_editor_state(&mut page_app);

        let rev_a = alias_app.editor_state.document.revision();
        let rev_p = page_app.editor_state.document.revision();
        alias_app.lsp_symbols_overlay = Some(counted_symbol_overlay(rev_a, count, false));
        page_app.lsp_symbols_overlay = Some(counted_symbol_overlay(rev_p, count, false));

        let space_key = decoded_space(KeyEventKind::Press);
        let b_key = decoded_b(KeyEventKind::Press);
        let pgdn_key = decoded_page_down(KeyEventKind::Press);
        let pgup_key = decoded_page_up(KeyEventKind::Press);

        for _ in 0..4 {
            alias_app.handle_key(&space_key);
            page_app.handle_key(&pgdn_key);
            let alias_ov = alias_app.lsp_symbols_overlay.as_ref().unwrap();
            let page_ov = page_app.lsp_symbols_overlay.as_ref().unwrap();
            assert_eq!(
                alias_ov.selected(),
                page_ov.selected(),
                "Space must match PageDown for count={count}"
            );
            assert_eq!(
                alias_ov.selected_symbol(),
                page_ov.selected_symbol(),
                "Space selected_symbol must match PageDown for count={count}"
            );
        }
        assert_eq!(
            alias_app.lsp_symbols_overlay.as_ref().unwrap().selected(),
            count.saturating_sub(1),
            "Space must clamp to last symbol for count={count}"
        );

        for _ in 0..4 {
            alias_app.handle_key(&b_key);
            page_app.handle_key(&pgup_key);
            let alias_ov = alias_app.lsp_symbols_overlay.as_ref().unwrap();
            let page_ov = page_app.lsp_symbols_overlay.as_ref().unwrap();
            assert_eq!(
                alias_ov.selected(),
                page_ov.selected(),
                "b must match PageUp for count={count}"
            );
            assert_eq!(
                alias_ov.selected_symbol(),
                page_ov.selected_symbol(),
                "b selected_symbol must match PageUp for count={count}"
            );
        }
        assert_eq!(
            alias_app.lsp_symbols_overlay.as_ref().unwrap().selected(),
            0,
            "b must clamp to 0 for count={count}"
        );
    }
}

// mutant: crates/editxr-app/src/editor.rs::try_lsp_symbols_key (M-JUMP: jumping to the selected symbol during Space/b paging mutates caret/selection before Enter and fails this test).
// traceability: untraced - OSB-02 (#661) when the outline is closed or a higher owner is active, Space/b keep ordinary routing; aliases neither jump to a symbol nor change bytes, revision, caret, history, or clipboard, while existing j/k, Enter, edge keys, and reserved forwarding remain unchanged.
#[test]
fn osb_02_ownership_and_reserved_controls() {
    let doc = sample_doc_120_lines_with_unicode();
    assert_eq!("fn café_🚀(".encode_utf16().count(), 11);
    assert_eq!("fn café_🚀(".len(), 14);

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
        .set_internal_buffer("seeded-outline-page-clipboard");
    app.notification = Some("LSP: outline active".to_owned());

    let rev = app.editor_state.document.revision();
    app.lsp_symbols_overlay = Some(counted_symbol_overlay(rev, 21, true));
    let open_initial = snapshot_state(&app);

    let space_key = decoded_space(KeyEventKind::Press);
    let b_key = decoded_b(KeyEventKind::Press);

    // 1. Paging with Space (0 -> 8 -> 16) and b (16 -> 8) never jumps the caret or mutates
    //    document bytes, revision, saved revision, dirty flag, selection, clipboard, scroll, or History.
    app.handle_key(&space_key);
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 8);
    assert_eq!(
        snapshot_state(&app),
        open_initial,
        "Space page-down must not jump caret or alter document/history/clipboard state"
    );

    app.handle_key(&space_key);
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 16);
    assert_eq!(snapshot_state(&app), open_initial);

    app.handle_key(&b_key);
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 8);
    assert_eq!(
        snapshot_state(&app),
        open_initial,
        "b page-up must not jump caret or alter document/history/clipboard state"
    );

    // Uppercase B (SHIFT) is swallowed without moving the outline highlight or editing.
    let upper_b = decode_key_kind(KeyCode::Char('B'), KeyModifiers::SHIFT, KeyEventKind::Press);
    assert_eq!(upper_b, "B");
    app.handle_key(&upper_b);
    assert_eq!(
        app.lsp_symbols_overlay.as_ref().unwrap().selected(),
        8,
        "uppercase B must not page the outline"
    );
    assert_eq!(snapshot_state(&app), open_initial);

    // 2. Existing j/k, Up/Down, Home/Ctrl+Home, End/Ctrl+End, PageUp/PageDown, and Enter jump work alongside Space/b.
    app.handle_key("j");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 9);
    app.handle_key("k");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 8);
    app.handle_key("ctrl+end");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 20);
    app.handle_key("ctrl+home");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 0);
    app.handle_key(&space_key);
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 8);

    // Enter on index 8 ("café_🚀_sym_08" at line 40, UTF-16 col 11 -> UTF-8 col 14) closes outline and jumps once.
    let enter_key = decoded_enter();
    app.handle_key(&enter_key);
    assert!(app.lsp_symbols_overlay.is_none());
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (40, 14),
        "Enter after Space/b paging must jump to checked UTF-16->UTF-8 symbol offset (40, 14)"
    );
    assert_eq!(app.document_bytes(), open_initial.bytes);
    assert_eq!(
        app.editor_state.document.revision().get(),
        open_initial.revision
    );
    assert_eq!(
        app.clipboard.internal_buffer(),
        open_initial.clipboard.as_deref()
    );
    assert_eq!(app.editor_state.document.history(), &open_initial.history);

    // Real redo and undo replay remain intact after outline paging.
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

    // 3. Higher-priority owner: CommandPalette open over the outline shields it from Space and b.
    let rev_now = app.editor_state.document.revision();
    app.lsp_symbols_overlay = Some(counted_symbol_overlay(rev_now, 21, false));
    app.handle_key(&space_key);
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 8);

    app.command_palette.open(PaletteContext::default());
    assert!(!app.lsp_symbols_owns_input());
    assert!(!app.try_lsp_symbols_key(&space_key));
    assert!(!app.try_lsp_symbols_key(&b_key));
    app.handle_key(&b_key);
    app.handle_key(&space_key);
    assert_eq!(
        app.command_palette.query(),
        "b ",
        "CommandPalette must receive typed 'b' and ' ' when open over the outline"
    );
    assert_eq!(
        app.lsp_symbols_overlay.as_ref().unwrap().selected(),
        8,
        "covered outline selection must stay at index 8 while CommandPalette owns input"
    );
    app.handle_key("esc");
    assert!(!app.command_palette.is_open());
    assert!(app.lsp_symbols_owns_input());

    // 4. Higher-priority owner: DirtyExit prompt shields the open outline from Space and b.
    app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    assert!(!app.lsp_symbols_owns_input());
    assert!(!app.try_lsp_symbols_key(&space_key));
    assert!(!app.try_lsp_symbols_key(&b_key));
    app.handle_key(&space_key);
    app.handle_key(&b_key);
    assert_eq!(
        app.lsp_symbols_overlay.as_ref().unwrap().selected(),
        8,
        "DirtyExit modal must shield the underlying outline selection from Space and b"
    );
    app.handle_key("esc");
    assert_eq!(app.exit_phase, ExitPhase::Editing);
    assert!(app.lsp_symbols_owns_input());

    // 5. Tiny/undrawable terminal viewport shields the outline from Space and b.
    let _ = app.render_frame(10, 2);
    assert!(!app.lsp_symbols_owns_input());
    assert!(!app.try_lsp_symbols_key(&space_key));
    assert!(!app.try_lsp_symbols_key(&b_key));
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 8);
    let _ = app.render_frame(80, 24);
    assert!(app.lsp_symbols_owns_input());

    // 6. Reserved Ctrl+P and Ctrl+Q dismiss the outline and forward once; Esc/Ctrl+G/Ctrl+C cancel.
    app.handle_key("ctrl+p");
    assert!(app.lsp_symbols_overlay.is_none());
    assert!(app.command_palette.is_open());
    app.handle_key("esc");
    assert!(!app.command_palette.is_open());

    app.lsp_symbols_overlay = Some(counted_symbol_overlay(rev_now, 21, false));
    app.handle_key("ctrl+q");
    assert!(app.lsp_symbols_overlay.is_none());
    assert_eq!(app.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));
    app.handle_key("esc");
    assert_eq!(app.exit_phase, ExitPhase::Editing);

    // 7. Closed outline in ordinary editing mode: b and Space insert "b " into the document.
    let (mut text_app, _dir_text) = create_test_app("alpha\nbeta\n");
    let _ = text_app.render_frame(80, 24);
    if !text_app.raw_view {
        text_app.handle_key("ctrl+r");
    }
    assert!(text_app.lsp_symbols_overlay.is_none());
    assert!(!text_app.try_lsp_symbols_key(&b_key));
    assert!(!text_app.try_lsp_symbols_key(&space_key));
    text_app.handle_key(&b_key);
    text_app.handle_key(&space_key);
    assert_eq!(
        String::from_utf8_lossy(&text_app.document_bytes()),
        "b alpha\nbeta\n",
        "closed-outline b and Space must insert 'b ' in default editing mode"
    );
    assert_eq!((text_app.cursor_row, text_app.cursor_col), (0, 2));
}
