//! R1076-253-OLJK-01..03: Document outline picker lowercase `j` and `k` select adjacent
//! symbols identically to `Down` and `Up` without mutating document state, while `Enter`
//! validates revision/UTF-16 offsets and closed/covered pickers preserve ordinary routes.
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

fn decoded_j(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::Char('j'), KeyModifiers::NONE, kind);
    assert_eq!(key, "j");
    key
}

fn decoded_k(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::Char('k'), KeyModifiers::NONE, kind);
    assert_eq!(key, "k");
    key
}

fn decoded_down(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::Down, KeyModifiers::NONE, kind);
    assert_eq!(key, "down");
    key
}

fn decoded_up(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::Up, KeyModifiers::NONE, kind);
    assert_eq!(key, "up");
    key
}

fn decoded_enter() -> String {
    let key = decode_key_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Press);
    assert_eq!(key, "enter");
    key
}

fn sample_doc_35_lines_with_unicode() -> String {
    let mut lines: Vec<String> = (0..35)
        .map(|idx| {
            if idx == 19 {
                "fn café_🚀(alpha: i32) {}".to_owned()
            } else {
                format!("line {:02} alpha beta gamma", idx + 1)
            }
        })
        .collect();
    lines.push(String::new());
    lines.join("\n")
}

fn three_symbol_overlay(revision: BufferRevision, truncated: bool) -> LspSymbolsOverlay {
    // On line 19 ("fn café_🚀(alpha: i32) {}"), prefix "fn café_🚀(" is 11 UTF-16 code units
    // and 14 UTF-8 bytes.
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
                name: "café_🚀".to_owned(),
                kind: "fn",
                depth: 1,
                line: 19,
                character: 11,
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

fn counted_symbol_overlay(revision: BufferRevision, count: usize) -> LspSymbolsOverlay {
    LspSymbolsOverlay::new(LspSymbolsResult {
        revision,
        symbols: (0..count)
            .map(|idx| LspSymbolEntry {
                name: format!("sym_{idx}"),
                kind: "fn",
                depth: 0,
                line: u32::try_from((idx + 1).min(30)).expect("bounded fixture"),
                character: 3,
            })
            .collect(),
        truncated: false,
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
    undo_depth: usize,
    redo_depth: usize,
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
        undo_depth: app.editor_state.document.history().applied().len(),
        redo_depth: app.editor_state.document.history().redoable().len(),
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

// mutant: crates/editxr-app/src/editor.rs::try_lsp_symbols_key (M1: ignoring lowercase "j" and "k" or M2: reversing "j" and "k" directions in try_lsp_symbols_key causes highlight mismatch against Down/Up controls and fails this test).
// traceability: untraced - R1076-253-OLJK-01 (#253) while the document outline picker owns input, lowercase j performs the Down selection step and lowercase k performs Up, preserving boundary behavior across zero, one, three (truncated), and multi-page symbol lists.
#[test]
fn r1076_253_oljk_01_j_and_k_step_adjacent_outline_symbols_like_down_and_up() {
    for code in [KeyCode::Char('j'), KeyCode::Char('k')] {
        let release = Event::Key(KeyEvent::new_with_kind(
            code,
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        assert!(
            decode_event(&release).is_none(),
            "KeyEventKind::Release for {code:?} must be ignored by decode_event"
        );
    }

    let doc = sample_doc_35_lines_with_unicode();

    // 1. Gherkin Scenario 1 ("navigate without jumping"):
    //    Three symbols (with truncated=true to verify non-selectable truncation footer),
    //    starting from middle highlight (index 1), comparing decoded j/k with Down/Up controls.
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let (mut jk_app, _dir_jk) = create_test_app(&doc);
        let (mut arrow_app, _dir_ar) = create_test_app(&doc);
        seed_rich_editor_state(&mut jk_app);
        seed_rich_editor_state(&mut arrow_app);

        let rev_jk = jk_app.editor_state.document.revision();
        let rev_ar = arrow_app.editor_state.document.revision();
        jk_app.lsp_symbols_overlay = Some(three_symbol_overlay(rev_jk, true));
        arrow_app.lsp_symbols_overlay = Some(three_symbol_overlay(rev_ar, true));
        jk_app.notification = Some("LSP: outline ready".to_owned());
        arrow_app.notification = Some("LSP: outline ready".to_owned());

        let j_key = decoded_j(kind);
        let k_key = decoded_k(kind);
        let down_key = decoded_down(kind);
        let up_key = decoded_up(kind);

        // Start both at the middle highlight (index 1).
        jk_app.handle_key(&down_key);
        arrow_app.handle_key(&down_key);
        assert_eq!(jk_app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
        assert_eq!(
            arrow_app.lsp_symbols_overlay.as_ref().unwrap().selected(),
            1
        );
        let before_jk = snapshot_state(&jk_app);

        // Step Down with j (1 -> 2), clamp at bottom with j (2 -> 2),
        // step Up with k (2 -> 1 -> 0), clamp at top with k (0 -> 0),
        // then step back to middle with j (0 -> 1).
        let sequence = [
            (&j_key, &down_key, 2usize),
            (&j_key, &down_key, 2usize),
            (&k_key, &up_key, 1usize),
            (&k_key, &up_key, 0usize),
            (&k_key, &up_key, 0usize),
            (&j_key, &down_key, 1usize),
        ];

        for (jk, arrow, expected_idx) in sequence {
            jk_app.handle_key(jk);
            arrow_app.handle_key(arrow);

            let jk_overlay = jk_app
                .lsp_symbols_overlay
                .as_ref()
                .expect("outline stays open");
            let ar_overlay = arrow_app
                .lsp_symbols_overlay
                .as_ref()
                .expect("outline stays open");
            assert_eq!(
                jk_overlay.selected(),
                expected_idx,
                "j/k ({kind:?}) selection must equal {expected_idx}"
            );
            assert_eq!(
                jk_overlay.selected(),
                ar_overlay.selected(),
                "j/k ({kind:?}) selection must match Down/Up control"
            );
            assert_eq!(
                jk_overlay.render_lines(),
                ar_overlay.render_lines(),
                "j/k ({kind:?}) rendered outline dialog lines must match Down/Up control"
            );
            assert_eq!(
                snapshot_state(&jk_app),
                before_jk,
                "j/k navigation must never mutate document, caret, selection, or history"
            );
        }
    }

    // 2. Boundary cases: zero (0), one (1), and multi-symbol (12) outlines.
    for (count, steps) in [(0usize, 4usize), (1usize, 4usize), (12usize, 15usize)] {
        let (mut jk_app, _dir_jk) = create_test_app(&doc);
        let (mut arrow_app, _dir_ar) = create_test_app(&doc);
        seed_rich_editor_state(&mut jk_app);
        seed_rich_editor_state(&mut arrow_app);

        let rev_jk = jk_app.editor_state.document.revision();
        let rev_ar = arrow_app.editor_state.document.revision();
        jk_app.lsp_symbols_overlay = Some(counted_symbol_overlay(rev_jk, count));
        arrow_app.lsp_symbols_overlay = Some(counted_symbol_overlay(rev_ar, count));

        let j_key = decoded_j(KeyEventKind::Press);
        let k_key = decoded_k(KeyEventKind::Press);
        let down_key = decoded_down(KeyEventKind::Press);
        let up_key = decoded_up(KeyEventKind::Press);

        for _ in 0..steps {
            jk_app.handle_key(&j_key);
            arrow_app.handle_key(&down_key);
            assert_eq!(
                jk_app.lsp_symbols_overlay.as_ref().unwrap().selected(),
                arrow_app.lsp_symbols_overlay.as_ref().unwrap().selected(),
                "j step must match Down for count={count}"
            );
        }
        let expected_last = count.saturating_sub(1);
        assert_eq!(
            jk_app.lsp_symbols_overlay.as_ref().unwrap().selected(),
            expected_last
        );

        for _ in 0..steps {
            jk_app.handle_key(&k_key);
            arrow_app.handle_key(&up_key);
            assert_eq!(
                jk_app.lsp_symbols_overlay.as_ref().unwrap().selected(),
                arrow_app.lsp_symbols_overlay.as_ref().unwrap().selected(),
                "k step must match Up for count={count}"
            );
        }
        assert_eq!(jk_app.lsp_symbols_overlay.as_ref().unwrap().selected(), 0);
    }
}

// mutant: crates/editxr-app/src/editor.rs::try_lsp_symbols_key (M3: bypassing the stale-revision guard on Enter or jumping immediately on j/k mutates the caret on stale or selection-only steps and fails this test).
// traceability: untraced - R1076-253-OLJK-02 (#253) j/k selection alone does not jump the caret, edit source, advance revision/history, dismiss the picker, or request server work, while Enter jumps to the j/k-selected symbol via checked UTF-16 validation and refuses stale outlines without movement.
#[test]
fn r1076_253_oljk_02_selection_preserves_state_and_enter_validates_revision_and_utf16() {
    let doc = sample_doc_35_lines_with_unicode();
    assert_eq!("fn café_🚀(".encode_utf16().count(), 11);
    assert_eq!("fn café_🚀(".len(), 14);

    let (mut fresh_app, _dir_fresh) = create_test_app(&doc);
    let (mut stale_app, _dir_stale) = create_test_app(&doc);
    seed_rich_editor_state(&mut fresh_app);
    seed_rich_editor_state(&mut stale_app);

    let rev_fresh = fresh_app.editor_state.document.revision();
    let rev_stale = stale_app.editor_state.document.revision();
    fresh_app.lsp_symbols_overlay = Some(three_symbol_overlay(rev_fresh, false));
    fresh_app.notification = Some("LSP: outline ready".to_owned());

    // Advance stale_app's document revision before installing the outline snapshot for rev_stale,
    // while keeping its caret/selection at (1, 2) / (Some(0), Some(1)).
    stale_app.handle_key("!");
    stale_app.handle_key("backspace");
    assert_ne!(
        stale_app.editor_state.document.revision(),
        rev_stale,
        "stale twin must have an advanced document revision"
    );
    stale_app.cursor_row = 1;
    stale_app.cursor_col = 2;
    stale_app.selection_anchor_row = Some(0);
    stale_app.selection_anchor_col = Some(1);
    stale_app.lsp_symbols_overlay = Some(three_symbol_overlay(rev_stale, false));
    stale_app.notification = Some("LSP: outline ready".to_owned());

    let fresh_before = snapshot_state(&fresh_app);
    let stale_before = snapshot_state(&stale_app);

    let j_key = decoded_j(KeyEventKind::Press);
    let k_key = decoded_k(KeyEventKind::Press);
    let enter_key = decoded_enter();

    // Navigate with j -> j -> k on both apps so symbol index 1 ("café_🚀" at line 19, UTF-16 char 11) is selected.
    for key in [&j_key, &j_key, &k_key] {
        fresh_app.handle_key(key);
        stale_app.handle_key(key);
    }
    assert_eq!(
        fresh_app.lsp_symbols_overlay.as_ref().unwrap().selected(),
        1
    );
    assert_eq!(
        stale_app.lsp_symbols_overlay.as_ref().unwrap().selected(),
        1
    );
    assert_eq!(
        snapshot_state(&fresh_app),
        fresh_before,
        "j/k selection alone must preserve document bytes, revision, caret, selection, history, and server request state"
    );
    assert_eq!(
        snapshot_state(&stale_app),
        stale_before,
        "j/k selection on stale twin must not jump, dismiss, or mutate state before Enter"
    );

    // Dispatch Enter on both fixtures (Gherkin Scenario 2: "activate and refuse stale").
    fresh_app.handle_key(&enter_key);
    stale_app.handle_key(&enter_key);

    // 1. Fresh fixture closes picker, clears selection, and jumps to checked UTF-16 -> UTF-8 column (19, 14).
    assert!(fresh_app.lsp_symbols_overlay.is_none());
    assert_eq!(
        (fresh_app.cursor_row, fresh_app.cursor_col),
        (19, 14),
        "Enter after j/k selection must jump to the selected symbol's checked UTF-16->UTF-8 position (19, 14)"
    );
    assert_eq!(fresh_app.selection_range(), None);
    assert_eq!(fresh_app.notification, None);
    assert_eq!(fresh_app.document_bytes(), fresh_before.bytes);
    assert_eq!(
        fresh_app.editor_state.document.revision().get(),
        fresh_before.revision
    );
    assert_eq!(
        fresh_app.editor_state.document.history().applied().len(),
        fresh_before.undo_depth
    );
    assert_eq!(
        fresh_app.editor_state.document.history().redoable().len(),
        fresh_before.redo_depth
    );

    // 2. Stale twin closes picker, reports stale outline notice, and refuses movement.
    assert!(stale_app.lsp_symbols_overlay.is_none());
    assert_eq!(
        stale_app.notification.as_deref(),
        Some("LSP outline stale: document changed")
    );
    assert_eq!(
        (stale_app.cursor_row, stale_app.cursor_col),
        (1, 2),
        "stale outline must refuse to move the caret on Enter"
    );
    assert_eq!(
        (
            stale_app.selection_anchor_row,
            stale_app.selection_anchor_col
        ),
        (Some(0), Some(1)),
        "stale outline must preserve existing selection on refusal"
    );
    assert_eq!(stale_app.document_bytes(), stale_before.bytes);
}

// mutant: crates/editxr-app/src/editor.rs::try_lsp_symbols_key (M1/M2: ignoring lowercase "j"/"k" or reversing "j" and "k" directions in try_lsp_symbols_key breaks outline selection/route controls and fails this test).
// traceability: untraced - R1076-253-OLJK-03 (#253) uppercase J/K remain swallowed inside the outline picker, other outline keys and reserved Ctrl+S/Q/P forwarding remain intact, higher-priority owners and undrawable viewports do not lose j/k, and closed-picker j/k retain ordinary text and modal routes.
#[test]
fn r1076_253_oljk_03_preserves_outside_routes_other_outline_keys_and_higher_owners() {
    let doc = sample_doc_35_lines_with_unicode();
    let (mut app, _dir) = create_test_app(&doc);
    seed_rich_editor_state(&mut app);

    let rev = app.editor_state.document.revision();
    app.lsp_symbols_overlay = Some(three_symbol_overlay(rev, false));
    app.notification = Some("LSP: outline active".to_owned());

    let j_key = decoded_j(KeyEventKind::Press);
    let k_key = decoded_k(KeyEventKind::Press);
    app.handle_key(&j_key);
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
    let open_mid = snapshot_state(&app);

    // 1. Uppercase J and K (SHIFT) while outline picker owns input are swallowed without moving selection.
    let upper_j = decode_key_kind(KeyCode::Char('J'), KeyModifiers::SHIFT, KeyEventKind::Press);
    let upper_k = decode_key_kind(KeyCode::Char('K'), KeyModifiers::SHIFT, KeyEventKind::Press);
    assert_eq!(upper_j, "J");
    assert_eq!(upper_k, "K");
    app.handle_key(&upper_j);
    app.handle_key(&upper_k);
    assert_eq!(
        app.lsp_symbols_overlay.as_ref().unwrap().selected(),
        1,
        "uppercase J/K must not move the outline selection"
    );
    assert_eq!(snapshot_state(&app), open_mid);

    // 2. Existing outline navigation/cancellation/reserved forwarding remain intact.
    app.handle_key("end");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 2);
    app.handle_key("home");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 0);
    app.handle_key("page-down");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 2);
    app.handle_key("page-up");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 0);
    app.handle_key(&j_key);
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);

    // Higher-priority owner: CommandPalette open above the outline picker owns j and k.
    app.command_palette.open(PaletteContext::default());
    assert!(!app.lsp_symbols_owns_input());
    assert!(
        !app.try_lsp_symbols_key(&j_key) && !app.try_lsp_symbols_key(&k_key),
        "covered outline picker must not claim j or k"
    );
    app.handle_key(&j_key);
    app.handle_key(&k_key);
    assert_eq!(
        app.command_palette.query(),
        "jk",
        "CommandPalette must receive typed j and k when open above the outline picker"
    );
    assert_eq!(
        app.lsp_symbols_overlay.as_ref().unwrap().selected(),
        1,
        "covered outline picker selection must remain unchanged"
    );
    app.handle_key("esc");
    assert!(!app.command_palette.is_open());
    assert!(app.lsp_symbols_owns_input());

    // Undrawable small viewport: outline picker does not own input.
    let _ = app.render_frame(10, 2);
    assert!(!app.lsp_symbols_owns_input());
    assert!(!app.try_lsp_symbols_key(&j_key));
    assert!(!app.try_lsp_symbols_key(&k_key));
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
    let _ = app.render_frame(80, 24);
    assert!(app.lsp_symbols_owns_input());

    // Reserved Ctrl+P and Ctrl+Q dismiss the outline picker and forward once; Esc/Ctrl+G cancel.
    app.handle_key("ctrl+p");
    assert!(app.lsp_symbols_overlay.is_none());
    assert!(app.command_palette.is_open());
    app.handle_key("esc");
    assert!(!app.command_palette.is_open());

    app.lsp_symbols_overlay = Some(three_symbol_overlay(rev, false));
    app.handle_key("ctrl+g");
    assert!(app.lsp_symbols_overlay.is_none());
    assert_eq!(app.notification, None);

    app.lsp_symbols_overlay = Some(three_symbol_overlay(rev, false));
    app.handle_key("ctrl+q");
    assert!(app.lsp_symbols_overlay.is_none());
    assert_eq!(app.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));
    app.handle_key("esc");
    assert_eq!(app.exit_phase, ExitPhase::Editing);

    // 3. Closed-picker ordinary text route: j and k type "jk" into the document.
    let (mut text_app, _dir_text) = create_test_app("alpha\nbeta\ngamma\n");
    let _ = text_app.render_frame(80, 24);
    if !text_app.raw_view {
        text_app.handle_key("ctrl+r");
    }
    assert!(text_app.lsp_symbols_overlay.is_none());
    assert!(!text_app.try_lsp_symbols_key(&j_key));
    assert!(!text_app.try_lsp_symbols_key(&k_key));
    text_app.handle_key(&j_key);
    text_app.handle_key(&k_key);
    assert_eq!(
        String::from_utf8_lossy(&text_app.document_bytes()),
        "jkalpha\nbeta\ngamma\n",
        "closed-picker j/k must insert text in default editing mode"
    );

    // 4. Closed-picker Modal Normal route: j moves caret down one row and k moves caret up one row.
    let (mut modal_app, _dir_modal) = create_test_app("alpha\nbeta\ngamma\n");
    let _ = modal_app.render_frame(80, 24);
    if !modal_app.raw_view {
        modal_app.handle_key("ctrl+r");
    }
    modal_app.handle_key("ctrl+p");
    modal_app
        .command_palette
        .set_query("Edit: Toggle modal editing subset");
    modal_app.handle_key("enter");
    assert_eq!(
        modal_app.modal_editing.mode,
        super::modal_editing::Mode::Normal
    );
    let modal_bytes_before = modal_app.document_bytes();
    assert_eq!(modal_app.cursor_row, 0);
    modal_app.handle_key(&j_key);
    assert_eq!(
        modal_app.cursor_row, 1,
        "closed-picker j in Modal Normal mode must move caret down"
    );
    modal_app.handle_key(&k_key);
    assert_eq!(
        modal_app.cursor_row, 0,
        "closed-picker k in Modal Normal mode must move caret up"
    );
    assert_eq!(modal_app.document_bytes(), modal_bytes_before);
}
