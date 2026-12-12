//! EX-002-g1 self-tests for the golden-frame harness.
//!
//! Spec refs: §32.3 (golden TUI tests), §26.1 l. 3130-3139 (the golden snapshot),
//! §11.3 (`CellTarget`), §11.4 l. 779-798 (the mandated corpus and the
//! ambiguous-width policy). `EARS-DLT-014` (colour), `EARS-DLT-015` /
//! `EARS-DLT-016` (capability sets).
//!
//! **There is no real frame in this unit and these tests say so.** The harness
//! is exercised against synthetic frames it constructs, which is the hazard the
//! packet names up front: a harness tested only against its own fixtures. The
//! mitigation is not to pretend otherwise but to aim the fixtures at the
//! constructs §11.4 mandates — CJK, combining marks, ZWJ sequences — because
//! those are what the withdrawn two-plane format got silently wrong, and a
//! round trip over them is checkable without a renderer.

use super::golden::*;
use editxr_core::frame::*;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A unique empty directory under the OS temp dir. No new dependency: the
/// workspace carries exactly two external crates and this unit adds none.
fn scratch_dir(tag: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        crate::test_tmp::temp_dir().join(format!("editxr-g1-{tag}-{}-{n}", std::process::id()));
    fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn frame_with(width: u16, height: u16, glyph: &str) -> Frame {
    let mut frame = Frame::blank(width, height, AmbiguousWidth::Narrow);
    frame
        .set_cell(CellPosition { row: 0, col: 0 }, Cell::source(glyph, 1))
        .expect("in bounds");
    frame
}

// --- §2.5 assertion 1: vacuity is an outcome, not a pass -------------------

/// A comparison over a zero-area frame is **vacuous**, never a match.
///
/// This is the defect the packet says the unit is structurally most exposed to,
/// and it is the same one `editxr-testkit`'s own checkers legislate against: a
/// harness that reports "match" over zero cells manufactures confidence.
// traceability: untraced - harness self-test; the golden-frame harness has no F- contract of its own (EX-002-g1 packet section 2.7)
#[test]
fn a_zero_area_frame_is_vacuous_and_never_a_match() {
    let empty = Frame::blank(0, 0, AmbiguousWidth::Narrow);
    let other = Frame::blank(0, 0, AmbiguousWidth::Narrow);
    assert_eq!(empty.area(), 0, "the fixture must really have no cells");

    let outcome = compare_frames(&empty, &other);
    assert!(
        matches!(outcome, FrameComparison::Vacuous(Vacuity::ZeroArea { .. })),
        "expected vacuous, got {outcome:?}"
    );
    assert!(
        !matches!(outcome, FrameComparison::Match { .. }),
        "two empty frames are equal in every field, which is exactly why this must not be a match"
    );

    // and a zero-height frame with a real width is the same case
    let flat = Frame::blank(80, 0, AmbiguousWidth::Narrow);
    assert!(matches!(
        compare_frames(&flat, &flat),
        FrameComparison::Vacuous(_)
    ));
}

// --- §2.5 assertion 2: a match says how many cells it walked ---------------

/// Two identical frames match, **and the outcome carries the cell count**.
///
/// The count is what makes a real match distinguishable from a vacuous one by a
/// caller who only has the outcome.
// traceability: untraced - harness self-test; the golden-frame harness has no F- contract of its own (EX-002-g1 packet section 2.7)
#[test]
fn identical_frames_match_and_report_how_many_cells_were_examined() {
    let frame = frame_with(4, 3, "h");
    let outcome = compare_frames(&frame, &frame.clone());
    match outcome {
        FrameComparison::Match { cells_examined } => assert_eq!(
            cells_examined, 12,
            "a 4x3 frame has twelve cells and all twelve were walked"
        ),
        other => panic!("expected a match, got {other:?}"),
    }
}

// --- §2.5 assertions 3 and 4: glyph and style, discriminated ---------------

/// A one-cell **glyph** difference is reported with its position and both values.
// traceability: untraced - harness self-test; the golden-frame harness has no F- contract of its own (EX-002-g1 packet section 2.7)
#[test]
fn a_one_cell_glyph_difference_is_reported_with_its_position_and_both_values() {
    let expected = frame_with(4, 3, "h");
    let mut actual = expected.clone();
    actual
        .set_cell(CellPosition { row: 0, col: 0 }, Cell::source("j", 1))
        .expect("in bounds");

    let FrameComparison::Mismatch(mismatch) = compare_frames(&expected, &actual) else {
        panic!("expected a mismatch");
    };
    assert_eq!(mismatch.cells_differing, 1);
    assert_eq!(mismatch.cells_examined, 12);
    let first = mismatch.first_difference.expect("a first difference");
    assert_eq!(first.position, CellPosition { row: 0, col: 0 });
    assert_eq!(first.expected.glyph, "h");
    assert_eq!(first.actual.glyph, "j");
}

/// A one-cell **style** difference is reported, with the glyph identical.
///
/// Deliberately disjoint from the glyph test: a mutant that compares glyphs and
/// ignores everything else must red this one while that one stays green. If a
/// single revert reds both, they are testing one thing twice.
// traceability: untraced - harness self-test; the golden-frame harness has no F- contract of its own (EX-002-g1 packet section 2.7)
#[test]
fn a_one_cell_style_difference_is_reported_with_the_glyph_identical() {
    let expected = frame_with(4, 3, "h");
    let mut actual = expected.clone();
    let mut styled = Cell::source("h", 1);
    styled.modifiers.bold = true;
    styled.fg = Color::Indexed(9);
    actual
        .set_cell(CellPosition { row: 0, col: 0 }, styled)
        .expect("in bounds");

    let FrameComparison::Mismatch(mismatch) = compare_frames(&expected, &actual) else {
        panic!("expected a mismatch");
    };
    assert_eq!(mismatch.cells_differing, 1);
    let first = mismatch.first_difference.expect("a first difference");
    assert_eq!(
        first.expected.glyph, first.actual.glyph,
        "the glyph is the same; only the styling differs, which is the point"
    );
    assert!(!first.expected.modifiers.bold && first.actual.modifiers.bold);
    assert_eq!(first.expected.fg, Color::Default);
    assert_eq!(first.actual.fg, Color::Indexed(9));
}

// --- §2.5 assertion 5: a missing golden creates nothing --------------------

/// A missing golden is a distinct outcome naming the path, writes `.actual`,
/// and **does not create the golden**.
///
/// The assertion that matters is the last one: an outcome enum can say "missing"
/// while the code has already written the file, which is how a golden suite rots
/// — the first run of every test becomes a self-fulfilling pass.
// traceability: untraced - harness self-test; the golden-frame harness has no F- contract of its own (EX-002-g1 packet section 2.7)
#[test]
fn a_missing_golden_names_the_path_writes_actual_and_creates_no_golden() {
    let dir = scratch_dir("missing");
    let golden = dir.join("scene.frame");
    let frame = frame_with(4, 3, "h");
    assert!(!golden.exists(), "the fixture must start with no golden");

    let outcome = compare_against_golden(&frame, &golden).expect("io");
    match &outcome {
        GoldenOutcome::GoldenMissing {
            golden_path,
            actual_path,
        } => {
            assert_eq!(golden_path, &golden, "the outcome names the missing path");
            assert_eq!(actual_path, &dir.join("scene.frame.actual"));
        }
        other => panic!("expected GoldenMissing, got {other:?}"),
    }
    assert!(!outcome.is_match(), "a missing golden is never a pass");

    assert!(
        !golden.exists(),
        "THE GOLDEN MUST STILL BE ABSENT: a harness that writes it on a miss turns \
         the first run of every test into a self-fulfilling pass"
    );
    assert!(
        dir.join("scene.frame.actual").exists(),
        "and .actual must have been written for the human to copy over"
    );
    fs::remove_dir_all(&dir).ok();
}

// --- §2.5 assertion 6: the header is part of the comparison ----------------

/// Cursor position and frame dimensions are compared, not just the cell grid.
// traceability: untraced - harness self-test; the golden-frame harness has no F- contract of its own (EX-002-g1 packet section 2.7)
#[test]
fn cursor_position_and_dimensions_are_part_of_the_comparison() {
    let expected = frame_with(4, 3, "h");

    let mut moved = expected.clone();
    moved.set_cursor(Some(CellPosition { row: 1, col: 2 }));
    let FrameComparison::Mismatch(cursor_mismatch) = compare_frames(&expected, &moved) else {
        panic!("a moved cursor is a mismatch");
    };
    assert_eq!(
        cursor_mismatch.cells_differing, 0,
        "no cell differs; the cursor alone does"
    );
    assert!(cursor_mismatch
        .header
        .iter()
        .any(|d| matches!(d, HeaderDifference::Cursor { .. })));

    let resized = frame_with(5, 3, "h");
    let FrameComparison::Mismatch(size_mismatch) = compare_frames(&expected, &resized) else {
        panic!("a different size is a mismatch");
    };
    assert!(size_mismatch
        .header
        .iter()
        .any(|d| matches!(d, HeaderDifference::Dimensions { .. })));

    let mut other_policy = Frame::blank(4, 3, AmbiguousWidth::Wide);
    other_policy
        .set_cell(CellPosition { row: 0, col: 0 }, Cell::source("h", 1))
        .expect("in bounds");
    let FrameComparison::Mismatch(policy_mismatch) = compare_frames(&expected, &other_policy)
    else {
        panic!("a different width policy is a mismatch");
    };
    assert!(
        policy_mismatch
            .header
            .iter()
            .any(|d| matches!(d, HeaderDifference::WidthPolicy { .. })),
        "§11.4 makes cell occupancy a function of configuration, so two policies are not comparable"
    );

    let mut other_caps = expected.clone();
    other_caps.set_capabilities(CapabilitySet::from_tokens(["truecolor"]));
    let FrameComparison::Mismatch(caps_mismatch) = compare_frames(&expected, &other_caps) else {
        panic!("a different capability set is a mismatch");
    };
    assert!(caps_mismatch
        .header
        .iter()
        .any(|d| matches!(d, HeaderDifference::Capabilities { .. })));
}

// --- the format: a round trip over §11.4's mandated corpus -----------------

/// The stored form survives the constructs §11.4 mandates — **all seven of them**.
///
/// This is the test the withdrawn two-plane format could not have passed. Its
/// load-bearing assumption was that file column *k*, style column *k* and
/// terminal cell *k* are the same *k*, and §11.4's corpus breaks that in both
/// directions at once: `漢` is one grapheme in two cells, `e`+U+0301 is two
/// scalars in one, a ZWJ sequence is seven-plus scalars in two. Cells are lines
/// here, so none of it can drift.
///
/// **The name was an overclaim when this test held three of the seven** (deputy
/// finding F-G1-02 on PR #48). Two ways to settle that: narrow the name to what
/// the test holds, or hold what the name claims. The second is chosen, because
/// the corpus is not decoration — §11.4 mandates it and Wave 2's exit condition
/// is the source↔grapheme↔cell invariants over exactly these constructs, so a
/// round trip that skips four of them leaves the format unproven where it is
/// most likely to be wrong. The cost is four more cells.
///
/// §11.4's list, each with the cell that carries it:
/// combining diacritic (`e`+U+0301), family-emoji ZWJ sequence, skin-tone
/// modifier, CJK full-width glyph, variation selector, regional-indicator flag,
/// and an RTL character.
// traceability: untraced - harness self-test; the golden-frame harness has no F- contract of its own (EX-002-g1 packet section 2.7)
#[test]
fn the_stored_form_round_trips_the_mandated_unicode_corpus() {
    let mut frame = Frame::blank(16, 2, AmbiguousWidth::Wide);
    frame.set_cursor(Some(CellPosition { row: 1, col: 4 }));
    frame.set_capabilities(CapabilitySet::from_tokens(["truecolor", "unicode-wide"]));

    // §11.4's seven constructs, in order, each at the width it occupies.
    // A wide glyph is followed by its continuation cell, which is what keeps
    // the file column and the terminal column in step.
    let mut col = 0u16;
    let place = |frame: &mut Frame, glyph: &str, width: u8, col: &mut u16| {
        frame
            .set_cell(
                CellPosition { row: 0, col: *col },
                Cell::source(glyph, width),
            )
            .expect("in bounds");
        *col += 1;
        if width == 2 {
            let mut continuation = Cell::blank();
            continuation.width = 0;
            continuation.glyph = String::new();
            frame
                .set_cell(CellPosition { row: 0, col: *col }, continuation)
                .expect("in bounds");
            *col += 1;
        }
    };
    // 1. combining diacritic: two scalars, one cell
    place(&mut frame, "e\u{301}", 1, &mut col);
    // 2. family-emoji ZWJ sequence: five scalars, two cells
    place(&mut frame, "\u{1f469}\u{200d}\u{1f467}", 2, &mut col);
    // 3. skin-tone modifier
    place(&mut frame, "\u{1f44d}\u{1f3fd}", 2, &mut col);
    // 4. CJK full-width glyph: one grapheme, two cells
    place(&mut frame, "漢", 2, &mut col);
    // 5. variation selector (text vs emoji presentation)
    place(&mut frame, "\u{2764}\u{fe0f}", 2, &mut col);
    // 6. regional-indicator flag
    place(&mut frame, "\u{1f1ef}\u{1f1f5}", 2, &mut col);
    // 7. RTL
    place(&mut frame, "\u{5d0}", 1, &mut col);
    assert_eq!(col, 12, "seven constructs occupy twelve cells");
    // a styled, coloured, synthetic cell
    let mut decoration = Cell {
        glyph: "│".to_owned(),
        width: 1,
        fg: Color::Rgb(10, 20, 30),
        bg: Color::Indexed(238),
        modifiers: Modifiers::default(),
        target: CellTarget::Synthetic,
    };
    decoration.modifiers.bold = true;
    decoration.modifiers.strikethrough = true;
    frame
        .set_cell(CellPosition { row: 1, col: 0 }, decoration)
        .expect("in bounds");
    // a quote and a backslash, which the escaping has to survive
    frame
        .set_cell(CellPosition { row: 1, col: 1 }, Cell::source("\"", 1))
        .expect("in bounds");
    frame
        .set_cell(CellPosition { row: 1, col: 2 }, Cell::source("\\", 1))
        .expect("in bounds");

    let text = render_frame(&frame);
    let parsed = parse_frame(&text).expect("the stored form parses");
    assert_eq!(parsed, frame, "the round trip is exact, cell for cell");
    assert!(
        matches!(
            compare_frames(&frame, &parsed),
            FrameComparison::Match { cells_examined: 32 }
        ),
        "and the comparison agrees over all thirty-two cells"
    );
}

// --- F-G1-03: the diagnostics are RENDERED and their sentences asserted ----
//
// Every test above asserts on the outcome VALUE. None rendered it, so no test
// saw the sentence a human reads — which is how editxr #49 and #50 shipped: the
// values were right and the messages were not. These tests read the message.

/// editxr #49. The vacuous `.actual` is the one that must never be copied, and
/// the message says so.
///
/// Its two neighbours both end "copy it over in a reviewed commit if it is
/// correct". A reader who has seen that twice will read a third message that
/// merely names the path as the same instruction with the advice omitted for
/// brevity — and copying a vacuous frame produces a golden that can never fail.
// traceability: untraced - harness self-test; the golden-frame harness has no F- contract of its own (EX-002-g1 packet section 2.7)
#[test]
fn the_vacuous_message_tells_the_reader_not_to_copy_it() {
    let dir = scratch_dir("vacuousmsg");
    let golden = dir.join("scene.frame");
    fs::write(
        &golden,
        render_frame(&Frame::blank(0, 0, AmbiguousWidth::Narrow)),
    )
    .expect("write an empty golden");

    let outcome = compare_against_golden(&frame_with(4, 3, "h"), &golden).expect("io");
    let rendered = outcome.to_string();

    assert!(
        rendered.contains("do NOT copy this over"),
        "the vacuous message must warn against copying; got {rendered:?}"
    );
    assert!(
        rendered.contains("the change is to the test"),
        "and must say where the fix belongs; got {rendered:?}"
    );
    assert!(
        !rendered.contains("copy it over in a reviewed commit"),
        "and must NOT carry the instruction its two neighbours carry"
    );
    fs::remove_dir_all(&dir).ok();
}

/// editxr #50. When the grids are different sizes the message says the cells
/// were not compared, rather than that zero of them differ.
///
/// "0 of 12 cells differ" is literally true — nothing was compared — and reads
/// as a pass, printed directly under the line saying the frame is wrong.
// traceability: untraced - harness self-test; the golden-frame harness has no F- contract of its own (EX-002-g1 packet section 2.7)
#[test]
fn a_dimension_mismatch_says_the_cells_were_not_compared() {
    let expected = frame_with(4, 3, "h");
    let actual = frame_with(5, 3, "h");
    let FrameComparison::Mismatch(mismatch) = compare_frames(&expected, &actual) else {
        panic!("different sizes are a mismatch");
    };
    assert!(!mismatch.grids_compared);

    let rendered = mismatch.to_string();
    assert!(
        rendered.contains("cells not compared: the grids are different sizes"),
        "got {rendered:?}"
    );
    assert!(
        !rendered.contains("cells differ"),
        "the count sentence must be absent, not merely outnumbered; got {rendered:?}"
    );
    assert!(
        rendered.contains("dimensions: expected 4x3, actual 5x3"),
        "and the dimensions themselves are still reported; got {rendered:?}"
    );
}

/// A same-size mismatch still renders the count **and** localises the first
/// difference with both values, which is §2.3 in the sentence rather than only
/// in the struct.
// traceability: untraced - harness self-test; the golden-frame harness has no F- contract of its own (EX-002-g1 packet section 2.7)
#[test]
fn a_cell_mismatch_message_localises_the_first_difference() {
    let expected = frame_with(4, 3, "h");
    let mut actual = expected.clone();
    actual
        .set_cell(CellPosition { row: 0, col: 0 }, Cell::source("j", 1))
        .expect("in bounds");
    let FrameComparison::Mismatch(mismatch) = compare_frames(&expected, &actual) else {
        panic!("expected a mismatch");
    };
    assert!(mismatch.grids_compared);

    let rendered = mismatch.to_string();
    assert!(
        rendered.contains("1 of 12 cells differ"),
        "got {rendered:?}"
    );
    assert!(rendered.contains("first at r=0 c=0"), "got {rendered:?}");
    assert!(
        rendered.contains("expected g=\"h\"") && rendered.contains("actual g=\"j\""),
        "both sides are in the sentence, not just the fact of a difference; got {rendered:?}"
    );
}

/// The missing-golden message says what to do **and** that nothing was created.
// traceability: untraced - harness self-test; the golden-frame harness has no F- contract of its own (EX-002-g1 packet section 2.7)
#[test]
fn the_missing_golden_message_says_what_to_do_and_that_nothing_was_created() {
    let dir = scratch_dir("missingmsg");
    let golden = dir.join("scene.frame");
    let outcome = compare_against_golden(&frame_with(4, 3, "h"), &golden).expect("io");
    let rendered = outcome.to_string();

    assert!(rendered.contains("created nothing"), "got {rendered:?}");
    assert!(
        rendered.contains("copy it over in a reviewed commit"),
        "got {rendered:?}"
    );
    assert!(
        rendered.contains("scene.frame.actual"),
        "and names the file it did write; got {rendered:?}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// The picture is derived and is **never** parsed.
///
/// Proved by corrupting it: the frame still reads back identically. If anything
/// ever starts reading the picture, this test fails — which is the only way to
/// keep "derived" a fact rather than an intention.
// traceability: untraced - harness self-test; the golden-frame harness has no F- contract of its own (EX-002-g1 packet section 2.7)
#[test]
fn the_derived_picture_is_never_parsed() {
    let frame = frame_with(4, 2, "h");
    let text = render_frame(&frame);
    assert!(text.contains("## picture"), "the picture is written");

    let corrupted: String = text
        .lines()
        .map(|line| {
            if line.starts_with('|') {
                "|GARBAGE THAT IS NOT A FRAME|".to_owned()
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert_ne!(
        corrupted, text,
        "the fixture must really have changed the picture"
    );

    let parsed = parse_frame(&corrupted).expect("still parses");
    assert_eq!(parsed, frame, "the corrupted picture changed nothing");
}

/// Only cells that differ from a blank are written, so a mostly-empty frame
/// stays small — the size concession the Delight reviewer accepted explicitly.
// traceability: untraced - harness self-test; the golden-frame harness has no F- contract of its own (EX-002-g1 packet section 2.7)
#[test]
fn only_non_blank_cells_are_written() {
    let frame = frame_with(80, 24, "h");
    let text = render_frame(&frame);
    let cell_lines = text.lines().filter(|l| l.starts_with("r=")).count();
    assert_eq!(
        cell_lines, 1,
        "1920 cells, one of them non-blank, one cell line"
    );
    assert_eq!(
        parse_frame(&text).expect("parses"),
        frame,
        "and the omitted cells come back as blanks"
    );
}

/// A mismatch against a stored golden writes `.actual` beside it and leaves the
/// golden untouched, so the diff between the two is the review artifact.
// traceability: untraced - harness self-test; the golden-frame harness has no F- contract of its own (EX-002-g1 packet section 2.7)
#[test]
fn a_mismatch_writes_actual_and_leaves_the_golden_untouched() {
    let dir = scratch_dir("mismatch");
    let golden = dir.join("scene.frame");
    let stored = frame_with(4, 3, "h");
    fs::write(&golden, render_frame(&stored)).expect("write the golden");
    let before = fs::read_to_string(&golden).expect("read back");

    let mut actual = stored.clone();
    actual
        .set_cell(CellPosition { row: 0, col: 0 }, Cell::source("j", 1))
        .expect("in bounds");

    let outcome = compare_against_golden(&actual, &golden).expect("io");
    let GoldenOutcome::Mismatch {
        actual_path,
        mismatch,
        ..
    } = &outcome
    else {
        panic!("expected a mismatch, got {outcome:?}");
    };
    assert_eq!(mismatch.cells_differing, 1);
    assert!(actual_path.exists(), ".actual is written");
    assert_eq!(
        fs::read_to_string(&golden).expect("read back"),
        before,
        "the golden itself is never rewritten"
    );
    assert_eq!(
        fs::read_to_string(actual_path).expect("read .actual"),
        render_frame(&actual),
        ".actual holds the frame that was just rendered"
    );
    fs::remove_dir_all(&dir).ok();
}

// --- editxr #53 and #54: fields that reported a number nobody measured ----

/// editxr #53. A zero-area frame is vacuous **before** the golden is opened, so
/// the outcome must not claim the golden's size.
///
/// The old code returned `expected_area: 0` from that branch — a literal dressed
/// as a measurement. The golden here holds 1920 cells, so the claim was not just
/// unmeasured but false, and by reporting both sides as empty it pointed the
/// reader at the golden when the only zero-area thing is the frame their code
/// just produced.
// traceability: untraced - harness self-test; the golden-frame harness has no F- contract of its own (EX-002-g1 packet section 2.7)
#[test]
fn a_zero_area_frame_does_not_claim_an_area_for_a_golden_it_never_opened() {
    let dir = scratch_dir("zeroarea");
    let golden = dir.join("scene.frame");
    let stored = frame_with(80, 24, "h");
    fs::write(&golden, render_frame(&stored)).expect("write a real golden");
    assert_eq!(
        stored.area(),
        1920,
        "the golden must be substantial, or this proves nothing"
    );

    let empty = Frame::blank(0, 0, AmbiguousWidth::Narrow);
    let outcome = compare_against_golden(&empty, &golden).expect("io");

    let GoldenOutcome::Vacuous { reason, .. } = &outcome else {
        panic!("a zero-area frame is vacuous, got {outcome:?}");
    };
    let Vacuity::ZeroArea {
        expected_area,
        actual_area,
    } = reason
    else {
        panic!("expected ZeroArea, got {reason:?}");
    };
    assert_eq!(
        *expected_area, None,
        "the golden was never opened, so its area is unknown and must be reported as unknown"
    );
    assert_eq!(
        *actual_area, 0,
        "the rendered frame's area IS measured: it is in hand"
    );
    fs::remove_dir_all(&dir).ok();
}

/// editxr #53, the sentence a human reads.
///
/// Asserted as an absence as well as a presence: the message must not contain a
/// number for the golden, because the number it used to print was wrong in the
/// direction that misdirects.
// traceability: untraced - harness self-test; the golden-frame harness has no F- contract of its own (EX-002-g1 packet section 2.7)
#[test]
fn the_zero_area_message_says_the_golden_was_not_opened() {
    let dir = scratch_dir("zeroareamsg");
    let golden = dir.join("scene.frame");
    fs::write(&golden, render_frame(&frame_with(80, 24, "h"))).expect("write a real golden");

    let outcome =
        compare_against_golden(&Frame::blank(0, 0, AmbiguousWidth::Narrow), &golden).expect("io");
    let rendered = outcome.to_string();

    assert!(
        rendered.contains("the rendered frame has zero area"),
        "the message must name WHICH side is empty; got {rendered:?}"
    );
    assert!(
        rendered.contains("the golden was not opened and its size is unknown"),
        "and must say the golden's size is unknown; got {rendered:?}"
    );
    assert!(
        !rendered.contains("golden area"),
        "and must NOT print a number for a golden it never read; got {rendered:?}"
    );
    assert!(
        rendered.contains("do NOT copy this over"),
        "the #49 warning is still there; got {rendered:?}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// editxr #54. When the grids are different sizes, nothing is walked — and the
/// count of cells walked is zero, not the expected frame's area.
///
/// All of `FrameMismatch`'s fields are `pub`, in a crate whose purpose is to be
/// read by other crates' tests, so a Wave 3 test reading `cells_examined`
/// directly would have taken a true number about the wrong thing for a count of
/// work done.
// traceability: untraced - harness self-test; the golden-frame harness has no F- contract of its own (EX-002-g1 packet section 2.7)
#[test]
fn a_dimension_mismatch_reports_zero_cells_examined() {
    let expected = frame_with(4, 3, "h");
    let actual = frame_with(5, 3, "h");
    let FrameComparison::Mismatch(mismatch) = compare_frames(&expected, &actual) else {
        panic!("different sizes are a mismatch");
    };
    assert!(!mismatch.grids_compared);
    assert_eq!(
        mismatch.cells_examined, 0,
        "no cell was walked, so the count of cells walked is zero"
    );
    assert_eq!(mismatch.cells_differing, 0);
}

/// Delight S1 on #55. The two-frame message must not call the expected side a
/// **golden**, because on the only path that renders it there is no golden.
///
/// `compare_against_golden` returns on its own zero-area guard and its
/// empty-golden guard before `compare_frames`'s guard can fire, so this branch
/// is reached only from a direct `compare_frames` call — where "expected" is a
/// frame the caller passed in. Asserted as an **absence**: the word must not be
/// there, not merely be outnumbered by neutral ones.
// traceability: untraced - harness self-test; the golden-frame harness has no F- contract of its own (EX-002-g1 packet section 2.7)
#[test]
fn the_two_frame_zero_area_message_does_not_call_the_expected_side_a_golden() {
    let rendered = compare_frames(
        &frame_with(4, 3, "h"),
        &Frame::blank(0, 0, AmbiguousWidth::Narrow),
    );
    let FrameComparison::Vacuous(reason) = rendered else {
        panic!("a zero-area frame on either side is vacuous");
    };
    let text = reason.to_string();

    assert!(
        !text.contains("golden"),
        "there is no golden on this path, so the message must not name one; got {text:?}"
    );
    assert!(
        text.contains("expected frame area 12"),
        "and it names the expected frame neutrally; got {text:?}"
    );
    assert!(text.contains("rendered frame area 0"), "got {text:?}");
}

/// The other direction, so the fix is a correction and not an over-correction:
/// when **both** frames are in hand, both areas are measurements and both are
/// reported.
// traceability: untraced - harness self-test; the golden-frame harness has no F- contract of its own (EX-002-g1 packet section 2.7)
#[test]
fn a_two_frame_zero_area_comparison_still_reports_both_areas() {
    let empty = Frame::blank(0, 0, AmbiguousWidth::Narrow);
    let real = frame_with(4, 3, "h");
    let FrameComparison::Vacuous(Vacuity::ZeroArea {
        expected_area,
        actual_area,
    }) = compare_frames(&real, &empty)
    else {
        panic!("a zero-area frame on either side is vacuous");
    };
    assert_eq!(
        expected_area,
        Some(12),
        "both frames were in hand, so the golden-side area is a measurement, not an unknown"
    );
    assert_eq!(actual_area, 0);
}

/// A golden that exists but holds no cells is vacuous, not a match.
// traceability: untraced - harness self-test; the golden-frame harness has no F- contract of its own (EX-002-g1 packet section 2.7)
#[test]
fn an_empty_golden_is_vacuous_not_a_match() {
    let dir = scratch_dir("emptygolden");
    let golden = dir.join("scene.frame");
    let empty = Frame::blank(0, 0, AmbiguousWidth::Narrow);
    fs::write(&golden, render_frame(&empty)).expect("write the golden");

    let outcome = compare_against_golden(&frame_with(4, 3, "h"), &golden).expect("io");
    assert!(
        matches!(
            outcome,
            GoldenOutcome::Vacuous {
                reason: Vacuity::GoldenEmpty { .. },
                ..
            }
        ),
        "expected a vacuous outcome, got {outcome:?}"
    );
    assert!(!outcome.is_match());
    fs::remove_dir_all(&dir).ok();
}

/// A golden that matches is the only outcome that passes, and it still reports
/// the cell count.
// traceability: untraced - harness self-test; the golden-frame harness has no F- contract of its own (EX-002-g1 packet section 2.7)
#[test]
fn a_matching_golden_is_the_only_passing_outcome() {
    let dir = scratch_dir("match");
    let golden = dir.join("scene.frame");
    let frame = frame_with(4, 3, "h");
    fs::write(&golden, render_frame(&frame)).expect("write the golden");

    let outcome = compare_against_golden(&frame, &golden).expect("io");
    assert!(outcome.is_match(), "got {outcome:?}");
    assert!(matches!(
        outcome,
        GoldenOutcome::Match { cells_examined: 12 }
    ));
    assert!(
        !dir.join("scene.frame.actual").exists(),
        "a match writes no .actual"
    );
    fs::remove_dir_all(&dir).ok();
}

/// `Color::Default` is not black, and the stored form keeps them apart.
///
/// `EARS-DLT-014` is decidable only if "this cell sets no colour" and "this cell
/// is explicitly black" are different facts.
// traceability: untraced - harness self-test; the golden-frame harness has no F- contract of its own (EX-002-g1 packet section 2.7)
#[test]
fn an_unset_colour_is_not_black() {
    let mut unset = frame_with(2, 1, "h");
    let mut black = unset.clone();
    let mut cell = Cell::source("h", 1);
    cell.fg = Color::Rgb(0, 0, 0);
    black
        .set_cell(CellPosition { row: 0, col: 0 }, cell)
        .expect("in bounds");

    assert!(
        matches!(compare_frames(&unset, &black), FrameComparison::Mismatch(_)),
        "default and explicit black must not compare equal"
    );
    assert!(render_frame(&unset).contains("fg=default"));
    assert!(render_frame(&black).contains("fg=rgb(0,0,0)"));

    unset.set_capabilities(CapabilitySet::none());
    assert_eq!(unset.capabilities().to_field(), "none");
}
