//! R1072-663-MODAL-LAST-NONBLANK-G-UNDERSCORE-01..03: `g_` moves to last nonblank grapheme.
//! Drives real `crossterm::event::Event` through `editxr_terminal::decode_event` and `loop_step`.

use super::super::tests::create_test_app;
use super::super::*;
use super::Mode;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use editxr_core::frame::Frame;

fn text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).unwrap()
}

fn enable_modal(app: &mut EditorApp) {
    app.handle_key("ctrl+r");
    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    app.handle_key("enter");
}

fn normal_app(source: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(source);
    enable_modal(&mut app);
    (app, dir)
}

fn state(app: &EditorApp) -> (String, (usize, usize), Mode, u64, usize) {
    (
        text(app),
        (app.cursor_row, app.cursor_col),
        app.modal_editing.mode,
        app.editor_state.document.revision().get(),
        app.editor_state.document.history().applied().len(),
    )
}

fn step_decoded(app: &mut EditorApp, event: &Event) {
    let mut screen = Screen::default();
    let decoded = editxr_terminal::decode_event(event);
    let mut pending = Some(decoded);
    loop_step(
        app,
        &mut screen,
        (80, 24),
        &mut |_: &Frame| Ok(()),
        &mut |_| Ok(pending.take().flatten()),
    )
    .unwrap();
}

fn key_event(ch: char, modifiers: KeyModifiers) -> Event {
    Event::Key(KeyEvent::new(KeyCode::Char(ch), modifiers))
}

fn send_g_underscore(app: &mut EditorApp, underscore_modifiers: KeyModifiers) {
    step_decoded(app, &key_event('g', KeyModifiers::NONE));
    assert!(app.modal_editing.pending.is_some());
    step_decoded(app, &key_event('_', underscore_modifiers));
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_motion (landing at line.len(), landing inside a combining/CJK/ZWJ cluster, or skipping trailing blanks incompletely fails this test).
// traceability: untraced - R1072-663-MODAL-LAST-NONBLANK-G-UNDERSCORE-01 R1072-663-MODAL-LAST-NONBLANK-G-UNDERSCORE-02 (#663) `g_` in Normal mode moves to the last nonblank grapheme start on the same row without editing (EX-663).
#[test]
fn r1072_663_modal_last_nonblank_g_underscore_01_normal_mode_and_unicode_boundaries() {
    // 1. Gherkin: ZWJ grapheme followed by spaces and tabs via real `decode_event`.
    let zwj_src = "ab👩\u{200d}💻 \t \nsecond\n";
    let (mut zwj, _z_dir) = normal_app(zwj_src);
    let rev = zwj.editor_state.document.revision().get();
    let hist = zwj.editor_state.document.history().applied().len();
    zwj.goal_screen_col = Some(7);

    send_g_underscore(&mut zwj, KeyModifiers::SHIFT);
    assert_eq!((zwj.cursor_row, zwj.cursor_col), (0, "ab".len()));
    assert_eq!(zwj.modal_editing.mode, Mode::Normal);
    assert!(zwj.modal_editing.pending.is_none());
    assert_eq!(zwj.goal_screen_col, None);
    assert_eq!(zwj.caret_focus, Some(0));
    assert_eq!(text(&zwj), zwj_src);
    assert_eq!(zwj.editor_state.document.revision().get(), rev);
    assert_eq!(zwj.editor_state.document.history().applied().len(), hist);

    // 2. Combining grapheme cluster, CJK, CRLF terminators, and line without trailing blanks.
    let multi_src = "ab e\u{301}\t \r\n日本語 \t\r\nxyz\r\n";
    let (mut multi, _m_dir) = normal_app(multi_src);
    let rev_m = multi.editor_state.document.revision().get();
    let hist_m = multi.editor_state.document.history().applied().len();

    send_g_underscore(&mut multi, KeyModifiers::NONE);
    assert_eq!((multi.cursor_row, multi.cursor_col), (0, "ab ".len()));
    assert_ne!(multi.cursor_col, "ab e\u{301}\t ".len());
    assert_ne!(multi.cursor_col, "ab e".len());

    multi.cursor_row = 1;
    multi.cursor_col = 0;
    send_g_underscore(&mut multi, KeyModifiers::SHIFT);
    assert_eq!((multi.cursor_row, multi.cursor_col), (1, "日本".len()));

    multi.cursor_row = 2;
    multi.cursor_col = 0;
    send_g_underscore(&mut multi, KeyModifiers::SHIFT);
    assert_eq!((multi.cursor_row, multi.cursor_col), (2, 2));
    assert_eq!(text(&multi), multi_src);
    assert_eq!(multi.editor_state.document.revision().get(), rev_m);
    assert_eq!(
        multi.editor_state.document.history().applied().len(),
        hist_m
    );

    // 3. Gherkin blank/empty lines clamp to col 0 on the same row with no edits.
    for (src, row, start_col) in [
        ("\n", 0, 0),
        (" \t  \t\n", 0, 4),
        ("top\n   \t\nend\n", 1, 3),
    ] {
        let (mut blank, _b_dir) = normal_app(src);
        blank.cursor_row = row;
        blank.cursor_col = start_col;
        let rev_b = blank.editor_state.document.revision().get();
        let hist_b = blank.editor_state.document.history().applied().len();

        send_g_underscore(&mut blank, KeyModifiers::SHIFT);
        assert_eq!(
            (blank.cursor_row, blank.cursor_col),
            (row, 0),
            "src={src:?}"
        );
        assert!(blank.modal_editing.pending.is_none());
        assert_eq!(text(&blank), src);
        assert_eq!(blank.editor_state.document.revision().get(), rev_b);
        assert_eq!(
            blank.editor_state.document.history().applied().len(),
            hist_b
        );
    }
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_pending_operator (clearing the Visual selection anchor on `g_` or breaking Visual `g_` dispatch fails this test).
// traceability: untraced - R1072-663-MODAL-LAST-NONBLANK-G-UNDERSCORE-01 R1072-663-MODAL-LAST-NONBLANK-G-UNDERSCORE-02 (#663) `g_` in Visual mode retains the selection anchor and updates only the caret endpoint (EX-663).
#[test]
fn r1072_663_modal_last_nonblank_g_underscore_02_visual_mode_keeps_anchor() {
    let source = "first 👩\u{200d}💻 \t\nsecond line\n";
    let (mut app, _dir) = normal_app(source);
    let rev = app.editor_state.document.revision().get();
    let hist = app.editor_state.document.history().applied().len();

    app.handle_key("l");
    app.handle_key("v");
    app.handle_key("l");
    assert_eq!(app.modal_editing.mode, Mode::Visual);
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(1))
    );

    send_g_underscore(&mut app, KeyModifiers::SHIFT);
    assert_eq!(app.modal_editing.mode, Mode::Visual);
    assert_eq!((app.cursor_row, app.cursor_col), (0, "first ".len()));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(1)),
        "Visual anchor must stay unchanged across g_"
    );
    assert_eq!(app.selection_range(), Some((1, "first ".len())));
    assert!(app.modal_editing.pending.is_none());
    assert_eq!(text(&app), source);
    assert_eq!(app.editor_state.document.revision().get(), rev);
    assert_eq!(app.editor_state.document.history().applied().len(), hist);
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_pending_key (admitting counted or operator-prefixed `g_` or altering Esc/Insert/Disabled routing fails this test).
// traceability: untraced - R1072-663-MODAL-LAST-NONBLANK-G-UNDERSCORE-03 (#663) Esc, stale context, counted/operator prefixes, and Disabled/Insert modes keep existing behavior without edits (EX-663).
#[test]
fn r1072_663_modal_last_nonblank_g_underscore_03_cancel_stale_prefixes_and_other_modes() {
    // 1. Esc cancels pending `g` cleanly.
    let (mut esc_app, _e_dir) = normal_app("abc  \n");
    let before = state(&esc_app);
    step_decoded(&mut esc_app, &key_event('g', KeyModifiers::NONE));
    assert!(esc_app.modal_editing.pending.is_some());
    step_decoded(
        &mut esc_app,
        &Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
    );
    assert_eq!(state(&esc_app), before);
    assert!(esc_app.modal_editing.pending.is_none());

    // 2. Stale pending context cancels `g_` without moving.
    let (mut stale, _s_dir) = normal_app("abc  \n");
    step_decoded(&mut stale, &key_event('g', KeyModifiers::NONE));
    stale.cursor_col = 1;
    let stale_before = state(&stale);
    step_decoded(&mut stale, &key_event('_', KeyModifiers::SHIFT));
    assert_eq!(state(&stale), stale_before);
    assert!(stale.modal_editing.pending.is_none());
    assert_eq!(
        stale.notification.as_deref(),
        Some("Modal operator cancelled: document/caret changed")
    );

    // 3. Counted and operator-prefixed `g_` refuse without moving or editing.
    for prefix in ['3', '1', 'd', 'c'] {
        let (mut app, _dir) = normal_app("abc  \n");
        let seq_before = state(&app);
        step_decoded(&mut app, &key_event(prefix, KeyModifiers::NONE));
        step_decoded(&mut app, &key_event('g', KeyModifiers::NONE));
        step_decoded(&mut app, &key_event('_', KeyModifiers::SHIFT));
        assert_eq!(state(&app), seq_before, "prefix={prefix}");
        assert!(app.modal_editing.pending.is_none(), "prefix={prefix}");
        assert_eq!(
            app.notification.as_deref(),
            Some("Unsupported modal subset sequence"),
            "prefix={prefix}"
        );
    }

    // 4. Disabled and Insert modes route `g` and `_` as ordinary text without starting pending.
    let (mut disabled, _d_dir) = create_test_app("x\n");
    step_decoded(&mut disabled, &key_event('g', KeyModifiers::NONE));
    step_decoded(&mut disabled, &key_event('_', KeyModifiers::SHIFT));
    assert_eq!(text(&disabled), "g_x\n");
    assert!(disabled.modal_editing.pending.is_none());

    enable_modal(&mut disabled);
    step_decoded(&mut disabled, &key_event('i', KeyModifiers::NONE));
    assert_eq!(disabled.modal_editing.mode, Mode::Insert);
    step_decoded(&mut disabled, &key_event('g', KeyModifiers::NONE));
    step_decoded(&mut disabled, &key_event('_', KeyModifiers::SHIFT));
    assert_eq!(text(&disabled), "g_g_x\n");
    assert_eq!(disabled.modal_editing.mode, Mode::Insert);
    assert!(disabled.modal_editing.pending.is_none());
}
