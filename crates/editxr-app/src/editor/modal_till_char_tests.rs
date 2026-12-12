//! R1070-663-MTC-01..03: modal `t` and `T` move just before or after a matching grapheme on the same line.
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

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_find_char (landing on the match instead of one grapheme before/after, editing the document, or moving across lines fails this test).
// traceability: untraced - R1070-663-MTC-01 (#663) `t` moves one grapheme before a later same-line match and `T` moves one grapheme after an earlier same-line match without editing (EX-663).
#[test]
fn r1070_663_mtc_01_till_moves_before_forward_and_after_backward_without_editing() {
    // 1. Gherkin scenario on "abaca": `t a` stops before forward `a`, `T b` stops after backward `b`.
    let source = "abaca\n";
    let (mut app, _dir) = normal_app(source);
    let rev = app.editor_state.document.revision().get();
    let hist = app.editor_state.document.history().applied().len();
    app.goal_screen_col = Some(4);

    app.handle_key("t");
    assert!(app.modal_editing.pending.is_some());
    app.handle_key("a");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 1));
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    assert!(app.modal_editing.pending.is_none());
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(app.caret_focus, Some(0));
    assert_eq!(text(&app), source);
    assert_eq!(app.editor_state.document.revision().get(), rev);
    assert_eq!(app.editor_state.document.history().applied().len(), hist);

    // Move to end of line (`$`), then `T b` lands at col 2 (`a`, just after `b`).
    app.handle_key("$");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 5));
    app.goal_screen_col = Some(1);
    app.handle_key("T");
    assert!(app.modal_editing.pending.is_some());
    app.handle_key("b");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    assert!(app.modal_editing.pending.is_none());
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(app.caret_focus, Some(0));
    assert_eq!(text(&app), source);
    assert_eq!(app.editor_state.document.revision().get(), rev);
    assert_eq!(app.editor_state.document.history().applied().len(), hist);

    // 2. Punctuation (`+`), space (`"space"`), digits (`2`), and till chars (`t`/`T`) in both directions.
    let (mut keys_app, _k_dir) = normal_app("a+2 btT\n");
    for (motion, target, expected_col) in [
        ("t", "2", 1),
        ("t", "b", 3),
        ("t", "T", 5),
        ("t", "t", 5),
        ("$", "", 6),
        ("T", "t", 6),
        ("T", "space", 4),
        ("T", "+", 2),
        ("T", "a", 1),
    ] {
        if motion == "$" {
            keys_app.handle_key("$");
            continue;
        }
        keys_app.handle_key(motion);
        keys_app.handle_key(target);
        assert_eq!(
            (keys_app.cursor_row, keys_app.cursor_col),
            (0, expected_col),
            "motion={motion} target={target}"
        );
        assert!(keys_app.modal_editing.pending.is_none());
    }
    assert_eq!(text(&keys_app), "a+2 btT\n");

    // 3. Multi-byte combining/ZWJ clusters and CRLF: stops at whole cluster boundaries.
    let crlf_src = "a\u{301}👩\u{200d}💻界a\r\nnext\r\n";
    let (mut uni, _u_dir) = normal_app(crlf_src);
    uni.handle_key("t");
    uni.handle_key("a");
    assert_eq!(
        (uni.cursor_row, uni.cursor_col),
        (0, "a\u{301}👩\u{200d}💻".len())
    );
    uni.handle_key("l");
    assert_eq!(
        (uni.cursor_row, uni.cursor_col),
        (0, "a\u{301}👩\u{200d}💻界".len())
    );
    uni.handle_key("T");
    uni.handle_key("👩\u{200d}💻");
    // Unsupported multi-char key leaves col unchanged; test scalar after ZWJ with single scalar `a\u{301}` vs ASCII `b`.
    assert_eq!(text(&uni), crlf_src);

    let (mut back_zwj, _bz_dir) = normal_app("xa👩\u{200d}💻yc\r\nnext\r\n");
    back_zwj.cursor_col = "xa👩\u{200d}💻yc".len() - 1;
    back_zwj.handle_key("T");
    back_zwj.handle_key("a");
    assert_eq!(
        (back_zwj.cursor_row, back_zwj.cursor_col),
        (0, "xa".len()),
        "lands at start of ZWJ cluster after `a`"
    );

    let (mut prev_comb, _pc_dir) = normal_app("xa\u{301}b\n");
    prev_comb.handle_key("t");
    prev_comb.handle_key("b");
    assert_eq!(
        (prev_comb.cursor_row, prev_comb.cursor_col),
        (0, "x".len()),
        "lands at start of combining cluster before `b`"
    );

    // 4. Read-only documents still permit non-mutating `t` and `T`.
    let (mut ro, _r_dir) = normal_app("abaca\n");
    ro.readonly = true;
    ro.handle_key("t");
    ro.handle_key("c");
    assert_eq!((ro.cursor_row, ro.cursor_col), (0, 2));
    ro.cursor_col = 4;
    ro.handle_key("T");
    ro.handle_key("b");
    assert_eq!((ro.cursor_row, ro.cursor_col), (0, 2));
}

fn assert_non_normal_till_routes() {
    // Visual mode rejects `t`/`T` without starting pending and leaves selection untouched.
    for key in ["t", "T"] {
        let (mut vis, _v_dir) = normal_app("abaca\n");
        vis.handle_key("v");
        vis.handle_key("l");
        let vis_before = state(&vis);
        let sel_before = vis.selection_range();
        vis.handle_key(key);
        assert_eq!(state(&vis), vis_before, "visual {key}");
        assert_eq!(vis.selection_range(), sel_before, "visual {key}");
        assert!(vis.modal_editing.pending.is_none(), "visual {key}");
        assert_eq!(
            vis.notification.as_deref(),
            Some("Unsupported modal subset key")
        );
        vis.handle_key("a");
        assert_eq!(state(&vis), vis_before, "follow-up visual {key}");
    }

    // Disabled, Insert, and Save-As prompt route `t`/`T` normally without starting pending.
    let (mut modes, _m_dir) = create_test_app("bc\n");
    modes.handle_key("t");
    assert_eq!(text(&modes), "tbc\n");
    assert!(modes.modal_editing.pending.is_none());
    enable_modal(&mut modes);
    modes.handle_key("i");
    modes.handle_key("T");
    assert_eq!(text(&modes), "tTbc\n");
    assert_eq!(modes.modal_editing.mode, Mode::Insert);
    assert!(modes.modal_editing.pending.is_none());
    modes.handle_key("esc");
    modes.handle_key("ctrl+shift+s");
    modes.handle_key("t");
    assert_eq!(modes.save_as_destination.as_deref(), Some("t"));
    assert!(modes.modal_editing.pending.is_none());
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_pending_key (wrapping, crossing line boundaries, or retaining stale pending state on cancel fails this test).
// traceability: untraced - R1070-663-MTC-02 R1070-663-MTC-03 (#663) no-match, line boundaries, cancellation, non-printable keys, prefixes, and non-Normal modes keep state unchanged and clear pending (EX-663).
#[test]
fn r1070_663_mtc_02_absent_match_cancel_boundaries_and_other_modes_unchanged() {
    // 1. Same-line boundary / no-wrap / no cross-line match for both `t` and `T`.
    for (motion, src, row, start_col, target) in [
        ("t", "abaca\n", 0, 4, "a"),
        ("t", "ab\nxa\n", 0, 0, "x"),
        ("t", "ab\r\nxa\r\n", 0, 0, "x"),
        ("t", "abaca\n", 0, 0, "z"),
        ("t", "ab\n", 0, 2, "a"),
        ("t", "\n", 0, 0, "a"),
        ("t", "a\u{301}\n", 0, 0, "a"),
        ("T", "abaca\n", 0, 0, "c"),
        ("T", "abaca\n", 0, 1, "c"),
        ("T", "xa\nab\n", 1, 0, "x"),
        ("T", "xa\r\nab\r\n", 1, 0, "x"),
        ("T", "abaca\n", 0, 4, "z"),
        ("T", "\n", 0, 0, "a"),
        ("T", "ba\u{301}c\n", 0, 4, "a"),
    ] {
        let (mut app, _dir) = normal_app(src);
        app.cursor_row = row;
        app.cursor_col = start_col;
        let before = state(&app);
        app.handle_key(motion);
        assert!(app.modal_editing.pending.is_some());
        app.handle_key(target);
        assert_eq!(
            state(&app),
            before,
            "motion={motion} src={src:?} row={row} col={start_col} target={target}"
        );
        assert!(app.modal_editing.pending.is_none());
    }

    // 2. Escape clears pending cleanly without leaving stale pending input.
    for motion in ["t", "T"] {
        let (mut esc_app, _e_dir) = normal_app("abaca\n");
        esc_app.cursor_col = 2;
        let before = state(&esc_app);
        esc_app.handle_key(motion);
        assert!(esc_app.modal_editing.pending.is_some());
        esc_app.handle_key("esc");
        assert_eq!(state(&esc_app), before, "esc on {motion}");
        assert!(esc_app.modal_editing.pending.is_none());
        esc_app.handle_key("l");
        assert_eq!((esc_app.cursor_row, esc_app.cursor_col), (0, 3));
    }

    // 3. Non-printable / multi-character second keys clear pending and do not leave stale pending state.
    for motion in ["t", "T"] {
        for bad_second in [
            "enter",
            "tab",
            "backspace",
            "delete",
            "up",
            "down",
            "left",
            "right",
            "f1",
            "ctrl+c",
            "alt+a",
            "shift+left",
            "ab",
            "",
        ] {
            let (mut app, _dir) = normal_app("abaca\n");
            app.cursor_col = 1;
            let before = state(&app);
            app.handle_key(motion);
            app.handle_key(bad_second);
            assert_eq!(state(&app), before, "{motion} + {bad_second:?}");
            assert!(
                app.modal_editing.pending.is_none(),
                "{motion} + {bad_second:?}"
            );
            // Verify subsequent Normal motion is routed normally (not swallowed as stale pending).
            app.handle_key("l");
            assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
        }
    }

    // 4. Count and operator prefixes are unsupported and clear pending.
    for motion in ["t", "T"] {
        for prefix in ["3", "1", "d", "c", "g"] {
            let (mut app, _dir) = normal_app("abaca\n");
            let before = state(&app);
            app.handle_key(prefix);
            app.handle_key(motion);
            assert_eq!(state(&app), before, "prefix={prefix} motion={motion}");
            assert!(app.modal_editing.pending.is_none());
            assert_eq!(
                app.notification.as_deref(),
                Some("Unsupported modal subset sequence"),
                "prefix={prefix} motion={motion}"
            );
        }
    }

    // 5. Visual, Disabled, Insert, and Save-As prompt routes stay intact.
    assert_non_normal_till_routes();
}
