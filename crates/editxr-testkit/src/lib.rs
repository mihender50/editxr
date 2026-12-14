//! `editxr-testkit`
//!
//! Shared fixtures, builders, and invariant checkers used across crate tests.
//!
//! Wave 1 (TASK-001c) delivers the three reusable invariant checkers this crate
//! owes the workspace. Each takes **observed state** and returns a structured
//! [`CheckOutcome`] rather than panicking, so a caller can assert on the
//! violation it reports instead of catching an unwind.
//!
//! Wave 2 (EX-002-g1) adds the golden-frame harness in [`golden`]: it stores a
//! frame value as text, compares a new one against a stored one, and reports the
//! difference. It follows the same rule as the checkers, and for the same
//! reason — a comparison over zero cells is a distinct outcome, never a match.
//!
//! Dependency direction is enforced by `scripts/check_dependency_direction.py`:
//! this crate is a dev-dependency only and no production crate may depend on it.
//!
//! # Empty input is not "held"
//!
//! Every checker distinguishes [`CheckOutcome::Vacuous`] from
//! [`CheckOutcome::Held`]. A checker that returns "ok" for input it never
//! examined manufactures confidence, which is worse than no checker at all, so
//! "there was nothing to check" is a **distinct outcome** a caller must handle
//! rather than a quiet success. See `no_checker_passes_vacuously_on_empty_input`.

pub mod golden;
pub mod process_env;

#[cfg(test)]
mod golden_tests;

#[cfg(test)]
mod process_env_tests;

#[cfg(test)]
mod test_tmp;

#[cfg(test)]
mod test_tmp_tests;

pub use golden::{
    compare_against_golden, compare_frames, parse_frame, render_frame, CellDifference,
    FrameComparison, FrameMismatch, GoldenOutcome, HeaderDifference, ParseError, Vacuity,
};
pub use process_env::ProcessEnvLock;

/// Which invariant a [`Violation`] belongs to, as named in spec §4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Invariant {
    /// INV-005 Monotonic Revision.
    MonotonicRevision,
    /// INV-007 Source Round Trip.
    SourceRoundTrip,
    /// INV-001 Canonical Source, checked as atomicity on a rejected commit.
    CanonicalSource,
}

/// A single invariant violation, carrying enough detail to name what broke.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// The invariant that was violated.
    pub invariant: Invariant,
    /// Human-readable description of the specific breach.
    pub detail: String,
    /// Index of the offending element (commit step, or byte offset) when one applies.
    pub at: Option<usize>,
}

/// The result of running a checker over observed state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    /// The invariant was checked against real input and held.
    Held,
    /// There was nothing to check. Deliberately **not** [`CheckOutcome::Held`].
    Vacuous(&'static str),
    /// The invariant was violated.
    Violated(Violation),
}

impl CheckOutcome {
    /// True only when the invariant was actually exercised and held.
    ///
    /// [`CheckOutcome::Vacuous`] is false here on purpose: it did not hold, it
    /// was never tested.
    #[must_use]
    pub fn held(&self) -> bool {
        matches!(self, CheckOutcome::Held)
    }

    /// The violation, if this outcome is one.
    #[must_use]
    pub fn violation(&self) -> Option<&Violation> {
        match self {
            CheckOutcome::Violated(v) => Some(v),
            _ => None,
        }
    }
}

fn violated(invariant: Invariant, detail: String, at: Option<usize>) -> CheckOutcome {
    CheckOutcome::Violated(Violation {
        invariant,
        detail,
        at,
    })
}

/// One observed commit attempt: whether it was accepted, and the revision on
/// either side of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitStep {
    /// Whether the commit was accepted by the reducer.
    pub accepted: bool,
    /// Buffer revision observed before the attempt.
    pub revision_before: u64,
    /// Buffer revision observed after the attempt.
    pub revision_after: u64,
}

/// INV-005 Monotonic Revision: every committed mutation increments
/// `BufferRevision` **exactly once**, a rejected commit does not move it, and
/// the sequence never decreases.
///
/// Returns [`CheckOutcome::Vacuous`] for an empty sequence: no commit was
/// observed, so nothing was verified.
#[must_use]
pub fn check_revision_monotonicity(steps: &[CommitStep]) -> CheckOutcome {
    if steps.is_empty() {
        return CheckOutcome::Vacuous(
            "no commit steps were observed, so INV-005 was not exercised",
        );
    }

    for (index, step) in steps.iter().enumerate() {
        if step.revision_after < step.revision_before {
            return violated(
                Invariant::MonotonicRevision,
                format!(
                    "revision decreased from {} to {}",
                    step.revision_before, step.revision_after
                ),
                Some(index),
            );
        }
        if step.accepted {
            // "exactly once" - not "at least once".
            if step.revision_after != step.revision_before + 1 {
                return violated(
                    Invariant::MonotonicRevision,
                    format!(
                        "accepted commit moved the revision from {} to {}, expected exactly {}",
                        step.revision_before,
                        step.revision_after,
                        step.revision_before + 1
                    ),
                    Some(index),
                );
            }
        } else if step.revision_after != step.revision_before {
            return violated(
                Invariant::MonotonicRevision,
                format!(
                    "rejected commit moved the revision from {} to {}",
                    step.revision_before, step.revision_after
                ),
                Some(index),
            );
        }
    }

    CheckOutcome::Held
}

/// INV-007 Source Round Trip: opening and saving an unchanged file produces
/// **byte-identical** output.
///
/// Compared byte by byte, not by length: a swapped byte and a dropped BOM are
/// both violations, and a length-only comparison would miss the first.
///
/// Returns [`CheckOutcome::Vacuous`] when both sides are empty: no byte was
/// compared, so the invariant was not exercised.
#[must_use]
pub fn check_round_trip(input: &[u8], output: &[u8]) -> CheckOutcome {
    if input.is_empty() && output.is_empty() {
        return CheckOutcome::Vacuous("both sides were empty, so no byte was compared");
    }

    for (index, (lhs, rhs)) in input.iter().zip(output.iter()).enumerate() {
        if lhs != rhs {
            return violated(
                Invariant::SourceRoundTrip,
                format!("byte {index} changed from {lhs:#04x} to {rhs:#04x}"),
                Some(index),
            );
        }
    }

    if input.len() != output.len() {
        return violated(
            Invariant::SourceRoundTrip,
            format!(
                "length changed from {} to {} bytes",
                input.len(),
                output.len()
            ),
            Some(input.len().min(output.len())),
        );
    }

    CheckOutcome::Held
}

/// Document state observed either side of a **rejected** commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RejectionObservation<'a> {
    /// Canonical rope bytes before the rejected attempt.
    pub rope_before: &'a [u8],
    /// Canonical rope bytes after the rejected attempt.
    pub rope_after: &'a [u8],
    /// Buffer revision before the rejected attempt.
    pub revision_before: u64,
    /// Buffer revision after the rejected attempt.
    pub revision_after: u64,
}

/// Atomicity on rejection (INV-001 Canonical Source): a rejected commit leaves
/// **both** the rope bytes and the revision untouched.
///
/// Both halves are checked deliberately. A checker that compares only the rope
/// misses a revision that moved, and one that compares only the revision misses
/// a rope that moved - the mirror-path pair the M3/M4 mutants exist to catch.
///
/// Returns [`CheckOutcome::Vacuous`] when both rope observations are empty and
/// the revision did not move: there was no state to disturb.
#[must_use]
pub fn check_rope_unchanged_on_rejection(observed: &RejectionObservation<'_>) -> CheckOutcome {
    if observed.rope_before.is_empty()
        && observed.rope_after.is_empty()
        && observed.revision_before == observed.revision_after
    {
        return CheckOutcome::Vacuous("no rope bytes and no revision movement were observed");
    }

    if observed.rope_before != observed.rope_after {
        let at = observed
            .rope_before
            .iter()
            .zip(observed.rope_after.iter())
            .position(|(lhs, rhs)| lhs != rhs)
            .unwrap_or_else(|| observed.rope_before.len().min(observed.rope_after.len()));
        return violated(
            Invariant::CanonicalSource,
            format!(
                "rejected commit moved the rope: {} bytes before, {} after",
                observed.rope_before.len(),
                observed.rope_after.len()
            ),
            Some(at),
        );
    }

    if observed.revision_before != observed.revision_after {
        return violated(
            Invariant::CanonicalSource,
            format!(
                "rejected commit moved the revision from {} to {}",
                observed.revision_before, observed.revision_after
            ),
            None,
        );
    }

    CheckOutcome::Held
}

/// Crate name, exposed so the workspace smoke test can confirm linkage.
pub const CRATE_NAME: &str = "editxr-testkit";

#[cfg(test)]
mod checker_tests;
