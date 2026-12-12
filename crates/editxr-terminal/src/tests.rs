//! Controls for the minimum terminal adapter.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io;
use std::rc::Rc;

use super::lifecycle::{KeyboardEnhancementState, Session, TerminalDriver};
use super::render::{paint_frame, render_frame_clipped};
use super::{decode_event, render_frame};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use editxr_core::command::{InputEvent, MouseInput};
use editxr_core::{AmbiguousWidth, Cell, CellPosition, Color, Frame, Modifiers};

#[derive(Clone)]
struct MockDriver {
    calls: Rc<RefCell<Vec<&'static str>>>,
    failures: Rc<RefCell<BTreeSet<&'static str>>>,
    keyboard_enhancement_supported: bool,
}

impl MockDriver {
    fn new(failures: impl IntoIterator<Item = &'static str>) -> Self {
        Self {
            calls: Rc::new(RefCell::new(Vec::new())),
            failures: Rc::new(RefCell::new(failures.into_iter().collect())),
            keyboard_enhancement_supported: true,
        }
    }

    fn new_unsupported(failures: impl IntoIterator<Item = &'static str>) -> Self {
        Self {
            calls: Rc::new(RefCell::new(Vec::new())),
            failures: Rc::new(RefCell::new(failures.into_iter().collect())),
            keyboard_enhancement_supported: false,
        }
    }

    fn call(&mut self, name: &'static str) -> io::Result<()> {
        self.calls.borrow_mut().push(name);
        if self.failures.borrow().contains(name) {
            Err(io::Error::other(name))
        } else {
            Ok(())
        }
    }
}

impl TerminalDriver for MockDriver {
    fn enable_raw_mode(&mut self) -> io::Result<()> {
        self.call("enable-raw")
    }

    fn enter_alternate_screen(&mut self) -> io::Result<()> {
        self.call("enter-alternate")
    }

    fn enable_mouse_capture(&mut self) -> io::Result<()> {
        self.call("enable-mouse")
    }

    fn enable_bracketed_paste(&mut self) -> io::Result<()> {
        self.call("enable-paste")
    }

    fn supports_keyboard_enhancement(&mut self) -> io::Result<bool> {
        self.call("supports-keyboard-enhancement")?;
        Ok(self.keyboard_enhancement_supported)
    }

    fn enable_keyboard_enhancement(&mut self) -> io::Result<()> {
        self.call("enable-keyboard-enhancement")
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        self.call("hide-cursor")
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.call("show-cursor")
    }

    fn disable_bracketed_paste(&mut self) -> io::Result<()> {
        self.call("disable-paste")
    }

    fn disable_keyboard_enhancement(&mut self) -> io::Result<()> {
        self.call("disable-keyboard-enhancement")
    }

    fn disable_mouse_capture(&mut self) -> io::Result<()> {
        self.call("disable-mouse")
    }

    fn leave_alternate_screen(&mut self) -> io::Result<()> {
        self.call("leave-alternate")
    }

    fn disable_raw_mode(&mut self) -> io::Result<()> {
        self.call("disable-raw")
    }
}

// traceability: untraced - direct positive control for global invariant INV-012
#[test]
fn session_enters_and_restores_all_modes_in_order() {
    let driver = MockDriver::new([]);
    let calls = Rc::clone(&driver.calls);
    let mut session = Session::enter(driver).expect("terminal setup should succeed");

    assert!(session.is_active());
    session.restore().expect("terminal restore should succeed");
    assert!(!session.is_active());
    assert_eq!(
        calls.borrow().as_slice(),
        [
            "enable-raw",
            "enter-alternate",
            "enable-mouse",
            "enable-paste",
            "supports-keyboard-enhancement",
            "enable-keyboard-enhancement",
            "hide-cursor",
            "show-cursor",
            "disable-keyboard-enhancement",
            "disable-paste",
            "disable-mouse",
            "leave-alternate",
            "disable-raw",
        ]
    );
}

// traceability: untraced - direct negative control: session skips keyboard enhancement on unsupported terminal
#[test]
fn session_bypasses_keyboard_enhancement_when_unsupported() {
    let driver = MockDriver::new_unsupported([]);
    let calls = Rc::clone(&driver.calls);
    let mut session = Session::enter(driver).expect("terminal setup should succeed");

    assert!(session.is_active());
    session.restore().expect("terminal restore should succeed");
    assert!(!session.is_active());
    assert_eq!(
        calls.borrow().as_slice(),
        [
            "enable-raw",
            "enter-alternate",
            "enable-mouse",
            "enable-paste",
            "supports-keyboard-enhancement",
            "hide-cursor",
            "show-cursor",
            "disable-paste",
            "disable-mouse",
            "leave-alternate",
            "disable-raw",
        ]
    );
}

// traceability: untraced - negative control: query failure degrades gracefully without error
#[test]
fn session_bypasses_keyboard_enhancement_when_query_fails() {
    let driver = MockDriver::new(["supports-keyboard-enhancement"]);
    let calls = Rc::clone(&driver.calls);
    let mut session =
        Session::enter(driver).expect("terminal setup should succeed even if keyboard query fails");

    assert!(session.is_active());
    session.restore().expect("terminal restore should succeed");
    assert!(!session.is_active());
    assert_eq!(
        calls.borrow().as_slice(),
        [
            "enable-raw",
            "enter-alternate",
            "enable-mouse",
            "enable-paste",
            "supports-keyboard-enhancement",
            "hide-cursor",
            "show-cursor",
            "disable-paste",
            "disable-mouse",
            "leave-alternate",
            "disable-raw",
        ]
    );
}

// traceability: untraced - negative control for INV-012 setup rollback through Drop
#[test]
fn partial_setup_failure_is_restored_by_the_guard_drop_path() {
    let driver = MockDriver::new(["hide-cursor"]);
    let calls = Rc::clone(&driver.calls);

    let error = Session::enter(driver)
        .err()
        .expect("cursor setup failure must be returned");
    assert_eq!(error.to_string(), "hide-cursor");
    assert_eq!(
        calls.borrow().as_slice(),
        [
            "enable-raw",
            "enter-alternate",
            "enable-mouse",
            "enable-paste",
            "supports-keyboard-enhancement",
            "enable-keyboard-enhancement",
            "hide-cursor",
            "show-cursor",
            "disable-keyboard-enhancement",
            "disable-paste",
            "disable-mouse",
            "leave-alternate",
            "disable-raw",
        ]
    );
}

// traceability: untraced - negative control that INV-012 cleanup is fail-open per step
#[test]
fn restoration_failure_does_not_skip_remaining_steps() {
    let driver = MockDriver::new(["show-cursor", "leave-alternate"]);
    let calls = Rc::clone(&driver.calls);
    let mut session = Session::enter(driver).expect("terminal setup should succeed");

    let error = session
        .restore()
        .expect_err("the first restoration failure must be returned");
    assert_eq!(error.to_string(), "show-cursor");
    assert_eq!(
        &calls.borrow()[7..],
        [
            "show-cursor",
            "disable-keyboard-enhancement",
            "disable-paste",
            "disable-mouse",
            "leave-alternate",
            "disable-raw",
        ]
    );
}

// traceability: untraced - drop-path control for global invariant INV-012
#[test]
fn drop_attempts_restoration_after_an_early_return() {
    let driver = MockDriver::new([]);
    let calls = Rc::clone(&driver.calls);
    {
        let _session = Session::enter(driver).expect("terminal setup should succeed");
    }
    assert_eq!(
        &calls.borrow()[7..],
        [
            "show-cursor",
            "disable-keyboard-enhancement",
            "disable-paste",
            "disable-mouse",
            "leave-alternate",
            "disable-raw",
        ]
    );
}

// traceability: untraced - spec section 13 adapter control has no feature contract
#[test]
fn key_presses_and_repeats_have_stable_canonical_names() {
    let press = Event::Key(KeyEvent::new(
        KeyCode::Char('S'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    let repeat = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Left,
        KeyModifiers::ALT,
        KeyEventKind::Repeat,
    ));

    assert_eq!(
        decode_event(&press),
        Some(InputEvent::Key("ctrl+shift+s".into()))
    );
    assert_eq!(
        decode_event(&repeat),
        Some(InputEvent::Key("alt+left".into()))
    );
}

// traceability: untraced - negative control for unsupported terminal event filtering
#[test]
fn releases_and_non_keyboard_events_do_not_become_commands() {
    let release = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('x'),
        KeyModifiers::NONE,
        KeyEventKind::Release,
    ));

    assert_eq!(decode_event(&release), None);
    assert_eq!(decode_event(&Event::FocusGained), None);
}

// traceability: untraced - mouse click event decoding maps to canonical CursorPosition
#[test]
fn mouse_click_maps_to_cursor_position() {
    let click = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 15,
        row: 8,
        modifiers: KeyModifiers::NONE,
    });

    assert_eq!(
        decode_event(&click),
        Some(InputEvent::Mouse(MouseInput::CursorPosition {
            row: 8,
            col: 15
        }))
    );
}

#[test]
fn an_alt_click_maps_to_insert_image_and_no_other_click_does() {
    let at = |kind: MouseEventKind, modifiers: KeyModifiers| {
        decode_event(&Event::Mouse(MouseEvent {
            kind,
            column: 15,
            row: 8,
            modifiers,
        }))
    };
    assert_eq!(
        at(MouseEventKind::Down(MouseButton::Left), KeyModifiers::ALT),
        Some(InputEvent::Mouse(MouseInput::InsertImage {
            row: 8,
            col: 15
        }))
    );
    // Enumeration source: every modifier set that is not exactly ALT, crossed
    // with every button crossterm reports for a press. None may insert.
    for modifiers in [
        KeyModifiers::NONE,
        KeyModifiers::SHIFT,
        KeyModifiers::CONTROL,
        KeyModifiers::ALT | KeyModifiers::SHIFT,
        KeyModifiers::ALT | KeyModifiers::CONTROL,
    ] {
        assert_eq!(
            at(MouseEventKind::Down(MouseButton::Left), modifiers),
            Some(InputEvent::Mouse(MouseInput::CursorPosition {
                row: 8,
                col: 15
            })),
            "a left click with {modifiers:?} is a plain click"
        );
    }
    assert_eq!(
        at(MouseEventKind::Down(MouseButton::Right), KeyModifiers::ALT),
        Some(InputEvent::Mouse(MouseInput::RightClick {
            row: 8,
            col: 15
        })),
        "Alt does not turn a right click into an insert"
    );
    assert_eq!(
        at(MouseEventKind::Drag(MouseButton::Left), KeyModifiers::ALT),
        Some(InputEvent::Mouse(MouseInput::SelectionRange {
            start_row: 8,
            start_col: 15,
            end_row: 8,
            end_col: 15
        })),
        "Alt does not turn a drag into an insert"
    );
}

#[test]
fn a_mouse_release_and_motion_without_a_button_decode_to_no_input() {
    // F-055-EVT-30: the decoder drops mouse-up and button-less motion, so a
    // corner drag stays armed until the next key or press. Enumeration source:
    // every button crossterm reports on a release, crossed with the modifier sets
    // the other mouse tests use, plus motion with no button held.
    let at = |kind: MouseEventKind, modifiers: KeyModifiers| {
        decode_event(&Event::Mouse(MouseEvent {
            kind,
            column: 15,
            row: 8,
            modifiers,
        }))
    };
    for modifiers in [KeyModifiers::NONE, KeyModifiers::ALT, KeyModifiers::CONTROL] {
        for button in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
            assert_eq!(
                at(MouseEventKind::Up(button), modifiers),
                None,
                "a {button:?} release with {modifiers:?} is no press and no drag"
            );
        }
        assert_eq!(
            at(MouseEventKind::Moved, modifiers),
            None,
            "motion with no button held with {modifiers:?} is no press and no drag"
        );
    }
}

// traceability: untraced - mouse scroll event decoding maps to canonical ViewportScroll
#[test]
fn mouse_scroll_maps_to_viewport_scroll() {
    let down = Event::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 0,
        row: 0,
        modifiers: KeyModifiers::NONE,
    });
    let up = Event::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollUp,
        column: 0,
        row: 0,
        modifiers: KeyModifiers::NONE,
    });

    assert_eq!(
        decode_event(&down),
        Some(InputEvent::Mouse(MouseInput::ViewportScroll { lines: 3 }))
    );
    assert_eq!(
        decode_event(&up),
        Some(InputEvent::Mouse(MouseInput::ViewportScroll { lines: -3 }))
    );
}

// traceability: untraced - terminal-side resize normalization precedes F-031 reflow
#[test]
fn resize_events_preserve_the_exact_terminal_dimensions() {
    assert_eq!(
        decode_event(&Event::Resize(123, 47)),
        Some(InputEvent::Resize {
            columns: 123,
            rows: 47,
        })
    );
}

// editxr #147: every frame began MoveTo(0,0), Clear(All), Hide, so a terminal
// that paints on clear showed a blank screen between frames (strobing under
// ConPTY), and the cursor was hidden and re-shown once per frame.
// traceability: untraced - flicker control for the terminal renderer, editxr #147; no F- contract governs repaint escapes
#[test]
fn renderer_frame_is_one_synchronized_update_without_clear_or_hide() {
    let mut source = Frame::blank(4, 2, AmbiguousWidth::Narrow);
    source
        .set_cell(CellPosition { row: 0, col: 0 }, Cell::source("A", 1))
        .expect("fixture cell is in bounds");
    source.set_cursor(Some(CellPosition { row: 1, col: 1 }));
    let mut output = Vec::new();

    render_frame(&mut output, &source).expect("memory render should succeed");

    let rendered = String::from_utf8(output).expect("Crossterm ANSI output is UTF-8");
    assert_eq!(
        rendered.matches("\u{1b}[2J").count(),
        0,
        "a frame must not clear the whole screen: {rendered:?}"
    );
    assert_eq!(
        rendered.matches("\u{1b}[?2026h").count(),
        1,
        "exactly one begin-synchronized-update marker: {rendered:?}"
    );
    assert_eq!(
        rendered.matches("\u{1b}[?2026l").count(),
        1,
        "exactly one end-synchronized-update marker: {rendered:?}"
    );
    assert!(
        rendered.starts_with("\u{1b}[?2026h") && rendered.ends_with("\u{1b}[?2026l"),
        "the whole frame sits inside the synchronized update: {rendered:?}"
    );
    assert_eq!(
        rendered.matches("\u{1b}[?25l").count(),
        0,
        "a frame that starts with the cursor hidden must not hide it again: {rendered:?}"
    );
    assert!(rendered.contains('A'));
}

// traceability: untraced - minimum terminal renderer has no feature contract
#[test]
fn renderer_emits_glyph_style_and_cursor_commands() {
    let mut source = Frame::blank(4, 2, AmbiguousWidth::Narrow);
    let styled = Cell {
        glyph: "X".to_owned(),
        fg: Color::Rgb(2, 4, 8),
        bg: Color::Indexed(9),
        modifiers: Modifiers {
            bold: true,
            underline: true,
            ..Modifiers::default()
        },
        ..Cell::source("X", 1)
    };
    source
        .set_cell(CellPosition { row: 0, col: 1 }, styled)
        .expect("fixture cell is in bounds");
    source.set_cursor(Some(CellPosition { row: 1, col: 2 }));
    let mut output = Vec::new();

    render_frame(&mut output, &source).expect("memory render should succeed");

    let rendered = String::from_utf8(output).expect("Crossterm ANSI output is UTF-8");
    assert!(rendered.contains('X'));
    assert!(rendered.contains("\u{1b}[38;2;2;4;8m"));
    assert!(rendered.contains("\u{1b}[48;5;9m"));
    assert!(rendered.contains("\u{1b}[1m"));
    assert!(rendered.contains("\u{1b}[4m"));
    assert!(rendered.contains("\u{1b}[2;3H"));
    assert!(rendered.ends_with("\u{1b}[2;3H\u{1b}[?25h\u{1b}[?2026l"));
}

// A frame no longer clears the screen (editxr #147), so this control now pins
// the replacement: whatever an earlier, larger frame left outside the new
// frame is erased, and only that.
// traceability: untraced - negative control for stale terminal-cell prevention without a full-screen clear
#[test]
fn renderer_erases_only_what_a_larger_frame_left_behind() {
    let mut large = Frame::blank(4, 2, AmbiguousWidth::Narrow);
    large
        .set_cell(CellPosition { row: 0, col: 3 }, Cell::source("Z", 1))
        .expect("fixture cell is in bounds");
    large
        .set_cell(CellPosition { row: 1, col: 0 }, Cell::source("Y", 1))
        .expect("fixture cell is in bounds");
    let small = Frame::blank(1, 1, AmbiguousWidth::Narrow);
    let mut output = Vec::new();

    render_frame_clipped(&mut output, &large, 4, 2, false).expect("first render should succeed");
    let second_frame_starts = output.len();
    render_frame_clipped(&mut output, &small, 4, 2, false).expect("second render should succeed");

    let second = String::from_utf8(output[second_frame_starts..].to_vec())
        .expect("Crossterm ANSI output is UTF-8");
    assert!(!second.contains("\u{1b}[2J"), "no full clear: {second:?}");
    assert!(
        second.contains("\u{1b}[1;2H\u{1b}[0m\u{1b}[0m\u{1b}[K"),
        "the rest of row 0, where Z was, is erased in default colours: {second:?}"
    );
    assert!(
        second.contains("\u{1b}[2;1H\u{1b}[J"),
        "the rows below the frame, where Y was, are erased: {second:?}"
    );
}

// The row erase is skipped when the frame fills the row: after a glyph in the
// last column the cursor still sits on that column, so `CSI K` would erase it.
// traceability: untraced - last-column glyph survival control for the in-place renderer, editxr #147
#[test]
fn renderer_does_not_erase_a_row_the_frame_fills() {
    let mut source = Frame::blank(3, 2, AmbiguousWidth::Narrow);
    source
        .set_cell(CellPosition { row: 0, col: 2 }, Cell::source("E", 1))
        .expect("fixture cell is in bounds");
    let mut output = Vec::new();

    render_frame_clipped(&mut output, &source, 3, 2, false).expect("memory render should succeed");

    let rendered = String::from_utf8(output).expect("Crossterm ANSI output is UTF-8");
    assert!(rendered.contains('E'));
    assert!(!rendered.contains("\u{1b}[K"), "no row erase: {rendered:?}");
    assert!(
        !rendered.contains("\u{1b}[J"),
        "no screen erase: {rendered:?}"
    );
}

// traceability: untraced - cursor visibility transition control for the terminal renderer, editxr #147
#[test]
fn renderer_changes_cursor_visibility_only_on_a_transition_or_for_the_paint() {
    let mut with_cursor = Frame::blank(3, 2, AmbiguousWidth::Narrow);
    with_cursor.set_cursor(Some(CellPosition { row: 1, col: 1 }));
    let without_cursor = Frame::blank(3, 2, AmbiguousWidth::Narrow);
    let show = "\u{1b}[?25h";
    let hide = "\u{1b}[?25l";

    let paint = |frame: &Frame, shown: bool| {
        let mut output = Vec::new();
        let now_shown = render_frame_clipped(&mut output, frame, 3, 2, shown)
            .expect("memory render should succeed");
        let rendered = String::from_utf8(output).expect("Crossterm ANSI output is UTF-8");
        (
            now_shown,
            rendered.matches(show).count(),
            rendered.matches(hide).count(),
        )
    };

    assert_eq!(paint(&with_cursor, false), (true, 1, 0), "hidden -> shown");
    assert_eq!(
        paint(&with_cursor, true),
        (true, 1, 1),
        "shown stays shown, hidden only for the paint"
    );
    assert_eq!(
        paint(&without_cursor, true),
        (false, 0, 1),
        "shown -> hidden"
    );
    assert_eq!(
        paint(&without_cursor, false),
        (false, 0, 0),
        "hidden stays hidden"
    );
}

// editxr #151 review F4: with the per-frame Hide gone, a terminal that ignores
// CSI ?2026 showed a visible cursor running through every MoveTo of a changed
// frame. A shown cursor is hidden for the paint, inside the update.
// traceability: untraced - cursor streak control for terminals without synchronized output, editxr #151 review F4
#[test]
fn renderer_hides_a_shown_cursor_for_the_paint_inside_the_update() {
    let mut source = Frame::blank(3, 2, AmbiguousWidth::Narrow);
    source.set_cursor(Some(CellPosition { row: 1, col: 1 }));
    let mut output = Vec::new();

    let shown = render_frame_clipped(&mut output, &source, 3, 2, true)
        .expect("memory render should succeed");

    let rendered = String::from_utf8(output).expect("Crossterm ANSI output is UTF-8");
    assert!(shown, "the frame places the cursor, so it ends shown");
    assert!(
        rendered.starts_with("\u{1b}[?2026h\u{1b}[?25l"),
        "hidden first, inside the update: {rendered:?}"
    );
    assert!(
        rendered.ends_with("\u{1b}[2;2H\u{1b}[?25h\u{1b}[?2026l"),
        "shown again last, inside the update: {rendered:?}"
    );
}

/// A `columns` x 1 frame holding `text` one char per width-1 cell, the way
/// `EditorApp::render_frame` lays out a document line.
fn one_row(text: &str, columns: u16) -> Frame {
    let mut frame = Frame::blank(columns, 1, AmbiguousWidth::Narrow);
    for (col, ch) in (0u16..).zip(text.chars()) {
        frame
            .set_cell(
                CellPosition { row: 0, col },
                Cell::source(&ch.to_string(), 1),
            )
            .expect("fixture cell is in bounds");
    }
    frame
}

// editxr #151 review F1: with no clear before a frame, a glyph that moves the
// cursor without writing its cell (a TAB here) left the previous frame's
// character on screen: "x" typed before "\tfoo" showed "xffoo". The old
// per-frame Clear(All) used to blank it.
// traceability: untraced - stale-glyph control for the in-place renderer, editxr #151 review F1
#[test]
fn renderer_paints_a_tab_cell_as_a_blank_over_the_previous_frame() {
    let mut output = Vec::new();
    render_frame_clipped(&mut output, &one_row("hello", 8), 8, 1, false)
        .expect("first render should succeed");
    let second_frame_starts = output.len();
    render_frame_clipped(&mut output, &one_row("\tfoo", 8), 8, 1, false)
        .expect("second render should succeed");

    let second = &output[second_frame_starts..];
    assert!(
        !second.contains(&0x09),
        "a TAB byte moves the cursor without writing its cell: {:?}",
        String::from_utf8_lossy(second)
    );
    let second = String::from_utf8(second.to_vec()).expect("Crossterm ANSI output is UTF-8");
    assert!(
        second.contains("\u{1b}[1;1H\u{1b}[0m\u{1b}[0m\u{1b}[39m\u{1b}[49m \u{1b}[1;2H"),
        "cell (0,0), where 'h' was, is painted as a blank: {second:?}"
    );
}

// CR, VT, FF and ESC move the cursor or start a command without writing their
// cell, and a lone combining mark attaches to the cell before it. Each is
// painted as a blank; a combining mark after its base in one cell is a real
// grapheme and is printed as it is.
// traceability: untraced - control-byte and lone-combining-mark control for the in-place renderer, editxr #151 review F1
#[test]
fn renderer_paints_control_and_lone_combining_glyphs_as_blanks() {
    let glyphs = ["\r", "\u{b}", "\u{c}", "\u{1b}", "\u{301}", "e\u{301}"];
    let mut source = Frame::blank(6, 1, AmbiguousWidth::Narrow);
    for (col, glyph) in (0u16..).zip(glyphs) {
        source
            .set_cell(CellPosition { row: 0, col }, Cell::source(glyph, 1))
            .expect("fixture cell is in bounds");
    }
    let mut output = Vec::new();

    render_frame_clipped(&mut output, &source, 6, 1, false).expect("memory render should succeed");

    let rendered = String::from_utf8(output).expect("Crossterm ANSI output is UTF-8");
    for col in 1..=5 {
        let blank = format!(
            "\u{1b}[1;{col}H\u{1b}[0m\u{1b}[0m\u{1b}[39m\u{1b}[49m \u{1b}[1;{}H",
            col + 1
        );
        assert!(
            rendered.contains(&blank),
            "cell {} is painted as a blank: {rendered:?}",
            col - 1
        );
    }
    assert!(
        !rendered.contains(['\r', '\u{b}', '\u{c}']),
        "no cursor-moving control byte reaches the terminal: {rendered:?}"
    );
    assert!(
        rendered.contains("e\u{301}"),
        "a combining mark after its base is printed: {rendered:?}"
    );
}

// traceability: untraced - viewport clipping control for the terminal edge
#[test]
fn renderer_does_not_emit_cells_beyond_the_viewport() {
    let mut source = Frame::blank(4, 3, AmbiguousWidth::Narrow);
    for (row, col, glyph) in [(1, 1, "λ"), (1, 3, "Ω"), (2, 1, "Ж")] {
        source
            .set_cell(CellPosition { row, col }, Cell::source(glyph, 1))
            .expect("fixture cell is in frame bounds");
    }
    let mut output = Vec::new();

    render_frame_clipped(&mut output, &source, 3, 2, false).expect("memory render should succeed");

    let rendered = String::from_utf8(output).expect("Crossterm ANSI output is UTF-8");
    assert!(rendered.contains('λ'));
    assert!(!rendered.contains('Ω'));
    assert!(!rendered.contains('Ж'));
}

// traceability: untraced - off-viewport cursor safety control
#[test]
fn renderer_keeps_the_cursor_hidden_outside_the_viewport() {
    let mut source = Frame::blank(4, 3, AmbiguousWidth::Narrow);
    source.set_cursor(Some(CellPosition { row: 1, col: 3 }));

    for shown_before in [false, true] {
        let mut output = Vec::new();
        let shown = render_frame_clipped(&mut output, &source, 3, 2, shown_before)
            .expect("memory render should succeed");

        let rendered = String::from_utf8(output).expect("Crossterm ANSI output is UTF-8");
        assert!(!shown, "a cursor outside the viewport is never shown");
        assert!(!rendered.contains("\u{1b}[?25h"), "{rendered:?}");
        assert_eq!(
            rendered.matches("\u{1b}[?25l").count(),
            usize::from(shown_before),
            "hidden once if the previous frame showed it, else left hidden: {rendered:?}"
        );
    }
}

/// A terminal whose output fails once: the write that would take it past
/// `budget` bytes errors, and every write after that is accepted.
struct FailsOnce {
    written: Vec<u8>,
    budget: usize,
    failed: bool,
}

impl io::Write for FailsOnce {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if !self.failed && self.written.len() + buf.len() > self.budget {
            self.failed = true;
            return Err(io::Error::other("injected write failure"));
        }
        self.written.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// editxr #151 review F5: a write error between a frame's CSI ?2026h and its
// CSI ?2026l returned with the update still open, and nothing closed it. The
// close belongs to the failed paint, not to every restore: a clean exit must
// leave exactly one ?2026l per ?2026h (check_idle_redraw.py balance rule).
// traceability: untraced - synchronized-update close control for a failed paint, editxr #151 review F5
#[test]
fn a_paint_that_fails_part_way_closes_its_synchronized_update() {
    let mut terminal = FailsOnce {
        written: Vec::new(),
        budget: 40,
        failed: false,
    };

    let error = paint_frame(&mut terminal, &one_row("hello", 8), 8, 1, false)
        .expect_err("the injected write failure is returned");

    assert_eq!(error.to_string(), "injected write failure");
    let written = String::from_utf8(terminal.written).expect("Crossterm ANSI output is UTF-8");
    assert!(
        written.starts_with("\u{1b}[?2026h"),
        "the frame opened its update before failing: {written:?}"
    );
    assert!(
        written.ends_with("\u{1b}[?2026l"),
        "and the failed paint closed it: {written:?}"
    );
}

/// Paints `text` one char per width-1 cell (the app's layout) and asserts that
/// every char in `marks` is painted as a blank in its own cell and never
/// printed raw, while every other char is printed. A mark a terminal draws at
/// width 0 attaches to the cell before it, so its own cell would keep the
/// previous frame's glyph (review of #151, R1).
fn assert_marks_paint_as_blanks(text: &str, marks: &[char]) {
    let columns = u16::try_from(text.chars().count()).expect("fixture fits one row");
    let mut output = Vec::new();
    render_frame_clipped(&mut output, &one_row(text, columns), columns, 1, false)
        .expect("memory render should succeed");
    let rendered = String::from_utf8(output).expect("Crossterm ANSI output is UTF-8");
    for (col, ch) in (1u16..).zip(text.chars()) {
        if marks.contains(&ch) {
            let blank = format!("\u{1b}[1;{col}H\u{1b}[0m\u{1b}[0m\u{1b}[39m\u{1b}[49m ");
            assert!(
                rendered.contains(&blank),
                "U+{:04X} in column {col} is painted as a blank: {rendered:?}",
                u32::from(ch)
            );
            assert!(
                !rendered.contains(ch),
                "U+{:04X} is never printed raw: {rendered:?}",
                u32::from(ch)
            );
        } else {
            assert!(rendered.contains(ch), "{ch:?} is printed: {rendered:?}");
        }
    }
}

// traceability: untraced - zero-width mark control for the in-place renderer (Thai), review of #151 R1
#[test]
fn thai_vowel_and_tone_marks_paint_as_blanks() {
    // THO THAHAN, SARA II (Mn), MAI EK (Mn), then a letter.
    assert_marks_paint_as_blanks("\u{e17}\u{e35}\u{e48}a", &['\u{e35}', '\u{e48}']);
}

// traceability: untraced - zero-width mark control for the in-place renderer (Devanagari), review of #151 R1
#[test]
fn devanagari_virama_and_vowel_signs_paint_as_blanks() {
    // "namaste": NA MA SA, VIRAMA (Mn), TA, VOWEL SIGN E (Mn).
    assert_marks_paint_as_blanks(
        "\u{928}\u{92e}\u{938}\u{94d}\u{924}\u{947}",
        &['\u{94d}', '\u{947}'],
    );
}

// traceability: untraced - zero-width mark control for the in-place renderer (Hebrew), review of #151 R1
#[test]
fn hebrew_points_paint_as_blanks() {
    // "shalom" pointed: SHIN, QAMATS, SHIN DOT, LAMED, VAV, HOLAM, FINAL MEM.
    assert_marks_paint_as_blanks(
        "\u{5e9}\u{5b8}\u{5c1}\u{5dc}\u{5d5}\u{5b9}\u{5dd}",
        &['\u{5b8}', '\u{5c1}', '\u{5b9}'],
    );
}

// traceability: untraced - zero-width mark control for the in-place renderer (Arabic), review of #151 R1
#[test]
fn arabic_harakat_paint_as_blanks() {
    // BEH, FATHA (Mn), TEH, KASRA (Mn).
    assert_marks_paint_as_blanks("\u{628}\u{64e}\u{62a}\u{650}", &['\u{64e}', '\u{650}']);
}

// traceability: untraced - zero-width mark control for the in-place renderer (decomposed kana), review of #151 R1
#[test]
fn decomposed_kana_voicing_marks_paint_as_blanks() {
    // KA + combining voiced mark (NFD "ga"), HA + combining semi-voiced mark (NFD "pa").
    assert_marks_paint_as_blanks(
        "\u{304b}\u{3099}\u{306f}\u{309a}",
        &['\u{3099}', '\u{309a}'],
    );
}

// traceability: untraced - zero-width jamo control for the in-place renderer (Hangul), review of #151 R1
#[test]
fn conjoining_hangul_vowels_and_finals_paint_as_blanks() {
    // NFD "han": leading HIEUH, medial A, final NIEUN; then an Extended-B medial.
    assert_marks_paint_as_blanks(
        "\u{1112}\u{1161}\u{11ab}\u{d7b0}",
        &['\u{1161}', '\u{11ab}', '\u{d7b0}'],
    );
}

// traceability: untraced - enclosing-mark and format-character control for the in-place renderer, review of #151 R1
#[test]
fn enclosing_marks_and_format_characters_paint_as_blanks() {
    // COMBINING ENCLOSING KEYCAP and CYRILLIC HUNDRED THOUSANDS SIGN (Me),
    // SOFT HYPHEN and TAG LATIN CAPITAL LETTER A (Cf).
    assert_marks_paint_as_blanks(
        "1\u{20e3}a\u{488}b\u{ad}c\u{e0041}",
        &['\u{20e3}', '\u{488}', '\u{ad}', '\u{e0041}'],
    );
}

// Negative control: a spacing mark (Mc) and a base letter take their own
// cell in a terminal, so blanking them would lose text, not fix a ghost.
// traceability: untraced - spacing-mark negative control for the zero-width rule, review of #151 R1
#[test]
fn spacing_marks_and_base_letters_are_printed() {
    // KA + VOWEL SIGN AA (Mc), KO KAI + SARA AM (Lo).
    assert_marks_paint_as_blanks("\u{915}\u{93e}\u{e01}\u{e33}", &[]);
}

// The renderer binary-searches the generated table, which is only correct
// if its ranges are well-formed, sorted and disjoint.
// traceability: untraced - generated zero-width table well-formedness control, review of #151 R1
#[test]
fn the_zero_width_table_is_sorted_and_disjoint() {
    let table = super::zero_width_table::ZERO_WIDTH;
    assert_ne!(
        table,
        [] as [(char, char); 0],
        "the generated table is not empty"
    );
    for &(first, last) in table {
        assert!(first <= last, "range {first:?}..={last:?} is well-formed");
    }
    for pair in table.windows(2) {
        assert!(
            pair[0].1 < pair[1].0,
            "ranges are sorted and disjoint: {:?} then {:?}",
            pair[0],
            pair[1]
        );
    }
}

// traceability: untraced - input polling timeout contract control
#[test]
fn poll_input_with_zero_timeout_does_not_block() {
    let result = super::poll_input(std::time::Duration::from_millis(0));
    assert!(result.is_ok() || result.is_err());
}

// --- EX-PER-CELL-DIFF: the per-cell diff ----------------------------------

/// A frame of single-width cells from rows of text, with an optional cursor.
fn pcd_frame(rows: &[&str], width: u16, cursor: Option<(u16, u16)>) -> Frame {
    #[allow(clippy::cast_possible_truncation)]
    let mut frame = Frame::blank(width, rows.len() as u16, AmbiguousWidth::Narrow);
    for (r, line) in rows.iter().enumerate() {
        for (c, ch) in line.chars().enumerate() {
            if c >= usize::from(width) {
                break;
            }
            #[allow(clippy::cast_possible_truncation)]
            let position = CellPosition {
                row: r as u16,
                col: c as u16,
            };
            let _ = frame.set_cell(position, Cell::source(&ch.to_string(), 1));
        }
    }
    if let Some((row, col)) = cursor {
        frame.set_cursor(Some(CellPosition { row, col }));
    }
    frame
}

/// The bytes a painter emits for one frame.
fn pcd_paint(painter: &mut super::render::FramePainter, frame: &Frame, w: u16, h: u16) -> Vec<u8> {
    let mut out = Vec::new();
    painter
        .paint(&mut out, frame, w, h)
        .expect("memory paint should succeed");
    out
}

/// What sits between `CSI ? 2026 h` and `CSI ? 2026 l`.
///
/// Asserts there is exactly one pair, because "zero bytes between the markers"
/// would also be true of output with no markers at all.
fn pcd_between_sync_markers(bytes: &[u8]) -> Vec<u8> {
    let text = String::from_utf8(bytes.to_vec()).expect("terminal output is UTF-8");
    let open = "\u{1b}[?2026h";
    let close = "\u{1b}[?2026l";
    assert_eq!(
        text.matches(open).count(),
        1,
        "exactly one sync open: {text:?}"
    );
    assert_eq!(
        text.matches(close).count(),
        1,
        "exactly one sync close: {text:?}"
    );
    let start = text.find(open).expect("open") + open.len();
    let end = text.rfind(close).expect("close");
    assert!(start <= end, "the sync pair is inverted: {text:?}");
    text.as_bytes()[start..end].to_vec()
}

/// (a) A frame identical to the one before it writes nothing at all.
/// traceability: untraced - terminal emission diff for EX-PER-CELL-DIFF; no F- contract governs byte-level emission
#[test]
fn an_unchanged_frame_emits_zero_bytes_between_the_sync_markers() {
    let rows = ["hello world", "second row ", "third row  "];
    let frame = pcd_frame(&rows, 11, None);
    let mut painter = super::render::FramePainter::new();

    let first = pcd_paint(&mut painter, &frame, 11, 3);
    assert!(
        pcd_between_sync_markers(&first).len() > 100,
        "the first frame is a full paint"
    );

    let second = pcd_paint(&mut painter, &frame, 11, 3);
    assert_eq!(
        pcd_between_sync_markers(&second),
        Vec::<u8>::new(),
        "an unchanged frame must write nothing: {:?}",
        String::from_utf8_lossy(&second)
    );
}

/// (b) One changed cell is one cursor move, one style prefix and one glyph.
/// traceability: untraced - terminal emission diff for EX-PER-CELL-DIFF; no F- contract governs byte-level emission
#[test]
fn a_one_cell_change_emits_one_move_and_that_cell() {
    let before = pcd_frame(&["abc", "def"], 3, None);
    let after = pcd_frame(&["abc", "dXf"], 3, None);
    let mut painter = super::render::FramePainter::new();
    let _ = pcd_paint(&mut painter, &before, 3, 2);

    let bytes = pcd_paint(&mut painter, &after, 3, 2);
    let body = String::from_utf8(pcd_between_sync_markers(&bytes)).expect("utf-8");

    // Byte for byte, and each byte accounted for:
    //   ESC[2;2H  MoveTo(col 1, row 1), one-based
    //   ESC[0m    SetAttribute(Reset)      the full paint's per-cell prefix,
    //   ESC[0m    ResetColor               emitted here only because the style
    //   ESC[39m   SetForegroundColor       differs from the frame's start state
    //   ESC[49m   SetBackgroundColor
    //   X         the glyph
    // `SetAttributes(Attributes::default())` writes nothing at all, which is
    // why this is five sequences and not the six the full paint queues.
    assert_eq!(
        body, "\u{1b}[2;2H\u{1b}[0m\u{1b}[0m\u{1b}[39m\u{1b}[49mX",
        "one cursor move, one style prefix, one glyph -- and nothing else"
    );
    // And the point of the whole PR, measured rather than asserted as a
    // constant: this is a fraction of what the same frame costs to repaint.
    let mut full = Vec::new();
    render_frame_clipped(&mut full, &after, 3, 2, false).expect("full paint");
    let full_body = pcd_between_sync_markers(&full).len();
    assert!(
        body.len() * 4 < full_body,
        "the diff is {} bytes against {full_body} for a full paint of a frame \
         of six cells; at 200x60 the same ratio is what takes a keystroke off \
         the frame budget",
        body.len()
    );
}

/// (b2) A cell whose TEXT is unchanged but whose STYLE changed is emitted.
///
/// This is the test the mutation is aimed at: drop the style from the
/// comparison and this is the only thing that notices.
/// traceability: untraced - terminal emission diff for EX-PER-CELL-DIFF; no F- contract governs byte-level emission
#[test]
fn a_style_only_change_is_emitted() {
    let plain = pcd_frame(&["ab"], 2, None);
    let mut bold = pcd_frame(&["ab"], 2, None);
    let mut cell = Cell::source("b", 1);
    cell.modifiers = Modifiers {
        bold: true,
        ..Modifiers::default()
    };
    let _ = bold.set_cell(CellPosition { row: 0, col: 1 }, cell);

    let mut painter = super::render::FramePainter::new();
    let _ = pcd_paint(&mut painter, &plain, 2, 1);
    let bytes = pcd_paint(&mut painter, &bold, 2, 1);
    let body = String::from_utf8(pcd_between_sync_markers(&bytes)).expect("utf-8");

    assert_ne!(body, "", "a style-only change must still be written");
    assert!(
        body.contains("\u{1b}[1m") || body.contains(";1m"),
        "the bold attribute is in the emission: {body:?}"
    );
    assert!(body.ends_with('b'), "the glyph is rewritten too: {body:?}");
}

/// (c) A resize repaints everything, because the painter cannot know what a
/// terminal did with its old contents.
/// traceability: untraced - terminal emission diff for EX-PER-CELL-DIFF; no F- contract governs byte-level emission
#[test]
fn a_resize_emits_the_full_frame() {
    let frame = pcd_frame(&["abc", "def"], 3, None);
    let mut painter = super::render::FramePainter::new();
    let first = pcd_paint(&mut painter, &frame, 3, 2);
    let unchanged = pcd_paint(&mut painter, &frame, 3, 2);
    assert_eq!(pcd_between_sync_markers(&unchanged).len(), 0);

    let resized = pcd_paint(&mut painter, &frame, 4, 2);
    let mut expected = Vec::new();
    render_frame_clipped(&mut expected, &frame, 4, 2, false).expect("full paint");
    assert_eq!(
        resized, expected,
        "a resize must emit exactly what a full paint emits"
    );
    assert_ne!(pcd_between_sync_markers(&first), [] as [u8; 0]);
}

/// (e) The first frame through the painter is byte-identical to a full paint,
/// which is what keeps every golden unchanged.
/// traceability: untraced - terminal emission diff for EX-PER-CELL-DIFF; no F- contract governs byte-level emission
#[test]
fn the_first_frame_is_byte_identical_to_a_full_paint() {
    let frame = pcd_frame(&["hello", "world"], 5, Some((1, 2)));
    let mut painter = super::render::FramePainter::new();
    let emitted = pcd_paint(&mut painter, &frame, 5, 2);

    let mut expected = Vec::new();
    render_frame_clipped(&mut expected, &frame, 5, 2, false).expect("full paint");
    assert_eq!(emitted, expected);
}

/// (d) A wide glyph owns two columns: changing it repaints both, and losing it
/// exposes the column it was covering.
/// traceability: untraced - terminal emission diff for EX-PER-CELL-DIFF; no F- contract governs byte-level emission
#[test]
fn a_width_two_change_repaints_the_column_it_covered() {
    let mut wide = Frame::blank(4, 1, AmbiguousWidth::Narrow);
    let _ = wide.set_cell(CellPosition { row: 0, col: 0 }, Cell::source("\u{6f22}", 2));
    let _ = wide.set_cell(CellPosition { row: 0, col: 1 }, Cell::source("", 0));
    let _ = wide.set_cell(CellPosition { row: 0, col: 2 }, Cell::source("x", 1));
    let _ = wide.set_cell(CellPosition { row: 0, col: 3 }, Cell::source("y", 1));

    let mut narrow = Frame::blank(4, 1, AmbiguousWidth::Narrow);
    let _ = narrow.set_cell(CellPosition { row: 0, col: 0 }, Cell::source("a", 1));
    let _ = narrow.set_cell(CellPosition { row: 0, col: 1 }, Cell::source("b", 1));
    let _ = narrow.set_cell(CellPosition { row: 0, col: 2 }, Cell::source("x", 1));
    let _ = narrow.set_cell(CellPosition { row: 0, col: 3 }, Cell::source("y", 1));

    let mut painter = super::render::FramePainter::new();
    let _ = pcd_paint(&mut painter, &wide, 4, 1);
    let bytes = pcd_paint(&mut painter, &narrow, 4, 1);
    let body = String::from_utf8(pcd_between_sync_markers(&bytes)).expect("utf-8");

    assert!(
        body.contains('a'),
        "the column the wide glyph owned is repainted: {body:?}"
    );
    assert!(
        body.contains('b'),
        "the column it COVERED is repainted -- nothing else would have written \
         there, so a diff that trusted cell equality would leave the right half \
         of the wide glyph on screen: {body:?}"
    );
    assert!(
        !body.contains('x') && !body.contains('y'),
        "the cells past it are untouched: {body:?}"
    );
}

// --- the sweep, with an apply-diff oracle ---------------------------------

/// A model terminal: the text grid and the cursor, and nothing else.
struct PcdScreen {
    cells: Vec<char>,
    cols: usize,
    row: usize,
    col: usize,
}

impl PcdScreen {
    fn new(cols: usize, rows: usize) -> Self {
        Self {
            cells: vec![' '; cols * rows],
            cols,
            row: 0,
            col: 0,
        }
    }

    /// Apply one emission. SGR and the synchronized-update markers are parsed
    /// and ignored; `H` moves, printable text writes.
    fn apply(&mut self, bytes: &[u8]) {
        let text = String::from_utf8(bytes.to_vec()).expect("utf-8");
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch != '\u{1b}' {
                if self.row * self.cols + self.col < self.cells.len() {
                    self.cells[self.row * self.cols + self.col] = ch;
                }
                self.col += 1;
                continue;
            }
            if chars.peek() != Some(&'[') {
                continue;
            }
            chars.next();
            let mut params = String::new();
            let mut final_byte = ' ';
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    final_byte = c;
                    break;
                }
                params.push(c);
            }
            match final_byte {
                'H' => {
                    let mut parts = params.split(';');
                    let row: usize = parts.next().unwrap_or("1").parse().unwrap_or(1);
                    let col: usize = parts.next().unwrap_or("1").parse().unwrap_or(1);
                    self.row = row.saturating_sub(1);
                    self.col = col.saturating_sub(1);
                }
                // `CSI K` erases from the cursor to the end of its row, and
                // `CSI J` from the cursor to the end of the screen. The full
                // paint blanks what the frame does not cover with exactly
                // these, so an oracle that ignores them cannot score a full
                // paint at all -- which is what the diff-disabled run found.
                'K' => {
                    let start = self.row * self.cols + self.col;
                    let end = (self.row + 1) * self.cols;
                    for cell in self.cells.iter_mut().take(end).skip(start) {
                        *cell = ' ';
                    }
                }
                'J' => {
                    let start = self.row * self.cols + self.col;
                    for cell in self.cells.iter_mut().skip(start) {
                        *cell = ' ';
                    }
                }
                _ => {}
            }
        }
    }

    fn grid(&self) -> Vec<char> {
        self.cells.clone()
    }
}

fn pcd_rand(state: &mut u32) -> u32 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *state = x;
    x
}

/// The sweep: random frames, and the diff applied to the previous screen must
/// reproduce the new screen exactly.
///
/// This is the test that catches a cell the diff decided not to write. The
/// named tests above each pin one rule; this one asks whether the rules are
/// complete, over 200 frames of changes the rules were not written for.
/// traceability: untraced - terminal emission diff for EX-PER-CELL-DIFF; no F- contract governs byte-level emission
#[test]
fn the_diffed_emission_reproduces_every_frame() {
    let (cols, rows) = (24usize, 8usize);
    // Single-width on purpose. Width-2 glyphs here would need the oracle to
    // advance by a glyph's DISPLAY WIDTH, i.e. to carry a width model -- and an
    // oracle that reimplements the renderer's width decisions agrees with the
    // renderer's width bugs. Width-2 is covered by three named tests where the
    // expectation is written out by hand (REVIEW-208 note 1; deviation stated
    // in the PR body).
    let alphabet: Vec<char> = "abcdefgh .#*".chars().collect();
    let mut seed: u32 = 0x5EED_D1FF;

    let mut painter = super::render::FramePainter::new();
    let mut screen = PcdScreen::new(cols, rows);
    let mut previous: Vec<String> = vec![" ".repeat(cols); rows];
    let mut frames = 0usize;
    let mut changed_cells = 0usize;
    let mut shrunk_frames = 0usize;

    for frame_index in 0..200 {
        // Mutate a random handful of cells, so most of the screen is unchanged
        // and the diff has something to be right or wrong about.
        let edits = 1 + (pcd_rand(&mut seed) as usize) % 6;
        for _ in 0..edits {
            let r = (pcd_rand(&mut seed) as usize) % rows;
            let c = (pcd_rand(&mut seed) as usize) % cols;
            let ch = alphabet[(pcd_rand(&mut seed) as usize) % alphabet.len()];
            let mut line: Vec<char> = previous[r].chars().collect();
            if line[c] != ch {
                changed_cells += 1;
            }
            line[c] = ch;
            previous[r] = line.into_iter().collect();
        }

        // The frame's own size varies at or below the viewport (REVIEW-208's
        // finding): the viewport stays 24x8 while the frame shrinks and grows,
        // which is exactly the case the first version of this sweep could not
        // have caught, because it painted 24x8 frames into a 24x8 viewport
        // every single time.
        let frame_cols = cols - (pcd_rand(&mut seed) as usize) % 5;
        let frame_rows = rows - (pcd_rand(&mut seed) as usize) % 3;
        if frame_cols < cols || frame_rows < rows {
            shrunk_frames += 1;
        }
        let truncated: Vec<String> = previous
            .iter()
            .take(frame_rows)
            .map(|line| line.chars().take(frame_cols).collect())
            .collect();
        let refs: Vec<&str> = truncated.iter().map(String::as_str).collect();
        #[allow(clippy::cast_possible_truncation)]
        let frame = pcd_frame(&refs, frame_cols as u16, None);
        #[allow(clippy::cast_possible_truncation)]
        let bytes = pcd_paint(&mut painter, &frame, cols as u16, rows as u16);
        screen.apply(&bytes);
        frames += 1;

        // Viewport-sized: what the frame covers, then blanks.
        let rows_now = &previous;
        let want: Vec<char> = (0..rows)
            .flat_map(|r| {
                (0..cols).map(move |c| {
                    if r < frame_rows && c < frame_cols {
                        rows_now[r].chars().nth(c).unwrap_or(' ')
                    } else {
                        ' '
                    }
                })
            })
            .collect();
        assert_eq!(
            screen.grid(),
            want,
            "frame {frame_index}: the diff did not reproduce the frame\n             got  {:?}\nwant {:?}",
            screen.grid().iter().collect::<String>(),
            want.iter().collect::<String>()
        );
    }

    assert_eq!(frames, 200, "the sweep must actually paint 200 frames");
    assert!(
        shrunk_frames >= 100,
        "only {shrunk_frames} of 200 frames were smaller than the viewport, \
         which is too few for this sweep to have tested the shrink case"
    );
    assert!(
        changed_cells >= 200,
        "only {changed_cells} cells actually changed across the sweep, which is \
         too few for the oracle to have been asked anything"
    );
}

/// median, p95 (nearest rank), min, max of a duration sample.
fn pcd_stats(samples: &mut [std::time::Duration]) -> String {
    samples.sort_unstable();
    let n = samples.len();
    // Nearest rank, in integers: ceil(19n/20) == (19n + 19) / 20.
    let rank = (19 * n).div_ceil(20);
    let p95 = samples[rank.saturating_sub(1).min(n - 1)];
    format!(
        "median {:?}  p95 {:?}  min {:?}  max {:?}  (n={n})",
        samples[n / 2],
        p95,
        samples[0],
        samples[n - 1]
    )
}

/// The cost of emitting one keystroke's worth of change at 200x60, full paint
/// against diff, on the same frames in the same run.
///
/// EX-PER-CELL-DIFF. Run with:
///   cargo test --release -p editxr-terminal --lib -- --ignored --nocapture
/// traceability: untraced - timing measurement, no F- contract (EX-PER-CELL-DIFF)
#[test]
#[ignore = "timing measurement; run --release -- --ignored --nocapture"]
fn pcd_emission_cost_200x60_full_paint_against_diff() {
    let (cols, rows) = (200u16, 60u16);
    let mut lines: Vec<String> = (0..usize::from(rows))
        .map(|i| {
            let body = format!("line {i} of a two hundred column fixture row, text text text ");
            body.repeat(4)[..usize::from(cols)].to_owned()
        })
        .collect();

    let n = 40;
    let mut full_times = Vec::with_capacity(n);
    let mut diff_times = Vec::with_capacity(n);
    let mut full_bytes = Vec::with_capacity(n);
    let mut diff_bytes = Vec::with_capacity(n);

    let mut painter = super::render::FramePainter::new();
    {
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let warm = pcd_frame(&refs, cols, None);
        let _ = pcd_paint(&mut painter, &warm, cols, rows);
    }

    for i in 0..n {
        // One cell changes, exactly as one keystroke changes one cell.
        let row = i % usize::from(rows);
        let mut chars: Vec<char> = lines[row].chars().collect();
        chars[i % usize::from(cols)] = if i % 2 == 0 { 'X' } else { 'Y' };
        lines[row] = chars.into_iter().collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let frame = pcd_frame(&refs, cols, None);

        // The OLD path, on this exact frame.
        let mut full = Vec::new();
        let started = std::time::Instant::now();
        render_frame_clipped(&mut full, &frame, cols, rows, false).expect("full paint");
        full_times.push(started.elapsed());
        full_bytes.push(full.len());

        // The NEW path, on the same frame.
        let mut diff = Vec::new();
        let started = std::time::Instant::now();
        painter
            .paint(&mut diff, &frame, cols, rows)
            .expect("diff paint");
        diff_times.push(started.elapsed());
        diff_bytes.push(diff.len());
    }

    full_bytes.sort_unstable();
    diff_bytes.sort_unstable();
    println!("PCD-AFTER full paint  {}", pcd_stats(&mut full_times));
    println!("PCD-AFTER diff        {}", pcd_stats(&mut diff_times));
    println!(
        "PCD-AFTER bytes: full median {}  diff median {}  diff max {}",
        full_bytes[full_bytes.len() / 2],
        diff_bytes[diff_bytes.len() / 2],
        diff_bytes[diff_bytes.len() - 1]
    );
}

/// ROUND 2 RED for EX-PER-CELL-DIFF (REVIEW-208's finding).
///
/// The viewport stays 6x2 while the frame's own size drops from 6x2 to 2x1.
/// Everything the first frame painted outside the second frame's extent must
/// be blanked, exactly as a full paint would blank it.
/// traceability: untraced - terminal emission diff for EX-PER-CELL-DIFF; no F- contract governs byte-level emission
#[test]
fn a_frame_that_shrinks_inside_a_fixed_viewport_blanks_what_it_no_longer_covers() {
    let wide = pcd_frame(&["abcdef", "ghijkl"], 6, None);
    let narrow = pcd_frame(&["ab"], 2, None);

    let mut painter = super::render::FramePainter::new();
    let mut screen = PcdScreen::new(6, 2);

    screen.apply(&pcd_paint(&mut painter, &wide, 6, 2));
    assert_eq!(
        screen.grid().iter().collect::<String>(),
        "abcdefghijkl",
        "the first frame fills the viewport"
    );

    screen.apply(&pcd_paint(&mut painter, &narrow, 6, 2));
    assert_eq!(
        screen.grid().iter().collect::<String>(),
        "ab          ",
        "the shrunk frame must leave the viewport showing only what it covers"
    );
}

/// REVIEW-208 note 1: a wide glyph APPEARING through the diff path.
///
/// `a_width_two_change_repaints_the_column_it_covered` covers wide -> narrow,
/// the exposure direction. This is the other one: a width-2 glyph arriving
/// must claim the column after it, and that column must not also be written on
/// its own -- the glyph already covers it.
/// traceability: untraced - terminal emission diff for EX-PER-CELL-DIFF; no F- contract governs byte-level emission
#[test]
fn a_narrow_to_wide_change_claims_the_column_it_covers() {
    let mut narrow = Frame::blank(4, 1, AmbiguousWidth::Narrow);
    for (col, ch) in [(0, "a"), (1, "b"), (2, "x"), (3, "y")] {
        let _ = narrow.set_cell(CellPosition { row: 0, col }, Cell::source(ch, 1));
    }
    let mut wide = Frame::blank(4, 1, AmbiguousWidth::Narrow);
    let _ = wide.set_cell(CellPosition { row: 0, col: 0 }, Cell::source("\u{6f22}", 2));
    let _ = wide.set_cell(CellPosition { row: 0, col: 1 }, Cell::source("", 0));
    let _ = wide.set_cell(CellPosition { row: 0, col: 2 }, Cell::source("x", 1));
    let _ = wide.set_cell(CellPosition { row: 0, col: 3 }, Cell::source("y", 1));

    let mut painter = super::render::FramePainter::new();
    let _ = pcd_paint(&mut painter, &narrow, 4, 1);
    let body = String::from_utf8(pcd_between_sync_markers(&pcd_paint(
        &mut painter,
        &wide,
        4,
        1,
    )))
    .expect("utf-8");

    assert!(
        body.contains('\u{6f22}'),
        "the wide glyph is written: {body:?}"
    );
    assert_eq!(
        body.matches("\u{1b}[1;").count(),
        1,
        "one cursor move: the covered column is not addressed separately: {body:?}"
    );
    assert!(
        !body.contains('x') && !body.contains('y'),
        "and the cells past it are untouched: {body:?}"
    );
}

/// REVIEW-208 note 2: a resize down and back up.
/// traceability: untraced - terminal emission diff for EX-PER-CELL-DIFF; no F- contract governs byte-level emission
#[test]
fn a_resize_round_trip_paints_fully_in_both_directions() {
    let frame = pcd_frame(&["abcdef", "ghijkl"], 6, None);
    let mut painter = super::render::FramePainter::new();
    let _ = pcd_paint(&mut painter, &frame, 6, 2);

    let down = pcd_paint(&mut painter, &frame, 4, 2);
    let mut want_down = Vec::new();
    render_frame_clipped(&mut want_down, &frame, 4, 2, false).expect("full paint");
    assert_eq!(down, want_down, "shrinking the viewport is a full paint");

    let up = pcd_paint(&mut painter, &frame, 6, 2);
    let mut want_up = Vec::new();
    render_frame_clipped(&mut want_up, &frame, 6, 2, false).expect("full paint");
    assert_eq!(up, want_up, "and so is growing it back");
}

/// REVIEW-208 note 3: a frame whose only change is the cursor.
///
/// The cursor move is emitted and no `Hide` precedes it. That asymmetry with
/// the dirty path is deliberate: with no cell being repainted there is nothing
/// for a visible cursor to run through, so hiding it one command before
/// showing it again would be a flicker with no cause.
/// traceability: untraced - terminal emission diff for EX-PER-CELL-DIFF; no F- contract governs byte-level emission
#[test]
fn a_cursor_only_change_moves_the_cursor_without_hiding_it() {
    let at_one = pcd_frame(&["abc"], 3, Some((0, 1)));
    let at_two = pcd_frame(&["abc"], 3, Some((0, 2)));

    let mut painter = super::render::FramePainter::new();
    let _ = pcd_paint(&mut painter, &at_one, 3, 1);
    let body = String::from_utf8(pcd_between_sync_markers(&pcd_paint(
        &mut painter,
        &at_two,
        3,
        1,
    )))
    .expect("utf-8");

    assert!(
        body.contains("\u{1b}[1;3H"),
        "the cursor moves to its new column: {body:?}"
    );
    assert!(
        !body.contains("\u{1b}[?25l"),
        "and nothing is hidden, because nothing is being repainted: {body:?}"
    );
    assert!(
        !body.contains('a') && !body.contains('b') && !body.contains('c'),
        "no cell is rewritten: {body:?}"
    );
}

/// REVIEW-208 note 1, third direction: a wide glyph that MOVES.
///
/// Both ends have to be right at once -- the columns it leaves must be blanked
/// or rewritten, and the column it arrives at must claim its neighbour.
/// traceability: untraced - terminal emission diff for EX-PER-CELL-DIFF; no F- contract governs byte-level emission
#[test]
fn a_wide_glyph_that_moves_is_correct_at_both_ends() {
    let mut left = Frame::blank(6, 1, AmbiguousWidth::Narrow);
    let _ = left.set_cell(CellPosition { row: 0, col: 0 }, Cell::source("\u{6f22}", 2));
    let _ = left.set_cell(CellPosition { row: 0, col: 1 }, Cell::source("", 0));
    for col in 2..6 {
        let _ = left.set_cell(CellPosition { row: 0, col }, Cell::source(".", 1));
    }

    let mut right = Frame::blank(6, 1, AmbiguousWidth::Narrow);
    for col in 0..4 {
        let _ = right.set_cell(CellPosition { row: 0, col }, Cell::source(".", 1));
    }
    let _ = right.set_cell(CellPosition { row: 0, col: 4 }, Cell::source("\u{6f22}", 2));
    let _ = right.set_cell(CellPosition { row: 0, col: 5 }, Cell::source("", 0));

    let mut painter = super::render::FramePainter::new();
    let mut screen = PcdScreen::new(6, 1);
    screen.apply(&pcd_paint(&mut painter, &left, 6, 1));
    screen.apply(&pcd_paint(&mut painter, &right, 6, 1));

    let shown: String = screen.grid().iter().collect();
    assert!(
        shown.starts_with("...."),
        "the columns the glyph left are repainted: {shown:?}"
    );
    assert!(
        shown.contains('\u{6f22}'),
        "and it is drawn where it arrived: {shown:?}"
    );
}

// ===========================================================================
// EX-PER-CELL-INVALIDATION -- begin
//
// Every row of the invalidation inventory that CAN happen has a test here;
// every row that cannot carries a comment naming the code that prevents it.
// Kept in one delimited block at the end of the file so that #190's retarget
// rebase over #208 and this PR resolves as a keep-both.
// ===========================================================================

/// A first-frame paint of `frame` at `w` x `h`, for comparing against.
fn pci_full_paint(frame: &Frame, w: u16, h: u16) -> Vec<u8> {
    let mut out = Vec::new();
    render_frame_clipped(&mut out, frame, w, h, false).expect("full paint");
    out
}

/// INVENTORY: alternate screen leave then enter.
///
/// CAN HAPPEN: `TerminalSession::restore` pops every mode including
/// `LeaveAlternateScreen` (lifecycle.rs), and a second `TerminalSession::enter`
/// would give a blank alternate screen while the painter still believes it is
/// showing the old frame.
///
/// WITHOUT invalidation the next frame is a diff: only changed cells are
/// written and the rest of the screen stays blank.
/// traceability: untraced - terminal emission invalidation for EX-PER-CELL-INVALIDATION; no F- contract governs byte-level emission
#[test]
fn an_alternate_screen_cycle_forces_one_full_paint_then_diffs_again() {
    // The frame carries a CURSOR on purpose. Without one, `cursor_shown` is
    // already false and a painter that forgot to reset it emits exactly the
    // same bytes -- which is how the first version of this test let the
    // "skip the cache reset" mutation survive.
    let frame = pcd_frame(&["hello", "world"], 5, Some((1, 2)));
    let mut painter = super::render::FramePainter::new();

    let first = pcd_paint(&mut painter, &frame, 5, 2);
    assert_eq!(
        first,
        pci_full_paint(&frame, 5, 2),
        "the first frame is full"
    );

    let unchanged = pcd_paint(&mut painter, &frame, 5, 2);
    assert_eq!(
        pcd_between_sync_markers(&unchanged),
        [] as [u8; 0],
        "an unchanged frame writes nothing while the screen is trusted"
    );

    // The session left and re-entered: a blank alternate screen.
    painter.invalidate();

    let after = pcd_paint(&mut painter, &frame, 5, 2);
    assert_eq!(
        after,
        pci_full_paint(&frame, 5, 2),
        "the frame after an invalidation must be a full paint, byte for byte"
    );

    let again = pcd_paint(&mut painter, &frame, 5, 2);
    assert_eq!(
        pcd_between_sync_markers(&again),
        [] as [u8; 0],
        "and the frame after THAT is a diff again -- an invalidation costs one \
         frame, not every frame"
    );
}

/// INVENTORY: two size changes before one paint (a SIGWINCH storm).
///
/// CAN HAPPEN: `CrosstermRenderer::render` reads `terminal::size()` at PAINT
/// time (render.rs), not at event time, so any number of size changes between
/// two paints collapse into one size. This test pins that: the paint uses the
/// final size and is a full paint at it.
/// traceability: untraced - terminal emission invalidation for EX-PER-CELL-INVALIDATION; no F- contract governs byte-level emission
#[test]
fn two_size_changes_before_one_paint_repaint_at_the_final_size() {
    let frame = pcd_frame(&["abcdef", "ghijkl"], 6, None);
    let mut painter = super::render::FramePainter::new();
    let _ = pcd_paint(&mut painter, &frame, 6, 2);

    // Two resize events arrive; only one paint follows, at the last size.
    let after = pcd_paint(&mut painter, &frame, 4, 2);
    assert_eq!(
        after,
        pci_full_paint(&frame, 4, 2),
        "the paint is full, and at the size read when it ran"
    );
}

/// INVENTORY: a resize to the SAME size.
///
/// CAN HAPPEN (a pane re-attach sends SIGWINCH with the size unchanged), and
/// it is deliberately NOT an invalidation: the terminal did not resize, so its
/// contents are the ones we painted. A tmux re-attach repaints from tmux's own
/// copy of that screen.
/// traceability: untraced - terminal emission invalidation for EX-PER-CELL-INVALIDATION; no F- contract governs byte-level emission
#[test]
fn a_same_size_resize_is_not_an_invalidation() {
    let frame = pcd_frame(&["abc"], 3, None);
    let mut painter = super::render::FramePainter::new();
    let _ = pcd_paint(&mut painter, &frame, 3, 1);
    let same = pcd_paint(&mut painter, &frame, 3, 1);
    assert_eq!(
        pcd_between_sync_markers(&same),
        [] as [u8; 0],
        "a same-size paint of the same frame still writes nothing"
    );
}

/// INVENTORY: an external write to the tty (a panic message, a log line, a
/// stderr print from a subprocess) while the alternate screen is up.
///
/// The painter cannot detect one, so the writer must announce it. This pins
/// the hook: after `invalidate`, the screen is repainted in full.
/// traceability: untraced - terminal emission invalidation for EX-PER-CELL-INVALIDATION; no F- contract governs byte-level emission
#[test]
fn an_announced_external_write_forces_a_full_paint() {
    let frame = pcd_frame(&["one", "two"], 3, None);
    let mut painter = super::render::FramePainter::new();
    let _ = pcd_paint(&mut painter, &frame, 3, 2);

    // Something else wrote to the tty and said so.
    painter.invalidate();

    assert_eq!(
        pcd_paint(&mut painter, &frame, 3, 2),
        pci_full_paint(&frame, 3, 2),
        "an announced external write costs exactly one full frame"
    );
}

/// INVENTORY: the cursor cache across an invalidation.
///
/// The painter suppresses a cursor move that would be redundant. After an
/// invalidation nothing is redundant: the cursor must be placed absolutely
/// even though it has not moved.
/// traceability: untraced - terminal emission invalidation for EX-PER-CELL-INVALIDATION; no F- contract governs byte-level emission
#[test]
fn an_invalidation_re_emits_a_cursor_that_did_not_move() {
    let frame = pcd_frame(&["abc", "def"], 3, Some((1, 2)));
    let mut painter = super::render::FramePainter::new();
    let _ = pcd_paint(&mut painter, &frame, 3, 2);

    let unchanged = pcd_paint(&mut painter, &frame, 3, 2);
    let body = String::from_utf8(pcd_between_sync_markers(&unchanged)).expect("utf-8");
    assert_eq!(
        body, "",
        "with the screen trusted, a cursor that did not move is not re-sent: {body:?}"
    );

    painter.invalidate();
    let after = String::from_utf8(pcd_between_sync_markers(&pcd_paint(
        &mut painter,
        &frame,
        3,
        2,
    )))
    .expect("utf-8");
    assert!(
        after.contains("\u{1b}[2;3H"),
        "after an invalidation the cursor is placed absolutely: {after:?}"
    );
}

/// INVENTORY: the style cache across an invalidation.
///
/// The first cell written after an invalidation carries its whole style, because
/// the terminal may have been reset and nothing about its state can be assumed.
/// traceability: untraced - terminal emission invalidation for EX-PER-CELL-INVALIDATION; no F- contract governs byte-level emission
#[test]
fn an_invalidation_re_emits_a_full_style_prefix() {
    let mut frame = Frame::blank(2, 1, AmbiguousWidth::Narrow);
    let mut cell = Cell::source("a", 1);
    cell.modifiers = Modifiers {
        bold: true,
        ..Modifiers::default()
    };
    let _ = frame.set_cell(CellPosition { row: 0, col: 0 }, cell);
    let _ = frame.set_cell(CellPosition { row: 0, col: 1 }, Cell::source("b", 1));

    let mut painter = super::render::FramePainter::new();
    let _ = pcd_paint(&mut painter, &frame, 2, 1);
    painter.invalidate();

    let after = String::from_utf8(pcd_between_sync_markers(&pcd_paint(
        &mut painter,
        &frame,
        2,
        1,
    )))
    .expect("utf-8");
    assert!(
        after.contains("\u{1b}[0m"),
        "the style is reset before the first cell: {after:?}"
    );
    assert!(
        after.contains("\u{1b}[1m") || after.contains(";1m"),
        "and the bold cell carries its own attribute again: {after:?}"
    );
}

/// INVENTORY: suspend (ctrl+z) and resume.
///
/// CANNOT HAPPEN while the editor is painting. `TerminalSession::enter` calls
/// `enable_raw_mode` first (lifecycle.rs), and raw mode clears ISIG, so ctrl+z
/// is delivered to the program as a key rather than to the kernel as SIGTSTP.
/// This test pins that the byte arrives as a key: if a future change lets
/// ctrl+z reach the OS, the editor can be stopped mid-paint and resumed onto a
/// terminal it does not know, and this row moves into the "can happen" list.
/// traceability: untraced - terminal emission invalidation for EX-PER-CELL-INVALIDATION; no F- contract governs byte-level emission
#[test]
fn ctrl_z_arrives_as_a_key_not_as_a_suspend() {
    let event = Event::Key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
    let decoded = decode_event(&event);
    assert!(
        matches!(decoded, Some(InputEvent::Key(ref name)) if name == "ctrl+z"),
        "ctrl+z is an editor key: {decoded:?}"
    );
}

// --- the apply-diff oracle, with invalidations interleaved ----------------

/// The sweep from #208, with random invalidations.
///
/// On an invalidation the MODEL SCREEN is reset to blanks, because that is what
/// an invalidation means: the terminal no longer holds what was painted. So the
/// only emission that can reproduce the frame afterwards is one that repaints
/// everything. A painter that dropped its buffer but kept a cache would emit
/// something short of a full paint, and the oracle would see the hole.
/// traceability: untraced - terminal emission invalidation for EX-PER-CELL-INVALIDATION; no F- contract governs byte-level emission
#[test]
fn the_diffed_emission_reproduces_every_frame_across_invalidations() {
    let (cols, rows) = (24usize, 8usize);
    let alphabet: Vec<char> = "abcdefgh .#*".chars().collect();
    let mut seed: u32 = 0x5EED_1A2B;

    let mut painter = super::render::FramePainter::new();
    let mut screen = PcdScreen::new(cols, rows);
    let mut previous: Vec<String> = vec![" ".repeat(cols); rows];
    let mut frames = 0usize;
    let mut invalidations = 0usize;

    for frame_index in 0..200 {
        let edits = 1 + (pcd_rand(&mut seed) as usize) % 6;
        for _ in 0..edits {
            let r = (pcd_rand(&mut seed) as usize) % rows;
            let c = (pcd_rand(&mut seed) as usize) % cols;
            let ch = alphabet[(pcd_rand(&mut seed) as usize) % alphabet.len()];
            let mut line: Vec<char> = previous[r].chars().collect();
            line[c] = ch;
            previous[r] = line.into_iter().collect();
        }

        // Roughly one frame in six loses the screen.
        if (pcd_rand(&mut seed) as usize) % 6 == 0 {
            painter.invalidate();
            screen = PcdScreen::new(cols, rows);
            invalidations += 1;
        }

        let refs: Vec<&str> = previous.iter().map(String::as_str).collect();
        #[allow(clippy::cast_possible_truncation)]
        let frame = pcd_frame(&refs, cols as u16, None);
        #[allow(clippy::cast_possible_truncation)]
        let bytes = pcd_paint(&mut painter, &frame, cols as u16, rows as u16);
        screen.apply(&bytes);
        frames += 1;

        let want: Vec<char> = previous.iter().flat_map(|r| r.chars()).collect();
        assert_eq!(
            screen.grid(),
            want,
            "frame {frame_index} (after {invalidations} invalidations): the \
             emission did not reproduce the frame"
        );
    }

    assert_eq!(frames, 200, "the sweep must paint 200 frames");
    assert!(
        invalidations >= 15,
        "only {invalidations} invalidations in 200 frames is too few for this \
         sweep to have tested the thing it is named for"
    );
}

// ===========================================================================
// EX-PER-CELL-INVALIDATION -- end
// ===========================================================================

// traceability: untraced - the terminal adapter has no feature contract (see the
// other controls in this file); this pins the key NAME, and the behaviour it
// enables is pinned across the seam by
// `a_shifted_character_from_the_terminal_reaches_the_document` in editxr-app
#[test]
fn a_shifted_printable_is_named_by_its_character_alone() {
    // crossterm has ALREADY resolved the shift into the glyph: a capital
    // arrives as Char('X'), not Char('x') plus a modifier to apply. Carrying
    // "shift" in the name is duplicated information, and it cost the editor
    // the ability to type a capital letter at all -- `handle_editor_key`'s
    // insert arm is `other if !other.contains('+')`, so "shift+X" fell
    // through to `_ => {}` and the character was dropped.
    for (glyph, want) in [('X', "X"), ('?', "?"), ('"', "\""), ('{', "{"), (':', ":")] {
        let event = Event::Key(KeyEvent::new(KeyCode::Char(glyph), KeyModifiers::SHIFT));
        assert_eq!(
            decode_event(&event),
            Some(InputEvent::Key(want.to_owned())),
            "a shifted {glyph:?} must be named {want:?}, not shift+{glyph}"
        );
    }
}

// traceability: untraced - control: shift must survive where it still means something
#[test]
fn shift_survives_on_anything_that_is_not_a_bare_character() {
    // The half that must NOT change. Dropping shift here would turn Shift+Tab
    // into Tab and silently disable keyboard selection, which the reducer
    // matches by name (`reducer.rs` shift+up/down/left/right).
    for (code, mods, want) in [
        (KeyCode::Tab, KeyModifiers::SHIFT, "shift+tab"),
        (KeyCode::Up, KeyModifiers::SHIFT, "shift+up"),
        (KeyCode::Right, KeyModifiers::SHIFT, "shift+right"),
        (
            KeyCode::Char('S'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            "ctrl+shift+s",
        ),
        (
            KeyCode::Char('X'),
            KeyModifiers::ALT | KeyModifiers::SHIFT,
            "alt+shift+X",
        ),
        (KeyCode::Char('x'), KeyModifiers::CONTROL, "ctrl+x"),
    ] {
        let event = Event::Key(KeyEvent::new(code, mods));
        assert_eq!(
            decode_event(&event),
            Some(InputEvent::Key(want.to_owned())),
            "{code:?} with {mods:?} must stay {want:?}"
        );
    }
}

// ===========================================================================
// EX-SIGCONT-INVALIDATE -- begin
//
// The suspend/resume half of the lifecycle. #216 recorded that re-entry was
// impossible because `restore` drains every mode and `enter` is an associated
// function; these pin the instance-level path that makes a resume possible, and
// in particular that the ActiveMode bookkeeping survives a round trip.
//
// Delimited so a concurrent branch's retarget against this file resolves as a
// plain concatenation. #190 needed a restored brace against #208 because that
// block had no delimiters, and did not against #216 because it did.
// ===========================================================================

// traceability: untraced - INV-012: the modes a resume must take back
#[test]
fn a_suspend_gives_every_mode_back_and_a_resume_takes_them_all() {
    let driver = MockDriver::new([]);
    let calls = Rc::clone(&driver.calls);
    let mut session = Session::enter(driver).expect("terminal setup should succeed");
    calls.borrow_mut().clear();

    session.suspend().expect("suspend should succeed");
    assert!(
        !session.is_active(),
        "a suspended session owns nothing: the shell has the tty"
    );
    session.resume().expect("resume should succeed");
    assert!(
        session.is_active(),
        "a resumed session owns the modes again"
    );

    assert_eq!(
        calls.borrow().as_slice(),
        [
            // given back in reverse order, exactly as restore does
            "show-cursor",
            "disable-keyboard-enhancement",
            "disable-paste",
            "disable-mouse",
            "leave-alternate",
            "disable-raw",
            // and taken back in entry order
            "enable-raw",
            "enter-alternate",
            "enable-mouse",
            "enable-paste",
            "supports-keyboard-enhancement",
            "enable-keyboard-enhancement",
            "hide-cursor",
        ],
        "a suspend/resume round trip is restore followed by the entry sequence"
    );
}

// traceability: untraced - control: the bookkeeping must not double up
#[test]
fn a_resume_without_a_suspend_changes_nothing() {
    let driver = MockDriver::new([]);
    let calls = Rc::clone(&driver.calls);
    let mut session = Session::enter(driver).expect("terminal setup should succeed");
    calls.borrow_mut().clear();

    session
        .resume()
        .expect("a redundant resume is not an error");
    assert_eq!(
        *calls.borrow(),
        [] as [&str; 0],
        "a resume with the modes already held must not touch the driver: {:?}",
        calls.borrow()
    );

    // The real damage a double engage would do is to the bookkeeping, not to
    // the terminal: a second set of ActiveMode entries means restore disables
    // raw mode twice. One restore must still be exactly six calls.
    session.restore().expect("restore should succeed");
    assert_eq!(
        calls.borrow().len(),
        6,
        "one restore after a redundant resume is still six calls, not twelve: {:?}",
        calls.borrow()
    );
}

// traceability: untraced - control: suspend is idempotent in the other direction
#[test]
fn a_second_suspend_touches_nothing() {
    // The symmetric half of `a_resume_without_a_suspend_changes_nothing`. A
    // SIGTSTP arriving twice before the loop observes the flag must not emit a
    // second round of restore calls at a terminal we no longer own.
    let driver = MockDriver::new([]);
    let calls = Rc::clone(&driver.calls);
    let mut session = Session::enter(driver).expect("terminal setup should succeed");

    session.suspend().expect("suspend should succeed");
    let after_first = calls.borrow().len();
    session
        .suspend()
        .expect("a redundant suspend is not an error");
    assert_eq!(
        calls.borrow().len(),
        after_first,
        "a second suspend must not touch the driver again: {:?}",
        calls.borrow()
    );
}

// NOTE on what is deliberately NOT tested here: the transactionality of a
// *failing* resume. `resume` and `enter` call the same `engage`, and
// `partial_setup_failure_is_restored_by_the_guard_drop_path` (above) already
// pins that a mid-sequence failure leaves every changed mode recorded. Writing a
// second test for it would need `MockDriver` to start failing after
// construction, and a test that re-asserts a shared function through a second
// door is a test that cannot fail independently. The shared `engage` is the
// argument; the duplicate assertion would be decoration.

// ===========================================================================
// EX-SIGCONT-INVALIDATE -- end
// ===========================================================================

// ===========================================================================
// EX-SHIFT-MULTIBYTE-TEST -- begin
// ===========================================================================

/// One row of the input conformance fixture.
///
/// `label` exists so a failure names the row rather than the index: a table
/// test whose message is "row 7" makes the reader count.
struct KeyRow {
    label: &'static str,
    code: KeyCode,
    modifiers: KeyModifiers,
    expected: Option<&'static str>,
}

/// What every `(KeyEvent -> canonical name)` decision is, in one place.
///
/// The seam this fixture exists for: #190 made `shift_is_the_glyph` name a
/// shifted printable by its glyph alone, and #203 made the caret advance by a
/// glyph's byte length. Both were tested, and neither was tested against the
/// other -- every shifted row in the suite was ASCII, and every multi-byte row
/// was unshifted. REVIEW-203-R2 left it as a residual note.
///
/// The multi-byte shifted rows below are the combination that had no test.
/// `shift_is_the_glyph` is `matches!(key.code, KeyCode::Char(_)) && key.modifiers
/// == KeyModifiers::SHIFT` (input.rs:134), which says nothing about width -- so
/// it already handles them, and this fixture is what makes that a fact rather
/// than an accident.
///
/// **On combining marks.** A two-code-point sequence cannot arrive as one
/// `KeyCode::Char`: crossterm carries exactly one `char` per key event, so
/// `E` + U+0301 reaches the decoder as TWO events. The pair of rows at the end
/// asserts that reality rather than a sequence the terminal cannot deliver.
/// The table itself, so the test that walks it stays short enough to read
/// and short enough for `clippy::too_many_lines`.
fn conformance_rows() -> Vec<KeyRow> {
    let mut rows = rows_ascii_shifted();
    rows.extend(rows_shift_as_a_modifier());
    rows.extend(rows_multi_byte());
    rows
}

/// The #190 case: a shifted ASCII printable is named by its glyph.
fn rows_ascii_shifted() -> Vec<KeyRow> {
    vec![
        // --- ASCII, shifted: the #190 case, kept as the control ---------
        KeyRow {
            label: "shift+X is named by its glyph",
            code: KeyCode::Char('X'),
            modifiers: KeyModifiers::SHIFT,
            expected: Some("X"),
        },
        KeyRow {
            label: "shift+? is named by its glyph",
            code: KeyCode::Char('?'),
            modifiers: KeyModifiers::SHIFT,
            expected: Some("?"),
        },
        KeyRow {
            label: "shift+\" is named by its glyph",
            code: KeyCode::Char('"'),
            modifiers: KeyModifiers::SHIFT,
            expected: Some("\""),
        },
    ]
}

/// Where SHIFT is still a modifier, because the glyph does not say it.
///
/// `reducer.rs` matches these by name, so a decoder that dropped SHIFT here
/// would disable keyboard selection without changing a single glyph.
fn rows_shift_as_a_modifier() -> Vec<KeyRow> {
    vec![
        // --- shift stays a MODIFIER where it is not the glyph ------------
        KeyRow {
            label: "shift+tab is a command, not a glyph",
            code: KeyCode::Tab,
            modifiers: KeyModifiers::SHIFT,
            expected: Some("shift+tab"),
        },
        KeyRow {
            label: "shift+up is a selection key",
            code: KeyCode::Up,
            modifiers: KeyModifiers::SHIFT,
            expected: Some("shift+up"),
        },
        KeyRow {
            label: "shift+left is a selection key",
            code: KeyCode::Left,
            modifiers: KeyModifiers::SHIFT,
            expected: Some("shift+left"),
        },
        KeyRow {
            label: "shift+right is a selection key",
            code: KeyCode::Right,
            modifiers: KeyModifiers::SHIFT,
            expected: Some("shift+right"),
        },
        KeyRow {
            // The one name in this group that NOTHING else asserts.
            // `reducer.rs` matches "shift+down" to extend a selection
            // downwards; if the decoder stopped producing it, that key would
            // go dead and every other test here would still pass.
            label: "shift+down is a selection key, and the only one untested until now",
            code: KeyCode::Down,
            modifiers: KeyModifiers::SHIFT,
            expected: Some("shift+down"),
        },
        KeyRow {
            // The line-number gutter toggle (editxr #234 slice 1, hq's ruling).
            // It round-trips as a plain ctrl+<letter>, which is the property the
            // dispatcher needs: `handle_editor_key` matches the name literally.
            label: "ctrl+t is the gutter toggle and keeps its modifier",
            code: KeyCode::Char('t'),
            modifiers: KeyModifiers::CONTROL,
            expected: Some("ctrl+t"),
        },
        KeyRow {
            label: "ctrl+shift+s keeps both modifiers",
            code: KeyCode::Char('S'),
            modifiers: KeyModifiers::CONTROL.union(KeyModifiers::SHIFT),
            expected: Some("ctrl+shift+s"),
        },
    ]
}

/// The combination nothing covered: a shifted glyph wider than one byte.
fn rows_multi_byte() -> Vec<KeyRow> {
    vec![
        // --- THE GAP: shifted multi-byte glyphs --------------------------
        KeyRow {
            label: "shift+A-diaeresis (2 bytes) is named by its glyph",
            code: KeyCode::Char('\u{c4}'),
            modifiers: KeyModifiers::SHIFT,
            expected: Some("\u{c4}"),
        },
        KeyRow {
            label: "shift+E-acute (2 bytes) is named by its glyph",
            code: KeyCode::Char('\u{c9}'),
            modifiers: KeyModifiers::SHIFT,
            expected: Some("\u{c9}"),
        },
        KeyRow {
            label: "shift+Greek capital omega (2 bytes) is named by its glyph",
            code: KeyCode::Char('\u{3a9}'),
            modifiers: KeyModifiers::SHIFT,
            expected: Some("\u{3a9}"),
        },
        KeyRow {
            label: "shift+Cyrillic capital Zhe (2 bytes) is named by its glyph",
            code: KeyCode::Char('\u{416}'),
            modifiers: KeyModifiers::SHIFT,
            expected: Some("\u{416}"),
        },
        // --- and the contrasts that keep those rows honest ---------------
        KeyRow {
            label: "an UNshifted multi-byte glyph is named the same way",
            code: KeyCode::Char('\u{e4}'),
            modifiers: KeyModifiers::NONE,
            expected: Some("\u{e4}"),
        },
        KeyRow {
            label: "ctrl+omega keeps ctrl and is not lowercased (not ASCII)",
            code: KeyCode::Char('\u{3a9}'),
            modifiers: KeyModifiers::CONTROL,
            expected: Some("ctrl+\u{3a9}"),
        },
        // --- a combining sequence, as it really arrives: two events ------
        KeyRow {
            label: "a combining sequence arrives as its base character first",
            code: KeyCode::Char('E'),
            modifiers: KeyModifiers::SHIFT,
            expected: Some("E"),
        },
        KeyRow {
            label: "and then as the combining mark, on its own, unmodified",
            code: KeyCode::Char('\u{301}'),
            modifiers: KeyModifiers::NONE,
            expected: Some("\u{301}"),
        },
    ]
}

// traceability: untraced - the terminal adapter has no feature contract (the
// same argument the other controls in this file make); this pins the key NAME,
// and the behaviour it enables is pinned across the seam by
// `a_shifted_multi_byte_glyph_reaches_the_document_and_moves_the_caret_by_its_width`
// in editxr-app
#[test]
fn input_conformance_fixture() {
    for row in conformance_rows() {
        let event = Event::Key(KeyEvent::new(row.code, row.modifiers));
        let want = row.expected.map(|name| InputEvent::Key(name.to_owned()));
        assert_eq!(
            decode_event(&event),
            want,
            "conformance row: {} -- KeyEvent {{ code: {:?}, modifiers: {:?} }}",
            row.label,
            row.code,
            row.modifiers
        );
    }
}

// ===========================================================================
// EX-SHIFT-MULTIBYTE-TEST -- end
// ===========================================================================

// traceability: F-056-UBI-01 - one boundary transform retains frame semantics.
#[test]
fn gutter_transform_preserves_status_capabilities_and_clips_wide_cells() {
    use editxr_core::{CapabilitySet, CellTarget};
    let mut source = Frame::blank(8, 4, AmbiguousWidth::Wide);
    source.set_capabilities(CapabilitySet::from_tokens(["kitty", "truecolor"]));
    let mut styled = Cell::source("x", 1);
    styled.fg = Color::Indexed(6);
    styled.modifiers.bold = true;
    source
        .set_cell(CellPosition { row: 0, col: 0 }, styled.clone())
        .unwrap();
    source
        .set_cell(CellPosition { row: 0, col: 5 }, Cell::source("界", 2))
        .unwrap();
    source
        .set_cell(
            CellPosition { row: 0, col: 6 },
            Cell {
                width: 0,
                ..Cell::blank()
            },
        )
        .unwrap();
    source
        .set_cell(CellPosition { row: 3, col: 0 }, Cell::source("S", 1))
        .unwrap();
    source.set_cursor(Some(CellPosition { row: 0, col: 1 }));
    source.set_line_numbers(2, vec![Some(1), None, Some(3)]);
    let overlay = Cell::source("D", 1);
    source
        .set_overlay_cell(CellPosition { row: 1, col: 4 }, overlay.clone())
        .unwrap();
    let painted = super::apply_line_numbers(&source);
    assert_eq!(painted.width_policy(), AmbiguousWidth::Wide);
    assert_eq!(painted.capabilities(), source.capabilities());
    assert_eq!(painted.cell(CellPosition { row: 0, col: 2 }), Some(&styled));
    assert_eq!(
        painted.cell(CellPosition { row: 1, col: 4 }),
        Some(&overlay)
    );
    assert_eq!(
        painted.cell(CellPosition { row: 1, col: 6 }),
        Some(&Cell::blank()),
        "overlay must not smear right"
    );
    assert_eq!(
        painted.cell(CellPosition { row: 0, col: 7 }),
        Some(&Cell::blank()),
        "clipped wide glyph must not spill"
    );
    assert_eq!(painted.cursor(), Some(CellPosition { row: 0, col: 3 }));
    assert_eq!(
        painted
            .cell(CellPosition { row: 0, col: 0 })
            .unwrap()
            .target,
        CellTarget::Synthetic
    );
    for col in 0..8 {
        assert_eq!(
            painted.cell(CellPosition { row: 3, col }),
            source.cell(CellPosition { row: 3, col })
        );
    }
    assert!(
        painted.line_numbers().is_none(),
        "the transform cannot be applied twice"
    );
}

fn gutter_marker_clipping_cases() {
    // Marker and suffix remain visible at every clipping boundary. Both
    // composition paths must preserve absolute overlays and cursor placement.
    for (frame_width, gutter_width, line, expected) in [
        (6, 0, 12345, ""),
        (6, 1, 12345, "+"),
        (6, 3, 12, "12+"),
        (6, 3, 12345, "45+"),
        (2, 3, 12345, "5+"),
    ] {
        let mut source = Frame::blank(frame_width, 3, AmbiguousWidth::Narrow);
        source
            .set_cell(CellPosition { row: 0, col: 0 }, Cell::source("界", 2))
            .unwrap();
        source
            .set_cell(
                CellPosition { row: 0, col: 1 },
                Cell {
                    width: 0,
                    ..Cell::blank()
                },
            )
            .unwrap();
        source
            .set_cell(CellPosition { row: 2, col: 0 }, Cell::source("n", 1))
            .unwrap();
        source.set_cursor(Some(CellPosition { row: 0, col: 0 }));
        source.set_line_numbers(gutter_width, vec![Some(line)]);
        source.set_gutter_diff_markers(vec![Some('+')]);
        source
            .set_overlay_cell(CellPosition { row: 2, col: 1 }, Cell::source("O", 1))
            .unwrap();
        let borrowed = source.composed();
        let mut in_place = source.clone();
        in_place.compose_in_place();
        assert_eq!(in_place.cursor(), borrowed.cursor());
        for row in 0..3 {
            for col in 0..frame_width {
                assert_eq!(
                    in_place.cell(CellPosition { row, col }),
                    borrowed.cell(CellPosition { row, col })
                );
            }
        }
        let actual: String = (0..gutter_width.min(frame_width))
            .map(|col| {
                borrowed
                    .cell(CellPosition { row: 0, col })
                    .unwrap()
                    .glyph
                    .as_str()
            })
            .collect();
        assert_eq!(
            actual, expected,
            "frame {frame_width}, gutter {gutter_width}, line {line}"
        );
        assert_eq!(
            borrowed
                .cell(CellPosition { row: 2, col: 0 })
                .unwrap()
                .glyph,
            "n"
        );
        assert_eq!(
            borrowed
                .cell(CellPosition { row: 2, col: 1 })
                .unwrap()
                .glyph,
            "O"
        );
        assert_eq!(
            borrowed.cursor(),
            if frame_width > gutter_width {
                Some(CellPosition {
                    row: 0,
                    col: gutter_width,
                })
            } else {
                None
            }
        );
    }
}

// traceability: F-056-UNW-01 - complete glyphs or blanks, even with no document width.
#[test]
fn gutter_transform_handles_narrow_and_empty_frames_without_orphan_cells() {
    for width in 0..=5 {
        let mut source = Frame::blank(width, 2, AmbiguousWidth::Narrow);
        let _ = source.set_cell(CellPosition { row: 0, col: 0 }, Cell::source("界", 2));
        let _ = source.set_cell(
            CellPosition { row: 0, col: 1 },
            Cell {
                width: 0,
                ..Cell::blank()
            },
        );
        source.set_cursor(Some(CellPosition { row: 0, col: 0 }));
        source.set_line_numbers(2, vec![Some(1)]);
        let painted = super::apply_line_numbers(&source);
        if width >= 4 {
            assert_eq!(
                painted.cell(CellPosition { row: 0, col: 2 }).unwrap().glyph,
                "界"
            );
            assert_eq!(
                painted.cell(CellPosition { row: 0, col: 3 }).unwrap().width,
                0
            );
        } else {
            for col in 0..width {
                let cell = painted.cell(CellPosition { row: 0, col }).unwrap();
                assert_ne!(cell.glyph, "界");
                assert_eq!(cell.width, 1);
            }
        }
        assert_eq!(painted.cursor().is_some(), width > 2);
    }
    let mut empty = Frame::blank(0, 0, AmbiguousWidth::Narrow);
    empty.set_line_numbers(2, vec![Some(1)]);
    assert_eq!(super::apply_line_numbers(&empty).area(), 0);

    gutter_marker_clipping_cases();
}

// traceability: F-056-EVT-03 - production boundary invalidates once, then diffs.
#[test]
fn gutter_width_changes_invalidate_once() {
    let mut renderer = super::FrameRenderer::default();
    let mut source = Frame::blank(10, 4, AmbiguousWidth::Narrow);
    source
        .set_cell(CellPosition { row: 1, col: 0 }, Cell::source("x", 1))
        .unwrap();
    for width in [2, 3, 4, 3, 2] {
        source.set_line_numbers(width, vec![Some(1), Some(2), Some(3)]);
        let mut actual = Vec::new();
        renderer.paint(&mut actual, &source, 10, 4).unwrap();
        let mut expected = Vec::new();
        super::FramePainter::new()
            .paint(&mut expected, &super::apply_line_numbers(&source), 10, 4)
            .unwrap();
        assert_eq!(
            actual, expected,
            "width transition to {width} must repaint fully"
        );
        actual.clear();
        renderer.paint(&mut actual, &source, 10, 4).unwrap();
        assert!(
            !String::from_utf8_lossy(&actual).contains('H'),
            "idle frame must not repaint any cell"
        );
    }
    source
        .set_cell(CellPosition { row: 1, col: 0 }, Cell::source("Q", 1))
        .unwrap();
    let mut changed = Vec::new();
    renderer.paint(&mut changed, &source, 10, 4).unwrap();
    let text = String::from_utf8_lossy(&changed);
    assert_eq!(
        text.matches('H').count(),
        1,
        "only the changed cell is painted: {text:?}"
    );
    assert!(text.contains("\u{1b}[2;3H"));
}

// traceability: F-056-UBI-01 - a caret at the right edge stays visible with the gutter on.
#[test]
fn gutter_keeps_a_right_edge_caret_visible() {
    let caret_at = |width: u16, col: u16, gutter: Option<u16>| {
        let mut frame = Frame::blank(width, 5, AmbiguousWidth::Narrow);
        frame.set_cursor(Some(CellPosition { row: 0, col }));
        if let Some(g) = gutter {
            frame.set_line_numbers(g, vec![Some(1), Some(2), Some(3), Some(4)]);
        }
        frame.display_cursor()
    };
    let at = |col| Some(CellPosition { row: 0, col });
    // Gutter off: the editor already clamps the caret to the last column.
    assert_eq!(caret_at(80, 79, None), at(79));
    // Gutter on: an interior caret moves right by the gutter width...
    assert_eq!(caret_at(80, 10, Some(3)), at(13));
    // ...and a caret within the gutter width of the right edge stays on the last
    // column instead of disappearing (typing at the end of a long line).
    assert_eq!(caret_at(80, 77, Some(3)), at(79));
    assert_eq!(caret_at(80, 79, Some(3)), at(79));
    // No content column left: no caret, as before.
    assert_eq!(caret_at(3, 0, Some(3)), None);
    // A caret already outside the frame is not pulled back in.
    assert_eq!(caret_at(80, 80, Some(3)), None);
}

// traceability: F-056-UNW-01 - default off leaves allocation and emitted bytes unchanged.
#[test]
fn gutter_off_borrows_frame_and_preserves_existing_bytes() {
    let mut source = Frame::blank(12, 4, AmbiguousWidth::Narrow);
    source
        .set_cell(CellPosition { row: 0, col: 1 }, Cell::source("x", 1))
        .unwrap();
    source
        .set_overlay_cell(CellPosition { row: 1, col: 5 }, Cell::source("D", 1))
        .unwrap();
    source.set_cursor(Some(CellPosition { row: 0, col: 2 }));
    assert!(matches!(
        super::apply_line_numbers(&source),
        std::borrow::Cow::Borrowed(_)
    ));
    let mut actual = Vec::new();
    super::FrameRenderer::default()
        .paint(&mut actual, &source, 12, 4)
        .unwrap();
    let mut expected = Vec::new();
    super::FramePainter::new()
        .paint(&mut expected, &source, 12, 4)
        .unwrap();
    assert_eq!(actual, expected);
    assert_eq!(
        source.cell(CellPosition { row: 1, col: 5 }).unwrap().glyph,
        "D"
    );
}

/// F-007-EVT-02 at the adapter (ADR-036 decisions 1 and 2): crossterm's
/// `Event::Paste` -- what it makes of `ESC[200~ ... ESC[201~` -- decodes to ONE
/// `InputEvent::Paste`, never to key events, with CR LF and a lone CR as LF and
/// every other byte untouched.
#[test]
fn a_bracketed_paste_decodes_to_one_paste_event_with_lf_line_endings() {
    let event = Event::Paste("# Title\r\n- a\rb\tc\n".to_owned());
    assert_eq!(
        decode_event(&event),
        Some(InputEvent::Paste("# Title\n- a\nb\tc\n".to_owned()))
    );
    assert_eq!(
        decode_event(&Event::Paste(String::new())),
        Some(InputEvent::Paste(String::new())),
        "an empty paste is still one event; the editor ignores it"
    );
}

// mutant: input::normalize_csi_u_key omits the "27;6:1u" arm or Session::keyboard_enhancement_enabled returns false
// traceability: untraced #253 - F-027 CSI-u Ctrl+Shift+Esc normalization ([R1], [R2]) and Session keyboard enhancement state tracking ([R3])
#[test]
fn stop_agents_csiu_normalization_and_session_keyboard_enhancement_state() {
    let norm = super::input::normalize_csi_u_key;
    let sess_norm = super::TerminalSession::normalize_csi_u_key;
    let matched = "ctrl+shift+esc|Ctrl+Shift+Esc|  CTRL+SHIFT+ESC\n|27;6u|27;6U|27;6:1u|  27;6:1U\t|\x1b[27;6u|\x1b[27;6:1u| \x1b[27;6:1U ";
    for raw in matched.split('|') {
        assert_eq!(norm(raw), "ctrl+shift+esc", "[R1] {raw:?}");
        assert_eq!(sess_norm(raw), "ctrl+shift+esc", "[R1] {raw:?}");
    }
    let unmatched = "ctrl+s|27;5u|27;2u|27;6:3u|\x1b[27;6:3u|esc|ctrl+esc|shift+esc";
    for raw in unmatched.split('|') {
        assert_eq!(norm(raw), raw, "[R2] {raw:?}");
        assert_eq!(sess_norm(raw), raw, "[R2] {raw:?}");
    }
    assert_eq!(norm("  ctrl+s  "), "ctrl+s", "[R2]");
    assert_eq!(sess_norm("  ctrl+s  "), "ctrl+s", "[R2]");
    let mods = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let ev = Event::Key(KeyEvent::new_with_kind(KeyCode::Esc, mods, kind));
        assert_eq!(
            decode_event(&ev),
            Some(InputEvent::Key("ctrl+shift+esc".into()))
        );
    }
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Esc,
            mods,
            KeyEventKind::Release
        ))),
        None
    );
    let mut supported = Session::enter(MockDriver::new([])).unwrap();
    assert!(supported.keyboard_enhancement_enabled());
    supported.suspend().unwrap();
    assert!(!supported.keyboard_enhancement_enabled());
    supported.resume().unwrap();
    assert!(supported.keyboard_enhancement_enabled());
    supported.restore().unwrap();
    assert!(!supported.keyboard_enhancement_enabled());
    let mut unsupported = Session::enter(MockDriver::new_unsupported([])).unwrap();
    assert!(!unsupported.keyboard_enhancement_enabled());
    unsupported.restore().unwrap();
    assert!(!unsupported.keyboard_enhancement_enabled());
}

// mutant: decode_event unconditionally returns normalize_csi_u_key(&k) instead of preserving k when not "ctrl+shift+esc"
// traceability: untraced #253 - P2-2: decode_event preserves canonical whitespace characters when not a CSI-u stop sequence
#[test]
fn non_csi_u_character_events_preserve_canonical_whitespace_glyphs() {
    for ch in ['\t', '\n', '\r', '\u{000c}'] {
        let ev = Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        assert_eq!(decode_event(&ev), Some(InputEvent::Key(ch.to_string())));
    }
    let shifted_tab = Event::Key(KeyEvent::new(KeyCode::Char('\t'), KeyModifiers::SHIFT));
    assert_eq!(
        decode_event(&shifted_tab),
        Some(InputEvent::Key("\t".into()))
    );
}

// mutant: Session::engage omits self.active.push(ActiveMode::KeyboardEnhancement) before driver.enable_keyboard_enhancement() or sets keyboard_enhancement_enabled = true before enable succeeds
// traceability: untraced #253 - [R3] failed keyboard enable on resume keeps cleanup rollback in post-suspend call history without reporting enabled state
#[test]
fn failed_keyboard_enable_on_resume_does_not_report_enabled() {
    let driver = MockDriver::new([]);
    let (failures, calls) = (Rc::clone(&driver.failures), Rc::clone(&driver.calls));
    let mut session = Session::enter(driver).unwrap();
    session.suspend().unwrap();
    let after_suspend = calls.borrow().len();
    failures.borrow_mut().insert("enable-keyboard-enhancement");
    assert!(session.resume().is_err());
    let after_resume = calls.borrow().len();
    let reported = session.keyboard_enhancement_enabled();
    assert_eq!(
        session.keyboard_enhancement_state(),
        KeyboardEnhancementState::Disabled
    );
    failures.borrow_mut().clear();
    session.restore().unwrap();
    assert!(!reported);
    assert_eq!(
        &calls.borrow()[after_resume..],
        &[
            "disable-keyboard-enhancement",
            "disable-paste",
            "disable-mouse",
            "leave-alternate",
            "disable-raw",
        ]
    );
    assert_eq!(
        &calls.borrow()[after_suspend..],
        &[
            "enable-raw",
            "enter-alternate",
            "enable-mouse",
            "enable-paste",
            "supports-keyboard-enhancement",
            "enable-keyboard-enhancement",
            "disable-keyboard-enhancement",
            "disable-paste",
            "disable-mouse",
            "leave-alternate",
            "disable-raw",
        ]
    );
}

// mutant: Session::restore clears keyboard_enhancement_enabled before disable_keyboard_enhancement succeeds or reports KeyboardEnhancementState::Disabled on disable error
// traceability: untraced #253 - [R1] [R2] failed keyboard enhancement disable on suspend or drop marks state unknown and retains the enabled flag until disable succeeds
#[test]
fn failed_keyboard_disable_on_suspend_or_drop_leaves_state_unknown_and_retains_flag() {
    let driver = MockDriver::new([]);
    let (failures, calls) = (Rc::clone(&driver.failures), Rc::clone(&driver.calls));
    let mut session = Session::enter(driver).unwrap();
    assert!(session.keyboard_enhancement_enabled());
    assert_eq!(
        session.keyboard_enhancement_state(),
        KeyboardEnhancementState::Enabled
    );

    failures.borrow_mut().insert("disable-keyboard-enhancement");
    assert!(session.suspend().is_err());
    assert!(!session.is_active());
    assert!(
        session.keyboard_enhancement_enabled(),
        "flag must remain set when disable-keyboard-enhancement fails on suspend"
    );
    assert_eq!(
        session.keyboard_enhancement_state(),
        KeyboardEnhancementState::Unknown
    );

    failures.borrow_mut().clear();
    session.resume().unwrap();
    assert!(session.keyboard_enhancement_enabled());
    assert_eq!(
        session.keyboard_enhancement_state(),
        KeyboardEnhancementState::Enabled
    );

    let before_drop = calls.borrow().len();
    failures.borrow_mut().insert("disable-keyboard-enhancement");
    assert!(session.restore().is_err());
    assert_eq!(
        &calls.borrow()[before_drop..],
        &[
            "show-cursor",
            "disable-keyboard-enhancement",
            "disable-paste",
            "disable-mouse",
            "leave-alternate",
            "disable-raw",
        ]
    );
    assert!(
        session.keyboard_enhancement_enabled(),
        "flag must remain set when disable-keyboard-enhancement fails on restore/drop"
    );
    assert_eq!(
        session.keyboard_enhancement_state(),
        KeyboardEnhancementState::Unknown
    );

    failures.borrow_mut().clear();
    session.resume().unwrap();
    session.restore().unwrap();
    assert!(!session.keyboard_enhancement_enabled());
    assert_eq!(
        session.keyboard_enhancement_state(),
        KeyboardEnhancementState::Disabled
    );
}

// traceability: untraced - IMF1 (#1246) has no row in spec/traceability/features.yaml (protected path outside this slice); the release-binary witness is the evidence
// mutant: cell_pixels_from_window divides columns by width (inverted)
#[test]
fn a_window_that_reports_pixels_gives_the_pixels_of_one_cell() {
    assert_eq!(
        crate::cell_pixels_from_window(80, 24, 800, 480),
        Some((10, 20))
    );
}

// traceability: untraced - IMF1 (#1246) has no row in spec/traceability/features.yaml (protected path outside this slice); the release-binary witness is the evidence
// mutant: cell_pixels_from_window accepts a window with one zero pixel axis
#[test]
fn a_window_that_reports_no_pixels_gives_no_cell_size() {
    assert_eq!(crate::cell_pixels_from_window(80, 24, 0, 0), None);
    assert_eq!(crate::cell_pixels_from_window(80, 24, 800, 0), None);
    assert_eq!(crate::cell_pixels_from_window(80, 24, 0, 480), None);
    assert_eq!(crate::cell_pixels_from_window(0, 0, 800, 480), None);
}

fn build_plain_osc66_test_frame(row0: &str, row1: &str, row5: &str) -> Frame {
    let mut frame = Frame::blank(40, 8, AmbiguousWidth::Narrow);
    for (row, text) in [(0u16, row0), (1u16, row1), (5u16, row5)] {
        for (idx, ch) in text.chars().enumerate() {
            frame
                .set_cell(
                    CellPosition {
                        row,
                        col: u16::try_from(idx).unwrap(),
                    },
                    Cell::source(&ch.to_string(), 1),
                )
                .unwrap();
        }
    }
    frame.set_cursor(Some(CellPosition { row: 0, col: 3 }));
    frame
}

fn assert_osc66_line_diff_transitions(charged: bool) {
    use editxr_core::frame_budget::{
        AllocationCharge, ChargeKind, FrameCapacity, FrameSlotOwner, FrameView,
    };
    use editxr_core::runtime_budget::ByteBudget;

    let owner = FrameSlotOwner::new(ByteBudget::default());
    let capacity =
        FrameCapacity::checked(&[AllocationCharge::new(ChargeKind::Container, 65_536)]).unwrap();
    let mut retained = None;
    let mut renderer = super::FrameRenderer::default();

    let mut paint_step = |frame: Frame, scaled: &[crate::ScaledLine]| -> String {
        let mut out = Vec::new();
        if charged {
            let permit = owner
                .try_reserve(
                    FrameView {
                        view_id: 0,
                        projection_generation: 0,
                    },
                    capacity,
                )
                .unwrap();
            let built = permit.build(|| frame);
            let installed = owner.try_install(permit.complete(built).unwrap()).unwrap();
            renderer
                .paint_scaled(&mut out, &installed, 40, 8, scaled)
                .unwrap();
            retained = Some(installed);
        } else {
            renderer
                .paint_scaled(&mut out, &frame, 40, 8, scaled)
                .unwrap();
        }
        String::from_utf8(out).expect("UTF-8 terminal stream")
    };

    let h1 = crate::ScaledLine::for_heading(0, 0, 1, "Resize Witness", 40, 7).unwrap();
    assert_eq!((h1.scale, h1.occupied_cols), (2, 28));
    let wire1 = paint_step(
        build_plain_osc66_test_frame("Resize Witness", "Row1 covered", "Body line"),
        std::slice::from_ref(&h1),
    );
    assert!(wire1.contains("\x1b]66;s=2;Resize Witness\x1b\\"));

    let idle = paint_step(
        build_plain_osc66_test_frame("Resize Witness", "Row1 covered", "Body line"),
        std::slice::from_ref(&h1),
    );
    assert!(!idle.contains('H') && !idle.contains("\x1b]66;"));

    let row5_diff = paint_step(
        build_plain_osc66_test_frame("Resize Witness", "Row1 covered", "Body edit"),
        std::slice::from_ref(&h1),
    );
    assert!(
        row5_diff.contains("\x1b[6;")
            && !row5_diff.contains("\x1b[1;1H")
            && !row5_diff.contains("\x1b[2;1H")
            && !row5_diff.contains("\x1b[2K")
            && !row5_diff.contains("\x1b]66;")
    );

    let wire2 = paint_step(
        build_plain_osc66_test_frame("# xResize Witness", "Row1 covered", "Body edit"),
        &[],
    );
    assert!(!wire2.contains("\x1b]66;"));
    assert!(wire2.contains("\x1b[1;1H") && wire2.contains("\x1b[2K"));
    assert!(wire2.contains("# xResize Witness           "));
    assert!(wire2.contains("\x1b[2;1H") && wire2.contains("Row1 covered"));
    assert!(!wire2.contains("\x1b[6;"));

    let _ = paint_step(
        build_plain_osc66_test_frame("Resize Witness", "", "Body edit"),
        std::slice::from_ref(&h1),
    );
    let h1_short = crate::ScaledLine::for_heading(0, 0, 1, "Short", 40, 7).unwrap();
    let wire_shrunk = paint_step(
        build_plain_osc66_test_frame("Short", "", "Body edit"),
        std::slice::from_ref(&h1_short),
    );
    assert!(
        wire_shrunk.contains("\x1b[1;1H")
            && wire_shrunk.contains("\x1b[2;1H")
            && wire_shrunk.contains("\x1b[2K")
            && wire_shrunk.contains("\x1b]66;s=2;Short\x1b\\")
    );
    drop(retained);
}

// traceability: F-003 - #1271 K1: renderer line diff clears both rows of a 2x OSC 66 scaled heading when edited to raw or shrunk
// mutant: clear only row 0 (omitting row + 1 of a 2x scaled heading) or forget self.scaled across frames
#[test]
fn scaled_osc66_heading_edited_to_raw_or_shrunk_clears_both_rows_in_line_diff() {
    for charged in [false, true] {
        assert_osc66_line_diff_transitions(charged);
    }
}

fn build_sized_osc66_frame(width: u16, height: u16, top_line: &str, second_line: &str) -> Frame {
    let mut frame = Frame::blank(width, height, AmbiguousWidth::Narrow);
    for (row, text) in [(0u16, top_line), (1u16, second_line)] {
        for (idx, ch) in text.chars().take(usize::from(width)).enumerate() {
            frame
                .set_cell(
                    CellPosition {
                        row,
                        col: u16::try_from(idx).unwrap(),
                    },
                    Cell::source(&ch.to_string(), 1),
                )
                .unwrap();
        }
    }
    frame.set_cursor(Some(CellPosition { row: 2, col: 0 }));
    frame
}

fn assert_osc66_scale_change_clears_both_rows(title: &str) {
    // Fixed-viewport s=2 -> s=1 transition clears both former 2x rows.
    let mut diff_renderer = super::FrameRenderer::default();
    let short_2x = crate::ScaledLine::for_heading(0, 0, 1, "Short H1", 40, 11).unwrap();
    assert_eq!(short_2x.scale, 2);
    let mut first_out = Vec::new();
    diff_renderer
        .paint_scaled(
            &mut first_out,
            &build_sized_osc66_frame(40, 12, "Short H1", "Row1 beneath"),
            40,
            12,
            std::slice::from_ref(&short_2x),
        )
        .unwrap();
    let long_1x = crate::ScaledLine::for_heading(0, 0, 1, title, 40, 11).unwrap();
    assert_eq!(long_1x.scale, 1);
    let mut second_out = Vec::new();
    diff_renderer
        .paint_scaled(
            &mut second_out,
            &build_sized_osc66_frame(40, 12, title, "Row1 beneath"),
            40,
            12,
            std::slice::from_ref(&long_1x),
        )
        .unwrap();
    let second_wire = String::from_utf8(second_out).expect("UTF-8 terminal stream");
    assert!(
        second_wire.contains("\x1b[1;1H")
            && second_wire.contains("\x1b[2;1H")
            && second_wire.matches("\x1b[2K").count() >= 2
            && second_wire.contains("Row1 beneath")
            && second_wire.contains("\x1b]66;s=1;Visual Render Heading\x1b\\"),
        "s=2 -> s=1 diff must clear and repaint both row 0 and row 1: {second_wire:?}"
    );

    // Gutter-width transition (44x12 without gutter -> s=2; with 4-col gutter -> s=1) clears both rows.
    let mut gutter_renderer = super::FrameRenderer::default();
    let no_gutter_h1 = crate::ScaledLine::for_heading(0, 0, 1, title, 44, 11).unwrap();
    assert_eq!(no_gutter_h1.scale, 2);
    let mut g_out1 = Vec::new();
    gutter_renderer
        .paint_scaled(
            &mut g_out1,
            &build_sized_osc66_frame(44, 12, title, ""),
            44,
            12,
            std::slice::from_ref(&no_gutter_h1),
        )
        .unwrap();
    let mut g_frame2 = build_sized_osc66_frame(44, 12, title, "");
    g_frame2.set_line_numbers(4, vec![Some(1), Some(2), Some(3), Some(4)]);
    let with_gutter_h1 = crate::ScaledLine::for_heading(0, 4, 1, title, 44, 11).unwrap();
    assert_eq!(with_gutter_h1.scale, 1);
    let mut g_out2 = Vec::new();
    gutter_renderer
        .paint_scaled(
            &mut g_out2,
            &g_frame2,
            44,
            12,
            std::slice::from_ref(&with_gutter_h1),
        )
        .unwrap();
    let g_wire2 = String::from_utf8(g_out2).expect("UTF-8 terminal stream");
    assert!(
        g_wire2.contains("\x1b[1;1H")
            && g_wire2.contains("\x1b[2;1H")
            && g_wire2.matches("\x1b[2K").count() >= 2
            && g_wire2.contains("\x1b]66;s=1;Visual Render Heading\x1b\\"),
        "gutter toggle dropping s=2 -> s=1 must still clear both former 2x rows: {g_wire2:?}"
    );
}

// traceability: F-003 - #391 K2: renderer emits full H1 at s=1 on 40 cols, s=2 on 80/120 cols, clips 1x overflow at cluster boundary, and clears both rows on scale transitions
// mutant: truncate at s=2 on 40 cols ('Visual Render Headin') instead of falling back to s=1, omit 1x cluster clipping, or drop self.painter.scaled across gutter-width invalidation
#[test]
fn scaled_h1_heading_falls_back_to_1x_at_40_cols_keeps_2x_at_80_and_120_and_clears_both_rows_on_scale_change(
) {
    let title = "Visual Render Heading";
    for (width, height, expected_seq) in [
        (40u16, 12u16, "\x1b]66;s=1;Visual Render Heading\x1b\\"),
        (80u16, 24u16, "\x1b]66;s=2;Visual Render Heading\x1b\\"),
        (120u16, 40u16, "\x1b]66;s=2;Visual Render Heading\x1b\\"),
    ] {
        let mut renderer = super::FrameRenderer::default();
        let h1 = crate::ScaledLine::for_heading(0, 0, 1, title, width, height - 1).unwrap();
        let frame = build_sized_osc66_frame(width, height, title, "");
        let mut out = Vec::new();
        renderer
            .paint_scaled(&mut out, &frame, width, height, std::slice::from_ref(&h1))
            .unwrap();
        let wire = String::from_utf8(out).expect("UTF-8 terminal stream");
        assert!(
            wire.contains(expected_seq),
            "at {width}x{height} expected {expected_seq:?}, got {wire:?}"
        );
    }

    // Pre-built s=2 ScaledLine painted into 40x12 also falls back to s=1 with full text.
    let prebuilt_80 = crate::ScaledLine::for_heading(0, 0, 1, title, 80, 23).unwrap();
    let mut clip_renderer = super::FrameRenderer::default();
    let mut clip_out = Vec::new();
    clip_renderer
        .paint_scaled(
            &mut clip_out,
            &build_sized_osc66_frame(40, 12, title, ""),
            40,
            12,
            std::slice::from_ref(&prebuilt_80),
        )
        .unwrap();
    assert!(String::from_utf8(clip_out)
        .unwrap()
        .contains("\x1b]66;s=1;Visual Render Heading\x1b\\"));

    // Title wider than 40 cols even at 1x clips at a whole cluster boundary (`s=1`).
    let over_1x = crate::ScaledLine::for_heading(
        0,
        0,
        1,
        "012345678901234567890123456789012345678界Z",
        40,
        11,
    )
    .unwrap();
    assert_eq!(
        (over_1x.scale, over_1x.occupied_cols, over_1x.text.as_str()),
        (1, 39, "012345678901234567890123456789012345678")
    );

    assert_osc66_scale_change_clears_both_rows(title);
}
