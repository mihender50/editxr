//! R1077-253-TPCG-01..03: Workspace Trust prompt: decoded Ctrl+G (Press and Repeat)
//! declines trust like Esc and n across normal (80x24) and tiny (< 60x10) viewports,
//! keeping `WorkspaceTrust::Restricted`, default untrusted config (`tab_width == 4`),
//! and unchanged document/history/selection state, while printable `g` stays swallowed
//! and post-dismissal Ctrl+G preserves Insert Image routing.
//! Built fresh on origin/main after R1106 (Ctrl+C decline) landed in the same arm:
//! Esc, n and Ctrl+C are the landed equivalent-key oracles for the Ctrl+G decline.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::WorkspaceTrust;
use editxr_terminal::decode_event;

use super::*;
use crate::cli::OpenOptions;
use crate::session::Session;
use crate::testutil::ScratchDir;

#[derive(Debug, PartialEq, Eq)]
struct TrustSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    caret: (usize, usize),
    byte_offset: usize,
    selection: (Option<usize>, Option<usize>),
    scroll: usize,
    undo_depth: usize,
    redo_depth: usize,
    link_trust: WorkspaceTrust,
    tab_width: u8,
    notification: Option<String>,
    trust_prompt_active: bool,
    palette_open: bool,
}

fn snapshot(app: &EditorApp) -> TrustSnapshot {
    TrustSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        saved_revision: app.editor_state.document.saved_revision().get(),
        caret: (app.cursor_row, app.cursor_col),
        byte_offset: app.current_byte_offset(),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        scroll: app.scroll_offset,
        undo_depth: app.editor_state.document.history().applied().len(),
        redo_depth: app.editor_state.document.history().redoable().len(),
        link_trust: app.link_trust,
        tab_width: app.config.active().tab_width,
        notification: app.notification.clone(),
        trust_prompt_active: app.trust_prompt_active(),
        palette_open: app.command_palette.is_open(),
    }
}

fn render_frame_text(app: &mut EditorApp, width: u16, height: u16) -> String {
    let frame = app.render_frame(width, height);
    let mut out = String::new();
    for row in 0..height {
        for col in 0..width {
            if let Some(cell) = frame.cell(CellPosition { row, col }) {
                out.push_str(&cell.glyph);
            }
        }
        out.push('\n');
    }
    out
}

fn decoded_key(
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
    expected: &str,
) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    let Some(InputEvent::Key(key)) = decode_event(&event) else {
        panic!("expected decode_event to produce InputEvent::Key for {expected}");
    };
    assert_eq!(key, expected);
    key
}

fn restricted_workspace_app(nested: bool, initial_content: &[u8]) -> (EditorApp, ScratchDir) {
    let dir = ScratchDir::new("trust-prompt-ctrl-g");
    std::fs::create_dir_all(dir.path().join(".editxr")).expect("create .editxr");
    std::fs::create_dir_all(dir.path().join("nested")).expect("create nested");
    dir.write(".editxr/config.toml", b"tab_width = 7\n");
    let path = dir.write(
        if nested { "nested/test.md" } else { "test.md" },
        initial_content,
    );
    let (session, document) = Session::open(&path).expect("open fixture");
    let options = OpenOptions {
        path,
        readonly: false,
        line: None,
        workspace_root: None,
    };
    let mut app = EditorApp::new_with_startup_inputs(session, &document, &options, None, None);
    if let Some((_, env)) = app.trust_prompt.as_mut() {
        *env = crate::config_loader::ConfigEnv::default();
    }
    assert!(
        app.trust_prompt_active(),
        "fixture must start with active Workspace Trust prompt"
    );
    assert_eq!(app.link_trust, WorkspaceTrust::Restricted);
    assert_eq!(app.config.active().tab_width, 4);
    (app, dir)
}

// mutant: crates/editxr-app/src/editor.rs::try_trust_prompt_key (M1 omit "ctrl+g" from decline arm; M2 grant trust on "ctrl+g").
// traceability: untraced - R1077-253-TPCG-01 (#253) decoded Ctrl+G (Press and Repeat) declines Workspace Trust prompt identically to Esc and n across normal 80x24 and tiny < 60x10 viewports.
#[test]
fn r1077_253_tpcg_01_ctrl_g_declines_trust_prompt_like_esc_and_n() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None
    );

    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");
    let n_key = decoded_key(
        KeyCode::Char('n'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "n",
    );
    let ctrl_c_key = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+c",
    );

    for (width, height) in [(80, 24), (40, 8), (59, 10), (60, 9)] {
        for nested in [false, true] {
            for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
                let ctrl_g = decoded_key(KeyCode::Char('g'), KeyModifiers::CONTROL, kind, "ctrl+g");

                let (mut cg_app, _dir_cg) = restricted_workspace_app(nested, b"safe\n");
                let (mut esc_app, _dir_esc) = restricted_workspace_app(nested, b"safe\n");
                let (mut n_app, _dir_n) = restricted_workspace_app(nested, b"safe\n");
                let (mut ctrl_c_app, _dir_ctrl_c) = restricted_workspace_app(nested, b"safe\n");

                for app in [&mut cg_app, &mut esc_app, &mut n_app, &mut ctrl_c_app] {
                    let view = render_frame_text(app, width, height);
                    assert!(
                        app.trust_prompt_active(),
                        "trust prompt must stay active before key at {width}x{height}"
                    );
                    if width >= 60 && height >= 10 {
                        assert!(
                            view.contains(".editxr/config.toml"),
                            "expected trust prompt banner at {width}x{height}: {view}"
                        );
                    }
                }

                cg_app.handle_key(&ctrl_g);
                esc_app.handle_key(&esc_key);
                n_app.handle_key(&n_key);
                ctrl_c_app.handle_key(&ctrl_c_key);

                assert!(
                    cg_app.trust_prompt.is_none() && !cg_app.trust_prompt_active(),
                    "Ctrl+G ({kind:?}) must close trust prompt at {width}x{height} nested={nested}"
                );
                assert_eq!(
                    cg_app.notification.as_deref(),
                    Some("Workspace remains Restricted")
                );
                assert_eq!(cg_app.link_trust, WorkspaceTrust::Restricted);
                assert_eq!(cg_app.config.active().tab_width, 4);

                assert_eq!(
                    snapshot(&cg_app),
                    snapshot(&esc_app),
                    "Ctrl+G decline must match Esc exactly at {width}x{height} nested={nested}"
                );
                assert_eq!(
                    snapshot(&cg_app),
                    snapshot(&n_app),
                    "Ctrl+G decline must match n exactly at {width}x{height} nested={nested}"
                );
                assert_eq!(
                    snapshot(&cg_app),
                    snapshot(&ctrl_c_app),
                    "Ctrl+G decline must match the landed Ctrl+C decline at {width}x{height} nested={nested}"
                );
                assert!(
                    !render_frame_text(&mut cg_app, 80, 24).contains(".editxr/config.toml"),
                    "trust prompt must not render after Ctrl+G decline"
                );
            }
        }
    }
}

// mutant: crates/editxr-app/src/editor.rs::try_trust_prompt_key (M1 omit "ctrl+g" from decline arm; M2 grant trust on "ctrl+g").
// traceability: untraced - R1077-253-TPCG-02 (#253) Ctrl+G decline keeps WorkspaceTrust::Restricted, default untrusted config tab_width=4, and unchanged document bytes, revision, dirty state, caret, selection and full undo/redo history.
#[test]
fn r1077_253_tpcg_02_ctrl_g_decline_preserves_restricted_config_and_document_history() {
    let (mut app, _dir) = restricted_workspace_app(false, b"alpha\nbeta\n");

    // Prepare a dirty document with non-empty undo and redo stacks and an active selection,
    // then re-arm the exact Workspace Trust prompt before dispatching Ctrl+G.
    let saved_prompt = app.trust_prompt.take().expect("initial trust prompt");
    app.handle_key("a");
    app.handle_key("b");
    app.handle_key("ctrl+z");
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(0);
    app.trust_prompt = Some(saved_prompt);

    render_frame_text(&mut app, 80, 24);
    let before = snapshot(&app);
    assert!(before.trust_prompt_active);
    assert_ne!(before.revision, before.saved_revision, "fixture is dirty");
    assert!(before.undo_depth > 0, "fixture has undo history");
    assert!(before.redo_depth > 0, "fixture has redo history");
    assert_eq!(before.link_trust, WorkspaceTrust::Restricted);
    assert_eq!(before.tab_width, 4);

    let ctrl_g = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
    );
    app.handle_key(&ctrl_g);

    let after = snapshot(&app);
    assert!(!after.trust_prompt_active);
    assert!(app.trust_prompt.is_none());
    assert_eq!(after.link_trust, WorkspaceTrust::Restricted);
    assert_eq!(after.tab_width, 4);
    assert_eq!(
        after.notification.as_deref(),
        Some("Workspace remains Restricted")
    );
    assert_eq!(after.bytes, before.bytes);
    assert_eq!(after.revision, before.revision);
    assert_eq!(after.saved_revision, before.saved_revision);
    assert_ne!(after.revision, after.saved_revision);
    assert_eq!(after.caret, before.caret);
    assert_eq!(after.byte_offset, before.byte_offset);
    assert_eq!(after.selection, before.selection);
    assert_eq!(after.scroll, before.scroll);
    assert_eq!(after.undo_depth, before.undo_depth);
    assert_eq!(after.redo_depth, before.redo_depth);
    assert_eq!(after.palette_open, before.palette_open);

    // Undo and redo history remain intact after dismissal.
    app.handle_key("ctrl+y");
    assert_eq!(app.document_bytes(), b"abalpha\nbeta\n");
    app.handle_key("ctrl+z");
    assert_eq!(app.document_bytes(), before.bytes);
    app.handle_key("ctrl+z");
    assert_eq!(app.document_bytes(), b"alpha\nbeta\n");
}

// mutant: crates/editxr-app/src/editor.rs::try_trust_prompt_key (M3 decline trust on ordinary printable "g").
// traceability: untraced - R1077-253-TPCG-03 (#253) printable g stays swallowed while trust prompt owns input, and post-dismissal Ctrl+G preserves Insert Image routing.
#[test]
fn r1077_253_tpcg_03_printable_g_swallowed_and_post_dismissal_ctrl_g_inserts_image() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('g'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ))),
        None
    );

    let ctrl_g = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
    );

    for (width, height) in [(80, 24), (40, 8)] {
        let (mut app, _dir) = restricted_workspace_app(false, b"hello\n");
        render_frame_text(&mut app, width, height);
        let before_g = snapshot(&app);

        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            let plain_g = decoded_key(KeyCode::Char('g'), KeyModifiers::NONE, kind, "g");
            app.handle_key(&plain_g);
            assert_eq!(
                snapshot(&app),
                before_g,
                "printable g ({kind:?}) must be swallowed while trust prompt owns input at {width}x{height}"
            );
        }

        // First Ctrl+G declines trust and closes the prompt.
        app.handle_key(&ctrl_g);
        assert!(
            app.trust_prompt.is_none() && !app.trust_prompt_active(),
            "first Ctrl+G must decline trust prompt at {width}x{height}"
        );
        assert_eq!(app.link_trust, WorkspaceTrust::Restricted);
        assert_eq!(app.config.active().tab_width, 4);
        assert_eq!(
            app.notification.as_deref(),
            Some("Workspace remains Restricted")
        );
        assert_eq!(app.document_bytes(), b"hello\n");

        // Second Ctrl+G after dismissal routes to normal Insert Image matching Ctrl+Shift+I.
        let (mut ref_app, _ref_dir) = restricted_workspace_app(false, b"hello\n");
        render_frame_text(&mut ref_app, width, height);
        ref_app.handle_key("esc");
        assert!(!ref_app.trust_prompt_active());

        app.handle_key(&ctrl_g);
        ref_app.handle_key("ctrl+shift+i");

        assert_eq!(app.document_bytes(), ref_app.document_bytes());
        assert!(
            String::from_utf8_lossy(&app.document_bytes()).contains("![image]("),
            "post-dismissal Ctrl+G must preserve Insert Image routing at {width}x{height}"
        );
        assert_eq!(
            app.editor_state.document.revision(),
            ref_app.editor_state.document.revision()
        );
        assert_eq!(app.notification, ref_app.notification);
        assert_eq!(app.link_trust, WorkspaceTrust::Restricted);
        assert_eq!(app.config.active().tab_width, 4);
    }
}
