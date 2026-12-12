use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};

const EFFECT: BudgetPool = BudgetPool::EffectCompletion;
const CACHE: BudgetPool = BudgetPool::ProjectionCache;

fn small(effect: usize, cache: usize) -> ByteBudget {
    ByteBudget::with_limits(BudgetLimits {
        effect_completion_bytes: effect,
        projection_cache_bytes: cache,
    })
    .unwrap()
}

#[test]
fn default_caps_are_separate_eight_mib_pools() {
    let budget = ByteBudget::default();
    assert_eq!(budget.limit(EFFECT), 8 * 1024 * 1024);
    assert_eq!(budget.limit(CACHE), 8 * 1024 * 1024);
    let effect = budget.try_reserve(EFFECT, MAX_POOL_BYTES).unwrap();
    let cache = budget.try_reserve(CACHE, MAX_POOL_BYTES).unwrap();
    assert!(matches!(
        budget.try_reserve(EFFECT, 1),
        Err(BudgetError::Exhausted { .. })
    ));
    assert!(matches!(
        budget.try_reserve(CACHE, 1),
        Err(BudgetError::Exhausted { .. })
    ));
    drop((effect, cache));
    assert_eq!((budget.used(EFFECT), budget.used(CACHE)), (0, 0));
}

#[test]
fn oversized_configuration_is_refused_without_clamping() {
    for pool in [EFFECT, CACHE] {
        for requested in [MAX_POOL_BYTES + 1, usize::MAX] {
            let mut limits = BudgetLimits::default();
            match pool {
                EFFECT => limits.effect_completion_bytes = requested,
                CACHE => limits.projection_cache_bytes = requested,
            }
            assert!(
                matches!(ByteBudget::with_limits(limits), Err(BudgetError::InvalidLimit {
                pool: actual, requested: actual_bytes, maximum: MAX_POOL_BYTES,
            }) if actual == pool && actual_bytes == requested)
            );
        }
    }
}

#[test]
fn explicit_zero_cap_disables_pool_and_zero_reservation_is_refused() {
    let budget = small(0, 4);
    assert_eq!(budget.limit(EFFECT), 0);
    assert!(matches!(
        budget.try_reserve(EFFECT, 1),
        Err(BudgetError::Exhausted { .. })
    ));
    assert!(matches!(
        budget.try_reserve(CACHE, 0),
        Err(BudgetError::ZeroBytes)
    ));
    assert_eq!((budget.used(EFFECT), budget.used(CACHE)), (0, 0));
}

#[test]
fn exact_saturation_releases_and_reuses_credit() {
    let budget = small(7, 7);
    let first = budget.try_reserve(EFFECT, 7).unwrap();
    assert_eq!(budget.used(EFFECT), 7);
    assert!(matches!(
        budget.try_reserve(EFFECT, 1),
        Err(BudgetError::Exhausted {
            pool: EFFECT,
            requested: 1,
            used: 7,
            limit: 7,
        })
    ));
    drop(first);
    assert_eq!(budget.used(EFFECT), 0);
    let again = budget.try_reserve(EFFECT, 7).unwrap();
    drop(again);
    assert_eq!(budget.used(EFFECT), 0);
}

#[test]
fn competing_adapters_and_late_clones_share_one_owner() {
    let editor = ByteBudget::default();
    let frame_adapter = editor.clone();
    let diagram_adapter = editor.clone();
    assert!(editor.same_owner(&frame_adapter));
    assert!(!editor.same_owner(&ByteBudget::default()));
    let frame = frame_adapter
        .try_reserve(EFFECT, MAX_POOL_BYTES / 2)
        .unwrap();
    let diagram = diagram_adapter
        .try_reserve(EFFECT, MAX_POOL_BYTES / 2)
        .unwrap();
    let late_adapter = diagram_adapter.clone();
    assert_eq!(late_adapter.used(EFFECT), MAX_POOL_BYTES);
    assert!(matches!(
        late_adapter.try_reserve(EFFECT, 1),
        Err(BudgetError::Exhausted { .. })
    ));
    drop(frame);
    assert_eq!(editor.used(EFFECT), MAX_POOL_BYTES / 2);
    drop(diagram);
    assert_eq!(late_adapter.used(EFFECT), 0);
}

#[test]
fn failed_admission_does_not_run_payload_allocation() {
    let budget = small(1, 1);
    let _held = budget.try_reserve(EFFECT, 1).unwrap();
    let allocations = AtomicUsize::new(0);
    let result = budget.try_reserve(EFFECT, 1).map(|permit| {
        allocations.fetch_add(1, Ordering::Relaxed);
        permit.attach(vec![42_u8])
    });
    assert!(matches!(result, Err(BudgetError::Exhausted { .. })));
    assert_eq!(allocations.load(Ordering::Relaxed), 0);
}

#[test]
fn moved_reservation_and_owner_handles_release_once() {
    let budget = small(5, 5);
    let adapter = budget.clone();
    let permit = adapter.try_reserve(EFFECT, 5).unwrap();
    assert!(permit.belongs_to(&budget));
    assert!(!permit.belongs_to(&small(5, 5)));
    drop(adapter);
    let moved = Some(permit);
    assert_eq!(budget.used(EFFECT), 5);
    drop(moved);
    assert_eq!(budget.used(EFFECT), 0);
}

#[test]
fn early_error_releases_reservation() {
    fn operation(budget: &ByteBudget) -> Result<(), &'static str> {
        let _permit = budget.try_reserve(EFFECT, 5).unwrap();
        Err("allocation preparation refused")
    }
    let budget = small(5, 5);
    assert_eq!(operation(&budget), Err("allocation preparation refused"));
    assert_eq!(budget.used(EFFECT), 0);
}

#[test]
fn unwinding_releases_reservation() {
    let budget = small(5, 5);
    let result = std::panic::catch_unwind(|| {
        let _permit = budget.try_reserve(EFFECT, 5).unwrap();
        panic!("simulated payload constructor failure");
    });
    assert!(result.is_err());
    assert_eq!(budget.used(EFFECT), 0);
}

struct DropProbe {
    budget: ByteBudget,
    observed: Arc<AtomicUsize>,
    drops: Arc<AtomicUsize>,
}

impl Drop for DropProbe {
    fn drop(&mut self) {
        self.observed
            .store(self.budget.used(EFFECT), Ordering::Relaxed);
        self.drops.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn shared_payload_retains_credit_until_last_alias_and_drops_once() {
    let budget = small(7, 7);
    let observed = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));
    let owned = budget.try_reserve(EFFECT, 7).unwrap().attach(DropProbe {
        budget: budget.clone(),
        observed: observed.clone(),
        drops: drops.clone(),
    });
    let second = owned.clone(); // DropProbe deliberately does not implement Clone.
    let third = second.clone();
    drop((owned, second));
    assert_eq!(budget.used(EFFECT), 7);
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    drop(third);
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    assert_eq!(
        observed.load(Ordering::Relaxed),
        7,
        "payload destructor must run before credit release"
    );
    assert_eq!(budget.used(EFFECT), 0);
}

#[test]
fn last_payload_alias_can_move_to_another_thread() {
    let budget = small(8, 8);
    let value = budget.try_reserve(EFFECT, 8).unwrap().attach(42_u32);
    let alias = value.clone();
    drop(value);
    std::thread::spawn(move || assert_eq!(*alias, 42))
        .join()
        .unwrap();
    assert_eq!(budget.used(EFFECT), 0);
}

// traceability: untraced - diagnostic-output hygiene; ADR-007 and ADR-013 bound payload
// ownership and credit, neither states how Debug formats a charged value
#[test]
fn attached_value_read_and_debug_do_not_expose_payload() {
    let budget = small(8, 8);
    let value = budget.try_reserve(EFFECT, 8).unwrap().attach("SECRET");
    assert_eq!(*value, "SECRET");
    assert_eq!(value.bytes(), 8);
    assert_eq!(value.pool(), EFFECT);
    assert!(value.belongs_to(&budget));
    assert!(!format!("{value:?}").contains("SECRET"));
}

#[test]
fn transfer_reserves_destination_and_releases_original_exactly_once() {
    let budget = small(7, 7);
    let mut permit = budget.try_reserve(EFFECT, 7).unwrap();
    for _ in 0..3 {
        permit.try_reclassify(CACHE).unwrap();
        assert_eq!((budget.used(EFFECT), budget.used(CACHE)), (0, 7));
        assert_eq!((permit.pool(), permit.bytes()), (CACHE, 7));
        permit.try_reclassify(EFFECT).unwrap();
        assert_eq!((budget.used(EFFECT), budget.used(CACHE)), (7, 0));
    }
    drop(permit);
    assert_eq!((budget.used(EFFECT), budget.used(CACHE)), (0, 0));
}

#[test]
fn failed_transfer_rolls_back_identity_counters_and_payload() {
    let budget = small(7, 7);
    let mut value = budget.try_reserve(EFFECT, 7).unwrap().attach("retained");
    let cache_busy = budget.try_reserve(CACHE, 1).unwrap();
    assert!(matches!(
        value.try_reclassify(CACHE),
        Err(BudgetError::Exhausted { pool: CACHE, .. })
    ));
    assert_eq!((budget.used(EFFECT), budget.used(CACHE)), (7, 1));
    assert_eq!((value.pool(), value.bytes()), (EFFECT, 7));
    assert_eq!(*value, "retained");
    drop(cache_busy);
    value.try_reclassify(CACHE).unwrap();
    assert_eq!((budget.used(EFFECT), budget.used(CACHE)), (0, 7));
    assert_eq!(*value, "retained");
    drop(value);
    assert_eq!((budget.used(EFFECT), budget.used(CACHE)), (0, 0));
}

#[test]
fn aliased_transfer_refuses_without_changing_either_pool() {
    let budget = small(7, 7);
    let mut value = budget.try_reserve(EFFECT, 7).unwrap().attach(42_u32);
    let alias = value.clone();
    assert_eq!(value.try_reclassify(CACHE), Err(BudgetError::Aliased));
    assert_eq!((budget.used(EFFECT), budget.used(CACHE)), (7, 0));
    assert_eq!((value.pool(), alias.pool()), (EFFECT, EFFECT));
    drop(alias);
    value.try_reclassify(CACHE).unwrap();
    assert_eq!((budget.used(EFFECT), budget.used(CACHE)), (0, 7));
    drop(value);
    assert_eq!(budget.used(CACHE), 0);
}

#[test]
fn same_pool_transfer_is_no_op_at_capacity_even_with_aliases() {
    let budget = small(7, 7);
    let mut value = budget.try_reserve(EFFECT, 7).unwrap().attach(42_u32);
    let alias = value.clone();
    value.try_reclassify(EFFECT).unwrap();
    assert_eq!((budget.used(EFFECT), budget.used(CACHE)), (7, 0));
    drop((value, alias));
    assert_eq!(budget.used(EFFECT), 0);
}

#[test]
fn arithmetic_overflow_is_typed_and_does_not_modify_accounting() {
    let budget = small(7, 7);
    let held = budget.try_reserve(EFFECT, 1).unwrap();
    assert!(matches!(
        budget.try_reserve(EFFECT, usize::MAX),
        Err(BudgetError::Overflow)
    ));
    assert_eq!(budget.used(EFFECT), 1);
    drop(held);
    assert_eq!(budget.used(EFFECT), 0);
    assert!(matches!(
        budget.try_reserve(EFFECT, usize::MAX),
        Err(BudgetError::Exhausted { .. })
    ));
    assert_eq!(budget.used(EFFECT), 0);
}

#[test]
fn concurrent_adapters_cannot_overadmit_one_available_byte() {
    const ADAPTERS: usize = 8;
    let budget = small(1, 1);
    let start = Arc::new(Barrier::new(ADAPTERS));
    let admitted = Arc::new(Barrier::new(ADAPTERS));
    let winners = Arc::new(AtomicUsize::new(0));
    let mut joins = Vec::new();
    for _ in 0..ADAPTERS {
        let budget = budget.clone();
        let start = start.clone();
        let admitted = admitted.clone();
        let winners = winners.clone();
        joins.push(std::thread::spawn(move || {
            start.wait();
            let result = budget.try_reserve(EFFECT, 1);
            match &result {
                Ok(_) => {
                    winners.fetch_add(1, Ordering::Relaxed);
                }
                Err(BudgetError::Exhausted { .. } | BudgetError::Contended { .. }) => {}
                Err(other) => panic!("unexpected admission error: {other:?}"),
            }
            admitted.wait(); // The winner retains its credit until every admission attempted.
            drop(result);
        }));
    }
    for join in joins {
        join.join().unwrap();
    }
    assert_eq!(winners.load(Ordering::Relaxed), 1);
    assert_eq!(budget.used(EFFECT), 0);
}
