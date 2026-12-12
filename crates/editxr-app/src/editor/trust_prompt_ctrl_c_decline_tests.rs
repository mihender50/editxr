//! R1106-253-TPCC-01..03: Workspace Trust prompt: decoded Ctrl+C (Press and Repeat)
//! declines trust like Esc and n across normal (80x24) and tiny (< 60x10)
//! viewports, keeping `WorkspaceTrust::Restricted`, default untrusted config
//! (`tab_width == 4`), seeded clipboard, and unchanged document/history/selection
//! state, while printable `c` stays swallowed and closed-prompt Ctrl+C retains
//! ordinary copy routing.
//! Reparented onto origin/main after r1077 Ctrl+G head stayed unmerged;
//! Esc/n parity is the landed equivalent-key oracle (Ctrl+G twin deferred).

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
    clipboard: Option<String>,
    pending_graphics: Vec<u8>,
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
        clipboard: app.clipboard.paste().map(str::to_owned),
        pending_graphics: app.pending_graphics.clone(),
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
    let dir = ScratchDir::new("trust-prompt-ctrl-c");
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

/// Temporarily drop the trust prompt so editor keys can seed clipboard, selection,
/// and undo/redo, then re-arm the exact prompt bytes for the alias under test.
fn seed_clipboard_selection_and_history(app: &mut EditorApp) {
    let saved_prompt = app.trust_prompt.take().expect("initial trust prompt");
    app.handle_key("a");
    app.handle_key("b");
    app.handle_key("ctrl+z");
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());

    // Seed clipboard + OSC-52 without relying on the live selection text (which
    // includes the fixture prefix after the temporary "ab" insert/undo).
    app.clipboard.set_internal_buffer("seeded-clipboard");
    app.pending_graphics.clear();
    app.pending_graphics.extend_from_slice(
        crate::clipboard::ClipboardManager::format_osc52("seeded-clipboard").as_bytes(),
    );
    assert_eq!(app.clipboard.paste(), Some("seeded-clipboard"));
    assert!(!app.pending_graphics.is_empty());

    // Distinct live selection so an accidental copy would overwrite the seed.
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(0);
    app.cursor_row = 0;
    app.cursor_col = 1;
    assert_ne!(app.clipboard.paste(), Some("a"));

    app.trust_prompt = Some(saved_prompt);
    assert!(app.trust_prompt_active());
}

fn prepare_parity_apps(nested: bool, width: u16, height: u16) -> (EditorApp, EditorApp, EditorApp) {
    let (mut alias_app, _d0) = restricted_workspace_app(nested, b"safe\n");
    let (mut esc_app, _d1) = restricted_workspace_app(nested, b"safe\n");
    let (mut n_app, _d2) = restricted_workspace_app(nested, b"safe\n");
    for app in [&mut alias_app, &mut esc_app, &mut n_app] {
        seed_clipboard_selection_and_history(app);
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
    (alias_app, esc_app, n_app)
}

fn assert_decline_preserves_doc_and_clipboard(app: &EditorApp, before: &TrustSnapshot) {
    assert!(app.trust_prompt.is_none() && !app.trust_prompt_active());
    assert_eq!(
        app.notification.as_deref(),
        Some("Workspace remains Restricted")
    );
    assert_eq!(app.link_trust, WorkspaceTrust::Restricted);
    assert_eq!(app.config.active().tab_width, 4);
    assert_eq!(
        app.clipboard.paste(),
        Some("seeded-clipboard"),
        "Ctrl+C decline must not overwrite seeded clipboard with current selection"
    );
    assert_eq!(
        app.pending_graphics, before.pending_graphics,
        "Ctrl+C decline must not queue a fresh OSC-52 copy"
    );
    let after = snapshot(app);
    assert_eq!(after.bytes, before.bytes);
    assert_eq!(after.revision, before.revision);
    assert_eq!(after.saved_revision, before.saved_revision);
    assert_eq!(after.caret, before.caret);
    assert_eq!(after.byte_offset, before.byte_offset);
    assert_eq!(after.selection, before.selection);
    assert_eq!(after.scroll, before.scroll);
    assert_eq!(after.undo_depth, before.undo_depth);
    assert_eq!(after.redo_depth, before.redo_depth);
    assert_eq!(after.palette_open, before.palette_open);
}

fn assert_alias_matches_equivalents(
    alias_app: &EditorApp,
    esc_app: &EditorApp,
    n_app: &EditorApp,
    width: u16,
    height: u16,
    nested: bool,
) {
    assert_eq!(
        snapshot(alias_app),
        snapshot(esc_app),
        "Ctrl+C decline must match Esc exactly at {width}x{height} nested={nested}"
    );
    assert_eq!(
        snapshot(alias_app),
        snapshot(n_app),
        "Ctrl+C decline must match n exactly at {width}x{height} nested={nested}"
    );
}

fn assert_active_prompt_swallows_printable_c(width: u16, height: u16) {
    let (mut app, _dir) = restricted_workspace_app(false, b"hello\n");
    seed_clipboard_selection_and_history(&mut app);
    render_frame_text(&mut app, width, height);
    let before = snapshot(&app);
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let plain_c = decoded_key(KeyCode::Char('c'), KeyModifiers::NONE, kind, "c");
        app.handle_key(&plain_c);
        assert_eq!(
            snapshot(&app),
            before,
            "printable c ({kind:?}) must be swallowed while trust prompt owns input at {width}x{height}"
        );
    }
    if width < 60 || height < 10 {
        for key in ["enter", "y"] {
            app.handle_key(key);
            assert_eq!(
                app.link_trust,
                WorkspaceTrust::Restricted,
                "{key} must not grant trust on tiny viewport {width}x{height}"
            );
            assert!(app.trust_prompt_active());
            assert_eq!(app.config.active().tab_width, 4);
            assert_eq!(app.clipboard.paste(), Some("seeded-clipboard"));
        }
    }
}

fn assert_closed_prompt_copies_selection(ctrl_c: &str) {
    let (mut closed, _dir_closed) = restricted_workspace_app(false, b"hello\n");
    seed_clipboard_selection_and_history(&mut closed);
    render_frame_text(&mut closed, 80, 24);
    closed.handle_key("esc");
    assert!(!closed.trust_prompt_active());
    assert!(closed.trust_prompt.is_none());
    let gfx_before = closed.pending_graphics.len();
    assert!(
        !closed.try_trust_prompt_key("ctrl+c"),
        "closed prompt must return false on ctrl+c"
    );
    assert_eq!(closed.clipboard.paste(), Some("seeded-clipboard"));
    assert_eq!(closed.pending_graphics.len(), gfx_before);

    // After seed: doc is "ahello\n" (insert "a","b", undo "b"); selection cols 0..1 is "a".
    closed.handle_key(ctrl_c);
    assert_eq!(
        closed.clipboard.paste(),
        Some("a"),
        "closed-prompt Ctrl+C must copy the active one-byte selection"
    );
    assert!(
        closed.pending_graphics.len() > gfx_before,
        "closed-prompt Ctrl+C must queue OSC-52 clipboard output"
    );
    assert_eq!(closed.link_trust, WorkspaceTrust::Restricted);
    assert_eq!(closed.config.active().tab_width, 4);
}

fn assert_missing_config_copies(ctrl_c: &str) {
    let dir = ScratchDir::new("trust-prompt-ctrl-c-missing");
    std::fs::create_dir_all(dir.path().join(".editxr")).expect("create .editxr");
    let path = dir.write("test.md", b"miss\n");
    let (session, document) = Session::open(&path).expect("open");
    let options = OpenOptions {
        path,
        readonly: false,
        line: None,
        workspace_root: None,
    };
    let mut app = EditorApp::new_with_startup_inputs(session, &document, &options, None, None);
    assert!(!app.trust_prompt_active());
    assert!(app.trust_prompt.is_none());
    render_frame_text(&mut app, 80, 24);
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(0);
    app.cursor_col = 2;
    app.clipboard.set_internal_buffer("seed-missing");
    app.pending_graphics.clear();
    assert!(
        !app.try_trust_prompt_key("ctrl+c"),
        "missing-config surface must not claim ctrl+c"
    );
    app.handle_key(ctrl_c);
    assert_eq!(app.clipboard.paste(), Some("mi"));
    assert!(!app.pending_graphics.is_empty());
    assert_eq!(app.link_trust, WorkspaceTrust::Restricted);
}

fn assert_trusted_startup_copies(ctrl_c: &str) {
    let (mut app, _dir) = restricted_workspace_app(false, b"trust\n");
    app.link_trust = WorkspaceTrust::Trusted;
    assert!(!app.trust_prompt_active());
    render_frame_text(&mut app, 80, 24);
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(0);
    app.cursor_col = 2;
    app.clipboard.set_internal_buffer("seed-trusted");
    app.pending_graphics.clear();
    assert!(
        !app.try_trust_prompt_key("ctrl+c"),
        "trusted surface must not claim ctrl+c via trust prompt"
    );
    app.handle_key(ctrl_c);
    assert_eq!(app.clipboard.paste(), Some("tr"));
    assert!(!app.pending_graphics.is_empty());
    assert_eq!(app.link_trust, WorkspaceTrust::Trusted);
}

// mutant: crates/editxr-app/src/editor.rs::try_trust_prompt_key (M1 omit "ctrl+c" from decline arm; M2 grant trust / confirm on "ctrl+c").
// traceability: untraced - R1106-253-TPCC-01 (#253) decoded Ctrl+C (Press and Repeat) declines Workspace Trust like Esc/n across normal and tiny viewports without copying.
#[test]
fn tpcc_01_alias_matches_existing_action() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('c'),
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
    for (width, height) in [(80, 24), (40, 8), (59, 10), (60, 9)] {
        for nested in [false, true] {
            for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
                let ctrl_c = decoded_key(KeyCode::Char('c'), KeyModifiers::CONTROL, kind, "ctrl+c");
                let (mut alias_app, mut esc_app, mut n_app) =
                    prepare_parity_apps(nested, width, height);

                let before = snapshot(&alias_app);
                let path_before = alias_app
                    .session
                    .resolved_path_opt()
                    .map(std::path::Path::to_path_buf);
                assert_eq!(before.clipboard.as_deref(), Some("seeded-clipboard"));
                assert!(!before.pending_graphics.is_empty());
                assert_eq!(before.link_trust, WorkspaceTrust::Restricted);
                assert_eq!(before.tab_width, 4);

                alias_app.handle_key(&ctrl_c);
                esc_app.handle_key(&esc_key);
                n_app.handle_key(&n_key);

                assert!(
                    alias_app.trust_prompt.is_none() && !alias_app.trust_prompt_active(),
                    "Ctrl+C ({kind:?}) must close trust prompt at {width}x{height} nested={nested}"
                );
                assert_decline_preserves_doc_and_clipboard(&alias_app, &before);
                assert_eq!(
                    alias_app.session.resolved_path_opt(),
                    path_before.as_deref(),
                    "Ctrl+C decline must keep workspace path identity"
                );
                assert_alias_matches_equivalents(
                    &alias_app, &esc_app, &n_app, width, height, nested,
                );
                assert!(
                    !render_frame_text(&mut alias_app, 80, 24).contains(".editxr/config.toml"),
                    "trust prompt must not render after Ctrl+C decline"
                );

                // Repeated Ctrl+C after dismissal must not reopen or grant trust.
                alias_app.handle_key(&ctrl_c);
                assert!(!alias_app.trust_prompt_active());
                assert_eq!(alias_app.link_trust, WorkspaceTrust::Restricted);
                assert_eq!(alias_app.config.active().tab_width, 4);
            }
        }
    }
}

// mutant: crates/editxr-app/src/editor.rs::try_trust_prompt_key (M3 move "ctrl+c" decline outside trust_prompt_active guard).
// traceability: untraced - R1106-253-TPCC-02/03 (#253) closed/missing/trusted surfaces keep routing; printable c swallowed; Enter/y stay viewport-guarded; closed Ctrl+C copies.
#[test]
fn tpcc_02_controls_preserve_state_and_routing() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('c'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ))),
        None
    );

    for (width, height) in [(80, 24), (40, 8)] {
        assert_active_prompt_swallows_printable_c(width, height);
    }

    let ctrl_c = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+c",
    );
    assert_closed_prompt_copies_selection(&ctrl_c);
    assert_missing_config_copies(&ctrl_c);
    assert_trusted_startup_copies(&ctrl_c);
}
