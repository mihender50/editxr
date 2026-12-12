//! R1075-668-MW-01..05: forward mark-word through the real app key route.
use super::super::tests::create_test_app;
use super::super::EditorApp;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use editxr_core::command::InputEvent;

fn emacs_app(source: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(source);
    let _ = app.render_frame(80, 24);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("ctrl+p");
    app.command_palette.set_query("Toggle Emacs-style subset");
    app.handle_key("enter");
    assert!(app.emacs.enabled);
    (app, dir)
}

fn press(app: &mut EditorApp, shifted: bool) {
    let mods = if shifted {
        KeyModifiers::ALT | KeyModifiers::SHIFT
    } else {
        KeyModifiers::ALT
    };
    let Some(InputEvent::Key(key)) =
        editxr_terminal::decode_event(&Event::Key(KeyEvent::new(KeyCode::Char('@'), mods)))
    else {
        panic!("Alt+@ must decode");
    };
    assert_eq!(key, if shifted { "alt+shift+@" } else { "alt+@" });
    app.handle_key(&key);
}

#[derive(Debug, PartialEq, Eq)]
struct SourceState {
    bytes: Vec<u8>,
    revision: u64,
    saved: u64,
    history: (usize, usize),
    ring: Vec<String>,
    generation: u64,
}

fn source(app: &EditorApp) -> SourceState {
    let d = &app.editor_state.document;
    SourceState {
        bytes: app.document_bytes(),
        revision: d.revision().get(),
        saved: d.saved_revision().get(),
        history: (d.history().applied().len(), d.history().redoable().len()),
        ring: app.emacs.ring.clone(),
        generation: app.emacs.generation,
    }
}

fn anchor(app: &EditorApp) -> Option<usize> {
    app.selection_anchor_row
        .zip(app.selection_anchor_col)
        .map(|(r, c)| app.offset_for(r, c))
}

// mutant: move the caret, restart each repeat, populate the ring, or consume only one alias.
// traceability: untraced - R1075-668-MW-01/02/04 is a post-v1 #668 slice without an authorized manifest row.
#[test]
fn r1075_668_mw_01_aliases_repeat_without_moving_or_editing() {
    for shifted in [false, true] {
        let (mut app, _dir) = emacs_app("one two three");
        app.emacs.ring = vec!["saved kill".into(), "older".into()];
        let before = source(&app);
        for expected in [3, 7, 13, 13] {
            press(&mut app, shifted);
            assert_eq!(app.current_byte_offset(), 0, "mark-word must retain caret");
            assert_eq!(anchor(&app), Some(expected));
            assert!(app.emacs.mark);
            assert_eq!(source(&app), before);
        }
        app.handle_key("ctrl+g");
        assert!(!app.emacs.mark);
        assert_eq!(anchor(&app), None);
        press(&mut app, shifted);
        app.handle_key("esc");
        assert!(!app.emacs.mark);
        assert_eq!(anchor(&app), None);
    }
}

// mutant: reuse a backward/unmarked anchor, or change the selection when no progress exists.
// traceability: untraced - R1075-668-MW-02 post-v1 restart and EOF behavior is outside the protected manifest.
#[test]
fn r1075_668_mw_02_backward_unmarked_and_no_progress() {
    let (mut app, _dir) = emacs_app("one two");
    app.handle_key("ctrl+space");
    app.handle_key("alt+f");
    assert_eq!(app.current_byte_offset(), 3);
    press(&mut app, false);
    assert_eq!(anchor(&app), Some(7));
    assert_eq!(app.current_byte_offset(), 3);
    app.handle_key("ctrl+g");
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(7);
    app.cursor_col = 0;
    press(&mut app, false);
    assert_eq!(anchor(&app), Some(3), "unmarked selection must not extend");
    app.cursor_col = 7;
    let before = (anchor(&app), app.emacs.mark, source(&app));
    press(&mut app, false);
    assert_eq!((anchor(&app), app.emacs.mark, source(&app)), before);
    assert_eq!(app.cursor_col, 7);
    let (mut empty, _empty_dir) = emacs_app("");
    press(&mut empty, false);
    assert_eq!(anchor(&empty), None);
    assert!(!empty.emacs.mark);
    let (mut invalid, _invalid_dir) = emacs_app("one e\u{301}cole three");
    invalid.emacs.mark = true;
    invalid.selection_anchor_row = Some(0);
    invalid.selection_anchor_col = Some(5); // Inside e + combining accent.
    press(&mut invalid, false);
    assert_eq!(
        anchor(&invalid),
        Some(3),
        "invalid forward anchor restarts at caret"
    );
}

// mutant: select one byte rather than the shared forward-word endpoint.
// traceability: untraced - R1075-668-MW-03 post-v1 Unicode and physical-line semantics have no authorized manifest mapping.
#[test]
fn r1075_668_mw_03_concrete_unicode_and_shared_word_policy() {
    for (text, start, expected) in [
        ("one two", 1, 3),
        ("...one", 0, 6),
        (" \tone", 0, 5),
        ("e\u{301}cole!", 0, 7),
        ("漢字 next", 0, 6),
        ("a\r\nb", 1, 4),
        ("a\nb", 1, 3),
        ("👩‍💻 hi", 0, 14),
    ] {
        let (mut app, _dir) = emacs_app(text);
        (app.cursor_row, app.cursor_col) = app.row_col_for_offset(start);
        assert_eq!(
            app.emacs_word_target(start, true),
            expected,
            "fixture {text:?}"
        );
        let before = source(&app);
        press(&mut app, false);
        assert_eq!(anchor(&app), Some(expected), "fixture {text:?}");
        assert_eq!(app.current_byte_offset(), start);
        assert!(app.emacs_valid_endpoint(expected));
        assert_eq!(source(&app), before);
    }
}

// mutant: ignore context synchronization and extend a mark from an old revision/lifetime.
// traceability: untraced - R1075-668-MW-03 existing document-local lifetime and revision synchronization for post-v1 #668.
#[test]
fn r1075_668_mw_04_stale_revision_and_identity_retire_old_marks() {
    let (mut app, _dir) = emacs_app("one two three");
    app.cursor_col = 13;
    app.handle_key("!");
    app.cursor_col = 0;
    press(&mut app, false);
    press(&mut app, false);
    assert_eq!(anchor(&app), Some(7));
    // Simulate the stored driver revision predating an externally reduced publication.
    app.emacs.revision = app.editor_state.document.revision().get() - 1;
    press(&mut app, false);
    assert_eq!(anchor(&app), Some(3));
    let mut identity = app.editor_state.document_key.unwrap();
    identity.open_generation += 1;
    app.editor_state.document_key = Some(identity);
    press(&mut app, false);
    assert!(!app.emacs.enabled);
    assert!(!app.emacs.mark);
    assert_eq!(anchor(&app), None);
}

// mutant: populate the ring, preserve yank-pop authority, or forbid read-only selection.
// traceability: untraced - R1075-668-MW-04/05 post-v1 read-only selection and yank-pop invalidation contract.
#[test]
fn r1075_668_mw_05_readonly_ring_history_and_yank_pop() {
    let (mut app, _dir) = emacs_app("one two");
    app.emacs.ring = vec!["A".into(), "B".into()];
    app.handle_key("alt+y");
    assert!(app.emacs.receipt.is_some());
    app.readonly = true;
    app.editor_state.set_read_only(true);
    let before = source(&app);
    let caret = app.current_byte_offset();
    press(&mut app, false);
    assert!(app.emacs.mark);
    assert_eq!(app.current_byte_offset(), caret);
    assert_eq!(source(&app), before);
    assert!(app.emacs.receipt.is_none());
    app.readonly = false;
    app.editor_state.set_read_only(false);
    app.handle_key("alt+shift+y");
    assert_eq!(
        source(&app),
        before,
        "mark-word cannot grant stale yank-pop authority"
    );
}

// mutant: intercept keys before higher owners, or enable the command outside raw Emacs mode.
// traceability: untraced - R1075-668-MW-05 post-v1 owner and profile exclusion, not a protected feature-manifest claim.
#[test]
fn r1075_668_mw_06_owner_search_disabled_and_modal_routes() {
    for owner in ["palette", "find", "search", "disabled", "nonraw", "modal"] {
        let (mut app, _dir) = emacs_app("one two");
        match owner {
            "palette" => app.handle_key("ctrl+p"),
            "find" => app.handle_key("ctrl+f"),
            "search" => app.handle_key("alt+s"),
            "disabled" => app.emacs_reset(),
            "nonraw" => app.handle_key("ctrl+r"),
            _ => {
                app.emacs_reset();
                app.emacs_toggle_modal_profile();
                app.handle_key("i");
            }
        }
        let before = source(&app);
        press(&mut app, false);
        assert!(!app.emacs.mark, "owner {owner}");
        assert_eq!(anchor(&app), None, "owner {owner}");
        assert_eq!(source(&app), before, "owner {owner}");
        match owner {
            "palette" => assert!(app.command_palette.is_open()),
            "find" => assert!(app.find_query.is_some()),
            "search" => assert!(app.emacs.search.is_some()),
            _ => {}
        }
    }
}
