//! F-035 Save As: which key opens it, and what each key means once it is open.
//!
//! The Save As *machinery* already existed and is not duplicated here:
//! [`crate::state::SaveAsModal`] is the state, [`crate::command::SaveAsChoice`]
//! is the decision, and [`crate::reducer::reduce`] already mints a fresh
//! [`crate::state::PathKey`] on confirm. What was missing was smaller: nothing a
//! user could press opened it. The #108 audit records F-035 as witnessed at
//! library level with `REACH: NO` and the note "no keybinding".
//!
//! # Why this is a module and not two `match` arms
//!
//! Same reason as [`crate::exit`] and [`crate::history`]. The editor does not
//! call the reducer, so a key bound in one is absent from the other, and the
//! reducer's own modal arm handled exactly one key (`esc`) while an interactive
//! prompt needs typing, backspace and confirm as well. Writing that twice would
//! let the two keymaps drift with nothing forcing the second edit, which is
//! issue #108 in the input layer.
//!
//! So the table lives here and both callers ask it. Each still reaches the
//! filesystem its own way, as `exit.rs`'s `SaveThenClose` does: the reducer emits
//! an effect for a worker, the editor writes synchronously through its session.
//!
//! # The key is the spec's
//!
//! `docs/design/editxr-e2e-architecture-spec-v3.0-zero-known-ambiguity.md`
//! line 7624 fixes it: "Default keys: Ctrl+S Save; **Ctrl+Shift+S Save As**;
//! Ctrl+Q Quit; Ctrl+Z Undo; Ctrl+Y Redo". The same line that fixed undo's keys.
//!
//! # What this module does NOT decide
//!
//! Whether a Save As may land on a path that already exists. The v3 spec's prose
//! is silent: its "Overwrite Disk" choice belongs to the F-014 dirty-conflict
//! modal, and "never overwrite disk automatically" is §17.2 about startup
//! recovery records. Neither is this. The answer is already implemented one layer
//! down, in `editxr_fs::save::Expected::New`, whose own contract is that the path
//! "must still not exist" and the save "refuses if something is there, so a
//! 'save as' cannot clobber a file the user never opened". Callers pass that
//! expectation; this table never decides it.

/// What a key asks of Save As when no prompt is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveAsIntent {
    /// Open the destination prompt.
    Open,
}

/// One step of the Save As prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveAsStep {
    /// Accept the destination as typed.
    Confirm,
    /// Abandon Save As. Nothing is written.
    Cancel,
    /// Replace the typed destination with this text.
    Edit(String),
    /// The key means nothing here; hold the prompt and do nothing.
    Ignore,
}

/// Maps a key to a Save As intent, or `None` when it is not the Save As key.
#[must_use]
pub fn save_as_intent_for_key(key: &str) -> Option<SaveAsIntent> {
    match key {
        "ctrl+shift+s" => Some(SaveAsIntent::Open),
        _ => None,
    }
}

/// One step of the open prompt, as a pure function of the key and what has been
/// typed so far.
///
/// `typed` is the destination the user has entered. The returned [`SaveAsStep`]
/// never carries a filesystem decision: `Confirm` says the user accepted what
/// they typed, and the caller decides what writing it means.
#[must_use]
pub fn prompt_step_for_key(key: &str, typed: &str) -> SaveAsStep {
    match key {
        "esc" => SaveAsStep::Cancel,
        "enter" => SaveAsStep::Confirm,
        "ctrl+u" => SaveAsStep::Edit(String::new()),
        "backspace" => {
            let mut next = typed.to_owned();
            next.truncate(crate::markdown_projection::prev_cluster_boundary(
                typed,
                typed.len(),
            ));
            SaveAsStep::Edit(next)
        }
        // The Space key is named `space`, which is five characters long, so
        // the one-character arm below turned it away (EX-253 F2d/F2e).
        "space" => SaveAsStep::Edit(format!("{typed} ")),
        // A single printable character extends the destination. Anything longer is
        // a named key (arrows, function keys, chords) and must not be typed into a
        // path: that is how a modal silently eats navigation.
        other if other.chars().count() == 1 && !other.chars().any(char::is_control) => {
            SaveAsStep::Edit(format!("{typed}{other}"))
        }
        _ => SaveAsStep::Ignore,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // traceability: F-035 - the spec's Save As key maps, and no other key opens it.
    #[test]
    fn only_the_spec_save_as_key_opens_the_prompt() {
        assert_eq!(
            save_as_intent_for_key("ctrl+shift+s"),
            Some(SaveAsIntent::Open)
        );
        for other in ["ctrl+s", "ctrl+q", "ctrl+z", "s", "shift+s", "esc", ""] {
            assert_eq!(
                save_as_intent_for_key(other),
                None,
                "{other} must not open it"
            );
        }
    }

    // traceability: F-035 - esc cancels and enter confirms, distinctly. A prompt where
    // both did the same thing would lose work on a mistyped key.
    #[test]
    fn cancel_and_confirm_are_distinct() {
        assert_eq!(prompt_step_for_key("esc", "/tmp/x.md"), SaveAsStep::Cancel);
        assert_eq!(
            prompt_step_for_key("enter", "/tmp/x.md"),
            SaveAsStep::Confirm
        );
    }

    // traceability: F-035 - typing extends the destination and backspace shortens it.
    #[test]
    fn typing_and_backspace_edit_the_destination() {
        assert_eq!(
            prompt_step_for_key("a", "/tm"),
            SaveAsStep::Edit("/tma".to_owned())
        );
        assert_eq!(
            prompt_step_for_key("/", ""),
            SaveAsStep::Edit("/".to_owned())
        );
        assert_eq!(
            prompt_step_for_key("backspace", "/tmp"),
            SaveAsStep::Edit("/tm".to_owned())
        );
        // Backspace on an empty destination is not an error and not a cancel.
        assert_eq!(
            prompt_step_for_key("backspace", ""),
            SaveAsStep::Edit(String::new())
        );
    }

    // traceability: F-035-EVT-01 - the Space key (named `space`) and a plus both extend the destination.
    #[test]
    fn space_and_plus_extend_the_destination() {
        assert_eq!(
            prompt_step_for_key("space", "/tmp/a"),
            SaveAsStep::Edit("/tmp/a ".to_owned())
        );
        assert_eq!(
            prompt_step_for_key("+", "/tmp/a"),
            SaveAsStep::Edit("/tmp/a+".to_owned())
        );
    }

    // traceability: F-035 - a named key is never typed into the path. Without this a
    // prompt swallows navigation and writes "up" into a filename.
    #[test]
    fn named_keys_are_ignored_rather_than_typed() {
        for key in [
            "up", "down", "left", "right", "pageup", "f1", "ctrl+s", "tab",
        ] {
            assert_eq!(
                prompt_step_for_key(key, "/tmp/x"),
                SaveAsStep::Ignore,
                "{key} must not become part of the path"
            );
        }
    }
}
