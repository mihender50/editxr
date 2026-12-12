//! R1187-663-MPL-01..04: In Normal and Visual modes, bare `-` and counted
//! `1..=99` `-` move up logical rows (clamped to row 0) and land on the first
//! grapheme cluster other than ASCII space or tab, or the content-end boundary
//! on an all-space/tab row (column 0 on an empty row), while leaving row 0
//! unchanged, preserving Visual anchors and canonical document/history/session
//! state, refusing `d`/`c`/`g` prefixes and count overflows without suffix
//! replay, and preserving character-find operands, higher-priority input
//! owners, and Insert/Disabled text entry.

use std::path::PathBuf;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::frame::Frame;
use editxr_core::history::HistoryIntent;
use editxr_core::state::{
    ConflictModal, DiskIdentity, DocumentKey, RecoveryDiskMatch, RecoveryModal,
};
use editxr_terminal::decode_event;

use super::super::tests::create_test_app;
use super::super::{loop_step, DirtyExit, EditorApp, ExitPhase, Screen};
use super::Mode;
use crate::OpenOptions;

fn decoded_key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> String {
    match decode_event(&Event::Key(KeyEvent::new_with_kind(code, modifiers, kind))) {
        Some(InputEvent::Key(key)) => key,
        other => panic!("expected decoded key event, got {other:?}"),
    }
}

fn send_char(app: &mut EditorApp, ch: char, kind: KeyEventKind) {
    let key = decoded_key(KeyCode::Char(ch), KeyModifiers::NONE, kind);
    assert_eq!(key, ch.to_string());
    app.handle_key(&key);
}

fn step_decoded_at(app: &mut EditorApp, event: &Event, size: (u16, u16)) {
    let mut screen = Screen::default();
    let decoded = decode_event(event);
    let mut pending = Some(decoded);
    loop_step(app, &mut screen, size, &mut |_: &Frame| Ok(()), &mut |_| {
        Ok(pending.take().flatten())
    })
    .expect("loop_step with decoded key event");
}

fn enable_modal_via_palette(app: &mut EditorApp) {
    if !app.raw_view {
        let ctrl_r = decoded_key(
            KeyCode::Char('r'),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
        );
        app.handle_key(&ctrl_r);
    }
    let ctrl_p = decoded_key(
        KeyCode::Char('p'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    app.handle_key(&ctrl_p);
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    let enter = decoded_key(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Press);
    app.handle_key(&enter);
    assert_eq!(app.modal_editing.mode, Mode::Normal);
}

fn dirty_modal_app(source: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(source);
    // Create dirty state with both undo and redo history entries before enabling modal Normal mode.
    send_char(&mut app, '!', KeyEventKind::Press);
    let backspace = decoded_key(KeyCode::Backspace, KeyModifiers::NONE, KeyEventKind::Press);
    app.handle_key(&backspace);
    send_char(&mut app, '?', KeyEventKind::Press);
    app.apply_history(HistoryIntent::Undo);
    assert!(!app.editor_state.document.is_clean());
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());
    app.clipboard.set_internal_buffer("mpl-clipboard-界-🚀");
    enable_modal_via_palette(&mut app);
    app.notification = None;
    (app, dir)
}

#[derive(Debug, PartialEq, Eq)]
struct CanonicalSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    dirty: bool,
    undo_depth: usize,
    redo_depth: usize,
    clipboard_internal: Option<String>,
    document_key: Option<DocumentKey>,
    path_key: Option<(PathBuf, u64)>,
    path_detached: bool,
    session_path: PathBuf,
    session_resolved_path: PathBuf,
    readonly: bool,
    tabs_parked_len: usize,
    tabs_active: usize,
    tabs_open_prompt: Option<String>,
    tabs_generation: u64,
    tabs_closed: Vec<PathBuf>,
}

fn canonical_snapshot(app: &EditorApp) -> CanonicalSnapshot {
    CanonicalSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        saved_revision: app.editor_state.document.saved_revision().get(),
        dirty: !app.editor_state.document.is_clean(),
        undo_depth: app.editor_state.document.history().applied().len(),
        redo_depth: app.editor_state.document.history().redoable().len(),
        clipboard_internal: app.clipboard.internal_buffer().map(str::to_owned),
        document_key: app.editor_state.document_key,
        path_key: app
            .editor_state
            .path_key
            .as_ref()
            .map(|k| (k.canonical_path.clone(), k.path_generation)),
        path_detached: app.editor_state.path_detached,
        session_path: app.session.path().to_path_buf(),
        session_resolved_path: app.session.resolved_path().to_path_buf(),
        readonly: app.readonly,
        tabs_parked_len: app.tabs.parked.len(),
        tabs_active: app.tabs.active,
        tabs_open_prompt: app.tabs.open_prompt.clone(),
        tabs_generation: app.tabs.generation,
        tabs_closed: app.tabs.closed.clone(),
    }
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::EditorApp::modal_previous_line_first_nonblank (M1 leaving "-" unsupported or reusing "k" with its screen-column goal fails the first-nonblank exact destination assertion; M2 moving forward or ignoring the count fails the upward-count destination assertion).
// traceability: untraced - R1187-663-MPL-01 (#663) bare `-` and counted `1..=99` `-` in Normal mode move up logical rows (clamped to row 0) and land on the first nonblank grapheme cluster (or content-end on all-blank lines, col 0 on empty lines), clearing goal_screen_col and setting caret_focus only on successful motion across LF/CRLF, combining/CJK/ZWJ Unicode, blank/empty rows, and width-1 wrapping without mutating document or history state.
#[test]
fn mpl_01_exact_route() {
    // Row 0: leading space + tab, then ZWJ emoji cluster "👩\u{200d}💻" (first nonblank at byte 2), CRLF
    // Row 1: 4 spaces, then CJK "界cjk" (first nonblank at byte 4), LF
    // Row 2: 2 spaces + tab, then combining accent "e\u{301}accent" (first nonblank at byte 3), CRLF
    // Row 3: 8 spaces, then "start-row3-long" (first nonblank at byte 8), LF
    // Row 4: all-space/tab line "   \t  " (content-end boundary at byte 6), CRLF
    // Row 5: empty terminated line "" (col 0), LF
    // Row 6: final empty unterminated row "" (col 0)
    let fixture =
        " \t👩\u{200d}💻top\r\n    界cjk\n  \te\u{301}accent\r\n        start-row3-long\n   \t  \r\n\n";
    let (mut app, _dir) = dirty_modal_app(fixture);
    let snap_before = canonical_snapshot(&app);
    let history_before = app.editor_state.document.history().clone();

    // 1. From row 3 with a nonzero goal column, bare `-` (Press) lands on row 2's first nonblank ("e\u{301}" at byte 3).
    app.cursor_row = 3;
    app.cursor_col = 14;
    app.goal_screen_col = Some(14);
    app.caret_focus = None;

    send_char(&mut app, '-', KeyEventKind::Press);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (2, "  \t".len()),
        "first-nonblank exact destination: bare `-` from row 3 must land on row 2 first nonblank grapheme"
    );
    assert_eq!(
        app.goal_screen_col, None,
        "successful `-` motion must clear goal_screen_col"
    );
    assert_eq!(
        app.caret_focus,
        Some(2),
        "successful `-` motion must request caret_focus on the destination row"
    );
    assert_eq!(app.notification, None);

    // 2. From row 3 with a nonzero goal column, counted `2-` via loop_step lands on row 1's first nonblank ("界" at byte 4).
    app.cursor_row = 3;
    app.cursor_col = 14;
    app.goal_screen_col = Some(14);
    app.caret_focus = None;

    step_decoded_at(
        &mut app,
        &Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('2'),
            KeyModifiers::NONE,
            KeyEventKind::Press,
        )),
        (80, 24),
    );
    assert_eq!(app.modal_editing.label().as_deref(), Some("Normal 2"));
    step_decoded_at(
        &mut app,
        &Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('-'),
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
        )),
        (80, 24),
    );
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (1, "    ".len()),
        "upward-count destination: `2-` from row 3 must move up two logical rows to row 1 first nonblank grapheme"
    );
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(app.caret_focus, Some(1));
    assert!(app.modal_editing.pending.is_none());

    assert_mpl_01_blank_clamp_overflow_and_wrap(&mut app);

    assert_eq!(canonical_snapshot(&app), snap_before);
    assert_eq!(app.editor_state.document.history(), &history_before);
}

fn assert_mpl_01_blank_clamp_overflow_and_wrap(app: &mut EditorApp) {
    // 3. Final empty row (row 6) -> empty row (row 5, col 0) -> all-space/tab CRLF row (row 4, content-end byte 6).
    app.cursor_row = 6;
    app.cursor_col = 0;
    app.goal_screen_col = Some(5);
    send_char(app, '-', KeyEventKind::Press);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (5, 0),
        "empty row must use column 0"
    );
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(app.caret_focus, Some(5));

    app.goal_screen_col = Some(5);
    send_char(app, '-', KeyEventKind::Repeat);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (4, "   \t  ".len()),
        "all-space/tab row must land on its content-end boundary before CRLF"
    );
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(app.caret_focus, Some(4));

    // 4. Count 99 clamps to row 0 and applies the first-nonblank landing rule on row 0 ("👩\u{200d}💻" at byte 2).
    app.cursor_row = 4;
    app.cursor_col = 3;
    app.goal_screen_col = Some(8);
    send_char(app, '9', KeyEventKind::Press);
    send_char(app, '9', KeyEventKind::Press);
    send_char(app, '-', KeyEventKind::Press);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, " \t".len()),
        "count 99 `-` must clamp to row 0 and land on row 0 first nonblank grapheme"
    );
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(app.caret_focus, Some(0));

    // 5. Row-0 no-op: when already on row 0, leave row, column, goal_screen_col, and caret_focus unchanged.
    app.cursor_row = 0;
    app.cursor_col = " \t👩\u{200d}💻".len();
    app.goal_screen_col = Some(7);
    app.caret_focus = None;
    send_char(app, '-', KeyEventKind::Press);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, " \t👩\u{200d}💻".len()),
        "bare `-` on row 0 must leave row and column unchanged"
    );
    assert_eq!(
        app.goal_screen_col,
        Some(7),
        "row 0 no-op must not clear goal_screen_col"
    );
    assert_eq!(
        app.caret_focus, None,
        "row 0 no-op must not request caret_focus"
    );

    // 6. Count 100 overflow refusal: 3-digit count refuses with "Invalid modal count: use 1-99" and no motion.
    app.cursor_row = 3;
    app.cursor_col = 12;
    app.goal_screen_col = Some(12);
    app.caret_focus = None;
    for ch in ['1', '0', '0', '-'] {
        send_char(app, ch, KeyEventKind::Press);
    }
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (3, 12),
        "count 100 `-` must refuse without moving"
    );
    assert_eq!(
        app.notification.as_deref(),
        Some("Invalid modal count: use 1-99")
    );
    assert!(app.modal_editing.pending.is_none());
    app.notification = None;

    // 7. Width-1 wrapping via loop_step: `-` still moves by logical row, not wrapped screen row.
    app.cursor_row = 3;
    app.cursor_col = 14;
    app.goal_screen_col = Some(14);
    step_decoded_at(
        app,
        &Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('-'),
            KeyModifiers::NONE,
            KeyEventKind::Press,
        )),
        (1, 24),
    );
    assert_eq!((app.cursor_row, app.cursor_col), (2, "  \t".len()));
    assert_eq!(app.goal_screen_col, None);
}

fn assert_visual_anchor_and_bof_controls() {
    let fixture =
        " \t👩\u{200d}💻top\r\n    界cjk\n  \te\u{301}accent\r\n        start-row3-long\n";
    let (mut app, _dir) = dirty_modal_app(fixture);
    let snap_before = canonical_snapshot(&app);
    let history_before = app.editor_state.document.history().clone();

    app.cursor_row = 3;
    app.cursor_col = 10;
    send_char(&mut app, 'v', KeyEventKind::Press);
    assert_eq!(app.modal_editing.mode, Mode::Visual);
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(3), Some(10))
    );

    app.goal_screen_col = Some(10);
    send_char(&mut app, '-', KeyEventKind::Press);
    assert_eq!(app.modal_editing.mode, Mode::Visual);
    assert_eq!((app.cursor_row, app.cursor_col), (2, "  \t".len()));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(3), Some(10)),
        "anchor/BOF exact-state: Visual anchor must remain unchanged when `-` extends selection upward"
    );
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(app.caret_focus, Some(2));

    send_char(&mut app, '2', KeyEventKind::Press);
    send_char(&mut app, '-', KeyEventKind::Repeat);
    assert_eq!(app.modal_editing.mode, Mode::Visual);
    assert_eq!((app.cursor_row, app.cursor_col), (0, " \t".len()));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(3), Some(10)),
        "anchor/BOF exact-state: Visual anchor must remain unchanged across counted `2-`"
    );

    // At BOF (row 0), place caret at a non-first-nonblank column and verify `-` and `3-` leave it untouched.
    app.cursor_col = " \t👩\u{200d}💻t".len();
    app.goal_screen_col = Some(9);
    app.caret_focus = None;
    send_char(&mut app, '-', KeyEventKind::Press);
    send_char(&mut app, '3', KeyEventKind::Press);
    send_char(&mut app, '-', KeyEventKind::Press);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, " \t👩\u{200d}💻t".len()),
        "anchor/BOF exact-state: BOF row 0 must preserve column on bare and counted `-`"
    );
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(3), Some(10)),
        "anchor/BOF exact-state: BOF row 0 no-op must preserve Visual anchor"
    );
    assert_eq!(app.goal_screen_col, Some(9));
    assert_eq!(app.caret_focus, None);
    assert_eq!(canonical_snapshot(&app), snap_before);
    assert_eq!(app.editor_state.document.history(), &history_before);
}

fn assert_stale_and_operator_refusals_without_replay() {
    let fixture = "  alpha\n    beta\n      gamma\n        delta\n";
    let (mut app, _dir) = dirty_modal_app(fixture);
    let snap_before = canonical_snapshot(&app);
    let history_before = app.editor_state.document.history().clone();

    // 1. Stale count invalidation on caret, mode, anchor, revision, or document_key change.
    for kind in ["caret", "mode", "document_key"] {
        app.cursor_row = 3;
        app.cursor_col = 8;
        app.modal_editing.mode = Mode::Normal;
        app.clear_selection();
        let orig_doc_key = app.editor_state.document_key;

        send_char(&mut app, '2', KeyEventKind::Press);
        assert!(app.modal_editing.pending.is_some());
        match kind {
            "caret" => app.cursor_col = 9,
            "mode" => app.modal_editing.mode = Mode::Visual,
            "document_key" => {
                app.editor_state
                    .document_key
                    .as_mut()
                    .expect("doc key")
                    .open_generation += 1;
                app.modal_editing.document = app.editor_state.document_key;
            }
            _ => unreachable!(),
        }
        let expected_pos = (app.cursor_row, app.cursor_col);
        send_char(&mut app, '-', KeyEventKind::Press);
        assert_eq!(
            (app.cursor_row, app.cursor_col),
            expected_pos,
            "stale/operator refusal: stale count ({kind}) must not move caret on `-`"
        );
        assert_eq!(
            app.notification.as_deref(),
            Some("Modal operator cancelled: document/caret changed"),
            "stale/operator refusal: stale count ({kind}) must report cancellation"
        );
        assert!(app.modal_editing.pending.is_none());
        app.editor_state.document_key = orig_doc_key;
        app.modal_editing.document = orig_doc_key;
        app.modal_editing.mode = Mode::Normal;
        app.notification = None;
    }

    // 2. Pending d/c/g operator combinations with `-` (and counted `2d-`, `2c-`, `2g-`) are consumed refusals without suffix replay.
    for seq in [
        &["d", "-"][..],
        &["c", "-"][..],
        &["g", "-"][..],
        &["2", "d", "-"][..],
        &["2", "c", "-"][..],
        &["2", "g", "-"][..],
    ] {
        app.cursor_row = 3;
        app.cursor_col = 9;
        app.notification = None;
        for key in seq {
            send_char(&mut app, key.chars().next().unwrap(), KeyEventKind::Press);
        }
        assert_eq!(
            (app.cursor_row, app.cursor_col),
            (3, 9),
            "stale/operator refusal: sequence {seq:?} must not move caret"
        );
        assert_eq!(
            app.modal_editing.mode,
            Mode::Normal,
            "stale/operator refusal: sequence {seq:?} must stay in Normal mode"
        );
        assert!(
            app.modal_editing.pending.is_none(),
            "stale/operator refusal: sequence {seq:?} must clear pending state"
        );
        assert_eq!(
            app.notification.as_deref(),
            Some("Unsupported modal subset sequence"),
            "stale/operator refusal: sequence {seq:?} must report unsupported sequence"
        );
        assert_eq!(canonical_snapshot(&app), snap_before);
        assert_eq!(app.editor_state.document.history(), &history_before);

        // Delivering an independent ordinary key next executes normally without suffix replay.
        send_char(&mut app, 'l', KeyEventKind::Press);
        assert_eq!((app.cursor_row, app.cursor_col), (3, 10));
        assert_eq!(canonical_snapshot(&app), snap_before);
    }
}

fn assert_char_find_operands_and_modes() {
    // Already-green preservation control: pending f/F/t/T character-find operands (+, -, |, J, e, E) retain their existing same-line meaning.
    let line_src = "  first\nstart + - | J e E end\n";
    let (mut find_app, _f_dir) = dirty_modal_app(line_src);
    let snap_before = canonical_snapshot(&find_app);
    for target in ['+', '-', '|', 'J', 'e', 'E'] {
        find_app.cursor_row = 1;
        find_app.cursor_col = 0;
        send_char(&mut find_app, 'f', KeyEventKind::Press);
        send_char(&mut find_app, target, KeyEventKind::Press);
        let expected_col = "start + - | J e E end"
            .find(target)
            .expect("target in line");
        assert_eq!(
            (find_app.cursor_row, find_app.cursor_col),
            (1, expected_col),
            "pending `f{target}` must find `{target}` on row 1 without moving up a line"
        );

        let start_col = "start + - | J e E end".len() - 1;
        find_app.cursor_row = 1;
        find_app.cursor_col = start_col;
        let expected_back = "start + - | J e E end"[..start_col]
            .rfind(target)
            .expect("backward target in line");
        send_char(&mut find_app, 'F', KeyEventKind::Press);
        send_char(&mut find_app, target, KeyEventKind::Press);
        assert_eq!(
            (find_app.cursor_row, find_app.cursor_col),
            (1, expected_back),
            "pending `F{target}` must find `{target}` backward on row 1"
        );
    }
    assert_eq!(canonical_snapshot(&find_app), snap_before);

    // Already-green preservation control: Release decodes to None; Disabled and Insert modes type `-` and `2-` literally; empty & single-line docs are no-ops.
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('-'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ))),
        None
    );

    let (mut disabled_app, _d_dir) = create_test_app("row0\n  row1\n");
    disabled_app.cursor_row = 1;
    disabled_app.cursor_col = 2;
    send_char(&mut disabled_app, '-', KeyEventKind::Press);
    send_char(&mut disabled_app, '2', KeyEventKind::Press);
    send_char(&mut disabled_app, '-', KeyEventKind::Press);
    assert_eq!(
        String::from_utf8(disabled_app.document_bytes()).unwrap(),
        "row0\n  -2-row1\n"
    );

    enable_modal_via_palette(&mut disabled_app);
    send_char(&mut disabled_app, 'i', KeyEventKind::Press);
    assert_eq!(disabled_app.modal_editing.mode, Mode::Insert);
    send_char(&mut disabled_app, '-', KeyEventKind::Press);
    assert_eq!(
        String::from_utf8(disabled_app.document_bytes()).unwrap(),
        "row0\n  -2--row1\n"
    );

    for single in ["", "  unterminated"] {
        let (mut single_app, _s_dir) = create_test_app(single);
        enable_modal_via_palette(&mut single_app);
        let before = canonical_snapshot(&single_app);
        send_char(&mut single_app, '-', KeyEventKind::Press);
        send_char(&mut single_app, '2', KeyEventKind::Press);
        send_char(&mut single_app, '-', KeyEventKind::Press);
        assert_eq!((single_app.cursor_row, single_app.cursor_col), (0, 0));
        assert_eq!(canonical_snapshot(&single_app), before);
    }
}

fn assert_overflow_escape_readonly_and_nbsp_controls() {
    // 1. Overflow counts (100-, 250-) in mpl_02 refuse with "Invalid modal count: use 1-99" without moving.
    let (mut app, _dir) =
        dirty_modal_app(" \t\u{00a0}nbsp\n  \t\u{3000}ideo\n    row2\n      row3\n");
    let snap_before = canonical_snapshot(&app);
    for seq in [&['1', '0', '0', '-'][..], &['2', '5', '0', '-'][..]] {
        app.cursor_row = 3;
        app.cursor_col = 6;
        app.notification = None;
        for ch in seq {
            send_char(&mut app, *ch, KeyEventKind::Press);
        }
        assert_eq!(
            (app.cursor_row, app.cursor_col),
            (3, 6),
            "stale/operator refusal: overflow sequence {seq:?} must not move caret"
        );
        assert_eq!(
            app.notification.as_deref(),
            Some("Invalid modal count: use 1-99"),
            "stale/operator refusal: overflow sequence {seq:?} must report invalid count"
        );
        assert!(app.modal_editing.pending.is_none());
    }

    // 2. Already-green preservation control: Esc and Ctrl+[ cancel a pending count before `-` moves 1 row.
    for cancel_key in [
        decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press),
        decoded_key(
            KeyCode::Char('['),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
        ),
    ] {
        app.cursor_row = 3;
        app.cursor_col = 6;
        send_char(&mut app, '2', KeyEventKind::Press);
        assert!(app.modal_editing.pending.is_some());
        app.handle_key(&cancel_key);
        assert!(app.modal_editing.pending.is_none());
        send_char(&mut app, '-', KeyEventKind::Press);
        assert_eq!((app.cursor_row, app.cursor_col), (2, 4));
    }

    // 3. Read-only navigation and non-ASCII whitespace (\u{3000} ideographic space, \u{00a0} NBSP) landing.
    app.readonly = true;
    send_char(&mut app, '-', KeyEventKind::Press);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (1, "  \t".len()),
        "only ASCII space and tab are skipped; ideographic space \\u{{3000}} is landed on"
    );
    send_char(&mut app, '-', KeyEventKind::Press);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, " \t".len()),
        "only ASCII space and tab are skipped; NBSP \\u{{00a0}} is landed on"
    );
    app.readonly = false;
    assert_eq!(canonical_snapshot(&app), snap_before);

    // 4. Already-green preservation control: pending `t-`, `T-`, and `r-` operands retain same-line semantics.
    let (mut op_app, _op_dir) = create_test_app("  top\nab-cd-ef\n");
    enable_modal_via_palette(&mut op_app);
    op_app.cursor_row = 1;
    op_app.cursor_col = 0;
    send_char(&mut op_app, 't', KeyEventKind::Press);
    send_char(&mut op_app, '-', KeyEventKind::Press);
    assert_eq!((op_app.cursor_row, op_app.cursor_col), (1, 1));
    op_app.cursor_col = 7;
    send_char(&mut op_app, 'T', KeyEventKind::Press);
    send_char(&mut op_app, '-', KeyEventKind::Press);
    assert_eq!((op_app.cursor_row, op_app.cursor_col), (1, 6));
    send_char(&mut op_app, 'r', KeyEventKind::Press);
    send_char(&mut op_app, '-', KeyEventKind::Press);
    assert_eq!(
        String::from_utf8(op_app.document_bytes()).unwrap(),
        "  top\nab-cd--f\n"
    );
}

fn assert_higher_precedence_owners() {
    // Already-green preservation control: higher-priority owners shield modal `-` without moving or mutating.
    let (mut shield_app, _sh_dir) = dirty_modal_app("  row0\n    row1\n");
    let shield_snap = canonical_snapshot(&shield_app);
    for owner in [
        "trust",
        "recovery_modal",
        "recovery_diag",
        "conflict",
        "dirty_exit",
        "palette",
        "find",
        "intent",
        "context_menu",
        "save_as",
    ] {
        shield_app.cursor_row = 1;
        shield_app.cursor_col = 4;
        match owner {
            "trust" => {
                shield_app.trust_prompt = Some((
                    OpenOptions {
                        path: shield_app.session.resolved_path().to_path_buf(),
                        readonly: false,
                        line: None,
                        workspace_root: None,
                    },
                    crate::config_loader::ConfigEnv::default(),
                ));
            }
            "recovery_modal" => {
                shield_app.editor_state.recovery_modal = Some(RecoveryModal {
                    canonical_path: shield_app.session.resolved_path().to_path_buf(),
                    recovered_revision: shield_app.editor_state.document.revision(),
                    disk_status: RecoveryDiskMatch::DiskUnchanged,
                    record_path: shield_app
                        .session
                        .resolved_path()
                        .with_extension("recovery"),
                    recovered_content: "recovered\n".to_owned(),
                    disk_content: Some("disk\n".to_owned()),
                });
            }
            "recovery_diag" => shield_app.recovery_diagnostic = Some("diag".into()),
            "conflict" => {
                shield_app.editor_state.conflict_modal = Some(ConflictModal {
                    local_revision: shield_app.editor_state.document.revision(),
                    disk_identity: DiskIdentity {
                        len: 1,
                        modified: None,
                        unix_ids: None,
                        content_sha256: None,
                    },
                    path_key: shield_app.editor_state.path_key.clone().unwrap(),
                });
            }
            "dirty_exit" => shield_app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt),
            "palette" => shield_app.open_command_palette(),
            "find" => shield_app.find_query = Some("q".into()),
            "intent" => shield_app.intent_input_active = true,
            "context_menu" => shield_app.open_context_menu(0, 0),
            "save_as" => shield_app.save_as_destination = Some("out.md".into()),
            _ => unreachable!(),
        }
        send_char(&mut shield_app, '-', KeyEventKind::Press);
        assert_eq!(
            shield_app.cursor_row, 1,
            "higher owner {owner} must shield modal `-` from moving cursor_row"
        );
        assert_eq!(
            shield_app.document_bytes(),
            shield_snap.bytes,
            "higher owner {owner} must not mutate canonical document bytes"
        );
        shield_app.trust_prompt = None;
        shield_app.editor_state.recovery_modal = None;
        shield_app.recovery_diagnostic = None;
        shield_app.editor_state.conflict_modal = None;
        shield_app.exit_phase = ExitPhase::Editing;
        shield_app.command_palette.close();
        shield_app.find_query = None;
        shield_app.intent_input_active = false;
        shield_app.context_menu = None;
        shield_app.save_as_destination = None;
    }
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::EditorApp::modal_previous_line_first_nonblank (M3 dropping the Visual anchor or altering BOF column on row 0 fails the anchor/BOF exact-state assertion; M4 accepting a stale count, count 100 overflow, or pending d/c/- combination fails the stale/operator refusal assertion).
// traceability: untraced - R1187-663-MPL-02 R1187-663-MPL-03 R1187-663-MPL-04 (#663) `-` preserves Visual selection anchors, BOF row-0 column/goal state, stale-context, overflow-count, and d/c/g operator refusals without suffix replay, f/F/t/T/r character operands, Release/Insert/Disabled routing, and higher-priority input owners.
#[test]
fn mpl_02_preservation_and_controls() {
    assert_visual_anchor_and_bof_controls();
    assert_stale_and_operator_refusals_without_replay();
    assert_char_find_operands_and_modes();
    assert_overflow_escape_readonly_and_nbsp_controls();
    assert_higher_precedence_owners();
}
