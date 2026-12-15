use super::*;
use std::collections::HashSet;

fn region(rows: Range<usize>, cols: Range<usize>) -> Region {
    Region { rows, cols }
}

fn margins(all: usize) -> OverscanMargins {
    OverscanMargins {
        top: all,
        bottom: all,
        left: all,
        right: all,
    }
}

fn cells(region: &Region) -> HashSet<(usize, usize)> {
    region
        .rows
        .clone()
        .flat_map(|row| region.cols.clone().map(move |col| (row, col)))
        .collect()
}

// traceability: untraced - OSC-01 each requested margin clamps to 0..=128 at limit-1, limit and limit+1 (EX-386).
// mutant: in clamp_margin replace `margin.min(MAX_OVERSCAN_MARGIN)` with `margin` (C1); 129, 1000 and i64::MAX are admitted unclamped.
#[test]
fn osc01_clamp_margin_limits_both_sides() {
    let cases: [(i64, usize); 12] = [
        (i64::MIN, 0),
        (-129, 0),
        (-1, 0),
        (0, 0),
        (1, 1),
        (127, 127),
        (128, 128),
        (129, 128),
        (1000, 128),
        (i64::MAX, 128),
        (64, 64),
        (-64, 0),
    ];
    for (requested, admitted) in cases {
        assert_eq!(clamp_margin(requested), admitted, "requested {requested}");
    }
}

// traceability: untraced - OSC-01 top, bottom, left and right clamp independently (EX-386).
// mutant: in OverscanRequest::clamp read `left` from `self.top` (C2).
#[test]
fn osc01_request_clamps_each_side_independently() {
    let request = OverscanRequest {
        top: -1,
        bottom: 129,
        left: 128,
        right: 0,
    };
    assert_eq!(
        request.clamp(),
        OverscanMargins {
            top: 0,
            bottom: 128,
            left: 128,
            right: 0,
        }
    );
    let swapped = OverscanRequest {
        top: 129,
        bottom: -1,
        left: 0,
        right: 128,
    };
    assert_eq!(
        swapped.clamp(),
        OverscanMargins {
            top: 128,
            bottom: 0,
            left: 0,
            right: 128,
        }
    );
    assert_eq!(
        OverscanRequest::default().clamp(),
        OverscanMargins::default()
    );
}

// traceability: untraced - OSC-02 four regions around a mid-document viewport in rows and columns (EX-386).
// mutant: in plan_overscan build `right_end` from `first_col` instead of `end_col` (C3).
#[test]
fn osc02_plan_regions_around_a_middle_viewport() {
    let visible = region(300..310, 200..232);
    let document = DocumentExtent {
        rows: 1000,
        cols: 1000,
    };
    let plan = plan_overscan(&visible, document, margins(MAX_OVERSCAN_MARGIN));
    assert_eq!(plan.top, region(172..300, 72..360));
    assert_eq!(plan.bottom, region(310..438, 72..360));
    assert_eq!(plan.left, region(300..310, 72..200));
    assert_eq!(plan.right, region(300..310, 232..360));
}

// traceability: untraced - OSC-02 admission stops at the document edges (EX-386).
// mutant: drop `.min(document.rows)` from `bottom_end` (C4) or `.min(document.cols)` from `right_end` (C5).
#[test]
fn osc02_plan_stops_at_document_edges() {
    let visible = region(5..15, 3..10);
    let document = DocumentExtent { rows: 20, cols: 12 };
    let plan = plan_overscan(&visible, document, margins(MAX_OVERSCAN_MARGIN));
    assert_eq!(plan.top, region(0..5, 0..12));
    assert_eq!(plan.bottom, region(15..20, 0..12));
    assert_eq!(plan.left, region(5..15, 0..3));
    assert_eq!(plan.right, region(5..15, 10..12));
}

// traceability: untraced - OSC-02 no cell is admitted twice and none lies inside the viewport (EX-386).
// mutant: give the left region `left_start..right_end` as columns so it overlaps the top and bottom regions (C6).
#[test]
fn osc02_plan_regions_are_disjoint_and_outside_the_viewport() {
    let visible = region(300..310, 200..232);
    let document = DocumentExtent {
        rows: 1000,
        cols: 1000,
    };
    let plan = plan_overscan(&visible, document, margins(MAX_OVERSCAN_MARGIN));
    let inside = cells(&visible);
    let mut seen = HashSet::new();
    let mut total = 0;
    for part in [&plan.top, &plan.bottom, &plan.left, &plan.right] {
        for cell in cells(part) {
            total += 1;
            assert!(!inside.contains(&cell), "{cell:?} is inside the viewport");
            assert!(seen.insert(cell), "{cell:?} admitted twice");
        }
    }
    // 128*288*2 above and below, 10*128*2 left and right.
    assert_eq!(total, 128 * 288 * 2 + 10 * 128 * 2);
}

// traceability: untraced - OSC-02 vertical margin boundary: limit-1, limit and limit+1 requested rows (EX-386).
// mutant: admit one row too many, `end_row.saturating_add(margins.bottom + 1)` (C7).
#[test]
fn osc02_plan_vertical_boundary_at_the_limit() {
    let visible = region(500..510, 0..10);
    let document = DocumentExtent {
        rows: 1000,
        cols: 10,
    };
    for (requested, rows) in [(127, 127), (128, 128), (129, 128)] {
        let plan = plan_overscan(
            &visible,
            document,
            OverscanRequest {
                top: requested,
                bottom: requested,
                left: 0,
                right: 0,
            }
            .clamp(),
        );
        assert_eq!(plan.top.rows.len(), rows, "top for {requested}");
        assert_eq!(plan.bottom.rows.len(), rows, "bottom for {requested}");
    }
}

// traceability: untraced - OSC-02 zero margins and degenerate extents admit nothing and never underflow (EX-386).
// mutant: compute the top start as `first_row.wrapping_sub(margins.top)` (C8); the viewport past the end then yields a huge top row.
#[test]
fn osc02_plan_zero_margins_and_degenerate_extents_are_empty() {
    let visible = region(0..10, 0..10);
    let full = DocumentExtent {
        rows: 100,
        cols: 100,
    };
    let none = plan_overscan(&visible, full, OverscanMargins::default());
    for part in [&none.top, &none.bottom, &none.left, &none.right] {
        assert!(cells(part).is_empty());
    }
    let empty = plan_overscan(&visible, DocumentExtent::default(), margins(128));
    for part in [&empty.top, &empty.bottom, &empty.left, &empty.right] {
        assert!(cells(part).is_empty());
    }
    // A viewport past the end is first clamped to the document, so nothing
    // beyond the extent is admitted and no range is inverted.
    let past = plan_overscan(
        &region(50..60, 50..60),
        DocumentExtent { rows: 20, cols: 20 },
        margins(128),
    );
    assert_eq!(past.top, region(0..20, 0..20));
    assert_eq!(past.bottom, region(20..20, 0..20));
    assert_eq!(past.left, region(20..20, 0..20));
    assert_eq!(past.right, region(20..20, 20..20));
}
