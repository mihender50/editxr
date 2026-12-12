//! R1137-253-TBC-01..03: Workspace Trust prompt: decoded Ctrl+[ (Press and Repeat)
//! declines trust locally like Esc, n, Ctrl+C, and Ctrl+G across visible (80x24, 60x10)
//! and tiny (< 60x10, including 1..3 columns) viewports, keeping `WorkspaceTrust::Restricted`,
//! default untrusted configuration (`tab_width == 4`), and unchanged canonical document,
//! history, caret, selection, and modal state, while printable `[` stays swallowed and
//! absent/shielded/modal/intent routes retain their established behavior.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::WorkspaceTrust;
use editxr_terminal::decode_event;

use super::modal_editing::Mode;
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
    secondary_cursors: usize,
    scroll: usize,
    undo_depth: usize,
    redo_depth: usize,
    link_trust: WorkspaceTrust,
    tab_width: u8,
    notification: Option<String>,
    trust_prompt_active: bool,
    clipboard: Option<String>,
    pending_graphics: Vec<u8>,
    modal_mode: Mode,
    intent_active: bool,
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
        secondary_cursors: app.secondary_cursors().len(),
        scroll: app.scroll_offset,
        undo_depth: app.editor_state.document.history().applied().len(),
        redo_depth: app.editor_state.document.history().redoable().len(),
        link_trust: app.link_trust,
        tab_width: app.config.active().tab_width,
        notification: app.notification.clone(),
        trust_prompt_active: app.trust_prompt_active(),
        clipboard: app.clipboard.paste().map(str::to_owned),
        pending_graphics: app.pending_graphics.clone(),
        modal_mode: app.modal_editing.mode,
        intent_active: app.intent_input_active,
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
    let dir = ScratchDir::new("trust-prompt-ctrl-bracket");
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

fn seed_dirty_unicode_history_and_modal_state(app: &mut EditorApp) {
    let saved_prompt = app.trust_prompt.take().expect("initial trust prompt");
    app.handle_key("a");
    app.handle_key("b");
    app.handle_key("ctrl+z");
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());

    enable_modal_insert(app);

    app.clipboard.set_internal_buffer("seeded-trust-bracket");
    app.pending_graphics.clear();
    app.pending_graphics.extend_from_slice(
        crate::clipboard::ClipboardManager::format_osc52("seeded-trust-bracket").as_bytes(),
    );
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(0);
    app.cursor_row = 0;
    app.cursor_col = 1;
    assert!(app.add_secondary_cursor_at(1, 1));

    app.trust_prompt = Some(saved_prompt);
    assert!(app.trust_prompt_active());
}

fn assert_cancel_parity_case(
    width: u16,
    height: u16,
    nested: bool,
    kind: KeyEventKind,
    unicode_doc: &[u8],
) {
    let ctrl_bracket = decoded_key(KeyCode::Char('['), KeyModifiers::CONTROL, kind, "ctrl+[");
    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");
    let n_key = decoded_key(
        KeyCode::Char('n'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "n",
    );
    let cancel_ctrl_c = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+c",
    );
    let decline_ctrl_g = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
    );

    let (mut bracket_app, _d0) = restricted_workspace_app(nested, unicode_doc);
    let (mut esc_app, _d1) = restricted_workspace_app(nested, unicode_doc);
    let (mut n_app, _d2) = restricted_workspace_app(nested, unicode_doc);
    let (mut copy_cancel_app, _d3) = restricted_workspace_app(nested, unicode_doc);
    let (mut bell_cancel_app, _d4) = restricted_workspace_app(nested, unicode_doc);

    for app in [
        &mut bracket_app,
        &mut esc_app,
        &mut n_app,
        &mut copy_cancel_app,
        &mut bell_cancel_app,
    ] {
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

    bracket_app.handle_key(&ctrl_bracket);
    esc_app.handle_key(&esc_key);
    n_app.handle_key(&n_key);
    copy_cancel_app.handle_key(&cancel_ctrl_c);
    bell_cancel_app.handle_key(&decline_ctrl_g);

    assert!(
        bracket_app.trust_prompt.is_none() && !bracket_app.trust_prompt_active(),
        "Ctrl+[ ({kind:?}) must dismiss trust prompt at {width}x{height} nested={nested}"
    );
    assert_eq!(
        bracket_app.notification.as_deref(),
        Some("Workspace remains Restricted")
    );
    assert_eq!(bracket_app.link_trust, WorkspaceTrust::Restricted);
    assert_eq!(bracket_app.config.active().tab_width, 4);

    let bracket_snap = snapshot(&bracket_app);
    assert_eq!(bracket_snap, snapshot(&esc_app));
    assert_eq!(bracket_snap, snapshot(&n_app));
    assert_eq!(bracket_snap, snapshot(&copy_cancel_app));
    assert_eq!(bracket_snap, snapshot(&bell_cancel_app));
    assert!(
        !render_frame_text(&mut bracket_app, 80, 24).contains(".editxr/config.toml"),
        "trust prompt must not render after Ctrl+[ decline"
    );
}

fn assert_printable_and_viewport_controls() {
    for (width, height) in [(80, 24), (40, 8)] {
        let (mut app, _dir) = restricted_workspace_app(false, b"hello\n");
        render_frame_text(&mut app, width, height);
        let before = snapshot(&app);
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            let plain_bracket = decoded_key(KeyCode::Char('['), KeyModifiers::NONE, kind, "[");
            app.handle_key(&plain_bracket);
            assert_eq!(
                snapshot(&app),
                before,
                "printable '[' ({kind:?}) must stay swallowed while trust prompt owns input at {width}x{height}"
            );
        }
    }

    for key in ["y", "enter"] {
        let (mut app, _dir) = restricted_workspace_app(true, b"safe\n");
        for (width, height) in [(1, 24), (2, 24), (3, 24), (40, 8), (59, 10), (60, 9)] {
            render_frame_text(&mut app, width, height);
            app.handle_key(key);
            assert!(
                app.trust_prompt_active(),
                "{key} must not dismiss or grant trust at tiny viewport {width}x{height}"
            );
            assert_eq!(app.link_trust, WorkspaceTrust::Restricted);
            assert_eq!(app.config.active().tab_width, 4);
        }
        render_frame_text(&mut app, 60, 10);
        app.handle_key(key);
        assert!(!app.trust_prompt_active());
        assert_eq!(app.link_trust, WorkspaceTrust::Trusted);
        assert_eq!(app.config.active().tab_width, 7);
        assert_eq!(
            app.notification.as_deref(),
            Some("Workspace trust granted for this session")
        );
    }
}

fn assert_absent_surfaces_do_not_claim_ctrl_bracket(ctrl_bracket: &str) {
    let missing_dir = ScratchDir::new("trust-prompt-ctrl-bracket-missing");
    std::fs::create_dir_all(missing_dir.path().join(".editxr")).expect("create .editxr");
    let missing_path = missing_dir.write("test.md", b"miss\n");
    let (missing_sess, missing_doc) = Session::open(&missing_path).expect("open");
    let missing_opts = OpenOptions {
        path: missing_path,
        readonly: false,
        line: None,
        workspace_root: None,
    };
    let mut missing_app =
        EditorApp::new_with_startup_inputs(missing_sess, &missing_doc, &missing_opts, None, None);
    assert!(!missing_app.trust_prompt_active());
    assert!(!missing_app.try_trust_prompt_key(ctrl_bracket));

    let (mut trusted_app, _dir_trusted) = restricted_workspace_app(false, b"trusted\n");
    trusted_app.link_trust = WorkspaceTrust::Trusted;
    assert!(!trusted_app.trust_prompt_active());
    assert!(!trusted_app.try_trust_prompt_key(ctrl_bracket));
}

// mutant: crates/editxr-app/src/editor.rs::try_trust_prompt_key (M1 remove only "ctrl+[" from decline arm; M2 route "ctrl+[" to trust-grant branch).
// traceability: untraced - TBC-01 TBC-02 (#253) decoded Ctrl+[ (Press and Repeat) declines Workspace Trust prompt identically to Esc/n/Ctrl+C/Ctrl+G across visible and tiny viewports; post-v1 slice outside features.yaml.
#[test]
fn tbc_01_alias_matches_existing_cancel() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('['),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None
    );

    let unicode_doc = "日本語 🧪 café\nsecond line\n".as_bytes();
    for (width, height) in [
        (80, 24),
        (60, 10),
        (40, 8),
        (59, 10),
        (60, 9),
        (3, 24),
        (2, 24),
        (1, 24),
    ] {
        for nested in [false, true] {
            for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
                assert_cancel_parity_case(width, height, nested, kind, unicode_doc);
            }
        }
    }
}

// mutant: crates/editxr-app/src/editor.rs::try_trust_prompt_key (M2 route "ctrl+[" to the trust-grant branch; M1 omit "ctrl+[" from decline arm).
// traceability: untraced - TBC-01 TBC-02 (#253) Ctrl+[ never grants trust or loads untrusted config and preserves canonical bytes, revision, dirty state, undo/redo history, caret, selection, and modal state against existing cancel oracle.
#[test]
fn tbc_02_no_grant_and_state_parity() {
    let unicode_doc = "漢字 🚀 alpha\nbeta γδ\n".as_bytes();

    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let ctrl_bracket = decoded_key(KeyCode::Char('['), KeyModifiers::CONTROL, kind, "ctrl+[");
        let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, kind, "esc");

        let (mut alias_app, _dir_alias) = restricted_workspace_app(false, unicode_doc);
        let (mut oracle_app, _dir_oracle) = restricted_workspace_app(false, unicode_doc);
        seed_dirty_unicode_history_and_modal_state(&mut alias_app);
        seed_dirty_unicode_history_and_modal_state(&mut oracle_app);

        render_frame_text(&mut alias_app, 80, 24);
        render_frame_text(&mut oracle_app, 80, 24);

        let before = snapshot(&alias_app);
        assert!(before.trust_prompt_active);
        assert_ne!(before.revision, before.saved_revision, "fixture is dirty");
        assert!(before.undo_depth > 0, "fixture has undo history");
        assert!(before.redo_depth > 0, "fixture has redo history");
        assert_eq!(before.link_trust, WorkspaceTrust::Restricted);
        assert_eq!(before.tab_width, 4);
        assert_eq!(before.modal_mode, Mode::Insert);
        assert_eq!(before.secondary_cursors, 1);

        alias_app.handle_key(&ctrl_bracket);
        oracle_app.handle_key(&esc_key);

        let after = snapshot(&alias_app);
        assert!(!after.trust_prompt_active);
        assert!(alias_app.trust_prompt.is_none());
        assert_eq!(after.link_trust, WorkspaceTrust::Restricted);
        assert_eq!(
            after.tab_width, 4,
            "untrusted config tab_width=7 must not load"
        );
        assert_eq!(
            after.notification.as_deref(),
            Some("Workspace remains Restricted")
        );
        assert_eq!(after, snapshot(&oracle_app));
        assert_eq!(after.bytes, before.bytes);
        assert_eq!(after.revision, before.revision);
        assert_eq!(after.saved_revision, before.saved_revision);
        assert_ne!(after.revision, after.saved_revision);
        assert_eq!(after.caret, before.caret);
        assert_eq!(after.byte_offset, before.byte_offset);
        assert_eq!(after.selection, before.selection);
        assert_eq!(after.secondary_cursors, before.secondary_cursors);
        assert_eq!(after.scroll, before.scroll);
        assert_eq!(after.undo_depth, before.undo_depth);
        assert_eq!(after.redo_depth, before.redo_depth);
        assert_eq!(after.clipboard, before.clipboard);
        assert_eq!(after.pending_graphics, before.pending_graphics);
        assert_eq!(
            after.modal_mode,
            Mode::Insert,
            "trust prompt dismissal must not leak Ctrl+[ into modal Insert->Normal transition"
        );
        assert_eq!(after.intent_active, before.intent_active);
        assert_eq!(after.palette_open, before.palette_open);

        alias_app.modal_editing.mode = Mode::Disabled;
        alias_app.handle_key("ctrl+y");
        assert_eq!(
            alias_app.document_bytes(),
            "ab漢字 🚀 alpha\nbeta γδ\n".as_bytes()
        );
        alias_app.handle_key("ctrl+z");
        assert_eq!(alias_app.document_bytes(), before.bytes);
        alias_app.handle_key("ctrl+z");
        assert_eq!(alias_app.document_bytes(), unicode_doc);
    }
}

// mutant: crates/editxr-app/src/editor.rs::try_trust_prompt_key (M3 decline trust on printable "["; or claim "ctrl+[" when trust prompt is inactive).
// traceability: untraced - TBC-03 (#253) printable [ stays swallowed while trust prompt owns input; visible y/Enter grant and tiny-viewport refusal remain intact; absent/shielded/modal/intent routes retain prior Ctrl+[ behavior.
#[test]
fn tbc_03_controls_and_owner_precedence() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('['),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ))),
        None
    );

    assert_printable_and_viewport_controls();

    let ctrl_bracket = decoded_key(
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+[",
    );
    assert_absent_surfaces_do_not_claim_ctrl_bracket(&ctrl_bracket);

    let (mut modal_app, _dir_modal) = restricted_workspace_app(false, b"alpha beta\ngamma\n");
    let saved_prompt = modal_app.trust_prompt.take().expect("initial trust prompt");
    enable_modal_insert(&mut modal_app);
    modal_app.trust_prompt = Some(saved_prompt);
    render_frame_text(&mut modal_app, 80, 24);
    assert_eq!(modal_app.modal_editing.mode, Mode::Insert);
    modal_app.handle_key(&ctrl_bracket);
    assert!(!modal_app.trust_prompt_active());
    assert_eq!(
        modal_app.modal_editing.mode,
        Mode::Insert,
        "active trust prompt must consume first Ctrl+[ without flipping modal Insert -> Normal"
    );
    assert!(
        !modal_app.try_trust_prompt_key(&ctrl_bracket),
        "inactive trust prompt must return false on ctrl+["
    );

    modal_app.selection_anchor_row = Some(0);
    modal_app.selection_anchor_col = Some(0);
    assert!(modal_app.add_secondary_cursor_at(1, 1));
    modal_app.handle_key(&ctrl_bracket);
    assert_eq!(
        modal_app.modal_editing.mode,
        Mode::Normal,
        "without trust prompt, modal Ctrl+[ must still enter Normal mode"
    );
    assert_eq!(
        (
            modal_app.selection_anchor_row,
            modal_app.selection_anchor_col
        ),
        (None, None)
    );
    assert_eq!(modal_app.secondary_cursors().len(), 0);

    modal_app.handle_key("ctrl+p");
    modal_app
        .command_palette
        .set_query("Edit: Toggle modal editing subset");
    modal_app.handle_key("enter");
    assert_eq!(modal_app.modal_editing.mode, Mode::Disabled);
    let before_disabled = snapshot(&modal_app);
    modal_app.handle_key(&ctrl_bracket);
    assert_eq!(modal_app.modal_editing.mode, Mode::Disabled);
    assert_eq!(snapshot(&modal_app), before_disabled);

    enable_modal_insert(&mut modal_app);
    modal_app.handle_key("ctrl+i");
    assert!(modal_app.intent_input_active);
    let before_intent = snapshot(&modal_app);
    modal_app.handle_key(&ctrl_bracket);
    assert!(
        !modal_app.intent_input_active,
        "Intent prompt over modal Insert must cancel on Ctrl+[ without leaving Insert mode"
    );
    assert_eq!(modal_app.modal_editing.mode, Mode::Insert);
    let mut expected_intent = before_intent;
    expected_intent.intent_active = false;
    expected_intent.notification = None;
    assert_eq!(snapshot(&modal_app), expected_intent);
}
