//! `MGC-01..04` (`r1189-663-modal-counted-grapheme-column-bar`, issue #663):
//! In Normal mode only, bare `|` selects the first whole grapheme of the current
//! logical line, and a count `N` in `1..=99` (`N|`) selects its one-based `N`th
//! whole grapheme, clamping beyond the number of graphemes to the start of the
//! final grapheme (or `0` on an empty line).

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
struct ModalBarSnapshot {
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

fn snapshot(app: &EditorApp) -> ModalBarSnapshot {
    let revision = app.editor_state.document.revision();
    let saved_revision = app.editor_state.document.saved_revision();
    ModalBarSnapshot {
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
        .set_internal_buffer("seeded-modal-bar-clipboard-漢字");
}

fn send_counted_bar(
    app: &mut EditorApp,
    digits: &[char],
    kind_digit: KeyEventKind,
    kind_bar: KeyEventKind,
    via_loop: bool,
) {
    for &d in digits {
        if via_loop {
            let ev = Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char(d),
                KeyModifiers::NONE,
                kind_digit,
            ));
            step_via_loop(app, &ev, app.viewport);
        } else {
            let expected = d.to_string();
            let k = decoded_key(KeyCode::Char(d), KeyModifiers::NONE, kind_digit, &expected);
            app.handle_key(&k);
        }
        assert!(app.modal_editing.pending.is_some());
    }
    if via_loop {
        let ev_bar = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('|'),
            KeyModifiers::SHIFT,
            kind_bar,
        ));
        step_via_loop(app, &ev_bar, app.viewport);
    } else {
        let bar = decoded_key(KeyCode::Char('|'), KeyModifiers::NONE, kind_bar, "|");
        app.handle_key(&bar);
    }
    assert!(app.modal_editing.pending.is_none());
}

fn assert_boundary_rows() {
    // Empty row, CRLF row, and unterminated final row under tiny viewport (9, 2).
    let line0 = "";
    let line1 = "ab\te\u{301}👩\u{200d}💻!";
    let line2 = "unterminated|tail";
    let doc = format!("{line0}\r\n{line1}\r\n{line2}");

    let (mut app, _dir) = create_test_app(&doc);
    enable_modal_normal(&mut app);

    // Row 0 (empty CRLF row): bare |, 1|, and 99| keep caret at (0, 0) without crossing to row 1.
    for digits in [&[][..], &['1'][..], &['9', '9'][..]] {
        app.cursor_row = 0;
        app.cursor_col = 0;
        send_counted_bar(
            &mut app,
            digits,
            KeyEventKind::Press,
            KeyEventKind::Press,
            false,
        );
        assert_eq!(
            (app.cursor_row, app.cursor_col),
            (0, 0),
            "empty CRLF row must clamp {digits:?}| to (0, 0) without crossing rows"
        );
    }

    // Row 1 (CRLF row with tab as 1 grapheme, combining mark, ZWJ emoji, and '!'):
    // Graphemes: 1='a' (0), 2='b' (1), 3='\t' (2), 4="e\u{301}" (3), 5="👩\u{200d}💻" (6), 6='!' (17).
    app.cursor_row = 1;
    app.cursor_col = line1.len();
    for (digits, kd, kb, via_loop, col) in [
        (
            &['3'][..],
            KeyEventKind::Press,
            KeyEventKind::Press,
            false,
            2,
        ),
        (
            &['4'][..],
            KeyEventKind::Repeat,
            KeyEventKind::Press,
            false,
            3,
        ),
        (
            &['5'][..],
            KeyEventKind::Press,
            KeyEventKind::Repeat,
            true,
            6,
        ),
        (
            &['9', '9'][..],
            KeyEventKind::Press,
            KeyEventKind::Press,
            false,
            17,
        ),
    ] {
        send_counted_bar(&mut app, digits, kd, kb, via_loop);
        assert_eq!((app.cursor_row, app.cursor_col), (1, col));
    }

    // Row 2 (unterminated final row) under tiny viewport (9, 2):
    app.viewport = (9, 2);
    app.cursor_row = 2;
    app.cursor_col = line2.len();
    send_counted_bar(
        &mut app,
        &['1', '3'],
        KeyEventKind::Press,
        KeyEventKind::Press,
        true,
    );
    assert_eq!((app.cursor_row, app.cursor_col), (2, 12));
    send_counted_bar(
        &mut app,
        &[],
        KeyEventKind::Press,
        KeyEventKind::Press,
        false,
    );
    assert_eq!((app.cursor_row, app.cursor_col), (2, 0));
}

fn assert_linear_work() {
    // Linear work witness: from EOL (`cursor_col == line.len()`), `5|` segments only the first 5 clusters.
    let long_line = format!("{}\n", "w".repeat(256));
    let (mut linear_app, _ld) = create_test_app(&long_line);
    enable_modal_normal(&mut linear_app);
    linear_app.cursor_col = 256;
    reset_motion_work();
    send_counted_bar(
        &mut linear_app,
        &['5'],
        KeyEventKind::Press,
        KeyEventKind::Press,
        false,
    );
    assert_eq!(linear_app.cursor_col, 4);
    assert_eq!(
        motion_work(),
        5,
        "5| from EOL must segment only 5 clusters in one pass"
    );
}

fn assert_canonical_unicode_ordinals(app: &mut EditorApp, expected: &mut ModalBarSnapshot) {
    // `2|` -> 2nd grapheme ("e\u{301}" at byte 1).
    send_counted_bar(app, &['2'], KeyEventKind::Press, KeyEventKind::Press, false);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, 1),
        "Unicode one-based boundary: 2| must select 2nd grapheme (e-combining) at byte 1"
    );
    expected.caret = (0, 1);
    assert_eq!(snapshot(app), *expected);

    // `3|` -> 3rd grapheme ("漢" at byte 4, NOT byte 2 inside combining mark; kills M2).
    send_counted_bar(
        app,
        &['3'],
        KeyEventKind::Repeat,
        KeyEventKind::Press,
        false,
    );
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, 4),
        "Unicode one-based boundary: 3| must select 3rd grapheme (CJK) at byte 4"
    );
    expected.caret = (0, 4);
    assert_eq!(snapshot(app), *expected);

    // `4|` (via loop_step) -> 4th grapheme ("👩\u{200d}💻" at byte 7).
    send_counted_bar(app, &['4'], KeyEventKind::Press, KeyEventKind::Repeat, true);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, 7),
        "Unicode one-based boundary: 4| must select 4th grapheme (ZWJ emoji) at byte 7"
    );
    expected.caret = (0, 7);
    assert_eq!(snapshot(app), *expected);

    // `5|` -> 5th grapheme ("\t" at byte 18).
    send_counted_bar(app, &['5'], KeyEventKind::Press, KeyEventKind::Press, false);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, 18),
        "Unicode one-based boundary: 5| must select 5th grapheme (tab) at byte 18"
    );
    expected.caret = (0, 18);
    assert_eq!(snapshot(app), *expected);

    // `1|` -> back to 1st grapheme ("a" at byte 0).
    send_counted_bar(app, &['1'], KeyEventKind::Press, KeyEventKind::Press, false);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    expected.caret = (0, 0);
    assert_eq!(snapshot(app), *expected);
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::grapheme_column_byte (M1: omit bare/count bar route; M2: use bytes/scalars or zero-based indexing; M3: clamp to line.len or cross a terminator).
// traceability: untraced - MGC-01 and MGC-02 (#663) in Normal mode only, bare | selects the first whole grapheme of the current logical line and count N in 1..=99 selects its one-based Nth whole grapheme, clamping beyond the grapheme count to the final grapheme start (or 0 on an empty line) without mutating document bytes, revision, or History (EX-663).
#[test]
fn mgc_01_exact_route() {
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

    // 1. Canonical STE line: `a` + e-combining + CJK + ZWJ emoji + tab ("ae\u{301}漢👩\u{200d}💻\t").
    // Grapheme starts: 1="a" (0), 2="e\u{301}" (1), 3="漢" (4), 4="👩\u{200d}💻" (7), 5="\t" (18), len=19.
    let line0 = "ae\u{301}漢👩\u{200d}💻\t";
    let doc = format!("{line0}\nsecond\n");
    let (mut app, _dir) = create_test_app(&doc);
    seed_dirty_history_and_clipboard(&mut app);
    enable_modal_normal(&mut app);

    app.cursor_row = 0;
    app.cursor_col = line0.len();
    app.goal_screen_col = Some(11);
    let mut expected = snapshot(&app);
    assert!(expected.is_dirty);
    assert!(expected.history.can_undo() && expected.history.can_redo());

    // Bare `|` from EOL (byte 19) -> 1st grapheme ("a" at byte 0).
    send_counted_bar(
        &mut app,
        &[],
        KeyEventKind::Press,
        KeyEventKind::Press,
        false,
    );
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, 0),
        "exact ordinal-column: bare | must select 1st grapheme at byte 0"
    );
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(app.caret_focus, Some(0));
    assert_eq!(app.notification, None);
    expected.caret = (0, 0);
    assert_eq!(snapshot(&app), expected);

    assert_canonical_unicode_ordinals(&mut app, &mut expected);

    // From EOL (`cursor_col = line0.len() == 19`), `99|` clamps to the last cluster start (byte 18),
    // NOT `line0.len()` (19; kills M3).
    app.cursor_col = line0.len();
    send_counted_bar(
        &mut app,
        &['9', '9'],
        KeyEventKind::Press,
        KeyEventKind::Press,
        false,
    );
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, 18),
        "last-grapheme-start: 99| at EOL must clamp to final grapheme start (18), not line.len() (19)"
    );
    expected.caret = (0, 18);
    assert_eq!(snapshot(&app), expected);

    // Count `100|` refuses without moving (caret stays at byte 4).
    app.cursor_col = 4;
    expected.caret = (0, 4);
    send_counted_bar(
        &mut app,
        &['1', '0', '0'],
        KeyEventKind::Press,
        KeyEventKind::Press,
        false,
    );
    assert_eq!(
        app.notification.as_deref(),
        Some("Invalid modal count: use 1-99")
    );
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, 4),
        "100| must refuse without moving caret"
    );
    assert_eq!(snapshot(&app), expected);

    // 2. Empty/CRLF/unterminated rows and linear single-pass work witness.
    assert_boundary_rows();
    assert_linear_work();
}

fn assert_refused_prefixes_and_visual_mode(app: &mut EditorApp) {
    // 1. Overflow counts (100|, 999|) are refused with "Invalid modal count: use 1-99" and no caret move.
    for seq in [&["1", "0", "0", "|"][..], &["9", "9", "9", "|"][..]] {
        app.cursor_row = 0;
        app.cursor_col = 4;
        app.notification = None;
        let before = snapshot(app);
        for key in seq {
            app.handle_key(key);
        }
        assert!(app.modal_editing.pending.is_none());
        assert_eq!(
            app.notification.as_deref(),
            Some("Invalid modal count: use 1-99"),
            "overflow sequence {seq:?} must report invalid modal count"
        );
        assert_eq!(snapshot(app), before);
    }

    // 2. Pending d/c/g operator sequences (d|, c|, g|, 2d|, 2c|, 2g|) are refused with
    // "Unsupported modal subset sequence", no caret/edit/history change, and no suffix replay.
    for seq in [
        &["d", "|"][..],
        &["c", "|"][..],
        &["g", "|"][..],
        &["2", "d", "|"][..],
        &["2", "c", "|"][..],
        &["2", "g", "|"][..],
    ] {
        app.cursor_row = 0;
        app.cursor_col = 4;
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

    // 3. Visual mode: bare `|` and counted `2|` are refused without moving caret, losing Visual anchor,
    // or mutating (kills M4).
    app.cursor_row = 0;
    app.cursor_col = 7;
    app.handle_key("v");
    assert_eq!(app.modal_editing.mode, Mode::Visual);
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(7))
    );
    let visual_before = snapshot(app);

    app.notification = None;
    app.handle_key("|");
    assert!(app.modal_editing.pending.is_none());
    assert_eq!(
        app.notification.as_deref(),
        Some("Unsupported modal subset key"),
        "Visual-mode bare | must be refused"
    );
    assert_eq!(
        snapshot(app),
        visual_before,
        "Visual-mode bare | refusal must preserve Visual mode, selection anchor, and caret"
    );

    app.notification = None;
    app.handle_key("2");
    app.handle_key("|");
    assert!(app.modal_editing.pending.is_none());
    assert_eq!(
        app.notification.as_deref(),
        Some("Unsupported modal subset sequence"),
        "Visual-mode counted 2| must be refused"
    );
    assert_eq!(
        snapshot(app),
        visual_before,
        "Visual-mode counted 2| refusal must preserve Visual mode, selection anchor, and caret"
    );

    app.handle_key("esc");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
}

fn assert_higher_priority_owners_shield_modal_bar(app: &mut EditorApp) {
    // Already-green controls: higher-priority input owners shield Normal mode from `2` then `|`.
    app.cursor_row = 0;
    app.cursor_col = 7;

    // 1. CommandPalette
    app.command_palette.open(PaletteContext::default());
    app.handle_key("2");
    app.handle_key("|");
    assert_eq!(app.command_palette.query(), "2|");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 7));
    app.command_palette.close();

    // 2. Find prompt
    app.find_query = Some(String::new());
    app.handle_key("2");
    app.handle_key("|");
    assert_eq!(app.find_query.as_deref(), Some("2|"));
    assert_eq!((app.cursor_row, app.cursor_col), (0, 7));
    app.find_query = None;

    // 3. Intent prompt
    app.intent_input_active = true;
    app.intent_prompt_buffer.clear();
    app.handle_key("2");
    app.handle_key("|");
    assert_eq!(app.intent_prompt_buffer, "2|");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 7));
    app.intent_input_active = false;
    app.intent_prompt_buffer.clear();

    // 4. Context menu
    app.open_context_menu(0, 0);
    app.handle_key("2");
    app.handle_key("|");
    assert!(app.context_menu.is_some());
    assert_eq!((app.cursor_row, app.cursor_col), (0, 7));
    app.context_menu = None;

    // 5. DirtyExit prompt
    app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    app.handle_key("2");
    app.handle_key("|");
    assert_eq!(app.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));
    assert_eq!((app.cursor_row, app.cursor_col), (0, 7));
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
    app.handle_key("2");
    app.handle_key("|");
    assert!(app.trust_prompt.is_some());
    assert_eq!((app.cursor_row, app.cursor_col), (0, 7));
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
    app.handle_key("2");
    app.handle_key("|");
    assert!(app.editor_state.recovery_modal.is_some());
    assert_eq!((app.cursor_row, app.cursor_col), (0, 7));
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
    app.handle_key("2");
    app.handle_key("|");
    assert!(app.editor_state.conflict_modal.is_some());
    assert_eq!((app.cursor_row, app.cursor_col), (0, 7));
    app.editor_state.conflict_modal = None;
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::EditorApp::modal_pending_key (M4: accept overflow, pending d/c, or Visual-mode | forms instead of refusing with no caret/edit/history change and no suffix replay).
// traceability: untraced - MGC-02, MGC-03, and MGC-04 (#663) | and N| preserve canonical document bytes, revisions, dirty flag, full undo/redo History, clipboard, path/session/workspace identity, tabs, and unrelated owners, refuse overflow/operator/Visual forms without action or suffix replay, preserve f/F/t/T/r operands, and retain Disabled/Insert and higher-priority owner routing and pending-cancel boundaries (EX-663).
#[test]
fn mgc_02_preservation_and_controls() {
    let (mut app, _dir) = create_test_app("ae\u{301}漢👩\u{200d}💻\t\nsecond+line-mid|end J e E\n");
    seed_dirty_history_and_clipboard(&mut app);
    enable_modal_normal(&mut app);

    // 0. MGC-02 non-mutation preservation during valid bare `|` and counted `4|`.
    app.cursor_row = 0;
    app.cursor_col = 18;
    let mut expected_preserved = snapshot(&app);
    send_counted_bar(
        &mut app,
        &[],
        KeyEventKind::Press,
        KeyEventKind::Press,
        false,
    );
    expected_preserved.caret = (0, 0);
    assert_eq!(snapshot(&app), expected_preserved);
    send_counted_bar(
        &mut app,
        &['4'],
        KeyEventKind::Press,
        KeyEventKind::Press,
        false,
    );
    expected_preserved.caret = (0, 7);
    assert_eq!(snapshot(&app), expected_preserved);

    // 1. Refused overflow, operator, and Visual forms.
    assert_refused_prefixes_and_visual_mode(&mut app);

    // 2. Decoded Release for '2' and '|' produces None (already-green control).
    for ch in ['2', '|'] {
        let rel = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char(ch),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        assert!(decode_event(&rel).is_none());
    }

    // 3. Pending count cancellation via Esc, Ctrl+[, and stale caret change (already-green controls).
    app.cursor_row = 0;
    app.cursor_col = 7;
    let before_cancel = snapshot(&app);
    for cancel_key in ["esc", "ctrl+["] {
        app.handle_key("3");
        assert!(app.modal_editing.pending.is_some());
        app.handle_key(cancel_key);
        assert!(app.modal_editing.pending.is_none());
        assert_eq!(snapshot(&app), before_cancel);
    }
    app.handle_key("3");
    app.cursor_col = 4;
    app.handle_key("|");
    assert!(app.modal_editing.pending.is_none());
    assert_eq!((app.cursor_row, app.cursor_col), (0, 4));
    assert_eq!(
        app.notification.as_deref(),
        Some("Modal operator cancelled: document/caret changed")
    );

    // 4. Earlier pending character-find (f/F/t/T) operands retain their meaning for +, -, |, J, e, E
    // without triggering bare | (already-green controls).
    app.cursor_row = 1;
    app.cursor_col = 0;
    for (op, target, col) in [
        ("f", "+", 6),
        ("f", "-", 11),
        ("f", "|", 15),
        ("f", "J", 20),
        ("f", "e", 22),
        ("f", "E", 24),
        ("F", "|", 15),
        ("T", "-", 12),
        ("t", "|", 14),
    ] {
        app.handle_key(op);
        app.handle_key(target);
        assert_eq!((app.cursor_row, app.cursor_col), (1, col));
    }

    // 5. Higher-priority owners shield Normal mode from 2| (already-green controls).
    assert_higher_priority_owners_shield_modal_bar(&mut app);

    // 6. Insert and Disabled modes insert literal "|" and "2|" (already-green controls).
    let (mut text_app, _td) = create_test_app("x\n");
    text_app.handle_key("|");
    text_app.handle_key("2");
    text_app.handle_key("|");
    assert_eq!(text_app.document_bytes(), b"|2|x\n");
    enable_modal_normal(&mut text_app);
    text_app.handle_key("i");
    assert_eq!(text_app.modal_editing.mode, Mode::Insert);
    text_app.handle_key("|");
    text_app.handle_key("2");
    text_app.handle_key("|");
    assert_eq!(text_app.document_bytes(), b"|2||2|x\n");
}
