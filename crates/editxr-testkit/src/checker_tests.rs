//! Self-tests for the three invariant checkers (TASK-001c §4).
//!
//! Every checker gets a positive control AND a violation case. The violation
//! case is the one that matters: a checker that cannot report a breach
//! manufactures confidence. The §5 mutation table is how that is proved -
//! each mutant is a plausible wrong implementation, and the test named beside
//! it must die.

use super::*;

fn accepted(before: u64, after: u64) -> CommitStep {
    CommitStep {
        accepted: true,
        revision_before: before,
        revision_after: after,
    }
}

fn rejected(before: u64, after: u64) -> CommitStep {
    CommitStep {
        accepted: false,
        revision_before: before,
        revision_after: after,
    }
}

// ----------------------------------------------------------- INV-005 revision

// traceability: untraced - invariant checker self-test, not a product encoding witness (#370)
#[test]
fn the_revision_checker_accepts_a_valid_commit_sequence() {
    let steps = [
        accepted(0, 1),
        rejected(1, 1),
        accepted(1, 2),
        accepted(2, 3),
    ];
    assert_eq!(check_revision_monotonicity(&steps), CheckOutcome::Held);
}

// traceability: untraced - invariant checker self-test, not a product encoding witness (#370)
#[test]
fn the_revision_checker_rejects_a_decreasing_revision() {
    let steps = [accepted(0, 1), accepted(1, 0)];
    let outcome = check_revision_monotonicity(&steps);
    let violation = outcome
        .violation()
        .expect("a decreasing revision must be reported");
    assert_eq!(violation.invariant, Invariant::MonotonicRevision);
    assert_eq!(violation.at, Some(1));
    assert!(
        violation.detail.contains("decreased"),
        "detail was: {}",
        violation.detail
    );
}

// traceability: untraced - invariant checker self-test, not a product encoding witness (#370)
#[test]
fn the_revision_checker_rejects_a_double_increment() {
    // INV-005 says "exactly once", so +2 on one accepted commit is a breach
    // even though the sequence is still monotonically increasing.
    let steps = [accepted(0, 2)];
    let outcome = check_revision_monotonicity(&steps);
    let violation = outcome
        .violation()
        .expect("a double increment must be reported");
    assert_eq!(violation.invariant, Invariant::MonotonicRevision);
    assert_eq!(violation.at, Some(0));
    assert!(
        violation.detail.contains("expected exactly 1"),
        "detail was: {}",
        violation.detail
    );
}

// traceability: untraced - invariant checker self-test, not a product encoding witness (#370)
#[test]
fn the_revision_checker_rejects_an_increment_on_a_rejected_commit() {
    let steps = [accepted(0, 1), rejected(1, 2)];
    let outcome = check_revision_monotonicity(&steps);
    let violation = outcome
        .violation()
        .expect("a rejected commit must not move the revision");
    assert_eq!(violation.invariant, Invariant::MonotonicRevision);
    assert_eq!(violation.at, Some(1));
}

// ---------------------------------------------------------- INV-007 round trip

#[test]
fn the_round_trip_checker_accepts_byte_identical_output() {
    let bytes = b"# Title\r\nbody\n";
    assert_eq!(check_round_trip(bytes, bytes), CheckOutcome::Held);
}

// traceability: untraced - invariant checker self-test, not a product encoding witness (#301)
#[test]
fn the_round_trip_checker_rejects_a_single_changed_byte() {
    // Same LENGTH, one byte different: a length-only comparison passes this,
    // which is why the checker compares byte by byte (mutant M2).
    let input = b"alpha";
    let output = b"alpba";
    let outcome = check_round_trip(input, output);
    let violation = outcome
        .violation()
        .expect("a changed byte must be reported");
    assert_eq!(violation.invariant, Invariant::SourceRoundTrip);
    assert_eq!(violation.at, Some(3));
}

#[test]
fn the_round_trip_checker_rejects_a_dropped_bom() {
    // The case F-043 exists for: the UTF-8 BOM is dropped on save.
    let input = b"\xEF\xBB\xBF# Title\n";
    let output = b"# Title\n";
    let outcome = check_round_trip(input, output);
    let violation = outcome.violation().expect("a dropped BOM must be reported");
    assert_eq!(violation.invariant, Invariant::SourceRoundTrip);
    assert_eq!(
        violation.at,
        Some(0),
        "the first BOM byte is where they diverge"
    );
}

// ------------------------------------------------------------- atomicity

#[test]
fn the_atomicity_checker_accepts_an_unchanged_rope_after_a_rejection() {
    let rope = b"stable bytes";
    let observed = RejectionObservation {
        rope_before: rope,
        rope_after: rope,
        revision_before: 7,
        revision_after: 7,
    };
    assert_eq!(
        check_rope_unchanged_on_rejection(&observed),
        CheckOutcome::Held
    );
}

// traceability: untraced - invariant checker self-test, not a product encoding witness (#301)
#[test]
fn the_atomicity_checker_rejects_a_rope_that_moved_on_a_rejection() {
    // Revision held still, rope moved. A checker comparing only the revision
    // (mutant M3) passes this and is wrong.
    let observed = RejectionObservation {
        rope_before: b"stable bytes",
        rope_after: b"stablX bytes",
        revision_before: 7,
        revision_after: 7,
    };
    let outcome = check_rope_unchanged_on_rejection(&observed);
    let violation = outcome.violation().expect("a moved rope must be reported");
    assert_eq!(violation.invariant, Invariant::CanonicalSource);
    assert!(
        violation.detail.contains("rope"),
        "detail was: {}",
        violation.detail
    );
}

#[test]
fn the_atomicity_checker_rejects_a_revision_that_moved_on_a_rejection() {
    // The mirror of the previous test: rope held still, revision moved. A
    // checker comparing only the rope (mutant M4) passes this and is wrong.
    let rope = b"stable bytes";
    let observed = RejectionObservation {
        rope_before: rope,
        rope_after: rope,
        revision_before: 7,
        revision_after: 8,
    };
    let outcome = check_rope_unchanged_on_rejection(&observed);
    let violation = outcome
        .violation()
        .expect("a moved revision must be reported");
    assert_eq!(violation.invariant, Invariant::CanonicalSource);
    assert!(
        violation.detail.contains("revision"),
        "detail was: {}",
        violation.detail
    );
}

// ------------------------------------------------------------- API contract

#[test]
fn every_checker_reports_a_violation_rather_than_panicking() {
    // Callers assert on the returned violation; none of these may unwind.
    let revision = check_revision_monotonicity(&[accepted(5, 1)]);
    let round_trip = check_round_trip(b"abc", b"abd");
    let atomicity = check_rope_unchanged_on_rejection(&RejectionObservation {
        rope_before: b"a",
        rope_after: b"b",
        revision_before: 0,
        revision_after: 0,
    });

    for outcome in [&revision, &round_trip, &atomicity] {
        assert!(
            outcome.violation().is_some(),
            "expected a reported violation, got {outcome:?}"
        );
        assert!(!outcome.held(), "a violation must not report as held");
    }
}

#[test]
fn no_checker_passes_vacuously_on_empty_input() {
    // THE anti-vacuity test. Empty input is a DISTINCT outcome, never Held:
    // a checker that returns ok for input it never examined manufactures
    // confidence. `held()` is false for Vacuous on purpose.
    let revision = check_revision_monotonicity(&[]);
    let round_trip = check_round_trip(b"", b"");
    let atomicity = check_rope_unchanged_on_rejection(&RejectionObservation {
        rope_before: b"",
        rope_after: b"",
        revision_before: 3,
        revision_after: 3,
    });

    for outcome in [&revision, &round_trip, &atomicity] {
        assert!(
            matches!(outcome, CheckOutcome::Vacuous(_)),
            "empty input must be reported as Vacuous, got {outcome:?}"
        );
        assert!(
            !outcome.held(),
            "Vacuous must not report as held: {outcome:?}"
        );
        assert!(
            outcome.violation().is_none(),
            "Vacuous is not a violation: {outcome:?}"
        );
    }
}
