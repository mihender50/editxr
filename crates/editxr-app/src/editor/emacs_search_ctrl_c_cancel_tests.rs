//! R1080-668-ESCC-01..03: Emacs incremental search cancels on decoded `Ctrl+C`
//! (`Press` and `Repeat`) identically to `Ctrl+G` and `Esc`, restoring origin
//! caret and mark without mutating document bytes, revision, dirty state,
//! clipboard, or undo/redo history, while preserving printable `"c"` query
//! append, inactive-search `Ctrl+C` copy, and `Command Palette` precedence.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_terminal::decode_event;

use super::super::tests::create_test_app;
use super::super::*;

#[derive(Debug, PartialEq, Eq)]
struct SearchStateSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    is_clean: bool,
    history: editxr_document::History,
    caret: (usize, usize),
    selection_anchor: (Option<usize>, Option<usize>),
    selection_range: Option<(usize, usize)>,
    emacs_status_tag: Option<String>,
    emacs_mark: bool,
    emacs_search_prompt: Option<Vec<String>>,
    emacs_ring: Vec<String>,
    notification: Option<String>,
    internal_clipboard: Option<String>,
    pending_graphics: Vec<u8>,
    command_palette_open: bool,
}

fn capture_snapshot(app: &EditorApp) -> SearchStateSnapshot {
    SearchStateSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        saved_revision: app.editor_state.document.saved_revision().get(),
        is_clean: app.editor_state.document.is_clean(),
        history: app.editor_state.document.history().clone(),
        caret: (app.cursor_row, app.cursor_col),
        selection_anchor: (app.selection_anchor_row, app.selection_anchor_col),
        selection_range: app.selection_range(),
        emacs_status_tag: app.emacs_status_tag(80),
        emacs_mark: app.emacs.mark,
        emacs_search_prompt: app.emacs_search_prompt(),
        emacs_ring: app.emacs.ring.clone(),
        notification: app.notification.clone(),
        internal_clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        pending_graphics: app.pending_graphics.clone(),
        command_palette_open: app.command_palette.is_open(),
    }
}

fn emacs_app(source: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(source);
    let _ = app.render_frame(80, 24);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    assert!(app.raw_view);
    app.handle_key("ctrl+p");
    app.command_palette.set_query("Toggle Emacs-style subset");
    let command = app
        .command_palette
        .selected_command()
        .expect("Emacs toggle command exists");
    assert_eq!(command.id.as_str(), "edit.toggle_emacs_subset");
    app.handle_key("enter");
    assert!(app.emacs.enabled);
    app.notification = None;
    (app, dir)
}

fn send_decoded_event(app: &mut EditorApp, event: &Event) -> InputEvent {
    let decoded = decode_event(event).expect("expected terminal event to decode");
    let ret = decoded.clone();
    let mut screen = Screen::default();
    let mut pending = Some(decoded);
    loop_step(
        app,
        &mut screen,
        (80, 24),
        &mut |_: &Frame| Ok(()),
        &mut |_| Ok(pending.take()),
    )
    .expect("loop_step succeeds");
    ret
}

fn send_ctrl_c(app: &mut EditorApp, kind: KeyEventKind) {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        kind,
    ));
    let decoded = send_decoded_event(app, &event);
    assert_eq!(decoded, InputEvent::Key("ctrl+c".to_owned()));
}

fn send_ctrl_g(app: &mut EditorApp, kind: KeyEventKind) {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        kind,
    ));
    let decoded = send_decoded_event(app, &event);
    assert_eq!(decoded, InputEvent::Key("ctrl+g".to_owned()));
}

fn send_esc(app: &mut EditorApp, kind: KeyEventKind) {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Esc,
        KeyModifiers::NONE,
        kind,
    ));
    let decoded = send_decoded_event(app, &event);
    assert_eq!(decoded, InputEvent::Key("esc".to_owned()));
}

fn send_printable_c(app: &mut EditorApp) {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('c'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    ));
    let decoded = send_decoded_event(app, &event);
    assert_eq!(decoded, InputEvent::Key("c".to_owned()));
}

fn prepare_marked_unicode_search(
    source: &str,
    forward: bool,
) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = emacs_app(source);
    if forward {
        app.handle_key("right");
        let anchor = (app.cursor_row, app.cursor_col);
        app.handle_key("ctrl+space");
        app.handle_key("right");
        app.handle_key("right");
        assert!(app.emacs.mark);
        assert_eq!(
            (app.selection_anchor_row, app.selection_anchor_col),
            (Some(anchor.0), Some(anchor.1))
        );
        app.handle_key("alt+s");
        app.handle_paste("cible");
    } else {
        app.cursor_row = 1;
        app.cursor_col = app.current_line_content().len();
        app.handle_key("ctrl+b");
        let anchor = (app.cursor_row, app.cursor_col);
        app.handle_key("ctrl+space");
        app.handle_key("ctrl+b");
        assert!(app.emacs.mark);
        assert_eq!(
            (app.selection_anchor_row, app.selection_anchor_col),
            (Some(anchor.0), Some(anchor.1))
        );
        app.handle_key("alt+r");
        app.handle_paste("é\u{301}漢");
    }
    assert!(app.emacs.search.is_some());
    assert!(app.notification.is_some());
    (app, dir)
}

// traceability: untraced - R1080-668-ESCC-01 post-v1 Emacs incremental search Ctrl+C cancel parity, no authorized manifest row (EX-668).
// mutant: omit "ctrl+c" from emacs_search_key cancel arm (M1) or accept search clearing selection without restoring origin caret/mark (M2).
#[test]
fn r1080_668_escc_01_ctrl_c_press_and_repeat_cancel_and_restore_origin_caret_and_mark_like_ctrl_g_and_esc(
) {
    let release = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Release,
    ));
    assert_eq!(decode_event(&release), None, "terminal Release yields None");

    let unicode_doc = "début é\u{301}漢 alpha\nsecond 👩\u{200d}💻 cible café\n";
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        for forward in [true, false] {
            let (mut target_app, _td1) = prepare_marked_unicode_search(unicode_doc, forward);
            let (mut twin_app, _td2) = prepare_marked_unicode_search(unicode_doc, forward);
            let (mut esc_app, _td3) = prepare_marked_unicode_search(unicode_doc, forward);

            let origin = target_app
                .emacs
                .search
                .as_ref()
                .expect("active search")
                .origin;
            let anchor = target_app
                .emacs
                .search
                .as_ref()
                .expect("active search")
                .anchor;
            assert_ne!(
                (target_app.cursor_row, target_app.cursor_col),
                origin,
                "matched caret moved away from origin before cancel"
            );

            // Release while search owns input is ignored at decode boundary.
            assert_eq!(decode_event(&release), None);
            assert!(target_app.emacs.search.is_some());

            send_ctrl_c(&mut target_app, kind);
            send_ctrl_g(&mut twin_app, kind);
            send_esc(&mut esc_app, kind);

            assert!(target_app.emacs.search.is_none());
            assert!(target_app.emacs_search_prompt().is_none());
            assert_eq!(target_app.notification, None);
            assert_eq!((target_app.cursor_row, target_app.cursor_col), origin);
            assert_eq!(
                (
                    target_app.selection_anchor_row,
                    target_app.selection_anchor_col
                ),
                anchor
            );
            assert!(target_app.emacs.mark);
            assert!(target_app.selection_range().is_some());
            assert_eq!(capture_snapshot(&target_app), capture_snapshot(&twin_app));
            assert_eq!(capture_snapshot(&target_app), capture_snapshot(&esc_app));
        }
    }

    // ASCII unmarked match and empty-query cancel parity.
    for query in ["delta", ""] {
        let (mut ascii_target, _at1) = emacs_app("alpha beta\ngamma delta\n");
        let (mut ascii_twin, _at2) = emacs_app("alpha beta\ngamma delta\n");
        for app in [&mut ascii_target, &mut ascii_twin] {
            app.handle_key("right");
            app.handle_key("right");
            app.handle_key("alt+s");
            if !query.is_empty() {
                app.handle_paste(query);
            }
        }
        send_ctrl_c(&mut ascii_target, KeyEventKind::Press);
        send_ctrl_g(&mut ascii_twin, KeyEventKind::Press);
        assert!(ascii_target.emacs.search.is_none());
        assert_eq!(ascii_target.notification, None);
        assert_eq!((ascii_target.cursor_row, ascii_target.cursor_col), (0, 2));
        assert_eq!(
            (
                ascii_target.selection_anchor_row,
                ascii_target.selection_anchor_col
            ),
            (None, None)
        );
        assert!(!ascii_target.emacs.mark);
        assert_eq!(
            capture_snapshot(&ascii_target),
            capture_snapshot(&ascii_twin)
        );
    }
}

// traceability: untraced - R1080-668-ESCC-02 post-v1 Emacs incremental search Ctrl+C non-mutation and stale-revision guard, no authorized manifest row (EX-668).
// mutant: omit "ctrl+c" from emacs_search_key cancel arm (M1) or mutate document/clipboard/history or restore stale origin when valid == false (M2).
#[test]
fn r1080_668_escc_02_ctrl_c_preserves_document_clipboard_history_and_clears_stale_revision_safely()
{
    let source = "seed\nalpha é\u{301} beta\ngamma 👩\u{200d}💻 delta\n";
    let (mut app, _dir) = emacs_app(source);
    // Seed kill ring + non-empty undo AND redo stacks before starting search.
    app.handle_key("ctrl+k");
    app.handle_key("x");
    app.handle_key("ctrl+z");
    assert!(!app.editor_state.document.is_clean());
    app.clipboard
        .set_internal_buffer("sentinel-clipboard-日本語");
    app.pending_graphics.clear();

    // Set Emacs mark on row 1, advance caret to origin, then search to row 2 match.
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.handle_key("ctrl+space");
    app.handle_key("right");
    app.handle_key("right");
    let origin = (app.cursor_row, app.cursor_col);
    let anchor = (app.selection_anchor_row, app.selection_anchor_col);
    app.handle_key("alt+s");
    app.handle_paste("delta");
    assert_eq!(app.cursor_row, 2);
    assert!(
        app.selection_range().is_some(),
        "live span exists during search"
    );

    let expected_bytes = app.document_bytes();
    let expected_rev = app.editor_state.document.revision().get();
    let expected_saved = app.editor_state.document.saved_revision().get();
    let expected_history = app.editor_state.document.history().clone();
    let expected_ring = app.emacs.ring.clone();

    send_ctrl_c(&mut app, KeyEventKind::Press);

    assert!(app.emacs.search.is_none());
    assert_eq!(app.notification, None);
    assert_eq!((app.cursor_row, app.cursor_col), origin);
    assert_eq!((app.selection_anchor_row, app.selection_anchor_col), anchor);
    assert!(app.emacs.mark);
    assert_eq!(app.document_bytes(), expected_bytes);
    assert_eq!(app.editor_state.document.revision().get(), expected_rev);
    assert_eq!(
        app.editor_state.document.saved_revision().get(),
        expected_saved
    );
    assert!(!app.editor_state.document.is_clean());
    assert_eq!(app.editor_state.document.history(), &expected_history);
    assert_eq!(
        app.clipboard.internal_buffer(),
        Some("sentinel-clipboard-日本語")
    );
    assert!(app.pending_graphics.is_empty());
    assert_eq!(app.emacs.ring, expected_ring);

    // Stale revision branches: external document edit via handle_key and valid == false via route_key.
    assert_stale_revision_ctrl_c_safety();
}

fn assert_stale_revision_ctrl_c_safety() {
    let (mut ext_target, _et1) = emacs_app("alpha beta\ngamma delta\n");
    let (mut ext_twin, _et2) = emacs_app("alpha beta\ngamma delta\n");
    for ext in [&mut ext_target, &mut ext_twin] {
        ext.handle_key("ctrl+space");
        ext.handle_key("right");
        ext.handle_key("alt+s");
        ext.handle_paste("delta");
        ext.clipboard.set_internal_buffer("keep-clipboard");
        assert!(ext.commit_replace(0, 0, "!", "external-fixture"));
    }
    ext_target.handle_key("ctrl+c");
    ext_twin.handle_key("ctrl+g");
    assert!(ext_target.emacs.search.is_none());
    assert!(!ext_target.emacs.mark);
    assert_eq!(
        (
            ext_target.selection_anchor_row,
            ext_target.selection_anchor_col
        ),
        (None, None)
    );
    assert_eq!(ext_target.selection_range(), None);
    assert_eq!(
        ext_target.clipboard.internal_buffer(),
        Some("keep-clipboard")
    );
    assert_eq!(capture_snapshot(&ext_target), capture_snapshot(&ext_twin));

    let (mut stale_target, _st1) = emacs_app("alpha beta\ngamma delta\n");
    let (mut stale_twin, _st2) = emacs_app("alpha beta\ngamma delta\n");
    for stale in [&mut stale_target, &mut stale_twin] {
        stale.handle_key("ctrl+space");
        stale.handle_key("right");
        stale.handle_key("right");
        stale.handle_key("alt+s");
        stale.handle_paste("delta");
        assert_eq!((stale.cursor_row, stale.cursor_col), (1, 6));
        assert!(stale.commit_replace(0, 0, "!", "external-fixture"));
        stale.emacs.revision = stale.editor_state.document.revision().get();
    }
    stale_target.route_key("ctrl+c");
    stale_twin.route_key("ctrl+g");
    assert!(stale_target.emacs.search.is_none());
    assert_eq!(stale_target.notification, None);
    assert!(!stale_target.emacs.mark);
    assert_eq!(
        (
            stale_target.selection_anchor_row,
            stale_target.selection_anchor_col
        ),
        (None, None)
    );
    assert_eq!(stale_target.selection_range(), None);
    assert_eq!(
        (stale_target.cursor_row, stale_target.cursor_col),
        (0, 1),
        "valid == false must clear selection and keep post-edit caret rather than restoring stale origin (0, 2)"
    );
    assert_eq!(
        capture_snapshot(&stale_target),
        capture_snapshot(&stale_twin)
    );
}

// traceability: untraced - R1080-668-ESCC-03 post-v1 Emacs search printable c, inactive Ctrl+C copy, and Command Palette shield, no authorized manifest row (EX-668).
// mutant: cancel search on printable "c" (M3), omit "ctrl+c" cancel (M1), or intercept "ctrl+c" when search is inactive or Command Palette owns input.
#[test]
fn r1080_668_escc_03_printable_c_appends_inactive_ctrl_c_copies_and_palette_shields_search() {
    // 1. Printable "c" during active Emacs incremental search appends to query without cancelling.
    let (mut search_app, _sdir) = emacs_app("alpha\ncafé cible\n");
    search_app.handle_key("right");
    search_app.handle_key("alt+s");
    send_printable_c(&mut search_app);
    assert!(
        search_app.emacs.search.is_some(),
        "printable 'c' must extend query rather than cancel search"
    );
    assert_eq!(
        search_app
            .emacs
            .search
            .as_ref()
            .expect("active search")
            .query,
        "c"
    );
    assert_eq!(
        search_app
            .emacs_search_prompt()
            .expect("search prompt open")[0],
        "Emacs literal search: c"
    );
    assert_eq!((search_app.cursor_row, search_app.cursor_col), (1, 0));

    search_app.handle_paste("ible");
    assert_eq!(
        search_app
            .emacs_search_prompt()
            .expect("search prompt open")[0],
        "Emacs literal search: cible"
    );
    assert_eq!(
        (search_app.cursor_row, search_app.cursor_col),
        (1, "café ".len())
    );
    send_ctrl_c(&mut search_app, KeyEventKind::Press);
    assert!(search_app.emacs.search.is_none());
    assert_eq!((search_app.cursor_row, search_app.cursor_col), (0, 1));

    // 2. Inactive-search Ctrl+C preserves normal copy behavior in both Emacs subset and default profile.
    let (mut inactive_emacs, _idir) = emacs_app("café world\n");
    for _ in 0..4 {
        inactive_emacs.handle_key("shift+right");
    }
    assert_eq!(inactive_emacs.selection_range(), Some((0, "café".len())));
    let inactive_rev = inactive_emacs.editor_state.document.revision().get();
    send_ctrl_c(&mut inactive_emacs, KeyEventKind::Press);
    assert_eq!(inactive_emacs.clipboard.internal_buffer(), Some("café"));
    assert_eq!(
        inactive_emacs.editor_state.document.revision().get(),
        inactive_rev
    );

    let (mut default_app, _ddir) = create_test_app("alpha beta\n");
    let _ = default_app.render_frame(80, 24);
    for _ in 0..5 {
        default_app.handle_key("shift+right");
    }
    send_ctrl_c(&mut default_app, KeyEventKind::Press);
    assert_eq!(default_app.clipboard.internal_buffer(), Some("alpha"));

    // 3. Higher-priority owner (Command Palette) shields active Emacs search from emacs_search_key.
    let (mut prio_c, _pc1) = emacs_app("alpha beta\ngamma delta\n");
    let (mut prio_g, _pg1) = emacs_app("alpha beta\ngamma delta\n");
    for prio in [&mut prio_c, &mut prio_g] {
        prio.handle_key("right");
        prio.handle_key("right");
        prio.handle_key("alt+s");
        prio.handle_paste("delta");
        prio.open_command_palette();
        prio.command_palette.set_query("Toggle");
    }
    prio_c.route_key("ctrl+c");
    prio_g.route_key("ctrl+g");
    assert!(!prio_c.command_palette.is_open());
    assert!(
        prio_c.emacs.search.is_some(),
        "Command Palette in route_key must consume Ctrl+C before emacs_search_key"
    );
    assert_eq!((prio_c.cursor_row, prio_c.cursor_col), (1, 6));
    assert_eq!(capture_snapshot(&prio_c), capture_snapshot(&prio_g));

    let (mut full_pal_c, _fp1) = emacs_app("alpha beta\ngamma delta\n");
    let (mut full_pal_g, _fp2) = emacs_app("alpha beta\ngamma delta\n");
    for full_pal in [&mut full_pal_c, &mut full_pal_g] {
        full_pal.handle_key("right");
        full_pal.handle_key("right");
        full_pal.handle_key("alt+s");
        full_pal.handle_paste("delta");
        full_pal.open_command_palette();
        full_pal.command_palette.set_query("Toggle");
    }
    send_ctrl_c(&mut full_pal_c, KeyEventKind::Press);
    send_ctrl_g(&mut full_pal_g, KeyEventKind::Press);
    assert!(!full_pal_c.command_palette.is_open());
    assert_eq!((full_pal_c.cursor_row, full_pal_c.cursor_col), (1, 6));
    assert_eq!(full_pal_c.clipboard.internal_buffer(), None);
    assert_eq!(capture_snapshot(&full_pal_c), capture_snapshot(&full_pal_g));
}
