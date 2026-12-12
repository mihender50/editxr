//! Conversion from backend events to stable core input values.

use std::io;

use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use editxr_core::command::{InputEvent, MouseInput};

/// Wait for one terminal event and normalize it for the single-writer core.
///
/// Events outside the minimum keyboard/resize surface are ignored rather than
/// smuggled through an unstable string representation.
///
/// # Errors
///
/// Returns the backend read error when Crossterm cannot obtain the next event.
pub fn read_input() -> io::Result<Option<InputEvent>> {
    event::read().map(|event| decode_event(&event))
}

/// Check if an input event is available within the given timeout.
///
/// # Errors
///
/// Returns an I/O error if polling the event stream fails.
pub fn poll_input(timeout: std::time::Duration) -> io::Result<bool> {
    event::poll(timeout)
}

/// Normalize one Crossterm event into the backend-independent core vocabulary.
///
/// Key-release events are deliberately ignored. Press and repeat events both
/// represent user input; accepting repeats is what makes held navigation keys
/// responsive. Mouse events decode to canonical [`MouseInput`] positions and ranges.
#[must_use]
pub fn decode_event(event: &Event) -> Option<InputEvent> {
    match event {
        Event::Key(key) if key.kind != KeyEventKind::Release => {
            canonical_key(*key).map(|k| match normalize_csi_u_key(&k) {
                "ctrl+shift+esc" => InputEvent::Key("ctrl+shift+esc".to_owned()),
                _ => InputEvent::Key(k),
            })
        }
        Event::Mouse(mouse) => decode_mouse(*mouse),
        // ADR-036: one event per paste, never per-character keys.
        Event::Paste(text) => Some(InputEvent::Paste(normalize_paste_newlines(text))),
        Event::Resize(columns, rows) => Some(InputEvent::Resize {
            columns: *columns,
            rows: *rows,
        }),
        _ => None,
    }
}

/// CR LF and a lone CR become LF (ADR-036): terminals send Enter as CR inside a
/// bracketed paste, and the document's newline is the LF `insert_newline`
/// inserts. No other byte is altered.
fn normalize_paste_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn decode_mouse(mouse: MouseEvent) -> Option<InputEvent> {
    let row = usize::from(mouse.row);
    let col = usize::from(mouse.column);
    let input = match mouse.kind {
        // Alt alone is the insert gesture (F-055-EVT-12). Any other modifier set
        // stays a plain click, so Shift or Ctrl click does not change meaning.
        MouseEventKind::Down(MouseButton::Left) if mouse.modifiers == KeyModifiers::ALT => {
            MouseInput::InsertImage { row, col }
        }
        MouseEventKind::Down(MouseButton::Left) => MouseInput::CursorPosition { row, col },
        MouseEventKind::Down(MouseButton::Right) => MouseInput::RightClick { row, col },
        MouseEventKind::Drag(MouseButton::Left) => MouseInput::SelectionRange {
            start_row: row,
            start_col: col,
            end_row: row,
            end_col: col,
        },
        MouseEventKind::ScrollDown => MouseInput::ViewportScroll { lines: 3 },
        MouseEventKind::ScrollUp => MouseInput::ViewportScroll { lines: -3 },
        _ => return None,
    };
    Some(InputEvent::Mouse(input))
}

fn canonical_key(key: KeyEvent) -> Option<String> {
    let supported_modifiers = KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT;
    if (key.modifiers.bits() & !supported_modifiers.bits()) != 0 {
        return None;
    }
    let code = match key.code {
        KeyCode::Backspace => "backspace".to_owned(),
        KeyCode::Enter => "enter".to_owned(),
        KeyCode::Left => "left".to_owned(),
        KeyCode::Right => "right".to_owned(),
        KeyCode::Up => "up".to_owned(),
        KeyCode::Down => "down".to_owned(),
        KeyCode::Home => "home".to_owned(),
        KeyCode::End => "end".to_owned(),
        KeyCode::PageUp => "page-up".to_owned(),
        KeyCode::PageDown => "page-down".to_owned(),
        KeyCode::Tab => "tab".to_owned(),
        KeyCode::BackTab => "backtab".to_owned(),
        KeyCode::Delete => "delete".to_owned(),
        KeyCode::Insert => "insert".to_owned(),
        KeyCode::F(number) => format!("f{number}"),
        KeyCode::Char(' ') => "space".to_owned(),
        KeyCode::Char(character) => {
            if key.modifiers.contains(KeyModifiers::CONTROL) && character.is_ascii() {
                character.to_ascii_lowercase().to_string()
            } else {
                character.to_string()
            }
        }
        KeyCode::Null => "null".to_owned(),
        KeyCode::Esc => "esc".to_owned(),
        _ => return None,
    };

    let mut parts = Vec::with_capacity(4);
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        parts.push("ctrl");
    }
    if key.modifiers.contains(KeyModifiers::ALT) {
        parts.push("alt");
    }
    let shift_is_backtab = key.code == KeyCode::BackTab && key.modifiers == KeyModifiers::SHIFT;
    if key.modifiers.contains(KeyModifiers::SHIFT) && !shift_is_the_glyph(key) && !shift_is_backtab
    {
        parts.push("shift");
    }
    parts.push(&code);
    Some(parts.join("+"))
}

/// Whether SHIFT is already expressed by the character itself.
///
/// Crossterm resolves the shift before we see it: a capital arrives as
/// `Char('X')`, not `Char('x')` with a modifier still to apply. Naming that
/// `"shift+X"` repeats in the modifier what the glyph already says, and the
/// repetition is not free -- `handle_editor_key`'s insert arm is
/// `other if !other.contains('+')`, so `"shift+X"` fell through to `_ => {}`
/// and **the editor could not type a capital letter, a `?` or a `"` at all**.
/// That was true on main as well; it was found by an acceptance check whose
/// first version typed `X` and therefore measured nothing.
///
/// The condition is deliberately narrow, because both halves matter:
///
/// * only a `Char`, so `shift+tab` stays a command and `shift+up` /
///   `shift+down` / `shift+left` / `shift+right` stay the selection keys the
///   reducer matches by name;
/// * only when SHIFT is the **sole** modifier, so `ctrl+shift+s` keeps both
///   of its names -- a Save As that silently became a Save would be a far
///   worse bug than the one being fixed.
fn shift_is_the_glyph(key: KeyEvent) -> bool {
    matches!(key.code, KeyCode::Char(_)) && key.modifiers == KeyModifiers::SHIFT
}

/// Normalizes CSI-u encodings of `Ctrl+Shift+Esc` (`27;6u` and `27;6:1u`,
/// with or without the leading `ESC [`, case-insensitively and ignoring
/// surrounding ASCII whitespace) into `"ctrl+shift+esc"` (#253).
#[must_use]
pub fn normalize_csi_u_key(key: &str) -> &str {
    let trimmed = key.trim_ascii();
    let payload = trimmed.strip_prefix("\x1b[").unwrap_or(trimmed);
    if trimmed.eq_ignore_ascii_case("ctrl+shift+esc")
        || payload.eq_ignore_ascii_case("27;6u")
        || payload.eq_ignore_ascii_case("27;6:1u")
    {
        "ctrl+shift+esc"
    } else {
        trimmed
    }
}
