//! R1074-661-OLCG-01..03: Ctrl+G cancels the LSP Document Outline picker like Esc
//! without jumping to the highlighted symbol, launching work, or mutating document state,
//! while preserving ordinary printable `g`, higher-priority input owners, and closed-picker
//! Ctrl+G routing.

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

fn decoded_ctrl_g(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::Char('g'), KeyModifiers::CONTROL, kind);
    assert_eq!(key, "ctrl+g");
    key
}

fn decoded_esc() -> String {
    let key = decode_key_kind(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press);
    assert_eq!(key, "esc");
    key
}

fn decoded_g() -> String {
    let key = decode_key_kind(KeyCode::Char('g'), KeyModifiers::NONE, KeyEventKind::Press);
    assert_eq!(key, "g");
    key
}

fn sample_doc_35_lines() -> String {
    let mut out = (1..=35)
        .map(|n| format!("line {n:02} alpha beta gamma"))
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

// mutant: crates/editxr-app/src/editor.rs::try_lsp_symbols_key (M1: ignoring ctrl+g while the outline picker owns input leaves lsp_symbols_overlay open and fails this test).
// traceability: untraced - R1074-661-OLCG-01 (#661) decoded Ctrl+G cancels the open LSP Document Outline picker with Escape-equivalent cleanup across multi-symbol nonfirst selection, singleton, and empty symbol lists.
#[test]
fn r1074_661_olcg_01_cancel() {
    let doc = sample_doc_35_lines();

    // 1. Gherkin Scenario 1: three symbols at lines 10, 20, and 30 (0-based 9, 19, 29),
    //    second symbol highlighted, caret at line 2 (0-based row 1), compared against Escape.
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let (mut ctrl_g_app, _dir_g) = create_test_app(&doc);
        let (mut esc_app, _dir_e) = create_test_app(&doc);
        seed_rich_editor_state(&mut ctrl_g_app);
        seed_rich_editor_state(&mut esc_app);

        let rev_g = ctrl_g_app.editor_state.document.revision();
        let rev_e = esc_app.editor_state.document.revision();
        ctrl_g_app.lsp_symbols_overlay = Some(three_symbol_overlay(rev_g));
        esc_app.lsp_symbols_overlay = Some(three_symbol_overlay(rev_e));
        ctrl_g_app.notification = Some("LSP: outline ready".to_owned());
        esc_app.notification = Some("LSP: outline ready".to_owned());

        ctrl_g_app.handle_key("down");
        esc_app.handle_key("down");
        assert_eq!(
            ctrl_g_app.lsp_symbols_overlay.as_ref().unwrap().selected(),
            1
        );
        assert_eq!(esc_app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);

        let ctrl_g_path_before = ctrl_g_app
            .editor_state
            .path_key
            .as_ref()
            .map(|pk| pk.canonical_path.clone());
        let ctrl_g = decoded_ctrl_g(kind);
        let esc = decoded_esc();
        ctrl_g_app.handle_key(&ctrl_g);
        esc_app.handle_key(&esc);

        assert!(
            ctrl_g_app.lsp_symbols_overlay.is_none(),
            "Ctrl+G ({kind:?}) must close the outline picker"
        );
        assert_eq!(
            ctrl_g_app.notification, None,
            "Ctrl+G ({kind:?}) must clear the outline status notice like Escape"
        );
        assert_eq!(
            (ctrl_g_app.cursor_row, ctrl_g_app.cursor_col),
            (1, 2),
            "Ctrl+G must not jump to line 20"
        );
        let mut snap_g = snapshot_state(&ctrl_g_app);
        let mut snap_e = snapshot_state(&esc_app);
        assert_eq!(snap_g.canonical_path, ctrl_g_path_before);
        snap_g.canonical_path = None;
        snap_e.canonical_path = None;
        assert_eq!(snap_g, snap_e, "Ctrl+G cleanup must match Escape cleanup");
    }

    // 2. Gherkin Scenario 2: empty symbol list (0) and singleton list (1) cancel identically to Escape.
    for count in [0usize, 1] {
        let (mut ctrl_g_app, _dir_g) = create_test_app(&doc);
        let (mut esc_app, _dir_e) = create_test_app(&doc);
        seed_rich_editor_state(&mut ctrl_g_app);
        seed_rich_editor_state(&mut esc_app);

        let rev_g = ctrl_g_app.editor_state.document.revision();
        let rev_e = esc_app.editor_state.document.revision();
        ctrl_g_app.lsp_symbols_overlay = Some(counted_symbol_overlay(rev_g, count));
        esc_app.lsp_symbols_overlay = Some(counted_symbol_overlay(rev_e, count));
        ctrl_g_app.notification = Some("LSP: outline boundary".to_owned());
        esc_app.notification = Some("LSP: outline boundary".to_owned());

        let ctrl_g = decoded_ctrl_g(KeyEventKind::Press);
        let esc = decoded_esc();
        ctrl_g_app.handle_key(&ctrl_g);
        esc_app.handle_key(&esc);

        assert!(
            ctrl_g_app.lsp_symbols_overlay.is_none(),
            "Ctrl+G must close outline picker for count={count}"
        );
        assert_eq!(ctrl_g_app.notification, None);
        let mut snap_g = snapshot_state(&ctrl_g_app);
        let mut snap_e = snapshot_state(&esc_app);
        snap_g.canonical_path = None;
        snap_e.canonical_path = None;
        assert_eq!(
            snap_g, snap_e,
            "boundary count={count} Ctrl+G state must match Escape"
        );
    }
}

// mutant: crates/editxr-app/src/editor.rs::try_lsp_symbols_key (M2: jumping to the selected symbol on ctrl+g or failing to close the picker mutates cursor/selection and fails this test).
// traceability: untraced - R1074-661-OLCG-02 (#661) Ctrl+G cancellation preserves document bytes, revision, caret, selection, path/saved identity, dirty state, and undo/redo history without jumping or launching work, while keeping Enter jump and reserved Ctrl+S/Q/P controls intact.
#[test]
fn r1074_661_olcg_02_no_action() {
    let doc = sample_doc_35_lines();
    let (mut app, _dir) = create_test_app(&doc);
    seed_rich_editor_state(&mut app);
    app.notification = None;

    let before = snapshot_state(&app);
    assert_eq!(before.caret, (1, 2));
    assert_eq!(before.selection, (Some(0), Some(1)));
    assert!(!before.is_clean);
    assert!(before.undo_depth > 0 && before.redo_depth > 0);

    // Open 3-symbol outline picker and highlight the second symbol (line 19, character 4).
    let rev = app.editor_state.document.revision();
    app.lsp_symbols_overlay = Some(three_symbol_overlay(rev));
    app.notification = Some("LSP: outline ready".to_owned());
    app.handle_key("down");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);

    let ctrl_g = decoded_ctrl_g(KeyEventKind::Press);
    app.handle_key(&ctrl_g);

    assert!(
        app.lsp_symbols_overlay.is_none(),
        "Ctrl+G must close the outline picker"
    );
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (1, 2),
        "Ctrl+G must never jump the caret to the highlighted symbol at (19, 4)"
    );
    assert_eq!(
        snapshot_state(&app),
        before,
        "Ctrl+G cancellation must preserve document bytes, revision, caret, selection, dirty/saved identity, and undo/redo history"
    );

    // Preserved Enter control: selecting the same second symbol with Enter jumps to (19, 4) and clears selection.
    app.lsp_symbols_overlay = Some(three_symbol_overlay(rev));
    app.handle_key("down");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
    app.handle_key("enter");
    assert!(app.lsp_symbols_overlay.is_none());
    assert_eq!((app.cursor_row, app.cursor_col), (19, 4));
    assert_eq!(app.selection_range(), None);
    assert_eq!(app.document_bytes(), before.bytes);
    assert_eq!(app.editor_state.document.revision().get(), before.revision);

    // Preserved reserved Ctrl+P and Ctrl+Q controls dismiss the picker and fall through once.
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

// mutant: crates/editxr-app/src/editor.rs::try_lsp_symbols_key (M3: cancelling on ordinary printable "g" while the outline picker owns input or stealing ctrl+g when closed/covered fails this test).
// traceability: untraced - R1074-661-OLCG-03 (#661) ordinary printable g remains swallowed while the outline picker owns input, covered or undrawable pickers yield Ctrl+G to the active owner, and closed-picker Ctrl+G preserves existing editor routes.
#[test]
fn r1074_661_olcg_03_owner_route() {
    let doc = sample_doc_35_lines();
    let (mut app, _dir) = create_test_app(&doc);
    seed_rich_editor_state(&mut app);

    let rev = app.editor_state.document.revision();
    app.lsp_symbols_overlay = Some(three_symbol_overlay(rev));
    app.notification = Some("LSP: outline active".to_owned());
    app.handle_key("down");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
    let open_before = snapshot_state(&app);

    // 1. Ordinary printable "g" while the read-only outline picker owns input is swallowed:
    //    the picker stays open at selection 1 and nothing in document or notice changes.
    let g_key = decoded_g();
    app.handle_key(&g_key);
    assert!(
        app.lsp_symbols_overlay.is_some(),
        "ordinary printable 'g' must not cancel the outline picker"
    );
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
    assert_eq!(snapshot_state(&app), open_before);

    // 2. Higher-priority owner: Command Palette open above the outline picker owns "g" and "ctrl+g".
    app.command_palette.open(PaletteContext::default());
    assert!(!app.lsp_symbols_owns_input());
    let ctrl_g = decoded_ctrl_g(KeyEventKind::Press);
    assert!(
        !app.try_lsp_symbols_key(&ctrl_g),
        "covered outline picker must not claim Ctrl+G"
    );
    app.handle_key(&g_key);
    assert_eq!(
        app.command_palette.query(),
        "g",
        "Command Palette keeps its existing typing behavior for ordinary 'g'"
    );
    app.handle_key(&ctrl_g);
    assert!(
        !app.command_palette.is_open(),
        "Command Palette cancels on Ctrl+G without disturbing covered outline picker (r1074-253-palette-ctrl-g-cancel)"
    );
    assert!(
        app.lsp_symbols_overlay.is_some(),
        "covered outline picker must remain untouched when Command Palette owns input"
    );
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
    app.command_palette.close();

    // 3. Higher-priority owner: Generate Image prompt open above the outline picker cancels on Ctrl+G
    //    while leaving the underlying outline picker intact at selection 1.
    super::image_generation::enable_generation_for_test(&mut app);
    app.start_image_generation();
    assert!(app.image_generation.modal());
    assert!(!app.lsp_symbols_owns_input());
    assert!(!app.try_lsp_symbols_key(&ctrl_g));
    app.handle_key(&ctrl_g);
    assert!(
        !app.image_generation.modal(),
        "Generate Image prompt cancels on Ctrl+G"
    );
    assert!(
        app.lsp_symbols_overlay.is_some(),
        "underlying outline picker remains open when Generate Image prompt consumed Ctrl+G"
    );
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);

    // 4. Undrawable viewport (1, 1) does not allow the outline picker to claim Ctrl+G.
    app.viewport = (1, 1);
    assert!(!app.lsp_symbols_owns_input());
    assert!(!app.try_lsp_symbols_key(&ctrl_g));
    assert!(app.lsp_symbols_overlay.is_some());
    app.viewport = (80, 24);

    // 5. Closed outline picker: try_lsp_symbols_key returns false with no state change,
    //    and full-route ordinary Ctrl+G preserves both Emacs cancel and Default Insert Image routes.
    app.lsp_symbols_overlay = None;
    app.notification = None;
    let closed_before = snapshot_state(&app);
    assert!(
        !app.try_lsp_symbols_key(&ctrl_g),
        "closed outline picker handler must return false"
    );
    assert_eq!(snapshot_state(&app), closed_before);

    // Emacs mode active-mark cancellation via Ctrl+G when outline picker is closed:
    app.emacs_toggle();
    assert!(app.emacs.enabled);
    app.handle_key("ctrl+space");
    app.handle_key("right");
    assert!(app.selection_range().is_some());
    app.handle_key(&ctrl_g);
    assert_eq!(app.selection_range(), None);
    assert!(app.lsp_symbols_overlay.is_none());
    app.emacs_toggle();
    assert!(!app.emacs.enabled);

    // Default mode ordinary Ctrl+G route (Insert Image matching Ctrl+Shift+I) when outline picker is closed:
    let (mut def_ctrl_g, _dir_1) = create_test_app("alpha\nbeta\n");
    let (mut def_ctrl_shift_i, _dir_2) = create_test_app("alpha\nbeta\n");
    let _ = def_ctrl_g.render_frame(80, 24);
    let _ = def_ctrl_shift_i.render_frame(80, 24);
    def_ctrl_g.handle_key(&ctrl_g);
    def_ctrl_shift_i.handle_key("ctrl+shift+i");
    assert_eq!(
        def_ctrl_g.document_bytes(),
        def_ctrl_shift_i.document_bytes()
    );
    assert!(String::from_utf8_lossy(&def_ctrl_g.document_bytes()).contains("![image]("));
}
