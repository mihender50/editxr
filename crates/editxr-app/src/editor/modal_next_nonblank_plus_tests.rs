//! R1186-663-MNL-01..04: `+` and `{count}+` in Normal and Visual modes move down
//! logical rows (clamped to the final row) and land on the first grapheme cluster
//! other than ASCII space or tab, or the content-end boundary on an all-blank line.

use std::path::{Path, PathBuf};

use crate::editor::multi_cursor::SecondaryCursor;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::frame::Frame;
use editxr_core::state::DocumentKey;
use editxr_document::History;
use editxr_terminal::decode_event;

use super::super::tests::create_test_app;
use super::super::*;
use super::{motion_work, reset_motion_work, Mode};

#[derive(Clone, Debug, PartialEq, Eq)]
struct CanonicalSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    is_clean: bool,
    history: History,
    clipboard: Option<String>,
    canonical_path: Option<PathBuf>,
    document_key: Option<DocumentKey>,
    editor_instance_id: Option<u128>,
    lsp_workspace_root: Option<PathBuf>,
    secondary_cursors: Vec<SecondaryCursor>,
    parked_tabs: usize,
    active_tab: usize,
    tab_generation: u64,
    raw_view: bool,
    readonly: bool,
}

fn doc_text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).expect("UTF-8 test fixture")
}

fn take_canonical_snapshot(app: &EditorApp) -> CanonicalSnapshot {
    CanonicalSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        saved_revision: app.editor_state.document.saved_revision().get(),
        is_clean: app.editor_state.document.is_clean(),
        history: app.editor_state.document.history().clone(),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        canonical_path: app.session.resolved_path_opt().map(Path::to_path_buf),
        document_key: app.editor_state.document_key,
        editor_instance_id: app.editor_state.editor_instance_id,
        lsp_workspace_root: app.lsp_workspace_root.clone(),
        secondary_cursors: app.secondary_cursors().to_vec(),
        parked_tabs: app.tabs.parked.len(),
        active_tab: app.tabs.active,
        tab_generation: app.tabs.generation,
        raw_view: app.raw_view,
        readonly: app.readonly,
    }
}

fn key_event_with_kind(ch: char, modifiers: KeyModifiers, kind: KeyEventKind) -> Event {
    Event::Key(KeyEvent {
        code: KeyCode::Char(ch),
        modifiers,
        kind,
        state: KeyEventState::NONE,
    })
}

fn decode_and_handle(app: &mut EditorApp, ch: char, kind: KeyEventKind) -> Option<String> {
    let event = key_event_with_kind(ch, KeyModifiers::NONE, kind);
    let decoded = decode_event(&event);
    if let Some(InputEvent::Key(ref name)) = decoded {
        app.handle_key(name);
        Some(name.clone())
    } else {
        None
    }
}

fn send_keys_decoded(app: &mut EditorApp, seq: &str) {
    for ch in seq.chars() {
        let key = decode_and_handle(app, ch, KeyEventKind::Press)
            .expect("Press key event must decode to InputEvent::Key");
        assert_eq!(key, ch.to_string());
    }
}

fn step_decoded_at(app: &mut EditorApp, event: &Event, viewport: (u16, u16)) {
    let mut screen = Screen::default();
    let decoded = decode_event(event);
    let mut pending = Some(decoded);
    loop_step(
        app,
        &mut screen,
        viewport,
        &mut |_: &Frame| Ok(()),
        &mut |_| Ok(pending.take().flatten()),
    )
    .expect("loop_step succeeds");
}

fn enable_modal_via_palette(app: &mut EditorApp) {
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("ctrl+p");
    assert!(app.command_palette.is_open());
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    app.handle_key("enter");
    assert!(!app.command_palette.is_open());
    assert_eq!(app.modal_editing.mode, Mode::Normal);
}

fn normal_app(source: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(source);
    enable_modal_via_palette(&mut app);
    (app, dir)
}

fn plus_work_for_indent(indent_spaces: usize) -> usize {
    let doc = format!("start\n{}target\n", " ".repeat(indent_spaces));
    let (mut app, _dir) = normal_app(&doc);
    reset_motion_work();
    send_keys_decoded(&mut app, "+");
    assert_eq!((app.cursor_row, app.cursor_col), (1, indent_spaces));
    motion_work()
}

fn assert_terminators_narrow_and_work() {
    for term in ["\n", "\r\n"] {
        let crlf_doc = format!(
            "top{term}  \u{a0}nbsp{term}\t\u{3000}ideo{term}  \t \u{301}comb{term}   \t{term} \tlast_unterm"
        );
        let (mut lf_app, _l_dir) = normal_app(&crlf_doc);
        send_keys_decoded(&mut lf_app, "+");
        assert_eq!(
            (lf_app.cursor_row, lf_app.cursor_col),
            (1, 2),
            "term={term:?}"
        );
        send_keys_decoded(&mut lf_app, "+");
        assert_eq!(
            (lf_app.cursor_row, lf_app.cursor_col),
            (2, 1),
            "term={term:?}"
        );
        send_keys_decoded(&mut lf_app, "+");
        assert_eq!(
            (lf_app.cursor_row, lf_app.cursor_col),
            (3, 3),
            "term={term:?}"
        );
        send_keys_decoded(&mut lf_app, "+");
        assert_eq!(
            (lf_app.cursor_row, lf_app.cursor_col),
            (4, 4),
            "term={term:?}"
        );
        send_keys_decoded(&mut lf_app, "gg");
        send_keys_decoded(&mut lf_app, "99+");
        assert_eq!(
            (lf_app.cursor_row, lf_app.cursor_col),
            (5, 2),
            "term={term:?}"
        );
    }

    let wrapped_src = "abcdefghijklmnop日本語👩\u{200d}💻end\n   \tsecond_logical\n";
    let (mut narrow_app, _n_dir) = normal_app(wrapped_src);
    for width in [1u16, 2, 3, 24] {
        send_keys_decoded(&mut narrow_app, "gg");
        let _ = narrow_app.render_frame(width, 6);
        step_decoded_at(
            &mut narrow_app,
            &key_event_with_kind('+', KeyModifiers::NONE, KeyEventKind::Press),
            (width, 6),
        );
        assert_eq!(
            (narrow_app.cursor_row, narrow_app.cursor_col),
            (1, 4),
            "width={width}: `+` must land on logical row 1 first nonblank"
        );
    }

    let small = plus_work_for_indent(2_000);
    let large = plus_work_for_indent(4_000);
    assert!(
        small > 0 && large <= small * 3,
        "`+` work must scale linearly with target indent: small={small}, large={large}"
    );
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_next_line_first_nonblank (M1: leaving `+` unsupported or reusing `j` with screen-column goal fails first-nonblank assertions; M2: ignoring count or treating count as zero-based fails 2-vs-3 logical-row assertions).
// traceability: untraced - MNL-01 MNL-04 (#663) bare `+` and `1..99` counted `+` move down logical rows (clamped to final row) to first non-space/non-tab grapheme or blank content-end without mutating document state.
#[test]
fn mnl_01_exact_route() {
    let source = "aa\n  e\u{301}tail\n\t\t日本語\n \t👩\u{200d}💻zwj\n   \t  \n\n  final\n";
    let (mut app, _dir) = normal_app(source);
    let snap = take_canonical_snapshot(&app);

    send_keys_decoded(&mut app, "l");
    app.goal_screen_col = Some(1);
    app.caret_focus = None;
    assert_eq!((app.cursor_row, app.cursor_col), (0, 1));

    step_decoded_at(
        &mut app,
        &key_event_with_kind('+', KeyModifiers::NONE, KeyEventKind::Press),
        (80, 24),
    );
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (1, 2),
        "M1: bare `+` must move to row 1 first nonblank byte 2 (`e\\u{{301}}`), not j's goal column"
    );
    assert_ne!(
        app.cursor_col,
        "  e".len(),
        "must not split combining cluster"
    );
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(app.caret_focus, Some(1));
    assert!(app.modal_editing.pending.is_none());
    assert_eq!(take_canonical_snapshot(&app), snap);

    let repeat_key = decode_and_handle(&mut app, '+', KeyEventKind::Repeat);
    assert_eq!(repeat_key.as_deref(), Some("+"));
    assert_eq!((app.cursor_row, app.cursor_col), (2, 2));
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(app.caret_focus, Some(2));

    assert_eq!(
        decode_and_handle(&mut app, '+', KeyEventKind::Release),
        None
    );
    assert_eq!((app.cursor_row, app.cursor_col), (2, 2));

    send_keys_decoded(&mut app, "gg");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    send_keys_decoded(&mut app, "2+");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (2, 2),
        "M2: `2+` from row 0 must land on logical row 2 (`\\t\\t日本語` byte 2)"
    );

    send_keys_decoded(&mut app, "gg");
    send_keys_decoded(&mut app, "3+");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (3, 2),
        "M2: `3+` from row 0 must land on logical row 3 (` \\t👩\\u{{200d}}💻zwj` byte 2)"
    );

    send_keys_decoded(&mut app, "+");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (4, 6),
        "all-blank line must land at its content-end boundary (6)"
    );
    send_keys_decoded(&mut app, "+");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (5, 0),
        "empty line must land at column 0"
    );

    send_keys_decoded(&mut app, "gg");
    send_keys_decoded(&mut app, "99+");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (7, 0),
        "`99+` on trailing-LF doc clamps to phantom final row at col 0"
    );

    app.goal_screen_col = Some(4);
    app.caret_focus = None;
    send_keys_decoded(&mut app, "+");
    assert_eq!((app.cursor_row, app.cursor_col), (7, 0));
    assert_eq!(app.goal_screen_col, Some(4));
    assert_eq!(app.caret_focus, None);

    send_keys_decoded(&mut app, "gg");
    app.notification = None;
    send_keys_decoded(&mut app, "100+");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(
        app.notification.as_deref(),
        Some("Invalid modal count: use 1-99")
    );
    assert!(app.modal_editing.pending.is_none());
    assert_eq!(take_canonical_snapshot(&app), snap);

    assert_terminators_narrow_and_work();
}

fn assert_refusals_and_char_find_controls() {
    for (seq, expected_notice) in [
        ("d+", "Unsupported modal subset sequence"),
        ("c+", "Unsupported modal subset sequence"),
        ("g+", "Unsupported modal subset sequence"),
        ("2d+", "Unsupported modal subset sequence"),
        ("2c+", "Unsupported modal subset sequence"),
        ("3g+", "Unsupported modal subset sequence"),
        ("100+", "Invalid modal count: use 1-99"),
        ("250+", "Invalid modal count: use 1-99"),
    ] {
        let (mut ref_app, _r_dir) = normal_app("  alpha\n   beta\n  gamma\n");
        send_keys_decoded(&mut ref_app, "^");
        let before_ref = take_canonical_snapshot(&ref_app);
        ref_app.notification = None;
        send_keys_decoded(&mut ref_app, seq);
        assert_eq!(
            (ref_app.cursor_row, ref_app.cursor_col),
            (0, 2),
            "M4: {seq} must be refused without moving caret"
        );
        assert_eq!(ref_app.modal_editing.mode, Mode::Normal, "{seq}");
        assert!(ref_app.modal_editing.pending.is_none(), "{seq}");
        assert_eq!(
            ref_app.notification.as_deref(),
            Some(expected_notice),
            "{seq}"
        );
        assert_eq!(take_canonical_snapshot(&ref_app), before_ref, "{seq}");

        send_keys_decoded(&mut ref_app, "+");
        assert_eq!((ref_app.cursor_row, ref_app.cursor_col), (1, 3), "{seq}");
    }

    // Already-green preservation control: pending f/F/t/T operands (including `+`, `-`, `|`, `J`, `e`, `E`)
    // and `r+` retain their existing single-line character-find / replace semantics.
    let (mut find_app, _f_dir) = normal_app("a+b-c|dJeE+\n  second\n");
    for (seq, expected_col) in [
        ("f+", 1usize),
        (";", 10),
        ("F+", 1),
        ("t-", 2),
        ("f|", 5),
        ("fJ", 7),
        ("fe", 8),
        ("fE", 9),
    ] {
        send_keys_decoded(&mut find_app, seq);
        assert_eq!(
            (find_app.cursor_row, find_app.cursor_col),
            (0, expected_col)
        );
    }
    send_keys_decoded(&mut find_app, "0r+");
    assert_eq!(doc_text(&find_app), "++b-c|dJeE+\n  second\n");
    assert_eq!((find_app.cursor_row, find_app.cursor_col), (0, 0));
}

fn assert_cancel_modes_and_owners() {
    // Already-green preservation control: Esc, Ctrl+[, and stale context invalidate pending counts without replay.
    let (mut cancel_app, _c_dir) = normal_app("  one\n   two\n    three\n");
    send_keys_decoded(&mut cancel_app, "2");
    assert!(cancel_app.modal_editing.pending.is_some());
    cancel_app.handle_key("esc");
    assert!(cancel_app.modal_editing.pending.is_none());
    send_keys_decoded(&mut cancel_app, "+");
    assert_eq!((cancel_app.cursor_row, cancel_app.cursor_col), (1, 3));

    send_keys_decoded(&mut cancel_app, "gg2");
    assert!(cancel_app.modal_editing.pending.is_some());
    cancel_app.cursor_col = 2;
    send_keys_decoded(&mut cancel_app, "+");
    assert_eq!((cancel_app.cursor_row, cancel_app.cursor_col), (0, 2));
    assert_eq!(
        cancel_app.notification.as_deref(),
        Some("Modal operator cancelled: document/caret changed")
    );

    // Already-green preservation control: Disabled/Insert literal typing and higher-priority owners.
    let (mut mode_app, _m_dir) = create_test_app("  line0\n   line1\n");
    send_keys_decoded(&mut mode_app, "+");
    assert_eq!(doc_text(&mode_app), "+  line0\n   line1\n");
    mode_app.handle_key("ctrl+r");
    send_keys_decoded(&mut mode_app, "+");
    assert_eq!(doc_text(&mode_app), "++  line0\n   line1\n");
    enable_modal_via_palette(&mut mode_app);
    send_keys_decoded(&mut mode_app, "i+");
    assert_eq!(mode_app.modal_editing.mode, Mode::Insert);
    assert_eq!(doc_text(&mode_app), "+++  line0\n   line1\n");
    mode_app.handle_key("esc");
    assert_eq!(mode_app.modal_editing.mode, Mode::Normal);

    mode_app.handle_key("ctrl+p");
    send_keys_decoded(&mut mode_app, "+");
    assert_eq!(mode_app.command_palette.query(), "+");
    assert_eq!(mode_app.cursor_row, 0);
    mode_app.handle_key("esc");

    mode_app.handle_key("ctrl+f");
    send_keys_decoded(&mut mode_app, "+");
    assert_eq!(mode_app.find_query.as_deref(), Some("+"));
    assert_eq!(mode_app.cursor_row, 0);
    mode_app.handle_key("esc");

    mode_app.handle_key("ctrl+i");
    assert!(mode_app.intent_input_active);
    send_keys_decoded(&mut mode_app, "+");
    assert_eq!(mode_app.intent_prompt_buffer, "+");
    assert_eq!(mode_app.cursor_row, 0);
    mode_app.handle_key("esc");

    mode_app.handle_key("ctrl+shift+s");
    send_keys_decoded(&mut mode_app, "+");
    assert_eq!(mode_app.save_as_destination.as_deref(), Some("+"));
    assert_eq!(mode_app.cursor_row, 0);
    mode_app.handle_key("esc");

    mode_app.handle_key("ctrl+q");
    assert!(mode_app.modal_owns_input());
    send_keys_decoded(&mut mode_app, "+");
    assert_eq!(mode_app.cursor_row, 0);
    mode_app.handle_key("esc");
    assert!(!mode_app.modal_owns_input());

    send_keys_decoded(&mut mode_app, "+");
    assert_eq!((mode_app.cursor_row, mode_app.cursor_col), (1, 3));
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_pending_key (M3: dropping Visual anchor or moving/resetting state when already on the final row fails Visual/EOF assertions; M4: accepting count 100 or d+/c+/g+ operator combinations fails refusal assertions).
// traceability: untraced - MNL-02 MNL-03 MNL-04 (#663) Visual anchor preservation, EOF no-op, dirty undo/redo preservation, operator/overflow refusals, f/F/t/T/r `+` operands, Insert/Disabled text entry, and higher-priority input owners.
#[test]
fn mnl_02_preservation_and_controls() {
    let vis_src = "  first\n   \tsecond\n \t\tthird\n  \tfourth";
    let (mut app, _dir) = create_test_app(vis_src);
    app.handle_key("ctrl+r");
    app.handle_key("space");
    app.handle_key("space");
    app.handle_key("ctrl+z");
    assert!(!app.editor_state.document.is_clean());
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());
    app.clipboard.set_internal_buffer("modal-plus-clip");
    enable_modal_via_palette(&mut app);
    assert!(app.add_secondary_cursor_at(2, 3));

    send_keys_decoded(&mut app, "^v");
    let anchor = (app.selection_anchor_row, app.selection_anchor_col);
    assert_eq!(anchor, (Some(0), Some(3)));
    assert_eq!(app.modal_editing.mode, Mode::Visual);
    let snap_before = take_canonical_snapshot(&app);

    send_keys_decoded(&mut app, "+");
    assert_eq!(app.modal_editing.mode, Mode::Visual);
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        anchor,
        "M3: Visual selection anchor must be preserved on `+`"
    );
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (1, 4),
        "Visual `+` must move endpoint to row 1 first nonblank byte 4"
    );
    let row1_byte = "   first\n".len() + 4;
    assert_eq!(app.selection_range(), Some((3, row1_byte)));
    assert_eq!(take_canonical_snapshot(&app), snap_before);

    send_keys_decoded(&mut app, "2+");
    assert_eq!(app.modal_editing.mode, Mode::Visual);
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        anchor,
        "M3: Visual selection anchor must be preserved on `2+`"
    );
    assert_eq!((app.cursor_row, app.cursor_col), (3, 3));
    assert_eq!(take_canonical_snapshot(&app), snap_before);

    send_keys_decoded(&mut app, "$");
    assert_eq!((app.cursor_row, app.cursor_col), (3, "  \tfourth".len()));
    app.goal_screen_col = Some(9);
    app.caret_focus = None;
    send_keys_decoded(&mut app, "+");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (3, "  \tfourth".len()),
        "M3: `+` on final row must not move row or snap column to first nonblank"
    );
    assert_eq!((app.selection_anchor_row, app.selection_anchor_col), anchor);
    assert_eq!(app.goal_screen_col, Some(9));
    assert_eq!(app.caret_focus, None);

    app.handle_key("esc");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    assert!(app.add_secondary_cursor_at(2, 3));
    app.goal_screen_col = Some(9);
    app.caret_focus = None;
    send_keys_decoded(&mut app, "4+");
    assert_eq!((app.cursor_row, app.cursor_col), (3, "  \tfourth".len()));
    assert_eq!(app.goal_screen_col, Some(9));
    assert_eq!(app.caret_focus, None);
    assert_eq!(take_canonical_snapshot(&app), snap_before);

    let (mut empty_app, _e_dir) = normal_app("");
    empty_app.goal_screen_col = Some(2);
    empty_app.caret_focus = None;
    send_keys_decoded(&mut empty_app, "+");
    assert_eq!((empty_app.cursor_row, empty_app.cursor_col), (0, 0));
    assert_eq!(empty_app.goal_screen_col, Some(2));
    assert_eq!(empty_app.caret_focus, None);

    assert_refusals_and_char_find_controls();
    assert_cancel_modes_and_owners();
}
