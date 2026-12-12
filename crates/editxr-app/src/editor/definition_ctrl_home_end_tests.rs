//! DPCE-01..03 (`r1104-661-definition-picker-ctrl-home-end`, issue #661):
//! While the visible LSP definition picker owns input, decoded `Ctrl+Home` and
//! `Ctrl+End` (`Press` and `Repeat`) select the first and last target identically
//! to `Home` and `End` without opening a target or closing the picker, while
//! preserving document/clipboard/history state and existing closed/shielded routing.
#![allow(clippy::too_many_lines)]

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_document::BufferRevision;
use editxr_terminal::decode_event;

use super::lsp_client::{
    file_uri_for, LspDefinitionOverlay, LspDefinitionResult, LspDefinitionTarget,
};
use super::tests::create_test_app;
use super::{EditorApp, InputEvent};

#[derive(Debug, Clone, PartialEq, Eq)]
struct BufferSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    is_dirty: bool,
    resolved_path: PathBuf,
    cursor: (usize, usize),
    anchor: (Option<usize>, Option<usize>),
    clipboard: Option<String>,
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
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        history: app.editor_state.document.history().clone(),
    }
}

fn decoded_key(
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
    expected: &str,
) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    let Some(InputEvent::Key(name)) = decode_event(&event) else {
        panic!("expected decode_event to produce InputEvent::Key for {expected}");
    };
    assert_eq!(name, expected);
    name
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
        definition_target(doc_path, 0, 3, 12),
        definition_target(doc_path, 1, 3, 12),
        definition_target(doc_path, 2, 3, 12),
    ]
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::try_lsp_definition_key (M1: omit "ctrl+home"/"ctrl+end" from the "home"/"end" arms; M2: swap "ctrl+home" and "ctrl+end" or trigger preview selection instead of edge navigation).
// traceability: untraced - DPCE-01 (#661) while the visible LSP definition picker owns input, decoded Ctrl+Home and Ctrl+End (Press and Repeat) select the first and last target identically to Home and End across three-target, single-target, empty, and tiny-viewport states, and Enter previews the newly selected edge target.
#[test]
fn dpce_01_alias_matches_existing_action() {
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
            "KeyEventKind::Release for {code:?} {modifiers:?} must decode to None"
        );
    }

    let doc = "fn alpha_初() {}\nfn beta_café() {}\nfn gamma_終() {}\n";

    // 1. Three targets starting in the middle (selected == 1): Press and Repeat parity against Home/End.
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let ctrl_home = decoded_key(KeyCode::Home, KeyModifiers::CONTROL, kind, "ctrl+home");
        let ctrl_end = decoded_key(KeyCode::End, KeyModifiers::CONTROL, kind, "ctrl+end");
        let home = decoded_key(KeyCode::Home, KeyModifiers::NONE, kind, "home");
        let end = decoded_key(KeyCode::End, KeyModifiers::NONE, kind, "end");
        let down = decoded_key(KeyCode::Down, KeyModifiers::NONE, kind, "down");

        let (mut ctrl_app, dir_ctrl) = create_test_app(doc);
        let (mut plain_app, _dir_plain) = create_test_app(doc);
        ctrl_app.clipboard.set_internal_buffer("seeded-clip");
        plain_app.clipboard.set_internal_buffer("seeded-clip");

        let shared_root = dir_ctrl.path().canonicalize().unwrap();
        let shared_path = ctrl_app.session.resolved_path().canonicalize().unwrap();
        for app in [&mut ctrl_app, &mut plain_app] {
            let rev = app.editor_state.document.revision();
            app.lsp_definition_overlay = Some(make_overlay(
                rev,
                &shared_root,
                &shared_path,
                three_targets(&shared_path),
            ));
            app.handle_key(&down);
            assert!(app.lsp_picker_owns_input());
            assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 1);
        }

        let before_ctrl = snapshot(&ctrl_app);

        for (ck, pk, expected_idx, expected_row_marker) in [
            (&ctrl_end, &end, 2usize, "> L3:C4 "),
            (&ctrl_end, &end, 2usize, "> L3:C4 "),
            (&ctrl_home, &home, 0usize, "> L1:C4 "),
            (&ctrl_home, &home, 0usize, "> L1:C4 "),
            (&ctrl_end, &end, 2usize, "> L3:C4 "),
            (&ctrl_home, &home, 0usize, "> L1:C4 "),
        ] {
            ctrl_app.handle_key(ck);
            plain_app.handle_key(pk);

            let ctrl_ov = ctrl_app
                .lsp_definition_overlay
                .as_ref()
                .expect("definition picker must stay open after Ctrl+Home/Ctrl+End");
            let plain_ov = plain_app
                .lsp_definition_overlay
                .as_ref()
                .expect("definition picker must stay open after Home/End");

            assert_eq!(
                ctrl_ov.selected(),
                expected_idx,
                "{ck} ({kind:?}) must select index {expected_idx}"
            );
            assert_eq!(ctrl_ov.selected(), plain_ov.selected());
            assert!(
                ctrl_ov.preview_lines().is_empty(),
                "{ck} ({kind:?}) must not load a target preview before Enter"
            );
            assert_eq!(ctrl_ov.render_lines(), plain_ov.render_lines());
            assert!(
                ctrl_ov.render_lines()[expected_idx + 1].starts_with(expected_row_marker),
                "unexpected render_lines for {ck}: {:?}",
                ctrl_ov.render_lines()
            );
            assert_eq!(snapshot(&ctrl_app), before_ctrl);
        }
    }

    // 2. Enter after Ctrl+End and after Ctrl+Home loads the highlighted last and first target previews identically to End/Home.
    let ctrl_home = decoded_key(
        KeyCode::Home,
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+home",
    );
    let ctrl_end = decoded_key(
        KeyCode::End,
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+end",
    );
    let home = decoded_key(
        KeyCode::Home,
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "home",
    );
    let end = decoded_key(KeyCode::End, KeyModifiers::NONE, KeyEventKind::Press, "end");
    let enter = decoded_key(
        KeyCode::Enter,
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "enter",
    );

    for (alias_key, ref_key, expected_idx, expected_snippet) in [
        (&ctrl_end, &end, 2usize, "fn gamma_終() {}"),
        (&ctrl_home, &home, 0usize, "fn alpha_初() {}"),
    ] {
        let (mut alias_app, dir_a) = create_test_app(doc);
        let (mut ref_app, _dir_r) = create_test_app(doc);
        let shared_root = dir_a.path().canonicalize().unwrap();
        let shared_path = alias_app.session.resolved_path().canonicalize().unwrap();
        for app in [&mut alias_app, &mut ref_app] {
            let rev = app.editor_state.document.revision();
            let mut ov = make_overlay(rev, &shared_root, &shared_path, three_targets(&shared_path));
            ov.move_selection(true);
            assert_eq!(ov.selected(), 1);
            app.lsp_definition_overlay = Some(ov);
        }

        alias_app.handle_key(alias_key);
        ref_app.handle_key(ref_key);
        alias_app.handle_key(&enter);
        ref_app.handle_key(&enter);

        let alias_ov = alias_app
            .lsp_definition_overlay
            .as_ref()
            .expect("Enter keeps definition picker open with preview");
        let ref_ov = ref_app
            .lsp_definition_overlay
            .as_ref()
            .expect("Enter keeps definition picker open with preview");
        assert_eq!(alias_ov.selected(), expected_idx);
        assert_eq!(alias_ov.selected(), ref_ov.selected());
        assert_eq!(alias_ov.preview_lines(), ref_ov.preview_lines());
        assert!(
            alias_ov
                .preview_lines()
                .iter()
                .any(|line| line.contains(expected_snippet)),
            "expected preview after {alias_key} + Enter to contain {expected_snippet:?}, got {:?}",
            alias_ov.preview_lines()
        );
    }

    // 3. Zero-target (0), single-target (1), and tiny viewport (9, 2) parity against Home/End.
    let (mut ctrl_edge, ctrl_dir) = create_test_app(doc);
    let (mut plain_edge, _plain_dir) = create_test_app(doc);
    let edge_root = ctrl_dir.path().canonicalize().unwrap();
    let edge_path = ctrl_edge.session.resolved_path().canonicalize().unwrap();
    let ctrl_rev = ctrl_edge.editor_state.document.revision();
    let plain_rev = plain_edge.editor_state.document.revision();

    for count in [0usize, 1usize] {
        let targets: Vec<_> = (0..count)
            .map(|i| definition_target(&edge_path, u32::try_from(i).unwrap(), 0, 2))
            .collect();
        ctrl_edge.lsp_definition_overlay = Some(make_overlay(
            ctrl_rev,
            &edge_root,
            &edge_path,
            targets.clone(),
        ));
        plain_edge.lsp_definition_overlay =
            Some(make_overlay(plain_rev, &edge_root, &edge_path, targets));

        for (ck, pk) in [(&ctrl_end, &end), (&ctrl_home, &home)] {
            ctrl_edge.handle_key(ck);
            plain_edge.handle_key(pk);
            assert_eq!(
                ctrl_edge
                    .lsp_definition_overlay
                    .as_ref()
                    .unwrap()
                    .selected(),
                0
            );
            assert_eq!(
                ctrl_edge
                    .lsp_definition_overlay
                    .as_ref()
                    .unwrap()
                    .render_lines(),
                plain_edge
                    .lsp_definition_overlay
                    .as_ref()
                    .unwrap()
                    .render_lines()
            );
        }
    }

    // Tiny viewport (9, 2): picker does not own input; Ctrl+Home/Ctrl+End match Home/End by leaving selected == 1 untouched.
    let mut ctrl_overlay =
        make_overlay(ctrl_rev, &edge_root, &edge_path, three_targets(&edge_path));
    let mut plain_overlay =
        make_overlay(plain_rev, &edge_root, &edge_path, three_targets(&edge_path));
    ctrl_overlay.move_selection(true);
    plain_overlay.move_selection(true);
    ctrl_edge.lsp_definition_overlay = Some(ctrl_overlay);
    plain_edge.lsp_definition_overlay = Some(plain_overlay);
    ctrl_edge.viewport = (9, 2);
    plain_edge.viewport = (9, 2);
    assert!(!ctrl_edge.lsp_picker_owns_input());

    for (ck, pk) in [(&ctrl_end, &end), (&ctrl_home, &home)] {
        ctrl_edge.handle_key(ck);
        plain_edge.handle_key(pk);
        assert_eq!(
            ctrl_edge
                .lsp_definition_overlay
                .as_ref()
                .unwrap()
                .selected(),
            1
        );
        assert_eq!(
            ctrl_edge
                .lsp_definition_overlay
                .as_ref()
                .unwrap()
                .selected(),
            plain_edge
                .lsp_definition_overlay
                .as_ref()
                .unwrap()
                .selected()
        );
    }
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::try_lsp_definition_key (M3: evaluate "ctrl+home" or "ctrl+end" before the !self.lsp_picker_owns_input() guard or mutate document/clipboard/history state).
// traceability: untraced - DPCE-02 and DPCE-03 (#661) Ctrl+Home and Ctrl+End preserve document bytes, revisions, dirty state, caret, selection, path, seeded clipboard, and full History, and preserve existing routing when the picker is closed, shielded by a higher-priority owner, or undrawable.
#[test]
fn dpce_02_controls_preserve_state_and_routing() {
    // Non-vacuous History inequality control.
    let (mut hist_a, _da) = create_test_app("alpha\n");
    let (mut hist_b, _db) = create_test_app("alpha\n");
    for key in ["x", "!", "ctrl+z"] {
        hist_a.handle_key(key);
    }
    for key in ["x", "?", "ctrl+z"] {
        hist_b.handle_key(key);
    }
    assert_ne!(snapshot(&hist_a).history, snapshot(&hist_b).history);

    let ctrl_home = decoded_key(
        KeyCode::Home,
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+home",
    );
    let ctrl_end = decoded_key(
        KeyCode::End,
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+end",
    );

    // 1. Closed picker: try_lsp_definition_key returns false and ordinary buffer-start / buffer-end motion works.
    let (mut closed_app, _dir_closed) = create_test_app("alpha\nbeta\ngamma");
    let _ = closed_app.render_frame(80, 24);
    if !closed_app.raw_view {
        closed_app.handle_key("ctrl+r");
    }
    closed_app.cursor_row = 1;
    closed_app.cursor_col = 2;
    closed_app.selection_anchor_row = Some(0);
    closed_app.selection_anchor_col = Some(1);
    assert!(!closed_app.try_lsp_definition_key(&ctrl_home));
    assert!(!closed_app.try_lsp_definition_key(&ctrl_end));

    closed_app.handle_key(&ctrl_end);
    assert_eq!((closed_app.cursor_row, closed_app.cursor_col), (2, 5));
    assert_eq!(closed_app.selection_range(), None);

    closed_app.selection_anchor_row = Some(1);
    closed_app.selection_anchor_col = Some(1);
    closed_app.handle_key(&ctrl_home);
    assert_eq!((closed_app.cursor_row, closed_app.cursor_col), (0, 0));
    assert_eq!(closed_app.selection_range(), None);

    // 2. Open picker with dirty Unicode document, undo+redo history, active selection, and seeded clipboard:
    // shielded by CommandPalette, context_menu, and tiny viewport (kills M3).
    let (mut app, dir) = create_test_app("fn alpha_初() {}\nfn beta_café() {}\nfn gamma_終() {}\n");
    let workspace_root = dir.path().canonicalize().unwrap();
    let doc_path = app.session.resolved_path().canonicalize().unwrap();
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.clipboard.set_internal_buffer("seeded-clip-café");

    let rev = app.editor_state.document.revision();
    let mut overlay = make_overlay(rev, &workspace_root, &doc_path, three_targets(&doc_path));
    overlay.move_selection(true);
    assert_eq!(overlay.selected(), 1);
    app.lsp_definition_overlay = Some(overlay);
    assert!(app.lsp_picker_owns_input());
    let before = snapshot(&app);
    assert!(before.is_dirty);
    assert!(before.history.can_undo());
    assert!(before.history.can_redo());

    // Printable keys ("a", "h", "e") while picker owns input are swallowed without closing or moving selection.
    for key in ["a", "h", "e"] {
        app.handle_key(key);
        let ov = app.lsp_definition_overlay.as_ref().unwrap();
        assert_eq!(ov.selected(), 1);
        assert!(ov.preview_lines().is_empty());
        assert_eq!(snapshot(&app), before);
    }

    // Higher-priority owner: CommandPalette shields the open definition picker.
    app.open_command_palette();
    app.command_palette.set_query("save");
    assert!(!app.lsp_picker_owns_input());
    assert!(!app.try_lsp_definition_key(&ctrl_home));
    assert!(!app.try_lsp_definition_key(&ctrl_end));
    app.handle_key(&ctrl_end);
    app.handle_key(&ctrl_home);
    assert_eq!(
        app.lsp_definition_overlay.as_ref().unwrap().selected(),
        1,
        "CommandPalette must shield open definition picker from Ctrl+Home and Ctrl+End"
    );
    app.command_palette.close();
    assert!(app.lsp_picker_owns_input());
    assert_eq!(snapshot(&app), before);

    // Higher-priority owner: context_menu shields the open definition picker.
    app.open_context_menu(0, 0);
    assert!(app.context_menu.is_some());
    assert!(!app.lsp_picker_owns_input());
    assert!(!app.try_lsp_definition_key(&ctrl_home));
    assert!(!app.try_lsp_definition_key(&ctrl_end));
    app.handle_key(&ctrl_end);
    app.handle_key(&ctrl_home);
    assert_eq!(
        app.lsp_definition_overlay.as_ref().unwrap().selected(),
        1,
        "context_menu must shield open definition picker from Ctrl+Home and Ctrl+End"
    );
    app.context_menu = None;
    assert!(app.lsp_picker_owns_input());
    assert_eq!(snapshot(&app), before);

    // Tiny viewport (9, 2): !lsp_picker_owns_input() refuses Ctrl+Home and Ctrl+End in try_lsp_definition_key.
    app.viewport = (9, 2);
    assert!(!app.lsp_picker_owns_input());
    assert!(!app.try_lsp_definition_key(&ctrl_home));
    assert!(!app.try_lsp_definition_key(&ctrl_end));
    assert_eq!(
        app.lsp_definition_overlay.as_ref().unwrap().selected(),
        1,
        "tiny viewport must not advance definition picker selection on Ctrl+Home/Ctrl+End"
    );
    app.viewport = (80, 24);
    assert!(app.lsp_picker_owns_input());
    assert_eq!(snapshot(&app), before);

    // Ctrl+Q passes through try_lsp_definition_key; existing Up/Down/Home/End/PageUp/PageDown/Esc routes remain intact.
    assert!(!app.try_lsp_definition_key("ctrl+q"));
    app.handle_key("down");
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 2);
    app.handle_key("up");
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 1);
    app.handle_key("page-down");
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 2);
    app.handle_key("page-up");
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 0);
    app.handle_key("end");
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 2);
    app.handle_key("home");
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 0);
    assert_eq!(snapshot(&app), before);

    app.handle_key("esc");
    assert!(app.lsp_definition_overlay.is_none());
    assert_eq!(snapshot(&app), before);
}
