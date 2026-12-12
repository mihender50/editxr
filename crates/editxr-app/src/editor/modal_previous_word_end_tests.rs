//! `MGE-01..04` (`r1184-663-modal-previous-word-end-ge`, issue #663):
//! In Normal mode only, bare `g` then `e` (`ge`) moves strictly backward on the
//! current logical line to the start byte of the last grapheme of the nearest
//! preceding non-whitespace `cluster_class` run whose last-grapheme start is
//! less than the caret, leaving the caret unchanged when no such run end exists.

use std::path::PathBuf;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command_palette::PaletteContext;
use editxr_core::state::{
    ConflictModal, DiskIdentity, DocumentKey, PathKey, RecoveryDiskMatch, RecoveryModal,
};
use editxr_document::BufferRevision;
use editxr_terminal::decode_event;

use super::super::tests::create_test_app;
use super::super::{loop_step, DirtyExit, EditorApp, ExitPhase, Frame, InputEvent, Screen};
use super::{motion_work, reset_motion_work, Mode};
use crate::cli::OpenOptions;
use crate::config_loader::ConfigEnv;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ModalGeSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    is_dirty: bool,
    resolved_path: PathBuf,
    document_key: Option<DocumentKey>,
    path_key: Option<PathKey>,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    clipboard: Option<String>,
    history: editxr_document::History,
    mode: Mode,
    parked_tabs: usize,
    active_tab: usize,
    tab_generation: u64,
}

fn snapshot(app: &EditorApp) -> ModalGeSnapshot {
    let revision = app.editor_state.document.revision();
    let saved_revision = app.editor_state.document.saved_revision();
    ModalGeSnapshot {
        bytes: app.document_bytes(),
        revision,
        saved_revision,
        is_dirty: revision != saved_revision,
        resolved_path: app.session.resolved_path().to_path_buf(),
        document_key: app.editor_state.document_key,
        path_key: app.editor_state.path_key.clone(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        history: app.editor_state.document.history().clone(),
        mode: app.modal_editing.mode,
        parked_tabs: app.tabs.parked.len(),
        active_tab: app.tabs.active,
        tab_generation: app.tabs.generation,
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
        panic!("expected decode_event to produce InputEvent::Key({expected}) for {kind:?}");
    };
    assert_eq!(name, expected);
    name
}

fn step_via_loop(app: &mut EditorApp, event: &Event, viewport: (u16, u16)) {
    let decoded = decode_event(event).expect("expected terminal event to decode");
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
}

fn enable_modal_normal(app: &mut EditorApp) {
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    app.handle_key("enter");
    app.notification = None;
    assert_eq!(app.modal_editing.mode, Mode::Normal);
}

fn seed_dirty_history_and_clipboard(app: &mut EditorApp) {
    let _ = app.render_frame(80, 24);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    let original_bytes = app.document_bytes();
    app.handle_key("!");
    app.handle_key("backspace");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    assert_eq!(app.document_bytes(), original_bytes);
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());
    assert!(!app.editor_state.document.is_clean());
    app.clipboard
        .set_internal_buffer("seeded-modal-ge-clipboard-漢字");
}

fn send_ge(app: &mut EditorApp, kind_g: KeyEventKind, kind_e: KeyEventKind, via_loop: bool) {
    if via_loop {
        let ev_g = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('g'),
            KeyModifiers::NONE,
            kind_g,
        ));
        let ev_e = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('e'),
            KeyModifiers::NONE,
            kind_e,
        ));
        step_via_loop(app, &ev_g, app.viewport);
        assert!(app.modal_editing.pending.is_some());
        step_via_loop(app, &ev_e, app.viewport);
    } else {
        let g = decoded_key(KeyCode::Char('g'), KeyModifiers::NONE, kind_g, "g");
        let e = decoded_key(KeyCode::Char('e'), KeyModifiers::NONE, kind_e, "e");
        app.handle_key(&g);
        assert!(app.modal_editing.pending.is_some());
        app.handle_key(&e);
    }
    assert!(app.modal_editing.pending.is_none());
}

fn assert_unicode_and_boundary_lines() {
    // Multi-scalar grapheme clusters at run ends: combining mark ("e\u{301}"),
    // multi-char punctuation ("!?"), CJK + 11-byte ZWJ emoji ("漢👩\u{200d}💻"),
    // across CRLF, LF, and unterminated final lines.
    let line0 = "ab_e\u{301} !? 漢👩\u{200d}💻 ";
    let line1 = "   leading_only\t\t";
    let line2 = "unterminated+end";
    let doc = format!("{line0}\r\n{line1}\n{line2}");

    let (mut app, _dir) = create_test_app(&doc);
    enable_modal_normal(&mut app);

    let e_combining_start = "ab_".len();
    let qmark_start = "ab_e\u{301} !".len();
    let zwj_start = "ab_e\u{301} !? 漢".len();
    let trailing_space = "ab_e\u{301} !? 漢👩\u{200d}💻".len();

    // Start on trailing space after ZWJ cluster on row 0 (CRLF line).
    app.cursor_row = 0;
    app.cursor_col = trailing_space;
    app.goal_screen_col = Some(14);
    let mut expected = snapshot(&app);

    // 1st ge: lands on start byte of 11-byte ZWJ cluster (kills M3 byte/scalar step and M2 word_prev).
    send_ge(&mut app, KeyEventKind::Press, KeyEventKind::Press, false);
    assert_eq!((app.cursor_row, app.cursor_col), (0, zwj_start));
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(app.caret_focus, Some(0));
    expected.caret = (0, zwj_start);
    assert_eq!(snapshot(&app), expected);

    // 2nd ge (Repeat): from start of ZWJ cluster, current run "漢👩\u{200d}💻" ends at zwj_start >= caret,
    // so ge seeks the preceding punctuation run "!?" and lands on '?' (qmark_start).
    send_ge(&mut app, KeyEventKind::Repeat, KeyEventKind::Repeat, false);
    assert_eq!((app.cursor_row, app.cursor_col), (0, qmark_start));
    expected.caret = (0, qmark_start);
    assert_eq!(snapshot(&app), expected);

    // 3rd ge (via loop_step): lands on start byte of combining cluster "e\u{301}" (e_combining_start, NOT "ab_e".len()).
    send_ge(&mut app, KeyEventKind::Press, KeyEventKind::Repeat, true);
    assert_eq!((app.cursor_row, app.cursor_col), (0, e_combining_start));
    assert_ne!(app.cursor_col, "ab_e".len());
    expected.caret = (0, e_combining_start);
    assert_eq!(snapshot(&app), expected);

    // 4th ge: no preceding run end exists before "ab_e\u{301}", caret stays at e_combining_start.
    send_ge(&mut app, KeyEventKind::Press, KeyEventKind::Press, false);
    assert_eq!((app.cursor_row, app.cursor_col), (0, e_combining_start));
    assert_eq!(snapshot(&app), expected);

    // Row 1 (LF line with leading spaces): from within leading whitespace or inside first word,
    // ge stays on row 1 without crossing to row 0 and leaves caret unchanged when no prior run exists.
    for stay_col in [0usize, 2, 3, 7] {
        app.cursor_row = 1;
        app.cursor_col = stay_col;
        send_ge(&mut app, KeyEventKind::Press, KeyEventKind::Press, false);
        assert_eq!(
            (app.cursor_row, app.cursor_col),
            (1, stay_col),
            "ge at (1, {stay_col}) with no preceding run on row 1 must stay unchanged"
        );
    }
    // From trailing tabs on row 1, ge lands on 'y' of "leading_only".
    app.cursor_row = 1;
    app.cursor_col = line1.len();
    send_ge(&mut app, KeyEventKind::Press, KeyEventKind::Press, false);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (1, "   leading_onl".len())
    );

    // Row 2 (unterminated final line) under tiny viewport (9, 2): from line.len() -> 'd', then '+', then 'd' of "unterminated".
    app.viewport = (9, 2);
    app.cursor_row = 2;
    app.cursor_col = line2.len();
    send_ge(&mut app, KeyEventKind::Press, KeyEventKind::Press, true);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (2, "unterminated+en".len())
    );
    send_ge(&mut app, KeyEventKind::Press, KeyEventKind::Press, false);
    assert_eq!((app.cursor_row, app.cursor_col), (2, "unterminated".len()));
    send_ge(&mut app, KeyEventKind::Press, KeyEventKind::Press, false);
    assert_eq!((app.cursor_row, app.cursor_col), (2, "unterminate".len()));
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::EditorApp::modal_pending_operator (M1: leave the g/e route unsupported; M2: reuse word_prev and land at the start instead of end; M3: step back one byte or scalar instead of whole grapheme cluster end).
// traceability: untraced - MGE-01 and MGE-02 (#663) in Normal mode only, bare g then e (Press and Repeat via decode_event -> handle_key and loop_step) moves strictly backward on the current logical line to the start byte of the last grapheme of the nearest preceding non-whitespace class run whose last-grapheme start is less than the caret without mutating document bytes, revision, or History (EX-663).
#[test]
fn mge_01_exact_route() {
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

    // 1. Canonical spec walk on "alpha,beta " with dirty undo+redo history and seeded clipboard.
    let (mut app, _dir) = create_test_app("alpha,beta \nsecond\n");
    seed_dirty_history_and_clipboard(&mut app);
    enable_modal_normal(&mut app);

    // At the byte after beta (col = 10, on the trailing space):
    app.cursor_row = 0;
    app.cursor_col = 10;
    let mut expected = snapshot(&app);
    assert!(expected.is_dirty);
    assert!(expected.history.can_undo() && expected.history.can_redo());

    // First ge: lands on 'a' of beta (col = 9).
    send_ge(&mut app, KeyEventKind::Press, KeyEventKind::Press, false);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, 9),
        "ge from byte after beta must land on 'a' of beta (byte 9)"
    );
    assert_eq!(app.notification, None);
    expected.caret = (0, 9);
    assert_eq!(snapshot(&app), expected);

    // Second ge: lands on comma (col = 5).
    send_ge(&mut app, KeyEventKind::Repeat, KeyEventKind::Press, false);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, 5),
        "second ge must land on comma (byte 5)"
    );
    expected.caret = (0, 5);
    assert_eq!(snapshot(&app), expected);

    // Third ge: lands on 'a' of alpha (col = 4).
    send_ge(&mut app, KeyEventKind::Press, KeyEventKind::Repeat, true);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, 4),
        "third ge must land on 'a' of alpha (byte 4)"
    );
    expected.caret = (0, 4);
    assert_eq!(snapshot(&app), expected);

    // Fourth ge from 'a' of alpha: no preceding run end < 4 exists; caret remains at 4.
    send_ge(&mut app, KeyEventKind::Press, KeyEventKind::Press, false);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 4));
    assert_eq!(snapshot(&app), expected);

    // From within beta (b=6, e=7, t=8, a=9), ge lands on comma (byte 5).
    for col_in_beta in [6usize, 7, 8, 9] {
        app.cursor_col = col_in_beta;
        send_ge(&mut app, KeyEventKind::Press, KeyEventKind::Press, false);
        assert_eq!(
            (app.cursor_row, app.cursor_col),
            (0, 5),
            "ge from within beta at col={col_in_beta} must land on comma (byte 5)"
        );
    }

    // 2. Unicode grapheme clusters, CRLF/LF/unterminated lines, and tiny viewport.
    assert_unicode_and_boundary_lines();

    // 3. Empty document and linear single-pass work witness (AUD-EDITING-01).
    let (mut empty_app, _ed) = create_test_app("");
    enable_modal_normal(&mut empty_app);
    let empty_before = snapshot(&empty_app);
    send_ge(
        &mut empty_app,
        KeyEventKind::Press,
        KeyEventKind::Press,
        false,
    );
    assert_eq!(snapshot(&empty_app), empty_before);

    let long_line = format!("{} \n", "w".repeat(256));
    let (mut linear_app, _ld) = create_test_app(&long_line);
    enable_modal_normal(&mut linear_app);
    linear_app.cursor_col = 257;
    reset_motion_work();
    send_ge(
        &mut linear_app,
        KeyEventKind::Press,
        KeyEventKind::Press,
        false,
    );
    assert_eq!(linear_app.cursor_col, 255);
    assert_eq!(
        motion_work(),
        257,
        "ge must segment the current line exactly once"
    );
}

fn assert_refused_prefixes_and_visual_mode(app: &mut EditorApp) {
    // 1. Counted (2ge, 12ge, 99ge) and operator-prefixed (dge, cge, 2dge, 2cge) forms are refused
    // with "Unsupported modal subset sequence", no caret/edit/history change, and no suffix replay (kills M4).
    for seq in [
        &["2", "g", "e"][..],
        &["1", "2", "g", "e"][..],
        &["9", "9", "g", "e"][..],
        &["d", "g", "e"][..],
        &["c", "g", "e"][..],
        &["2", "d", "g", "e"][..],
        &["2", "c", "g", "e"][..],
    ] {
        app.cursor_row = 0;
        app.cursor_col = 10;
        app.notification = None;
        let before = snapshot(app);
        for key in seq {
            app.handle_key(key);
        }
        assert!(
            app.modal_editing.pending.is_none(),
            "refused sequence {seq:?} must clear pending state"
        );
        assert_eq!(
            app.notification.as_deref(),
            Some("Unsupported modal subset sequence"),
            "refused sequence {seq:?} must report unsupported modal sequence"
        );
        assert_eq!(
            snapshot(app),
            before,
            "refused sequence {seq:?} must not move caret or mutate document/history"
        );
    }

    // 2. Visual mode: `v` then `ge` is refused without moving caret, losing Visual anchor, or mutating (kills M4),
    // while `g_` and `gg` retain their existing Visual behavior (already-green control).
    app.cursor_row = 0;
    app.cursor_col = 10;
    app.handle_key("v");
    assert_eq!(app.modal_editing.mode, Mode::Visual);
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(10))
    );
    let visual_before = snapshot(app);
    app.handle_key("g");
    app.handle_key("e");
    assert!(app.modal_editing.pending.is_none());
    assert_eq!(
        app.notification.as_deref(),
        Some("Unsupported modal subset sequence"),
        "Visual-mode ge must be refused"
    );
    assert_eq!(
        snapshot(app),
        visual_before,
        "Visual-mode ge refusal must preserve Visual mode, selection anchor, and caret"
    );

    // Already-green control: Visual `g_` and `gg` still extend selection while keeping Visual anchor.
    app.handle_key("g");
    app.handle_key("_");
    assert_eq!(app.modal_editing.mode, Mode::Visual);
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(10))
    );
    assert_eq!((app.cursor_row, app.cursor_col), (0, 9));
    app.handle_key("g");
    app.handle_key("g");
    assert_eq!(app.modal_editing.mode, Mode::Visual);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    app.handle_key("esc");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
}

fn assert_higher_priority_owners_shield_modal_ge(app: &mut EditorApp) {
    // Already-green controls: higher-priority input owners shield Normal mode from `g` then `e`.
    app.cursor_row = 0;
    app.cursor_col = 10;

    // 1. CommandPalette
    app.command_palette.open(PaletteContext::default());
    app.handle_key("g");
    app.handle_key("e");
    assert_eq!(app.command_palette.query(), "ge");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 10));
    app.command_palette.close();

    // 2. Find prompt
    app.find_query = Some(String::new());
    app.handle_key("g");
    app.handle_key("e");
    assert_eq!(app.find_query.as_deref(), Some("ge"));
    assert_eq!((app.cursor_row, app.cursor_col), (0, 10));
    app.find_query = None;

    // 3. Intent prompt
    app.intent_input_active = true;
    app.intent_prompt_buffer.clear();
    app.handle_key("g");
    app.handle_key("e");
    assert_eq!(app.intent_prompt_buffer, "ge");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 10));
    app.intent_input_active = false;
    app.intent_prompt_buffer.clear();

    // 4. Context menu
    app.open_context_menu(0, 0);
    app.handle_key("g");
    app.handle_key("e");
    assert!(app.context_menu.is_some());
    assert_eq!((app.cursor_row, app.cursor_col), (0, 10));
    app.context_menu = None;

    // 5. DirtyExit prompt
    app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    app.handle_key("g");
    app.handle_key("e");
    assert_eq!(app.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));
    assert_eq!((app.cursor_row, app.cursor_col), (0, 10));
    app.exit_phase = ExitPhase::Editing;

    // 6. Trust prompt
    app.trust_prompt = Some((
        OpenOptions {
            path: app.session.resolved_path().to_path_buf(),
            readonly: false,
            line: None,
            workspace_root: None,
        },
        ConfigEnv::default(),
    ));
    app.handle_key("g");
    app.handle_key("e");
    assert!(app.trust_prompt.is_some());
    assert_eq!((app.cursor_row, app.cursor_col), (0, 10));
    app.trust_prompt = None;

    // 7. Recovery modal
    app.editor_state.recovery_modal = Some(RecoveryModal {
        canonical_path: app.session.resolved_path().to_path_buf(),
        recovered_revision: app.editor_state.document.revision(),
        disk_status: RecoveryDiskMatch::DiskUnchanged,
        record_path: app.session.resolved_path().with_extension("recovery"),
        recovered_content: "rec\n".to_owned(),
        disk_content: Some("disk\n".to_owned()),
    });
    app.handle_key("g");
    app.handle_key("e");
    assert!(app.editor_state.recovery_modal.is_some());
    assert_eq!((app.cursor_row, app.cursor_col), (0, 10));
    app.editor_state.recovery_modal = None;

    // 8. Conflict modal
    app.editor_state.conflict_modal = Some(ConflictModal {
        local_revision: app.editor_state.document.revision(),
        disk_identity: DiskIdentity {
            len: 12,
            modified: None,
            unix_ids: None,
            content_sha256: Some([0xAA; 32]),
        },
        path_key: app.editor_state.path_key.clone().unwrap(),
    });
    app.handle_key("g");
    app.handle_key("e");
    assert!(app.editor_state.conflict_modal.is_some());
    assert_eq!((app.cursor_row, app.cursor_col), (0, 10));
    app.editor_state.conflict_modal = None;
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::EditorApp::modal_pending_operator (M4: accept a counted, d/c operator-prefixed, or Visual-mode ge form instead of refusing with no caret/edit/history change and no suffix replay).
// traceability: untraced - MGE-02, MGE-03, and MGE-04 (#663) ge preserves canonical document bytes, revisions, dirty flag, full undo/redo History, clipboard, path/session/workspace identity, tabs, and unrelated owners, refuses counted/operator/Visual forms without action or suffix replay, preserves gg and g_ (including in Visual mode) and f/F/t/T/r operands, and retains Disabled/Insert and higher-priority owner routing and pending-cancel boundaries (EX-663).
#[test]
fn mge_02_preservation_and_controls() {
    let (mut app, _dir) = create_test_app("alpha,beta \nsecond+line|end J E\n");
    seed_dirty_history_and_clipboard(&mut app);
    enable_modal_normal(&mut app);

    // 0. MGE-02 non-mutation preservation during a valid bare `ge`: preserves canonical bytes,
    // revisions, saved/dirty state, full History, clipboard, path/session/workspace identity, and tabs.
    app.cursor_row = 0;
    app.cursor_col = 10;
    let mut expected_preserved = snapshot(&app);
    send_ge(&mut app, KeyEventKind::Press, KeyEventKind::Press, false);
    expected_preserved.caret = (0, 9);
    assert_eq!(snapshot(&app), expected_preserved);

    // 1. Refused counted, d/c operator, and Visual forms + retained Visual gg/g_ controls.
    assert_refused_prefixes_and_visual_mode(&mut app);

    // 2. Decoded Release for 'g' and 'e' produces None (already-green control).
    for ch in ['g', 'e'] {
        let rel = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char(ch),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        assert!(decode_event(&rel).is_none());
    }

    // 3. Pending `g` cancellation via Esc, Ctrl+[, and stale caret/revision change (already-green controls).
    app.cursor_row = 0;
    app.cursor_col = 10;
    let before_cancel = snapshot(&app);
    for cancel_key in ["esc", "ctrl+["] {
        app.handle_key("g");
        assert!(app.modal_editing.pending.is_some());
        app.handle_key(cancel_key);
        assert!(app.modal_editing.pending.is_none());
        assert_eq!(snapshot(&app), before_cancel);
    }
    app.handle_key("g");
    app.cursor_col = 9;
    app.handle_key("e");
    assert!(app.modal_editing.pending.is_none());
    assert_eq!((app.cursor_row, app.cursor_col), (0, 9));
    assert_eq!(
        app.notification.as_deref(),
        Some("Modal operator cancelled: document/caret changed")
    );

    // 4. Earlier pending character-find (f/F/t/T) and replace (r) operands retain their meaning
    // for e, E, +, -, |, J, and g without triggering ge (already-green controls).
    app.cursor_row = 1;
    app.cursor_col = 0;
    app.handle_key("f");
    app.handle_key("e");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 1));
    app.handle_key("f");
    app.handle_key("+");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 6));
    app.handle_key("f");
    app.handle_key("|");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 11));
    app.handle_key("f");
    app.handle_key("J");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 16));
    app.handle_key("f");
    app.handle_key("E");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 18));
    app.handle_key("F");
    app.handle_key("e");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 12));
    app.handle_key("T");
    app.handle_key("e");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 11));
    app.cursor_col = 7;
    app.handle_key("t");
    app.handle_key("e");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 9));

    // 5. Higher-priority owners shield Normal mode from ge (already-green controls).
    assert_higher_priority_owners_shield_modal_ge(&mut app);

    // 6. Insert and Disabled modes insert literal "ge" (already-green controls).
    let (mut text_app, _td) = create_test_app("x\n");
    text_app.handle_key("g");
    text_app.handle_key("e");
    assert_eq!(text_app.document_bytes(), b"gex\n");
    enable_modal_normal(&mut text_app);
    text_app.handle_key("i");
    assert_eq!(text_app.modal_editing.mode, Mode::Insert);
    text_app.handle_key("g");
    text_app.handle_key("e");
    assert_eq!(text_app.document_bytes(), b"gegex\n");
}
