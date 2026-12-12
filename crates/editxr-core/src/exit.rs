//! F-034 Close / Quit / Dirty Exit: the exit state machine, in one place.
//!
//! The dirty-exit contract is short and entirely about not losing work: a quit
//! request on a clean buffer closes, a quit request on a dirty one raises a
//! prompt, Discard is never preselected, Discard needs a second explicit
//! confirmation, and Cancel resumes editing. The annex fixture
//! `spec/gherkin/annex/dirty-quit.feature` is normative for all of it.
//!
//! # Why this is a module and not two `match` arms
//!
//! Until this module existed the contract was implemented once, inside
//! [`crate::reducer::reduce`], and the interactive editor — which never calls
//! the reducer — had its own quit path that skipped the whole thing and exited
//! on the next loop iteration (issue #107). The behaviour was implemented,
//! tested, and unreachable.
//!
//! Reimplementing it a second time in the editor would have made the same
//! divergence permanent. So the decision table lives here, the reducer
//! delegates to it, the editor delegates to it, and a change to the contract
//! is a change in one place. That is also what F-034-UBI-01's "without
//! bypassing … the single-writer reducer" asks for at the granularity this
//! binary can currently honour: the editor does not yet route its edits through
//! `reduce`, but it no longer invents its own exit rules.
//!
//! Everything here is a pure function of a phase and a choice. No state is
//! owned, so neither caller can drift from the other by holding it differently.

use crate::command::ModalChoice;
use crate::state::{DirtyExit, ExitPhase};

/// Resolves a quit request into the phase it lands in.
///
/// `closes_clean` is the caller's judgement that nothing would be lost by
/// closing now: at minimum a clean buffer, and for the reducer also no write in
/// flight and a verified path. When it is false the answer is a prompt, never
/// an exit — that is the whole of issue #107.
#[must_use]
pub const fn quit_decision(closes_clean: bool) -> ExitPhase {
    if closes_clean {
        ExitPhase::ClosingClean
    } else {
        ExitPhase::DirtyExit(DirtyExit::Prompt)
    }
}

/// One step of the dirty-exit modal.
///
/// The save branch is not a phase because saving is an external effect, and the
/// two callers reach disk differently: the reducer emits an
/// [`crate::effect::Effect::WriteFile`] for a worker, the interactive editor
/// writes synchronously through its session. Both must then close only if the
/// write actually left the buffer clean, which is why this variant carries the
/// obligation rather than a destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirtyExitStep {
    /// Adopt this phase. No external effect is owed.
    Phase(ExitPhase),
    /// Save the newest revision, then close only if the buffer came out clean.
    SaveThenClose,
    /// The choice is not legal in this substate; report and hold the phase.
    Invalid,
}

/// Applies a modal choice to a dirty-exit substate.
///
/// Cancel is legal from every substate — a user who has started down the
/// discard path can always back out. Nothing else is: in particular
/// `ConfirmDiscard` from [`DirtyExit::Prompt`] is rejected, so a single
/// mis-sent confirmation cannot skip the destructive gate.
#[must_use]
pub const fn apply_modal_choice(substate: DirtyExit, choice: ModalChoice) -> DirtyExitStep {
    match (substate, choice) {
        (_, ModalChoice::Cancel) => DirtyExitStep::Phase(ExitPhase::Editing),
        (DirtyExit::Prompt, ModalChoice::SaveAndExit) => DirtyExitStep::SaveThenClose,
        (DirtyExit::Prompt, ModalChoice::Discard) => {
            DirtyExitStep::Phase(ExitPhase::DirtyExit(DirtyExit::DiscardConfirm))
        }
        (DirtyExit::DiscardConfirm, ModalChoice::ConfirmDiscard) => {
            DirtyExitStep::Phase(ExitPhase::DirtyExit(DirtyExit::DiscardRequested))
        }
        _ => DirtyExitStep::Invalid,
    }
}

/// Maps a keypress to the choice it makes, if any.
///
/// `key` is expected lowercase, as the reducer's key dispatch already
/// normalises it.
///
/// Two deliberate omissions:
///
/// - **`esc` cancels; it never quits and never confirms.** It is the dismiss
///   key everywhere else in this codebase — it closes the conflict modal, the
///   Save As modal, the context menu, the command palette and the intent prompt
///   — and the one place it also meant "exit the editor" is the bug this module
///   was written for.
/// - **`d` does not confirm a discard.** Requiring `y` means a fast `d`,`d`
///   cannot destroy unsaved work with one key repeated twice, which is what
///   [`DirtyExit::DiscardConfirm`]'s "explicit destructive confirmation" is for.
///
/// Substates that are waiting on something other than the user —
/// [`DirtyExit::SaveExitPending`] and [`DirtyExit::DiscardRequested`] — take no
/// keys at all.
#[must_use]
pub fn modal_choice_for_key(substate: DirtyExit, key: &str) -> Option<ModalChoice> {
    match substate {
        DirtyExit::Prompt => match key {
            "s" => Some(ModalChoice::SaveAndExit),
            "d" => Some(ModalChoice::Discard),
            "c" | "esc" | "ctrl+c" => Some(ModalChoice::Cancel),
            _ => None,
        },
        DirtyExit::DiscardConfirm => match key {
            "y" => Some(ModalChoice::ConfirmDiscard),
            "n" | "c" | "esc" | "ctrl+c" => Some(ModalChoice::Cancel),
            _ => None,
        },
        DirtyExit::SaveExitPending | DirtyExit::DiscardRequested => None,
    }
}

/// Whether an interactive loop must stop on this phase.
///
/// Exactly two phases close: a clean close, and a discard the user confirmed.
/// A dirty buffer cannot reach either without a decision passing through
/// [`apply_modal_choice`], which is the property the regression test for issue
/// #107 pins.
#[must_use]
pub const fn is_closing(phase: ExitPhase) -> bool {
    matches!(
        phase,
        ExitPhase::ClosingClean | ExitPhase::DirtyExit(DirtyExit::DiscardRequested)
    )
}

/// Whether a dirty-exit modal is currently asking the user something.
#[must_use]
pub const fn is_prompting(phase: ExitPhase) -> bool {
    matches!(
        phase,
        ExitPhase::DirtyExit(DirtyExit::Prompt | DirtyExit::DiscardConfirm)
    )
}

/// The lines of the dirty-exit modal, for whoever is drawing it.
///
/// One implementation so that "Discard shall not be preselected" is a property
/// of the text, not of each renderer's good intentions: no line carries a
/// selection marker and the prompt says outright that nothing is chosen yet.
///
/// Returns an empty vector for the two substates that are not asking anything.
#[must_use]
pub fn dirty_exit_prompt_lines(file_name: &str, substate: DirtyExit) -> Vec<String> {
    // The caller renders into a centred box of `width - 4` columns and clips
    // each line to it, so a long path would push the choices out of view. The
    // bound is applied here, once, rather than hoped for at each renderer. 38
    // columns keeps the longest wrapper below 76 — an 80-column terminal, the
    // narrowest one worth designing for.
    const MAX_NAME: usize = 38;
    let name = if file_name.chars().count() > MAX_NAME {
        let tail: String = file_name
            .chars()
            .skip(file_name.chars().count() - (MAX_NAME - 3))
            .collect();
        format!("...{tail}")
    } else {
        file_name.to_owned()
    };

    match substate {
        DirtyExit::Prompt => vec![
            " UNSAVED CHANGES ".to_owned(),
            String::new(),
            format!(" {name} has unsaved changes. "),
            String::new(),
            " [S] Save and exit   [D] Discard   [C] Cancel ".to_owned(),
            String::new(),
            " Nothing is selected; press a key to choose. ".to_owned(),
        ],
        DirtyExit::DiscardConfirm => vec![
            " DISCARD UNSAVED CHANGES? ".to_owned(),
            String::new(),
            format!(" Every unsaved edit in {name} will be lost. "),
            String::new(),
            " [Y] Yes, discard them   [C] Cancel ".to_owned(),
        ],
        DirtyExit::SaveExitPending | DirtyExit::DiscardRequested => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // traceability: F-034 - a clean quit closes; a dirty quit prompts.
    #[test]
    fn quit_decision_prompts_only_when_work_would_be_lost() {
        assert_eq!(quit_decision(true), ExitPhase::ClosingClean);
        assert_eq!(
            quit_decision(false),
            ExitPhase::DirtyExit(DirtyExit::Prompt)
        );
    }

    // traceability: F-034 - only a clean close or a confirmed discard closes.
    #[test]
    fn is_closing_covers_exactly_the_two_terminal_phases() {
        assert!(is_closing(ExitPhase::ClosingClean));
        assert!(is_closing(ExitPhase::DirtyExit(
            DirtyExit::DiscardRequested
        )));
        assert!(!is_closing(ExitPhase::Editing));
        assert!(!is_closing(ExitPhase::DirtyExit(DirtyExit::Prompt)));
        assert!(!is_closing(ExitPhase::DirtyExit(DirtyExit::DiscardConfirm)));
        assert!(!is_closing(ExitPhase::DirtyExit(
            DirtyExit::SaveExitPending
        )));
    }

    // traceability: F-034 - Cancel resumes editing from any substate.
    #[test]
    fn cancel_resumes_editing_from_every_substate() {
        for substate in [
            DirtyExit::Prompt,
            DirtyExit::DiscardConfirm,
            DirtyExit::SaveExitPending,
            DirtyExit::DiscardRequested,
        ] {
            assert_eq!(
                apply_modal_choice(substate, ModalChoice::Cancel),
                DirtyExitStep::Phase(ExitPhase::Editing),
                "Cancel must resume editing from {substate:?}"
            );
        }
    }

    // traceability: F-034 - discarding takes two explicit steps.
    #[test]
    fn discard_needs_a_second_confirmation() {
        assert_eq!(
            apply_modal_choice(DirtyExit::Prompt, ModalChoice::Discard),
            DirtyExitStep::Phase(ExitPhase::DirtyExit(DirtyExit::DiscardConfirm))
        );
        // The confirmation cannot be jumped to from the first prompt.
        assert_eq!(
            apply_modal_choice(DirtyExit::Prompt, ModalChoice::ConfirmDiscard),
            DirtyExitStep::Invalid
        );
        assert_eq!(
            apply_modal_choice(DirtyExit::DiscardConfirm, ModalChoice::ConfirmDiscard),
            DirtyExitStep::Phase(ExitPhase::DirtyExit(DirtyExit::DiscardRequested))
        );
    }

    // traceability: F-034 - Save and exit owes a write before it may close.
    #[test]
    fn save_and_exit_reports_the_write_obligation() {
        assert_eq!(
            apply_modal_choice(DirtyExit::Prompt, ModalChoice::SaveAndExit),
            DirtyExitStep::SaveThenClose
        );
        assert_eq!(
            apply_modal_choice(DirtyExit::DiscardConfirm, ModalChoice::SaveAndExit),
            DirtyExitStep::Invalid
        );
    }

    // traceability: F-034 - esc dismisses the prompt and never destroys work.
    #[test]
    fn esc_cancels_and_never_confirms_a_discard() {
        assert_eq!(
            modal_choice_for_key(DirtyExit::Prompt, "esc"),
            Some(ModalChoice::Cancel)
        );
        assert_eq!(
            modal_choice_for_key(DirtyExit::DiscardConfirm, "esc"),
            Some(ModalChoice::Cancel)
        );
    }

    // traceability: F-034 - a repeated 'd' cannot discard unsaved work.
    #[test]
    fn repeating_the_discard_key_does_not_confirm_the_discard() {
        assert_eq!(
            modal_choice_for_key(DirtyExit::Prompt, "d"),
            Some(ModalChoice::Discard)
        );
        assert_eq!(modal_choice_for_key(DirtyExit::DiscardConfirm, "d"), None);
    }

    // traceability: F-034 - phases waiting on a worker take no keys.
    #[test]
    fn pending_substates_accept_no_keys() {
        for key in ["s", "d", "y", "n", "c", "esc", "ctrl+c"] {
            assert_eq!(modal_choice_for_key(DirtyExit::SaveExitPending, key), None);
            assert_eq!(modal_choice_for_key(DirtyExit::DiscardRequested, key), None);
        }
    }

    // traceability: F-034 - "Discard shall not be preselected" (annex dirty-quit).
    #[test]
    fn prompt_offers_three_choices_and_preselects_none() {
        let lines = dirty_exit_prompt_lines("notes.md", DirtyExit::Prompt);
        let text = lines.join("\n");
        assert!(text.contains("[S] Save"), "{text}");
        assert!(text.contains("[D] Discard"), "{text}");
        assert!(text.contains("[C] Cancel"), "{text}");
        assert!(text.contains("notes.md"), "{text}");
        // No line marks a default or highlighted choice.
        assert!(
            !lines.iter().any(|l| l.contains('>') || l.contains('*')),
            "no choice may be preselected: {text}"
        );
        assert!(text.contains("Nothing is selected"), "{text}");
    }

    // traceability: F-034 - a long path cannot push the choice line out of the box.
    //
    // The renderer centres a box of `width - 4` columns and clips each line to
    // it, so on an 80-column terminal any line over 76 columns starts eating the
    // choices. 76 is therefore the number that matters, not a tidier one.
    #[test]
    fn prompt_bounds_a_long_file_name() {
        let long = "C:/a/very/deeply/nested/temporary/directory/that/keeps/going/notes.md";
        for substate in [DirtyExit::Prompt, DirtyExit::DiscardConfirm] {
            let lines = dirty_exit_prompt_lines(long, substate);
            let widest = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
            assert!(
                widest <= 76,
                "{substate:?} line of {widest} columns: {lines:?}"
            );
            assert!(
                lines.iter().any(|l| l.contains("notes.md")),
                "the file's own name must survive truncation: {lines:?}"
            );
        }
    }

    // traceability: F-034 - phases waiting on a worker draw no prompt.
    #[test]
    fn pending_substates_draw_nothing() {
        assert_eq!(
            dirty_exit_prompt_lines("notes.md", DirtyExit::SaveExitPending),
            [] as [String; 0]
        );
        assert_eq!(
            dirty_exit_prompt_lines("notes.md", DirtyExit::DiscardRequested),
            [] as [String; 0]
        );
    }
}
