//! R935 #668 behavioral contracts through the ordinary palette/key/paste routes.
//! Prepared during R946a; no runtime result is implied by these test definitions.

use super::tests::create_test_app;
use super::*;

fn text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).expect("UTF-8 fixture")
}

fn revision(app: &EditorApp) -> u64 {
    app.editor_state.document.revision().get()
}

fn keys(app: &mut EditorApp, names: &[&str]) {
    for name in names {
        app.handle_key(name);
    }
}

fn raw_app(source: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(source);
    let _ = app.render_frame(80, 24);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    assert!(app.raw_view);
    (app, dir)
}

fn palette(app: &mut EditorApp, title: &str, id: &str) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query(title);
    let command = app
        .command_palette
        .selected_command()
        .expect("palette action exists");
    assert_eq!(command.id.as_str(), id);
    assert!(command.is_enabled, "{:?}", command.disabled_reason);
    app.handle_key("enter");
}

fn enable(app: &mut EditorApp) {
    let was_enabled = app.status_line(120).0.contains("Emacs subset");
    palette(app, "Toggle Emacs-style subset", "edit.toggle_emacs_subset");
    assert_ne!(app.status_line(120).0.contains("Emacs subset"), was_enabled);
}

// traceability: untraced - R935-EMACS-01 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_opt_in_and_disable_preserve_source_revision_and_default_typing() {
    let (mut app, _dir) = raw_app("abc\n");
    app.handle_key("x");
    assert_eq!(text(&app), "xabc\n");
    let before = revision(&app);
    enable(&mut app);
    assert_eq!(revision(&app), before);
    assert_eq!(text(&app), "xabc\n");
    enable(&mut app);
    assert_eq!(revision(&app), before);
    app.handle_key("z");
    assert_eq!(text(&app), "xzabc\n");
}

// traceability: untraced - R935-EMACS-01 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_rendered_activation_has_exact_disabled_reason() {
    let (mut app, _dir) = create_test_app("abc\n");
    let _ = app.render_frame(80, 24);
    assert!(!app.raw_view);
    app.handle_key("ctrl+p");
    app.command_palette.set_query("Toggle Emacs-style subset");
    let command = app
        .command_palette
        .selected_command()
        .expect("discoverable action");
    assert_eq!(command.id, "edit.toggle_emacs_subset");
    assert!(!command.is_enabled);
    assert_eq!(
        command.disabled_reason.as_deref(),
        Some("Switch to raw source (Ctrl+R) first")
    );
    app.handle_key("enter");
    assert_eq!(text(&app), "abc\n");
    assert_eq!(revision(&app), 0);
}

// traceability: untraced - R935-EMACS-02 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_mark_survives_plain_arrow_pre_and_post_hooks() {
    let (mut app, _dir) = raw_app("abc\n");
    enable(&mut app);
    keys(&mut app, &["ctrl+space", "right", "right"]);
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(0))
    );
    assert_eq!(app.selection_range(), Some((0, 2)));
    keys(&mut app, &["ctrl+b", "ctrl+e"]);
    assert_eq!(app.selection_range(), Some((0, 3)));
    assert_eq!(revision(&app), 0);
}

// traceability: untraced - R935-EMACS-02 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_backward_moves_whole_clusters_and_clamps_at_logical_start() {
    let source = "a\u{301}漢👩‍💻\r\nnext";
    let (mut app, _dir) = raw_app(source);
    enable(&mut app);
    app.handle_key("ctrl+e");
    assert_eq!((app.cursor_row, app.cursor_col), (0, "a\u{301}漢👩‍💻".len()));
    app.handle_key("ctrl+b");
    assert_eq!(app.cursor_col, "a\u{301}漢".len());
    app.handle_key("ctrl+b");
    assert_eq!(app.cursor_col, "a\u{301}".len());
    keys(&mut app, &["ctrl+b", "ctrl+b"]);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(text(&app), source);
}

// traceability: untraced - R935-EMACS-03 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_kill_suffix_then_whole_crlf_is_two_undoable_transactions() {
    let (mut app, _dir) = raw_app("abc\r\ndef\r\n");
    enable(&mut app);
    app.handle_key("right");
    app.handle_key("ctrl+k");
    assert_eq!(text(&app), "a\r\ndef\r\n");
    assert_eq!(revision(&app), 1);
    app.handle_key("ctrl+k");
    assert_eq!(text(&app), "adef\r\n");
    assert_eq!(revision(&app), 2);
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "a\r\ndef\r\n");
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "abc\r\ndef\r\n");
    keys(&mut app, &["ctrl+y", "ctrl+y"]);
    assert_eq!(text(&app), "adef\r\n");
}

// traceability: untraced - R935-EMACS-03 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_region_kill_requires_active_nonempty_mark_and_undo_restores_bytes() {
    let (mut app, _dir) = raw_app("a漢b\n");
    enable(&mut app);
    app.handle_key("ctrl+w");
    assert_eq!(text(&app), "a漢b\n");
    assert_eq!(revision(&app), 0);
    keys(&mut app, &["right", "ctrl+space", "right", "ctrl+w"]);
    assert_eq!(text(&app), "ab\n");
    assert_eq!(revision(&app), 1);
    app.handle_key("alt+y");
    assert_eq!(text(&app), "a漢b\n");
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "ab\n");
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "a漢b\n");
}

// traceability: untraced - R935-EMACS-04 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_exact_entry_limit_kills_and_over_limit_preserves_source_and_empty_ring() {
    for size in [64 * 1024, 64 * 1024 + 1] {
        let source = "x".repeat(size);
        let (mut app, _dir) = raw_app(&source);
        enable(&mut app);
        app.handle_key("ctrl+k");
        if size == 64 * 1024 {
            assert_eq!(text(&app), "");
            assert_eq!(revision(&app), 1);
            app.handle_key("alt+y");
            assert_eq!(text(&app), source);
            assert_eq!(revision(&app), 2);
        } else {
            assert_eq!(text(&app), source);
            assert_eq!(revision(&app), 0);
            app.handle_key("alt+y");
            assert_eq!(text(&app), source);
            assert_eq!(revision(&app), 0);
        }
    }
}

// traceability: untraced - R935-EMACS-04/05 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_ninth_kill_evicts_whole_oldest_entry_and_pop_cycles_eight() {
    let (mut app, _dir) = raw_app("012345678");
    enable(&mut app);
    for _ in 0..9 {
        keys(&mut app, &["ctrl+space", "right", "ctrl+w"]);
    }
    assert_eq!(text(&app), "");
    assert_eq!(revision(&app), 9);
    app.handle_key("alt+y");
    assert_eq!(text(&app), "8");
    for expected in ["7", "6", "5", "4", "3", "2", "1", "8"] {
        app.handle_key("alt+shift+y");
        assert_eq!(text(&app), expected);
    }
}

// traceability: untraced - R935-EMACS-05 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_intervening_key_and_undo_invalidate_yank_pop_without_edit() {
    let (mut app, _dir) = raw_app("abc\n");
    enable(&mut app);
    keys(&mut app, &["ctrl+k", "ctrl+k", "alt+y", "left"]);
    let before = (text(&app), revision(&app));
    app.handle_key("alt+shift+y");
    assert_eq!((text(&app), revision(&app)), before);
    keys(&mut app, &["alt+y", "ctrl+z"]);
    let after_undo = (text(&app), revision(&app));
    app.handle_key("alt+shift+y");
    assert_eq!((text(&app), revision(&app)), after_undo);
}

// traceability: untraced - R935-EMACS-06/07 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_search_query_and_paste_preview_then_cancel_without_document_edits() {
    let (mut app, _dir) = raw_app("one 漢 two 漢\n");
    enable(&mut app);
    keys(&mut app, &["right", "ctrl+space", "right"]);
    let original = (
        app.cursor_row,
        app.cursor_col,
        app.selection_anchor_row,
        app.selection_anchor_col,
    );
    app.handle_key("alt+s");
    app.handle_paste("漢");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 4));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (original.2, original.3)
    );
    app.handle_key("alt+s");
    assert_eq!(app.cursor_col, "one 漢 two ".len());
    app.handle_key("esc");
    assert_eq!(
        (
            app.cursor_row,
            app.cursor_col,
            app.selection_anchor_row,
            app.selection_anchor_col
        ),
        original
    );
    assert_eq!(text(&app), "one 漢 two 漢\n");
    assert_eq!(revision(&app), 0);
}

// traceability: untraced - R935-EMACS-06/07 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_search_no_match_accepts_origin_instead_of_previous_hit() {
    let (mut app, _dir) = raw_app("abc abc\n");
    enable(&mut app);
    keys(&mut app, &["right", "alt+s", "a"]);
    assert_eq!(app.cursor_col, 4);
    app.handle_key("z");
    assert_eq!(app.cursor_col, 1);
    app.handle_key("enter");
    assert_eq!(app.cursor_col, 1);
    assert_eq!(text(&app), "abc abc\n");
    assert_eq!(revision(&app), 0);
}

// traceability: untraced - R935-EMACS-08 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_readonly_kill_cannot_populate_ring_or_edit() {
    let (mut app, _dir) = raw_app("abc\n");
    app.readonly = true;
    enable(&mut app);
    keys(&mut app, &["ctrl+k", "alt+y"]);
    assert_eq!(text(&app), "abc\n");
    assert_eq!(revision(&app), 0);
    app.readonly = false;
    app.handle_key("alt+y");
    assert_eq!(text(&app), "abc\n");
    assert_eq!(revision(&app), 0);
}

// traceability: untraced - R935-EMACS-08 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_palette_owns_text_before_subset_search_and_kill() {
    let (mut app, _dir) = raw_app("abc\n");
    enable(&mut app);
    app.handle_key("ctrl+p");
    keys(&mut app, &["a", "ctrl+k", "alt+s"]);
    assert!(app.command_palette.is_open());
    assert_eq!(app.command_palette.query(), "a");
    assert_eq!(text(&app), "abc\n");
    assert_eq!(revision(&app), 0);
}

// traceability: untraced - R935-EMACS-09 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_disable_clears_ring_and_view_transition_restores_default_route() {
    let (mut app, _dir) = raw_app("abc\n");
    enable(&mut app);
    app.handle_key("ctrl+k");
    assert_eq!(text(&app), "\n");
    enable(&mut app);
    enable(&mut app);
    app.handle_key("alt+y");
    assert_eq!(text(&app), "\n");
    app.handle_key("ctrl+r");
    assert!(!app.raw_view);
    app.handle_key("ctrl+r");
    keys(&mut app, &["ctrl+space", "right"]);
    assert_eq!(app.selection_anchor_row, None);
    assert_eq!(app.selection_anchor_col, None);
}

// traceability: untraced - R935-EMACS-02 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_next_line_is_logical_even_with_soft_wrap_and_retains_goal_column() {
    let (mut app, _dir) = raw_app("abcdef\n漢\nabcdef\n");
    app.set_soft_wrap(true);
    let _ = app.render_frame(3, 8);
    enable(&mut app);
    keys(&mut app, &["ctrl+e", "ctrl+space", "ctrl+n"]);
    assert_eq!((app.cursor_row, app.cursor_col), (1, "漢".len()));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(6))
    );
    app.handle_key("ctrl+n");
    assert_eq!((app.cursor_row, app.cursor_col), (2, 6));
    keys(&mut app, &["ctrl+n", "ctrl+n"]);
    assert_eq!((app.cursor_row, app.cursor_col), (3, 0));
    assert_eq!(revision(&app), 0);
}

// traceability: untraced - R935-EMACS-03/04 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_semantic_denial_does_not_publish_kill_payload_to_ring() {
    let (mut app, _dir) = raw_app("abc\n");
    enable(&mut app);
    // Leave the app guard open, so this exercises the reducer's independent denial.
    app.editor_state.set_read_only(true);
    app.handle_key("ctrl+k");
    assert_eq!(text(&app), "abc\n");
    assert_eq!(revision(&app), 0);
    app.editor_state.set_read_only(false);
    app.handle_key("alt+y");
    assert_eq!(text(&app), "abc\n");
    assert_eq!(revision(&app), 0);
}

// traceability: untraced - R935-EMACS-04 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_injected_preparation_allocation_denial_preserves_source_and_ring() {
    let (mut app, _dir) = raw_app("abc\ndef\n");
    enable(&mut app);
    app.handle_key("ctrl+k");
    keys(&mut app, &["down", "home"]);
    let before = (text(&app), revision(&app));
    app.emacs.deny_preparation_allocation = true;
    app.handle_key("ctrl+k");
    assert_eq!((text(&app), revision(&app)), before);
    app.emacs.deny_preparation_allocation = false;
    app.handle_key("alt+y");
    assert_eq!(text(&app), "\nabcdef\n");
}

// traceability: untraced - R935-EMACS-04 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_total_payload_bound_evicts_a_whole_oldest_entry() {
    let chunks = ["a", "b", "c", "d", "e"].map(|s| s.repeat(64 * 1024 - 1));
    let source = chunks.join("\n") + "\n";
    let (mut app, _dir) = raw_app(&source);
    enable(&mut app);
    for _ in 0..5 {
        // A whole logical line is exactly 64 KiB, including its LF.
        keys(&mut app, &["ctrl+space", "down", "home", "ctrl+w"]);
    }
    assert_eq!(text(&app), "");
    assert_eq!(revision(&app), 5);
    app.handle_key("alt+y");
    assert_eq!(text(&app), format!("{}\n", chunks[4]));
    for index in [3, 2, 1, 4] {
        app.handle_key("alt+shift+y");
        assert_eq!(text(&app), format!("{}\n", chunks[index]));
    }

    // The smallest over-total case: four whole 64-KiB entries, then one byte.
    let source = chunks[..4].join("\n") + "\ne";
    let (mut app, _dir) = raw_app(&source);
    enable(&mut app);
    for _ in 0..4 {
        keys(&mut app, &["ctrl+space", "down", "home", "ctrl+w"]);
    }
    assert_eq!(text(&app), "e");
    app.handle_key("ctrl+k");
    assert_eq!(text(&app), "");
    app.handle_key("alt+y");
    assert_eq!(text(&app), "e");
    for index in [3, 2, 1] {
        app.handle_key("alt+shift+y");
        assert_eq!(text(&app), format!("{}\n", chunks[index]));
    }
    app.handle_key("alt+shift+y");
    assert_eq!(text(&app), "e", "the complete oldest entry was evicted");
}

// traceability: untraced - R935-EMACS-05/09 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_new_lifetime_at_same_revision_clears_ring_and_pop_authority() {
    let (mut app, _dir) = raw_app("abc\n");
    enable(&mut app);
    keys(&mut app, &["ctrl+k", "alt+y"]);
    let mut identity = app.editor_state.document_key.expect("installed lifetime");
    identity.open_generation += 1;
    app.editor_state.document_key = Some(identity);
    let before = (text(&app), revision(&app));
    app.handle_key("alt+shift+y");
    assert_eq!((text(&app), revision(&app)), before);
    enable(&mut app);
    app.handle_key("alt+y");
    assert_eq!((text(&app), revision(&app)), before);
}

// traceability: untraced - R935-EMACS-05 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_mouse_and_ordinary_paste_invalidate_pop() {
    let (mut app, _dir) = raw_app("abc\n");
    enable(&mut app);
    keys(&mut app, &["ctrl+k", "alt+y"]);
    app.handle_mouse(&MouseInput::ViewportScroll { lines: 1 });
    let before = (text(&app), revision(&app));
    app.handle_key("alt+shift+y");
    assert_eq!((text(&app), revision(&app)), before);
    app.handle_key("alt+y");
    app.handle_paste("x");
    let after_paste = (text(&app), revision(&app));
    app.handle_key("alt+shift+y");
    assert_eq!((text(&app), revision(&app)), after_paste);
}

// traceability: untraced - R935-EMACS-06/07 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_query_limit_refuses_whole_paste_and_backspace_removes_whole_cluster() {
    let query = "x".repeat(256);
    let (mut app, _dir) = raw_app(&format!("--{query}--\n"));
    enable(&mut app);
    app.handle_key("alt+s");
    app.handle_paste(&query);
    assert_eq!(app.cursor_col, 2);
    app.handle_key("y");
    assert_eq!(
        app.cursor_col, 2,
        "limit+1 key preserves the existing preview"
    );
    app.handle_paste("yz");
    assert_eq!(
        app.cursor_col, 2,
        "over-limit paste preserves the existing preview"
    );
    app.handle_key("enter");
    assert_eq!(text(&app), format!("--{query}--\n"));
    keys(&mut app, &["home", "alt+s"]);
    app.handle_paste("👩‍💻");
    app.handle_key("backspace");
    assert_eq!(app.cursor_col, 0, "the whole query cluster was removed");
    assert_eq!(revision(&app), 0);
}

// traceability: untraced - R935-EMACS-06 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_document_search_limit_accepts_exact_and_refuses_over_without_typing_query() {
    for size in [1024 * 1024, 1024 * 1024 + 1] {
        let source = format!("{}z", "x".repeat(size - 1));
        let (mut app, _dir) = raw_app(&source);
        enable(&mut app);
        app.handle_key("alt+s");
        if size == 1024 * 1024 {
            app.handle_key("z");
            assert_eq!(app.cursor_col, size - 1);
            app.handle_key("esc");
            assert_eq!(app.cursor_col, 0);
        } else {
            assert!(app
                .notification
                .as_deref()
                .is_some_and(|s| s.contains("exceeds 1 MiB")));
            assert_eq!(app.cursor_col, 0);
        }
        assert_eq!(text(&app), source);
        assert_eq!(revision(&app), 0);
    }
}

// traceability: untraced - R935-EMACS-06/07 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_search_wraps_both_directions_and_rejects_partial_graphemes() {
    let (mut app, _dir) = raw_app("a\u{301} a a\u{301}\n");
    enable(&mut app);
    keys(&mut app, &["alt+s", "a"]);
    assert_eq!(app.cursor_col, "a\u{301} ".len());
    keys(&mut app, &["alt+s", "alt+r"]);
    assert_eq!(app.cursor_col, "a\u{301} ".len());
    app.handle_key("backspace");
    app.handle_paste("a\u{301}");
    assert_eq!(app.cursor_col, 0);
    app.handle_key("alt+r");
    assert_eq!(app.cursor_col, "a\u{301} a ".len());
    assert_eq!(revision(&app), 0);
}

// traceability: untraced - R935-EMACS-07 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_external_revision_cancels_search_without_stale_restore_or_query_edit() {
    for paste in [false, true] {
        let (mut app, _dir) = raw_app("abc abc\n");
        enable(&mut app);
        keys(&mut app, &["right", "alt+s", "a"]);
        assert_eq!(app.cursor_col, 4);
        assert!(app.commit_replace(0, 0, "!", "external-fixture"));
        let before = (text(&app), revision(&app), app.cursor_row, app.cursor_col);
        if paste {
            app.handle_paste("query");
        } else {
            app.handle_key("x");
        }
        assert_eq!(
            (text(&app), revision(&app), app.cursor_row, app.cursor_col),
            before
        );
    }
}

// traceability: untraced - R935-EMACS-08 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_reserved_palette_key_cancels_search_then_opens_original_palette_once() {
    let (mut app, _dir) = raw_app("abc abc\n");
    enable(&mut app);
    keys(&mut app, &["right", "alt+s", "a"]);
    assert_eq!(app.cursor_col, 4);
    app.handle_key("ctrl+p");
    assert!(app.command_palette.is_open());
    assert_eq!(app.cursor_col, 1);
    app.handle_key("q");
    assert_eq!(app.command_palette.query(), "q");
    assert_eq!(text(&app), "abc abc\n");
    assert_eq!(revision(&app), 0);
}

// traceability: untraced - R935-EMACS-01/08 post-v1 unmapped contract; protected manifest authority is separate.
#[test]
fn emacs_status_tag_preserves_error_severity_at_narrow_width() {
    let (mut app, _dir) = raw_app("漢👩‍💻\n");
    enable(&mut app);
    app.notification = Some("Cannot edit: fixture denial".into());
    for width in [1, 2, 3, 24, 80] {
        let (line, severity, message) = app.status_line(width);
        assert!(
            text_columns(&line) <= usize::from(width),
            "width {width}: {line:?}"
        );
        assert_eq!(severity, Some(NotificationSeverity::Error));
        assert_eq!(message.as_deref(), Some("Cannot edit: fixture denial"));
        let _ = app.render_frame(width, 8);
    }
}

// traceability: untraced - R935-EMACS-01 post-v1 profile exclusion; protected manifest authority is separate.
#[test]
fn emacs_activation_refuses_an_existing_modal_profile_without_changing_it() {
    let (mut app, _dir) = raw_app("abc\n");
    palette(
        &mut app,
        "Toggle modal editing subset",
        "edit.toggle_modal_subset",
    );
    assert!(app.status_line(120).0.contains("Normal"));
    palette(
        &mut app,
        "Toggle Emacs-style subset",
        "edit.toggle_emacs_subset",
    );
    assert!(!app.status_line(120).0.contains("Emacs subset"));
    assert!(app.status_line(120).0.contains("Normal"));
    assert!(app
        .notification
        .as_deref()
        .unwrap()
        .contains("another input profile"));
    assert_eq!((text(&app), revision(&app)), ("abc\n".into(), 0));
}

// traceability: untraced - R935-EMACS-01 post-v1 profile exclusion; protected manifest authority is separate.
#[test]
fn emacs_active_profile_refuses_modal_activation_in_the_central_palette_route() {
    let (mut app, _dir) = raw_app("abc\n");
    enable(&mut app);
    palette(
        &mut app,
        "Toggle modal editing subset",
        "edit.toggle_modal_subset",
    );
    assert!(!app.status_line(120).0.contains("Normal"));
    assert!(app.status_line(120).0.contains("Emacs subset"));
    assert!(app
        .notification
        .as_deref()
        .unwrap()
        .contains("another input profile"));
    assert_eq!((text(&app), revision(&app)), ("abc\n".into(), 0));
}

// traceability: untraced - R935-EMACS-01/08 coverage of existing conflict authority; protected manifest authority is separate.
#[test]
fn emacs_conflict_owner_blocks_subset_keys_and_omits_its_palette_actions() {
    for key in [
        "ctrl+k",
        "ctrl+w",
        "alt+y",
        "alt+shift+y",
        "ctrl+space",
        "alt+s",
    ] {
        let (mut app, _dir) = raw_app("abc\n");
        enable(&mut app);
        app.editor_state.conflict_modal = Some(editxr_core::state::ConflictModal {
            local_revision: app.editor_state.document.revision(),
            disk_identity: editxr_core::state::DiskIdentity {
                len: 1,
                modified: None,
                unix_ids: None,
                content_sha256: None,
            },
            path_key: app.editor_state.path_key.clone().unwrap(),
        });
        app.handle_key(key);
        assert_eq!((text(&app), revision(&app)), ("abc\n".into(), 0), "{key}");
        assert!(app.editor_state.conflict_modal.is_some(), "{key}");
    }
    let mut palette = CommandPalette::new();
    palette.open(PaletteContext {
        in_conflict_modal: true,
        ..Default::default()
    });
    palette.configure_emacs_subset(true, true);
    assert!(palette
        .filtered_commands()
        .iter()
        .all(|c| !c.id.starts_with("edit.emacs_") && c.id != "edit.toggle_emacs_subset"));
}

fn open_second_tab(app: &mut EditorApp, path: &std::path::Path) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query("open document");
    app.handle_key("enter");
    for ch in path.to_str().unwrap().chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
}

// traceability: untraced - R935-EMACS-09 post-v1 unmapped contract; tab interaction with #659 on the train head.
// mutant: emacs_claims_tab_chord skips emacs_interrupt on a Ctrl+PageUp/PageDown switch, so a parked mark resumes.
#[test]
fn emacs_tab_switch_drops_mark_and_keeps_profile_and_ring_per_document() {
    let (mut app, dir) = raw_app("abc\ndef\n");
    let second = dir.write("second.md", b"Beta\n");
    open_second_tab(&mut app, &second);
    let _ = app.render_frame(80, 24);
    assert!(
        !app.status_line(120).0.contains("Emacs subset"),
        "new document is default"
    );
    app.handle_key("ctrl+page-up");
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    enable(&mut app);
    app.handle_key("ctrl+k");
    assert_eq!(text(&app), "\ndef\n");
    keys(&mut app, &["down", "ctrl+space", "right"]);
    app.handle_key("ctrl+page-down");
    assert_eq!(text(&app), "Beta\n");
    let _ = app.render_frame(80, 24);
    assert!(!app.status_line(120).0.contains("Emacs subset"));
    app.handle_key("alt+y");
    assert_eq!(
        text(&app),
        "Beta\n",
        "the other document's ring is not reachable"
    );
    app.handle_key("ctrl+page-up");
    assert_eq!(text(&app), "\ndef\n");
    assert!(app.status_line(120).0.contains("Emacs subset"));
    let before = revision(&app);
    app.handle_key("ctrl+w");
    assert_eq!(
        revision(&app),
        before,
        "the parked mark was dropped, so there is no region"
    );
    app.handle_key("alt+y");
    assert_eq!(revision(&app), before + 1);
    assert_eq!(
        text(&app).replacen("abc", "", 1),
        "\ndef\n",
        "the per-document ring still yanks"
    );
}

// traceability: untraced - R935-EMACS-02/08 post-v1 unmapped contract; Ctrl+W is a train tab chord (#659) and a subset table key.
// mutant: emacs_claims_tab_chord always false, so Ctrl+W closes the tab instead of killing the region.
#[test]
fn emacs_ctrl_w_kills_region_instead_of_closing_a_tab_only_while_enabled() {
    let (mut app, dir) = raw_app("abc\n");
    let second = dir.write("second.md", b"Beta\n");
    open_second_tab(&mut app, &second);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    enable(&mut app);
    assert_eq!(app.tabs.parked.len(), 1);
    app.handle_key("ctrl+w");
    assert_eq!(app.tabs.parked.len(), 1, "no region: notice, tab stays");
    assert_eq!(text(&app), "Beta\n");
    keys(&mut app, &["ctrl+space", "right", "ctrl+w"]);
    assert_eq!(app.tabs.parked.len(), 1);
    assert_eq!(text(&app), "eta\n");
    app.handle_key("ctrl+z");
    enable(&mut app);
    assert!(!app.emacs.enabled);
    app.handle_key("ctrl+w");
    assert!(
        app.tabs.parked.is_empty() || matches!(app.exit_phase, ExitPhase::DirtyExit(_)),
        "default Ctrl+W still starts the tab close"
    );
}

// R935-EMACS2 slice: Alt+U/L/C. Ctrl+T is the gutter toggle and is dropped from this slice.
fn word_app(source: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = raw_app(source);
    enable(&mut app);
    (app, dir)
}

// traceability: untraced - PV-EMWORD-01..04 are a separately scoped post-v1 increment;
// the protected F-005 traceability manifest is explicitly outside this slice.
#[test]
fn postv1_emacs_alt_f_moves_to_next_word_end_across_separators_and_lines() {
    let source = "one, two\r\n漢字 x\n";
    let (mut app, _dir) = word_app(source);
    app.handle_key("alt+f");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 3));
    app.handle_key("alt+f");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 8));
    app.handle_key("alt+f");
    assert_eq!((app.cursor_row, app.cursor_col), (1, "漢字".len()));
    app.handle_key("alt+f");
    assert_eq!((app.cursor_row, app.cursor_col), (1, "漢字 x".len()));
    app.handle_key("alt+f");
    assert_eq!(
        (text(&app), (app.cursor_row, app.cursor_col)),
        (source.into(), (2, 0))
    );
}

// traceability: untraced - PV-EMWORD-01..04 are a separately scoped post-v1 increment;
// the protected F-005 traceability manifest is explicitly outside this slice.
#[test]
fn postv1_emacs_alt_b_moves_to_previous_word_start_on_grapheme_boundaries() {
    let source = "one, two\r\n漢字 👩‍💻x\n";
    let (mut app, _dir) = word_app(source);
    app.handle_key("ctrl+e");
    app.handle_key("alt+b");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 5));
    app.handle_key("alt+b");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    app.handle_key("alt+b");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    app.handle_key("ctrl+e");
    app.handle_key("ctrl+n");
    app.handle_key("ctrl+e");
    app.handle_key("alt+b");
    assert_eq!((app.cursor_row, app.cursor_col), (1, "漢字 👩‍💻".len()));
    app.handle_key("alt+b");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 0));
    app.handle_key("alt+b");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 5));
    app.handle_key("alt+b");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    app.handle_key("alt+b");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(text(&app), source);
}

// traceability: untraced - PV-EMWORD-01/04 are a separately scoped post-v1 increment;
// the protected F-005 traceability manifest is explicitly outside this slice.
#[test]
fn postv1_emacs_word_motion_handles_midword_punctuation_and_wordless_documents() {
    let source = "alpha...beta!\n";
    let (mut app, _dir) = word_app(source);
    keys(&mut app, &["right", "right"]);
    app.handle_key("alt+f");
    assert_eq!(app.cursor_col, "alpha".len());
    app.handle_key("alt+f");
    assert_eq!(app.cursor_col, "alpha...beta".len());
    app.handle_key("alt+b");
    assert_eq!(app.cursor_col, "alpha...".len());
    app.handle_key("alt+b");
    assert_eq!(app.cursor_col, 0);

    let (mut empty, _empty_dir) = word_app("");
    empty.handle_key("alt+f");
    empty.handle_key("alt+b");
    assert_eq!(
        (text(&empty), empty.cursor_row, empty.cursor_col),
        (String::new(), 0, 0)
    );

    let (mut separators, _separator_dir) = word_app("---\r\n🙂\n");
    separators.handle_key("alt+f");
    assert_eq!((separators.cursor_row, separators.cursor_col), (2, 0));
    separators.handle_key("alt+b");
    assert_eq!((separators.cursor_row, separators.cursor_col), (0, 0));
}

// traceability: untraced - PV-EMWORD-04 is a separately scoped post-v1 increment;
// the protected F-005 traceability manifest is explicitly outside this slice.
#[test]
fn postv1_emacs_word_motion_preserves_history_dirty_state_and_kill_ring() {
    let (mut app, _dir) = word_app("alpha beta\n");
    app.handle_key("ctrl+k");
    app.handle_key("ctrl+a");
    let before = (
        app.editor_state.document.rope().to_bytes(),
        app.editor_state.document.revision(),
        app.editor_state.document.is_clean(),
        app.editor_state.document.history().clone(),
    );
    assert!(app.editor_state.document.history().can_undo());
    app.handle_key("alt+f");
    app.handle_key("alt+b");
    assert_eq!(
        (
            app.editor_state.document.rope().to_bytes(),
            app.editor_state.document.revision(),
            app.editor_state.document.is_clean(),
            app.editor_state.document.history().clone(),
        ),
        before
    );
    app.handle_key("alt+y");
    assert_eq!(text(&app), "alpha beta\n");
}

// traceability: untraced - PV-EMWORD-02..04 are a separately scoped post-v1 increment;
// the protected F-005 traceability manifest is explicitly outside this slice.
#[test]
fn postv1_emacs_word_motion_keeps_mark_anchor_and_never_edits_source() {
    let source = "e\u{301}cole\r\n漢字 👩‍💻\n";
    let (mut app, _dir) = word_app(source);
    let before_revision = revision(&app);
    app.handle_key("ctrl+space");
    let anchor = (app.selection_anchor_row, app.selection_anchor_col);
    app.handle_key("alt+f");
    assert_eq!((app.cursor_row, app.cursor_col), (0, "e\u{301}cole".len()));
    assert_eq!((app.selection_anchor_row, app.selection_anchor_col), anchor);
    assert_eq!(app.selection_range(), Some((0, "e\u{301}cole".len())));
    assert_eq!(
        (text(&app), revision(&app)),
        (source.into(), before_revision)
    );
    app.handle_key("alt+f");
    assert_eq!((app.cursor_row, app.cursor_col), (1, "漢字".len()));
    assert_eq!((app.selection_anchor_row, app.selection_anchor_col), anchor);
    assert_eq!(
        (text(&app), revision(&app)),
        (source.into(), before_revision)
    );
}

// traceability: untraced - PV-EMWORD-03 is a separately scoped post-v1 increment;
// the protected F-005 traceability manifest is explicitly outside this slice.
#[test]
fn postv1_emacs_word_motion_yields_to_prompt_and_is_inert_when_disabled() {
    let (mut app, _dir) = word_app("alpha beta\n");
    app.handle_key("ctrl+p");
    app.handle_key("alt+f");
    assert!(app.command_palette.is_open());
    assert_eq!(app.command_palette.query(), "");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    app.handle_key("esc");
    app.handle_key("alt+s");
    let search_notice = app.notification.clone();
    app.handle_key("alt+f");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(app.notification, search_notice);
    app.handle_key("esc");
    app.handle_key("alt+f");
    assert_eq!(app.cursor_col, 5);
    enable(&mut app);
    let (mut disabled_app, _disabled_dir) = raw_app("alpha beta\n");
    disabled_app.handle_key("alt+f");
    assert_eq!((disabled_app.cursor_row, disabled_app.cursor_col), (0, 0));
}

fn undo_round_trip(app: &mut EditorApp, before: &str, after: &str) {
    app.handle_key("ctrl+z");
    assert_eq!(text(app), before);
    app.handle_key("ctrl+y");
    assert_eq!(text(app), after);
}

// traceability: untraced - R935-EMACS2-01 narrowed: Ctrl+T is bound to the gutter toggle.
#[test]
fn emacs_ctrl_t_stays_the_gutter_toggle_and_never_transposes() {
    let (mut app, _dir) = word_app("abcd\n");
    keys(&mut app, &["right", "right"]);
    let visible = app.line_numbers.is_visible();
    app.handle_key("ctrl+t");
    assert_ne!(app.line_numbers.is_visible(), visible);
    assert_eq!((text(&app), revision(&app)), ("abcd\n".into(), 0));
}

// traceability: untraced - R935-EMACS2-02 post-v1 unmapped contract.
#[test]
fn emacs_alt_c_capitalizes_next_word_and_moves_caret_after_it() {
    let (mut app, _dir) = word_app("  hello WORLD\n");
    app.handle_key("ctrl+a");
    let before = revision(&app);
    app.handle_key("alt+c");
    assert_eq!(text(&app), "  Hello WORLD\n");
    assert_eq!(app.cursor_col, "  Hello".len());
    assert_eq!(revision(&app), before + 1);
    undo_round_trip(&mut app, "  hello WORLD\n", "  Hello WORLD\n");
}

// traceability: untraced - R935-EMACS2-02 post-v1 unmapped contract.
#[test]
fn emacs_alt_u_and_alt_l_change_case_of_next_word_skipping_separators() {
    let (mut app, _dir) = word_app("foo bar\n");
    app.handle_key("alt+u");
    assert_eq!((text(&app), app.cursor_col), ("FOO bar\n".into(), 3));
    app.handle_key("alt+l");
    assert_eq!((text(&app), app.cursor_col), ("FOO bar\n".into(), 7));
    app.handle_key("ctrl+a");
    app.handle_key("alt+l");
    assert_eq!((text(&app), app.cursor_col), ("foo bar\n".into(), 3));
    // Mid-word: only the rest of the word from the caret changes.
    keys(&mut app, &["ctrl+a", "right", "alt+u"]);
    assert_eq!((text(&app), app.cursor_col), ("fOO bar\n".into(), 3));
    // Capitalize mid-word uppercases the first mapped char and lowercases the rest.
    keys(&mut app, &["ctrl+a", "right", "alt+c"]);
    assert_eq!(text(&app), "fOo bar\n");
    // Apostrophe ends a word.
    let (mut app, _dir) = word_app("don't\n");
    app.handle_key("alt+u");
    assert_eq!(text(&app), "DON't\n");
}

// traceability: untraced - R935-EMACS2-02 post-v1 unmapped contract.
#[test]
fn emacs_case_command_without_following_word_is_noop_with_notice() {
    for key in ["alt+u", "alt+l", "alt+c"] {
        let (mut app, _dir) = word_app("ab  ,.\nxyz\n");
        keys(&mut app, &["right", "right", "right"]);
        app.notification = None;
        let caret = app.cursor_col;
        app.handle_key(key);
        assert_eq!((text(&app), revision(&app)), ("ab  ,.\nxyz\n".into(), 0));
        assert_eq!(app.cursor_col, caret);
        assert!(app.notification.is_some(), "{key}");
    }
}

// traceability: untraced - R935-EMACS2-03 post-v1 unmapped contract.
#[test]
fn emacs_word_over_256_bytes_is_refused_whole() {
    let exact = "a".repeat(256);
    let (mut app, _dir) = word_app(&format!("{exact} tail\n"));
    app.handle_key("alt+u");
    assert_eq!(text(&app), format!("{} tail\n", "A".repeat(256)));
    let over = "a".repeat(257);
    let source = format!("{over} tail\n");
    let (mut app, _dir) = word_app(&source);
    app.handle_key("alt+u");
    assert_eq!((text(&app), revision(&app)), (source, 0));
    assert!(app.notification.is_some());
}

// traceability: untraced - R935-EMACS2-03 post-v1 unmapped contract.
#[test]
fn emacs_transpose_and_case_preparation_allocation_denial_preserves_source() {
    let (mut app, _dir) = word_app("abc def\n");
    app.emacs.deny_preparation_allocation = true;
    app.handle_key("alt+u");
    assert_eq!((text(&app), revision(&app)), ("abc def\n".into(), 0));
    app.emacs.deny_preparation_allocation = false;
    app.handle_key("alt+u");
    assert_eq!(text(&app), "ABC def\n");
}

// traceability: untraced - R935-EMACS2-04 post-v1 unmapped contract.
#[test]
fn emacs_case_keeps_combining_marks_cjk_and_crlf_whole() {
    let source = "e\u{301}cole 漢字 x\r\nnext word\r\n";
    let (mut app, _dir) = word_app(source);
    app.handle_key("alt+u");
    assert_eq!(text(&app), "E\u{301}COLE 漢字 x\r\nnext word\r\n");
    assert_eq!(app.cursor_col, "E\u{301}COLE".len());
    // CJK is alphanumeric and has no case; it is one word that maps to itself.
    app.handle_key("alt+u");
    assert_eq!(text(&app), "E\u{301}COLE 漢字 x\r\nnext word\r\n");
    app.handle_key("alt+c");
    assert_eq!(text(&app), "E\u{301}COLE 漢字 X\r\nnext word\r\n");
    // A word that ends the line never reaches into the next line or its CRLF.
    app.handle_key("alt+u");
    assert_eq!(text(&app), "E\u{301}COLE 漢字 X\r\nnext word\r\n");
    assert_eq!(app.cursor_row, 0);
    // Combining mark directly after the word stays attached.
    let (mut app, _dir) = word_app("cafe\u{301} ok\n");
    app.handle_key("alt+u");
    assert_eq!(text(&app), "CAFE\u{301} ok\n");
    assert_eq!(app.cursor_col, "cafe\u{301}".len());
    // ZWJ emoji separators are skipped whole.
    let (mut app, _dir) = word_app("👩‍💻ab\n");
    app.handle_key("alt+u");
    assert_eq!(text(&app), "👩‍💻AB\n");
}

// traceability: untraced - R935-EMACS2-04 post-v1 unmapped contract.
#[test]
fn emacs_case_mapping_that_changes_byte_length_commits_one_revision() {
    let (mut app, _dir) = word_app("straße ok\n");
    app.handle_key("alt+u");
    assert_eq!(text(&app), "STRASSE ok\n");
    assert_eq!(revision(&app), 1);
    assert_eq!(app.cursor_col, "STRASSE".len());
    undo_round_trip(&mut app, "straße ok\n", "STRASSE ok\n");
    let (mut app, _dir) = word_app("ßa\r\nz\r\n");
    app.handle_key("alt+c");
    assert_eq!(text(&app), "SSa\r\nz\r\n");
    assert_eq!(revision(&app), 1);
}

// traceability: untraced - R935-EMACS2-05 post-v1 unmapped contract.
#[test]
fn emacs_transpose_and_case_refuse_in_readonly_and_conflict() {
    for key in ["alt+u", "alt+l", "alt+c"] {
        let (mut app, _dir) = word_app("abc def\n");
        app.readonly = true;
        app.handle_key(key);
        assert_eq!(
            (text(&app), revision(&app)),
            ("abc def\n".into(), 0),
            "{key}"
        );
        app.readonly = false;
        app.editor_state.conflict_modal = Some(editxr_core::state::ConflictModal {
            local_revision: app.editor_state.document.revision(),
            disk_identity: editxr_core::state::DiskIdentity {
                len: 1,
                modified: None,
                unix_ids: None,
                content_sha256: None,
            },
            path_key: app.editor_state.path_key.clone().unwrap(),
        });
        app.handle_key(key);
        assert_eq!(
            (text(&app), revision(&app)),
            ("abc def\n".into(), 0),
            "{key}"
        );
    }
}

// traceability: untraced - R935-EMACS2-05 post-v1 unmapped contract.
#[test]
fn emacs_transpose_and_case_keys_do_nothing_when_subset_disabled() {
    let (mut app, _dir) = raw_app("abc def\n");
    for key in ["alt+u", "alt+l", "alt+c"] {
        app.handle_key(key);
        assert_eq!(
            (text(&app), revision(&app)),
            ("abc def\n".into(), 0),
            "{key}"
        );
    }
    enable(&mut app);
    enable(&mut app);
    app.handle_key("alt+u");
    assert_eq!(text(&app), "abc def\n");
}

// traceability: untraced - R935-EMACS2-06 post-v1 unmapped contract.
#[test]
fn emacs_case_clears_mark_and_pop_receipt_and_leaves_ring_alone() {
    let (mut app, _dir) = word_app("abc\ndef ghi\n");
    keys(&mut app, &["ctrl+k", "ctrl+k", "alt+y"]);
    assert_eq!(text(&app), "\ndef ghi\n");
    keys(&mut app, &["ctrl+space", "alt+u"]);
    assert_eq!(text(&app), "\nDEF ghi\n");
    assert_eq!(app.selection_range(), None);
    assert!(!app.emacs_preserves_selection());
    // The pop receipt is gone: Alt+Shift+Y refuses without an edit.
    let before = (text(&app), revision(&app));
    app.handle_key("alt+shift+y");
    assert_eq!((text(&app), revision(&app)), before);
    // The ring still yields its newest kill ("\n"), inserted at the caret without replacing a region.
    app.handle_key("alt+y");
    assert_eq!(text(&app), "\nDEF\n ghi\n");
    // A refused action leaves an active mark alone.
    let (mut app, _dir) = word_app("   \n");
    keys(&mut app, &["ctrl+space", "alt+u"]);
    assert_eq!(revision(&app), 0);
    app.handle_key("right");
    assert!(app.selection_range().is_some());
}

// traceability: untraced - R1051-419B-01 stop-chord precedence; manifest row is a protected path awaiting owner attestation.
#[cfg(unix)]
#[test]
fn stale_emacs_search_does_not_swallow_the_stop_chord() {
    let (mut app, _dir) = raw_app("abc\n");
    enable(&mut app);
    let (_sink, inbox) = std::sync::mpsc::sync_channel(1);
    let mut host = crate::ipc_host::IpcHost::new(None, inbox);
    host.set_write_grant_for_test();
    app.attach_ipc(host);
    app.handle_key("alt+s");
    assert!(
        app.notification
            .as_deref()
            .is_some_and(|n| n.starts_with("Emacs search")),
        "an Emacs search is open"
    );
    // The search goes stale when the view leaves raw source (the same predicate a moved revision trips).
    app.raw_view = false;
    app.handle_key("ctrl+shift+esc");
    assert!(
        !app.ipc.as_ref().unwrap().writes_enabled(),
        "the first press must reach the stop route"
    );
}

// traceability: untraced - AUD-EDITING-04 Emacs edits retire secondary cursors.
#[test]
fn aud_editing_04_emacs_kill_retires_secondary_cursors_and_next_key_types() {
    let (mut app, _dir) = raw_app("ab\ncd\n");
    enable(&mut app);
    app.handle_key("ctrl+e");
    assert!(app.add_secondary_cursor_at(1, 1));
    app.handle_key("ctrl+k");
    assert_eq!(text(&app), "abcd\n");
    assert!(!app.has_secondary_cursors());
    let before = revision(&app);
    app.handle_key("x");
    assert_ne!(revision(&app), before);
    assert_eq!(text(&app), "abxcd\n");
}

// traceability: untraced - R1052-668-KW-01 post-v1 unmapped contract; protected manifest authority is separate.
// mutant: emacs_kill_word passes history label "emacs-kill" instead of "emacs-kill-word".
#[test]
fn emacs_alt_d_kills_word_in_one_transaction_with_history_label() {
    let (mut app, _dir) = word_app("alpha beta gamma");
    assert!(app.add_secondary_cursor_at(0, 6));
    app.handle_key("ctrl+space");
    app.handle_key("alt+d");
    assert_eq!(text(&app), " beta gamma");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(revision(&app), 1);
    assert!(!app.has_secondary_cursors());
    assert_eq!(app.selection_range(), None);
    assert_eq!(
        app.editor_state
            .document
            .history()
            .applied()
            .last()
            .expect("committed kill-word entry")
            .forward
            .id
            .0,
        "emacs-kill-word-0"
    );
    undo_round_trip(&mut app, "alpha beta gamma", " beta gamma");
    app.handle_key("alt+y");
    assert_eq!(text(&app), "alpha beta gamma");
}

// traceability: untraced - R1052-668-KW-02 post-v1 unmapped contract; protected manifest authority is separate.
// mutant: emacs_kill_word computes end as (start + 1) instead of emacs_word_target(start, true).
#[test]
fn emacs_alt_d_deletes_exact_range_to_alt_f_word_end_on_grapheme_boundaries() {
    // Mid-word: kills only from the caret to the end of the current word.
    let (mut mid, _mid_dir) = word_app("alpha beta");
    keys(&mut mid, &["right", "right", "alt+d"]);
    assert_eq!(text(&mid), "al beta");
    assert_eq!((mid.cursor_row, mid.cursor_col), (0, 2));
    assert_eq!(revision(&mid), 1);
    mid.handle_key("ctrl+e");
    mid.handle_key("alt+y");
    assert_eq!(text(&mid), "al betapha");

    // Across leading separators, newlines, combining marks, CJK, and emoji clusters,
    // the deleted range ends at the exact byte offset Alt+F moves to from the same caret.
    let complex = "  ...e\u{301}cole\r\n漢字 👩‍💻next!\n";
    for steps in 0..8 {
        let (mut motion, _m_dir) = word_app(complex);
        let (mut killer, _k_dir) = word_app(complex);
        for _ in 0..steps {
            motion.handle_key("right");
            killer.handle_key("right");
        }
        let start = killer.current_byte_offset();
        motion.handle_key("alt+f");
        let expected_end = motion.current_byte_offset();
        killer.handle_key("alt+d");
        assert_eq!(
            text(&killer),
            format!("{}{}", &complex[..start], &complex[expected_end..]),
            "steps={steps}"
        );
    }
}

// traceability: untraced - R1052-668-KW-03 post-v1 unmapped contract; protected manifest authority is separate.
// mutant: emacs_kill_range omits self.emacs.ring.insert(0, payload) so Alt+Y cannot yank the killed word.
#[test]
fn emacs_alt_d_followed_by_alt_y_yanks_the_killed_word_and_cycles_ring() {
    let (mut app, _dir) = word_app("alpha beta");
    app.handle_key("alt+d");
    assert_eq!(text(&app), " beta");
    app.handle_key("alt+y");
    assert_eq!(text(&app), "alpha beta");
    assert_eq!(revision(&app), 2);

    // Consecutive Alt+D kills push newest-first entries that Alt+Y and Alt+Shift+Y cycle.
    let (mut cycle, _cycle_dir) = word_app("first second third");
    cycle.handle_key("alt+d");
    assert_eq!(text(&cycle), " second third");
    cycle.handle_key("alt+d");
    assert_eq!(text(&cycle), " third");
    cycle.handle_key("alt+y");
    assert_eq!(text(&cycle), " second third");
    cycle.handle_key("alt+shift+y");
    assert_eq!(text(&cycle), "first third");
}

// traceability: untraced - R1052-668-KW-04 post-v1 unmapped contract; protected manifest authority is separate.
// mutant: emacs_kill_word omits the "Nothing to kill: no word after the caret" notice when start == end.
#[test]
fn emacs_alt_d_with_no_word_ahead_leaves_document_and_ring_unchanged() {
    let (mut app, _dir) = word_app("seed alpha");
    app.handle_key("alt+d");
    assert_eq!(text(&app), " alpha");
    let seeded_revision = revision(&app);
    app.handle_key("ctrl+e");
    app.notification = None;
    app.handle_key("alt+d");
    assert_eq!(text(&app), " alpha");
    assert_eq!(revision(&app), seeded_revision);
    assert_eq!(
        app.notification.as_deref(),
        Some("Nothing to kill: no word after the caret")
    );
    // The prior kill-ring entry ("seed") is untouched.
    app.handle_key("alt+y");
    assert_eq!(text(&app), " alphaseed");

    let (mut single, _single_dir) = word_app("alpha");
    single.handle_key("ctrl+e");
    single.handle_key("alt+d");
    assert_eq!(text(&single), "alpha");
    assert_eq!(revision(&single), 0);
    assert_eq!(
        single.notification.as_deref(),
        Some("Nothing to kill: no word after the caret")
    );
}

// traceability: untraced - R1052-668-KW-05 post-v1 unmapped contract; protected manifest authority is separate.
// mutant: emacs_kill_range drops the emacs_valid_endpoint grapheme boundary guard or the ENTRY_BYTES limit check.
#[test]
fn emacs_alt_d_enforces_entry_limit_grapheme_and_kill_refusals() {
    const LIMIT: usize = 64 * 1024;
    for size in [LIMIT, LIMIT + 1] {
        let word = "x".repeat(size);
        let source = format!("{word} tail");
        let (mut app, _dir) = word_app(&source);
        app.handle_key("alt+d");
        if size == LIMIT {
            assert_eq!(text(&app), " tail");
            assert_eq!(revision(&app), 1);
            app.handle_key("alt+y");
            assert_eq!(text(&app), source);
        } else {
            assert_eq!(text(&app), source);
            assert_eq!(revision(&app), 0);
            assert_eq!(
                app.notification.as_deref(),
                Some("Kill refused: entry exceeds 64 KiB")
            );
            app.handle_key("alt+y");
            assert_eq!(text(&app), source);
        }
    }

    // Mid-grapheme caret (between 'a' and combining acute accent) is a UTF-8 char boundary
    // but not a grapheme boundary, so Alt+D must refuse without editing or pushing to the ring.
    let (mut grapheme_app, _g_dir) = word_app("a\u{301}bc def");
    grapheme_app.cursor_col = 1;
    grapheme_app.handle_key("alt+d");
    assert_eq!(text(&grapheme_app), "a\u{301}bc def");
    assert_eq!(revision(&grapheme_app), 0);
    assert_eq!(
        grapheme_app.notification.as_deref(),
        Some("Kill refused: invalid grapheme range")
    );
    grapheme_app.cursor_col = 0;
    grapheme_app.handle_key("alt+y");
    assert_eq!(text(&grapheme_app), "a\u{301}bc def");

    // Injected preparation allocation denial, exhausted generation, read-only, and reducer denial
    // leave both document and existing kill ring unchanged.
    let (mut refusal_app, _r_dir) = word_app("keep next");
    refusal_app.handle_key("alt+d");
    assert_eq!(text(&refusal_app), " next");
    let before = (text(&refusal_app), revision(&refusal_app));

    refusal_app.emacs.deny_preparation_allocation = true;
    refusal_app.handle_key("alt+d");
    assert_eq!((text(&refusal_app), revision(&refusal_app)), before);
    assert_eq!(
        refusal_app.notification.as_deref(),
        Some("Kill refused: injected preparation allocation denial")
    );
    refusal_app.emacs.deny_preparation_allocation = false;

    refusal_app.readonly = true;
    refusal_app.handle_key("alt+d");
    assert_eq!((text(&refusal_app), revision(&refusal_app)), before);
    refusal_app.readonly = false;

    refusal_app.editor_state.set_read_only(true);
    refusal_app.handle_key("alt+d");
    assert_eq!((text(&refusal_app), revision(&refusal_app)), before);
    refusal_app.editor_state.set_read_only(false);

    refusal_app.handle_key("alt+y");
    assert_eq!(text(&refusal_app), "keep next");
}

// traceability: untraced - R1052-668-KW-06 post-v1 unmapped contract; protected manifest authority is separate.
// mutant: emacs_key routes "alt+d" before checking self.emacs.enabled and self.emacs.search.is_some().
#[test]
fn emacs_alt_d_is_inactive_when_profile_off_modal_on_or_search_open() {
    let (mut disabled, _d_dir) = raw_app("alpha beta");
    disabled.handle_key("alt+d");
    assert_eq!(text(&disabled), "alpha beta");
    assert_eq!(revision(&disabled), 0);

    let (mut modal, _m_dir) = raw_app("alpha beta");
    palette(
        &mut modal,
        "Toggle modal editing subset",
        "edit.toggle_modal_subset",
    );
    assert!(modal.status_line(120).0.contains("Normal"));
    modal.handle_key("alt+d");
    assert_eq!(text(&modal), "alpha beta");
    assert_eq!(revision(&modal), 0);

    let (mut searching, _s_dir) = word_app("alpha beta");
    searching.handle_key("alt+s");
    let search_notice = searching.notification.clone();
    searching.handle_key("alt+d");
    assert_eq!(text(&searching), "alpha beta");
    assert_eq!(revision(&searching), 0);
    assert_eq!(searching.notification, search_notice);
    searching.handle_key("esc");
    searching.handle_key("alt+y");
    assert_eq!(text(&searching), "alpha beta");
    assert_eq!(revision(&searching), 0);
    // Once search closes and Emacs profile owns input again, Alt+D kills the next word.
    searching.handle_key("alt+d");
    assert_eq!(text(&searching), " beta");
    assert_eq!(revision(&searching), 1);
}

// traceability: untraced - R1053-668-KWB-01 post-v1 unmapped contract; protected manifest authority is separate.
// mutant: emacs_kill_word_backward passes history label "emacs-kill" instead of "emacs-kill-word-backward".
#[test]
fn emacs_alt_backspace_kills_word_in_one_transaction_with_history_label() {
    let (mut app, _dir) = word_app("alpha beta");
    app.handle_key("ctrl+e");
    assert!(app.add_secondary_cursor_at(0, 2));
    app.handle_key("ctrl+space");
    app.handle_key("alt+backspace");
    assert_eq!(text(&app), "alpha ");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 6));
    assert_eq!(revision(&app), 1);
    assert!(!app.has_secondary_cursors());
    assert_eq!(app.selection_range(), None);
    assert_eq!(
        app.editor_state
            .document
            .history()
            .applied()
            .last()
            .expect("committed kill-word-backward entry")
            .forward
            .id
            .0,
        "emacs-kill-word-backward-0"
    );
    undo_round_trip(&mut app, "alpha beta", "alpha ");
    app.handle_key("ctrl+e");
    app.handle_key("alt+y");
    assert_eq!(text(&app), "alpha beta");
}

// traceability: untraced - R1053-668-KWB-02 post-v1 unmapped contract; protected manifest authority is separate.
// mutant: emacs_kill_word_backward computes start as end.saturating_sub(1) instead of emacs_word_target(end, false).
#[test]
fn emacs_alt_backspace_deletes_from_alt_b_word_start_to_caret() {
    // Caret inside a word kills only the part of the word before the caret and moves the caret to the word start.
    let (mut mid, _mid_dir) = word_app("alpha beta");
    mid.cursor_col = 8;
    mid.handle_key("alt+backspace");
    assert_eq!(text(&mid), "alpha ta");
    assert_eq!((mid.cursor_row, mid.cursor_col), (0, 6));
    assert_eq!(revision(&mid), 1);
    mid.handle_key("ctrl+a");
    mid.handle_key("alt+y");
    assert_eq!(text(&mid), "bealpha ta");

    // Across trailing separators, newlines, combining marks, CJK, and emoji clusters,
    // the deleted range starts at the byte offset Alt+B moves to from the same caret.
    let complex = "e\u{301}cole\r\n漢字 👩‍💻next!  ...";
    for steps in 1..=9 {
        let (mut motion, _m_dir) = word_app(complex);
        let (mut killer, _k_dir) = word_app(complex);
        for _ in 0..steps {
            motion.handle_key("right");
            killer.handle_key("right");
        }
        let end = killer.current_byte_offset();
        motion.handle_key("alt+b");
        let expected_start = motion.current_byte_offset();
        let expected_caret = (motion.cursor_row, motion.cursor_col);
        killer.handle_key("alt+backspace");
        assert_eq!(
            text(&killer),
            format!("{}{}", &complex[..expected_start], &complex[end..]),
            "steps={steps}"
        );
        assert_eq!(
            (killer.cursor_row, killer.cursor_col),
            expected_caret,
            "steps={steps}"
        );
    }
}

// traceability: untraced - R1053-668-KWB-03 post-v1 unmapped contract; protected manifest authority is separate.
// mutant: emacs_kill_range omits self.emacs.ring.insert(0, payload) so Alt+Y cannot yank the backward-killed word.
#[test]
fn emacs_alt_backspace_followed_by_alt_y_yanks_the_killed_word_and_cycles_ring() {
    let (mut app, _dir) = word_app("alpha beta");
    app.handle_key("ctrl+e");
    app.handle_key("alt+backspace");
    assert_eq!(text(&app), "alpha ");
    app.handle_key("alt+y");
    assert_eq!(text(&app), "alpha beta");
    assert_eq!(revision(&app), 2);

    // Consecutive Alt+Backspace kills push newest-first entries that Alt+Y and Alt+Shift+Y cycle.
    let (mut cycle, _cycle_dir) = word_app("first second third");
    cycle.handle_key("ctrl+e");
    cycle.handle_key("alt+backspace");
    assert_eq!(text(&cycle), "first second ");
    cycle.handle_key("alt+backspace");
    assert_eq!(text(&cycle), "first ");
    cycle.handle_key("alt+y");
    assert_eq!(text(&cycle), "first second ");
    cycle.handle_key("alt+shift+y");
    assert_eq!(text(&cycle), "first third");
}

// traceability: untraced - R1053-668-KWB-04 post-v1 unmapped contract; protected manifest authority is separate.
// mutant: emacs_kill_word_backward omits the "Nothing to kill: no word before the caret" notice when start == end.
#[test]
fn emacs_alt_backspace_with_no_word_behind_leaves_document_and_ring_unchanged() {
    let (mut app, _dir) = word_app("alpha seed");
    app.handle_key("ctrl+e");
    app.handle_key("alt+backspace");
    assert_eq!(text(&app), "alpha ");
    let seeded_revision = revision(&app);
    app.handle_key("ctrl+a");
    app.notification = None;
    app.handle_key("alt+backspace");
    assert_eq!(text(&app), "alpha ");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(revision(&app), seeded_revision);
    assert_eq!(
        app.notification.as_deref(),
        Some("Nothing to kill: no word before the caret")
    );
    // The prior kill-ring entry ("seed") is untouched.
    app.handle_key("alt+y");
    assert_eq!(text(&app), "seedalpha ");

    let (mut single, _single_dir) = word_app("alpha");
    single.handle_key("alt+backspace");
    assert_eq!(text(&single), "alpha");
    assert_eq!((single.cursor_row, single.cursor_col), (0, 0));
    assert_eq!(revision(&single), 0);
    assert_eq!(
        single.notification.as_deref(),
        Some("Nothing to kill: no word before the caret")
    );
}

// traceability: untraced - R1053-668-KWB-05 post-v1 unmapped contract; protected manifest authority is separate.
// mutant: emacs_kill_range drops the emacs_valid_endpoint grapheme boundary guard or the ENTRY_BYTES limit check.
#[test]
fn emacs_alt_backspace_enforces_entry_limit_grapheme_and_kill_refusals() {
    const LIMIT: usize = 64 * 1024;
    for size in [LIMIT, LIMIT + 1] {
        let word = "x".repeat(size);
        let source = format!("head {word}");
        let (mut app, _dir) = word_app(&source);
        app.handle_key("ctrl+e");
        app.handle_key("alt+backspace");
        if size == LIMIT {
            assert_eq!(text(&app), "head ");
            assert_eq!(revision(&app), 1);
            app.handle_key("alt+y");
            assert_eq!(text(&app), source);
        } else {
            assert_eq!(text(&app), source);
            assert_eq!(revision(&app), 0);
            assert_eq!(
                app.notification.as_deref(),
                Some("Kill refused: entry exceeds 64 KiB")
            );
            app.handle_key("alt+y");
            assert_eq!(text(&app), source);
        }
    }

    // Mid-grapheme caret (between 'e' and combining acute accent) is a UTF-8 char boundary
    // but not a grapheme boundary, so Alt+Backspace must refuse without editing or pushing to the ring.
    let (mut grapheme_app, _g_dir) = word_app("abce\u{301} def");
    grapheme_app.cursor_col = 4;
    grapheme_app.handle_key("alt+backspace");
    assert_eq!(text(&grapheme_app), "abce\u{301} def");
    assert_eq!(revision(&grapheme_app), 0);
    assert_eq!(
        grapheme_app.notification.as_deref(),
        Some("Kill refused: invalid grapheme range")
    );
    grapheme_app.cursor_col = 0;
    grapheme_app.handle_key("alt+y");
    assert_eq!(text(&grapheme_app), "abce\u{301} def");

    // Injected preparation allocation denial, read-only, and reducer denial leave document and ring unchanged.
    let (mut refusal_app, _r_dir) = word_app("prev keep");
    refusal_app.handle_key("ctrl+e");
    refusal_app.handle_key("alt+backspace");
    assert_eq!(text(&refusal_app), "prev ");
    let before = (text(&refusal_app), revision(&refusal_app));

    refusal_app.emacs.deny_preparation_allocation = true;
    refusal_app.handle_key("alt+backspace");
    assert_eq!((text(&refusal_app), revision(&refusal_app)), before);
    assert_eq!(
        refusal_app.notification.as_deref(),
        Some("Kill refused: injected preparation allocation denial")
    );
    refusal_app.emacs.deny_preparation_allocation = false;

    refusal_app.readonly = true;
    refusal_app.handle_key("alt+backspace");
    assert_eq!((text(&refusal_app), revision(&refusal_app)), before);
    refusal_app.readonly = false;

    refusal_app.editor_state.set_read_only(true);
    refusal_app.handle_key("alt+backspace");
    assert_eq!((text(&refusal_app), revision(&refusal_app)), before);
    refusal_app.editor_state.set_read_only(false);

    refusal_app.handle_key("alt+y");
    assert_eq!(text(&refusal_app), "prev keep");
}

// traceability: untraced - R1053-668-KWB-06 post-v1 unmapped contract; protected manifest authority is separate.
// mutant: emacs_key routes "alt+backspace" before checking self.emacs.enabled and self.emacs.search.is_some().
#[test]
fn emacs_alt_backspace_is_inactive_when_profile_off_modal_on_or_search_open() {
    let (mut disabled, _d_dir) = raw_app("alpha beta");
    disabled.handle_key("end");
    disabled.handle_key("alt+backspace");
    assert_eq!(text(&disabled), "alpha beta");
    assert_eq!(revision(&disabled), 0);

    let (mut modal, _m_dir) = raw_app("alpha beta");
    modal.handle_key("end");
    palette(
        &mut modal,
        "Toggle modal editing subset",
        "edit.toggle_modal_subset",
    );
    assert!(modal.status_line(120).0.contains("Normal"));
    modal.handle_key("alt+backspace");
    assert_eq!(text(&modal), "alpha beta");
    assert_eq!(revision(&modal), 0);

    let (mut searching, _s_dir) = word_app("alpha beta");
    searching.handle_key("ctrl+e");
    searching.handle_key("alt+s");
    let search_notice = searching.notification.clone();
    searching.handle_key("alt+backspace");
    assert_eq!(text(&searching), "alpha beta");
    assert_eq!(revision(&searching), 0);
    assert_eq!(searching.notification, search_notice);
    searching.handle_key("esc");
    searching.handle_key("alt+y");
    assert_eq!(text(&searching), "alpha beta");
    assert_eq!(revision(&searching), 0);
    // Once search closes and Emacs profile owns input again, Alt+Backspace kills the previous word.
    searching.handle_key("alt+backspace");
    assert_eq!(text(&searching), "alpha ");
    assert_eq!(revision(&searching), 1);
}

// mutant: alt+m maps to column 0 or to the line end, or counts a tab as non-blank.
// traceability: untraced - R1059-668-EBTI-01/03/05 Alt+M jumps to the first non-blank character without editing.
#[test]
fn r1059_668_ebti_01_alt_m_jumps_over_the_indentation_and_stays_there() {
    let source = "    \tindented text\n";
    let (mut app, _dir) = raw_app(source);
    enable(&mut app);
    app.handle_key("ctrl+e");
    let first = source.find('i').expect("first non-blank");
    app.goal_screen_col = Some(9);
    app.handle_key("alt+m");
    assert_eq!((app.cursor_row, app.cursor_col), (0, first));
    assert_eq!(app.goal_screen_col, None);
    app.handle_key("alt+m");
    assert_eq!((app.cursor_row, app.cursor_col), (0, first));
    assert_eq!(text(&app), source);
    assert_eq!(revision(&app), 0);
}

// mutant: alt+m on a blank line moves to column 0 or crosses to the next line.
// traceability: untraced - R1059-668-EBTI-02 Alt+M on a blank line goes to the end of its content.
#[test]
fn r1059_668_ebti_02_alt_m_on_a_blank_line_goes_to_the_line_content_end() {
    let source = "  \t \nnext\n";
    let (mut app, _dir) = raw_app(source);
    enable(&mut app);
    app.handle_key("alt+m");
    assert_eq!((app.cursor_row, app.cursor_col), (0, "  \t ".len()));
    let (mut empty, _dir2) = raw_app("\nnext\n");
    enable(&mut empty);
    empty.handle_key("alt+m");
    assert_eq!((empty.cursor_row, empty.cursor_col), (0, 0));
}

// mutant: alt+m ignores the mark and drops the region.
// traceability: untraced - R1059-668-EBTI-04 Alt+M extends the region while the mark is set.
#[test]
fn r1059_668_ebti_04_alt_m_extends_the_region_while_the_mark_is_set() {
    let (mut app, _dir) = raw_app("  word\n");
    enable(&mut app);
    keys(&mut app, &["ctrl+e", "ctrl+space", "alt+m"]);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    assert_eq!(app.selection_range(), Some((2, 6)));
    assert_eq!(revision(&app), 0);
}

// mutant: alt+m acts while the profile is off.
// traceability: untraced - R1059-668-EBTI-06 Alt+M keeps its existing behaviour with the profile off.
#[test]
fn r1059_668_ebti_06_alt_m_is_inert_when_the_profile_is_off() {
    let source = "  word\n";
    let (mut app, _dir) = raw_app(source);
    app.cursor_col = 6;
    app.handle_key("alt+m");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 6));
    assert_eq!(text(&app), source);
    assert_eq!(revision(&app), 0);
}
// traceability: untraced - R1060-668-BUF-01 R1060-668-BUF-02 post-v1 unmapped contract; protected manifest authority is separate.
// mutant: emacs_key swaps the to_end boolean so "alt+<"/"alt+shift+<" jump to the end and "alt+>"/"alt+shift+>" jump to the start.
#[test]
fn emacs_alt_shift_angle_brackets_jump_to_document_start_and_end() {
    let (mut app, _dir) = raw_app("one\ntwo\nthree");
    enable(&mut app);
    (app.cursor_row, app.cursor_col) = (1, 1);

    app.handle_key("alt+shift+>");
    assert_eq!((app.cursor_row, app.cursor_col), (2, 5));
    assert_eq!(app.caret_focus, Some(2));

    app.handle_key("alt+shift+<");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(app.caret_focus, Some(0));
    assert_eq!(text(&app), "one\ntwo\nthree");
    assert_eq!(revision(&app), 0);
}

// traceability: untraced - R1060-668-BUF-01 R1060-668-BUF-02 post-v1 unmapped contract; protected manifest authority is separate.
// mutant: emacs_key only handles "alt+shift+<" and "alt+shift+>" and drops the bare "alt+<" and "alt+>" arms.
#[test]
fn emacs_bare_alt_angle_brackets_jump_to_trailing_newline_empty_last_row_and_start() {
    let (mut app, _dir) = raw_app("one\ntwo\n");
    enable(&mut app);
    keys(&mut app, &["right", "right"]);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));

    app.handle_key("alt+>");
    assert_eq!((app.cursor_row, app.cursor_col), (2, 0));
    assert_eq!(app.caret_focus, Some(2));

    app.handle_key("alt+<");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(app.caret_focus, Some(0));
    assert_eq!(text(&app), "one\ntwo\n");
    assert_eq!(revision(&app), 0);
}

// traceability: untraced - R1060-668-BUF-03 R1060-668-BUF-04 post-v1 unmapped contract; protected manifest authority is separate.
// mutant: emacs_move_buffer_edge unconditionally clears selection (ignoring self.emacs.mark) or omits resetting self.goal_screen_col = None.
#[test]
fn emacs_buffer_edge_jumps_extend_mark_region_clear_unmarked_selection_preserve_document_and_reset_goal_column(
) {
    let (mut app, _dir) = raw_app("one\ntwo\nthree");
    enable(&mut app);
    (app.cursor_row, app.cursor_col) = (1, 0);
    app.handle_key("ctrl+space");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 0));
    app.goal_screen_col = Some(3);

    app.handle_key("alt+shift+>");
    assert_eq!((app.cursor_row, app.cursor_col), (2, 5));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(1), Some(0))
    );
    let (start, end) = app.selection_range().expect("active Emacs region to end");
    assert_eq!(&text(&app)[start..end], "two\nthree");
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(text(&app), "one\ntwo\nthree");
    assert_eq!(revision(&app), 0);
    assert!(app.editor_state.document.history().applied().is_empty());

    app.goal_screen_col = Some(5);
    app.handle_key("alt+shift+<");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    let (start_up, end_up) = app.selection_range().expect("active Emacs region to start");
    assert_eq!(&text(&app)[start_up..end_up], "one\n");
    assert_eq!(app.goal_screen_col, None);

    // Without the mark set, jumping to either edge leaves no selection.
    app.handle_key("ctrl+g");
    assert_eq!(app.selection_range(), None);
    app.handle_key("shift+right");
    assert!(app.selection_range().is_some());
    app.handle_key("alt+>");
    assert_eq!((app.cursor_row, app.cursor_col), (2, 5));
    assert_eq!(app.selection_range(), None);

    // Even when already at the target edge, an unmarked jump clears any non-mark selection.
    keys(&mut app, &["left", "shift+right"]);
    assert_eq!((app.cursor_row, app.cursor_col), (2, 5));
    assert!(app.selection_range().is_some());
    app.handle_key("alt+>");
    assert_eq!((app.cursor_row, app.cursor_col), (2, 5));
    assert_eq!(app.selection_range(), None);

    // Kill ring remains empty (Alt+Y inserts nothing).
    app.handle_key("alt+y");
    assert_eq!(text(&app), "one\ntwo\nthree");
    assert_eq!(revision(&app), 0);
}

// traceability: untraced - R1060-668-BUF-05 post-v1 unmapped contract; protected manifest authority is separate.
// mutant: emacs_key routes "alt+<" / "alt+shift+<" / "alt+>" / "alt+shift+>" before checking self.emacs.enabled and self.emacs.search.is_some().
#[test]
fn emacs_buffer_edge_keys_stay_unhandled_when_profile_off_modal_on_or_search_open() {
    let (mut disabled, _d_dir) = raw_app("one\ntwo\nthree");
    (disabled.cursor_row, disabled.cursor_col) = (1, 1);
    for key in ["alt+shift+>", "alt+>", "alt+shift+<", "alt+<"] {
        disabled.handle_key(key);
        assert_eq!(
            (disabled.cursor_row, disabled.cursor_col),
            (1, 1),
            "key={key}"
        );
    }
    assert_eq!(text(&disabled), "one\ntwo\nthree");
    assert_eq!(revision(&disabled), 0);

    let (mut modal, _m_dir) = raw_app("one\ntwo\nthree");
    palette(
        &mut modal,
        "Toggle modal editing subset",
        "edit.toggle_modal_subset",
    );
    assert!(modal.status_line(120).0.contains("Normal"));
    (modal.cursor_row, modal.cursor_col) = (1, 1);
    for key in ["alt+shift+>", "alt+>", "alt+shift+<", "alt+<"] {
        modal.handle_key(key);
        assert_eq!((modal.cursor_row, modal.cursor_col), (1, 1), "key={key}");
    }
    assert_eq!(text(&modal), "one\ntwo\nthree");
    assert_eq!(revision(&modal), 0);

    let (mut searching, _s_dir) = raw_app("one\ntwo\nthree");
    enable(&mut searching);
    (searching.cursor_row, searching.cursor_col) = (1, 1);
    searching.handle_key("alt+s");
    let search_prompt = searching.emacs_search_prompt();
    assert!(search_prompt.is_some());
    for key in ["alt+shift+>", "alt+>", "alt+shift+<", "alt+<"] {
        searching.handle_key(key);
        assert_eq!(
            (searching.cursor_row, searching.cursor_col),
            (1, 1),
            "key={key}"
        );
        assert_eq!(searching.emacs_search_prompt(), search_prompt, "key={key}");
    }
    searching.handle_key("esc");
    assert!(searching.emacs_search_prompt().is_none());

    // Once search closes and Emacs profile owns input again, the keys jump to the document edges.
    searching.handle_key("alt+shift+>");
    assert_eq!((searching.cursor_row, searching.cursor_col), (2, 5));
    searching.handle_key("alt+shift+<");
    assert_eq!((searching.cursor_row, searching.cursor_col), (0, 0));
}

// traceability: untraced - R1058-668-ESCU-01/04 post-v1 unmapped contract; protected manifest authority is separate.
// mutant: emacs_search_key "ctrl+u" arm truncates only one grapheme cluster or omits emacs_search_preview(false).
#[test]
fn emacs_search_ctrl_u_clears_query_and_restores_origin_caret() {
    let (mut app, _dir) = raw_app("seed\nalpha beta\ngamma delta\n");
    enable(&mut app);
    // Pre-seed kill ring and undo history before opening incremental search.
    keys(&mut app, &["ctrl+k", "ctrl+k"]);
    assert_eq!(text(&app), "alpha beta\ngamma delta\n");
    let before_revision = revision(&app);
    assert_eq!(before_revision, 2);

    keys(&mut app, &["right", "right", "alt+s"]);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    keys(&mut app, &["d", "e", "l", "t", "a"]);
    assert_eq!((app.cursor_row, app.cursor_col), (1, 6));
    let before_prompt = app
        .emacs_search_prompt()
        .expect("Emacs incremental search prompt is open before Ctrl+U");
    assert_eq!(before_prompt[0], "Emacs literal search: delta");
    assert_eq!(before_prompt[1], "Match");

    app.handle_key("ctrl+u");
    let prompt = app
        .emacs_search_prompt()
        .expect("Emacs incremental search prompt stays open after Ctrl+U");
    assert_eq!(prompt[0], "Emacs literal search: ");
    assert_eq!(prompt[1], "No match / empty query");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    assert_eq!(
        app.notification.as_deref(),
        Some("Emacs search: empty query (original caret)")
    );
    assert_eq!(text(&app), "alpha beta\ngamma delta\n");
    assert_eq!(revision(&app), before_revision);

    // Cancel search and verify kill ring and undo history were untouched by Ctrl+U.
    app.handle_key("esc");
    assert!(app.emacs_search_prompt().is_none());
    app.handle_key("ctrl+a");
    app.handle_key("alt+y");
    assert_eq!(text(&app), "\nalpha beta\ngamma delta\n");
    app.handle_key("alt+shift+y");
    assert_eq!(text(&app), "seedalpha beta\ngamma delta\n");
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "\nalpha beta\ngamma delta\n");
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "alpha beta\ngamma delta\n");
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "\nalpha beta\ngamma delta\n");
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "seed\nalpha beta\ngamma delta\n");
}

// traceability: untraced - R1058-668-ESCU-02 post-v1 unmapped contract; protected manifest authority is separate.
// mutant: emacs_search_key "ctrl+u" arm cancels or accepts search when query is empty.
#[test]
fn emacs_search_ctrl_u_on_empty_query_keeps_prompt_open_at_origin() {
    let (mut app, _dir) = raw_app("alpha beta\ngamma delta\n");
    enable(&mut app);
    keys(&mut app, &["right", "right", "alt+s"]);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    let initial = app.emacs_search_prompt().expect("search prompt open");
    assert_eq!(initial[0], "Emacs literal search: ");

    app.notification = None;
    app.handle_key("ctrl+u");
    let prompt = app
        .emacs_search_prompt()
        .expect("search prompt remains open on empty query Ctrl+U");
    assert_eq!(prompt[0], "Emacs literal search: ");
    assert_eq!(prompt[1], "No match / empty query");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    assert_eq!(
        app.notification.as_deref(),
        Some("Emacs search: empty query (original caret)")
    );
    assert_eq!(text(&app), "alpha beta\ngamma delta\n");
    assert_eq!(revision(&app), 0);

    // Also verify on a freshly opened backward search prompt.
    app.handle_key("esc");
    app.handle_key("alt+r");
    app.notification = None;
    app.handle_key("ctrl+u");
    let backward = app
        .emacs_search_prompt()
        .expect("backward search prompt remains open on empty query Ctrl+U");
    assert_eq!(backward[0], "Emacs literal search: ");
    assert_eq!(backward[1], "No match / empty query");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    assert_eq!(
        app.notification.as_deref(),
        Some("Emacs search: empty query (original caret)")
    );
}

// traceability: untraced - R1058-668-ESCU-03 post-v1 unmapped contract; protected manifest authority is separate.
// mutant: emacs_search_key "ctrl+u" resets search.forward or leaves residual query bytes before new typing.
#[test]
fn emacs_search_typing_after_ctrl_u_searches_from_origin_in_active_direction() {
    let (mut app, _dir) = raw_app("aa bb aa\n");
    enable(&mut app);
    for _ in 0..3 {
        app.handle_key("right");
    }
    assert_eq!((app.cursor_row, app.cursor_col), (0, 3));

    app.handle_key("alt+r");
    app.handle_key("b");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 3));
    assert_eq!(
        app.emacs_search_prompt().expect("search prompt open")[0],
        "Emacs literal search: b"
    );

    app.handle_key("ctrl+u");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 3));
    let cleared = app
        .emacs_search_prompt()
        .expect("search prompt open after Ctrl+U");
    assert_eq!(cleared[0], "Emacs literal search: ");
    assert_eq!(cleared[1], "No match / empty query");

    // Backward finds column 0; a reset to forward would find column 6.
    keys(&mut app, &["a", "a"]);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    let after = app
        .emacs_search_prompt()
        .expect("search prompt open after typing new query");
    assert_eq!(after[0], "Emacs literal search: aa");
    assert_eq!(after[1], "Match");
    assert_eq!(
        app.notification.as_deref(),
        Some("Emacs search: match (Alt+S/R repeats; Enter accepts, Esc cancels)")
    );
    assert_eq!(text(&app), "aa bb aa\n");
    assert_eq!(revision(&app), 0);
}

// ---------------------------------------------------------------------------
// R1065-668-ECPY: Emacs Alt+W copies the marked region into the kill ring
// ---------------------------------------------------------------------------

// mutant: crates/editxr-app/src/editor/emacs_editing.rs::emacs_copy_region (deleting the region like ctrl+w, leaving self.emacs.mark active or selection_range() Some, or omitting ring.insert(0, payload) fails r1065_668_ecpy_01_alt_w_copies_region_without_editing_and_yanks).
// traceability: untraced - R1065-668-ECPY-01 (#668) post-v1 unmapped contract: Alt+W copies the active marked region to the front of the kill ring, clears the mark and selection, and leaves document bytes, caret position, buffer revision and undo history unchanged.
#[test]
fn r1065_668_ecpy_01_alt_w_copies_region_without_editing_and_yanks() {
    let (mut app, _dir) = word_app("alpha beta");
    app.handle_key("ctrl+space");
    for _ in 0..5 {
        app.handle_key("right");
    }
    assert_eq!(app.selection_range(), Some((0, 5)));
    assert!(app.emacs_preserves_selection());
    let history_before = app.editor_state.document.history().clone();

    app.handle_key("alt+w");
    assert_eq!(text(&app), "alpha beta");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 5));
    assert_eq!(revision(&app), 0);
    assert_eq!(app.editor_state.document.history(), &history_before);
    assert_eq!(app.selection_range(), None);
    assert!(!app.emacs_preserves_selection());

    // Subsequent cursor motion does not re-open a selection because mark was deactivated.
    app.handle_key("ctrl+e");
    assert_eq!(app.selection_range(), None);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 10));

    // Yanking inserts the copied region at the end of the line.
    app.handle_key("alt+y");
    assert_eq!(text(&app), "alpha betaalpha");
    assert_eq!(revision(&app), 1);

    // Works on a read-only document (copying into the kill ring does not edit the buffer),
    // and cycles newest-first with Alt+Y / Alt+Shift+Y once editable.
    app.readonly = true;
    app.cursor_col = 6;
    app.handle_key("ctrl+space");
    for _ in 0..4 {
        app.handle_key("right");
    }
    assert_eq!(app.selection_range(), Some((6, 10)));
    app.handle_key("alt+w");
    assert_eq!(app.selection_range(), None);
    assert!(!app.emacs_preserves_selection());
    assert_eq!(text(&app), "alpha betaalpha");
    assert_eq!(revision(&app), 1);
    app.readonly = false;
    app.handle_key("ctrl+e");
    app.handle_key("alt+y");
    assert_eq!(text(&app), "alpha betaalphabeta");
    app.handle_key("alt+shift+y");
    assert_eq!(text(&app), "alpha betaalphaalpha");
}

// mutant: crates/editxr-app/src/editor/emacs_editing.rs::emacs_copy_region (pushing an empty region to the ring or omitting the "Nothing to copy: no nonempty region" notice when mark is false or start == end fails r1065_668_ecpy_02_alt_w_without_nonempty_region_shows_notice).
// traceability: untraced - R1065-668-ECPY-02 (#668) post-v1 unmapped contract: when no mark is set or the marked region is empty, Alt+W shows "Nothing to copy: no nonempty region" and leaves the kill ring, document bytes and buffer revision unchanged.
#[test]
fn r1065_668_ecpy_02_alt_w_without_nonempty_region_shows_notice() {
    let (mut app, _dir) = word_app("alpha beta");
    // 1. No mark set (even if a non-Emacs Shift+Right selection exists).
    app.handle_key("shift+right");
    assert_eq!(app.selection_range(), Some((0, 1)));
    assert!(!app.emacs_preserves_selection());
    app.handle_key("alt+w");
    assert_eq!(
        app.notification.as_deref(),
        Some("Nothing to copy: no nonempty region")
    );
    assert_eq!(text(&app), "alpha beta");
    assert_eq!(revision(&app), 0);
    app.handle_key("ctrl+e");
    app.handle_key("alt+y");
    assert_eq!(
        app.notification.as_deref(),
        Some("Nothing to yank: ring is empty")
    );
    assert_eq!(text(&app), "alpha beta");

    // 2. Mark set at the caret without moving (empty region start == end).
    app.handle_key("ctrl+a");
    app.handle_key("ctrl+space");
    assert!(app.emacs_preserves_selection());
    assert_eq!(app.selection_range(), None);
    app.handle_key("alt+w");
    assert_eq!(
        app.notification.as_deref(),
        Some("Nothing to copy: no nonempty region")
    );
    assert_eq!(text(&app), "alpha beta");
    assert_eq!(revision(&app), 0);

    // 3. Pre-existing kill ring entry is preserved when Alt+W refuses on an empty region.
    for _ in 0..5 {
        app.handle_key("right");
    }
    app.handle_key("alt+w");
    assert!(!app.emacs_preserves_selection());
    app.handle_key("alt+w");
    assert_eq!(
        app.notification.as_deref(),
        Some("Nothing to copy: no nonempty region")
    );
    app.handle_key("ctrl+e");
    app.handle_key("alt+y");
    assert_eq!(text(&app), "alpha betaalpha");
}

// mutant: crates/editxr-app/src/editor/emacs_editing.rs::emacs_copy_region (omitting the ENTRY_BYTES 64 KiB cap, grapheme boundary check, preparation allocation denial check, or profile/search guards fails r1065_668_ecpy_03_04_alt_w_enforces_entry_cap_and_profile_guards).
// traceability: untraced - R1065-668-ECPY-03 R1065-668-ECPY-04 (#668) post-v1 unmapped contract: Alt+W refuses regions exceeding 64 KiB or violating grapheme/allocation guards with a "Copy refused: ..." notice and does not copy when the Emacs profile is off, modal editing is active, or incremental search is open.
#[test]
fn r1065_668_ecpy_03_04_alt_w_enforces_entry_cap_and_profile_guards() {
    const LIMIT: usize = 64 * 1024;
    for size in [LIMIT, LIMIT + 1] {
        let payload = "x".repeat(size);
        let source = format!("{payload} tail");
        let (mut app, _dir) = word_app(&source);
        app.handle_key("ctrl+space");
        app.cursor_row = 0;
        app.cursor_col = size;
        app.handle_key("alt+w");
        assert_eq!(text(&app), source);
        assert_eq!(revision(&app), 0);
        if size == LIMIT {
            assert_eq!(app.selection_range(), None);
            assert!(!app.emacs_preserves_selection());
            app.handle_key("ctrl+e");
            app.handle_key("alt+y");
            assert_eq!(text(&app), format!("{source}{payload}"));
        } else {
            assert_eq!(
                app.notification.as_deref(),
                Some("Copy refused: entry exceeds 64 KiB")
            );
            app.handle_key("ctrl+g");
            app.handle_key("ctrl+e");
            app.handle_key("alt+y");
            assert_eq!(text(&app), source);
        }
    }

    // Mid-grapheme endpoint is refused with "Copy refused: invalid grapheme range".
    let (mut grapheme_app, _g_dir) = word_app("a\u{301}bc def");
    grapheme_app.handle_key("ctrl+space");
    grapheme_app.cursor_col = 1;
    grapheme_app.handle_key("alt+w");
    assert_eq!(
        grapheme_app.notification.as_deref(),
        Some("Copy refused: invalid grapheme range")
    );
    grapheme_app.handle_key("ctrl+g");
    grapheme_app.cursor_col = 0;
    grapheme_app.handle_key("alt+y");
    assert_eq!(text(&grapheme_app), "a\u{301}bc def");

    // Injected preparation allocation denial preserves existing ring.
    let (mut alloc_app, _a_dir) = word_app("seed next");
    alloc_app.handle_key("alt+d");
    assert_eq!(text(&alloc_app), " next");
    alloc_app.handle_key("ctrl+space");
    alloc_app.handle_key("ctrl+e");
    alloc_app.emacs.deny_preparation_allocation = true;
    alloc_app.handle_key("alt+w");
    assert_eq!(
        alloc_app.notification.as_deref(),
        Some("Copy refused: injected preparation allocation denial")
    );
    alloc_app.emacs.deny_preparation_allocation = false;
    alloc_app.handle_key("ctrl+g");
    alloc_app.handle_key("alt+y");
    assert_eq!(text(&alloc_app), " nextseed");

    // Inactive when Emacs profile is off, modal profile is active, or Emacs search is open.
    let (mut disabled, _d_dir) = raw_app("alpha beta");
    disabled.handle_key("shift+right");
    disabled.handle_key("alt+w");
    assert_eq!(text(&disabled), "alpha beta");
    assert_eq!(revision(&disabled), 0);

    let (mut modal, _m_dir) = raw_app("alpha beta");
    palette(
        &mut modal,
        "Toggle modal editing subset",
        "edit.toggle_modal_subset",
    );
    assert!(modal.status_line(120).0.contains("Normal"));
    modal.handle_key("alt+w");
    assert_eq!(text(&modal), "alpha beta");
    assert_eq!(revision(&modal), 0);

    let (mut searching, _s_dir) = word_app("alpha beta");
    searching.handle_key("ctrl+space");
    searching.handle_key("right");
    searching.handle_key("alt+s");
    let search_notice = searching.notification.clone();
    searching.handle_key("alt+w");
    assert_eq!(searching.notification, search_notice);
    searching.handle_key("esc");
    searching.handle_key("alt+y");
    assert_eq!(
        searching.notification.as_deref(),
        Some("Nothing to yank: ring is empty")
    );
    assert_eq!(text(&searching), "alpha beta");
}
