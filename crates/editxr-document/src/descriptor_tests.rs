//! EX-002-u1 tests: a committed transaction becomes a parser edit descriptor.
//!
//! Spec refs: §8.3 step 7 l. 615 (the commit hands the parser its edit
//! descriptors); §9.2 (the parser SHALL "provide changed ranges"); §37 Wave 2.
//! Design refs: `SourceEdit` and `CommitResult` from TASK-001b; u12's
//! line-ending normalisation, which is why §1.1's trap exists.
//!
//! These tests trace to **no `F-` row** and that is deliberate: Wave 2's
//! P2-phase features are projection features and none of them is changed-range
//! plumbing. See the PR body — this is the second known instance of editxr #47.

use super::*;

/// A document plus a table binding `a0..aN` to every `char` boundary in it.
fn doc(text: &str) -> (DocumentState, AnchorTable) {
    let state = DocumentState::new(DocumentRope::from_bytes(text.as_bytes()).expect("utf-8"));
    let mut anchors = AnchorTable::new();
    let mut offsets: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    offsets.push(text.len());
    for (i, offset) in offsets.into_iter().enumerate() {
        anchors.insert_byte_offset(&format!("a{i}"), offset);
    }
    (state, anchors)
}

fn anchor(id: &str) -> AnchorRef {
    AnchorRef {
        anchor_id: AnchorId(id.to_owned()),
        affinity: Affinity::After,
    }
}

fn range(start: &str, end: &str) -> AnchorRange {
    AnchorRange {
        start: anchor(start),
        end: anchor(end),
    }
}

fn insert_at(id: &str, text: &str) -> EditOp {
    EditOp::InsertText {
        at: anchor(id),
        text: text.to_owned(),
    }
}

fn tx(base: BufferRevision, ops: Vec<EditOp>) -> Transaction {
    Transaction {
        id: TransactionId("tx-1".into()),
        origin: MutationOrigin::HumanInput,
        base_revision: base,
        ops,
        metadata: TransactionMetadata::default(),
    }
}

// --- §2.4 assertion 1: the three byte figures ------------------------------

/// §8.3 step 7 / §2.2. A single-edit commit yields one descriptor whose start,
/// old end and new end are the three figures an incremental parser needs.
// traceability: untraced - changed-range plumbing has no F- contract; Wave 2's P2 features are projection features (EX-002-u1 packet section 2.6)
#[test]
fn a_single_edit_commit_describes_its_start_old_end_and_new_end() {
    let (mut state, mut anchors) = doc("Hello, world");
    let revision = state.revision();
    let result = state
        .commit(
            &tx(
                revision,
                vec![EditOp::ReplaceRange {
                    range: range("a5", "a7"),
                    text: "!!".to_owned(),
                }],
            ),
            &mut anchors,
        )
        .expect("the commit");

    assert_eq!(result.edit_descriptors.len(), 1);
    let d = &result.edit_descriptors[0];
    assert_eq!(d.start_byte, 5, "where the replaced range starts");
    assert_eq!(d.old_end_byte, 7, "where it ended BEFORE the edit");
    assert_eq!(
        d.new_end_byte, 7,
        "and where it ends after: start + inserted.len(), which happens to coincide here"
    );

    // A different length, so old_end and new_end cannot be confused.
    let (mut state, mut anchors) = doc("Hello, world");
    let revision = state.revision();
    let result = state
        .commit(
            &tx(
                revision,
                vec![EditOp::ReplaceRange {
                    range: range("a5", "a7"),
                    text: "-".to_owned(),
                }],
            ),
            &mut anchors,
        )
        .expect("the commit");
    let d = &result.edit_descriptors[0];
    assert_eq!((d.start_byte, d.old_end_byte, d.new_end_byte), (5, 7, 6));
}

// --- §2.4 assertion 2: the multi-edit coordinate space ---------------------

/// §2.2. **Descriptor *n* is in the coordinate space of the document as it stood
/// just before edit *n* was applied**, so a consumer can replay them in order.
///
/// Deliberately disjoint from assertion 1: a mutant that drops the cumulative
/// shift leaves the single-edit test green, because with one edit the running
/// total is zero and there is nothing to correct. A single-edit test cannot tell
/// the two conventions apart at all.
// traceability: untraced - changed-range plumbing has no F- contract; Wave 2's P2 features are projection features (EX-002-u1 packet section 2.6)
#[test]
fn a_multi_edit_commit_describes_each_edit_in_its_own_coordinate_space() {
    let (mut state, mut anchors) = doc("Hello, world");
    let revision = state.revision();
    let result = state
        .commit(
            &tx(
                revision,
                vec![insert_at("a2", "xxx"), insert_at("a8", "yy")],
            ),
            &mut anchors,
        )
        .expect("the commit");

    assert_eq!(result.edit_descriptors.len(), 2);
    let (first, second) = (&result.edit_descriptors[0], &result.edit_descriptors[1]);

    assert_eq!(
        (first.start_byte, first.old_end_byte, first.new_end_byte),
        (2, 2, 5)
    );
    assert_eq!(
        (second.start_byte, second.old_end_byte, second.new_end_byte),
        (11, 11, 13),
        "the second edit's offsets are shifted by the three bytes the first inserted; \
         its SourceEdit still says 8, which is the pre-commit space"
    );
    assert_eq!(
        result.source_edits[1].byte_range.start, 8,
        "the SourceEdit is unchanged — the shift belongs to the descriptor, not to it"
    );
}

// --- hq's invariant: the descriptors replay to the post-commit document ----

/// **The test that carries the whole design.** Replaying the descriptors in
/// order over the pre-commit rope must reproduce the post-commit rope byte for
/// byte. If the coordinate convention is wrong in any way, this fails.
///
/// Three shapes, because they fail differently: one edit, two edits on separate
/// lines, and two edits on the SAME line — the last is where a per-line
/// arithmetic shortcut would break and a replay would not.
// traceability: untraced - changed-range plumbing has no F- contract; Wave 2's P2 features are projection features (EX-002-u1 packet section 2.6)
#[test]
fn descriptors_replayed_in_order_reproduce_the_post_commit_rope() {
    for (name, text, ops) in [
        ("one edit", "Hello, world", vec![insert_at("a5", "xxx")]),
        (
            "two edits on separate lines",
            "alpha\nbeta\ngamma",
            vec![insert_at("a2", "ZZ"), insert_at("a12", "Q")],
        ),
        (
            "two edits on ONE line",
            "alpha beta gamma",
            vec![insert_at("a2", "ZZ"), insert_at("a11", "Q")],
        ),
    ] {
        let (mut state, mut anchors) = doc(text);
        let before = state.rope().clone();
        let revision = state.revision();
        let result = state.commit(&tx(revision, ops), &mut anchors).expect(name);

        let mut replayed = before;
        for (descriptor, edit) in result.edit_descriptors.iter().zip(&result.source_edits) {
            replayed
                .replace(
                    descriptor.start_byte..descriptor.old_end_byte,
                    &edit.inserted,
                )
                .expect("a descriptor's range must be valid in the document it describes");
        }

        assert_eq!(
            replayed.to_bytes(),
            state.rope().to_bytes(),
            "{name}: replaying the descriptors did not reproduce the committed document"
        );
    }
}

// --- hq's invariant: one descriptor per applied edit -----------------------

/// §2.1. Every successful commit yields exactly as many descriptors as it
/// applied edits, in the same order.
// traceability: untraced - changed-range plumbing has no F- contract; Wave 2's P2 features are projection features (EX-002-u1 packet section 2.6)
#[test]
fn every_commit_yields_one_descriptor_per_applied_edit() {
    for ops in [
        vec![insert_at("a1", "x")],
        vec![insert_at("a1", "x"), insert_at("a5", "y")],
        vec![
            insert_at("a1", "x"),
            insert_at("a5", "y"),
            EditOp::DeleteRange {
                range: range("a8", "a9"),
            },
        ],
    ] {
        let (mut state, mut anchors) = doc("Hello, world");
        let revision = state.revision();
        let expected = ops.len();
        let result = state
            .commit(&tx(revision, ops), &mut anchors)
            .expect("commit");
        assert_eq!(result.edit_descriptors.len(), result.source_edits.len());
        assert_eq!(result.edit_descriptors.len(), expected);
    }
}

// --- §2.4 assertion 3: points are row and BYTE column ----------------------

/// §2.3. Columns are byte offsets within the row, and a multi-byte character
/// does not move a point to another row.
///
/// `é` is two bytes, so a column measured in characters and a column measured in
/// bytes differ after it — which is the whole point of saying BYTES in capitals
/// in the doc comment.
// traceability: untraced - changed-range plumbing has no F- contract; Wave 2's P2 features are projection features (EX-002-u1 packet section 2.6)
#[test]
fn points_are_rows_and_byte_columns_and_a_multi_byte_char_does_not_shift_the_row() {
    let (mut state, mut anchors) = doc("h\u{e9}llo\nworld");
    let revision = state.revision();
    // "héllo" is SIX bytes for FIVE chars: h(0) é(1..3) l(3) l(4) o(5); '\n' at 6.
    // `doc()` binds a{i} to the i-th CHAR boundary, so a4 is the fifth of them —
    // byte 5, the 'o'. That gap is the whole point: char index 4, byte offset 5.
    let result = state
        .commit(&tx(revision, vec![insert_at("a4", "X")]), &mut anchors)
        .expect("commit");

    let d = &result.edit_descriptors[0];
    assert_eq!(
        d.start_byte, 5,
        "a4 is the fifth char boundary, which is BYTE 5 because é takes two"
    );
    assert_eq!(
        d.start_position,
        SourcePoint { row: 0, column: 5 },
        "row 0, and the column counts BYTES — a char count would say 4"
    );
    assert_eq!(
        d.start_position.row, 0,
        "a multi-byte char does not start a new row"
    );
    assert_ne!(
        d.start_position.column, 4,
        "and it must not equal the CHAR column, or this test would not discriminate"
    );
}

// --- §2.4 assertion 5: an edit spanning a line break -----------------------

/// §2.3. When an edit's range crosses a line break, the old end point is on the
/// later row, not clamped to the start row.
// traceability: untraced - changed-range plumbing has no F- contract; Wave 2's P2 features are projection features (EX-002-u1 packet section 2.6)
#[test]
fn an_edit_spanning_a_line_break_reports_the_old_end_on_the_later_row() {
    let (mut state, mut anchors) = doc("alpha\nbeta");
    let revision = state.revision();
    // bytes: alpha(0..5) \n(5) beta(6..10). Replace 3..8, which crosses the break.
    let result = state
        .commit(
            &tx(
                revision,
                vec![EditOp::ReplaceRange {
                    range: range("a3", "a8"),
                    text: "-".to_owned(),
                }],
            ),
            &mut anchors,
        )
        .expect("commit");

    let d = &result.edit_descriptors[0];
    assert_eq!(d.start_position, SourcePoint { row: 0, column: 3 });
    assert_eq!(
        d.old_end_position,
        SourcePoint { row: 1, column: 2 },
        "byte 8 is on row 1 at byte-column 2; clamping it to row 0 would be the bug"
    );
    assert_eq!(
        d.new_end_position,
        SourcePoint { row: 0, column: 4 },
        "and after the edit the document has one line, so the new end is back on row 0"
    );
}

// --- OQ-u1-3: CRLF is ONE line break ---------------------------------------

/// hq's OQ-u1-3 ruling asks this to be **asserted, not assumed**: `\r\n` is one
/// line break, so a byte after a CRLF is at column 0 of the next row and never
/// at column +2 of the same one.
///
/// It matters because u12 leaves a CRLF-dominant document in CRLF, so the buffer
/// really does hold `\r\n` — this is not a hypothetical encoding.
// traceability: untraced - changed-range plumbing has no F- contract; Wave 2's P2 features are projection features (EX-002-u1 packet section 2.6)
#[test]
fn a_crlf_is_one_line_break() {
    let text = "a\r\nb\r\nc";
    let (state, _) = doc(text);
    assert_eq!(
        state.rope().line_endings().dominant(),
        LineEnding::CrLf,
        "the fixture must really be CRLF-dominant"
    );

    // bytes: a(0) \r(1) \n(2) b(3) \r(4) \n(5) c(6)
    assert_eq!(
        state.rope().point_of(0).expect("in bounds"),
        SourcePoint { row: 0, column: 0 }
    );
    assert_eq!(
        state.rope().point_of(3).expect("in bounds"),
        SourcePoint { row: 1, column: 0 },
        "the byte after a CRLF is column 0 of the NEXT row, not column 2 of the same one"
    );
    assert_eq!(
        state.rope().point_of(6).expect("in bounds"),
        SourcePoint { row: 2, column: 0 }
    );
    assert_eq!(
        state.rope().len_lines(),
        3,
        "three rows, not five: a CRLF is one break"
    );
}

// --- §2.4 assertion 4: what LANDED, not what was asked for -----------------

/// §1.1's named trap. u12 normalises inserted text to the document's dominant
/// line ending, so a request for `"\n"` in a CRLF-dominant document lands as
/// `"\r\n"` — two bytes, not one. The descriptor must describe the two.
///
/// Nothing else in this file reds if the descriptor is derived from
/// `transaction.ops`: every other fixture asks for exactly what it gets.
// traceability: untraced - changed-range plumbing has no F- contract; Wave 2's P2 features are projection features (EX-002-u1 packet section 2.6)
#[test]
fn the_descriptor_describes_the_bytes_that_landed_not_the_ones_requested() {
    let (mut state, mut anchors) = doc("a\r\nb\r\nc");
    let revision = state.revision();
    let result = state
        .commit(&tx(revision, vec![insert_at("a3", "\n")]), &mut anchors)
        .expect("commit");

    assert_eq!(
        result.source_edits[0].inserted, "\r\n",
        "u12 normalised the requested \\n to the dominant CRLF; if this is \\n the fixture is wrong"
    );
    let d = &result.edit_descriptors[0];
    assert_eq!(
        d.new_end_byte, 5,
        "start 3 + the TWO bytes that landed; deriving from the op would say 4"
    );
    assert_eq!(
        d.new_end_position,
        SourcePoint { row: 2, column: 0 },
        "and the point follows the bytes that landed"
    );
}

// --- §2.4 assertion 6: no edits, and "not computed" is unrepresentable -----

/// §2.4 assertion 6, and what it can and cannot mean here.
///
/// An empty slice is a legal input to the builder and yields an empty `Vec`.
/// **"Not computed" is not a state this design can hold**: `CommitResult`
/// carries a `Vec`, not an `Option`, and every successful commit fills it — so
/// the distinction assertion 6 asks for is made by the type rather than by a
/// runtime check. Recorded here so nobody later reads this passing test as
/// evidence of a runtime guarantee: **a commit cannot reach the builder with an
/// empty slice**, because `commit` rejects an empty transaction and every op
/// yields a `SourceEdit`.
// traceability: untraced - changed-range plumbing has no F- contract; Wave 2's P2 features are projection features (EX-002-u1 packet section 2.6)
#[test]
fn an_empty_edit_list_yields_an_empty_descriptor_list() {
    let (state, _) = doc("Hello, world");
    let empty: Vec<SourceEdit> = Vec::new();
    let descriptors =
        EditDescriptor::for_commit(state.rope(), state.rope(), &empty).expect("no edits is legal");
    assert_eq!(descriptors, [] as [EditDescriptor; 0]);

    // and the runtime path really cannot produce it
    let (mut state, mut anchors) = doc("Hello, world");
    let revision = state.revision();
    assert_eq!(
        state.commit(&tx(revision, Vec::new()), &mut anchors),
        Err(CommitRejection::EmptyTransaction),
        "a commit with no ops is rejected, so no commit ever carries zero descriptors"
    );
}

// --- the two code paths agree ----------------------------------------------

/// The single-edit fast path (no rope clone) and the general replay path must
/// describe a single edit identically.
///
/// Two code paths for one contract is a drift hazard; this is the cheap check
/// that keeps them honest, and it is why the fast path is safe to have at all.
// traceability: untraced - changed-range plumbing has no F- contract; Wave 2's P2 features are projection features (EX-002-u1 packet section 2.6)
#[test]
fn the_single_edit_fast_path_agrees_with_the_general_replay_path() {
    let (mut state, mut anchors) = doc("alpha\nbeta\ngamma");
    let before = state.rope().clone();
    let revision = state.revision();
    let result = state
        .commit(
            &tx(
                revision,
                vec![EditOp::ReplaceRange {
                    range: range("a3", "a8"),
                    text: "xy\nz".to_owned(),
                }],
            ),
            &mut anchors,
        )
        .expect("commit");

    let general = EditDescriptor::for_multi_edit_commit(&before, &result.source_edits)
        .expect("the general path");
    assert_eq!(
        result.edit_descriptors, general,
        "the fast path and the replay path must agree on a single edit"
    );
}
