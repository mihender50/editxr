//! `DCB-01..03` (`r1172-661-definition-picker-ctrl-bracket-cancel`, issue #661):
//! While the topmost drawable LSP definition picker (`lsp_definition_overlay`)
//! owns input, decoded `Ctrl+[` (`Press` and `Repeat`) dismisses the picker and
//! clears `notification` identically to `Esc` without selecting or previewing a
//! target, while preserving canonical document bytes, revisions, dirty state,
//! undo/redo history, caret, selection, scroll offsets, clipboard, modal mode,
//! and closed/shielded/non-drawable/compatibility routing.

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command_palette::PaletteContext;
use editxr_document::BufferRevision;
use editxr_terminal::decode_event;

use super::lsp_client::{
    file_uri_for, LspDefinitionOverlay, LspDefinitionResult, LspDefinitionTarget, LspSymbolEntry,
    LspSymbolsOverlay, LspSymbolsResult,
};
use super::modal_editing::Mode;
use super::tests::create_test_app;
use super::{loop_step, EditorApp, Frame, InputEvent, Screen};

const UNICODE_DOC: &str =
    "fn alpha_初() { let x = \"café 🦀\"; }\nfn beta_界() { let y = \"漢字 🚀\"; }\nfn gamma_終() { let z = \"e\u{301}cole\"; }\n";

#[derive(Debug, Clone, PartialEq, Eq)]
struct DefinitionCancelSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    is_dirty: bool,
    resolved_path: PathBuf,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    scroll_offset: usize,
    hscroll: usize,
    overlay_scroll: usize,
    clipboard: Option<String>,
    history: editxr_document::History,
    notification: Option<String>,
    modal_mode: Mode,
    lsp_flags: (bool, bool, bool, bool),
}

fn snapshot(app: &EditorApp) -> DefinitionCancelSnapshot {
    let revision = app.editor_state.document.revision();
    let saved_revision = app.editor_state.document.saved_revision();
    DefinitionCancelSnapshot {
        bytes: app.document_bytes(),
        revision,
        saved_revision,
        is_dirty: revision != saved_revision,
        resolved_path: app.session.resolved_path().to_path_buf(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        scroll_offset: app.scroll_offset,
        hscroll: app.view_offsets.hscroll,
        overlay_scroll: app.view_offsets.overlay_scroll,
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        history: app.editor_state.document.history().clone(),
        notification: app.notification.clone(),
        modal_mode: app.modal_editing.mode,
        lsp_flags: (
            app.lsp_definition_overlay.is_some(),
            app.lsp_symbols_overlay.is_some(),
            app.lsp_client.has_pending_definition(),
            app.lsp_client.has_pending_symbols(),
        ),
    }
}

fn snapshot_without_path(app: &EditorApp) -> DefinitionCancelSnapshot {
    let mut snap = snapshot(app);
    snap.resolved_path = PathBuf::new();
    snap
}

fn decoded_key(
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
    expected: &str,
) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    let Some(InputEvent::Key(name)) = decode_event(&event) else {
        panic!("expected decode_event to produce InputEvent::Key({expected}) for {kind:?}");
    };
    assert_eq!(name, expected);
    name
}

fn send_via_loop_step(app: &mut EditorApp, event: &Event, viewport: (u16, u16)) -> String {
    let decoded = decode_event(event).expect("expected terminal event to decode");
    let key_name = match &decoded {
        InputEvent::Key(name) => name.clone(),
        other => panic!("expected InputEvent::Key, got {other:?}"),
    };
    let mut screen = Screen::default();
    let mut pending = Some(decoded);
    loop_step(
        app,
        &mut screen,
        viewport,
        &mut |_: &Frame| Ok(()),
        &mut |_| Ok(pending.take()),
    )
    .expect("loop_step must succeed");
    key_name
}

fn definition_target(
    path: &Path,
    line: u32,
    start_char: u32,
    end_char: u32,
) -> LspDefinitionTarget {
    LspDefinitionTarget {
        uri: file_uri_for(path),
        start_line: line,
        start_char,
        end_line: line,
        end_char,
    }
}

fn make_overlay(
    revision: BufferRevision,
    workspace_root: &Path,
    doc_path: &Path,
    targets: Vec<LspDefinitionTarget>,
) -> LspDefinitionOverlay {
    LspDefinitionOverlay::new(LspDefinitionResult {
        revision,
        workspace_root: workspace_root.to_path_buf(),
        doc_path: doc_path.to_path_buf(),
        targets,
    })
}

fn three_targets(doc_path: &Path) -> Vec<LspDefinitionTarget> {
    vec![
        definition_target(doc_path, 0, 3, 11),
        definition_target(doc_path, 1, 3, 10),
        definition_target(doc_path, 2, 3, 11),
    ]
}

fn seed_dirty_editor_state(app: &mut EditorApp) {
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
    app.view_offsets.hscroll = 2;
    app.clipboard
        .set_internal_buffer("seeded-definition-clipboard-漢字");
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

fn assert_multi_target_escape_twin_parity(kind: KeyEventKind) {
    let ctrl_bracket = decoded_key(KeyCode::Char('['), KeyModifiers::CONTROL, kind, "ctrl+[");
    let esc = decoded_key(KeyCode::Esc, KeyModifiers::NONE, kind, "esc");
    let ctrl_g = decoded_key(KeyCode::Char('g'), KeyModifiers::CONTROL, kind, "ctrl+g");

    let (mut bracket_app, dir_b) = create_test_app(UNICODE_DOC);
    let (mut esc_app, _dir_e) = create_test_app(UNICODE_DOC);
    let (mut ctrl_g_app, _dir_g) = create_test_app(UNICODE_DOC);

    let shared_root = dir_b.path().canonicalize().unwrap();
    let shared_path = bracket_app.session.resolved_path().canonicalize().unwrap();

    for app in [&mut bracket_app, &mut esc_app, &mut ctrl_g_app] {
        seed_dirty_editor_state(app);
        let rev = app.editor_state.document.revision();
        app.lsp_definition_overlay = Some(make_overlay(
            rev,
            &shared_root,
            &shared_path,
            three_targets(&shared_path),
        ));
        app.handle_key("down");
        app.handle_key("enter");
        app.notification = Some("LSP definition preview status".to_owned());
        assert!(app.lsp_picker_owns_input());
        let ov = app
            .lsp_definition_overlay
            .as_ref()
            .expect("definition picker must be open");
        assert_eq!(ov.selected(), 1);
        assert!(!ov.preview_lines().is_empty());
    }

    let mut expected_after = snapshot(&bracket_app);
    expected_after.lsp_flags.0 = false;
    expected_after.notification = None;

    bracket_app.handle_key(&ctrl_bracket);
    esc_app.handle_key(&esc);
    ctrl_g_app.handle_key(&ctrl_g);

    assert!(
        bracket_app.lsp_definition_overlay.is_none(),
        "Ctrl+[ ({kind:?}) must dismiss the open LSP definition picker"
    );
    assert!(
        bracket_app.notification.is_none(),
        "Ctrl+[ ({kind:?}) must clear notification identically to Esc"
    );
    assert!(!bracket_app.lsp_picker_owns_input());
    assert_eq!(snapshot(&bracket_app), expected_after);
    assert_eq!(
        snapshot_without_path(&bracket_app),
        snapshot_without_path(&esc_app)
    );
    assert_eq!(
        snapshot_without_path(&bracket_app),
        snapshot_without_path(&ctrl_g_app)
    );
}

fn assert_higher_priority_and_closed_controls(app: &mut EditorApp, ctrl_bracket: &str) {
    // 1. CommandPalette shields the covered definition picker on Ctrl+[.
    app.command_palette.open(PaletteContext::default());
    assert!(!app.lsp_picker_owns_input());
    assert!(
        !app.try_lsp_definition_key(ctrl_bracket),
        "covered definition picker must not claim Ctrl+[ while CommandPalette is open"
    );
    app.handle_key(ctrl_bracket);
    assert!(
        app.lsp_definition_overlay.is_some(),
        "definition picker must remain open when CommandPalette consumes Ctrl+["
    );
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 1);
    app.command_palette.close();

    // 2. Intent prompt shields the covered definition picker on Ctrl+[.
    app.intent_input_active = true;
    assert!(!app.lsp_picker_owns_input());
    assert!(!app.try_lsp_definition_key(ctrl_bracket));
    app.handle_key(ctrl_bracket);
    assert!(!app.intent_input_active);
    assert!(app.lsp_definition_overlay.is_some());
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 1);

    // 3. Find prompt shields the covered definition picker on Ctrl+[.
    app.find_query = Some("alpha".to_owned());
    assert!(!app.lsp_picker_owns_input());
    assert!(!app.try_lsp_definition_key(ctrl_bracket));
    app.handle_key(ctrl_bracket);
    assert!(app.lsp_definition_overlay.is_some());
    app.find_query = None;

    // 4. Context menu shields the covered definition picker on Ctrl+[.
    app.open_context_menu(0, 0);
    assert!(app.context_menu.is_some());
    assert!(!app.lsp_picker_owns_input());
    assert!(!app.try_lsp_definition_key(ctrl_bracket));
    app.handle_key(ctrl_bracket);
    assert!(app.lsp_definition_overlay.is_some());
    app.context_menu = None;

    // 5. Higher-priority LSP outline overlay shields the underlying definition picker on Ctrl+[.
    let rev = app.editor_state.document.revision();
    app.lsp_symbols_overlay = Some(LspSymbolsOverlay::new(LspSymbolsResult {
        revision: rev,
        symbols: vec![LspSymbolEntry {
            name: "top_sym".to_owned(),
            kind: "fn",
            depth: 0,
            line: 0,
            character: 0,
        }],
        truncated: false,
    }));
    assert!(!app.lsp_picker_owns_input());
    assert!(!app.try_lsp_definition_key(ctrl_bracket));
    app.handle_key(ctrl_bracket);
    assert!(
        app.lsp_symbols_overlay.is_none(),
        "topmost LSP outline must consume Ctrl+[ first"
    );
    assert!(
        app.lsp_definition_overlay.is_some(),
        "underlying definition picker must remain open when topmost outline is cancelled"
    );

    // 6. Tiny/undrawable viewport (9, 2) and (1, 1): try_lsp_definition_key returns false.
    for tiny_vp in [(9u16, 2u16), (1u16, 1u16)] {
        app.viewport = tiny_vp;
        assert!(!app.lsp_picker_owns_input());
        assert!(
            !app.try_lsp_definition_key(ctrl_bracket),
            "undrawable definition picker at {tiny_vp:?} must return false on Ctrl+["
        );
        assert!(app.lsp_definition_overlay.is_some());
    }
    app.viewport = (80, 24);
    assert!(app.lsp_picker_owns_input());

    // 7. Ctrl+Q passes through try_lsp_definition_key without claiming input.
    assert!(
        !app.try_lsp_definition_key("ctrl+q"),
        "Ctrl+Q must pass through try_lsp_definition_key to the quit path"
    );
    assert!(app.lsp_definition_overlay.is_some());

    // 8. When topmost and drawable, Ctrl+[ dismisses the definition picker and preserves Mode::Insert.
    app.handle_key(ctrl_bracket);
    assert!(app.lsp_definition_overlay.is_none());
    assert_eq!(app.modal_editing.mode, Mode::Insert);

    // 9. When no definition picker is open, try_lsp_definition_key returns false and full-route Ctrl+[ transitions Mode::Insert -> Mode::Normal.
    assert!(!app.try_lsp_definition_key(ctrl_bracket));
    app.handle_key(ctrl_bracket);
    assert_eq!(
        app.modal_editing.mode,
        Mode::Normal,
        "closed definition picker must forward Ctrl+[ to modal editing Insert -> Normal"
    );
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::try_lsp_definition_key (M1: remove "ctrl+[" from the cancel alias arm; M4: clear only lsp_definition_overlay without clearing self.notification).
// traceability: untraced - DCB-01 and DCB-03 (#661) while the LSP definition picker owns input, decoded Ctrl+[ (Press and Repeat) dismisses lsp_definition_overlay and clears notification identically to Esc across multi-target (with selected nonzero row and loaded preview), single-target, and empty fixtures while preserving full document, history, caret, selection, scroll, clipboard, and LSP state.
#[test]
fn dcb_01_alias_matches_escape() {
    // Non-vacuous History inequality control.
    let (mut hist_a, _da) = create_test_app("alpha\n");
    let (mut hist_b, _db) = create_test_app("alpha\n");
    for key in ["x", "!", "ctrl+z"] {
        hist_a.handle_key(key);
    }
    for key in ["x", "?", "ctrl+z"] {
        hist_b.handle_key(key);
    }
    assert_ne!(
        hist_a.editor_state.document.history(),
        hist_b.editor_state.document.history()
    );

    // 1. Multi-target definition picker with selected nonzero row, active preview, and notification:
    // Press and Repeat parity against Escape and Ctrl+G twins.
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        assert_multi_target_escape_twin_parity(kind);
    }

    // 2. Single-target (1) and empty (0) fixtures cancelled via Press and Repeat against an Esc twin.
    let (mut bracket_app, dir_b) = create_test_app(UNICODE_DOC);
    let (mut esc_app, _dir_e) = create_test_app(UNICODE_DOC);
    seed_dirty_editor_state(&mut bracket_app);
    seed_dirty_editor_state(&mut esc_app);

    let shared_root = dir_b.path().canonicalize().unwrap();
    let shared_path = bracket_app.session.resolved_path().canonicalize().unwrap();
    let rev = bracket_app.editor_state.document.revision();

    for (count, kind) in [
        (1usize, KeyEventKind::Press),
        (1usize, KeyEventKind::Repeat),
        (0usize, KeyEventKind::Press),
        (0usize, KeyEventKind::Repeat),
    ] {
        let ctrl_bracket = decoded_key(KeyCode::Char('['), KeyModifiers::CONTROL, kind, "ctrl+[");
        let esc = decoded_key(KeyCode::Esc, KeyModifiers::NONE, kind, "esc");
        for app in [&mut bracket_app, &mut esc_app] {
            let targets: Vec<_> = (0..count)
                .map(|i| definition_target(&shared_path, u32::try_from(i).unwrap(), 0, 5))
                .collect();
            app.lsp_definition_overlay =
                Some(make_overlay(rev, &shared_root, &shared_path, targets));
            app.notification = Some(format!("LSP definition status count={count}"));
            assert!(app.lsp_picker_owns_input());
        }

        bracket_app.handle_key(&ctrl_bracket);
        esc_app.handle_key(&esc);

        assert!(
            bracket_app.lsp_definition_overlay.is_none(),
            "Ctrl+[ ({kind:?}) must dismiss definition picker with {count} target(s)"
        );
        assert!(
            bracket_app.notification.is_none(),
            "Ctrl+[ ({kind:?}) must clear notification with {count} target(s)"
        );
        assert_eq!(
            snapshot_without_path(&bracket_app),
            snapshot_without_path(&esc_app)
        );
    }
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::try_lsp_definition_key (M2: route "ctrl+[" through the Enter/overlay.select target-preview branch instead of cancelling without action; M3: bypass the self.lsp_picker_owns_input() ownership guard for "ctrl+[").
// traceability: untraced - DCB-02 and DCB-03 (#661) cancelling the LSP definition picker on Ctrl+[ performs no target select/load_selected or caret movement and preserves full document/history/clipboard/caret/selection/scroll/modal state, while closed, higher-priority-shielded (CommandPalette, Intent prompt, Find prompt, context menu, LSP outline), tiny/non-drawable viewport, and Ctrl+Q passthrough states return false and preserve established routing.
#[test]
fn dcb_02_owner_and_no_action_controls() {
    let (mut app, dir) = create_test_app(UNICODE_DOC);
    seed_dirty_editor_state(&mut app);
    enable_modal_insert(&mut app);

    let missing_target_path = dir.path().join("unreadable_missing_target.md");
    let workspace_root = dir.path().canonicalize().unwrap();
    let doc_path = app.session.resolved_path().canonicalize().unwrap();
    app.notification = None;

    let before = snapshot(&app);
    assert!(before.is_dirty);
    assert!(before.history.can_undo() && before.history.can_redo());
    assert_eq!(before.modal_mode, Mode::Insert);

    // 1. Selected nonzero target pointing to a missing file with no preview loaded:
    // if Ctrl+[ were routed through Enter/overlay.select (M2), it would attempt I/O, keep the overlay open,
    // or set an error notification instead of dismissing cleanly with notification == None.
    let targets = vec![
        definition_target(&doc_path, 0, 3, 11),
        definition_target(&missing_target_path, 0, 0, 6),
    ];
    let mut overlay = make_overlay(before.revision, &workspace_root, &doc_path, targets);
    overlay.move_selection(true);
    assert_eq!(overlay.selected(), 1);
    assert!(overlay.preview_lines().is_empty());
    app.lsp_definition_overlay = Some(overlay);
    app.notification = Some("LSP definition ready".to_owned());

    let ctrl_bracket = decoded_key(
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+[",
    );
    app.handle_key(&ctrl_bracket);

    if let Some(ov) = app.lsp_definition_overlay.as_ref() {
        assert!(
            ov.preview_lines().is_empty(),
            "Ctrl+[ must never call select/load_selected: {:?}",
            ov.preview_lines()
        );
    }
    assert!(
        app.lsp_definition_overlay.is_none(),
        "Ctrl+[ must dismiss the definition picker without running Enter/select"
    );
    assert!(
        app.notification.is_none(),
        "Ctrl+[ must clear notification rather than setting a target selection error"
    );
    assert_eq!(
        snapshot(&app),
        before,
        "Ctrl+[ cancellation must preserve exact document bytes, revisions, dirty state, history, caret, selection, scroll, clipboard, and modal mode"
    );
    assert!(!missing_target_path.exists());

    // 2. Re-arm definition picker and verify higher-priority owners, tiny/undrawable viewports,
    // Ctrl+Q passthrough, and closed-picker modal Insert -> Normal forwarding (kills M3).
    let mut shielded_overlay = make_overlay(
        before.revision,
        &workspace_root,
        &doc_path,
        three_targets(&doc_path),
    );
    shielded_overlay.move_selection(true);
    assert_eq!(shielded_overlay.selected(), 1);
    app.lsp_definition_overlay = Some(shielded_overlay);

    assert_higher_priority_and_closed_controls(&mut app, &ctrl_bracket);
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::try_lsp_definition_key (M1: remove "ctrl+[" from the cancel alias arm; M3: treat printable "[" as a cancel alias or bypass ownership on decoded edges).
// traceability: untraced - DCB-01 and DCB-02 (#661) decoded Ctrl+[ Press and Repeat via decode_event and loop_step dismiss the owned definition picker identically to Esc, decoded Release produces None and leaves the picker intact, printable "[" is swallowed without dismissing or mutating the document while the picker owns input, and navigation (up/down/j/k/home/end/ctrl+home/ctrl+end/page-up/page-down) and Enter retain their established behavior.
#[test]
fn dcb_03_decoded_edges() {
    let (mut app, dir) = create_test_app(UNICODE_DOC);
    seed_dirty_editor_state(&mut app);
    let workspace_root = dir.path().canonicalize().unwrap();
    let doc_path = app.session.resolved_path().canonicalize().unwrap();
    let rev = app.editor_state.document.revision();

    app.lsp_definition_overlay = Some(make_overlay(
        rev,
        &workspace_root,
        &doc_path,
        three_targets(&doc_path),
    ));
    app.notification = Some("LSP definition active".to_owned());
    app.handle_key("down");
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 1);
    let open_snap = snapshot(&app);

    // 1. Decoded Release for Ctrl+[ and Esc produces None and leaves the open picker untouched.
    for (code, modifiers) in [
        (KeyCode::Char('['), KeyModifiers::CONTROL),
        (KeyCode::Esc, KeyModifiers::NONE),
        (KeyCode::Char('['), KeyModifiers::NONE),
    ] {
        let release_ev = Event::Key(KeyEvent::new_with_kind(
            code,
            modifiers,
            KeyEventKind::Release,
        ));
        assert!(
            decode_event(&release_ev).is_none(),
            "Release for {code:?} {modifiers:?} must decode to None"
        );
    }
    assert_eq!(snapshot(&app), open_snap);

    // 2. Printable "[" (Press and Repeat) is swallowed while the definition picker owns input.
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let left_bracket = decoded_key(KeyCode::Char('['), KeyModifiers::NONE, kind, "[");
        app.handle_key(&left_bracket);
        let ov = app
            .lsp_definition_overlay
            .as_ref()
            .expect("printable '[' must not dismiss the definition picker");
        assert_eq!(ov.selected(), 1);
        assert!(ov.preview_lines().is_empty());
        assert_eq!(snapshot(&app), open_snap);
    }

    // 3. Existing navigation (j/k/up/down/home/end/ctrl+home/ctrl+end/page-up/page-down) and Enter preview remain intact.
    for (key, expected_idx) in [
        ("j", 2usize),
        ("k", 1usize),
        ("ctrl+home", 0usize),
        ("ctrl+end", 2usize),
        ("home", 0usize),
        ("end", 2usize),
        ("up", 1usize),
        ("page-down", 2usize),
        ("page-up", 0usize),
        ("down", 1usize),
    ] {
        app.handle_key(key);
        assert_eq!(
            app.lsp_definition_overlay.as_ref().unwrap().selected(),
            expected_idx,
            "navigation key {key} must select {expected_idx}"
        );
    }
    app.handle_key("enter");
    assert!(
        app.lsp_definition_overlay
            .as_ref()
            .unwrap()
            .preview_lines()
            .iter()
            .any(|line| line.contains("fn beta_界()")),
        "Enter must load preview for selected target"
    );

    // 4. End-to-end loop_step dispatch for Ctrl+[ Press and Repeat vs Esc twin.
    assert_loop_step_escape_parity(&workspace_root, &doc_path);
}

fn assert_loop_step_escape_parity(workspace_root: &Path, doc_path: &Path) {
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let (mut loop_bracket, _db) = create_test_app(UNICODE_DOC);
        let (mut loop_esc, _de) = create_test_app(UNICODE_DOC);
        for candidate in [&mut loop_bracket, &mut loop_esc] {
            seed_dirty_editor_state(candidate);
            let r = candidate.editor_state.document.revision();
            candidate.lsp_definition_overlay = Some(make_overlay(
                r,
                workspace_root,
                doc_path,
                three_targets(doc_path),
            ));
            candidate.notification = Some("LSP loop_step notice".to_owned());
        }
        let bracket_ev = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('['),
            KeyModifiers::CONTROL,
            kind,
        ));
        let esc_ev = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Esc,
            KeyModifiers::NONE,
            kind,
        ));
        assert_eq!(
            send_via_loop_step(&mut loop_bracket, &bracket_ev, (80, 24)),
            "ctrl+["
        );
        assert_eq!(send_via_loop_step(&mut loop_esc, &esc_ev, (80, 24)), "esc");
        assert!(loop_bracket.lsp_definition_overlay.is_none());
        assert!(loop_bracket.notification.is_none());
        assert_eq!(
            snapshot_without_path(&loop_bracket),
            snapshot_without_path(&loop_esc)
        );
    }
}
