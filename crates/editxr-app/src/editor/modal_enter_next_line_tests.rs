//! Post-v1 #663 Enter alias controls; no existing F-id mapping is claimed.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_document::History;
use editxr_terminal::decode_event;

use super::super::tests::create_test_app;
use super::super::EditorApp;
use super::Mode;

#[derive(Debug, PartialEq, Eq)]
struct DocumentState {
    bytes: Vec<u8>,
    revision: u64,
    history: History,
}

fn document_state(app: &EditorApp) -> DocumentState {
    DocumentState {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        history: app.editor_state.document.history().clone(),
    }
}

fn enter_state(app: &EditorApp) -> (usize, usize, Option<usize>, Option<usize>, Mode) {
    (
        app.cursor_row,
        app.cursor_col,
        app.goal_screen_col,
        app.caret_focus,
        app.modal_editing.mode,
    )
}

fn normal_app(source: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(source);
    app.handle_key("ctrl+r");
    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    app.handle_key("enter");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    (app, dir)
}

fn decoded_enter(app: &mut EditorApp, kind: KeyEventKind) -> Option<String> {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Enter,
        KeyModifiers::NONE,
        kind,
    ));
    match decode_event(&event) {
        Some(InputEvent::Key(name)) => {
            app.handle_key(&name);
            Some(name)
        }
        None => None,
        other => panic!("unexpected decoded input for Enter {kind:?}: {other:?}"),
    }
}

fn decoded_plus(app: &mut EditorApp, kind: KeyEventKind) -> Option<String> {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('+'),
        KeyModifiers::NONE,
        kind,
    ));
    match decode_event(&event) {
        Some(InputEvent::Key(name)) => {
            app.handle_key(&name);
            Some(name)
        }
        None => None,
        other => panic!("unexpected decoded input for + {kind:?}: {other:?}"),
    }
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::handle_modal_subset_key (M1: omitting bare Normal Enter alias fails Enter/+ equivalence; M2: routing Enter to insertion fails unchanged document state; M3: landing at column zero fails the first-grapheme target; M4: repositioning on the final row fails no-op state equality).
// traceability: untraced - MEN-01/02 (#663) decoded Normal Enter Press/Repeat exactly matches bare + at valid grapheme boundaries with unchanged document state, and Release does not dispatch (post-v1 contract has no authorized features.yaml row).
#[test]
fn men_01_decoded_enter_matches_bare_plus_without_editing() {
    let source = "one\r\n  e\u{301}中👩\u{200d}💻\r\nlast";

    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let (mut enter_app, _enter_dir) = normal_app(source);
        let (mut plus_app, _plus_dir) = normal_app(source);
        for app in [&mut enter_app, &mut plus_app] {
            app.cursor_col = 1;
            app.goal_screen_col = Some(17);
            app.caret_focus = None;
        }
        let before = document_state(&enter_app);

        assert_eq!(
            decoded_enter(&mut enter_app, kind).as_deref(),
            Some("enter")
        );
        assert_eq!(decoded_plus(&mut plus_app, kind).as_deref(), Some("+"));
        assert_eq!(enter_state(&enter_app), enter_state(&plus_app));
        assert_eq!(
            enter_state(&enter_app),
            (1, 2, None, Some(1), Mode::Normal),
            "Enter must land at the first whole grapheme after indentation"
        );
        assert_eq!(document_state(&enter_app), before);
        assert_eq!(document_state(&plus_app), before);
    }

    let (mut app, _dir) = normal_app(source);
    let before = (enter_state(&app), document_state(&app));
    assert_eq!(decoded_enter(&mut app, KeyEventKind::Release), None);
    assert_eq!((enter_state(&app), document_state(&app)), before);
}

// traceability: untraced - MEN-02 (#663) blank rows, empty/trailing rows and final-row no-op preserve the exact bare + boundaries and state (post-v1 contract has no authorized features.yaml row).
#[test]
fn men_02_blank_empty_trailing_and_final_rows_follow_plus_boundaries() {
    for (source, row, col, expected) in [
        ("one\n \t \nlast", 0, 0, (1, 3)),
        ("", 0, 0, (0, 0)),
        ("one\n", 0, 0, (1, 0)),
        ("one\n", 1, 0, (1, 0)),
        ("one\nlast", 1, 2, (1, 2)),
    ] {
        let (mut enter_app, _enter_dir) = normal_app(source);
        let (mut plus_app, _plus_dir) = normal_app(source);
        for app in [&mut enter_app, &mut plus_app] {
            app.cursor_row = row;
            app.cursor_col = col;
            app.goal_screen_col = Some(9);
            app.caret_focus = None;
        }
        let before = document_state(&enter_app);
        let before_position = enter_state(&enter_app);

        assert_eq!(
            decoded_enter(&mut enter_app, KeyEventKind::Press).as_deref(),
            Some("enter")
        );
        assert_eq!(
            decoded_plus(&mut plus_app, KeyEventKind::Press).as_deref(),
            Some("+")
        );
        assert_eq!(enter_state(&enter_app), enter_state(&plus_app));
        assert_eq!(document_state(&enter_app), before);
        assert_eq!(document_state(&plus_app), before);
        assert_eq!(
            (enter_app.cursor_row, enter_app.cursor_col),
            expected,
            "source={source:?}"
        );
        if row == expected.0 {
            assert_eq!(enter_state(&enter_app), before_position);
        } else {
            assert_eq!(enter_app.goal_screen_col, None);
            assert_eq!(enter_app.caret_focus, Some(expected.0));
        }
    }
}

// traceability: untraced - MEN-03 (#663) Enter retains Disabled/Insert, Visual, prompt/search and pending count/operator routing (post-v1 contract has no authorized features.yaml row).
#[test]
fn men_03_enter_preserves_other_modes_owners_and_pending_sequences() {
    let (mut disabled, _disabled_dir) = create_test_app("body");
    assert_eq!(
        decoded_enter(&mut disabled, KeyEventKind::Press).as_deref(),
        Some("enter")
    );
    assert_eq!(disabled.document_bytes(), b"\nbody");

    let (mut insert, _insert_dir) = normal_app("body");
    insert.handle_key("i");
    assert_eq!(
        decoded_enter(&mut insert, KeyEventKind::Press).as_deref(),
        Some("enter")
    );
    assert_eq!(insert.document_bytes(), b"\nbody");
    assert_eq!(insert.modal_editing.mode, Mode::Insert);

    let (mut visual, _visual_dir) = normal_app("one\n  two");
    visual.handle_key("v");
    let visual_before = (enter_state(&visual), document_state(&visual));
    assert_eq!(
        decoded_enter(&mut visual, KeyEventKind::Press).as_deref(),
        Some("enter")
    );
    assert_eq!(
        (enter_state(&visual), document_state(&visual)),
        visual_before
    );

    for prefix in ["2", "d"] {
        let (mut pending, _pending_dir) = normal_app("one\n  two");
        pending.handle_key(prefix);
        let before = (enter_state(&pending), document_state(&pending));
        assert_eq!(
            decoded_enter(&mut pending, KeyEventKind::Press).as_deref(),
            Some("enter")
        );
        assert_eq!((pending.cursor_row, pending.cursor_col), (0, 0));
        assert_eq!(document_state(&pending), before.1);
        assert_eq!(
            pending.notification.as_deref(),
            Some("Unsupported modal subset sequence")
        );
        assert!(pending.modal_editing.pending.is_none());
    }

    let (mut find, _find_dir) = normal_app("one\n  two");
    find.handle_key("ctrl+f");
    assert_eq!(
        decoded_enter(&mut find, KeyEventKind::Press).as_deref(),
        Some("enter")
    );
    assert_eq!(find.find_query.as_deref(), Some(""));
    assert_eq!((find.cursor_row, find.cursor_col), (0, 0));
    assert_eq!(find.modal_editing.mode, Mode::Normal);
}
