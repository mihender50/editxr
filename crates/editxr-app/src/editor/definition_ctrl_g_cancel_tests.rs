//! Focused acceptance, no-action preservation, and owner-routing tests for
//! `Ctrl+G` cancellation in the LSP definition picker
//! (`R1074-661-DFCG-01`..`R1074-661-DFCG-03`, issue #661).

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
struct BufferSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    is_dirty: bool,
    resolved_path: PathBuf,
    cursor: (usize, usize),
    anchor: (Option<usize>, Option<usize>),
    history: editxr_document::History,
}

fn snapshot(app: &EditorApp) -> BufferSnapshot {
    let revision = app.editor_state.document.revision();
    let saved_revision = app.editor_state.document.saved_revision();
    BufferSnapshot {
        bytes: app.document_bytes(),
        revision,
        saved_revision,
        is_dirty: revision != saved_revision,
        resolved_path: app.session.resolved_path().to_path_buf(),
        cursor: (app.cursor_row, app.cursor_col),
        anchor: (app.selection_anchor_row, app.selection_anchor_col),
        history: app.editor_state.document.history().clone(),
    }
}

fn decode_ctrl_g(kind: KeyEventKind) -> Option<String> {
    let ev = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        kind,
    ));
    match decode_event(&ev) {
        Some(InputEvent::Key(key)) => Some(key),
        None => None,
        other => panic!("unexpected decoded event for Ctrl+G ({kind:?}): {other:?}"),
    }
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

// mutant: crates/editxr-app/src/editor.rs::EditorApp::try_lsp_definition_key (M1: ignore Ctrl+G while the LSP definition picker owns input instead of cancelling with Escape-equivalent cleanup)
// traceability: untraced - R1074-661-DFCG-01 (#661): while the LSP definition picker owns input, decoded Ctrl+G cancels it with Escape-equivalent cleanup across multi-target, singleton, and empty fixture states.
#[test]
fn r1074_661_dfcg_01_cancel() {
    let press_key = decode_ctrl_g(KeyEventKind::Press).expect("Ctrl+G press decodes");
    assert_eq!(press_key, "ctrl+g");
    let repeat_key = decode_ctrl_g(KeyEventKind::Repeat).expect("Ctrl+G repeat decodes");
    assert_eq!(repeat_key, "ctrl+g");
    assert!(
        decode_ctrl_g(KeyEventKind::Release).is_none(),
        "Ctrl+G release must be ignored by terminal decoder"
    );

    // 1. Multi-target definition picker with non-zero selection, active preview, and notification:
    // verify Ctrl+G matches Escape cleanup byte-for-byte.
    let (mut app_ctrl_g, dir_ctrl_g) =
        create_test_app("fn alpha() {}\nfn beta() {}\nfn gamma() {}\n");
    let (mut app_esc, dir_esc) = create_test_app("fn alpha() {}\nfn beta() {}\nfn gamma() {}\n");

    for (app, dir) in [(&mut app_ctrl_g, &dir_ctrl_g), (&mut app_esc, &dir_esc)] {
        let workspace_root = dir.path().canonicalize().unwrap();
        let doc_path = app.session.resolved_path().canonicalize().unwrap();
        let rev = app.editor_state.document.revision();
        let targets = vec![
            definition_target(&doc_path, 0, 3, 8),
            definition_target(&doc_path, 1, 3, 7),
            definition_target(&doc_path, 2, 3, 8),
        ];
        app.lsp_definition_overlay = Some(make_overlay(rev, &workspace_root, &doc_path, targets));
        app.handle_key("down");
        app.handle_key("enter");
        app.notification = Some("LSP definition preview status".to_owned());
        assert!(app.lsp_picker_owns_input());
        let ov = app.lsp_definition_overlay.as_ref().expect("picker is open");
        assert_eq!(ov.selected(), 1);
        assert!(!ov.preview_lines().is_empty());
    }

    let before_ctrl_g = snapshot(&app_ctrl_g);
    let before_esc = snapshot(&app_esc);

    app_ctrl_g.handle_key(&press_key);
    app_esc.handle_key("esc");

    assert!(
        app_ctrl_g.lsp_definition_overlay.is_none(),
        "Ctrl+G must close the open LSP definition picker"
    );
    assert!(
        app_ctrl_g.notification.is_none(),
        "Ctrl+G must clear notification like Escape"
    );
    assert!(!app_ctrl_g.lsp_picker_owns_input());
    assert_eq!(
        app_ctrl_g.lsp_definition_overlay.is_none(),
        app_esc.lsp_definition_overlay.is_none()
    );
    assert_eq!(app_ctrl_g.notification, app_esc.notification);
    assert_eq!(snapshot(&app_ctrl_g), before_ctrl_g);
    assert_eq!(snapshot(&app_esc), before_esc);
    assert_eq!(app_ctrl_g.document_bytes(), app_esc.document_bytes());

    // 2. Singleton and empty definition picker states cancelled via Repeat and Press.
    let workspace_root = dir_ctrl_g.path().canonicalize().unwrap();
    let doc_path = app_ctrl_g.session.resolved_path().canonicalize().unwrap();
    let rev = app_ctrl_g.editor_state.document.revision();

    for (count, key) in [(1usize, repeat_key.as_str()), (0usize, press_key.as_str())] {
        let targets: Vec<_> = (0..count)
            .map(|i| definition_target(&doc_path, u32::try_from(i).unwrap(), 0, 2))
            .collect();
        app_ctrl_g.lsp_definition_overlay =
            Some(make_overlay(rev, &workspace_root, &doc_path, targets));
        app_ctrl_g.notification = Some(format!("status-{count}"));
        assert!(app_ctrl_g.lsp_picker_owns_input());

        app_ctrl_g.handle_key(key);
        assert!(
            app_ctrl_g.lsp_definition_overlay.is_none(),
            "Ctrl+G must cancel definition picker with {count} target(s)"
        );
        assert!(
            app_ctrl_g.notification.is_none(),
            "Ctrl+G must clear notification with {count} target(s)"
        );
    }
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::try_lsp_definition_key (M2: route Ctrl+G to overlay.select / Enter preview action instead of cancelling without action)
// traceability: untraced - R1074-661-DFCG-02 (#661): cancelling the LSP definition picker with Ctrl+G preserves document bytes/revision, caret/selection, path/saved identity, dirty state, and undo/redo history without selecting or opening a definition.
#[test]
fn r1074_661_dfcg_02_no_action() {
    let (mut app, dir) = create_test_app("alpha\nbeta\ngamma\n");
    let other_path = dir.path().join("other.md");
    std::fs::write(&other_path, b"target_one\ntarget_two_preview_line\n").unwrap();
    let workspace_root = dir.path().canonicalize().unwrap();
    let doc_path = app.session.resolved_path().canonicalize().unwrap();
    let other_canonical = other_path.canonicalize().unwrap();

    // Establish non-trivial dirty document state with both undo and redo history and an active selection.
    app.handle_key("x");
    app.handle_key("y");
    app.handle_key("ctrl+z");
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);

    let before = snapshot(&app);
    assert!(before.is_dirty);
    assert!(before.history.can_undo());
    assert!(before.history.can_redo());
    let disk_doc_before = std::fs::read(&doc_path).unwrap();
    let disk_other_before = std::fs::read(&other_canonical).unwrap();

    let targets = vec![
        definition_target(&doc_path, 0, 0, 5),
        definition_target(&other_canonical, 1, 0, 10),
    ];
    let mut overlay = make_overlay(before.revision, &workspace_root, &doc_path, targets.clone());
    overlay.move_selection(true);
    assert_eq!(overlay.selected(), 1);
    assert!(overlay.preview_lines().is_empty());
    app.lsp_definition_overlay = Some(overlay);

    let ctrl_g = decode_ctrl_g(KeyEventKind::Press).expect("Ctrl+G press decodes");
    app.handle_key(&ctrl_g);

    if let Some(ov) = app.lsp_definition_overlay.as_ref() {
        assert!(
            ov.preview_lines().is_empty(),
            "Ctrl+G must not select or load a preview for the highlighted definition: {:?}",
            ov.preview_lines()
        );
    }
    assert!(
        app.lsp_definition_overlay.is_none(),
        "Ctrl+G must dismiss the definition picker instead of previewing or keeping it open"
    );
    assert!(app.notification.is_none());
    assert_eq!(
        snapshot(&app),
        before,
        "Ctrl+G cancellation must preserve document bytes, revision, saved revision, dirty state, path, caret, selection, and undo/redo history"
    );
    assert_eq!(std::fs::read(&doc_path).unwrap(), disk_doc_before);
    assert_eq!(std::fs::read(&other_canonical).unwrap(), disk_other_before);

    // Verify Enter and Ctrl+Q retain their distinct existing semantics on a re-opened picker.
    let mut overlay_after = make_overlay(before.revision, &workspace_root, &doc_path, targets);
    overlay_after.move_selection(true);
    app.lsp_definition_overlay = Some(overlay_after);
    assert!(
        !app.try_lsp_definition_key("ctrl+q"),
        "Ctrl+Q must pass through try_lsp_definition_key to the quit path"
    );
    app.handle_key("enter");
    let ov = app
        .lsp_definition_overlay
        .as_ref()
        .expect("Enter keeps definition picker open with loaded preview");
    assert_eq!(ov.selected(), 1);
    assert!(
        ov.preview_lines()
            .iter()
            .any(|line| line.contains("target_two_preview_line")),
        "Enter loads the highlighted target preview: {:?}",
        ov.preview_lines()
    );
    assert_eq!(snapshot(&app), before);
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::try_lsp_definition_key (M3: cancel on ordinary printable "g" while the definition picker owns input or steal Ctrl+G when closed/covered/undrawable)
// traceability: untraced - R1074-661-DFCG-03 (#661): when the definition picker owns input ordinary printable "g" does not cancel it, and when closed, covered by a higher-priority owner, or undrawable try_lsp_definition_key returns false and preserves prior routing.
#[test]
fn r1074_661_dfcg_03_owner_route() {
    let (mut app, dir) = create_test_app("alpha\nbeta\ngamma\n");
    let workspace_root = dir.path().canonicalize().unwrap();
    let doc_path = app.session.resolved_path().canonicalize().unwrap();

    // 1. When the definition picker is closed, try_lsp_definition_key returns false,
    // ordinary editor Ctrl+G retains its existing behavior (inserting a markdown image placeholder),
    // and printable "g" inserts into the document.
    assert!(app.lsp_definition_overlay.is_none());
    assert!(!app.try_lsp_definition_key("ctrl+g"));
    app.handle_key("ctrl+g");
    assert!(
        String::from_utf8_lossy(&app.document_bytes()).starts_with("![image](image.png)"),
        "ordinary editor Ctrl+G retains its existing image placeholder insertion when definition picker is closed"
    );
    app.handle_key("ctrl+z");
    assert_eq!(app.document_bytes(), b"alpha\nbeta\ngamma\n");
    app.handle_key("g");
    assert_eq!(app.document_bytes(), b"galpha\nbeta\ngamma\n");
    app.handle_key("ctrl+z");
    assert_eq!(app.document_bytes(), b"alpha\nbeta\ngamma\n");

    // 2. When the definition picker is open and owns input, ordinary printable "g" (and "G")
    // is consumed without cancelling the picker, changing selection, or editing the document (kills M3).
    let rev = app.editor_state.document.revision();
    let targets = vec![
        definition_target(&doc_path, 0, 0, 5),
        definition_target(&doc_path, 1, 0, 4),
    ];
    let mut overlay = make_overlay(rev, &workspace_root, &doc_path, targets);
    overlay.move_selection(true);
    assert_eq!(overlay.selected(), 1);
    app.lsp_definition_overlay = Some(overlay);
    assert!(app.lsp_picker_owns_input());
    let open_before = snapshot(&app);

    for key in ["g", "G"] {
        app.handle_key(key);
        let ov = app
            .lsp_definition_overlay
            .as_ref()
            .expect("printable key must not close the open definition picker");
        assert_eq!(ov.selected(), 1);
        assert!(ov.preview_lines().is_empty());
        assert_eq!(snapshot(&app), open_before);
    }

    // 3. When a higher-priority owner (Command Palette) is open above the definition picker,
    // try_lsp_definition_key("ctrl+g") returns false; "g" types into the palette query and
    // Ctrl+G cancels the palette while leaving the underlying definition picker open.
    app.open_command_palette();
    assert!(app.command_palette.is_open());
    assert!(!app.lsp_picker_owns_input());
    assert!(!app.try_lsp_definition_key("ctrl+g"));

    app.handle_key("g");
    assert_eq!(app.command_palette.query(), "g");
    assert_eq!(
        app.lsp_definition_overlay
            .as_ref()
            .expect("definition picker stays open under command palette")
            .selected(),
        1
    );

    app.handle_key("ctrl+g");
    assert!(
        app.lsp_definition_overlay.is_some(),
        "underlying definition picker remains open when command palette owns input"
    );
    app.command_palette.close();
    assert!(app.lsp_picker_owns_input());

    // 4. When another higher-priority modal (context menu) is open above the definition picker,
    // try_lsp_definition_key("ctrl+g") returns false and does not cancel the definition picker.
    app.open_context_menu(0, 0);
    assert!(app.context_menu.is_some());
    assert!(!app.lsp_picker_owns_input());
    assert!(!app.try_lsp_definition_key("ctrl+g"));
    app.handle_key("ctrl+g");
    assert!(
        app.lsp_definition_overlay.is_some(),
        "definition picker remains open when covered by a higher-priority modal"
    );
    app.context_menu = None;
    assert!(app.lsp_picker_owns_input());

    // 5. When the viewport is too small to draw the overlay, try_lsp_definition_key("ctrl+g")
    // returns false and leaves the definition picker untouched until viewport fits again.
    app.viewport = (9, 2);
    assert!(!app.lsp_picker_owns_input());
    assert!(!app.try_lsp_definition_key("ctrl+g"));
    assert_eq!(
        app.lsp_definition_overlay
            .as_ref()
            .expect("undrawable definition picker must not consume Ctrl+G")
            .selected(),
        1
    );

    app.viewport = (80, 24);
    assert!(app.lsp_picker_owns_input());
    app.handle_key("esc");
    assert!(app.lsp_definition_overlay.is_none());
    assert_eq!(snapshot(&app), open_before);
}
