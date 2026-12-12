//! #535: the rendered view draws an inline link as its label and reveals the
//! full syntax on the caret line. Every test drives `handle_key` and
//! `handle_mouse`, the two doors the terminal loop uses, and reads the screen
//! from the rendered frame and the document from the rope.

use super::tests::create_test_app;
use super::*;

const DOC: &str = "intro line\nSee [label](https://example.com/x) end\nlast\n";
const FULL: &str = "See [label](https://example.com/x) end";

fn row_text(frame: &Frame, row: u16) -> String {
    let mut s = String::new();
    for col in 0..frame.width() {
        if let Some(c) = frame.cell(CellPosition { row, col }) {
            s.push_str(if c.glyph.is_empty() { " " } else { &c.glyph });
        }
    }
    s.trim_end().to_string()
}

fn app_at(text: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(text);
    let _ = app.render_frame(80, 24);
    (app, dir)
}

fn doc(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).expect("UTF-8 fixtures")
}

fn frame_of(app: &mut EditorApp) -> Frame {
    app.render_frame(80, 24)
}

fn row1(app: &mut EditorApp) -> String {
    row_text(&frame_of(app), 1)
}

fn click(app: &mut EditorApp, row: usize, col: usize) {
    app.handle_mouse(&MouseInput::CursorPosition { row, col });
}

#[test]
fn a_link_draws_as_its_label_until_the_caret_arrives_on_its_line() {
    let (mut app, _d) = app_at(DOC);
    assert_eq!(row1(&mut app), "See label end", "opening is not an act");
    app.handle_key("down");
    assert_eq!(row1(&mut app), FULL, "the caret line shows the full syntax");
    app.handle_key("down");
    assert_eq!(row1(&mut app), "See label end", "and hides it on leaving");
    app.handle_key("up");
    assert_eq!(row1(&mut app), FULL, "and shows it again on return");
    assert_eq!(doc(&app), DOC, "the view never writes");
}

#[test]
fn the_raw_view_keeps_the_full_link_syntax_with_the_caret_elsewhere() {
    let (mut app, _d) = app_at(DOC);
    app.handle_key("ctrl+r");
    assert_eq!(row1(&mut app), FULL, "raw view is unchanged");
    app.handle_key("ctrl+r");
    assert_eq!(row1(&mut app), "See label end");
}

// traceability: F-003-STA-01 - STY1 owns the style fixture environment; existing assertions remain intact.
#[test]
fn the_label_keeps_a_link_style_that_the_rest_of_the_line_lacks() {
    if super::style_test_environment::isolate("editor::link_projection_tests::the_label_keeps_a_link_style_that_the_rest_of_the_line_lacks") {
        return;
    }
    let (mut app, _d) = app_at(DOC);
    app.test_color_mode = Some(editxr_core::theme::ColorMode::TrueColor);
    let frame = frame_of(&mut app);
    let cell = |col: u16| frame.cell(CellPosition { row: 1, col }).cloned().unwrap();
    let (plain, label_first, label_last) = (cell(0), cell(4), cell(8));
    assert_eq!(label_first.glyph, "l");
    assert_eq!(label_last.glyph, "l");
    assert!(label_first.modifiers.bold, "link label is bold");
    assert!(!plain.modifiers.bold);
    assert_ne!(label_first.fg, plain.fg, "link label is coloured");
    assert_eq!(label_first.fg, label_last.fg);
    assert_eq!(cell(10).fg, plain.fg, "text after the link is plain");
}

#[test]
fn a_click_after_a_hidden_url_lands_on_the_character_clicked() {
    let (mut app, _d) = app_at(DOC);
    // Screen "See label end": column 10 is the `e` of `end`.
    click(&mut app, 1, 10);
    app.handle_key("Q");
    assert_eq!(
        doc(&app),
        "intro line\nSee [label](https://example.com/x) Qend\nlast\n",
        "the insert lands before `end`, not inside the URL"
    );
}

#[test]
fn a_click_on_the_label_lands_inside_the_label() {
    let (mut app, _d) = app_at(DOC);
    click(&mut app, 1, 6); // `b` of label
    app.handle_key("Q");
    assert_eq!(
        doc(&app),
        "intro line\nSee [laQbel](https://example.com/x) end\nlast\n"
    );
}

#[test]
fn moving_down_onto_a_link_line_keeps_the_column_the_reader_was_looking_at() {
    let (mut app, _d) = app_at(DOC);
    for _ in 0..9 {
        app.handle_key("right");
    }
    app.handle_key("down");
    // Screen column 9 of `See label end` is the space after the label, which
    // is source byte 34 (after the `)`), not byte 9 inside `[label`.
    assert_eq!((app.cursor_row, app.cursor_col), (1, 34));
    assert_eq!(row1(&mut app), FULL, "and the line is now engaged");
}

#[test]
fn a_selection_over_a_hidden_url_copies_the_url_bytes() {
    let (mut app, _d) = app_at(DOC);
    for _ in 0..9 {
        app.handle_key("right");
    }
    app.handle_key("shift+down");
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(9))
    );
    assert_eq!((app.cursor_row, app.cursor_col), (1, 34));
    app.handle_key("ctrl+c");
    for key in ["down", "end", "ctrl+v"] {
        app.handle_key(key);
    }
    assert_eq!(
        doc(&app),
        "intro line\nSee [label](https://example.com/x) end\nlaste\nSee [label](https://example.com/x)\n",
        "the copy is the source between the anchor and the caret, URL included"
    );
}

#[test]
fn several_links_and_nested_emphasis_on_one_line() {
    let (mut app, _d) = app_at("top\n[a](u1) and [**b** *c*](u2) end\n");
    assert_eq!(row1(&mut app), "a and b c end");
    // Screen column 6 is the `b` of the second label: source byte 15.
    click(&mut app, 1, 6);
    app.handle_key("Q");
    assert_eq!(doc(&app), "top\n[a](u1) and [**Qb** *c*](u2) end\n");
}

#[test]
fn a_link_in_a_list_item_is_hidden_and_a_table_cell_is_left_alone() {
    let (mut app, _d) =
        app_at("top\n- see [a](https://e.com) now\n\n| h | i |\n|---|---|\n| [x](u) | y |\n");
    assert_eq!(row1(&mut app), "\u{2022} see a now");
    let frame = frame_of(&mut app);
    let row = row_text(&frame, 5);
    assert!(
        row.contains("\u{2502} x ") && !row.contains("[x](u)"),
        "a table cell now draws its label too (#550): {row:?}"
    );
}

#[test]
fn syntax_that_is_not_a_link_is_drawn_as_written() {
    // An escaped bracket loses only its backslash (#547), an inline image
    // draws its alt text (#549), and an empty label stays as written.
    let (mut app, _d) = app_at("top\n\\[a](b) ![alt](p.png) [](u)\n");
    assert_eq!(row1(&mut app), "[a](b) alt [](u)");
}

// traceability: untraced - #547 #549 clicks across a hidden image tail and a decoded entity land on the glyph's own byte
#[test]
fn a_click_after_an_inline_image_or_an_entity_lands_on_the_byte_it_points_at() {
    let (mut app, _d) = app_at("top\npic ![alt](p.png){width=4c height=2c} &copy; x\n");
    assert_eq!(row1(&mut app), "pic alt \u{a9} x");
    // Screen column 4 is the `a` of the alt text: source byte 6.
    click(&mut app, 1, 4);
    app.handle_key("Q");
    assert_eq!(
        doc(&app),
        "top\npic ![Qalt](p.png){width=4c height=2c} &copy; x\n"
    );
    // Screen column 10 is the `x`, after the entity: the click maps to its byte.
    let (mut app, _d) = app_at("top\npic ![alt](p.png){width=4c height=2c} &copy; x\n");
    click(&mut app, 1, 10);
    app.handle_key("Q");
    assert_eq!(
        doc(&app),
        "top\npic ![alt](p.png){width=4c height=2c} &copy; Qx\n"
    );
}
