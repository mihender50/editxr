//! R1077-253-OLCH-01..03: Document outline picker `Ctrl+Home` and `Ctrl+End` select the
//! first and last symbol entries identically to `Home` and `End` across single-symbol and
//! multi-symbol Unicode outlines while keeping the picker open, preserving document/caret/
//! selection/history state, and preserving closed-outline buffer-edge movement and higher-
//! priority Command Palette shielding.
#![allow(clippy::too_many_lines)]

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

fn decoded_ctrl_home(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::Home, KeyModifiers::CONTROL, kind);
    assert_eq!(key, "ctrl+home");
    key
}

fn decoded_ctrl_end(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::End, KeyModifiers::CONTROL, kind);
    assert_eq!(key, "ctrl+end");
    key
}

fn decoded_home(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::Home, KeyModifiers::NONE, kind);
    assert_eq!(key, "home");
    key
}

fn decoded_end(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::End, KeyModifiers::NONE, kind);
    assert_eq!(key, "end");
    key
}

fn decoded_down(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::Down, KeyModifiers::NONE, kind);
    assert_eq!(key, "down");
    key
}

fn decoded_enter() -> String {
    let key = decode_key_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Press);
    assert_eq!(key, "enter");
    key
}

fn sample_doc_35_lines_with_unicode() -> String {
    let mut lines: Vec<String> = (0..35)
        .map(|idx| match idx {
            4 => "fn α_初(x: i32) {}".to_owned(),
            19 => "fn café_🚀(alpha: i32) {}".to_owned(),
            29 => "struct ω_終 { field: u32 }".to_owned(),
            _ => format!("line {:02} alpha beta gamma", idx + 1),
        })
        .collect();
    lines.push(String::new());
    lines.join("\n")
}

fn three_unicode_symbol_overlay(revision: BufferRevision, truncated: bool) -> LspSymbolsOverlay {
    // Line 4: "fn α_初(x: i32) {}" -> prefix "fn α_初(" is 7 UTF-16 code units and 10 UTF-8 bytes.
    // Line 19: "fn café_🚀(alpha: i32) {}" -> prefix "fn café_🚀(" is 11 UTF-16 code units and 14 UTF-8 bytes.
    // Line 29: "struct ω_終 { field: u32 }" -> prefix "struct ω_終 " is 11 UTF-16 code units and 14 UTF-8 bytes.
    LspSymbolsOverlay::new(LspSymbolsResult {
        revision,
        symbols: vec![
            LspSymbolEntry {
                name: "α_初".to_owned(),
                kind: "fn",
                depth: 0,
                line: 4,
                character: 7,
            },
            LspSymbolEntry {
                name: "café_🚀".to_owned(),
                kind: "fn",
                depth: 1,
                line: 19,
                character: 11,
            },
            LspSymbolEntry {
                name: "ω_終".to_owned(),
                kind: "struct",
                depth: 0,
                line: 29,
                character: 11,
            },
        ],
        truncated,
    })
}

fn counted_unicode_symbol_overlay(
    revision: BufferRevision,
    count: usize,
    truncated: bool,
) -> LspSymbolsOverlay {
    LspSymbolsOverlay::new(LspSymbolsResult {
        revision,
        symbols: (0..count)
            .map(|idx| LspSymbolEntry {
                name: format!("sym_{idx}_λ🚀"),
                kind: if idx % 2 == 0 { "fn" } else { "struct" },
                depth: idx % 3,
                line: u32::try_from((idx + 1).min(30)).expect("bounded fixture"),
                character: 3,
            })
            .collect(),
        truncated,
    })
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, PartialEq, Eq)]
struct AppStateSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    is_clean: bool,
    canonical_path: Option<std::path::PathBuf>,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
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
}

// mutant: crates/editxr-app/src/editor.rs::try_lsp_symbols_key (M1: omitting "ctrl+home" or "ctrl+end" or M2: swapping "ctrl+home" and "ctrl+end" causes selected index and visible window mismatch against Home/End controls and fails this test).
// traceability: untraced - R1077-253-OLCH-01 (#253) while the LSP Document Outline picker owns input, decoded Ctrl+Home calls select_first() identically to Home and decoded Ctrl+End calls select_last() identically to End across single-symbol and multi-symbol Unicode outlines.
#[test]
fn r1077_253_olch_01_ctrl_home_and_ctrl_end_select_edge_symbols_like_home_and_end() {
    for (code, modifiers) in [
        (KeyCode::Home, KeyModifiers::NONE),
        (KeyCode::End, KeyModifiers::NONE),
        (KeyCode::Home, KeyModifiers::CONTROL),
        (KeyCode::End, KeyModifiers::CONTROL),
    ] {
        let release = Event::Key(KeyEvent::new_with_kind(
            code,
            modifiers,
            KeyEventKind::Release,
        ));
        assert!(
            decode_event(&release).is_none(),
            "KeyEventKind::Release for {code:?} {modifiers:?} must be ignored by decode_event"
        );
    }

    let doc = sample_doc_35_lines_with_unicode();

    // 1. Gherkin Scenario 1: Multi-symbol Unicode outlines (3-symbol truncated and 18-symbol
    //    multi-page in an 80x12 viewport so the visible dialog window scrolls) starting from
    //    a middle highlight, comparing decoded Ctrl+Home/Ctrl+End against Home/End across Press and Repeat.
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        for (count, mid_steps, viewport) in [
            (3usize, 1usize, (80u16, 24u16)),
            (18usize, 9usize, (80u16, 12u16)),
        ] {
            let (mut ctrl_app, _dir_ctrl) = create_test_app(&doc);
            let (mut plain_app, _dir_plain) = create_test_app(&doc);
            seed_rich_editor_state(&mut ctrl_app);
            seed_rich_editor_state(&mut plain_app);
            let _ = ctrl_app.render_frame(viewport.0, viewport.1);
            let _ = plain_app.render_frame(viewport.0, viewport.1);

            let rev_ctrl = ctrl_app.editor_state.document.revision();
            let rev_plain = plain_app.editor_state.document.revision();
            if count == 3 {
                ctrl_app.lsp_symbols_overlay = Some(three_unicode_symbol_overlay(rev_ctrl, true));
                plain_app.lsp_symbols_overlay = Some(three_unicode_symbol_overlay(rev_plain, true));
            } else {
                ctrl_app.lsp_symbols_overlay =
                    Some(counted_unicode_symbol_overlay(rev_ctrl, count, true));
                plain_app.lsp_symbols_overlay =
                    Some(counted_unicode_symbol_overlay(rev_plain, count, true));
            }
            ctrl_app.notification = Some("LSP: outline ready".to_owned());
            plain_app.notification = Some("LSP: outline ready".to_owned());

            let down_key = decoded_down(kind);
            let ctrl_home_key = decoded_ctrl_home(kind);
            let ctrl_end_key = decoded_ctrl_end(kind);
            let home_key = decoded_home(kind);
            let end_key = decoded_end(kind);

            for _ in 0..mid_steps {
                ctrl_app.handle_key(&down_key);
                plain_app.handle_key(&down_key);
            }
            assert_eq!(
                ctrl_app.lsp_symbols_overlay.as_ref().unwrap().selected(),
                mid_steps
            );
            assert_eq!(
                plain_app.lsp_symbols_overlay.as_ref().unwrap().selected(),
                mid_steps
            );
            let before_ctrl = snapshot_state(&ctrl_app);
            let last_idx = count - 1;

            // Jump to last from middle, repeat at last, jump to first, repeat at first, jump to last again.
            let steps = [
                (&ctrl_end_key, &end_key, last_idx),
                (&ctrl_end_key, &end_key, last_idx),
                (&ctrl_home_key, &home_key, 0usize),
                (&ctrl_home_key, &home_key, 0usize),
                (&ctrl_end_key, &end_key, last_idx),
                (&ctrl_home_key, &home_key, 0usize),
            ];

            for (ctrl_k, plain_k, expected_idx) in steps {
                ctrl_app.handle_key(ctrl_k);
                plain_app.handle_key(plain_k);

                let ctrl_ov = ctrl_app
                    .lsp_symbols_overlay
                    .as_ref()
                    .expect("outline picker must stay open");
                let plain_ov = plain_app
                    .lsp_symbols_overlay
                    .as_ref()
                    .expect("outline picker must stay open");
                assert_eq!(
                    ctrl_ov.selected(),
                    expected_idx,
                    "{ctrl_k} ({kind:?}, count={count}) must select {expected_idx}"
                );
                assert_eq!(
                    ctrl_ov.selected(),
                    plain_ov.selected(),
                    "{ctrl_k} ({kind:?}, count={count}) selected index must match {plain_k}"
                );
                assert_eq!(
                    ctrl_ov.render_lines(),
                    plain_ov.render_lines(),
                    "{ctrl_k} ({kind:?}, count={count}) dialog lines must match {plain_k}"
                );
                let ctrl_frame = ctrl_app.render_frame(viewport.0, viewport.1);
                let plain_frame = plain_app.render_frame(viewport.0, viewport.1);
                assert_eq!(
                    ctrl_frame, plain_frame,
                    "{ctrl_k} ({kind:?}, count={count}) rendered visible window must match {plain_k}"
                );
                assert_eq!(
                    snapshot_state(&ctrl_app),
                    before_ctrl,
                    "{ctrl_k} ({kind:?}, count={count}) must preserve document, caret, selection, and history"
                );
            }
        }
    }

    // 2. Single-symbol (1) and empty (0) outline boundary cases.
    for count in [1usize, 0usize] {
        let (mut ctrl_app, _dir_ctrl) = create_test_app(&doc);
        let (mut plain_app, _dir_plain) = create_test_app(&doc);
        seed_rich_editor_state(&mut ctrl_app);
        seed_rich_editor_state(&mut plain_app);

        let rev_ctrl = ctrl_app.editor_state.document.revision();
        let rev_plain = plain_app.editor_state.document.revision();
        ctrl_app.lsp_symbols_overlay = Some(counted_unicode_symbol_overlay(rev_ctrl, count, false));
        plain_app.lsp_symbols_overlay =
            Some(counted_unicode_symbol_overlay(rev_plain, count, false));
        let before_ctrl = snapshot_state(&ctrl_app);

        let ctrl_home_key = decoded_ctrl_home(KeyEventKind::Press);
        let ctrl_end_key = decoded_ctrl_end(KeyEventKind::Press);
        let home_key = decoded_home(KeyEventKind::Press);
        let end_key = decoded_end(KeyEventKind::Press);

        for (ck, pk) in [(&ctrl_end_key, &end_key), (&ctrl_home_key, &home_key)] {
            ctrl_app.handle_key(ck);
            plain_app.handle_key(pk);
            assert_eq!(
                ctrl_app.lsp_symbols_overlay.as_ref().unwrap().selected(),
                0,
                "count={count} must stay clamped at 0 on {ck}"
            );
            assert_eq!(
                ctrl_app.lsp_symbols_overlay.as_ref().unwrap().selected(),
                plain_app.lsp_symbols_overlay.as_ref().unwrap().selected(),
            );
            assert_eq!(
                ctrl_app
                    .lsp_symbols_overlay
                    .as_ref()
                    .unwrap()
                    .render_lines(),
                plain_app
                    .lsp_symbols_overlay
                    .as_ref()
                    .unwrap()
                    .render_lines(),
            );
            assert_eq!(snapshot_state(&ctrl_app), before_ctrl);
        }
    }
}

// mutant: crates/editxr-app/src/editor.rs::try_lsp_symbols_key (M3: jumping the document caret or mutating state on "ctrl+end"/"ctrl+home", or M1/M2 omitting/swapping edge selection, causes snapshot or Enter-jump assertions to fail).
// traceability: untraced - R1077-253-OLCH-02 (#253) moving to the first or last outline symbol via Ctrl+Home/Ctrl+End keeps the picker open and never jumps the document caret or mutates document bytes, revision, dirty state, selection, history or notification, while subsequent Enter jumps to the selected edge symbol.
#[test]
fn r1077_253_olch_02_edge_selection_keeps_picker_open_and_preserves_editor_state_and_enter_jump() {
    // Non-vacuous History inequality control.
    let (mut hist_a, _da) = create_test_app("alpha\n");
    let (mut hist_b, _db) = create_test_app("alpha\n");
    for key in ["x", "!", "ctrl+z"] {
        hist_a.handle_key(key);
    }
    for key in ["x", "?", "ctrl+z"] {
        hist_b.handle_key(key);
    }
    assert_ne!(snapshot_state(&hist_a), snapshot_state(&hist_b));

    let doc = sample_doc_35_lines_with_unicode();
    assert_eq!("fn α_初(".encode_utf16().count(), 7);
    assert_eq!("fn α_初(".len(), 10);
    assert_eq!("struct ω_終 ".encode_utf16().count(), 11);
    assert_eq!("struct ω_終 ".len(), 14);

    let (mut first_app, _dir_first) = create_test_app(&doc);
    let (mut last_app, _dir_last) = create_test_app(&doc);
    seed_rich_editor_state(&mut first_app);
    seed_rich_editor_state(&mut last_app);

    let rev_first = first_app.editor_state.document.revision();
    let rev_last = last_app.editor_state.document.revision();
    first_app.lsp_symbols_overlay = Some(three_unicode_symbol_overlay(rev_first, false));
    last_app.lsp_symbols_overlay = Some(three_unicode_symbol_overlay(rev_last, false));
    first_app.notification = Some("LSP: outline active".to_owned());
    last_app.notification = Some("LSP: outline active".to_owned());

    let down_key = decoded_down(KeyEventKind::Press);
    let ctrl_home_key = decoded_ctrl_home(KeyEventKind::Press);
    let ctrl_end_key = decoded_ctrl_end(KeyEventKind::Press);
    let enter_key = decoded_enter();

    // Move both to middle (index 1).
    first_app.handle_key(&down_key);
    last_app.handle_key(&down_key);
    let first_before = snapshot_state(&first_app);
    let last_before = snapshot_state(&last_app);

    // Select last then first on first_app; select first then last on last_app.
    first_app.handle_key(&ctrl_end_key);
    assert_eq!(
        first_app.lsp_symbols_overlay.as_ref().unwrap().selected(),
        2
    );
    assert_eq!(snapshot_state(&first_app), first_before);
    first_app.handle_key(&ctrl_home_key);
    assert_eq!(
        first_app.lsp_symbols_overlay.as_ref().unwrap().selected(),
        0
    );
    assert_eq!(snapshot_state(&first_app), first_before);

    last_app.handle_key(&ctrl_home_key);
    assert_eq!(last_app.lsp_symbols_overlay.as_ref().unwrap().selected(), 0);
    assert_eq!(snapshot_state(&last_app), last_before);
    last_app.handle_key(&ctrl_end_key);
    assert_eq!(last_app.lsp_symbols_overlay.as_ref().unwrap().selected(), 2);
    assert_eq!(snapshot_state(&last_app), last_before);

    // Confirm Enter jumps to the Ctrl+Home-selected first symbol (line 4, UTF-8 col 10)
    // and Ctrl+End-selected last symbol (line 29, UTF-8 col 14) without mutating document bytes or history.
    first_app.handle_key(&enter_key);
    last_app.handle_key(&enter_key);

    assert!(first_app.lsp_symbols_overlay.is_none());
    assert_eq!((first_app.cursor_row, first_app.cursor_col), (4, 10));
    assert_eq!(first_app.selection_range(), None);
    assert_eq!(first_app.document_bytes(), first_before.bytes);
    assert_eq!(
        first_app.editor_state.document.history(),
        &first_before.history
    );

    assert!(last_app.lsp_symbols_overlay.is_none());
    assert_eq!((last_app.cursor_row, last_app.cursor_col), (29, 14));
    assert_eq!(last_app.selection_range(), None);
    assert_eq!(last_app.document_bytes(), last_before.bytes);
    assert_eq!(
        last_app.editor_state.document.history(),
        &last_before.history
    );
}

// mutant: crates/editxr-app/src/editor.rs::try_lsp_symbols_key (consuming "ctrl+home" or "ctrl+end" when lsp_symbols_overlay is closed or covered by Command Palette fails this test).
// traceability: untraced - R1077-253-OLCH-03 (#253) closed-outline Ctrl+Home/Ctrl+End retain ordinary document buffer-start/buffer-end caret movement, and higher-priority Command Palette shields an open outline picker.
#[test]
fn r1077_253_olch_03_closed_outline_buffer_edges_and_higher_priority_command_palette_shield() {
    let ctrl_home_key = decoded_ctrl_home(KeyEventKind::Press);
    let ctrl_end_key = decoded_ctrl_end(KeyEventKind::Press);
    let down_key = decoded_down(KeyEventKind::Press);

    // 1. Closed outline: ordinary document buffer-start / buffer-end movement.
    let (mut closed_app, _dir_closed) = create_test_app("alpha\nbeta\ngamma");
    let _ = closed_app.render_frame(80, 24);
    if !closed_app.raw_view {
        closed_app.handle_key("ctrl+r");
    }
    closed_app.cursor_row = 1;
    closed_app.cursor_col = 2;
    closed_app.selection_anchor_row = Some(0);
    closed_app.selection_anchor_col = Some(1);
    assert!(closed_app.lsp_symbols_overlay.is_none());
    assert!(!closed_app.try_lsp_symbols_key(&ctrl_home_key));
    assert!(!closed_app.try_lsp_symbols_key(&ctrl_end_key));
    let closed_bytes = closed_app.document_bytes();
    let closed_rev = closed_app.editor_state.document.revision();

    closed_app.handle_key(&ctrl_end_key);
    assert_eq!(
        (closed_app.cursor_row, closed_app.cursor_col),
        (2, 5),
        "closed-outline Ctrl+End must move caret to buffer end (2, 5)"
    );
    assert_eq!(closed_app.selection_range(), None);

    closed_app.selection_anchor_row = Some(1);
    closed_app.selection_anchor_col = Some(1);
    closed_app.handle_key(&ctrl_home_key);
    assert_eq!(
        (closed_app.cursor_row, closed_app.cursor_col),
        (0, 0),
        "closed-outline Ctrl+Home must move caret to buffer start (0, 0)"
    );
    assert_eq!(closed_app.selection_range(), None);
    assert_eq!(closed_app.document_bytes(), closed_bytes);
    assert_eq!(closed_app.editor_state.document.revision(), closed_rev);

    // 2. Higher-priority owner: Command Palette open above an open outline picker shields the outline.
    let doc = sample_doc_35_lines_with_unicode();
    let (mut app, _dir) = create_test_app(&doc);
    seed_rich_editor_state(&mut app);
    let rev = app.editor_state.document.revision();
    app.lsp_symbols_overlay = Some(three_unicode_symbol_overlay(rev, false));
    app.handle_key(&down_key);
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);

    app.command_palette.open(PaletteContext::default());
    app.command_palette.set_query("save");
    assert!(!app.lsp_symbols_owns_input());
    assert!(!app.try_lsp_symbols_key(&ctrl_home_key));
    assert!(!app.try_lsp_symbols_key(&ctrl_end_key));
    let shielded_before = snapshot_state(&app);

    app.handle_key(&ctrl_end_key);
    app.handle_key(&ctrl_home_key);
    assert!(app.command_palette.is_open());
    assert_eq!(
        app.lsp_symbols_overlay.as_ref().unwrap().selected(),
        1,
        "Command Palette must shield the covered outline picker from Ctrl+Home and Ctrl+End"
    );
    assert_eq!(snapshot_state(&app), shielded_before);

    app.handle_key("esc");
    assert!(!app.command_palette.is_open());
    assert!(app.lsp_symbols_owns_input());

    // 3. Undrawable small viewport: outline picker does not own input.
    let _ = app.render_frame(10, 2);
    assert!(!app.lsp_symbols_owns_input());
    assert!(!app.try_lsp_symbols_key(&ctrl_home_key));
    assert!(!app.try_lsp_symbols_key(&ctrl_end_key));
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
    let _ = app.render_frame(80, 24);
    assert!(app.lsp_symbols_owns_input());

    // 4. Existing outline keys (j/k, PageDown/PageUp, Ctrl+P/Ctrl+G/Ctrl+Q) remain intact.
    app.handle_key("j");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 2);
    app.handle_key("k");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
    app.handle_key("page-down");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 2);
    app.handle_key("page-up");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 0);

    app.handle_key("ctrl+p");
    assert!(app.lsp_symbols_overlay.is_none());
    assert!(app.command_palette.is_open());
    app.handle_key("ctrl+g");
    assert!(!app.command_palette.is_open());

    app.lsp_symbols_overlay = Some(three_unicode_symbol_overlay(rev, false));
    app.handle_key("ctrl+g");
    assert!(app.lsp_symbols_overlay.is_none());

    app.lsp_symbols_overlay = Some(three_unicode_symbol_overlay(rev, false));
    app.handle_key("ctrl+q");
    assert!(app.lsp_symbols_overlay.is_none());
    assert_eq!(app.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));
    app.handle_key("esc");
    assert_eq!(app.exit_phase, ExitPhase::Editing);
}
