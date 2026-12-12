//! F-008 Undo / Redo: which key means what, and what each outcome means, in one place.
//!
//! The undo engine itself lives in [`editxr_document::DocumentState::undo`] and
//! [`redo`](editxr_document::DocumentState::redo), is well covered, and is not
//! duplicated here. What was missing was smaller and more embarrassing: nothing a
//! user could press reached it. [`crate::reducer::reduce`] bound only `ctrl+s` and
//! `ctrl+q`, and the interactive editor's own key match had no undo arm at all, so
//! F-008 read `done` on the strength of library tests while the feature was
//! unreachable (issues #93, #106).
//!
//! # Why this is a module and not two `match` arms
//!
//! This is the same shape as [`crate::exit`], and it is a module for the same
//! reason. The editor does not call the reducer, so a key bound in `reduce` is a
//! key the editor does not have, and a key bound in the editor is one the reducer
//! does not have. Writing `"ctrl+z" =>` in both places would make the two
//! keymaps free to drift: a later change to the redo key, or to what an empty
//! history should report, would be two edits with nothing forcing the second.
//! That divergence is exactly what issue #108 is about.
//!
//! So the table lives here, both callers ask it, and a change to the contract is
//! a change in one place. Everything below is a pure function of a key string or
//! an outcome. No state is owned, so neither caller can hold it differently.
//!
//! # The keys are the spec's, not a convention
//!
//! `docs/design/editxr-e2e-architecture-spec-v3.0-zero-known-ambiguity.md`
//! §"Editor interaction" fixes the default keys: "Ctrl+S Save; Ctrl+Shift+S Save
//! As; Ctrl+Q Quit; **Ctrl+Z Undo; Ctrl+Y Redo**". Redo is `ctrl+y`, the Windows
//! convention, and deliberately not `ctrl+shift+z`. Guessing would have been a
//! coin flip between the two.

use editxr_document::HistoryOutcome;

use crate::state::CoreOutcome;

/// Which direction of history a key asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryIntent {
    /// Replay the most recent edit's inverse as a new commit.
    Undo,
    /// Replay the most recently undone forward edit as a new commit.
    Redo,
}

/// Maps a normalised key string to a history intent, or `None` when the key is
/// not a history key.
///
/// The caller passes the same lowercased form it uses for its other arms. Every
/// key that is not in the spec's history pair returns `None`, so adding an arm
/// here is the only way to bind a new one.
#[must_use]
pub fn history_intent_for_key(key: &str) -> Option<HistoryIntent> {
    match key {
        "ctrl+z" => Some(HistoryIntent::Undo),
        "ctrl+y" => Some(HistoryIntent::Redo),
        _ => None,
    }
}

/// What the user should be told about a history outcome, if anything.
///
/// `None` means the edit landed and the changed buffer is its own feedback.
/// Shared so that an empty history reads the same in the editor as in the
/// reducer, rather than one reporting nothing and the other inventing a message.
#[must_use]
pub const fn outcome_notice(
    intent: HistoryIntent,
    outcome: &HistoryOutcome,
) -> Option<&'static str> {
    match outcome {
        HistoryOutcome::Committed { .. } => None,
        HistoryOutcome::NothingToDo => Some(match intent {
            HistoryIntent::Undo => "Nothing to undo",
            HistoryIntent::Redo => "Nothing to redo",
        }),
        // A stale entry is not a failure the user caused and not silence either:
        // the entry no longer matches the rope, so it is skipped and said so.
        HistoryOutcome::StaleEntry { .. } => Some(match intent {
            HistoryIntent::Undo => "Undo skipped: that edit no longer matches the document",
            HistoryIntent::Redo => "Redo skipped: that edit no longer matches the document",
        }),
    }
}

/// Whether an outcome changed the document, and so whether a caller must
/// refresh anything it derived from the rope.
#[must_use]
pub const fn changed_document(outcome: &HistoryOutcome) -> bool {
    matches!(outcome, HistoryOutcome::Committed { .. })
}

/// The same decision, for a caller that went through the reducer.
///
/// # Why this exists rather than a conversion
///
/// The two callers now speak different vocabularies for the same three
/// cases. `DocumentState::undo` answers a [`HistoryOutcome`]; `reduce`
/// answers a [`CoreOutcome`], and an editor that dispatched
/// `AppCommand::SemanticUndo` no longer holds the former. It cannot even
/// build one — `HistoryOutcome::Committed` carries a `CommitResult` and a
/// `SelectionRestore` that only the document produces.
///
/// The alternative was to let the editor write its own strings for "nothing
/// to undo", which is precisely the drift this module exists to prevent: the
/// module docs above say a later change to what an empty history reports
/// "would be two edits with nothing forcing the second". So the reducer's
/// spelling lives here too, next to the original, and
/// `the_two_vocabularies_agree_case_for_case` below fails if they ever stop
/// matching.
///
/// Outcomes that are not history's answer — a rejection, a save, anything
/// else the reducer may have recorded — return `None` here, because this
/// function decides only what an undo or redo reads like. A caller that
/// needs to report a refusal must read `last_outcome` itself; that is not a
/// history decision and does not belong in this table.
#[must_use]
pub const fn reducer_outcome_notice(
    intent: HistoryIntent,
    outcome: &CoreOutcome,
) -> Option<&'static str> {
    match outcome {
        CoreOutcome::NothingToUndoOrRedo => Some(match intent {
            HistoryIntent::Undo => "Nothing to undo",
            HistoryIntent::Redo => "Nothing to redo",
        }),
        CoreOutcome::StaleHistory => Some(match intent {
            HistoryIntent::Undo => "Undo skipped: that edit no longer matches the document",
            HistoryIntent::Redo => "Redo skipped: that edit no longer matches the document",
        }),
        // Silence, for two different reasons that happen to share an answer.
        //
        // `Committed` is a DECISION, the same one `outcome_notice` makes for
        // `HistoryOutcome::Committed`: the changed buffer is its own
        // feedback, so a message would be noise. It had its own arm until
        // clippy pointed out that the arm and this wildcard are the same
        // code — which they are; the difference is documentary, so it is
        // written here instead of silenced with an `allow`.
        //
        // Everything else is not history's answer at all — a save, a
        // refusal, a selection repair. This table decides only what an undo
        // or redo reads like, and a caller that must report a refusal reads
        // `last_outcome` itself.
        _ => None,
    }
}

/// Whether a reducer outcome changed the document. The [`changed_document`]
/// decision, in the reducer's vocabulary.
#[must_use]
pub const fn reducer_changed_document(outcome: &CoreOutcome) -> bool {
    matches!(outcome, CoreOutcome::Committed(_))
}

#[cfg(test)]
mod tests {
    use super::*;
    use editxr_document::BufferRevision;

    // traceability: F-008 - the spec's two history keys map, and nothing else does.
    #[test]
    fn the_spec_history_keys_map_and_no_others() {
        assert_eq!(history_intent_for_key("ctrl+z"), Some(HistoryIntent::Undo));
        assert_eq!(history_intent_for_key("ctrl+y"), Some(HistoryIntent::Redo));
        for other in ["ctrl+s", "ctrl+q", "ctrl+shift+z", "z", "y", "esc", ""] {
            assert_eq!(
                history_intent_for_key(other),
                None,
                "{other} must not be a history key"
            );
        }
    }

    // traceability: F-008 - an empty history is reported, not silent, and says which
    // direction it was. A caller that showed nothing would look like a dead key.
    #[test]
    fn an_empty_history_is_reported_per_direction() {
        assert_eq!(
            outcome_notice(HistoryIntent::Undo, &HistoryOutcome::NothingToDo),
            Some("Nothing to undo")
        );
        assert_eq!(
            outcome_notice(HistoryIntent::Redo, &HistoryOutcome::NothingToDo),
            Some("Nothing to redo")
        );
    }

    // traceability: F-008 - a stale entry is distinguishable from an empty history, so a
    // skipped edit is never reported as if there had been nothing to do.
    #[test]
    fn a_stale_entry_is_not_reported_as_an_empty_history() {
        let stale = HistoryOutcome::StaleEntry {
            byte_range: 0..1,
            len_bytes: 1,
        };
        let undo_stale = outcome_notice(HistoryIntent::Undo, &stale);
        assert!(undo_stale.is_some());
        assert_ne!(
            undo_stale,
            outcome_notice(HistoryIntent::Undo, &HistoryOutcome::NothingToDo)
        );
        assert!(!changed_document(&stale));
        assert!(!changed_document(&HistoryOutcome::NothingToDo));
    }

    // This is the guard that makes one table out of two functions. The
    // document's vocabulary and the reducer's describe the same three cases,
    // and the whole point of this module is that a change to what an empty
    // history reports cannot be one edit. If someone changes a string in
    // `outcome_notice` and not in `reducer_outcome_notice`, this fails.
    // traceability: untraced - EX-108-B4, the two history vocabularies must decide identically
    #[test]
    fn the_two_vocabularies_agree_case_for_case() {
        let stale = HistoryOutcome::StaleEntry {
            byte_range: 0..1,
            len_bytes: 1,
        };
        for intent in [HistoryIntent::Undo, HistoryIntent::Redo] {
            assert_eq!(
                outcome_notice(intent, &HistoryOutcome::NothingToDo),
                reducer_outcome_notice(intent, &CoreOutcome::NothingToUndoOrRedo),
                "an empty history must read the same through either path"
            );
            assert_eq!(
                outcome_notice(intent, &stale),
                reducer_outcome_notice(intent, &CoreOutcome::StaleHistory),
                "a stale entry must read the same through either path"
            );
            // The committed case: both say nothing, because the changed
            // buffer is its own feedback.
            assert_eq!(
                reducer_outcome_notice(intent, &CoreOutcome::Committed(BufferRevision::INITIAL)),
                None,
                "a committed replay needs no message"
            );
            assert!(reducer_changed_document(&CoreOutcome::Committed(
                BufferRevision::INITIAL
            )));
            assert!(!reducer_changed_document(&CoreOutcome::NothingToUndoOrRedo));
            assert!(!reducer_changed_document(&CoreOutcome::StaleHistory));
        }
    }
}
