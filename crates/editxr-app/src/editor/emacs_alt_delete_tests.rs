//! R1072-668-EMACS-ALT-DELETE-KILL-WORD-01..03: Alt+Delete kills the next word in the Emacs profile.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_terminal::decode_event;

use super::super::tests::create_test_app;
use super::super::EditorApp;

fn decoded_alt_delete() -> String {
    match decode_event(&Event::Key(KeyEvent::new(
        KeyCode::Delete,
        KeyModifiers::ALT,
    ))) {
        Some(InputEvent::Key(key)) => key,
        other => panic!("expected decoded Key event for Alt+Delete, got {other:?}"),
    }
}

fn text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).expect("UTF-8 fixture")
}

fn revision(app: &EditorApp) -> u64 {
    app.editor_state.document.revision().get()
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

fn palette(app: &mut EditorApp, query: &str, expected_id: &str) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query(query);
    let command = app
        .command_palette
        .selected_command()
        .expect("palette action exists");
    assert_eq!(command.id.as_str(), expected_id);
    app.handle_key("enter");
}

fn emacs_app(source: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = raw_app(source);
    palette(
        &mut app,
        "Toggle Emacs-style subset",
        "edit.toggle_emacs_subset",
    );
    assert!(app.status_line(120).0.contains("Emacs subset"));
    (app, dir)
}

// traceability: untraced - R1072-668-EMACS-ALT-DELETE-KILL-WORD-01 post-v1 Emacs Alt+Delete forward-word kill alias has no authorized manifest row (EX-668).
// mutant: ignoring the "alt+delete" alias or calling emacs_kill_word_backward instead of emacs_kill_word fails r1072_668_ead_01_alt_delete_kills_forward_word_to_alt_f_endpoint_into_ring_and_undoes.
#[test]
fn r1072_668_ead_01_alt_delete_kills_forward_word_to_alt_f_endpoint_into_ring_and_undoes() {
    let alt_delete = decoded_alt_delete();
    assert_eq!(alt_delete, "alt+delete");

    // 1. Single undoable transaction ("emacs-kill-word-0"), ring insertion, mark/secondary-cursor cleanup, and yank.
    let (mut app, _dir) = emacs_app("alpha beta gamma");
    assert!(app.add_secondary_cursor_at(0, 6));
    app.handle_key("ctrl+space");
    app.handle_key(&alt_delete);
    assert_eq!(text(&app), " beta gamma");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(revision(&app), 1);
    assert!(!app.has_secondary_cursors());
    assert!(!app.emacs.mark);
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
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), "alpha beta gamma");
    app.handle_key("ctrl+y");
    assert_eq!(text(&app), " beta gamma");
    app.handle_key("alt+y");
    assert_eq!(text(&app), "alpha beta gamma");

    // 2. Mid-word and consecutive kills push newest-first entries cycled by Alt+Y and Alt+Shift+Y.
    let (mut cycle, _cycle_dir) = emacs_app("first second third");
    cycle.handle_key("right");
    cycle.handle_key("right");
    cycle.handle_key(&alt_delete);
    assert_eq!(text(&cycle), "fi second third");
    assert_eq!((cycle.cursor_row, cycle.cursor_col), (0, 2));
    cycle.handle_key(&alt_delete);
    assert_eq!(text(&cycle), "fi third");
    cycle.handle_key("alt+y");
    assert_eq!(text(&cycle), "fi second third");
    cycle.handle_key("alt+shift+y");
    assert_eq!(text(&cycle), "first third");

    // 3. Exact byte-range parity with Alt+F across Unicode combining marks, CJK, emoji, and CRLF/LF newlines.
    let complex = "  ...e\u{301}cole\r\n漢字 👩‍💻next!\n";
    for steps in 0..8 {
        let (mut motion, _m_dir) = emacs_app(complex);
        let (mut killer, _k_dir) = emacs_app(complex);
        for _ in 0..steps {
            motion.handle_key("right");
            killer.handle_key("right");
        }
        let start = killer.current_byte_offset();
        motion.handle_key("alt+f");
        let expected_end = motion.current_byte_offset();
        killer.handle_key(&alt_delete);
        assert_eq!(
            text(&killer),
            format!("{}{}", &complex[..start], &complex[expected_end..]),
            "steps={steps}"
        );
    }
}

// traceability: untraced - R1072-668-EMACS-ALT-DELETE-KILL-WORD-02 post-v1 Emacs Alt+Delete empty-range and edit-denial controls have no authorized manifest row (EX-668).
// mutant: ignoring "alt+delete", calling backward-word kill, or mutating source/ring on empty-range, oversize, mid-grapheme, allocation, or read-only/conflict denial fails r1072_668_ead_02_alt_delete_preserves_empty_range_and_edit_denial_controls.
#[test]
fn r1072_668_ead_02_alt_delete_preserves_empty_range_and_edit_denial_controls() {
    let alt_delete = decoded_alt_delete();

    // Seed the kill ring via Alt+Delete and verify end-of-buffer / empty-buffer no-op leaves document and ring intact.
    let (mut app, _dir) = emacs_app("seed alpha");
    app.handle_key(&alt_delete);
    assert_eq!(text(&app), " alpha");
    let seeded_rev = revision(&app);
    assert_eq!(seeded_rev, 1);

    // At end-of-buffer (and on an empty buffer), Alt+Delete refuses with the Alt+D notice and preserves ring.
    app.handle_key("ctrl+e");
    app.notification = None;
    app.handle_key(&alt_delete);
    assert_eq!(text(&app), " alpha");
    assert_eq!(revision(&app), seeded_rev);
    assert_eq!(
        app.notification.as_deref(),
        Some("Nothing to kill: no word after the caret")
    );
    let (mut empty_app, _e_dir) = emacs_app("");
    empty_app.handle_key(&alt_delete);
    assert_eq!(text(&empty_app), "");
    assert_eq!(revision(&empty_app), 0);
    assert_eq!(
        empty_app.notification.as_deref(),
        Some("Nothing to kill: no word after the caret")
    );

    // Entry-size boundary: 64 KiB succeeds via Alt+Delete; 64 KiB + 1 refuses without mutating document or ring.
    let limit: usize = 64 * 1024;
    for size in [limit, limit + 1] {
        let word = "x".repeat(size);
        let source = format!("{word} tail");
        let (mut size_app, _s_dir) = emacs_app(&source);
        size_app.handle_key(&alt_delete);
        if size == limit {
            assert_eq!(text(&size_app), " tail");
            assert_eq!(revision(&size_app), 1);
            size_app.handle_key("alt+y");
            assert_eq!(text(&size_app), source);
        } else {
            assert_eq!(text(&size_app), source);
            assert_eq!(revision(&size_app), 0);
            assert_eq!(
                size_app.notification.as_deref(),
                Some("Kill refused: entry exceeds 64 KiB")
            );
        }
    }

    // Mid-grapheme caret (between 'a' and combining acute accent) refuses without mutating source or ring.
    let (mut grapheme_app, _g_dir) = emacs_app("a\u{301}bc def");
    grapheme_app.cursor_col = 1;
    grapheme_app.handle_key(&alt_delete);
    assert_eq!(text(&grapheme_app), "a\u{301}bc def");
    assert_eq!(revision(&grapheme_app), 0);
    assert_eq!(
        grapheme_app.notification.as_deref(),
        Some("Kill refused: invalid grapheme range")
    );

    // Allocation, generation, read-only, conflict-modal, and semantic-commit denials preserve source and seeded ring entry ("seed").
    app.cursor_col = 0;
    let before = (text(&app), revision(&app));

    app.emacs.deny_preparation_allocation = true;
    app.handle_key(&alt_delete);
    assert_eq!((text(&app), revision(&app)), before);
    assert_eq!(
        app.notification.as_deref(),
        Some("Kill refused: injected preparation allocation denial")
    );
    app.emacs.deny_preparation_allocation = false;

    let saved_gen = app.emacs.generation;
    app.emacs.generation = u64::MAX;
    app.handle_key(&alt_delete);
    assert_eq!((text(&app), revision(&app)), before);
    assert_eq!(
        app.notification.as_deref(),
        Some("Kill refused: ring generation exhausted")
    );
    app.emacs.generation = saved_gen;

    app.readonly = true;
    app.handle_key(&alt_delete);
    assert_eq!((text(&app), revision(&app)), before);
    assert_eq!(
        app.notification.as_deref(),
        Some("Cannot edit: document is read-only or another dialog owns input")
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
    app.handle_key(&alt_delete);
    assert_eq!((text(&app), revision(&app)), before);
    app.editor_state.conflict_modal = None;

    app.editor_state.set_read_only(true);
    app.handle_key(&alt_delete);
    assert_eq!((text(&app), revision(&app)), before);
    app.editor_state.set_read_only(false);

    // Seeded "seed" ring entry is still intact and yanks cleanly at end of line.
    app.handle_key("ctrl+e");
    app.handle_key("alt+y");
    assert_eq!(text(&app), " alphaseed");
}

// traceability: untraced - R1072-668-EMACS-ALT-DELETE-KILL-WORD-03 post-v1 Emacs Alt+Delete disabled-profile, owner, and configured-binding guards have no authorized manifest row (EX-668).
// mutant: bypassing Emacs enabled/search/configured-binding ownership checks on "alt+delete" fails r1072_668_ead_03_disabled_profile_higher_priority_owners_and_configured_bindings_do_not_kill.
#[test]
fn r1072_668_ead_03_disabled_profile_higher_priority_owners_and_configured_bindings_do_not_kill() {
    let alt_delete = decoded_alt_delete();

    // 1. Profile disabled: Alt+Delete does not kill source; enabling Emacs then allows Alt+Delete to kill "lead".
    let (mut app, _dir) = raw_app("lead alpha beta");
    assert!(!app.emacs.enabled);
    app.handle_key(&alt_delete);
    assert_eq!(text(&app), "lead alpha beta");
    assert_eq!(revision(&app), 0);

    app.emacs_toggle();
    assert!(app.emacs.enabled);
    app.handle_key(&alt_delete);
    assert_eq!(text(&app), " alpha beta");
    assert_eq!(revision(&app), 1);

    // 2. Modal editing subset active: Alt+Delete does not kill source behind modal ownership.
    let (mut modal, _m_dir) = raw_app("alpha beta");
    palette(
        &mut modal,
        "Toggle modal editing subset",
        "edit.toggle_modal_subset",
    );
    assert!(modal.status_line(120).0.contains("Normal"));
    modal.handle_key(&alt_delete);
    assert_eq!(text(&modal), "alpha beta");
    assert_eq!(revision(&modal), 0);

    // 3. Incremental search and command palette owners: Alt+Delete does not delete source behind either owner.
    app.cursor_col = 0;
    app.handle_key("alt+s");
    let search_notice = app.notification.clone();
    app.handle_key(&alt_delete);
    assert_eq!(text(&app), " alpha beta");
    assert_eq!(revision(&app), 1);
    assert_eq!(app.notification, search_notice);
    app.handle_key("esc");

    app.handle_key("ctrl+p");
    assert!(app.command_palette.is_open());
    app.handle_key(&alt_delete);
    assert_eq!(text(&app), " alpha beta");
    assert_eq!(revision(&app), 1);
    app.handle_key("esc");
    assert!(!app.command_palette.is_open());

    // Once search and palette close and Emacs owns input again, Alt+Delete kills " alpha".
    app.handle_key(&alt_delete);
    assert_eq!(text(&app), " beta");
    assert_eq!(revision(&app), 2);

    // 4. Configured binding on "alt+delete" takes precedence over Emacs forward-word kill, while a binding on "alt+d" does not suppress emacs_key("alt+delete").
    app.config
        .set_keybinding("alt+d", "file.save")
        .expect("valid alt+d custom binding");
    assert!(app.emacs_key(&alt_delete));
    assert_eq!(text(&app), "");
    assert_eq!(revision(&app), 3);
    app.handle_key("ctrl+z");
    assert_eq!(text(&app), " beta");
    app.emacs.revision = revision(&app);

    app.config
        .set_keybinding("alt+delete", "palette.open")
        .expect("valid alt+delete custom binding");
    assert!(!app.emacs_key(&alt_delete));
    assert_eq!(text(&app), " beta");
    app.handle_key(&alt_delete);
    assert!(app.command_palette.is_open());
    assert_eq!(text(&app), " beta");
    app.handle_key("esc");
}
