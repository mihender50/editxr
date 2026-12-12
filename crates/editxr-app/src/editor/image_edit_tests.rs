//! Tests for F-055 S3 (a click inserts an image block) and S4 (resize by key or
//! drag). Each test names the clause it witnesses in `features.yaml`.
//!
//! Enumeration sources, where a test states an invariant:
//!
//! * mutation paths of the selection: the reducer variant list (insert, delete,
//!   undo, redo, reload, RPC, paste) is what changes a revision, and the
//!   selection is bound to a revision, so `the_selection_ends_with_any_other_edit`
//!   walks insert, delete and undo/redo through the real key handler;
//! * rows of a block: taken from the frame (`image_rows`), not from the caret.

use super::tests::{create_test_app, image_counter_lock, s2_png};
use super::*;
use crate::testutil::ScratchDir;

const INSERTED: &str = "![image](image.png){width=40c height=4c}";
const SANDWICH: &str = "before\n![a](x.png){width=10c height=4c}\nafter\n";

fn doc_text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).expect("the fixtures are UTF-8")
}

fn revision(app: &EditorApp) -> u64 {
    app.editor_state.document.revision().get()
}

/// The rows of a frame as strings, read from the cells.
fn image_rows(frame: &Frame, width: u16, rows: u16) -> Vec<String> {
    (0..rows)
        .map(|row| {
            (0..width)
                .map(|col| {
                    frame
                        .cell(CellPosition { row, col })
                        .map_or(' ', |cell| cell.glyph.chars().next().unwrap_or(' '))
                })
                .collect()
        })
        .collect()
}

fn alt_click(app: &mut EditorApp, row: usize) {
    app.handle_mouse(&MouseInput::InsertImage { row, col: 0 });
}

fn press(app: &mut EditorApp, row: usize, col: usize) {
    app.handle_mouse(&MouseInput::CursorPosition { row, col });
}

fn drag_to(app: &mut EditorApp, row: usize, col: usize) {
    app.handle_mouse(&MouseInput::SelectionRange {
        start_row: row,
        start_col: col,
        end_row: row,
        end_col: col,
    });
}

/// One pass of the real loop with at most one event delivered.
fn step(app: &mut EditorApp, screen: &mut Screen, event: Option<InputEvent>) {
    let mut paint = |_: &Frame| Ok(());
    let mut next = move |_: Duration| Ok(event.clone());
    loop_step(app, screen, (80, 24), &mut paint, &mut next).expect("the loop step runs");
}

/// An app whose terminal confirmed Kitty graphics, with a real PNG named
/// `image.png` beside the document.
fn graphics_app(initial: &str) -> (EditorApp, ScratchDir) {
    let (mut app, dir) = create_test_app(initial);
    dir.write("image.png", &s2_png(32, 16));
    app.graphics
        .force(crate::graphics_reply::GraphicsCapability::Supported);
    (app, dir)
}

fn status_text(app: &mut EditorApp) -> String {
    image_rows(&app.render_frame(80, 24), 80, 24)[23].clone()
}

// ---------------------------------------------------------------------------
// S3: Alt+click inserts a block
// ---------------------------------------------------------------------------

#[test]
fn an_alt_click_inserts_one_image_reference_before_the_clicked_line() {
    let (mut app, _dir) = create_test_app("alpha\nbeta\ngamma\n");
    let _ = app.render_frame(80, 24);
    let before = revision(&app);
    alt_click(&mut app, 1);
    assert_eq!(
        doc_text(&app),
        format!("alpha\n{INSERTED}\nbeta\ngamma\n"),
        "one new line, before the clicked line, and no other byte changed"
    );
    assert_eq!(revision(&app), before + 1, "exactly one semantic edit");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (2, 0),
        "the caret lands on the clicked line, which is now below the block"
    );
}

#[test]
fn an_alt_click_selects_the_new_block_and_does_not_start_a_drag() {
    let (app, _dir) = app_with_selected_block();
    let selected = app
        .selected_image
        .expect("the insert selects the new block");
    assert_eq!(selected.line, 1, "the block is the line the click inserted");
    assert!(!selected.dragging, "no button went down on a corner");
}

#[test]
fn the_inserted_block_renders_through_the_placeholder_path() {
    let (mut app, _dir) = create_test_app("alpha\nbeta\ngamma\n");
    let _ = app.render_frame(80, 24);
    alt_click(&mut app, 1);
    let rows = image_rows(&app.render_frame(80, 24), 80, 24);
    assert_eq!(rows[0].trim_end(), "alpha");
    let border = format!("+{}+", "-".repeat(38));
    assert_eq!(rows[1][..40], border, "top border of a 40-cell-wide block");
    assert_eq!(rows[4][..40], border, "bottom border four rows down");
    assert_eq!(rows[1].chars().nth(40), Some(' '), "and no wider than 40");
    assert!(
        rows[2].contains("image") && rows[3].contains("image.png - unavailable"),
        "alt text, file name and the unreadable-file notice: {:?}",
        &rows[1..5]
    );
    assert_eq!(
        rows[5].trim_end(),
        "beta",
        "the clicked line follows the block"
    );
    assert_eq!(rows[6].trim_end(), "gamma");
}

// traceability: F-049-UBI-01 - ctrl+shift+i (preferred) and ctrl+g (fallback) both insert image references
#[test]
fn the_insert_image_keys_insert_the_same_reference_as_an_alt_click() {
    let (mut clicked, _dir) = create_test_app("alpha\nbeta\ngamma\n");
    let _ = clicked.render_frame(80, 24);
    alt_click(&mut clicked, 1);
    let want = doc_text(&clicked);

    for key in ["ctrl+shift+i", "ctrl+g"] {
        let (mut app, _dir) = create_test_app("alpha\nbeta\ngamma\n");
        let _ = app.render_frame(80, 24);
        app.cursor_row = 1;
        app.handle_key(key);
        assert_eq!(
            doc_text(&app),
            want,
            "key {key} must insert the same reference as Alt+click"
        );
    }
}

// traceability: untraced - task-level 519-IMAGE-01/02 palette acceptance; canonical manifest is outside this unprotected slice (EX-519)
#[test]
fn palette_insert_image_reference_matches_the_shortcut_at_the_caret_line() {
    for (initial, row, col) in [
        ("", 0, 0),
        ("alpha\nbeta\ngamma\n", 1, 2),
        ("界e\u{301}👩‍💻\nbeta\n", 1, 0),
        ("![a](x.png){width=10c height=4c}\nbeta\n", 1, 2),
    ] {
        let (mut shortcut, _shortcut_dir) = create_test_app(initial);
        let (mut palette, _palette_dir) = create_test_app(initial);
        for app in [&mut shortcut, &mut palette] {
            app.cursor_row = row;
            app.cursor_col = col;
            let _ = app.render_frame(80, 24);
        }
        let before = revision(&palette);
        shortcut.handle_key("ctrl+shift+i");
        palette.handle_key("ctrl+p");
        palette.command_palette.set_query("Insert Image Reference");
        let commands = palette.command_palette.filtered_commands();
        assert_eq!(commands.len(), 1, "one discoverable image action");
        assert_eq!(commands[0].title, "Insert Image Reference");
        assert!(commands[0].is_enabled);
        palette.handle_key("enter");
        assert!(!palette.command_palette.is_open());
        assert_eq!(doc_text(&palette), doc_text(&shortcut));
        assert_eq!(revision(&palette), before + 1, "one semantic edit");
        assert_eq!(revision(&palette), revision(&shortcut));
        assert_eq!(
            (palette.cursor_row, palette.cursor_col),
            (shortcut.cursor_row, shortcut.cursor_col)
        );
        assert_eq!(
            palette.selected_image.as_ref().map(|image| image.line),
            shortcut.selected_image.as_ref().map(|image| image.line)
        );
    }
}

// traceability: untraced - task-level image palette cancellation must not edit the buffer (EX-519)
#[test]
fn cancelling_the_image_palette_action_does_not_edit_or_move_the_caret() {
    for cancel in ["esc", "ctrl+c"] {
        let (mut app, _dir) = create_test_app("alpha\nbeta\n");
        app.cursor_row = 1;
        app.cursor_col = 2;
        let _ = app.render_frame(80, 24);
        let before = revision(&app);
        app.handle_key("ctrl+p");
        app.command_palette.set_query("Insert Image Reference");
        assert_eq!(app.command_palette.filtered_commands().len(), 1);
        app.handle_key(cancel);
        assert!(!app.command_palette.is_open());
        assert_eq!(doc_text(&app), "alpha\nbeta\n");
        assert_eq!(revision(&app), before);
        assert_eq!((app.cursor_row, app.cursor_col), (1, 2));
        assert!(app.selected_image.is_none());
    }
}

// traceability: F-049-UBI-01 - Tab key indents and does NOT insert image references
#[test]
fn tab_does_not_insert_image() {
    let (mut app, _dir) = create_test_app("alpha\nbeta\ngamma\n");
    let _ = app.render_frame(80, 24);
    app.cursor_row = 1;
    app.handle_key("tab");
    assert!(
        app.selected_image.is_none(),
        "tab must not insert or select an image"
    );
    assert!(
        !doc_text(&app).contains("![image]"),
        "tab must not insert image markdown"
    );
}

#[test]
fn with_a_confirmed_capability_the_inserted_block_is_placed_once_at_the_clicked_row() {
    let _guard = image_counter_lock();
    let (mut app, _dir) = graphics_app("alpha\nbeta\ngamma\n");
    let mut screen = Screen::default();
    step(&mut app, &mut screen, None);
    let _ = app.take_graphics_bytes();
    step(
        &mut app,
        &mut screen,
        Some(InputEvent::Mouse(MouseInput::InsertImage {
            row: 1,
            col: 0,
        })),
    );
    step(&mut app, &mut screen, None);
    let bytes = app.take_graphics_bytes();
    let text = String::from_utf8_lossy(&bytes);
    let cup = "\u{1b}[2;1H";
    let transmit = "\u{1b}_Ga=T,f=100,i=1,p=1,c=40,r=4,C=1,q=2";
    let cup_at = text
        .find(cup)
        .unwrap_or_else(|| panic!("no cursor move to the clicked row; got {text:?}"));
    let transmit_at = text
        .find(transmit)
        .unwrap_or_else(|| panic!("no 40x4 transmission; got {text:?}"));
    assert_eq!(
        cup_at + cup.len(),
        transmit_at,
        "the placement is immediately preceded by the move to its top-left cell"
    );
    assert_eq!(
        text.matches("a=T").count(),
        1,
        "one transmission for one inserted block: {text:?}"
    );
}

#[test]
fn an_alt_click_on_a_read_only_document_inserts_nothing() {
    let (mut app, _dir) = create_test_app("alpha\nbeta\n");
    app.readonly = true;
    let _ = app.render_frame(80, 24);
    let before = (doc_text(&app), revision(&app));
    alt_click(&mut app, 1);
    assert_eq!((doc_text(&app), revision(&app)), before);
    assert!(
        app.notification
            .as_deref()
            .is_some_and(|n| n.contains("read-only")),
        "the refusal is said: {:?}",
        app.notification
    );
}

// traceability: F-055-STA-01 - issue 271 dirty-exit mouse regression
#[test]
fn modal_dirty_exit_blocks_image_mouse_edits() {
    let (mut app, _dir) = create_test_app("alpha\nbeta\n");
    app.handle_key("x");
    app.handle_key("ctrl+q");
    assert!(matches!(app.exit_phase, ExitPhase::DirtyExit(_)));
    let before = (doc_text(&app), revision(&app));
    alt_click(&mut app, 1);
    assert_eq!(
        (doc_text(&app), revision(&app)),
        before,
        "modal mouse must not edit source"
    );
}

// traceability: F-055-STA-01 - issue 271 every guarded modal blocks image mouse edits
#[test]
fn every_guarded_modal_blocks_image_mouse_edits() {
    // The five surfaces whose mouse input the guard drops; each opener is checked
    // to have put its modal up, so a no-op opener cannot pass the test vacuously.
    type Open = fn(&mut EditorApp);
    type IsUp = fn(&EditorApp) -> bool;
    let modals: [(&str, Open, IsUp); 5] = [
        (
            "dirty-exit",
            |app| {
                app.handle_key("x");
                app.handle_key("ctrl+q");
            },
            |app| matches!(app.exit_phase, ExitPhase::DirtyExit(_)),
        ),
        (
            "save-as",
            |app| app.handle_key("ctrl+shift+s"),
            |app| app.save_as_destination.is_some(),
        ),
        (
            "find",
            |app| app.handle_key("ctrl+f"),
            |app| app.find_query.is_some(),
        ),
        (
            "doctor",
            |app| app.doctor_report = Some("doctor".to_owned()),
            |app| app.doctor_report.is_some(),
        ),
        (
            "audit",
            |app| app.audit_report = Some("audit".to_owned()),
            |app| app.audit_report.is_some(),
        ),
    ];
    for (name, open, is_up) in modals {
        let (mut app, _dir) = create_test_app("alpha\nbeta\n");
        open(&mut app);
        assert!(is_up(&app), "{name}: precondition, the modal is up");
        let before = (doc_text(&app), revision(&app));
        alt_click(&mut app, 1);
        assert_eq!(
            (doc_text(&app), revision(&app)),
            before,
            "{name}: modal mouse must not edit source"
        );
    }
}

// traceability: F-055-STA-01 - issue 271 the intent prompt blocks image edits, not the menu
#[test]
fn the_intent_prompt_blocks_image_mouse_edits_but_a_right_click_opens_the_menu() {
    let (mut app, _dir) = create_test_app("alpha\nbeta\n");
    app.handle_key("ctrl+i");
    assert!(
        app.intent_input_active,
        "precondition: the intent prompt is up"
    );
    let before = (doc_text(&app), revision(&app));
    alt_click(&mut app, 1);
    assert_eq!(
        (doc_text(&app), revision(&app)),
        before,
        "intent prompt: an image edit must not change the source"
    );
    app.handle_mouse(&MouseInput::RightClick { row: 0, col: 1 });
    assert!(
        app.context_menu.is_some(),
        "a right-click still opens the menu over the prompt"
    );
}

// traceability: F-055-STA-01 - issue 271 an open context menu blocks image edits, not its dismissal
#[test]
fn an_open_context_menu_blocks_image_mouse_edits_but_a_press_dismisses_it() {
    let (mut app, _dir) = create_test_app("alpha\nbeta\n");
    app.handle_mouse(&MouseInput::RightClick { row: 0, col: 1 });
    assert!(
        app.context_menu.is_some(),
        "precondition: the context menu is open"
    );
    let before = (doc_text(&app), revision(&app));
    alt_click(&mut app, 1);
    assert_eq!(
        (doc_text(&app), revision(&app)),
        before,
        "open context menu: an image edit must not change the source"
    );
    press(&mut app, 1, 1);
    assert!(
        app.context_menu.is_none(),
        "a plain press still dismisses the menu"
    );
}

#[test]
fn an_alt_click_in_raw_view_inserts_before_the_source_line_shown_on_that_row() {
    let (mut app, _dir) = create_test_app("alpha\nbeta\ngamma\n");
    app.raw_view = true;
    let _ = app.render_frame(80, 24);
    alt_click(&mut app, 2);
    assert_eq!(doc_text(&app), format!("alpha\nbeta\n{INSERTED}\ngamma\n"));
    let rows = image_rows(&app.render_frame(80, 24), 80, 24);
    assert_eq!(
        rows[2].trim_end(),
        INSERTED,
        "raw view draws the reference verbatim, with no block"
    );
}

#[test]
fn an_alt_click_below_the_last_line_clamps_to_the_last_line() {
    let (mut app, _dir) = create_test_app("alpha\nbeta\n");
    let _ = app.render_frame(80, 24);
    alt_click(&mut app, 20);
    // "alpha\nbeta\n" has a third, empty line; the click clamps onto it.
    assert_eq!(doc_text(&app), format!("alpha\nbeta\n{INSERTED}\n"));
}

#[test]
fn an_alt_click_on_a_row_of_a_block_inserts_before_that_block_not_inside_it() {
    // Rows 1..=4 are the one reference on source line 1. Every one of them is a
    // click on line 1, so the new reference goes in front of it. The old
    // `scroll_offset + row` arithmetic would have named lines 1, 2, 3 and 4.
    // Enumeration source: the block's rows as drawn in the frame.
    let (mut probe, _dir) = create_test_app(SANDWICH);
    let frame = probe.render_frame(80, 24);
    let rows = image_rows(&frame, 80, 24);
    let block_rows: Vec<usize> = (0..6)
        .filter(|r| rows[*r].starts_with(['+', '|']))
        .collect();
    assert_eq!(
        block_rows,
        vec![1, 2, 3, 4],
        "the frame draws a 4-row block"
    );
    for row in block_rows {
        let (mut app, _dir) = create_test_app(SANDWICH);
        let _ = app.render_frame(80, 24);
        alt_click(&mut app, row);
        assert_eq!(
            doc_text(&app),
            format!("before\n{INSERTED}\n![a](x.png){{width=10c height=4c}}\nafter\n"),
            "an Alt+click on block row {row}"
        );
    }
}

#[test]
fn an_alt_click_after_scrolling_inserts_at_the_scrolled_line() {
    let mut text = String::new();
    for n in 0..40 {
        use std::fmt::Write as _;
        let _ = writeln!(text, "line {n}");
    }
    let (mut app, _dir) = create_test_app(&text);
    let _ = app.render_frame(80, 24);
    // The caret drives the scroll: a frame follows it, so a bare scroll event
    // would be undone by the next render.
    for _ in 0..3 {
        app.handle_key("page-down");
    }
    let _ = app.render_frame(80, 24);
    let offset = app.scroll_offset;
    assert!(offset > 0, "the fixture scrolled");
    alt_click(&mut app, 3);
    let want_line = offset + 3;
    let text = doc_text(&app);
    let lines: Vec<&str> = text.split('\n').collect();
    assert_eq!(lines[want_line], INSERTED, "inserted at the scrolled line");
    assert_eq!(lines[want_line + 1], format!("line {want_line}"));
}

#[test]
fn the_insert_is_one_undo_step_and_redo_puts_it_back() {
    let (mut app, _dir) = create_test_app("alpha\nbeta\n");
    let _ = app.render_frame(80, 24);
    let original = doc_text(&app);
    alt_click(&mut app, 1);
    let inserted = doc_text(&app);
    assert_ne!(inserted, original);
    app.handle_key("ctrl+z");
    assert_eq!(
        doc_text(&app),
        original,
        "one Ctrl+Z removes the whole line"
    );
    app.handle_key("ctrl+y");
    assert_eq!(doc_text(&app), inserted, "Ctrl+Y puts it back");
}

// ---------------------------------------------------------------------------
// S4: resize by key
// ---------------------------------------------------------------------------

/// An app with one inserted block, selected, and the frame drawn once.
fn app_with_selected_block() -> (EditorApp, ScratchDir) {
    let (mut app, dir) = create_test_app("alpha\nbeta\ngamma\n");
    let _ = app.render_frame(80, 24);
    alt_click(&mut app, 1);
    let _ = app.render_frame(80, 24);
    (app, dir)
}

fn attribute_of(app: &EditorApp, line: usize) -> String {
    let text = doc_text(app);
    let line = text.split('\n').nth(line).unwrap_or_default().to_owned();
    line.split_once('{')
        .map(|(_, rest)| format!("{{{rest}"))
        .unwrap_or_default()
}

#[test]
fn the_four_resize_keys_change_one_axis_by_one_cell() {
    let (mut app, _dir) = app_with_selected_block();
    for (key, want) in [
        ("alt+right", "{width=41c height=4c}"),
        ("alt+left", "{width=40c height=4c}"),
        ("alt+down", "{width=40c height=5c}"),
        ("alt+up", "{width=40c height=4c}"),
    ] {
        let before = revision(&app);
        app.handle_key(key);
        assert_eq!(attribute_of(&app, 1), want, "after {key}");
        assert_eq!(revision(&app), before + 1, "{key} is one semantic edit");
    }
    assert_eq!(
        doc_text(&app),
        format!("alpha\n{INSERTED}\nbeta\ngamma\n"),
        "back where it started, and no other byte moved"
    );
}

#[test]
fn a_resize_key_edits_only_the_attribute_block_and_is_one_undo_step() {
    let (mut app, _dir) =
        create_test_app("alpha\n  ![a cat](dir/cat.png){width=10c height=4c}  \nbeta\n");
    let _ = app.render_frame(80, 24);
    app.handle_key("down");
    app.handle_key("alt+right");
    assert_eq!(
        doc_text(&app),
        "alpha\n  ![a cat](dir/cat.png){width=11c height=4c}  \nbeta\n",
        "alt, path and the author's spaces are untouched"
    );
    app.handle_key("ctrl+z");
    assert_eq!(
        doc_text(&app),
        "alpha\n  ![a cat](dir/cat.png){width=10c height=4c}  \nbeta\n"
    );
}

#[test]
fn a_resize_at_a_bound_commits_nothing() {
    for (text, key) in [
        ("![a](x.png){width=3c height=9c}\n", "alt+left"),
        ("![a](x.png){width=500c height=9c}\n", "alt+right"),
        ("![a](x.png){width=9c height=3c}\n", "alt+up"),
        ("![a](x.png){width=9c height=200c}\n", "alt+down"),
    ] {
        let (mut app, _dir) = create_test_app(text);
        let _ = app.render_frame(80, 24);
        app.handle_key("right"); // the caret engages the image line
        let before = (doc_text(&app), revision(&app));
        app.handle_key(key);
        assert_eq!(
            (doc_text(&app), revision(&app)),
            before,
            "{key} on {text:?}"
        );
        assert!(
            app.notification
                .as_deref()
                .is_some_and(|n| n.contains("limit")),
            "{key} says the limit was reached: {:?}",
            app.notification
        );
    }
}

#[test]
fn a_resize_key_with_no_image_to_resize_changes_nothing_and_says_so() {
    let (mut app, _dir) = create_test_app("alpha\nbeta\n");
    let _ = app.render_frame(80, 24);
    let before = (doc_text(&app), revision(&app));
    app.handle_key("alt+right");
    assert_eq!((doc_text(&app), revision(&app)), before);
    let note = app.notification.clone().unwrap_or_default();
    assert!(
        note.contains("No image") && note.contains("Alt+click"),
        "the notice says what to do: {note:?}"
    );
}

#[test]
fn a_resize_key_acts_on_the_image_line_under_the_caret_when_nothing_is_selected() {
    let (mut app, _dir) = create_test_app(SANDWICH);
    let _ = app.render_frame(80, 24);
    assert!(app.selected_image.is_none());
    app.handle_key("down"); // onto the reference
    app.handle_key("alt+down");
    assert_eq!(
        doc_text(&app),
        "before\n![a](x.png){width=10c height=5c}\nafter\n"
    );
}

#[test]
fn a_reference_without_an_attribute_block_gains_one_at_the_default_size_plus_the_step() {
    let (mut app, _dir) = create_test_app("![a](x.png)\nafter\n");
    let _ = app.render_frame(80, 24);
    app.handle_key("alt+right");
    assert_eq!(
        doc_text(&app),
        "![a](x.png){width=41c height=4c}\nafter\n",
        "the default is 40 by 4, and the step is applied to it"
    );
}

#[test]
fn a_resize_on_a_read_only_document_changes_nothing() {
    let (mut app, _dir) = create_test_app(SANDWICH);
    app.readonly = true;
    let _ = app.render_frame(80, 24);
    app.handle_key("down");
    let before = (doc_text(&app), revision(&app));
    app.handle_key("alt+right");
    assert_eq!((doc_text(&app), revision(&app)), before);
    assert!(app
        .notification
        .as_deref()
        .is_some_and(|n| n.contains("read-only")));
}

#[test]
fn the_selection_ends_with_the_next_key() {
    let (mut app, _dir) = app_with_selected_block();
    assert!(app.selected_image.is_some(), "an insert selects the block");
    app.handle_key("x");
    assert!(app.selected_image.is_none(), "typing ends the selection");
    let before = doc_text(&app);
    app.handle_key("alt+right");
    assert_eq!(
        doc_text(&app),
        before,
        "with nothing selected and the caret on text, a resize key resizes nothing"
    );
}

#[test]
fn the_selection_ends_with_any_other_edit() {
    // Enumeration source: the reducer variant list. Typing is "insert",
    // Backspace is "delete", Ctrl+Z / Ctrl+Y are "undo" and "redo". Reload, RPC
    // and paste reach the same revision counter; the selection is bound to the
    // revision, so setting it stale is the same observation (the last case).
    for path in ["insert", "delete", "undo", "redo", "other revision"] {
        let (mut app, _dir) = app_with_selected_block();
        let original = doc_text(&app);
        match path {
            "insert" => app.insert_char('z'),
            "delete" => {
                app.insert_char('z');
                app.delete_backward();
            }
            "undo" => app.apply_history(HistoryIntent::Undo),
            "redo" => {
                app.apply_history(HistoryIntent::Undo);
                app.apply_history(HistoryIntent::Redo);
            }
            _ => {
                let selected = app.selected_image.expect("selected");
                app.selected_image = Some(image_edit::SelectedImage {
                    revision: BufferRevision::from_u64(selected.revision.get() + 7),
                    ..selected
                });
            }
        }
        // The caret is now on a text line, so a resize that found no selection
        // finds no image at the caret either.
        app.cursor_row = 0;
        app.cursor_col = 0;
        let before = doc_text(&app);
        let rev = revision(&app);
        app.handle_key("alt+right");
        assert_eq!(
            (doc_text(&app), revision(&app)),
            (before, rev),
            "after {path} the old selection must not resize ({original:?})"
        );
    }
}

#[test]
fn the_status_row_names_the_selected_block_and_its_footprint() {
    let (mut app, _dir) = app_with_selected_block();
    assert!(
        status_text(&mut app).starts_with("IMG 40x4 | "),
        "{:?}",
        status_text(&mut app)
    );
    app.handle_key("alt+right");
    assert!(
        status_text(&mut app).starts_with("IMG 41x4 | "),
        "{:?}",
        status_text(&mut app)
    );
    app.handle_key("x");
    assert!(
        !status_text(&mut app).contains("IMG"),
        "the tag goes with the selection: {:?}",
        status_text(&mut app)
    );
    // And it sits beside the line-number tag without displacing it.
    let (mut app, _dir) = app_with_selected_block();
    app.line_numbers.toggle();
    let status = status_text(&mut app);
    assert!(status.starts_with("LN IMG 40x4 | "), "{status:?}");
}

// traceability: F-028 - issue 279 wide status cells
#[test]
fn status_row_preserves_wide_path_and_cursor_columns() {
    let file_path =
        std::path::PathBuf::from(format!("{}-{}.md", "界".repeat(16), std::process::id()));
    std::fs::write(&file_path, b"alpha\n").unwrap();
    let (session, document) = Session::open(&file_path).unwrap();
    std::fs::remove_file(&file_path).unwrap();
    let opts = OpenOptions {
        path: file_path,
        readonly: false,
        line: None,
        workspace_root: None,
    };
    let mut app = EditorApp::new(session, &document, &opts);
    let frame = app.render_frame(80, 24);
    let col = (0..80)
        .find(|col| {
            frame
                .cell(CellPosition { row: 23, col: *col })
                .is_some_and(|c| c.glyph == "界")
        })
        .expect("visible CJK path glyph");
    assert_eq!(
        frame.cell(CellPosition { row: 23, col }).unwrap().width,
        2,
        "wide status glyph needs two cells"
    );
    assert_eq!(
        frame
            .cell(CellPosition {
                row: 23,
                col: col + 1
            })
            .unwrap()
            .width,
        0
    );
    let right = (0..79)
        .find(|c| {
            frame
                .cell(CellPosition { row: 23, col: *c })
                .is_some_and(|cell| cell.glyph == "L")
                && frame
                    .cell(CellPosition {
                        row: 23,
                        col: *c + 1,
                    })
                    .is_some_and(|cell| cell.glyph == "n")
        })
        .expect("cursor segment fits");
    assert_eq!(
        usize::from(right),
        80 - editxr_core::markdown_projection::text_columns("Ln 1, Col 1")
    );
}

// traceability: F-028 - issue 279 a wide status cluster cut by the right edge
#[test]
fn status_row_blanks_a_wide_cluster_cut_by_the_right_edge() {
    // The leading "a" puts every CJK cluster of the path on an odd column, so one
    // starts in column 79, where its second column would be off the 80-column row.
    let file_path =
        std::path::PathBuf::from(format!("a{}-{}.md", "界".repeat(45), std::process::id()));
    std::fs::write(&file_path, b"alpha\n").unwrap();
    let (session, document) = Session::open(&file_path).unwrap();
    std::fs::remove_file(&file_path).unwrap();
    let opts = OpenOptions {
        path: file_path,
        readonly: false,
        line: None,
        workspace_root: None,
    };
    let mut app = EditorApp::new(session, &document, &opts);
    let frame = app.render_frame(80, 24);
    assert!(
        (0..79).any(|col| frame
            .cell(CellPosition { row: 23, col })
            .is_some_and(|c| c.glyph == "界")),
        "precondition: the CJK path reaches the status row"
    );
    let last = frame.cell(CellPosition { row: 23, col: 79 }).unwrap();
    assert!(
        last.width <= 1,
        "no wide glyph starts in the last column: {:?} (width {})",
        last.glyph,
        last.width
    );
}

#[test]
fn a_resized_placement_is_replaced_without_a_second_transmission() {
    let _guard = image_counter_lock();
    let (mut app, _dir) = graphics_app("alpha\nbeta\ngamma\n");
    let mut screen = Screen::default();
    step(&mut app, &mut screen, None);
    step(
        &mut app,
        &mut screen,
        Some(InputEvent::Mouse(MouseInput::InsertImage {
            row: 1,
            col: 0,
        })),
    );
    step(&mut app, &mut screen, None);
    let _ = app.take_graphics_bytes();
    step(
        &mut app,
        &mut screen,
        Some(InputEvent::Key("alt+right".to_owned())),
    );
    step(&mut app, &mut screen, None);
    let bytes = app.take_graphics_bytes();
    let text = String::from_utf8_lossy(&bytes);
    assert!(
        text.contains("\u{1b}_Ga=d,d=i,i=1,p=1\u{1b}\\"),
        "the old placement goes, and only the placement: {text:?}"
    );
    assert!(
        text.contains("\u{1b}[2;1H\u{1b}_Ga=p,i=1,p=2,c=41,r=4,C=1,q=2"),
        "the image is placed again at the new footprint, after a move to its cell: {text:?}"
    );
    assert!(
        !text.contains("a=T"),
        "and the PNG is not sent a second time: {text:?}"
    );
}

#[test]
fn a_resize_never_transmits_a_file_above_the_cap() {
    let _guard = image_counter_lock();
    let (mut app, dir) = graphics_app("alpha\nbeta\ngamma\n");
    let mut big = s2_png(32, 16);
    // The number from F-055-UBI-04 (8 MiB), written out and not read from the
    // constant, so a change to the constant cannot move the file with it.
    big.resize(8 * 1024 * 1024 + 1, 0);
    dir.write("image.png", &big);
    let mut screen = Screen::default();
    step(&mut app, &mut screen, None);
    step(
        &mut app,
        &mut screen,
        Some(InputEvent::Mouse(MouseInput::InsertImage {
            row: 1,
            col: 0,
        })),
    );
    for key in ["alt+right", "alt+down", "alt+left"] {
        step(&mut app, &mut screen, Some(InputEvent::Key(key.to_owned())));
    }
    step(&mut app, &mut screen, None);
    let bytes = app.take_graphics_bytes();
    assert!(
        bytes.is_empty(),
        "a file over the cap is never placed, whatever its footprint: {:?}",
        String::from_utf8_lossy(&bytes)
    );
    let rows = image_rows(&app.render_frame(80, 24), 80, 24);
    assert!(
        rows[1].starts_with('+') && rows[3].contains("image.png"),
        "it keeps the placeholder: {:?}",
        &rows[1..5]
    );
}

// ---------------------------------------------------------------------------
// S4: resize by drag
// ---------------------------------------------------------------------------

#[test]
fn a_press_on_the_corner_selects_the_block_and_moves_no_caret() {
    let (mut app, _dir) = create_test_app(SANDWICH);
    let _ = app.render_frame(80, 24);
    // The block is 10 by 4 at screen rows 1..=4, so its corner is row 4, col 9.
    press(&mut app, 4, 9);
    assert!(app.selected_image.is_some(), "the corner selects the block");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0), "no caret moved");
    assert_eq!(
        app.caret_focus, None,
        "no line engaged, so the block still draws"
    );
    let rows = image_rows(&app.render_frame(80, 24), 80, 24);
    assert!(
        rows[1].starts_with('+'),
        "the block is still a block: {:?}",
        &rows[1..5]
    );
    assert!(status_text(&mut app).starts_with("IMG 10x4 | "));
}

#[test]
fn a_press_next_to_the_corner_is_an_ordinary_click() {
    // Enumeration source: the cells around the corner (row 4, col 9) in the frame.
    for (row, col) in [(4, 8), (3, 9), (4, 10), (5, 9), (1, 0), (2, 5)] {
        let (mut app, _dir) = create_test_app(SANDWICH);
        let _ = app.render_frame(80, 24);
        press(&mut app, row, col);
        assert!(
            app.selected_image.is_none(),
            "({row},{col}) selects nothing"
        );
    }
    // And the established behaviour of a click on the block is intact.
    let (mut app, _dir) = create_test_app(SANDWICH);
    let _ = app.render_frame(80, 24);
    press(&mut app, 3, 5);
    assert_eq!((app.cursor_row, app.cursor_col), (1, 0));
}

#[test]
fn a_corner_drag_on_a_read_only_document_changes_nothing() {
    let (mut app, _dir) = create_test_app(SANDWICH);
    app.readonly = true;
    let _ = app.render_frame(80, 24);
    press(&mut app, 4, 9);
    let before = (doc_text(&app), revision(&app));
    drag_to(&mut app, 6, 14);
    assert_eq!((doc_text(&app), revision(&app)), before);
    assert!(
        app.notification
            .as_deref()
            .is_some_and(|n| n.contains("read-only")),
        "the refusal is said: {:?}",
        app.notification
    );
}

#[test]
fn dragging_from_the_corner_sets_the_footprint_to_the_cell_under_the_pointer() {
    let (mut app, _dir) = create_test_app(SANDWICH);
    let _ = app.render_frame(80, 24);
    press(&mut app, 4, 9);
    // Pointer at screen (row 6, col 14): width 14 + 1, height 6 - 1 + 1.
    drag_to(&mut app, 6, 14);
    assert_eq!(
        doc_text(&app),
        "before\n![a](x.png){width=15c height=6c}\nafter\n"
    );
    // Back up and in: (row 3, col 5) is 6 wide and 3 high.
    drag_to(&mut app, 3, 5);
    assert_eq!(
        doc_text(&app),
        "before\n![a](x.png){width=6c height=3c}\nafter\n"
    );
    assert!(
        status_text(&mut app).starts_with("IMG 6x3 | "),
        "the selection follows its own edits"
    );
}

#[test]
fn a_drag_commits_one_edit_per_change_of_footprint_and_none_for_a_repeat() {
    let (mut app, _dir) = create_test_app(SANDWICH);
    let _ = app.render_frame(80, 24);
    press(&mut app, 4, 9);
    let start = revision(&app);
    drag_to(&mut app, 4, 10);
    drag_to(&mut app, 4, 10);
    drag_to(&mut app, 4, 10);
    assert_eq!(
        revision(&app),
        start + 1,
        "three events on one cell, one edit"
    );
    drag_to(&mut app, 5, 10);
    assert_eq!(revision(&app), start + 2, "a new cell is a new edit");
}

#[test]
fn a_drag_never_takes_the_footprint_outside_the_bounds() {
    let (mut app, _dir) = create_test_app(SANDWICH);
    let _ = app.render_frame(80, 24);
    press(&mut app, 4, 9);
    drag_to(&mut app, 0, 0);
    assert_eq!(
        doc_text(&app),
        "before\n![a](x.png){width=3c height=3c}\nafter\n",
        "a pointer above and left of the block is the smallest block, not zero"
    );
}

#[test]
fn a_drag_that_did_not_start_on_the_corner_selects_text_not_the_block() {
    let (mut app, _dir) = create_test_app(SANDWICH);
    let _ = app.render_frame(80, 24);
    press(&mut app, 0, 1);
    let before = doc_text(&app);
    drag_to(&mut app, 6, 14);
    assert_eq!(doc_text(&app), before, "the document is not touched");
    assert!(app.selection_anchor_row.is_some(), "it is a text selection");
    assert!(app.selected_image.is_none());
}

#[test]
fn a_drag_event_after_a_key_resize_resizes_nothing() {
    // F-055-EVT-34: any key ends the gesture, the four resize keys included.
    // Enumeration source: `resize_step_for_key`, the four keys it answers for.
    for key in ["alt+right", "alt+left", "alt+down", "alt+up"] {
        let (mut app, _dir) = create_test_app(SANDWICH);
        let _ = app.render_frame(80, 24);
        press(&mut app, 4, 9);
        assert!(
            app.selected_image.is_some_and(|selected| selected.dragging),
            "positive control: the press on the corner started a drag"
        );
        let started = revision(&app);
        app.handle_key(key);
        assert_eq!(
            revision(&app),
            started + 1,
            "{key}: the key itself resizes the selected block"
        );
        let after_key = (doc_text(&app), revision(&app));
        drag_to(&mut app, 6, 14);
        assert_eq!(
            (doc_text(&app), revision(&app)),
            after_key,
            "{key}: a drag event after the key resizes nothing"
        );
    }
}

#[test]
fn a_block_selected_by_the_insert_is_not_a_drag() {
    // A block selected by the insert is selected, but no button went down on its
    // corner, so a drag belongs to the text.
    let (mut app, _dir) = app_with_selected_block();
    let before = (doc_text(&app), revision(&app));
    drag_to(&mut app, 6, 14);
    assert_eq!((doc_text(&app), revision(&app)), before);
}

#[test]
fn the_selection_ends_with_a_right_click() {
    let (mut app, _dir) = app_with_selected_block();
    assert!(app.selected_image.is_some());
    app.handle_mouse(&MouseInput::RightClick { row: 8, col: 3 });
    assert!(app.selected_image.is_none());
}

#[test]
fn in_raw_view_a_press_on_the_cell_where_a_corner_would_be_selects_nothing() {
    // A one-row block has its corner on its own top row, which is also the row
    // the raw view draws the line on. Taller blocks put the rendered corner on
    // a row the raw view shows another line on, so they cannot tell the two
    // views apart.
    let text = "![a](x.png){width=10c height=1c}\nafter\n";
    let (mut app, _dir) = create_test_app(text);
    let _ = app.render_frame(80, 24);
    press(&mut app, 0, 9);
    assert!(
        app.selected_image.is_some(),
        "positive control: in the rendered view that cell is the corner"
    );
    let (mut app, _dir) = create_test_app(text);
    app.raw_view = true;
    let _ = app.render_frame(80, 24);
    press(&mut app, 0, 9);
    assert!(app.selected_image.is_none());
}

#[test]
fn a_new_press_ends_the_drag() {
    let (mut app, _dir) = create_test_app(SANDWICH);
    let _ = app.render_frame(80, 24);
    press(&mut app, 4, 9);
    press(&mut app, 0, 1); // a press elsewhere
    let before = doc_text(&app);
    drag_to(&mut app, 6, 14);
    assert_eq!(doc_text(&app), before, "the old drag no longer resizes");
}

#[test]
fn a_key_ends_the_drag() {
    let (mut app, _dir) = create_test_app(SANDWICH);
    let _ = app.render_frame(80, 24);
    press(&mut app, 4, 9);
    app.handle_key("down");
    let before = doc_text(&app);
    drag_to(&mut app, 6, 14);
    assert_eq!(doc_text(&app), before);
}

#[test]
fn a_find_key_ends_the_selection() {
    // F-055-UBI-06: a key the Find handler consumes ends the selection too.
    let (mut app, _dir) = app_with_selected_block();
    assert!(app.selected_image.is_some(), "an insert selects the block");
    app.handle_key("ctrl+f");
    app.handle_key("esc");
    app.cursor_row = 0;
    app.cursor_col = 0;
    let before = (doc_text(&app), revision(&app));
    app.handle_key("alt+right");
    assert_eq!(
        (doc_text(&app), revision(&app)),
        before,
        "the block selected before Find is not resized after it"
    );
}

#[test]
fn a_prompt_key_ends_the_selection() {
    // F-055-UBI-06: a key a prompt, the palette or the dirty-exit prompt consumes
    // ends the selection too. The modal is opened by a call, not a key, so the
    // block is still selected when the first modal key arrives (a key that opens
    // a modal from the editor already ends it through `handle_editor_key`).
    // Enumeration source: the modal branches of `handle_key_after_graphics` that
    // Esc closes again.
    for modal in ["palette", "intent prompt", "dirty exit"] {
        let (mut app, _dir) = app_with_selected_block();
        match modal {
            "palette" => app.open_command_palette(),
            "intent prompt" => app.start_intent_input(),
            _ => app.request_quit(),
        }
        assert!(
            app.selected_image.is_some(),
            "{modal}: positive control, opening it left the block selected"
        );
        app.handle_key("esc");
        app.cursor_row = 0;
        app.cursor_col = 0;
        let before = (doc_text(&app), revision(&app));
        app.handle_key("alt+right");
        assert_eq!(
            (doc_text(&app), revision(&app)),
            before,
            "{modal}, Esc: the old block is not resized afterwards"
        );
    }
}

#[test]
fn a_resize_from_an_out_of_bounds_footprint_commits_one_inside_them() {
    // F-055-EVT-35. Enumeration source: both axes, both directions, each out of
    // range on the low side and on the high side.
    let cases = [
        ("width=1c height=9c", "alt+right", "width=4c height=9c"),
        ("width=1c height=9c", "alt+left", "width=3c height=9c"),
        ("width=9999c height=9c", "alt+right", "width=500c height=9c"),
        ("width=9999c height=9c", "alt+left", "width=499c height=9c"),
        ("width=10c height=1c", "alt+down", "width=10c height=4c"),
        ("width=10c height=1c", "alt+up", "width=10c height=3c"),
        (
            "width=10c height=9999c",
            "alt+down",
            "width=10c height=200c",
        ),
        ("width=10c height=9999c", "alt+up", "width=10c height=199c"),
        // Both axes out at once: the axis the key does not touch is held too.
        ("width=1c height=1c", "alt+right", "width=4c height=3c"),
        (
            "width=9999c height=9999c",
            "alt+up",
            "width=500c height=199c",
        ),
    ];
    for (authored, key, committed) in cases {
        let (mut app, _dir) = create_test_app(&format!("![a](x.png){{{authored}}}\nafter\n"));
        let _ = app.render_frame(80, 24);
        app.handle_key(key);
        assert_eq!(
            doc_text(&app),
            format!("![a](x.png){{{committed}}}\nafter\n"),
            "{authored} then {key}"
        );
    }
}

#[test]
fn with_line_numbers_on_the_corner_moves_right_by_the_gutter() {
    let (mut app, _dir) = create_test_app(SANDWICH);
    app.handle_key("ctrl+t");
    let _ = app.render_frame(80, 24);
    // Three source lines plus the empty fourth: two digits of width 1, plus one.
    let gutter = usize::from(app.gutter_width());
    assert!(gutter > 0);
    press(&mut app, 4, 9);
    assert!(
        app.selected_image.is_none(),
        "the old corner column is now a text cell"
    );
    // That press was an ordinary click and engaged the line; start again.
    let (mut app, _dir) = create_test_app(SANDWICH);
    app.handle_key("ctrl+t");
    let _ = app.render_frame(80, 24);
    press(&mut app, 4, 9 + gutter);
    assert!(
        app.selected_image.is_some(),
        "the corner is shifted by the gutter"
    );
    drag_to(&mut app, 5, 14 + gutter);
    assert_eq!(
        doc_text(&app),
        "before\n![a](x.png){width=15c height=5c}\nafter\n",
        "the pointer's gutter columns are not part of the footprint"
    );
}

#[test]
fn a_block_wider_than_the_viewport_has_its_corner_at_the_clipped_edge() {
    let (mut app, _dir) = create_test_app("before\n![a](x.png){width=200c height=4c}\nafter\n");
    let _ = app.render_frame(30, 12);
    app.viewport = (30, 12);
    press(&mut app, 4, 29);
    assert!(
        app.selected_image.is_some(),
        "the visible corner is the last column"
    );
    press(&mut app, 4, 199);
    assert!(
        app.selected_image.is_none(),
        "the requested corner is off screen"
    );
}

#[test]
fn in_raw_view_there_is_no_corner() {
    let (mut app, _dir) = create_test_app(SANDWICH);
    app.raw_view = true;
    let _ = app.render_frame(80, 24);
    press(&mut app, 4, 9);
    assert!(app.selected_image.is_none());
}

#[test]
fn an_engaged_image_line_has_no_corner() {
    let (mut app, _dir) = create_test_app(SANDWICH);
    let _ = app.render_frame(80, 24);
    press(&mut app, 2, 3); // an ordinary click engages the line
    assert_eq!(app.caret_focus, Some(1));
    let _ = app.render_frame(80, 24);
    press(&mut app, 4, 9);
    assert!(
        app.selected_image.is_none(),
        "the line draws literally, so there is no block to grab"
    );
}
