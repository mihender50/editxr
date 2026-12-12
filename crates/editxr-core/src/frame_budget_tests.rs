use super::*;
use crate::frame::{AmbiguousWidth, CellPosition};
use crate::runtime_budget::{BudgetLimits, MAX_POOL_BYTES};
use std::sync::{Arc, Barrier};
use std::thread;

const EFFECT: BudgetPool = BudgetPool::EffectCompletion;
const VIEW_A: FrameView = FrameView {
    view_id: 1,
    projection_generation: 0,
};
const VIEW_B: FrameView = FrameView {
    view_id: 2,
    projection_generation: 0,
};

fn budget_with_effect(effect_bytes: usize) -> ByteBudget {
    ByteBudget::with_limits(BudgetLimits {
        effect_completion_bytes: effect_bytes,
        projection_cache_bytes: MAX_POOL_BYTES,
    })
    .unwrap()
}

fn owner() -> (ByteBudget, FrameSlotOwner) {
    let budget = ByteBudget::default();
    let owner = FrameSlotOwner::new(budget.clone());
    (budget, owner)
}

fn geometry(rows: u16, columns: u16) -> FrameGeometry {
    FrameGeometry::checked(rows, columns).unwrap()
}

/// Capacity for a blank frame: the cell grid plus one padded one-byte glyph per cell.
fn blank_capacity(rows: u16, columns: u16) -> FrameCapacity {
    let geometry = geometry(rows, columns);
    FrameCapacity::checked(&[
        AllocationCharge::cell_grid(geometry).unwrap(),
        AllocationCharge::glyph_text(geometry, 1).unwrap(),
    ])
    .unwrap()
}

fn blank_frame(rows: u16, columns: u16) -> Frame {
    Frame::blank(columns, rows, AmbiguousWidth::default())
}

fn padded(capacity: usize) -> usize {
    (capacity + ALLOCATION_HEADER_BYTES + ALLOCATION_ALIGNMENT - 1) & !(ALLOCATION_ALIGNMENT - 1)
}

fn snapshot(owner: &FrameSlotOwner) -> (usize, bool) {
    let snapshot = owner.snapshot();
    (snapshot.live_backings, snapshot.pending_held)
}

/// Reserve, build a blank 80x24 frame and install it in one step.
fn install_blank(owner: &FrameSlotOwner, view: FrameView) -> DisplayedFrame {
    let permit = owner.try_reserve(view, blank_capacity(24, 80)).unwrap();
    owner
        .try_install(permit.complete(blank_frame(24, 80)).unwrap())
        .unwrap()
}

// ---- geometry and capacity admission ----

#[test]
fn zero_geometry_is_suspended_not_allocated() {
    for (rows, columns) in [(0, 80), (24, 0), (0, 0)] {
        assert_eq!(
            FrameGeometry::checked(rows, columns),
            Err(FrameBudgetError::ZeroGeometry { rows, columns })
        );
    }
}

#[test]
fn oversized_geometry_is_refused_without_truncation() {
    for (rows, columns) in [
        (513, 1),
        (1, 1025),
        (512, 1024),
        (257, 256),
        (u16::MAX, u16::MAX),
    ] {
        assert_eq!(
            FrameGeometry::checked(rows, columns),
            Err(FrameBudgetError::GeometryTooLarge { rows, columns })
        );
    }
    assert_eq!(geometry(256, 256).cells(), MAX_FRAME_CELLS);
    assert_eq!(geometry(512, 128).cells(), MAX_FRAME_CELLS);
    assert_eq!(geometry(64, 1024).cells(), MAX_FRAME_CELLS);
    assert_eq!(geometry(24, 80).cells(), 1920);
}

#[test]
fn zero_charge_is_refused() {
    assert_eq!(
        FrameCapacity::checked(&[]),
        Err(FrameBudgetError::ZeroCharge)
    );
    assert_eq!(
        FrameCapacity::checked(&[AllocationCharge::new(ChargeKind::Container, 0)]),
        Err(FrameBudgetError::ZeroCharge)
    );
}

#[test]
fn capacity_pads_headers_alignment_and_backing_overhead() {
    let one_byte = [AllocationCharge::new(ChargeKind::GlyphText, 1)];
    let one = FrameCapacity::checked(&one_byte).unwrap();
    assert_eq!(one.payload_bytes(), padded(1));
    assert_eq!(one.payload_bytes(), 32);
    assert_eq!(
        one.bytes(),
        padded(1) + FrameCapacity::backing_overhead_bytes()
    );
    assert_eq!(
        FrameCapacity::backing_overhead_bytes() % ALLOCATION_ALIGNMENT,
        0
    );

    let mixed = FrameCapacity::checked(&[
        AllocationCharge::new(ChargeKind::CellGrid, 17),
        AllocationCharge::new(ChargeKind::RowTable, 0),
        AllocationCharge::new(ChargeKind::StyleRuns, 16),
    ])
    .unwrap();
    assert_eq!(mixed.payload_bytes(), padded(17) + padded(16));

    let geometry = geometry(24, 80);
    let grid = AllocationCharge::cell_grid(geometry).unwrap();
    assert_eq!(grid.capacity_bytes(), 1920 * size_of::<Cell>());
    let glyphs = AllocationCharge::glyph_text(geometry, 1).unwrap();
    assert_eq!(glyphs.capacity_bytes(), 1920 * padded(1));
    assert_eq!(glyphs.kind(), ChargeKind::GlyphText);
}

#[test]
fn exact_slot_edge_admits_and_one_byte_over_is_capacity_exceeded() {
    let payload_max = MAX_FRAME_SLOT_BYTES - FrameCapacity::backing_overhead_bytes();
    assert_eq!(payload_max % ALLOCATION_ALIGNMENT, 0);
    let edge = payload_max - ALLOCATION_HEADER_BYTES;
    let exact =
        FrameCapacity::checked(&[AllocationCharge::new(ChargeKind::GlyphText, edge)]).unwrap();
    assert_eq!(exact.bytes(), MAX_FRAME_SLOT_BYTES);

    let over = FrameCapacity::checked(&[AllocationCharge::new(ChargeKind::GlyphText, edge + 1)]);
    assert_eq!(
        over,
        Err(FrameBudgetError::FrameCapacityExceeded {
            requested: MAX_FRAME_SLOT_BYTES + ALLOCATION_ALIGNMENT,
            maximum: MAX_FRAME_SLOT_BYTES,
        })
    );

    let (budget, owner) = owner();
    let permit = owner.try_reserve(VIEW_A, exact).unwrap();
    assert_eq!(budget.used(EFFECT), MAX_FRAME_SLOT_BYTES);
    drop(permit);
    assert_eq!(budget.used(EFFECT), 0);
}

#[test]
fn capacity_arithmetic_overflow_is_typed() {
    assert_eq!(
        FrameCapacity::checked(&[AllocationCharge::new(ChargeKind::Container, usize::MAX)]),
        Err(FrameBudgetError::Overflow)
    );
    assert_eq!(
        FrameCapacity::checked(&[
            AllocationCharge::new(ChargeKind::Container, usize::MAX - ALLOCATION_HEADER_BYTES),
            AllocationCharge::new(ChargeKind::Container, 1),
        ]),
        Err(FrameBudgetError::Overflow)
    );
    assert_eq!(
        AllocationCharge::glyph_text(geometry(24, 80), usize::MAX),
        Err(FrameBudgetError::Overflow)
    );
    assert_eq!(
        AllocationCharge::glyph_text(geometry(256, 256), usize::MAX / 2),
        Err(FrameBudgetError::Overflow)
    );
}

// ---- shared owner, two slots ----

#[test]
fn two_views_share_one_owner_and_two_slots() {
    let (budget, owner) = owner();
    let view_a = owner.clone();
    let view_b = owner.clone();
    assert!(view_a.same_owner(&view_b));
    assert!(owner.shares_budget(&budget));
    assert!(!owner.same_owner(&FrameSlotOwner::new(budget.clone())));

    let capacity = blank_capacity(24, 80);
    let permit_a = view_a.try_reserve(VIEW_A, capacity).unwrap();
    assert_eq!(snapshot(&owner), (1, true));
    assert_eq!(budget.used(EFFECT), capacity.bytes());

    // The single pending slot is held, so the second view sees pressure.
    assert_eq!(
        view_b.try_reserve(VIEW_B, capacity).unwrap_err(),
        FrameBudgetError::SlotPressure {
            live: 1,
            pending: true
        }
    );
    assert_eq!(snapshot(&owner), (1, true));

    let displayed_a = owner
        .try_install(permit_a.complete(blank_frame(24, 80)).unwrap())
        .unwrap();
    assert_eq!(displayed_a.view(), VIEW_A);
    assert_eq!(snapshot(&owner), (1, false));

    let permit_b = view_b.try_reserve(VIEW_B, capacity).unwrap();
    assert_eq!(snapshot(&owner), (2, true));
    assert_eq!(permit_b.view(), VIEW_B);
    drop(permit_b);
    drop(displayed_a);
    assert_eq!(snapshot(&owner), (0, false));
    assert_eq!(budget.used(EFFECT), 0);
}

#[test]
fn third_live_backing_is_refused_as_pressure() {
    let (_budget, owner) = owner();
    let capacity = blank_capacity(24, 80);
    let first = install_blank(&owner, VIEW_A);
    let second = install_blank(&owner, VIEW_A);
    assert!(!first.is_current());
    assert!(second.is_current());
    assert_eq!(snapshot(&owner), (2, false));

    // Two live backings: the superseded frame is still retained, so the next
    // reservation is pressure. Nothing evicts the old frame.
    assert_eq!(
        owner.try_reserve(VIEW_B, capacity).unwrap_err(),
        FrameBudgetError::SlotPressure {
            live: 2,
            pending: false
        }
    );
    assert_eq!(snapshot(&owner), (2, false));
    assert_eq!(first.width(), 80);

    drop(first);
    assert_eq!(snapshot(&owner), (1, false));
    let permit = owner.try_reserve(VIEW_B, capacity).unwrap();
    assert_eq!(snapshot(&owner), (2, true));
    drop(permit);
    drop(second);
    assert_eq!(snapshot(&owner), (0, false));
}

#[test]
fn completion_credit_saturation_rolls_back_slot() {
    let capacity = blank_capacity(24, 80);
    let budget = budget_with_effect(capacity.bytes());
    let owner = FrameSlotOwner::new(budget.clone());
    let competitor = budget.try_reserve(EFFECT, 1).unwrap();

    let refused = owner.try_reserve(VIEW_A, capacity).unwrap_err();
    assert!(matches!(
        refused,
        FrameBudgetError::CompletionCredit(BudgetError::Exhausted { pool: EFFECT, .. })
    ));
    // The slot taken for the attempt was returned before the refusal surfaced.
    assert_eq!(snapshot(&owner), (0, false));
    assert_eq!(budget.used(EFFECT), 1);

    drop(competitor);
    let permit = owner.try_reserve(VIEW_A, capacity).unwrap();
    assert_eq!(snapshot(&owner), (1, true));
    assert_eq!(budget.used(EFFECT), capacity.bytes());
    permit.cancel();
    assert_eq!(snapshot(&owner), (0, false));
    assert_eq!(budget.used(EFFECT), 0);
}

#[test]
fn refused_admission_leaves_displayed_frame_untouched() {
    let capacity = blank_capacity(24, 80);
    let budget = budget_with_effect(capacity.bytes());
    let owner = FrameSlotOwner::new(budget.clone());
    let displayed = install_blank(&owner, VIEW_A);
    assert_eq!(budget.used(EFFECT), 0);
    let competitor = budget.try_reserve(EFFECT, capacity.bytes()).unwrap();

    assert!(matches!(
        owner.try_reserve(VIEW_B, capacity).unwrap_err(),
        FrameBudgetError::CompletionCredit(BudgetError::Exhausted { .. })
    ));
    assert!(displayed.is_current());
    assert_eq!(snapshot(&owner), (1, false));
    drop(competitor);
    drop(displayed);
    assert_eq!(snapshot(&owner), (0, false));
}

// ---- cancellation and release ----

#[test]
fn cancelled_permit_releases_slot_and_credit() {
    let (budget, owner) = owner();
    let capacity = blank_capacity(24, 80);
    let permit = owner.try_reserve(VIEW_A, capacity).unwrap();
    assert!(permit.belongs_to(&owner));
    assert_eq!(permit.capacity(), capacity);
    assert_eq!(snapshot(&owner), (1, true));
    assert_eq!(budget.used(EFFECT), capacity.bytes());

    permit.cancel();
    assert_eq!(snapshot(&owner), (0, false));
    assert_eq!(budget.used(EFFECT), 0);

    // Repeated reserve/cancel neither leaks a slot nor drifts the credit.
    for _ in 0..3 {
        drop(owner.try_reserve(VIEW_A, capacity).unwrap());
    }
    assert_eq!(snapshot(&owner), (0, false));
    assert_eq!(budget.used(EFFECT), 0);
}

#[test]
fn dropped_completed_frame_releases_slot_and_credit() {
    let (budget, owner) = owner();
    let capacity = blank_capacity(24, 80);
    let completed = owner
        .try_reserve(VIEW_A, capacity)
        .unwrap()
        .complete(blank_frame(24, 80))
        .unwrap();
    assert!(completed.is_sole_handle());
    assert_eq!(completed.capacity(), capacity);
    assert_eq!(snapshot(&owner), (1, true));
    assert_eq!(budget.used(EFFECT), capacity.bytes());

    let descriptor_alias = completed.clone();
    assert!(!completed.is_sole_handle());
    drop(completed);
    // The queued descriptor alias still retains the slot and the credit.
    assert_eq!(snapshot(&owner), (1, true));
    assert_eq!(budget.used(EFFECT), capacity.bytes());
    drop(descriptor_alias);
    assert_eq!(snapshot(&owner), (0, false));
    assert_eq!(budget.used(EFFECT), 0);
}

#[test]
fn undersized_capacity_refuses_completion_and_releases() {
    let (budget, owner) = owner();
    let small = blank_capacity(1, 1);
    let permit = owner.try_reserve(VIEW_A, small).unwrap();
    let refused = permit.complete(blank_frame(24, 80)).unwrap_err();
    assert!(matches!(
        refused,
        FrameBudgetError::PayloadExceedsCapacity { minimum, capacity }
            if minimum > capacity && capacity == small.payload_bytes()
    ));
    assert_eq!(snapshot(&owner), (0, false));
    assert_eq!(budget.used(EFFECT), 0);
}

#[test]
fn completion_measures_retained_glyph_capacity() {
    let (_budget, owner) = owner();
    let capacity = blank_capacity(2, 2);
    let mut frame = blank_frame(2, 2);
    let mut glyph = String::with_capacity(4096);
    glyph.push('x');
    frame
        .set_cell(
            CellPosition { row: 0, col: 0 },
            Cell {
                glyph,
                ..Cell::blank()
            },
        )
        .unwrap();
    let permit = owner.try_reserve(VIEW_A, capacity).unwrap();
    assert!(matches!(
        permit.complete(frame).unwrap_err(),
        FrameBudgetError::PayloadExceedsCapacity { .. }
    ));
    assert_eq!(snapshot(&owner), (0, false));
}

#[test]
fn zero_area_and_oversized_frames_are_refused_at_completion() {
    let (budget, owner) = owner();
    let capacity = blank_capacity(24, 80);

    let permit = owner.try_reserve(VIEW_A, capacity).unwrap();
    assert_eq!(
        permit.complete(blank_frame(0, 80)).unwrap_err(),
        FrameBudgetError::ZeroGeometry {
            rows: 0,
            columns: 80
        }
    );
    assert_eq!(snapshot(&owner), (0, false));

    let permit = owner.try_reserve(VIEW_A, capacity).unwrap();
    assert_eq!(
        permit.complete(blank_frame(1, 1025)).unwrap_err(),
        FrameBudgetError::GeometryTooLarge {
            rows: 1,
            columns: 1025
        }
    );
    assert_eq!(snapshot(&owner), (0, false));
    assert_eq!(budget.used(EFFECT), 0);
}

// ---- installation ----

#[test]
fn install_transfers_slot_without_new_backing() {
    let (budget, owner) = owner();
    let capacity = blank_capacity(24, 80);
    let completed = owner
        .try_reserve(VIEW_A, capacity)
        .unwrap()
        .complete(blank_frame(24, 80))
        .unwrap();
    let corner = CellPosition { row: 23, col: 79 };
    let before: *const Cell = completed.cell(corner).unwrap();
    assert_eq!(snapshot(&owner), (1, true));

    let displayed = owner.try_install(completed).unwrap();
    let after: *const Cell = displayed.cell(corner).unwrap();
    assert!(std::ptr::eq(before, after), "cells were copied on install");
    assert_eq!(snapshot(&owner), (1, false));
    assert_eq!(displayed.generation(), 1);
    assert_eq!(owner.installed_generation(), 1);
    assert!(displayed.is_current());
    assert_eq!((displayed.width(), displayed.height()), (80, 24));
    assert_eq!(budget.used(EFFECT), 0);
}

#[test]
fn install_releases_completion_credit_but_retains_slot() {
    let (budget, owner) = owner();
    let capacity = blank_capacity(24, 80);
    let completed = owner
        .try_reserve(VIEW_A, capacity)
        .unwrap()
        .complete(blank_frame(24, 80))
        .unwrap();
    assert_eq!(budget.used(EFFECT), capacity.bytes());

    let displayed = owner.try_install(completed).unwrap();
    assert_eq!(budget.used(EFFECT), 0);
    assert_eq!(displayed.capacity(), capacity);
    assert_eq!(snapshot(&owner), (1, false));

    // The slot, not the credit, still owns the frame allocation.
    let permit = owner.try_reserve(VIEW_B, capacity).unwrap();
    assert_eq!(snapshot(&owner), (2, true));
    drop(permit);
    drop(displayed);
    assert_eq!(snapshot(&owner), (0, false));
}

#[test]
fn aliased_completed_frame_refuses_install_and_is_returned() {
    let (budget, owner) = owner();
    let capacity = blank_capacity(24, 80);
    let completed = owner
        .try_reserve(VIEW_A, capacity)
        .unwrap()
        .complete(blank_frame(24, 80))
        .unwrap();
    let alias = completed.clone();

    let refusal = owner.try_install(completed).unwrap_err();
    assert_eq!(refusal.error, FrameBudgetError::Aliased);
    assert_eq!(snapshot(&owner), (1, true));
    assert_eq!(budget.used(EFFECT), capacity.bytes());
    let completed = refusal.completed;
    assert_eq!(completed.view(), VIEW_A);

    drop(alias);
    let displayed = owner.try_install(completed).unwrap();
    assert_eq!(snapshot(&owner), (1, false));
    assert_eq!(budget.used(EFFECT), 0);
    drop(displayed);
    assert_eq!(snapshot(&owner), (0, false));
}

#[test]
fn foreign_owner_completed_frame_is_refused() {
    let (budget, owner) = owner();
    let other = FrameSlotOwner::new(budget.clone());
    let capacity = blank_capacity(24, 80);
    let completed = owner
        .try_reserve(VIEW_A, capacity)
        .unwrap()
        .complete(blank_frame(24, 80))
        .unwrap();
    assert!(completed.belongs_to(&owner));
    assert!(!completed.belongs_to(&other));

    let refusal = other.try_install(completed).unwrap_err();
    assert_eq!(refusal.error, FrameBudgetError::ForeignOwner);
    assert_eq!(snapshot(&owner), (1, true));
    assert_eq!(snapshot(&other), (0, false));
    assert_eq!(other.installed_generation(), 0);
    assert_eq!(budget.used(EFFECT), capacity.bytes());

    let displayed = owner.try_install(refusal.completed).unwrap();
    assert!(displayed.belongs_to(&owner));
    assert_eq!(snapshot(&owner), (1, false));
    assert_eq!(snapshot(&other), (0, false));
}

#[test]
fn retained_displayed_aliases_keep_slot_until_last_drop() {
    let (_budget, owner) = owner();
    let capacity = blank_capacity(24, 80);
    let first = install_blank(&owner, VIEW_A);
    let renderer_alias = first.clone();
    assert_eq!(renderer_alias.generation(), first.generation());

    let second = install_blank(&owner, VIEW_A);
    assert_eq!(snapshot(&owner), (2, false));
    drop(first);
    // The renderer still holds the superseded frame: its slot stays live.
    assert_eq!(snapshot(&owner), (2, false));
    assert!(!renderer_alias.is_current());
    assert_eq!(renderer_alias.height(), 24);
    assert!(matches!(
        owner.try_reserve(VIEW_B, capacity),
        Err(FrameBudgetError::SlotPressure { live: 2, .. })
    ));

    drop(renderer_alias);
    assert_eq!(snapshot(&owner), (1, false));
    assert!(second.is_current());
    drop(second);
    assert_eq!(snapshot(&owner), (0, false));
}

#[test]
fn superseded_displayed_frame_is_not_current() {
    let (_budget, owner) = owner();
    let first = install_blank(&owner, VIEW_A);
    assert_eq!(first.generation(), 1);
    assert!(first.is_current());
    drop(first);

    let second = install_blank(&owner, VIEW_B);
    assert_eq!(second.generation(), 2);
    assert_eq!(owner.installed_generation(), 2);
    assert!(second.is_current());
    assert_eq!(second.view(), VIEW_B);
}

// traceability: untraced - diagnostic-output hygiene; ADR-007 bounds frame ownership,
// capacity and the completion descriptor, not how Debug formats a frame
#[test]
fn debug_output_does_not_dump_cells() {
    let (_budget, owner) = owner();
    let capacity = blank_capacity(24, 80);
    let completed = owner
        .try_reserve(VIEW_A, capacity)
        .unwrap()
        .complete(blank_frame(24, 80))
        .unwrap();
    let text = format!("{completed:?}");
    assert!(text.starts_with("CompletedFrame"));
    assert!(!text.contains("glyph"));
    let displayed = owner.try_install(completed).unwrap();
    let text = format!("{displayed:?}");
    assert!(text.starts_with("DisplayedFrame"));
    assert!(text.contains("generation: 1"));
    assert!(!text.contains("glyph"));
}

// ---- concurrency ----

#[test]
fn concurrent_reservers_admit_exactly_one_pending() {
    let (budget, owner) = owner();
    let capacity = blank_capacity(24, 80);
    let threads = 8;
    let start = Arc::new(Barrier::new(threads));
    let finished = Arc::new(Barrier::new(threads));
    let workers: Vec<_> = (0..threads)
        .map(|index| {
            let owner = owner.clone();
            let start = Arc::clone(&start);
            let finished = Arc::clone(&finished);
            thread::spawn(move || {
                start.wait();
                let view = FrameView {
                    view_id: u64::try_from(index).unwrap(),
                    projection_generation: 0,
                };
                let outcome = owner.try_reserve(view, capacity);
                let won = outcome.is_ok();
                if let Err(error) = &outcome {
                    assert!(matches!(
                        error,
                        FrameBudgetError::SlotPressure { .. } | FrameBudgetError::Contended
                    ));
                }
                // Hold any winner until every attempt has been decided.
                finished.wait();
                drop(outcome);
                won
            })
        })
        .collect();
    let winners = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .filter(|won| *won)
        .count();
    assert_eq!(winners, 1);
    assert_eq!(snapshot(&owner), (0, false));
    assert_eq!(budget.used(EFFECT), 0);
}
