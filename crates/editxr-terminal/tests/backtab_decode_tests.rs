//! B13-06: physical `BackTab` modifier canonicalization through public `decode_event`.
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_terminal::decode_event;

fn key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> Option<InputEvent> {
    decode_event(&Event::Key(KeyEvent::new_with_kind(code, modifiers, kind)))
}

fn named(name: &str) -> InputEvent {
    InputEvent::Key(name.to_owned())
}

// traceability: untraced - B13-06-01 sole-SHIFT physical BackTab Press (EX-253 post-v1).
// mutant: retain the redundant SHIFT prefix on BackTab.
#[test]
fn sole_shift_backtab_press_matches_bare_backtab() {
    assert_eq!(
        key(KeyCode::BackTab, KeyModifiers::SHIFT, KeyEventKind::Press),
        Some(named("backtab"))
    );
    assert_eq!(
        key(KeyCode::BackTab, KeyModifiers::NONE, KeyEventKind::Press),
        Some(named("backtab"))
    );
}

// traceability: untraced - B13-06-01 sole-SHIFT physical BackTab Repeat (EX-253 post-v1).
// mutant: retain the redundant SHIFT prefix on BackTab.
#[test]
fn sole_shift_backtab_repeat_matches_bare_backtab() {
    assert_eq!(
        key(KeyCode::BackTab, KeyModifiers::SHIFT, KeyEventKind::Repeat),
        Some(named("backtab"))
    );
    assert_eq!(
        key(KeyCode::BackTab, KeyModifiers::NONE, KeyEventKind::Repeat),
        Some(named("backtab"))
    );
}

// traceability: untraced - B13-06-02 preserve ordinary Tab and all CTRL/ALT BackTab combinations (EX-253 post-v1).
// mutant: suppress SHIFT on ordinary Tab or combined-modifier BackTab.
#[test]
fn tab_and_combined_backtab_keep_existing_modifier_spellings() {
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        assert_eq!(
            key(KeyCode::Tab, KeyModifiers::NONE, kind),
            Some(named("tab"))
        );
        assert_eq!(
            key(KeyCode::Tab, KeyModifiers::SHIFT, kind),
            Some(named("shift+tab"))
        );
        for (mods, expected) in [
            (KeyModifiers::CONTROL, "ctrl+backtab"),
            (KeyModifiers::ALT, "alt+backtab"),
            (
                KeyModifiers::CONTROL | KeyModifiers::ALT,
                "ctrl+alt+backtab",
            ),
            (
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
                "ctrl+shift+backtab",
            ),
            (KeyModifiers::ALT | KeyModifiers::SHIFT, "alt+shift+backtab"),
            (
                KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT,
                "ctrl+alt+shift+backtab",
            ),
        ] {
            assert_eq!(
                key(KeyCode::BackTab, mods, kind),
                Some(named(expected)),
                "{mods:?} {kind:?}"
            );
        }
        assert_eq!(
            key(
                KeyCode::BackTab,
                KeyModifiers::SUPER | KeyModifiers::SHIFT,
                kind,
            ),
            None,
            "{:?} {kind:?}",
            KeyModifiers::SUPER | KeyModifiers::SHIFT
        );
    }
}

// traceability: untraced - B13-06-03 Release remains ignored across bare/shifted/combined BackTab and Tab (EX-253 post-v1).
// mutant: accept Release events in decode_event.
#[test]
fn backtab_and_tab_release_events_remain_ignored() {
    for code in [KeyCode::BackTab, KeyCode::Tab] {
        for mods in [
            KeyModifiers::NONE,
            KeyModifiers::SHIFT,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ] {
            assert_eq!(key(code, mods, KeyEventKind::Release), None);
        }
    }
}

// traceability: untraced - B13-06-03 preserve shifted printable/navigation, Enter/Esc, paste and resize (EX-253 post-v1).
#[test]
fn unrelated_glyph_navigation_and_nonkey_events_are_unchanged() {
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        for (code, mods, expected) in [
            (KeyCode::Char('X'), KeyModifiers::SHIFT, "X"),
            (KeyCode::Char('?'), KeyModifiers::SHIFT, "?"),
            (KeyCode::Char('界'), KeyModifiers::SHIFT, "界"),
            (
                KeyCode::Char('S'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
                "ctrl+shift+s",
            ),
            (KeyCode::Left, KeyModifiers::SHIFT, "shift+left"),
            (KeyCode::Up, KeyModifiers::SHIFT, "shift+up"),
            (KeyCode::Enter, KeyModifiers::NONE, "enter"),
            (KeyCode::Enter, KeyModifiers::SHIFT, "shift+enter"),
            (KeyCode::Esc, KeyModifiers::NONE, "esc"),
            (KeyCode::Esc, KeyModifiers::SHIFT, "shift+esc"),
        ] {
            assert_eq!(key(code, mods, kind), Some(named(expected)));
            assert_eq!(key(code, mods, KeyEventKind::Release), None);
        }
    }
    assert_eq!(
        decode_event(&Event::Paste("界\r\ne\r".into())),
        Some(InputEvent::Paste("界\ne\n".into()))
    );
    assert_eq!(
        decode_event(&Event::Resize(1, 3)),
        Some(InputEvent::Resize {
            columns: 1,
            rows: 3
        })
    );
}
