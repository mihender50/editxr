//! F-054 construction-envelope regression tests.

use editxr_core::frame::{
    AmbiguousWidth, CapabilitySet, Cell, CellPosition, CellTarget, Color, Frame, FrameObserver,
    Modifiers,
};
use editxr_core::frame_budget::{
    AllocationCharge, ChargeKind, FrameBudgetError, FrameCapacity, FrameGeometry, FrameSlotOwner,
    FrameView,
};
use editxr_core::runtime_budget::ByteBudget;
use std::mem::size_of;

fn padded(n: usize) -> usize {
    if n == 0 {
        0
    } else {
        (n + 16 + 15) & !15
    }
}

fn blank_charge(width: usize, height: usize) -> usize {
    padded(width * height * size_of::<Option<Cell>>())
        + padded(height * size_of::<Option<usize>>())
        + padded(1)
}

fn permit(payload: usize) -> editxr_core::frame_budget::FrameBuildPermit {
    let owner = FrameSlotOwner::new(ByteBudget::default());
    let capacity =
        FrameCapacity::checked(&[AllocationCharge::new(ChargeKind::Container, payload)]).unwrap();
    owner
        .try_reserve(
            FrameView {
                view_id: 1,
                projection_generation: 0,
            },
            capacity,
        )
        .unwrap()
}

fn token() -> String {
    let mut token = String::with_capacity(512);
    token.push_str("capability");
    token
}

// traceability: F-054-UBI-02 - capability allocation is admitted at the exact padded boundary and refused below it.
#[test]
fn fce_01_set_capabilities_charges_tokens_and_refuses_at_exact_boundary() {
    let observer = FrameObserver::default();
    let capacity = token().capacity();
    let boundary = blank_charge(1, 1) + padded(size_of::<String>()) + padded(capacity);
    let exact = observer.build(boundary, || {
        let mut frame = Frame::blank(1, 1, AmbiguousWidth::Narrow);
        frame.set_capabilities(CapabilitySet::from_tokens([token()]));
        frame
    });
    assert!(!exact.construction_refused());
    assert!(!exact.capabilities().is_empty());
    let refused = observer.build(boundary - 1, || {
        let mut frame = Frame::blank(1, 1, AmbiguousWidth::Narrow);
        frame.set_capabilities(CapabilitySet::from_tokens([token()]));
        frame
    });
    assert!(refused.construction_refused());
    assert!(refused.capabilities().is_empty());
    let permit = permit(256);
    let frame = permit.build(|| {
        let mut frame = Frame::blank(1, 1, AmbiguousWidth::Narrow);
        frame.set_capabilities(CapabilitySet::from_tokens([token()]));
        frame
    });
    assert!(matches!(
        permit.complete(frame),
        Err(FrameBudgetError::ConstructionCapacityExceeded { .. })
    ));
}

// traceability: F-054-UBI-02 - spare and replacement gutter vectors consume the build envelope.
#[test]
fn fce_02_set_line_numbers_charges_spare_and_repeat_vector_capacity() {
    let observer = FrameObserver::default();
    let boundary = blank_charge(2, 2);
    let normal = observer.build(boundary, || {
        let mut frame = Frame::blank(2, 2, AmbiguousWidth::Narrow);
        frame.set_line_numbers(2, vec![Some(1)]);
        frame
    });
    assert!(!normal.construction_refused());
    assert!(normal.line_numbers().is_some());
    let oversized = observer.build(boundary, || {
        let mut frame = Frame::blank(2, 2, AmbiguousWidth::Narrow);
        let mut labels = Vec::with_capacity(4096);
        labels.push(Some(1));
        frame.set_line_numbers(2, labels);
        frame
    });
    assert!(oversized.construction_refused());
    assert!(oversized.line_numbers().is_none());
    let repeat = observer.build(boundary, || {
        let mut frame = Frame::blank(2, 2, AmbiguousWidth::Narrow);
        frame.set_line_numbers(2, vec![Some(1)]);
        frame.set_line_numbers(2, vec![Some(2)]);
        frame
    });
    assert!(repeat.construction_refused());
    assert_eq!(repeat.line_numbers().unwrap().labels, vec![Some(1)]);
}

// traceability: F-054-UBI-02 - a refused clone retains no grid, glyphs, capabilities, or gutter payload.
#[test]
fn fce_03_clone_inside_budget_charges_glyphs_capabilities_and_gutter_and_clears_on_refusal() {
    let mut source = Frame::blank(3, 2, AmbiguousWidth::Narrow);
    source
        .set_cell(
            CellPosition { row: 0, col: 0 },
            Cell::source(&"x".repeat(512), 1),
        )
        .unwrap();
    source.set_capabilities(CapabilitySet::from_tokens([token()]));
    source.set_line_numbers(2, vec![Some(1)]);
    source
        .set_overlay_cell(
            CellPosition { row: 0, col: 0 },
            Cell::source(&"o".repeat(512), 1),
        )
        .unwrap();
    let observer = FrameObserver::default();
    let outside = source.clone();
    assert_eq!(outside, source);
    let refused = observer.build(padded(6 * size_of::<Option<Cell>>()), || source.clone());
    assert!(refused.construction_refused());
    assert_eq!(refused.area(), 0);
    assert_eq!(refused.owned_capacity_bytes(), Some(0));
    assert!(refused.capabilities().is_empty());
    assert!(refused.line_numbers().is_none());
    let gutter = source.line_numbers().unwrap();
    let grid = padded(6 * size_of::<Option<Cell>>());
    let cell = padded(
        source
            .cell(CellPosition { row: 0, col: 0 })
            .unwrap()
            .glyph
            .capacity(),
    );
    let blank = padded(
        source
            .cell(CellPosition { row: 1, col: 2 })
            .unwrap()
            .glyph
            .capacity(),
    );
    let capability = padded(size_of::<String>()) + padded(token().capacity());
    let labels = padded(gutter.labels.capacity() * size_of::<Option<usize>>());
    let markers = padded(gutter.diff_markers.capacity() * size_of::<Option<char>>());
    let overlays = padded(gutter.overlays.capacity() * size_of::<(CellPosition, Cell)>());
    let overlay_glyphs: usize = gutter
        .overlays
        .iter()
        .map(|(_, cell)| padded(cell.glyph.capacity()))
        .sum();
    for budget in [
        grid + cell - 1,
        grid + cell + blank + capability - 1,
        grid + cell + blank + capability + labels - 1,
        grid + cell + blank + capability + labels + markers + overlays + overlay_glyphs - 1,
    ] {
        let clone = observer.build(budget, || source.clone());
        assert!(clone.construction_refused(), "budget {budget}");
        assert_eq!(clone.owned_capacity_bytes(), Some(0));
        assert_eq!(clone.area(), 0);
    }
    let exact = grid + cell + blank + capability + labels + markers + overlays + overlay_glyphs;
    let admitted = observer.build(exact, || source.clone());
    assert!(!admitted.construction_refused());
    assert_eq!(admitted, source);
    let permit = permit(128);
    let refused = permit.build(|| source.clone());
    assert!(matches!(
        permit.complete(refused),
        Err(FrameBudgetError::ConstructionCapacityExceeded { .. })
    ));
}

fn literal_cell(glyph: String) -> Cell {
    Cell {
        glyph,
        width: 1,
        fg: Color::Default,
        bg: Color::Default,
        modifiers: Modifiers::default(),
        target: CellTarget::Source,
    }
}

fn exact_capacity(payload_bytes: usize) -> FrameCapacity {
    // FrameCapacity::checked adds ALLOCATION_HEADER_BYTES (16) and aligns up to 16.
    assert!(payload_bytes >= 32 && payload_bytes % 16 == 0);
    FrameCapacity::checked(&[AllocationCharge::new(
        ChargeKind::Container,
        payload_bytes - 16,
    )])
    .unwrap()
}

fn assert_overlay_literal_boundary(observer: &FrameObserver, payload: &str, glyph_charge: usize) {
    let overlay_vec = padded(4 * size_of::<(CellPosition, Cell)>());
    let overlay_boundary = blank_charge(2, 2) + overlay_vec + glyph_charge;
    let overlay_admitted = observer.build(overlay_boundary, || {
        let mut frame = Frame::blank(2, 2, AmbiguousWidth::Narrow);
        frame.set_line_numbers(2, vec![Some(1)]);
        frame
            .set_overlay_cell(
                CellPosition { row: 0, col: 0 },
                literal_cell(payload.to_owned()),
            )
            .unwrap();
        frame
    });
    assert!(!overlay_admitted.construction_refused());
    assert_eq!(overlay_admitted.line_numbers().unwrap().overlays.len(), 1);

    let overlay_refused = observer.build(overlay_boundary - 1, || {
        let mut frame = Frame::blank(2, 2, AmbiguousWidth::Narrow);
        frame.set_line_numbers(2, vec![Some(1)]);
        frame
            .set_overlay_cell(
                CellPosition { row: 0, col: 0 },
                literal_cell(payload.to_owned()),
            )
            .unwrap();
        frame
    });
    assert!(overlay_refused.construction_refused());
    assert!(overlay_refused.line_numbers().unwrap().overlays.is_empty());
    assert_eq!(
        overlay_refused.line_numbers().unwrap().overlays.capacity(),
        0
    );
}

// traceability: F-054-UBI-02 - struct-literal and mutated Cell glyphs are charged before retention in set_cell and set_overlay_cell.
#[test]
fn fce_04_struct_literal_and_mutated_cells_are_charged_at_set_cell_and_set_overlay_cell() {
    let observer = FrameObserver::default();
    let payload = "a".repeat(256);
    let glyph_charge = padded(payload.capacity());
    let cell_boundary = blank_charge(2, 2) + glyph_charge;

    let admitted = observer.build(cell_boundary, || {
        let mut frame = Frame::blank(2, 2, AmbiguousWidth::Narrow);
        frame
            .set_cell(
                CellPosition { row: 0, col: 0 },
                literal_cell(payload.clone()),
            )
            .unwrap();
        frame
    });
    assert!(!admitted.construction_refused());
    assert_eq!(
        admitted
            .cell(CellPosition { row: 0, col: 0 })
            .unwrap()
            .glyph,
        payload
    );

    let refused = observer.build(cell_boundary - 1, || {
        let mut frame = Frame::blank(2, 2, AmbiguousWidth::Narrow);
        frame
            .set_cell(
                CellPosition { row: 0, col: 0 },
                literal_cell(payload.clone()),
            )
            .unwrap();
        frame
    });
    assert!(refused.construction_refused());
    assert_eq!(
        refused.cell(CellPosition { row: 0, col: 0 }).unwrap().glyph,
        " "
    );

    assert_overlay_literal_boundary(&observer, &payload, glyph_charge);

    // Mutating a Cell::source glyph after construction grows its capacity and must also be charged.
    let mutated_refused = observer.build(blank_charge(2, 2) + padded(1) + 16, || {
        let mut frame = Frame::blank(2, 2, AmbiguousWidth::Narrow);
        let mut cell = Cell::source("x", 1);
        cell.glyph.reserve(256);
        frame
            .set_cell(CellPosition { row: 0, col: 0 }, cell)
            .unwrap();
        frame
    });
    assert!(mutated_refused.construction_refused());
    assert_eq!(
        mutated_refused
            .cell(CellPosition { row: 0, col: 0 })
            .unwrap()
            .glyph,
        " "
    );
    drop((admitted, refused, mutated_refused));
    assert_eq!(observer.live(), 0);
}

// traceability: F-054-UBI-02 - Frame::blank refuses before allocating its dense grid when even blank.glyph exceeds the envelope.
#[test]
fn fce_05_blank_refuses_before_allocating_grid_when_blank_glyph_exceeds_budget() {
    let observer = FrameObserver::default();
    let boundary = blank_charge(4, 4);
    let refused = observer.build(boundary - 1, || Frame::blank(4, 4, AmbiguousWidth::Narrow));
    assert!(refused.construction_refused());
    assert_eq!(refused.area(), 0);
    assert_eq!(refused.owned_capacity_bytes(), Some(0));
    assert_eq!(observer.live(), 0);

    let admitted = observer.build(boundary, || Frame::blank(4, 4, AmbiguousWidth::Narrow));
    assert!(!admitted.construction_refused());
    assert_eq!(admitted.area(), 16);
    assert_eq!(observer.live(), 1);
    drop((refused, admitted));
    assert_eq!(observer.live(), 0);
}

// traceability: F-054-UBI-02 - mutating a budgeted frame after permit.build returns still enforces its construction envelope.
#[test]
fn fce_06_post_build_mutations_stay_within_frame_budget_envelope() {
    let tight = blank_charge(2, 2);

    let cap_permit = permit(tight - 16);
    let mut cap_frame = cap_permit.build(|| Frame::blank(2, 2, AmbiguousWidth::Narrow));
    assert!(!cap_frame.construction_refused());
    cap_frame.set_capabilities(CapabilitySet::from_tokens([token()]));
    assert!(cap_frame.construction_refused());
    assert!(cap_frame.capabilities().is_empty());
    assert!(matches!(
        cap_permit.complete(cap_frame),
        Err(FrameBudgetError::ConstructionCapacityExceeded { .. })
    ));

    let cell_permit = permit(tight - 16);
    let mut cell_frame = cell_permit.build(|| Frame::blank(2, 2, AmbiguousWidth::Narrow));
    cell_frame
        .set_cell(
            CellPosition { row: 0, col: 0 },
            literal_cell("z".repeat(128)),
        )
        .unwrap();
    assert!(cell_frame.construction_refused());
    assert_eq!(
        cell_frame
            .cell(CellPosition { row: 0, col: 0 })
            .unwrap()
            .glyph,
        " "
    );
    assert!(matches!(
        cell_permit.complete(cell_frame),
        Err(FrameBudgetError::ConstructionCapacityExceeded { .. })
    ));

    let overlay_permit = permit(tight - 16);
    let mut overlay_frame = overlay_permit.build(|| {
        let mut f = Frame::blank(2, 2, AmbiguousWidth::Narrow);
        f.set_line_numbers(2, vec![Some(1)]);
        f
    });
    overlay_frame
        .set_overlay_cell(
            CellPosition { row: 0, col: 0 },
            literal_cell("o".repeat(128)),
        )
        .unwrap();
    assert!(overlay_frame.construction_refused());
    assert!(overlay_frame.line_numbers().unwrap().overlays.is_empty());
    assert!(matches!(
        overlay_permit.complete(overlay_frame),
        Err(FrameBudgetError::ConstructionCapacityExceeded { .. })
    ));
}

fn build_full_external_frame() -> Frame {
    let mut frame = Frame::blank(3, 2, AmbiguousWidth::Narrow);
    let mut spare_glyph = String::with_capacity(200);
    spare_glyph.push('x');
    frame
        .set_cell(CellPosition { row: 0, col: 0 }, literal_cell(spare_glyph))
        .unwrap();
    frame.set_capabilities(CapabilitySet::from_tokens([token()]));
    let mut labels = Vec::with_capacity(8);
    labels.push(Some(1));
    frame.set_line_numbers(2, labels);
    let mut markers = Vec::with_capacity(6);
    markers.push(Some('+'));
    frame.set_gutter_diff_markers(markers);
    frame
        .set_overlay_cell(
            CellPosition { row: 0, col: 0 },
            literal_cell("q".repeat(128)),
        )
        .unwrap();
    frame
}

// traceability: F-054-UBI-02 - external Frame constructors cannot hide capabilities, overlays, or gutter buffers at completion.
#[test]
fn fce_07_external_frame_constructors_measure_exact_padded_capabilities_gutter_and_overlays() {
    // Regression: a 24x80 blank grid with capabilities/overlays built outside permit.build
    // must not hide those allocations under a blank-cell floor.
    let mut wide = Frame::blank(80, 24, AmbiguousWidth::Narrow);
    let cap_tokens: Vec<String> = (0..200)
        .map(|idx| format!("cap-{idx:03}-{}", "k".repeat(480)))
        .collect();
    wide.set_capabilities(CapabilitySet::from_tokens(cap_tokens));
    wide.set_line_numbers(4, vec![Some(1); 23]);
    for row in 0..23_u16 {
        wide.set_overlay_cell(CellPosition { row, col: 0 }, literal_cell("v".repeat(512)))
            .unwrap();
    }
    let owner = FrameSlotOwner::new(ByteBudget::default());
    let geom = FrameGeometry::checked(24, 80).unwrap();
    let blank_only = FrameCapacity::checked(&[
        AllocationCharge::cell_grid(geom).unwrap(),
        AllocationCharge::glyph_text(geom, 1).unwrap(),
    ])
    .unwrap();
    let p = owner
        .try_reserve(
            FrameView {
                view_id: 1,
                projection_generation: 0,
            },
            blank_only,
        )
        .unwrap();
    assert!(
        matches!(
            p.complete(wide),
            Err(FrameBudgetError::PayloadExceedsCapacity { .. })
        ),
        "external frame capabilities and overlays must not escape completion footprint"
    );

    let sample = build_full_external_frame();
    let gutter = sample.line_numbers().unwrap();
    let exact = padded(6 * size_of::<Option<Cell>>())
        + padded(1)
        + padded(200)
        + padded(size_of::<String>())
        + padded(token().capacity())
        + padded(gutter.labels.capacity() * size_of::<Option<usize>>())
        + padded(gutter.diff_markers.capacity() * size_of::<Option<char>>())
        + padded(gutter.overlays.capacity() * size_of::<(CellPosition, Cell)>())
        + padded(128);
    assert_eq!(sample.owned_padded_bytes(), Some(exact));

    let under = owner
        .try_reserve(
            FrameView {
                view_id: 1,
                projection_generation: 1,
            },
            exact_capacity(exact - 16),
        )
        .unwrap();
    assert_eq!(
        under.complete(sample).unwrap_err(),
        FrameBudgetError::PayloadExceedsCapacity {
            minimum: exact,
            capacity: exact - 16,
        }
    );

    let fit = owner
        .try_reserve(
            FrameView {
                view_id: 1,
                projection_generation: 2,
            },
            exact_capacity(exact),
        )
        .unwrap();
    let completed = fit.complete(build_full_external_frame()).unwrap();
    drop(completed);
    assert_eq!(owner.snapshot().live_backings, 0);
}

// traceability: F-054-UBI-02 - composed() and set_gutter_diff_markers() refuse atomically without partial state.
#[test]
fn fce_08_composed_and_diff_markers_refuse_atomically_without_partial_state() {
    let mut source = Frame::blank(4, 2, AmbiguousWidth::Narrow);
    source
        .set_cell(
            CellPosition { row: 0, col: 0 },
            Cell::source(&"m".repeat(128), 1),
        )
        .unwrap();
    source.set_capabilities(CapabilitySet::from_tokens([token()]));
    source.set_line_numbers(2, vec![Some(1)]);
    source
        .set_overlay_cell(
            CellPosition { row: 0, col: 0 },
            Cell::source(&"o".repeat(128), 1),
        )
        .unwrap();

    let observer = FrameObserver::default();
    // Large enough for blank(4, 2), too small for capabilities + cell copies in composed().
    let refused_composed =
        observer.build(blank_charge(4, 2) + 32, || source.composed().into_owned());
    assert!(refused_composed.construction_refused());
    assert_eq!(refused_composed.area(), 0);
    assert_eq!(refused_composed.owned_capacity_bytes(), Some(0));
    assert!(refused_composed.capabilities().is_empty());

    // set_gutter_diff_markers must fail atomically if the overlay marker glyph charge fails:
    // neither diff_markers nor the existing overlay glyph may be partially mutated.
    let marker_vec = padded(size_of::<Option<char>>());
    let overlay_vec = padded(4 * size_of::<(CellPosition, Cell)>());
    let budget = blank_charge(4, 2) + overlay_vec + padded(1) + marker_vec;
    let marker_refused = observer.build(budget, || {
        let mut frame = Frame::blank(4, 2, AmbiguousWidth::Narrow);
        frame.set_line_numbers(2, vec![Some(1)]);
        frame
            .set_overlay_cell(CellPosition { row: 0, col: 1 }, Cell::source("O", 1))
            .unwrap();
        // Markers vector itself fits (marker_vec), but updating the matching overlay cell at col 1
        // needs one more padded(1)=32 byte glyph charge, which exceeds budget.
        frame.set_gutter_diff_markers(vec![Some('+')]);
        frame
    });
    assert!(marker_refused.construction_refused());
    let gutter = marker_refused.line_numbers().unwrap();
    assert!(gutter.diff_markers.is_empty());
    assert_eq!(gutter.overlays[0].1.glyph, "O");

    drop((refused_composed, marker_refused));
    assert_eq!(observer.live(), 0);
}

// traceability: F-054-UBI-02 - CapabilitySet container vector capacity is charged across from_tokens, set_capabilities, and clone.
#[test]
fn fce_09_capability_set_container_allocation_is_charged_and_bounded() {
    let observer = FrameObserver::default();
    let tokens: Vec<String> = (0..16).map(|i| format!("c{i:02}")).collect();
    let container_bytes = padded(tokens.len() * size_of::<String>());
    let tokens_bytes: usize = tokens.iter().map(|t| padded(t.capacity())).sum();
    let boundary = blank_charge(1, 1) + container_bytes + tokens_bytes;

    // 1) Inside build via CapabilitySet::from_tokens: exact admits, boundary-1 refuses.
    let admitted = observer.build(boundary, || {
        let mut frame = Frame::blank(1, 1, AmbiguousWidth::Narrow);
        frame.set_capabilities(CapabilitySet::from_tokens(tokens.clone()));
        frame
    });
    assert!(!admitted.construction_refused());
    assert_eq!(admitted.capabilities().tokens().count(), 16);

    let refused_from_tokens = observer.build(boundary - 1, || {
        let mut frame = Frame::blank(1, 1, AmbiguousWidth::Narrow);
        frame.set_capabilities(CapabilitySet::from_tokens(tokens.clone()));
        frame
    });
    assert!(refused_from_tokens.construction_refused());
    assert!(refused_from_tokens.capabilities().is_empty());

    // 2) Constructed externally and cloned or moved into set_capabilities: exact admits, boundary-1 refuses.
    let external_caps = CapabilitySet::from_tokens(tokens);
    let refused_clone = observer.build(boundary - 1, || {
        let mut frame = Frame::blank(1, 1, AmbiguousWidth::Narrow);
        frame.set_capabilities(external_caps.clone());
        frame
    });
    assert!(refused_clone.construction_refused());
    assert!(refused_clone.capabilities().is_empty());

    let external_for_move_refusal = external_caps.clone();
    let refused_external = observer.build(boundary - 1, || {
        let mut frame = Frame::blank(1, 1, AmbiguousWidth::Narrow);
        frame.set_capabilities(external_for_move_refusal);
        frame
    });
    assert!(refused_external.construction_refused());
    assert!(refused_external.capabilities().is_empty());

    let admitted_external = observer.build(boundary, || {
        let mut frame = Frame::blank(1, 1, AmbiguousWidth::Narrow);
        frame.set_capabilities(external_caps);
        frame
    });
    assert!(!admitted_external.construction_refused());
    assert_eq!(admitted_external.capabilities().tokens().count(), 16);

    drop((
        admitted,
        refused_from_tokens,
        refused_clone,
        refused_external,
        admitted_external,
    ));
    assert_eq!(observer.live(), 0);
}
