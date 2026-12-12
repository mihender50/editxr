//! R1077-663-MRCF: session-only character-find repeats through app dispatch.
use super::super::*;
use super::Mode;
use crate::{cli::OpenOptions, session::Session};
use editxr_document::{DocumentRope, DocumentState, History};

fn app(source: &str) -> EditorApp {
    let options = OpenOptions {
        path: "unused-virtual.md".into(),
        readonly: false,
        line: None,
        workspace_root: None,
    };
    let mut app = EditorApp::new(Session::untitled(), &DocumentState::default(), &options);
    app.editor_state.document =
        DocumentState::new(DocumentRope::from_bytes(source.as_bytes()).unwrap());
    app
}
fn normal(source: &str) -> EditorApp {
    let mut app = app(source);
    app.handle_key("ctrl+r");
    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    app.handle_key("enter");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    app
}
fn find(app: &mut EditorApp, operator: &str, target: &str) {
    app.handle_key(operator);
    app.handle_key(target);
}
#[derive(Debug, PartialEq, Eq)]
struct State {
    bytes: Vec<u8>,
    revision: u64,
    clean: bool,
    history: History,
    mode: Mode,
}
fn state(app: &EditorApp) -> State {
    State {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        clean: app.editor_state.document.is_clean(),
        history: app.editor_state.document.history().clone(),
        mode: app.modal_editing.mode,
    }
}

// mutant: M1 remove repeat dispatch; M5 edit bytes during a repeat.
// traceability: untraced - R1077-663-MRCF-01/03 Unicode on-match and bounded counts (EX-663).
#[test]
fn r1077_mrcf_01_semicolon_repeats_find_with_unicode_and_counts() {
    for (operator, start, direct, once, twice) in [("f", 0, 1, 4, 10), ("F", 16, 13, 10, 4)] {
        let mut app = normal("xéxéxéxéxéx\n");
        app.cursor_col = start;
        let before = state(&app);
        find(&mut app, operator, "é");
        assert_eq!(app.cursor_col, direct);
        app.handle_key(";");
        assert_eq!(app.cursor_col, once, "{operator} repeat");
        app.handle_key("2");
        app.handle_key(";");
        assert_eq!(app.cursor_col, twice, "{operator} counted repeat");
        assert_eq!(state(&app), before);
    }
}

// mutant: M3 do not skip the already adjacent till target.
// traceability: untraced - R1077-663-MRCF-01 t/T progression and multi-byte preceding clusters (EX-663).
#[test]
fn r1077_mrcf_01_till_adjacent_repeat_advances_both_directions() {
    for (operator, start, direct, once, twice) in [("t", 0, 0, 3, 9), ("T", 14, 14, 11, 5)] {
        let mut app = normal("ax bx cx dx ex\n");
        app.cursor_col = start;
        find(&mut app, operator, "x");
        assert_eq!(app.cursor_col, direct);
        let before = state(&app);
        app.handle_key(";");
        assert_eq!(app.cursor_col, once, "{operator} adjacent repeat");
        app.handle_key("2");
        app.handle_key(";");
        assert_eq!(app.cursor_col, twice);
        assert_eq!(state(&app), before);
    }
    let mut app = normal("👩‍💻éaé界é\n");
    find(&mut app, "t", "é");
    assert_eq!(app.cursor_col, 0);
    app.handle_key(";");
    assert_eq!(app.cursor_col, "👩‍💻é".len());
    app.handle_key(";");
    assert_eq!(app.cursor_col, "👩‍💻éaé".len());
}

// mutant: M2 do not reverse comma; M4 remember comma's reversed operator.
// traceability: untraced - R1077-663-MRCF-02 comma counts preserve original direction and till semantics (EX-663).
#[test]
fn r1077_mrcf_02_comma_reverses_without_replacing_original_find() {
    for (operator, start, direct, reverse, same) in [
        ("f", 4, 7, 1, 4),
        ("F", 10, 7, 13, 10),
        ("t", 5, 6, 2, 3),
        ("T", 9, 8, 12, 11),
    ] {
        let mut app = normal("ax bx cx dx ex\n");
        app.cursor_col = start;
        find(&mut app, operator, "x");
        assert_eq!(app.cursor_col, direct);
        let before = state(&app);
        app.handle_key("2");
        app.handle_key(",");
        assert_eq!(app.cursor_col, reverse, "{operator} counted reverse");
        app.handle_key(";");
        assert_eq!(app.cursor_col, same, "{operator} remembered direction");
        assert_eq!(state(&app), before);
    }
}

// mutant: M6 synthesize a remembered find when none exists, or wrap on failure.
// traceability: untraced - R1077-663-MRCF-03 no prior/no further match and grapheme boundary controls (EX-663).
#[test]
fn r1077_mrcf_03_missing_find_and_line_edges_are_noops() {
    for source in ["", "abc\n", "é\r\nx\n", "e\u{301}x👩‍💻x\n"] {
        let mut app = normal(source);
        let before = state(&app);
        for key in [";", ",", "2", ";", "9", "9", ","] {
            app.handle_key(key);
        }
        assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
        assert_eq!(state(&app), before);
    }
    for (operator, start, target) in [("f", 0, "b"), ("t", 0, "b"), ("F", 2, "a"), ("T", 2, "a")] {
        let mut app = normal("aba\nx\n");
        app.cursor_col = start;
        find(&mut app, operator, target);
        let before = state(&app);
        let col = app.cursor_col;
        app.handle_key(";");
        assert_eq!(app.cursor_col, col);
        assert_eq!(state(&app), before);
    }
}

// mutant: M7 consume punctuation before the Insert/Disabled guards.
// traceability: untraced - R1077-663-MRCF-04 ordinary insertion, visual/operator and overlay controls (EX-663).
#[test]
fn r1077_mrcf_04_ordinary_typing_and_other_routes_are_preserved() {
    let mut off = app("");
    off.handle_key(";");
    off.handle_key(",");
    assert_eq!(off.document_bytes(), b";,");
    let mut insert = normal("");
    insert.handle_key("i");
    insert.handle_key(";");
    insert.handle_key(",");
    assert_eq!(insert.document_bytes(), b";,");
    assert_eq!(insert.modal_editing.mode, Mode::Insert);
    let mut app = normal("ax bx cx\n");
    find(&mut app, "f", "x");
    let col = app.cursor_col;
    app.handle_key("ctrl+p");
    app.command_palette.set_query(";");
    app.handle_key(",");
    assert_eq!(app.cursor_col, col);
    assert!(app.command_palette.is_open());
    app.handle_key("esc");
    app.handle_key("v");
    app.handle_key(";");
    assert_eq!(app.cursor_col, col);
    assert_eq!(app.modal_editing.mode, Mode::Visual);
    app.handle_key("esc");
    app.handle_key("d");
    app.handle_key(";");
    assert_eq!(app.cursor_col, col);
    assert_eq!(app.document_bytes(), b"ax bx cx\n");
}

// mutant: M8 retain repeat memory on disable or a real tab-driver exchange.
// traceability: untraced - R1077-663-MRCF-03 session lifecycle resets (EX-663).
#[test]
fn r1077_mrcf_03_disable_and_tab_round_trip_clear_find_memory() {
    let mut app = normal("ax bx cx\n");
    find(&mut app, "f", "x");
    let col = app.cursor_col;
    app.toggle_modal_subset();
    app.toggle_modal_subset();
    app.handle_key(";");
    assert_eq!(app.cursor_col, col);
    find(&mut app, "f", "x");
    let col = app.cursor_col;
    app.tabs.parked.push(normal("other x x\n"));
    app.handle_key("ctrl+tab");
    app.handle_key("ctrl+shift+tab");
    app.handle_key(";");
    assert_eq!(app.cursor_col, col);
}
