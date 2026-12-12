//! Focused acceptance, boundary, and ownership-control tests for `j`/`k`
//! navigation in the LSP definition picker (`r1121-661-definition-picker-j-k-step`,
//! `DJK-01`..`DJK-02`, Refs `#661`).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_document::BufferRevision;
use editxr_terminal::decode_event;

use super::lsp_client::{
    file_uri_for, LspDefinitionOverlay, LspDefinitionResult, LspDefinitionTarget,
};
use super::tests::create_test_app;
use super::*;

#[derive(Debug, Clone, PartialEq)]
struct StateSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    resolved_path: PathBuf,
    cursor: (usize, usize),
    anchor: (Option<usize>, Option<usize>),
    scroll_offset: usize,
    clipboard: Option<String>,
    notification: Option<String>,
    history: editxr_document::History,
    pending_lsp: (bool, bool),
}

fn snapshot(app: &EditorApp) -> StateSnapshot {
    StateSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision(),
        saved_revision: app.editor_state.document.saved_revision(),
        resolved_path: app.session.resolved_path().to_path_buf(),
        cursor: (app.cursor_row, app.cursor_col),
        anchor: (app.selection_anchor_row, app.selection_anchor_col),
        scroll_offset: app.scroll_offset,
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        notification: app.notification.clone(),
        history: app.editor_state.document.history().clone(),
        pending_lsp: (
            app.lsp_client.has_pending_definition(),
            app.lsp_client.has_pending_symbols(),
        ),
    }
}

fn decode_key_opt(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> Option<String> {
    let ev = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    match decode_event(&ev) {
        Some(InputEvent::Key(name)) => Some(name),
        None => None,
        other => panic!("unexpected decoded event for {code:?} {modifiers:?} {kind:?}: {other:?}"),
    }
}

fn decode_key(
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
    expected: &str,
) -> String {
    let key = decode_key_opt(code, modifiers, kind)
        .unwrap_or_else(|| panic!("expected key {expected:?} for {code:?} ({kind:?})"));
    assert_eq!(key, expected);
    key
}

fn target_at(path: &Path, line: u32, start_char: u32, end_char: u32) -> LspDefinitionTarget {
    LspDefinitionTarget {
        uri: file_uri_for(path),
        start_line: line,
        start_char,
        end_line: line,
        end_char,
    }
}

fn seed_rich_editor(app: &mut EditorApp) {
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
    app.clipboard.set_internal_buffer("saved-clip-text");
}

fn install_counted_picker(app: &mut EditorApp, workspace_root: &Path, count: usize) {
    let doc_path = app.session.resolved_path().canonicalize().unwrap();
    let rev = app.editor_state.document.revision();
    let targets = (0..count)
        .map(|idx| target_at(&doc_path, u32::try_from(idx).unwrap(), 0, 5))
        .collect();
    app.lsp_definition_overlay = Some(LspDefinitionOverlay::new(LspDefinitionResult {
        revision: rev,
        workspace_root: workspace_root.canonicalize().unwrap(),
        doc_path,
        targets,
    }));
    app.notification = Some("LSP: definitions ready".to_owned());
    assert!(app.lsp_picker_owns_input());
}

fn normalized_render_lines(app: &EditorApp, ov: &LspDefinitionOverlay) -> Vec<String> {
    let root = app
        .session
        .resolved_path()
        .canonicalize()
        .unwrap()
        .parent()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    ov.render_lines()
        .into_iter()
        .map(|line| line.replace(&root, "<ws>"))
        .collect()
}

fn assert_pair_step_matches(
    alias_app: &mut EditorApp,
    arrow_app: &mut EditorApp,
    alias_key: &str,
    arrow_key: &str,
    expected_idx: usize,
    before: &StateSnapshot,
) {
    alias_app.handle_key(alias_key);
    arrow_app.handle_key(arrow_key);

    let alias_ov = alias_app
        .lsp_definition_overlay
        .as_ref()
        .expect("definition picker stays open on j/k");
    let arrow_ov = arrow_app
        .lsp_definition_overlay
        .as_ref()
        .expect("definition picker stays open on Down/Up");
    assert_eq!(alias_ov.selected(), expected_idx);
    assert_eq!(alias_ov.selected(), arrow_ov.selected());
    assert_eq!(
        normalized_render_lines(alias_app, alias_ov),
        normalized_render_lines(arrow_app, arrow_ov)
    );
    assert!(
        alias_ov.preview_lines().is_empty(),
        "j/k navigation must never load a preview"
    );
    assert_eq!(snapshot(alias_app), *before);
}

fn assert_boundary_clamping(doc: &str, count: usize, steps: usize) {
    let (mut alias_app, alias_dir) = create_test_app(doc);
    let (mut arrow_app, arrow_dir) = create_test_app(doc);
    seed_rich_editor(&mut alias_app);
    seed_rich_editor(&mut arrow_app);
    install_counted_picker(&mut alias_app, alias_dir.path(), count);
    install_counted_picker(&mut arrow_app, arrow_dir.path(), count);

    let key_j = decode_key(
        KeyCode::Char('j'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "j",
    );
    let key_k = decode_key(
        KeyCode::Char('k'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "k",
    );
    let key_down = decode_key(
        KeyCode::Down,
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "down",
    );
    let key_up = decode_key(KeyCode::Up, KeyModifiers::NONE, KeyEventKind::Press, "up");
    let before = snapshot(&alias_app);
    let last_idx = count.saturating_sub(1);

    for step_idx in 0..steps {
        let expected = if count == 0 {
            0
        } else {
            (step_idx + 1).min(last_idx)
        };
        assert_pair_step_matches(
            &mut alias_app,
            &mut arrow_app,
            &key_j,
            &key_down,
            expected,
            &before,
        );
    }
    for step_idx in 0..steps {
        let expected = last_idx.saturating_sub(step_idx + 1);
        assert_pair_step_matches(
            &mut alias_app,
            &mut arrow_app,
            &key_k,
            &key_up,
            expected,
            &before,
        );
    }
}

fn assert_picker_other_keys_preserved(app: &mut EditorApp, key_j: &str, key_k: &str) {
    let before = snapshot(app);

    let upper_j = decode_key(
        KeyCode::Char('J'),
        KeyModifiers::SHIFT,
        KeyEventKind::Press,
        "J",
    );
    let upper_k = decode_key(
        KeyCode::Char('K'),
        KeyModifiers::SHIFT,
        KeyEventKind::Press,
        "K",
    );
    app.handle_key(&upper_j);
    app.handle_key(&upper_k);
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 1);
    assert!(app
        .lsp_definition_overlay
        .as_ref()
        .unwrap()
        .preview_lines()
        .is_empty());
    assert_eq!(snapshot(app), before);

    app.handle_key("end");
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 2);
    app.handle_key("home");
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 0);
    app.handle_key("ctrl+end");
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 2);
    app.handle_key("ctrl+home");
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 0);
    app.handle_key("page-down");
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 2);
    app.handle_key("page-up");
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 0);
    app.handle_key(key_j);
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 1);

    assert!(
        !app.try_lsp_definition_key("ctrl+q"),
        "Ctrl+Q must pass through try_lsp_definition_key"
    );
    app.handle_key("enter");
    let ov = app
        .lsp_definition_overlay
        .as_ref()
        .expect("Enter keeps picker open");
    assert_eq!(ov.selected(), 1);
    assert!(
        ov.preview_lines()
            .iter()
            .any(|line| line.contains("second_target_line")),
        "Enter after j must load the highlighted target preview: {:?}",
        ov.preview_lines()
    );
    assert_eq!(snapshot(app), before);

    app.handle_key(key_k);
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 0);
    app.handle_key("ctrl+g");
    assert!(app.lsp_definition_overlay.is_none());
    assert!(app.notification.is_none());
}

fn assert_higher_owners_and_tiny_viewport(app: &mut EditorApp, key_j: &str, key_k: &str) {
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 1);

    app.open_command_palette();
    assert!(app.command_palette.is_open());
    assert!(!app.lsp_picker_owns_input());
    assert!(!app.try_lsp_definition_key(key_j));
    assert!(!app.try_lsp_definition_key(key_k));
    app.handle_key(key_j);
    app.handle_key(key_k);
    assert_eq!(app.command_palette.query(), "jk");
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 1);
    app.command_palette.close();
    assert!(app.lsp_picker_owns_input());

    app.open_context_menu(0, 0);
    assert!(app.context_menu.is_some());
    assert!(!app.lsp_picker_owns_input());
    assert!(!app.try_lsp_definition_key(key_j));
    assert!(!app.try_lsp_definition_key(key_k));
    app.handle_key(key_j);
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 1);
    app.context_menu = None;
    assert!(app.lsp_picker_owns_input());

    app.viewport = (9, 2);
    assert!(!app.lsp_picker_owns_input());
    assert!(!app.try_lsp_definition_key(key_j));
    assert!(!app.try_lsp_definition_key(key_k));
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 1);

    app.viewport = (80, 24);
    assert!(app.lsp_picker_owns_input());
    app.handle_key("esc");
    assert!(app.lsp_definition_overlay.is_none());
}

fn assert_closed_picker_ordinary_and_modal_routes(key_j: &str, key_k: &str) {
    let (mut text_app, _text_dir) = create_test_app("alpha\nbeta\ngamma\n");
    let _ = text_app.render_frame(80, 24);
    if !text_app.raw_view {
        text_app.handle_key("ctrl+r");
    }
    assert!(text_app.lsp_definition_overlay.is_none());
    assert!(!text_app.try_lsp_definition_key(key_j));
    assert!(!text_app.try_lsp_definition_key(key_k));
    text_app.handle_key(key_j);
    text_app.handle_key(key_k);
    assert_eq!(
        String::from_utf8_lossy(&text_app.document_bytes()),
        "jkalpha\nbeta\ngamma\n",
        "closed-picker j/k must insert text in ordinary editing mode"
    );

    let (mut modal_app, _modal_dir) = create_test_app("alpha\nbeta\ngamma\n");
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
    let modal_bytes = modal_app.document_bytes();
    assert_eq!(modal_app.cursor_row, 0);
    modal_app.handle_key(key_j);
    assert_eq!(
        modal_app.cursor_row, 1,
        "closed-picker j moves caret down in Modal Normal"
    );
    modal_app.handle_key(key_k);
    assert_eq!(
        modal_app.cursor_row, 0,
        "closed-picker k moves caret up in Modal Normal"
    );
    assert_eq!(modal_app.document_bytes(), modal_bytes);
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::try_lsp_definition_key (M-J: omit the "j" alias; M-K: map "k" to move_selection(true)/Down)
// traceability: untraced - r1121-661-definition-picker-j-k-step (DJK-01, #661): while the definition picker owns input, decoded j/k step next/previous identically to Down/Up with clamping and no wrapping across Press/Repeat and empty/single/three/long fixtures.
#[test]
fn djk_01_real_key_aliases_match_arrows() {
    for code in [KeyCode::Char('j'), KeyCode::Char('k')] {
        assert!(
            decode_key_opt(code, KeyModifiers::NONE, KeyEventKind::Release).is_none(),
            "KeyEventKind::Release for {code:?} must yield no decoded key"
        );
    }

    let mut doc = String::new();
    for idx in 0..14 {
        let _ = writeln!(doc, "fn target_{idx:02}() {{}}");
    }

    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let (mut alias_app, alias_dir) = create_test_app(&doc);
        let (mut arrow_app, arrow_dir) = create_test_app(&doc);
        seed_rich_editor(&mut alias_app);
        seed_rich_editor(&mut arrow_app);
        install_counted_picker(&mut alias_app, alias_dir.path(), 3);
        install_counted_picker(&mut arrow_app, arrow_dir.path(), 3);

        let key_j = decode_key(KeyCode::Char('j'), KeyModifiers::NONE, kind, "j");
        let key_k = decode_key(KeyCode::Char('k'), KeyModifiers::NONE, kind, "k");
        let key_down = decode_key(KeyCode::Down, KeyModifiers::NONE, kind, "down");
        let key_up = decode_key(KeyCode::Up, KeyModifiers::NONE, kind, "up");
        let before = snapshot(&alias_app);

        for (alias_key, arrow_key, expected) in [
            (&key_j, &key_down, 1usize),
            (&key_j, &key_down, 2usize),
            (&key_j, &key_down, 2usize),
            (&key_k, &key_up, 1usize),
            (&key_k, &key_up, 0usize),
            (&key_k, &key_up, 0usize),
            (&key_j, &key_down, 1usize),
        ] {
            assert_pair_step_matches(
                &mut alias_app,
                &mut arrow_app,
                alias_key,
                arrow_key,
                expected,
                &before,
            );
        }
    }

    for (count, steps) in [(0usize, 3usize), (1usize, 3usize), (12usize, 15usize)] {
        assert_boundary_clamping(&doc, count, steps);
    }
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::try_lsp_definition_key (M-OWNER: handle "j" before the lsp_picker_owns_input() ownership guard)
// traceability: untraced - r1121-661-definition-picker-j-k-step (DJK-02, #661): while no definition picker owns input, j/k retain ordinary editing, modal, higher-owner, and tiny-viewport behavior; navigation never loads a preview or mutates document state, and Enter/cancel/page/edge/reserved keys stay unchanged.
#[test]
fn djk_02_ownership_and_state_controls() {
    let key_j = decode_key(
        KeyCode::Char('j'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "j",
    );
    let key_k = decode_key(
        KeyCode::Char('k'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "k",
    );

    let doc = "first_target_line\nsecond_target_line\nthird_target_line\n";
    let (mut app, dir) = create_test_app(doc);
    seed_rich_editor(&mut app);
    install_counted_picker(&mut app, dir.path(), 3);

    app.handle_key(&key_j);
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 1);
    assert!(app
        .lsp_definition_overlay
        .as_ref()
        .unwrap()
        .preview_lines()
        .is_empty());

    assert_picker_other_keys_preserved(&mut app, &key_j, &key_k);

    install_counted_picker(&mut app, dir.path(), 3);
    app.handle_key(&key_j);
    assert_higher_owners_and_tiny_viewport(&mut app, &key_j, &key_k);

    assert_closed_picker_ordinary_and_modal_routes(&key_j, &key_k);
}
