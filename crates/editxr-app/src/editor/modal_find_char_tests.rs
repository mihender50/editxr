//! R1069-663-MFC: modal `f` finds the next matching grapheme on the current line.
use super::super::tests::create_test_app;
use super::super::*;
use super::Mode;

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

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_find_char (including the current cluster `*start >= col` or mutating the document fails r1069_663_mfc_01_f_finds_next_same_line_grapheme_without_editing).
// traceability: untraced - R1069-663-MFC-01 (#663) `f` followed by one printable scalar in Normal mode moves to the next matching grapheme on the same line without editing (EX-663).
#[test]
fn r1069_663_mfc_01_f_finds_next_same_line_grapheme_without_editing() {
    // 1. Gherkin scenario: caret before first `a` in "abaca" -> `fa` lands on second `a`, then third `a`.
    let source = "abaca\n";
    let (mut app, _dir) = normal_app(source);
    let rev = app.editor_state.document.revision().get();
    let hist = app.editor_state.document.history().applied().len();
    app.goal_screen_col = Some(3);

    app.handle_key("f");
    assert!(app.modal_editing.pending.is_some());
    app.handle_key("a");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    assert!(app.modal_editing.pending.is_none());
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(app.caret_focus, Some(0));
    assert_eq!(text(&app), source);
    assert_eq!(app.editor_state.document.revision().get(), rev);
    assert_eq!(app.editor_state.document.history().applied().len(), hist);

    app.handle_key("f");
    app.handle_key("a");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 4));
    assert_eq!(text(&app), source);
    assert_eq!(app.editor_state.document.revision().get(), rev);
    assert_eq!(app.editor_state.document.history().applied().len(), hist);

    // 2. Punctuation (`+`), digits (`2`), space (`"space"`), and finding `f` itself (`ff`).
    let (mut keys_app, _k_dir) = normal_app("a+2 bf\n");
    for (target, expected_col) in [("+", 1), ("2", 2), ("space", 3), ("b", 4), ("f", 5)] {
        keys_app.handle_key("f");
        keys_app.handle_key(target);
        assert_eq!(
            (keys_app.cursor_row, keys_app.cursor_col),
            (0, expected_col),
            "target {target}"
        );
        assert_eq!(keys_app.modal_editing.mode, Mode::Normal);
        assert!(keys_app.modal_editing.pending.is_none());
    }
    assert_eq!(text(&keys_app), "a+2 bf\n");

    // 3. Multi-byte grapheme clusters and CRLF: skips combining/ZWJ clusters without landing inside them.
    let (mut uni, _u_dir) = normal_app("a\u{301}👩\u{200d}💻界a\r\nnext\r\n");
    uni.handle_key("f");
    uni.handle_key("a");
    assert_eq!(
        (uni.cursor_row, uni.cursor_col),
        (0, "a\u{301}👩\u{200d}💻界".len())
    );
    assert_eq!(text(&uni), "a\u{301}👩\u{200d}💻界a\r\nnext\r\n");

    let (mut combined, _c_dir) = normal_app("ba\u{301}ca\n");
    combined.handle_key("f");
    combined.handle_key("a");
    assert_eq!(
        (combined.cursor_row, combined.cursor_col),
        (0, "ba\u{301}c".len()),
        "combining cluster is distinct from bare scalar `a`"
    );

    let (mut after_combined, _ac_dir) = normal_app("a\u{301}bc\n");
    after_combined.handle_key("f");
    after_combined.handle_key("b");
    assert_eq!(
        (after_combined.cursor_row, after_combined.cursor_col),
        (0, "a\u{301}".len())
    );

    // 4. Read-only documents still allow the non-mutating motion.
    let (mut ro, _r_dir) = normal_app("abaca\n");
    ro.readonly = true;
    ro.handle_key("f");
    ro.handle_key("c");
    assert_eq!((ro.cursor_row, ro.cursor_col), (0, 3));
    assert_eq!(ro.modal_editing.mode, Mode::Normal);
}

fn assert_non_normal_f_routes() {
    let (mut vis, _v_dir) = normal_app("abaca\n");
    vis.handle_key("v");
    vis.handle_key("l");
    let vis_before = state(&vis);
    let sel_before = vis.selection_range();
    vis.handle_key("f");
    assert_eq!(state(&vis), vis_before);
    assert_eq!(vis.selection_range(), sel_before);
    assert!(vis.modal_editing.pending.is_none());
    assert_eq!(
        vis.notification.as_deref(),
        Some("Unsupported modal subset key")
    );
    vis.handle_key("a");
    assert_eq!(state(&vis), vis_before);
    assert_eq!(vis.selection_range(), sel_before);

    let (mut modes, _m_dir) = create_test_app("bc\n");
    modes.handle_key("f");
    assert_eq!(text(&modes), "fbc\n");
    assert!(modes.modal_editing.pending.is_none());
    enable_modal(&mut modes);
    modes.handle_key("i");
    modes.handle_key("f");
    assert_eq!(text(&modes), "ffbc\n");
    assert_eq!(modes.modal_editing.mode, Mode::Insert);
    assert!(modes.modal_editing.pending.is_none());
    modes.handle_key("esc");
    modes.handle_key("ctrl+shift+s");
    modes.handle_key("f");
    assert_eq!(modes.save_as_destination.as_deref(), Some("f"));
    assert!(modes.modal_editing.pending.is_none());
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_find_char (wrapping to an earlier occurrence on the line or crossing a line boundary fails r1069_663_mfc_02_cancel_no_match_and_other_modes_do_not_move).
// traceability: untraced - R1069-663-MFC-02 R1069-663-MFC-03 (#663) no-match, line boundaries, Escape, non-printable/multi-character keys, count/operator prefixes, and non-Normal modes keep document bytes, revision, history and caret unchanged (EX-663).
#[test]
fn r1069_663_mfc_02_cancel_no_match_and_other_modes_do_not_move() {
    // 1. No wrap to prior match, no cross-line match (LF and CRLF), no match at EOL/empty line.
    let (mut no_wrap, _nw_dir) = normal_app("abaca\n");
    no_wrap.cursor_col = 4;
    let before = state(&no_wrap);
    no_wrap.handle_key("f");
    assert!(no_wrap.modal_editing.pending.is_some());
    no_wrap.handle_key("a");
    assert_eq!(state(&no_wrap), before);
    assert!(no_wrap.modal_editing.pending.is_none());

    for (src, start_col, target) in [
        ("ab\nxa\n", 0, "x"),
        ("ab\r\nxa\r\n", 0, "x"),
        ("abaca\n", 0, "z"),
        ("ab\n", 2, "a"),
        ("\n", 0, "a"),
        ("a\u{301}\n", 0, "a"),
    ] {
        let (mut app, _dir) = normal_app(src);
        app.cursor_col = start_col;
        let before = state(&app);
        app.handle_key("f");
        app.handle_key(target);
        assert_eq!(state(&app), before, "src={src:?} target={target}");
        assert!(app.modal_editing.pending.is_none());
    }

    // 2. Escape cancels pending `f` cleanly without moving or entering Insert on subsequent keys.
    let (mut esc_app, _e_dir) = normal_app("abaca\n");
    let before = state(&esc_app);
    esc_app.handle_key("f");
    assert!(esc_app.modal_editing.pending.is_some());
    esc_app.handle_key("esc");
    assert_eq!(state(&esc_app), before);
    assert!(esc_app.modal_editing.pending.is_none());
    esc_app.handle_key("l");
    assert_eq!((esc_app.cursor_row, esc_app.cursor_col), (0, 1));

    // 3. Non-printable/multi-character second keys and count/operator prefixes leave state unchanged.
    for bad_second in [
        "enter",
        "tab",
        "backspace",
        "delete",
        "up",
        "down",
        "left",
        "right",
        "home",
        "end",
        "page-up",
        "page-down",
        "f1",
        "ctrl+c",
        "ctrl+z",
        "alt+a",
        "shift+left",
        "ab",
        "",
    ] {
        let (mut app, _dir) = normal_app("abaca\n");
        app.cursor_col = 1;
        let before = state(&app);
        app.handle_key("f");
        app.handle_key(bad_second);
        assert_eq!(state(&app), before, "bad second key {bad_second:?}");
        assert!(app.modal_editing.pending.is_none());
    }
    for prefix in ["3", "1", "d", "c", "g"] {
        let (mut app, _dir) = normal_app("abaca\n");
        let before = state(&app);
        app.handle_key(prefix);
        app.handle_key("f");
        assert_eq!(state(&app), before, "prefix {prefix}");
        assert!(app.modal_editing.pending.is_none(), "prefix {prefix}");
        assert_eq!(
            app.notification.as_deref(),
            Some("Unsupported modal subset sequence"),
            "prefix {prefix}"
        );
    }

    // 4. Visual, Disabled, Insert, and prompt routes keep their existing behavior.
    assert_non_normal_f_routes();
}
