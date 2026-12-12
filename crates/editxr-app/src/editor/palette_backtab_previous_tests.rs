//! CPBT-01..03 (`r1110-253-command-palette-backtab-previous`, issue #253):
//! While the Command Palette is open and fits, decoded `BackTab` (`"backtab"`,
//! `Press` and `Repeat`) selects the previous filtered command with wraparound
//! identically to `Shift+Tab` and `Up` while keeping the query and palette open
//! and preserving document, clipboard, history, and existing guard/owner routing.
#![allow(clippy::too_many_lines)]

use std::path::PathBuf;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::command_palette::CommandPalette;
use editxr_core::state::{DirtyExit, ExitPhase};
use editxr_document::BufferRevision;
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::EditorApp;

#[derive(Debug, Clone, PartialEq, Eq)]
struct PaletteDocSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    dirty: bool,
    resolved_path: PathBuf,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    scroll_offset: usize,
    clipboard: Option<String>,
    history: editxr_document::History,
}

fn snapshot(app: &EditorApp) -> PaletteDocSnapshot {
    let revision = app.editor_state.document.revision();
    let saved_revision = app.editor_state.document.saved_revision();
    PaletteDocSnapshot {
        bytes: app.document_bytes(),
        revision,
        saved_revision,
        dirty: revision != saved_revision,
        resolved_path: app.session.resolved_path().to_path_buf(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        scroll_offset: app.scroll_offset,
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        history: app.editor_state.document.history().clone(),
    }
}

fn selected_index(palette: &CommandPalette) -> Option<usize> {
    let selected_id = &palette.selected_command()?.id;
    palette
        .filtered_commands()
        .iter()
        .position(|cmd| &cmd.id == selected_id)
}

fn selected_id(palette: &CommandPalette) -> Option<String> {
    palette.selected_command().map(|cmd| cmd.id.clone())
}

fn decoded_key(
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
    expected: &str,
) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    let Some(InputEvent::Key(key)) = decode_event(&event) else {
        panic!("expected decode_event to produce InputEvent::Key for {expected}");
    };
    assert_eq!(key, expected);
    key
}

fn type_query(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        if ch == ' ' {
            app.handle_key("space");
        } else {
            app.handle_key(&ch.to_string());
        }
    }
}

fn seed_dirty_app(doc: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(doc);
    app.viewport = (80, 24);
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.scroll_offset = 1;
    app.clipboard.set_internal_buffer("seeded-clip-café");
    app.notification = None;
    (app, dir)
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::handle_command_palette_key (M1: omit "backtab" from the "up" | "shift+tab" arm; M2: route "backtab" to select_next() or execute/close instead of select_prev()).
// traceability: untraced - CPBT-01 (#253) while the Command Palette is open and fits, decoded BackTab ("backtab", Press and Repeat) calls select_prev() with wraparound identically to Shift+Tab across unfiltered, multi-match, single-match, empty-match, and tiny-viewport states while keeping the query and palette open.
#[test]
fn cpbt_01_alias_matches_existing_action() {
    for (code, modifiers) in [
        (KeyCode::BackTab, KeyModifiers::NONE),
        (KeyCode::Tab, KeyModifiers::SHIFT),
        (KeyCode::Up, KeyModifiers::NONE),
    ] {
        let release = Event::Key(KeyEvent::new_with_kind(
            code,
            modifiers,
            KeyEventKind::Release,
        ));
        assert!(
            decode_event(&release).is_none(),
            "KeyEventKind::Release for {code:?} {modifiers:?} must decode to None"
        );
    }

    let doc = "alpha café\nbeta 界\ngamma\n";

    // 1. Unfiltered and filtered ("export", "tab") palettes: stepping backwards across first/last/middle with wraparound on Press and Repeat.
    for query in ["", "export", "tab"] {
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            let backtab = decoded_key(KeyCode::BackTab, KeyModifiers::NONE, kind, "backtab");
            let shift_tab = decoded_key(KeyCode::Tab, KeyModifiers::SHIFT, kind, "shift+tab");

            let (mut bt_app, _dir_bt) = seed_dirty_app(doc);
            let (mut st_app, _dir_st) = seed_dirty_app(doc);
            let before = snapshot(&bt_app);

            bt_app.open_command_palette();
            st_app.open_command_palette();
            if !query.is_empty() {
                type_query(&mut bt_app, query);
                type_query(&mut st_app, query);
            }

            let count = bt_app.command_palette.filtered_commands().len();
            assert!(
                count >= 2,
                "query {query:?} must have at least 2 matches, got {count}"
            );
            let last = count - 1;
            assert_eq!(selected_index(&bt_app.command_palette), Some(0));

            // Step backwards through all `count` filtered matches (0 -> count-1 -> ... -> 0) and wrap to `last` again.
            let expected_sequence: Vec<usize> =
                (1..=count).map(|step| count - step).chain([last]).collect();
            for expected_idx in expected_sequence {
                bt_app.handle_key(&backtab);
                st_app.handle_key(&shift_tab);

                assert!(bt_app.command_palette.is_open());
                assert_eq!(bt_app.command_palette.query(), query);
                assert_eq!(
                    selected_index(&bt_app.command_palette),
                    Some(expected_idx),
                    "backtab ({kind:?}, query={query:?}) must select index {expected_idx}"
                );
                assert_eq!(
                    selected_id(&bt_app.command_palette),
                    selected_id(&st_app.command_palette),
                    "backtab ({kind:?}, query={query:?}) selected command ID must match shift+tab"
                );
                assert_eq!(snapshot(&bt_app), before);
            }
        }
    }

    // 2. Single-match ("Redo") and zero-match ("zzzz_no_match_1110") filtered states.
    let backtab = decoded_key(
        KeyCode::BackTab,
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "backtab",
    );
    let shift_tab = decoded_key(
        KeyCode::Tab,
        KeyModifiers::SHIFT,
        KeyEventKind::Press,
        "shift+tab",
    );

    for (query, expected_count) in [("Redo", 1usize), ("zzzz_no_match_1110", 0usize)] {
        let (mut bt_app, _dir_bt) = seed_dirty_app(doc);
        let (mut st_app, _dir_st) = seed_dirty_app(doc);
        let before = snapshot(&bt_app);

        bt_app.open_command_palette();
        st_app.open_command_palette();
        type_query(&mut bt_app, query);
        type_query(&mut st_app, query);
        assert_eq!(
            bt_app.command_palette.filtered_commands().len(),
            expected_count
        );

        bt_app.handle_key(&backtab);
        st_app.handle_key(&shift_tab);

        assert!(bt_app.command_palette.is_open());
        assert_eq!(bt_app.command_palette.query(), query);
        assert_eq!(
            selected_id(&bt_app.command_palette),
            selected_id(&st_app.command_palette)
        );
        assert_eq!(snapshot(&bt_app), before);
    }

    // 3. Tiny viewport (20, 3) where !palette_fits: BackTab matches Shift+Tab resize guard.
    let (mut bt_tiny, _dir_bt_t) = seed_dirty_app(doc);
    let (mut st_tiny, _dir_st_t) = seed_dirty_app(doc);
    bt_tiny.open_command_palette();
    st_tiny.open_command_palette();
    bt_tiny.handle_key("down");
    st_tiny.handle_key("down");
    assert_eq!(selected_index(&bt_tiny.command_palette), Some(1));
    bt_tiny.viewport = (20, 3);
    st_tiny.viewport = (20, 3);

    bt_tiny.handle_key(&backtab);
    st_tiny.handle_key(&shift_tab);

    assert_eq!(selected_index(&bt_tiny.command_palette), Some(1));
    assert_eq!(
        selected_id(&bt_tiny.command_palette),
        selected_id(&st_tiny.command_palette)
    );
    assert_eq!(bt_tiny.notification, st_tiny.notification);
    assert_eq!(
        bt_tiny.notification.as_deref(),
        Some("Enlarge the terminal to use the palette (Esc closes)")
    );
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::handle_command_palette_key (M3: evaluate "backtab" before the !palette_fits guard or outside the open command_palette branch).
// traceability: untraced - CPBT-02 and CPBT-03 (#253) BackTab preserves document, caret, selection, path, seeded clipboard, and full History, respects the !palette_fits small-viewport guard, and preserves closed-palette and higher-priority owner routing.
#[test]
fn cpbt_02_controls_preserve_state_and_routing() {
    // Non-vacuous History inequality control.
    let (mut hist_a, _da) = create_test_app("alpha\n");
    let (mut hist_b, _db) = create_test_app("alpha\n");
    for key in ["x", "!", "ctrl+z"] {
        hist_a.handle_key(key);
    }
    for key in ["x", "?", "ctrl+z"] {
        hist_b.handle_key(key);
    }
    assert_ne!(snapshot(&hist_a).history, snapshot(&hist_b).history);

    let backtab = decoded_key(
        KeyCode::BackTab,
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "backtab",
    );

    // 1. Closed palette: BackTab does not open the palette or mutate document/clipboard/history state.
    let (mut closed_app, _dir_c) = seed_dirty_app("alpha café\nbeta 界\ngamma\n");
    let closed_before = snapshot(&closed_app);
    assert!(!closed_app.command_palette.is_open());
    closed_app.handle_key(&backtab);
    assert!(!closed_app.command_palette.is_open());
    assert_eq!(snapshot(&closed_app), closed_before);

    // 2. Small-viewport !palette_fits guard (20, 3) on an open palette at index 2 refuses BackTab (kills M3).
    let (mut app, _dir) = seed_dirty_app("alpha café\nbeta 界\ngamma\n");
    let before = snapshot(&app);
    app.open_command_palette();
    app.handle_key("down");
    app.handle_key("down");
    assert_eq!(selected_index(&app.command_palette), Some(2));

    app.viewport = (20, 3);
    app.handle_key(&backtab);
    assert_eq!(
        selected_index(&app.command_palette),
        Some(2),
        "!palette_fits small-viewport guard must block BackTab from moving selection"
    );
    assert_eq!(
        app.notification.as_deref(),
        Some("Enlarge the terminal to use the palette (Esc closes)")
    );
    app.viewport = (80, 24);
    app.notification = None;
    assert_eq!(snapshot(&app), before);

    // 3. Higher-priority owners (DirtyExit::Prompt and intent_input_active) shield an open Command Palette from BackTab.
    app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    app.handle_key(&backtab);
    assert_eq!(
        selected_index(&app.command_palette),
        Some(2),
        "DirtyExit prompt must shield open Command Palette from BackTab"
    );
    app.exit_phase = ExitPhase::Editing;

    app.intent_input_active = true;
    app.handle_key(&backtab);
    assert_eq!(
        selected_index(&app.command_palette),
        Some(2),
        "intent_input_active must shield open Command Palette from BackTab"
    );
    app.intent_input_active = false;
    assert_eq!(snapshot(&app), before);

    // 4. Existing palette keys (Tab, Shift+Tab, Up, Down, PageUp, PageDown, printable query chars, Esc) remain intact.
    app.handle_key("tab");
    assert_eq!(selected_index(&app.command_palette), Some(3));
    app.handle_key("shift+tab");
    assert_eq!(selected_index(&app.command_palette), Some(2));
    app.handle_key(&backtab);
    assert_eq!(selected_index(&app.command_palette), Some(1));
    app.handle_key("down");
    assert_eq!(selected_index(&app.command_palette), Some(2));
    app.handle_key("up");
    assert_eq!(selected_index(&app.command_palette), Some(1));
    app.handle_key("page-down");
    assert!(selected_index(&app.command_palette).unwrap() > 1);
    app.handle_key("page-up");
    assert_eq!(selected_index(&app.command_palette), Some(1));

    app.handle_key("s");
    app.handle_key("a");
    assert_eq!(app.command_palette.query(), "sa");
    assert_eq!(snapshot(&app), before);

    app.handle_key("esc");
    assert!(!app.command_palette.is_open());
    assert_eq!(snapshot(&app), before);
}
