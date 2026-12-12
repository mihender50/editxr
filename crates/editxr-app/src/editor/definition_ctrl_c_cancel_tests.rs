//! Focused acceptance, no-action preservation, and owner-routing tests for
//! `Ctrl+C` cancellation in the LSP definition picker
//! (`r1142-661-definition-picker-ctrl-c-cancel`, `DCC-01`..`DCC-03`, issue #661).

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_document::BufferRevision;
use editxr_terminal::decode_event;

use super::lsp_client::{
    file_uri_for, LspDefinitionOverlay, LspDefinitionResult, LspDefinitionTarget,
    LspSymbolsOverlay, LspSymbolsResult,
};
use super::tests::create_test_app;
use super::*;
use crate::cli::OpenOptions;
use crate::session::Session;
use crate::testutil::ScratchDir;

#[derive(Debug, Clone, PartialEq)]
struct BufferSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    is_dirty: bool,
    resolved_path: PathBuf,
    cursor: (usize, usize),
    anchor: (Option<usize>, Option<usize>),
    scroll: usize,
    history: editxr_document::History,
    clipboard: Option<String>,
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
        scroll: app.scroll_offset,
        history: app.editor_state.document.history().clone(),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
    }
}

fn decode_key_opt(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> Option<String> {
    let ev = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    match decode_event(&ev) {
        Some(InputEvent::Key(key)) => Some(key),
        None => None,
        other => panic!("unexpected decoded event for {code:?} ({kind:?}): {other:?}"),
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

// mutant: crates/editxr-app/src/editor.rs::EditorApp::try_lsp_definition_key (M1: omit the new "ctrl+c" alias so dcc_01_alias_matches_cancel fails its dismissed-picker assertion)
// traceability: untraced - r1142-661-definition-picker-ctrl-c-cancel (DCC-01, #661): while the definition picker is topmost and drawable, decoded ctrl+c Press or Repeat dismisses it identically to esc/ctrl+g across empty, singleton, and multi-target results, active selection, and loaded preview.
#[test]
fn dcc_01_alias_matches_cancel() {
    assert_eq!(
        decode_key_opt(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release
        ),
        None,
        "Ctrl+C Release must decode to None"
    );

    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let ctrl_c = decode_key_opt(KeyCode::Char('c'), KeyModifiers::CONTROL, kind)
            .expect("Ctrl+C Press/Repeat must decode");
        assert_eq!(ctrl_c, "ctrl+c");

        let esc = decode_key_opt(KeyCode::Esc, KeyModifiers::NONE, kind)
            .expect("Esc Press/Repeat must decode");
        assert_eq!(esc, "esc");

        let ctrl_g = decode_key_opt(KeyCode::Char('g'), KeyModifiers::CONTROL, kind)
            .expect("Ctrl+G Press/Repeat must decode");
        assert_eq!(ctrl_g, "ctrl+g");

        for target_count in [0usize, 1, 3] {
            for preload_preview in [false, true] {
                if preload_preview && target_count == 0 {
                    continue;
                }
                let build_case = || {
                    let (mut app, dir) =
                        create_test_app("fn alpha() {}\nfn beta() {}\nfn gamma() {}\n");
                    app.viewport = (80, 24);
                    app.clipboard.set_internal_buffer("seeded-clip");
                    let workspace_root = dir.path().canonicalize().unwrap();
                    let doc_path = app.session.resolved_path().canonicalize().unwrap();
                    let rev = app.editor_state.document.revision();
                    let targets: Vec<_> = (0..target_count)
                        .map(|idx| definition_target(&doc_path, u32::try_from(idx).unwrap(), 3, 7))
                        .collect();
                    app.lsp_definition_overlay =
                        Some(make_overlay(rev, &workspace_root, &doc_path, targets));
                    if target_count >= 2 {
                        app.handle_key("down");
                        assert_eq!(
                            app.lsp_definition_overlay
                                .as_ref()
                                .expect("picker open")
                                .selected(),
                            1,
                            "precondition: non-first target selected"
                        );
                    }
                    if preload_preview {
                        app.handle_key("enter");
                        assert!(
                            !app.lsp_definition_overlay
                                .as_ref()
                                .expect("picker open")
                                .preview_lines()
                                .is_empty(),
                            "precondition: Enter must load preview before cancel"
                        );
                    }
                    app.notification = Some(format!(
                        "LSP definition status count={target_count} preview={preload_preview}"
                    ));
                    assert!(app.lsp_picker_owns_input());
                    (app, dir)
                };

                let (mut via_ctrl_c, _dir_c) = build_case();
                let (mut via_esc, _dir_e) = build_case();
                let (mut via_ctrl_g, _dir_g) = build_case();

                let before_ctrl_c = snapshot(&via_ctrl_c);
                let before_esc = snapshot(&via_esc);
                let before_ctrl_g = snapshot(&via_ctrl_g);

                via_ctrl_c.handle_key(&ctrl_c);
                via_esc.handle_key(&esc);
                via_ctrl_g.handle_key(&ctrl_g);

                assert!(
                    via_ctrl_c.lsp_definition_overlay.is_none(),
                    "kind={kind:?} targets={target_count} preview={preload_preview}: Ctrl+C must dismiss the open definition picker"
                );
                assert!(
                    via_ctrl_c.notification.is_none(),
                    "kind={kind:?} targets={target_count} preview={preload_preview}: Ctrl+C must clear picker notification like Esc and Ctrl+G"
                );
                assert!(!via_ctrl_c.lsp_picker_owns_input());
                assert_eq!(
                    via_ctrl_c.lsp_definition_overlay.is_none(),
                    via_esc.lsp_definition_overlay.is_none()
                );
                assert_eq!(
                    via_ctrl_c.lsp_definition_overlay.is_none(),
                    via_ctrl_g.lsp_definition_overlay.is_none()
                );
                assert_eq!(via_ctrl_c.notification, via_esc.notification);
                assert_eq!(via_ctrl_c.notification, via_ctrl_g.notification);
                assert_eq!(snapshot(&via_ctrl_c), before_ctrl_c);
                assert_eq!(snapshot(&via_esc), before_esc);
                assert_eq!(snapshot(&via_ctrl_g), before_ctrl_g);
            }
        }
    }
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::try_lsp_definition_key (M2: select/preview/jump on "ctrl+c" instead of cancelling so dcc_02_state_and_no_action fails its no-preview/no-jump/state assertion)
// traceability: untraced - r1142-661-definition-picker-ctrl-c-cancel (DCC-02, #661): cancelling the definition picker with Ctrl+C preserves canonical bytes, buffer/saved revision, dirty state, full undo/redo history, caret/selection/scroll, clipboard, and unrelated LSP state without target selection or preview loading.
#[test]
fn dcc_02_state_and_no_action() {
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let (mut app, dir) = create_test_app("alpha Café\nbeta λ\ngamma\n");
        let other_path = dir.path().join("other.md");
        std::fs::write(&other_path, b"target_one\ntarget_two_preview_line\n").unwrap();
        let workspace_root = dir.path().canonicalize().unwrap();
        let doc_path = app.session.resolved_path().canonicalize().unwrap();
        let other_canonical = other_path.canonicalize().unwrap();

        // Establish dirty document state with both undo and redo entries, active selection, scroll, and seeded clipboard.
        app.handle_key("x");
        app.handle_key("y");
        app.handle_key("ctrl+z");
        app.cursor_row = 1;
        app.cursor_col = 3;
        app.selection_anchor_row = Some(0);
        app.selection_anchor_col = Some(1);
        app.scroll_offset = 2;
        app.clipboard.set_internal_buffer("seed-clipboard-value");
        app.lsp_synced_revision = app.editor_state.document.revision();
        app.lsp_active_path = Some(doc_path.clone());

        let before = snapshot(&app);
        assert!(before.is_dirty, "precondition: document is dirty");
        assert!(
            before.history.can_undo(),
            "precondition: undo history non-empty"
        );
        assert!(
            before.history.can_redo(),
            "precondition: redo history non-empty"
        );
        assert_eq!(
            before.clipboard.as_deref(),
            Some("seed-clipboard-value"),
            "precondition: clipboard seeded"
        );
        let disk_doc_before = std::fs::read(&doc_path).unwrap();
        let disk_other_before = std::fs::read(&other_canonical).unwrap();

        let targets = vec![
            definition_target(&doc_path, 0, 0, 5),
            definition_target(&other_canonical, 1, 0, 10),
        ];
        let mut overlay = make_overlay(before.revision, &workspace_root, &doc_path, targets);
        overlay.move_selection(true);
        assert_eq!(overlay.selected(), 1);
        assert!(overlay.preview_lines().is_empty());
        app.lsp_definition_overlay = Some(overlay);
        app.notification = Some("2 definition targets".to_owned());

        let ctrl_c = decode_key_opt(KeyCode::Char('c'), KeyModifiers::CONTROL, kind)
            .expect("Ctrl+C Press/Repeat decodes");
        app.handle_key(&ctrl_c);

        if let Some(ov) = app.lsp_definition_overlay.as_ref() {
            assert!(
                ov.preview_lines().is_empty(),
                "kind={kind:?}: Ctrl+C must not select a target or load a preview: {:?}",
                ov.preview_lines()
            );
        }
        assert!(
            app.lsp_definition_overlay.is_none(),
            "kind={kind:?}: Ctrl+C must dismiss the definition picker without previewing or jumping"
        );
        assert!(
            app.notification.is_none(),
            "kind={kind:?}: Ctrl+C must clear picker notification"
        );
        assert_eq!(
            snapshot(&app),
            before,
            "kind={kind:?}: Ctrl+C must preserve canonical bytes, revision, saved_revision, dirty state, path, caret, selection, scroll, undo/redo history, and clipboard"
        );
        assert_eq!(
            app.lsp_synced_revision, before.revision,
            "kind={kind:?}: unrelated LSP synced revision must be preserved"
        );
        assert_eq!(
            app.lsp_active_path.as_deref(),
            Some(doc_path.as_path()),
            "kind={kind:?}: unrelated LSP active path must be preserved"
        );
        assert_eq!(std::fs::read(&doc_path).unwrap(), disk_doc_before);
        assert_eq!(std::fs::read(&other_canonical).unwrap(), disk_other_before);
    }
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::try_lsp_definition_key (M3: handle "ctrl+c" before the !self.lsp_picker_owns_input() input-ownership guard so dcc_03_controls_and_routing fails its hidden/shielded-picker route assertion)
// traceability: untraced - r1142-661-definition-picker-ctrl-c-cancel (DCC-03, #661): when the definition picker does not own input, try_lsp_definition_key returns false and preserves normal selection copy and higher-priority owners; when it owns input, printable c/C stays swallowed and existing navigation, Enter, cancel, and Ctrl+Q retain their guards.
#[allow(clippy::too_many_lines)]
#[test]
fn dcc_03_controls_and_routing() {
    let ctrl_c_press = decode_key_opt(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    )
    .expect("Ctrl+C press decodes");
    let ctrl_c_repeat = decode_key_opt(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Repeat,
    )
    .expect("Ctrl+C repeat decodes");
    assert_eq!(ctrl_c_press, "ctrl+c");
    assert_eq!(ctrl_c_repeat, "ctrl+c");

    // 1. Closed picker Ctrl+C retains normal selection copy, and repeated Ctrl+C after picker dismissal
    // follows normal routing (first Ctrl+C dismisses picker without copying; second Ctrl+C copies selection).
    {
        let (mut app, dir) = create_test_app("alpha\nbeta\ngamma\n");
        app.viewport = (80, 24);
        let workspace_root = dir.path().canonicalize().unwrap();
        let doc_path = app.session.resolved_path().canonicalize().unwrap();
        let rev = app.editor_state.document.revision();

        app.cursor_row = 0;
        app.cursor_col = 5;
        app.selection_anchor_row = Some(0);
        app.selection_anchor_col = Some(0);
        app.clipboard.set_internal_buffer("before-dismiss");

        let targets = vec![
            definition_target(&doc_path, 0, 0, 5),
            definition_target(&doc_path, 1, 0, 4),
        ];
        app.lsp_definition_overlay = Some(make_overlay(rev, &workspace_root, &doc_path, targets));
        assert!(app.lsp_picker_owns_input());

        // First Ctrl+C dismisses the picker without copying the active selection.
        app.handle_key(&ctrl_c_press);
        assert!(app.lsp_definition_overlay.is_none());
        assert_eq!(
            app.clipboard.internal_buffer(),
            Some("before-dismiss"),
            "first Ctrl+C while picker owns input must dismiss without copying selection"
        );

        // Second Ctrl+C with picker closed returns false from try_lsp_definition_key and copies the selection.
        assert!(!app.try_lsp_definition_key(&ctrl_c_press));
        assert!(!app.try_lsp_definition_key(&ctrl_c_repeat));
        app.handle_key(&ctrl_c_press);
        assert_eq!(
            app.clipboard.internal_buffer(),
            Some("alpha"),
            "second Ctrl+C after dismissal must follow normal closed-picker selection copy routing"
        );
    }

    // 2. While picker owns input, printable 'c', 'C', and Ctrl+Shift+C are swallowed without dismissing or editing.
    {
        let (mut app, dir) = create_test_app("alpha\nbeta\ngamma\n");
        app.viewport = (80, 24);
        let workspace_root = dir.path().canonicalize().unwrap();
        let doc_path = app.session.resolved_path().canonicalize().unwrap();
        let rev = app.editor_state.document.revision();
        let targets = vec![
            definition_target(&doc_path, 0, 0, 5),
            definition_target(&doc_path, 1, 0, 4),
        ];
        let mut overlay = make_overlay(rev, &workspace_root, &doc_path, targets);
        overlay.move_selection(true);
        app.lsp_definition_overlay = Some(overlay);
        let before = snapshot(&app);

        for (code, mods, expected) in [
            (KeyCode::Char('c'), KeyModifiers::NONE, "c"),
            (KeyCode::Char('C'), KeyModifiers::SHIFT, "C"),
            (
                KeyCode::Char('c'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
                "ctrl+shift+c",
            ),
        ] {
            let key = decode_key_opt(code, mods, KeyEventKind::Press).expect("key decodes");
            assert_eq!(key, expected);
            app.handle_key(&key);
            let ov = app
                .lsp_definition_overlay
                .as_ref()
                .expect("non-Ctrl+C c/C key must not dismiss definition picker");
            assert_eq!(ov.selected(), 1);
            assert!(ov.preview_lines().is_empty());
            assert_eq!(snapshot(&app), before);
        }
    }

    // 3. Undersized viewport and higher-priority overlays/modals retain their existing ownership
    // and try_lsp_definition_key("ctrl+c") returns false without dismissing the shielded definition picker.
    let make_shielded_app = || {
        let (mut app, dir) = create_test_app("alpha\nbeta\ngamma\n");
        app.viewport = (80, 24);
        let workspace_root = dir.path().canonicalize().unwrap();
        let doc_path = app.session.resolved_path().canonicalize().unwrap();
        let rev = app.editor_state.document.revision();
        let targets = vec![
            definition_target(&doc_path, 0, 0, 5),
            definition_target(&doc_path, 1, 0, 4),
        ];
        let mut overlay = make_overlay(rev, &workspace_root, &doc_path, targets);
        overlay.move_selection(true);
        app.lsp_definition_overlay = Some(overlay);
        assert!(app.lsp_picker_owns_input());
        (app, dir)
    };

    // 3a. Undersized viewport (9, 2)
    {
        let (mut app, _dir) = make_shielded_app();
        app.viewport = (9, 2);
        assert!(!app.lsp_picker_owns_input());
        assert!(
            !app.try_lsp_definition_key("ctrl+c"),
            "undersized definition picker must not consume Ctrl+C"
        );
        assert_eq!(
            app.lsp_definition_overlay
                .as_ref()
                .expect("undersized definition picker stays open")
                .selected(),
            1
        );
    }

    // 3b. Outline overlay (LspSymbolsOverlay) above definition picker
    {
        let (mut app, _dir) = make_shielded_app();
        app.lsp_symbols_overlay = Some(LspSymbolsOverlay::new(LspSymbolsResult {
            revision: app.editor_state.document.revision(),
            symbols: Vec::new(),
            truncated: false,
        }));
        assert!(!app.lsp_picker_owns_input());
        assert!(
            !app.try_lsp_definition_key("ctrl+c"),
            "outline picker above definition picker must block definition picker Ctrl+C"
        );
        assert!(
            app.lsp_definition_overlay.is_some(),
            "shielded definition picker remains open under outline picker"
        );
    }

    // 3c. Command palette above definition picker
    {
        let (mut app, _dir) = make_shielded_app();
        app.open_command_palette();
        assert!(app.command_palette.is_open());
        assert!(!app.lsp_picker_owns_input());
        assert!(
            !app.try_lsp_definition_key("ctrl+c"),
            "command palette must block definition picker Ctrl+C"
        );
        app.handle_key("ctrl+c");
        assert!(
            !app.command_palette.is_open(),
            "Ctrl+C closes the topmost command palette first"
        );
        assert!(
            app.lsp_definition_overlay.is_some(),
            "shielded definition picker remains open under command palette"
        );
    }

    // 3d. Git diff overlay above definition picker
    {
        let (mut app, _dir) = make_shielded_app();
        app.open_git_diff_view();
        assert!(app.is_git_diff_view_open());
        assert!(!app.lsp_picker_owns_input());
        assert!(
            !app.try_lsp_definition_key("ctrl+c"),
            "Git diff overlay must block definition picker Ctrl+C"
        );
        app.handle_key("ctrl+c");
        assert!(
            !app.is_git_diff_view_open(),
            "Ctrl+C closes the topmost Git diff overlay first"
        );
        assert!(
            app.lsp_definition_overlay.is_some(),
            "shielded definition picker remains open under Git diff overlay"
        );
    }

    // 3e. Context menu above definition picker
    {
        let (mut app, _dir) = make_shielded_app();
        app.open_context_menu(0, 0);
        assert!(app.context_menu.is_some());
        assert!(!app.lsp_picker_owns_input());
        assert!(
            !app.try_lsp_definition_key("ctrl+c"),
            "context menu must block definition picker Ctrl+C"
        );
        app.handle_key("ctrl+c");
        assert!(
            app.context_menu.is_none(),
            "Ctrl+C closes the topmost context menu first"
        );
        assert!(
            app.lsp_definition_overlay.is_some(),
            "shielded definition picker remains open under context menu"
        );
    }

    // 3f. Trust prompt above definition picker
    {
        let dir = ScratchDir::new("dcc-trust-prompt");
        std::fs::create_dir_all(dir.path().join(".editxr")).unwrap();
        dir.write(".editxr/config.toml", b"tab_width = 7\n");
        let path = dir.write("test.md", b"alpha\nbeta\n");
        let (session, document) = Session::open(&path).unwrap();
        let options = OpenOptions {
            path: path.clone(),
            readonly: false,
            line: None,
            workspace_root: None,
        };
        let mut app = EditorApp::new_with_startup_inputs(session, &document, &options, None, None);
        app.viewport = (80, 24);
        assert!(app.trust_prompt_active());
        let workspace_root = dir.path().canonicalize().unwrap();
        let doc_path = path.canonicalize().unwrap();
        app.lsp_definition_overlay = Some(make_overlay(
            app.editor_state.document.revision(),
            &workspace_root,
            &doc_path,
            vec![definition_target(&doc_path, 0, 0, 5)],
        ));
        assert!(!app.lsp_picker_owns_input());
        assert!(
            !app.try_lsp_definition_key("ctrl+c"),
            "trust prompt must block definition picker Ctrl+C"
        );
        app.handle_key("ctrl+c");
        assert!(
            !app.trust_prompt_active(),
            "Ctrl+C declines the topmost trust prompt first"
        );
        assert!(
            app.lsp_definition_overlay.is_some(),
            "shielded definition picker remains open under trust prompt"
        );
    }

    // 3g. Dirty-exit modal above definition picker
    {
        let (mut app, _dir) = make_shielded_app();
        app.lsp_definition_overlay = None;
        app.handle_key("x");
        app.handle_key("ctrl+q");
        assert!(matches!(app.exit_phase, ExitPhase::DirtyExit(_)));
        let doc_path = app.session.resolved_path().canonicalize().unwrap();
        app.lsp_definition_overlay = Some(make_overlay(
            app.editor_state.document.revision(),
            doc_path.parent().unwrap(),
            &doc_path,
            vec![definition_target(&doc_path, 0, 0, 5)],
        ));
        assert!(!app.lsp_picker_owns_input());
        assert!(
            !app.try_lsp_definition_key("ctrl+c"),
            "dirty-exit modal must block definition picker Ctrl+C"
        );
        app.handle_key("ctrl+c");
        assert!(
            !matches!(app.exit_phase, ExitPhase::DirtyExit(_)),
            "Ctrl+C cancels the topmost dirty-exit modal first"
        );
        assert!(
            app.lsp_definition_overlay.is_some(),
            "shielded definition picker remains open under dirty-exit modal"
        );
    }

    // 3h. Recovery diagnostic modal above definition picker
    {
        let (mut app, _dir) = make_shielded_app();
        app.recovery_diagnostic = Some("recovery diagnostic fixture".to_owned());
        assert!(!app.lsp_picker_owns_input());
        assert!(
            !app.try_lsp_definition_key("ctrl+c"),
            "recovery modal must block definition picker Ctrl+C"
        );
        assert!(
            app.lsp_definition_overlay.is_some(),
            "shielded definition picker remains open under recovery modal"
        );
    }

    // 3i. Image modal above definition picker
    {
        let (mut app, _dir) = make_shielded_app();
        super::image_generation::enable_generation_for_test(&mut app);
        app.start_image_generation();
        assert!(app.image_generation.modal());
        assert!(!app.lsp_picker_owns_input());
        assert!(
            !app.try_lsp_definition_key("ctrl+c"),
            "image modal must block definition picker Ctrl+C"
        );
        app.handle_key("ctrl+c");
        assert!(
            !app.image_generation.modal(),
            "Ctrl+C dismisses the topmost image modal first"
        );
        assert!(
            app.lsp_definition_overlay.is_some(),
            "shielded definition picker remains open under image modal"
        );
    }

    // 4. Existing navigation, Enter, Esc, Ctrl+G, and Ctrl+Q remain intact when picker owns input.
    {
        let (mut app, dir) = create_test_app("fn one() {}\nfn two() {}\nfn three() {}\n");
        app.viewport = (80, 24);
        let workspace_root = dir.path().canonicalize().unwrap();
        let doc_path = app.session.resolved_path().canonicalize().unwrap();
        let rev = app.editor_state.document.revision();
        let targets = vec![
            definition_target(&doc_path, 0, 3, 6),
            definition_target(&doc_path, 1, 3, 6),
            definition_target(&doc_path, 2, 3, 8),
        ];
        app.lsp_definition_overlay = Some(make_overlay(rev, &workspace_root, &doc_path, targets));
        assert!(app.lsp_picker_owns_input());

        assert!(
            !app.try_lsp_definition_key("ctrl+q"),
            "Ctrl+Q must always bypass try_lsp_definition_key"
        );

        app.handle_key("down");
        assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 1);
        app.handle_key("j");
        assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 2);
        app.handle_key("up");
        assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 1);
        app.handle_key("k");
        assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 0);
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

        app.handle_key("enter");
        assert!(
            !app.lsp_definition_overlay
                .as_ref()
                .unwrap()
                .preview_lines()
                .is_empty(),
            "Enter must still load preview for the selected target"
        );

        app.handle_key("ctrl+q");
        assert!(
            app.should_quit(),
            "Ctrl+Q on clean document with open definition picker must still trigger quit"
        );
    }
}
