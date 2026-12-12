//! R1075-663-MBF: uncounted Normal-mode backward find, through real app dispatch.
use super::super::tests::create_test_app;
use super::super::*;
use super::Mode;

fn enable(app: &mut EditorApp) {
    app.handle_key("ctrl+r");
    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    app.handle_key("enter");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
}

fn normal(source: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(source);
    enable(&mut app);
    app.clipboard.set_internal_buffer("register sentinel");
    (app, dir)
}

#[derive(Debug, PartialEq, Eq)]
struct State {
    bytes: Vec<u8>,
    revision: u64,
    clean: bool,
    history: editxr_document::History,
    anchor: (Option<usize>, Option<usize>),
    clipboard: Option<String>,
    document: Option<editxr_core::state::DocumentKey>,
}

fn state(app: &EditorApp) -> State {
    State {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        clean: app.editor_state.document.is_clean(),
        history: app.editor_state.document.history().clone(),
        anchor: (app.selection_anchor_row, app.selection_anchor_col),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        document: app.editor_state.document_key,
    }
}

fn find(app: &mut EditorApp, target: &str) {
    app.handle_key("F");
    assert!(
        app.modal_editing.pending.is_some(),
        "F must capture its context"
    );
    app.handle_key(target);
    assert!(app.modal_editing.pending.is_none());
}

// mutant: include current cluster, take first rather than last match, or use forward search.
// traceability: untraced - R1075-663-MBF-01/05 post-v1 #663 bounded backward find (EX-663).
#[test]
fn r1075_mbf_01_nearest_prior_match_and_eol_preserve_document_state() {
    for (source, col, target, expected) in [
        ("abaca\n", 4, "a", 2),
        ("abaca\n", 5, "a", 4),
        ("aAaZ\n", 3, "A", 1),
        ("xa\n", 2, "x", 0),
        ("a+2 F\n", 5, "F", 4),
        ("a+2 F\n", 4, "space", 3),
        ("a+2 F\n", 3, "2", 2),
        ("a+2 F\n", 2, "+", 1),
    ] {
        let (mut app, _dir) = normal(source);
        app.cursor_col = col;
        app.goal_screen_col = Some(99);
        let before = state(&app);
        find(&mut app, target);
        assert_eq!(
            (app.cursor_row, app.cursor_col),
            (0, expected),
            "{source:?} {target}"
        );
        assert_eq!(state(&app), before);
        assert_eq!(app.goal_screen_col, None);
        assert_eq!(app.caret_focus, Some(0));
        assert_eq!(app.modal_editing.mode, Mode::Normal);
    }
}

// mutant: wrap to a later cluster or scan across a physical line terminator.
// traceability: untraced - R1075-663-MBF-01/02 no wrap, zero matches, LF/CRLF and zero column (EX-663).
#[test]
fn r1075_mbf_02_no_match_zero_column_and_line_boundaries_are_noops() {
    for (source, row, col, target) in [
        ("abaca\n", 0, 0, "a"),
        ("abaca\n", 0, 1, "c"),
        ("abaca\n", 0, 4, "z"),
        ("x\nab\n", 1, 2, "x"),
        ("x\r\nab\r\n", 1, 2, "x"),
        ("abc\r\n", 0, 3, "z"),
        ("\n", 0, 0, "a"),
        ("\r\n", 0, 0, "a"),
        ("", 0, 0, "a"),
    ] {
        let (mut app, _dir) = normal(source);
        app.cursor_row = row;
        app.cursor_col = col;
        let before = state(&app);
        find(&mut app, target);
        assert_eq!((app.cursor_row, app.cursor_col), (row, col), "{source:?}");
        assert_eq!(state(&app), before);
    }
}

// mutant: compare scalar prefixes or return an offset within a multiscalar cluster.
// traceability: untraced - R1075-663-MBF-01/02/05 Unicode exact whole-cluster matching (EX-663).
#[test]
fn r1075_mbf_03_unicode_whole_clusters_and_partial_clusters() {
    for (source, col, target, expected) in [
        ("éxéz\n", "éxé".len(), "é", "éx".len()),
        ("界a界z\r\n", "界a界".len(), "界", "界a".len()),
        (
            "a\u{301}a👩\u{200d}💻b\n",
            "a\u{301}a👩\u{200d}💻".len(),
            "a",
            "a\u{301}".len(),
        ),
        ("a\u{301}b\n", "a\u{301}".len(), "a", "a\u{301}".len()),
        ("a\u{301}b\n", "a\u{301}".len(), "\u{301}", "a\u{301}".len()),
        (
            "👩\u{200d}💻b\n",
            "👩\u{200d}💻".len(),
            "👩",
            "👩\u{200d}💻".len(),
        ),
        (
            "👩\u{200d}💻b\n",
            "👩\u{200d}💻".len(),
            "💻",
            "👩\u{200d}💻".len(),
        ),
    ] {
        let (mut app, _dir) = normal(source);
        app.cursor_col = col;
        let before = state(&app);
        find(&mut app, target);
        assert_eq!(app.cursor_col, expected, "{source:?} {target:?}");
        assert_eq!(state(&app), before);
        assert!(source.is_char_boundary(app.cursor_col));
    }
}

// mutant: skip the captured revision/position/anchor checks or keep pending on Escape.
// traceability: untraced - R1075-663-MBF-03 stale captured state and cancel do not replay targets (EX-663).
#[test]
fn r1075_mbf_04_escape_and_stale_context_cancel() {
    for change in [
        "caret", "revision", "anchor", "mode", "insert", "raw", "escape",
    ] {
        let (mut app, _dir) = normal("abaca\n");
        app.cursor_col = 4;
        app.handle_key("F");
        assert!(app.modal_editing.pending.is_some());
        match change {
            "caret" => app.cursor_col = 3,
            "revision" => {
                assert!(app.commit_replace(0, 0, "!", "external-fixture"));
            }
            "anchor" => {
                app.selection_anchor_row = Some(0);
                app.selection_anchor_col = Some(1);
            }
            "mode" => app.modal_editing.mode = Mode::Visual,
            "insert" => app.modal_editing.mode = Mode::Insert,
            "raw" => app.raw_view = false,
            "escape" => {
                app.handle_key("esc");
                assert!(app.modal_editing.pending.is_none());
            }
            _ => unreachable!(),
        }
        let before = state(&app);
        let caret = (app.cursor_row, app.cursor_col);
        // After Escape the next key is a fresh Normal command, not an operand.
        app.handle_key(if change == "escape" { "h" } else { "a" });
        let expected = if change == "escape" { (0, 3) } else { caret };
        assert_eq!((app.cursor_row, app.cursor_col), expected, "{change}");
        assert_eq!(state(&app), before, "{change}");
        assert!(app.modal_editing.pending.is_none());
    }
}

// mutant: drop the pending context when its document lifetime changes and replay target as typing.
// traceability: untraced - R1075-663-MBF-03/05 changed document lifetime cannot receive an old target (EX-663).
#[test]
fn r1075_mbf_05_replaced_document_lifetime_does_not_receive_target() {
    let (mut app, _dir) = normal("abaca\n");
    app.cursor_col = 4;
    app.handle_key("F");
    assert!(app.modal_editing.pending.is_some());
    let key = app.editor_state.document_key.unwrap();
    app.editor_state.document_key = Some(editxr_core::state::DocumentKey {
        editor_instance_id: key.editor_instance_id,
        open_generation: key.open_generation + 1,
    });
    let before = state(&app);
    app.handle_key("a");
    assert_eq!(state(&app), before);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 4));
    assert!(app.modal_editing.pending.is_none());
    assert_eq!(app.modal_editing.mode, Mode::Disabled);
    app.handle_key("q");
    assert!(
        String::from_utf8(app.document_bytes())
            .unwrap()
            .contains('q'),
        "only one stale target is consumed"
    );
}

// mutant: move pending target dispatch below generic modifier routing, admitting Delete/navigation/paste.
// traceability: untraced - R1075-663-MBF-03/04 invalid operands and unsupported prefixes never edit (EX-663).
#[test]
fn r1075_mbf_06_invalid_operands_and_prefixes_keep_existing_denials() {
    for key in [
        "enter", "delete", "tab", "left", "ctrl+c", "ctrl+z", "ctrl+v", "alt+a", "f1", "ab", "",
    ] {
        let (mut app, _dir) = normal("abaca\n");
        app.cursor_col = 4;
        let before = state(&app);
        find(&mut app, key);
        assert_eq!(state(&app), before, "{key}");
        assert_eq!((app.cursor_row, app.cursor_col), (0, 4));
    }
    for prefix in ["1", "3", "d", "c", "g"] {
        let (mut app, _dir) = normal("abaca\n");
        app.cursor_col = 4;
        let before = state(&app);
        app.handle_key(prefix);
        app.handle_key("F");
        assert_eq!(state(&app), before);
        assert!(app.modal_editing.pending.is_none());
        assert_eq!(
            app.notification.as_deref(),
            Some("Unsupported modal subset sequence")
        );
    }
}

// mutant: enable F in Visual/Insert/disabled or steal input from a higher-priority prompt.
// traceability: untraced - R1075-663-MBF-04 original routes and existing f/t/T remain unchanged (EX-663).
#[test]
fn r1075_mbf_07_modes_prompt_and_existing_find_controls() {
    let (mut app, _dir) = create_test_app("bc\n");
    app.handle_key("F");
    assert_eq!(app.document_bytes(), b"Fbc\n");
    enable(&mut app);
    app.handle_key("i");
    app.handle_key("F");
    assert_eq!(app.document_bytes(), b"FFbc\n");
    assert_eq!(app.modal_editing.mode, Mode::Insert);
    app.handle_key("esc");
    app.handle_key("ctrl+shift+s");
    app.handle_key("F");
    assert_eq!(app.save_as_destination.as_deref(), Some("F"));
    assert!(app.modal_editing.pending.is_none());

    let (mut vis, _dir) = normal("abaca\n");
    vis.handle_key("v");
    vis.handle_key("l");
    let before = state(&vis);
    vis.handle_key("F");
    assert_eq!(state(&vis), before);
    assert!(vis.modal_editing.pending.is_none());
    for (op, col, expected) in [("f", 0, 2), ("t", 0, 1), ("T", 4, 3)] {
        let (mut ctrl, _dir) = normal("abaca\n");
        ctrl.cursor_col = col;
        ctrl.handle_key(op);
        ctrl.handle_key("a");
        assert_eq!(ctrl.cursor_col, expected, "{op}");
    }
}

// mutant: edit source or clear undo/redo while carrying out the motion.
// traceability: untraced - R1075-663-MBF-05 read-only and populated history/redo remain untouched (EX-663).
#[test]
fn r1075_mbf_08_readonly_dirty_and_redo_preserved() {
    let (mut app, _dir) = normal("abaca\n");
    assert!(app.commit_replace(0, 0, "!", "fixture-one"));
    assert!(app.commit_replace(0, 0, "?", "fixture-two"));
    app.apply_history(editxr_core::history::HistoryIntent::Undo);
    assert!(app.editor_state.document.history().can_redo());
    app.readonly = true;
    app.cursor_col = 5;
    let before = state(&app);
    find(&mut app, "a");
    assert_eq!(app.cursor_col, 3);
    assert_eq!(state(&app), before);
}

// mutant: include current match or change active-document identity during the motion.
// traceability: untraced - R1075-663-MBF-05 real tab switching preserves the parked secondary document (EX-663).
#[test]
fn r1075_mbf_09_secondary_document_ownership_is_preserved() {
    let (mut app, dir) = normal("abaca\n");
    app.cursor_col = 4;
    let first = app.editor_state.document_key;
    let second = dir.write("second.md", b"secondary abaca\n");
    app.handle_key("ctrl+p");
    app.command_palette.set_query("open document");
    app.handle_key("enter");
    for ch in second.to_str().unwrap().chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
    assert_ne!(app.editor_state.document_key, first);
    assert_eq!(app.document_bytes(), b"secondary abaca\n");
    let parked = state(&app);
    let parked_caret = (app.cursor_row, app.cursor_col);
    app.handle_key("ctrl+page-up");
    assert_eq!(app.editor_state.document_key, first);
    let before = state(&app);
    find(&mut app, "a");
    assert_eq!(app.cursor_col, 2);
    assert_eq!(state(&app), before);
    app.handle_key("ctrl+page-down");
    assert_eq!(state(&app), parked);
    assert_eq!((app.cursor_row, app.cursor_col), parked_caret);
}

fn second_tab(app: &mut EditorApp, dir: &crate::testutil::ScratchDir) {
    let path = dir.write("other.md", b"other abaca\n");
    app.handle_key("ctrl+p");
    app.command_palette.set_query("open document");
    app.handle_key("enter");
    for ch in path.to_str().unwrap().chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
}

// mutant: leave the source F parked instead of refusing its operand at the tab boundary.
// traceability: untraced - R1075-663-MBF-03/05 hostile R2 real tab cancellation (EX-663).
#[test]
fn r1075_mbf_10_real_tab_switch_consumes_stale_operand_once() {
    for destination_mode in [Mode::Disabled, Mode::Normal, Mode::Insert] {
        let (mut app, dir) = normal("abaca\n");
        app.cursor_col = 4;
        let first = app.editor_state.document_key;
        second_tab(&mut app, &dir);
        if destination_mode != Mode::Disabled {
            enable(&mut app);
            if destination_mode == Mode::Insert {
                app.handle_key("i");
            }
        }
        assert_eq!(app.modal_editing.mode, destination_mode);
        app.handle_key("ctrl+page-up");
        assert_eq!(app.editor_state.document_key, first);
        let first_before = state(&app);
        app.handle_key("F");
        assert!(app.modal_editing.pending.is_some());
        app.handle_key("ctrl+page-down");
        assert_ne!(app.editor_state.document_key, first);
        let before = state(&app);
        let caret = (app.cursor_row, app.cursor_col);
        app.handle_key("a");
        assert_eq!(
            state(&app),
            before,
            "stale operand edited {destination_mode:?} tab"
        );
        assert_eq!((app.cursor_row, app.cursor_col), caret);
        assert!(app.modal_editing.pending.is_none());
        assert_eq!(app.modal_editing.mode, destination_mode);
        if destination_mode != Mode::Normal {
            app.handle_key("z");
            assert_eq!(app.document_bytes(), b"zother abaca\n");
        }
        app.handle_key("ctrl+page-up");
        assert_eq!(state(&app), first_before);
        assert!(
            app.modal_editing.pending.is_none(),
            "source F must not resume"
        );
    }
}

// mutant: transport the old pending context without marking it refused; a round trip matches again.
// traceability: untraced - R1075-663-MBF-03/05 returning before the operand cannot revive F (EX-663).
#[test]
fn r1075_mbf_11_tab_round_trip_cannot_revive_cancelled_find() {
    let (mut app, dir) = normal("abaca\n");
    app.cursor_col = 4;
    let first = app.editor_state.document_key;
    second_tab(&mut app, &dir);
    app.handle_key("ctrl+page-up");
    let before = state(&app);
    app.handle_key("F");
    app.handle_key("ctrl+page-down");
    app.handle_key("ctrl+page-up");
    assert_eq!(app.editor_state.document_key, first);
    app.handle_key("a");
    assert_eq!(state(&app), before);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 4));
    assert!(app.modal_editing.pending.is_none());
    find(&mut app, "a");
    assert_eq!(app.cursor_col, 2, "fresh F must still work after refusal");
}

// mutant: indiscriminately swallow fresh input or cancel F when no document switched.
// traceability: untraced - R1075-663-MBF-03/04 real activation and fresh typing controls (EX-663).
#[test]
fn r1075_mbf_12_tab_switch_without_find_preserves_fresh_typing() {
    let (mut app, dir) = normal("abaca\n");
    app.cursor_col = 4;
    app.handle_key("F");
    app.handle_key("ctrl+page-down"); // One tab: no activation/lifetime change.
    app.handle_key("a");
    assert_eq!(app.cursor_col, 2);
    second_tab(&mut app, &dir);
    app.handle_key("a");
    assert_eq!(app.document_bytes(), b"aother abaca\n");
}
