//! R1190-253-UMR-01..02 (`r1190-253-terminal-unsupported-modifier-refusal`):
//! Reject keyboard `Press` and `Repeat` events carrying `SUPER`, `HYPER`,
//! `META`, or any raw `KeyModifiers` bit outside `CONTROL | ALT | SHIFT` at the
//! `decode_event` normalization boundary rather than silently downgrading them
//! to a supported chord, while keeping `KeyEventState` separate and preserving
//! the full supported `CONTROL | ALT | SHIFT` vocabulary and `Release` refusal.

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use editxr_core::command::{InputEvent, MouseInput};
use editxr_terminal::decode_event;

fn key_with_state(
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
    state: KeyEventState,
) -> Option<InputEvent> {
    decode_event(&Event::Key(KeyEvent {
        code,
        modifiers,
        kind,
        state,
    }))
}

fn named(name: &str) -> InputEvent {
    InputEvent::Key(name.to_owned())
}

// mutant: crates/editxr-terminal/src/input.rs::canonical_key (M1 removing the unsupported-modifier guard causes umr_01_unsupported_bits_refuse_press_repeat to receive downgraded Some(InputEvent::Key(...)) instead of None).
// traceability: untraced - R1190-253-UMR-01 (#253) decode_event returns None for keyboard Press and Repeat events carrying SUPER, HYPER, META, or any raw modifier bit outside CONTROL|ALT|SHIFT across all key codes and KeyEventState values.
#[test]
fn umr_01_unsupported_bits_refuse_press_repeat() {
    let raw_bit_6 = KeyModifiers::from_bits_retain(0b0100_0000);
    let raw_bit_7 = KeyModifiers::from_bits_retain(0b1000_0000);
    let unsupported_modifier_sets = [
        KeyModifiers::SUPER,
        KeyModifiers::HYPER,
        KeyModifiers::META,
        KeyModifiers::SUPER | KeyModifiers::HYPER,
        KeyModifiers::SUPER | KeyModifiers::META,
        KeyModifiers::HYPER | KeyModifiers::META,
        KeyModifiers::SUPER | KeyModifiers::HYPER | KeyModifiers::META,
        raw_bit_6,
        raw_bit_7,
        KeyModifiers::CONTROL | KeyModifiers::SUPER,
        KeyModifiers::CONTROL | KeyModifiers::HYPER,
        KeyModifiers::CONTROL | KeyModifiers::META,
        KeyModifiers::CONTROL | raw_bit_6,
        KeyModifiers::ALT | KeyModifiers::SUPER,
        KeyModifiers::ALT | KeyModifiers::HYPER,
        KeyModifiers::ALT | KeyModifiers::META,
        KeyModifiers::SHIFT | KeyModifiers::SUPER,
        KeyModifiers::SHIFT | KeyModifiers::HYPER,
        KeyModifiers::SHIFT | KeyModifiers::META,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT | KeyModifiers::SUPER,
        KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT | KeyModifiers::META,
    ];
    let codes = [
        KeyCode::Char('q'),
        KeyCode::Char('Q'),
        KeyCode::Char('x'),
        KeyCode::Char('X'),
        KeyCode::Char('s'),
        KeyCode::Char('c'),
        KeyCode::Char('y'),
        KeyCode::Char(' '),
        KeyCode::Char('+'),
        KeyCode::Char('界'),
        KeyCode::Enter,
        KeyCode::Tab,
        KeyCode::BackTab,
        KeyCode::Esc,
        KeyCode::Backspace,
        KeyCode::Delete,
        KeyCode::Up,
        KeyCode::Left,
        KeyCode::Home,
        KeyCode::PageUp,
        KeyCode::F(2),
    ];

    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        for state in [
            KeyEventState::NONE,
            KeyEventState::CAPS_LOCK | KeyEventState::NUM_LOCK,
        ] {
            for modifiers in unsupported_modifier_sets {
                for code in codes {
                    assert_eq!(
                        key_with_state(code, modifiers, kind, state),
                        None,
                        "unsupported modifier set {modifiers:?} on {code:?} ({kind:?}, {state:?}) must decode to None"
                    );
                }
            }
        }
    }
}

// mutant: crates/editxr-terminal/src/input.rs::canonical_key (M3 rejecting all nonempty modifiers causes umr_02_supported_vocabulary_and_release_controls supported Ctrl/Alt/Shift controls to fail with None).
// traceability: untraced - R1190-253-UMR-02 (#253) decode_event retains exact canonical names when only supported modifiers (NONE/CONTROL/ALT/SHIFT) are present, preserves KeyEventState independence, keeps Release as None, and preserves mouse/paste/resize decoding.
#[test]
fn umr_02_supported_vocabulary_and_release_controls() {
    let cases = [
        (KeyCode::Char('x'), KeyModifiers::NONE, "x"),
        (KeyCode::Char('X'), KeyModifiers::SHIFT, "X"),
        (KeyCode::Char('?'), KeyModifiers::SHIFT, "?"),
        (KeyCode::Char('+'), KeyModifiers::NONE, "+"),
        (KeyCode::Char('+'), KeyModifiers::SHIFT, "+"),
        (KeyCode::Char(' '), KeyModifiers::NONE, "space"),
        (KeyCode::Char(' '), KeyModifiers::SHIFT, "space"),
        (KeyCode::Char('界'), KeyModifiers::NONE, "界"),
        (KeyCode::Char('界'), KeyModifiers::SHIFT, "界"),
        (KeyCode::Char('q'), KeyModifiers::CONTROL, "ctrl+q"),
        (KeyCode::Char('Q'), KeyModifiers::CONTROL, "ctrl+q"),
        (
            KeyCode::Char('S'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            "ctrl+shift+s",
        ),
        (KeyCode::Char('x'), KeyModifiers::ALT, "alt+x"),
        (
            KeyCode::Char('X'),
            KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT,
            "ctrl+alt+shift+x",
        ),
        (KeyCode::Char(' '), KeyModifiers::CONTROL, "ctrl+space"),
        (KeyCode::Char('+'), KeyModifiers::CONTROL, "ctrl++"),
        (
            KeyCode::Esc,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            "ctrl+shift+esc",
        ),
        (KeyCode::BackTab, KeyModifiers::NONE, "backtab"),
        (KeyCode::BackTab, KeyModifiers::SHIFT, "backtab"),
        (KeyCode::BackTab, KeyModifiers::CONTROL, "ctrl+backtab"),
        (
            KeyCode::BackTab,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            "ctrl+shift+backtab",
        ),
        (
            KeyCode::BackTab,
            KeyModifiers::ALT | KeyModifiers::SHIFT,
            "alt+shift+backtab",
        ),
        (KeyCode::Tab, KeyModifiers::NONE, "tab"),
        (KeyCode::Tab, KeyModifiers::SHIFT, "shift+tab"),
        (KeyCode::Up, KeyModifiers::SHIFT, "shift+up"),
        (
            KeyCode::Left,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            "ctrl+shift+left",
        ),
        (KeyCode::Enter, KeyModifiers::NONE, "enter"),
        (KeyCode::Backspace, KeyModifiers::NONE, "backspace"),
    ];

    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        for state in [
            KeyEventState::NONE,
            KeyEventState::CAPS_LOCK | KeyEventState::NUM_LOCK,
        ] {
            for (code, modifiers, expected) in cases {
                assert_eq!(
                    key_with_state(code, modifiers, kind, state),
                    Some(named(expected)),
                    "supported key {code:?} {modifiers:?} ({kind:?}, {state:?}) must retain canonical name {expected:?}"
                );
                assert_eq!(
                    key_with_state(code, modifiers, KeyEventKind::Release, state),
                    None,
                    "Release event for {code:?} {modifiers:?} must remain None"
                );
            }
        }
    }

    assert_non_keyboard_and_release_controls();
}

fn assert_non_keyboard_and_release_controls() {
    for modifiers in [
        KeyModifiers::SUPER,
        KeyModifiers::CONTROL | KeyModifiers::SUPER,
        KeyModifiers::META,
    ] {
        assert_eq!(
            key_with_state(
                KeyCode::Char('q'),
                modifiers,
                KeyEventKind::Release,
                KeyEventState::NONE,
            ),
            None
        );
    }

    assert_eq!(
        decode_event(&Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 4,
            row: 2,
            modifiers: KeyModifiers::SUPER,
        })),
        Some(InputEvent::Mouse(MouseInput::CursorPosition {
            row: 2,
            col: 4,
        })),
        "mouse modifier policy must remain unchanged"
    );
    assert_eq!(
        decode_event(&Event::Paste("界\r\ne\u{301}\r".into())),
        Some(InputEvent::Paste("界\ne\u{301}\n".into()))
    );
    assert_eq!(
        decode_event(&Event::Resize(80, 24)),
        Some(InputEvent::Resize {
            columns: 80,
            rows: 24,
        })
    );
}
