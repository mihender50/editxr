use super::*;
use std::collections::HashSet;
use OverscanSide::{Bottom, Left, Right, Top};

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

fn order(plan: &OverscanPlan) -> Vec<(usize, OverscanSide)> {
    plan.fragments()
        .iter()
        .map(|fragment| (fragment.distance, fragment.side))
        .collect()
}

fn middle_plan(top: usize, bottom: usize, left: usize, right: usize) -> OverscanPlan {
    plan_overscan(
        &region(300..310, 200..232),
        DocumentExtent {
            rows: 1000,
            cols: 1000,
        },
        OverscanMargins {
            top,
            bottom,
            left,
            right,
        },
    )
}

// traceability: untraced - OSO-02 fragments are visited by increasing distance, top, bottom, left, right on a tie (EX-386).
// mutant: C9 swap Left and Right in the stable tie order; C10 visit the farthest distance first.
#[test]
fn oso02_fragments_visit_distance_then_top_bottom_left_right() {
    let plan = middle_plan(2, 2, 2, 2);
    assert_eq!(
        order(&plan),
        vec![
            (1, Top),
            (1, Bottom),
            (1, Left),
            (1, Right),
            (2, Top),
            (2, Bottom),
            (2, Left),
            (2, Right),
        ]
    );
}

// traceability: untraced - OSO-02 a side that runs out of margin or document is skipped while the others continue (EX-386).
// mutant: C11 stop the whole order when the first side runs out instead of skipping that side.
#[test]
fn oso02_fragments_skip_a_finished_side_and_keep_the_others() {
    assert_eq!(
        order(&middle_plan(2, 0, 1, 3)),
        vec![
            (1, Top),
            (1, Left),
            (1, Right),
            (2, Top),
            (2, Right),
            (3, Right)
        ]
    );
    // Document edges: three rows above, one below, nothing left, two columns right.
    let near_edges = plan_overscan(
        &region(3..8, 0..6),
        DocumentExtent { rows: 9, cols: 8 },
        margins(MAX_OVERSCAN_MARGIN),
    );
    assert_eq!(
        order(&near_edges),
        vec![
            (1, Top),
            (1, Bottom),
            (1, Right),
            (2, Top),
            (2, Right),
            (3, Top)
        ]
    );
}

// traceability: untraced - OSO-02 each fragment is one row or column at its own distance and no cell is visited twice, corners included (EX-386).
// mutant: C12 give top and bottom fragments only the visible columns, so the corners are never visited; C13 give left and right the widened rows, so corners are visited twice.
#[test]
fn oso02_fragments_cover_every_optional_cell_exactly_once() {
    let plan = middle_plan(3, 3, 3, 3);
    let mut seen = HashSet::new();
    for fragment in plan.fragments() {
        let one_line = match fragment.side {
            OverscanSide::Top | OverscanSide::Bottom => fragment.region.rows.len() == 1,
            OverscanSide::Left | OverscanSide::Right => fragment.region.cols.len() == 1,
        };
        assert!(one_line, "{fragment:?} is not one row or column");
        for cell in cells(&fragment.region) {
            assert!(seen.insert(cell), "{cell:?} visited twice");
        }
    }
    let mut expected = HashSet::new();
    for part in [&plan.top, &plan.bottom, &plan.left, &plan.right] {
        expected.extend(cells(part));
    }
    assert_eq!(seen, expected);
    // The corner above and left of the viewport belongs to the top fragment of its row.
    let top1 = &plan.fragments()[0];
    assert_eq!(top1.region, region(299..300, 197..235));
}

// traceability: untraced - OSO-02 the order holds at the margin limit: 128 distances, 512 fragments, a request one over adds none, and a hand-built oversized plan is cut at the limit (EX-386).
// mutant: C14 start distances at 0; C15 drop the cap on the largest distance.
#[test]
fn oso02_fragments_at_the_margin_limit() {
    let max = i64::try_from(MAX_OVERSCAN_MARGIN).expect("small");
    for (requested, per_side) in [
        (max - 1, MAX_OVERSCAN_MARGIN - 1),
        (max, MAX_OVERSCAN_MARGIN),
        (max + 1, MAX_OVERSCAN_MARGIN),
    ] {
        let plan = plan_overscan(
            &region(300..310, 200..232),
            DocumentExtent {
                rows: 1000,
                cols: 1000,
            },
            OverscanRequest {
                top: requested,
                bottom: requested,
                left: requested,
                right: requested,
            }
            .clamp(),
        );
        let fragments = plan.fragments();
        assert_eq!(fragments.len(), 4 * per_side, "requested {requested}");
        assert_eq!(fragments.first().map(|f| f.distance), Some(1));
        assert_eq!(fragments.last().map(|f| f.distance), Some(per_side));
    }
    let oversized = OverscanPlan {
        top: region(0..300, 0..4),
        ..OverscanPlan::default()
    };
    assert_eq!(oversized.fragments().len(), MAX_OVERSCAN_MARGIN);
    assert!(plan_overscan(
        &region(0..10, 0..10),
        DocumentExtent {
            rows: 100,
            cols: 100
        },
        OverscanMargins::default()
    )
    .fragments()
    .is_empty());
}
