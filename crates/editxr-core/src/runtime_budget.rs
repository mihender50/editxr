//! Shared runtime byte credits (accepted ADR-013 and ADR-007).
//!
//! Create one [`ByteBudget`] per editor and clone it into adapters. Reserve
//! **before** allocating a retained request, result, or cache payload. A frame
//! builder additionally needs ADR-007's separate frame-slot reservation.
//! These atomic counters belong to the runtime, never to deterministic reduce.
//!
//! Charges are caller-supplied conservative allocation bounds, including owned
//! capacity and payload/container overhead, not just logical text length. This
//! primitive cannot inspect arbitrary allocations and is not an RSS proof.
//! [`Reservation::attach`] binds a charge to an owned payload; propagate only
//! [`Charged`] aliases of that ownership. Pre-existing untracked aliases, deep
//! copies, or growth through interior mutability require separate admission.
//! Never attach borrowed data and treat its backing allocation as accounted for.
//!
//! Admission makes at most 16 strong CAS attempts and never waits on a lock,
//! channel, clock, or another thread. Contention is a typed refusal; the caller
//! must defer/backpressure according to the work class, not spin or discard a
//! never-droppable command. Dropping a permit performs one atomic subtraction.
//! Pool snapshots are diagnostic, not a check-then-allocate admission API.

use std::fmt;
use std::io::Write;
use std::ops::Deref;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Accepted maximum for each distinct pool, not their combined RSS.
pub const MAX_POOL_BYTES: usize = 8 * 1024 * 1024;
const MAX_ADMISSION_ATTEMPTS: usize = 16;

/// Separate accepted accounting domains. Adapters share the effect/completion pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BudgetPool {
    /// ADR-013's aggregate effect/completion payload credits.
    EffectCompletion,
    /// ADR-007's cache credits across every document and view in one editor.
    ProjectionCache,
}

/// Explicit limits may lower either cap, including zero to disable that pool.
/// Values above the accepted ceiling are refused, never silently clamped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BudgetLimits {
    /// At most [`MAX_POOL_BYTES`].
    pub effect_completion_bytes: usize,
    /// At most [`MAX_POOL_BYTES`].
    pub projection_cache_bytes: usize,
}

impl Default for BudgetLimits {
    fn default() -> Self {
        Self {
            effect_completion_bytes: MAX_POOL_BYTES,
            projection_cache_bytes: MAX_POOL_BYTES,
        }
    }
}

/// Admission and ownership failures do not change an existing charge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BudgetError {
    /// The requested configuration exceeds accepted policy.
    InvalidLimit {
        /// Invalid pool.
        pool: BudgetPool,
        /// Supplied limit.
        requested: usize,
        /// Accepted maximum.
        maximum: usize,
    },
    /// A retained allocation needs a positive conservative charge.
    ZeroBytes,
    /// Checked accounting addition overflowed.
    Overflow,
    /// The observed pool had insufficient available credit.
    Exhausted {
        /// Target pool.
        pool: BudgetPool,
        /// Requested bytes.
        requested: usize,
        /// Observed usage; this is a diagnostic snapshot.
        used: usize,
        /// This owner's configured limit.
        limit: usize,
    },
    /// Bounded admission attempts lost races; retry only via runtime scheduling.
    Contended {
        /// Target pool.
        pool: BudgetPool,
    },
    /// Reclassification requires exclusive ownership of a shared payload.
    Aliased,
}

impl fmt::Display for BudgetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "runtime byte credit refusal: {self:?}")
    }
}

impl std::error::Error for BudgetError {}

#[derive(Debug)]
struct PoolCounter {
    used: AtomicUsize,
    limit: usize,
}

#[derive(Debug)]
struct BudgetInner {
    effect_completion: PoolCounter,
    projection_cache: PoolCounter,
    /// Opt-in accounting trace for release-binary witnesses (never read back).
    trace: Mutex<Option<std::fs::File>>,
}

/// Cloneable handle to one editor's shared counters; cloning never resets credit.
#[derive(Clone, Debug)]
pub struct ByteBudget {
    inner: Arc<BudgetInner>,
}

impl Default for ByteBudget {
    fn default() -> Self {
        // Constants are accepted policy, so this constructor cannot fail.
        Self::with_limits(BudgetLimits::default()).expect("accepted byte budget limits")
    }
}

impl ByteBudget {
    /// Create a distinct editor budget with explicit accepted-or-smaller limits.
    /// Do not call per adapter: clone the editor's existing owner instead.
    ///
    /// # Errors
    ///
    /// Returns [`BudgetError::InvalidLimit`] when a requested pool limit exceeds
    /// the accepted maximum; no budget is created in that case.
    pub fn with_limits(limits: BudgetLimits) -> Result<Self, BudgetError> {
        for (pool, requested) in [
            (BudgetPool::EffectCompletion, limits.effect_completion_bytes),
            (BudgetPool::ProjectionCache, limits.projection_cache_bytes),
        ] {
            if requested > MAX_POOL_BYTES {
                return Err(BudgetError::InvalidLimit {
                    pool,
                    requested,
                    maximum: MAX_POOL_BYTES,
                });
            }
        }
        Ok(Self {
            inner: Arc::new(BudgetInner {
                effect_completion: PoolCounter {
                    used: AtomicUsize::new(0),
                    limit: limits.effect_completion_bytes,
                },
                projection_cache: PoolCounter {
                    used: AtomicUsize::new(0),
                    limit: limits.projection_cache_bytes,
                },
                trace: Mutex::new(None),
            }),
        })
    }

    /// Opt-in witness trace: one line per admission, refusal and release, as
    /// `<event> <pool> <bytes> used=<after>`. Shared by every clone of this
    /// owner. Write errors are ignored: a trace can never change accounting.
    pub fn trace_to(&self, file: std::fs::File) {
        if let Ok(mut slot) = self.inner.trace.lock() {
            *slot = Some(file);
        }
    }

    fn record(&self, event: &str, pool: BudgetPool, bytes: usize, used: usize) {
        if let Ok(mut slot) = self.inner.trace.lock() {
            if let Some(file) = slot.as_mut() {
                let name = match pool {
                    BudgetPool::EffectCompletion => "effect",
                    BudgetPool::ProjectionCache => "projection",
                };
                let _ = writeln!(file, "{event} {name} {bytes} used={used}");
                let _ = file.flush();
            }
        }
    }

    fn counter(&self, pool: BudgetPool) -> &PoolCounter {
        match pool {
            BudgetPool::EffectCompletion => &self.inner.effect_completion,
            BudgetPool::ProjectionCache => &self.inner.projection_cache,
        }
    }

    /// Identity check for adapters that must share the same aggregate cap.
    pub fn same_owner(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Diagnostic snapshot; never use as authorization to allocate a payload.
    pub fn used(&self, pool: BudgetPool) -> usize {
        self.counter(pool).used.load(Ordering::Acquire)
    }

    /// Immutable configured pool cap.
    pub fn limit(&self, pool: BudgetPool) -> usize {
        self.counter(pool).limit
    }

    /// Like [`Self::try_reserve`], but admits zero-byte retained payloads without
    /// [`BudgetError::ZeroBytes`] (empty files and empty completion bodies).
    ///
    /// # Errors
    ///
    /// Same as [`Self::try_reserve`] except zero-byte charges always succeed.
    #[must_use = "a successful reservation must remain owned with its allocation"]
    pub fn try_reserve_payload(
        &self,
        pool: BudgetPool,
        bytes: usize,
    ) -> Result<Reservation, BudgetError> {
        if bytes == 0 {
            return Ok(Reservation {
                owner: self.clone(),
                pool,
                bytes: 0,
            });
        }
        self.try_reserve(pool, bytes)
    }

    /// Reserve before payload allocation, with bounded nonblocking admission.
    /// No payload is allocated by this call; the returned token is not cloneable.
    ///
    /// # Errors
    ///
    /// Returns [`BudgetError::ZeroBytes`] for a zero charge,
    /// [`BudgetError::Overflow`] when the checked accounting addition would
    /// overflow, [`BudgetError::Exhausted`] when the pool has insufficient
    /// available credit, and [`BudgetError::Contended`] when bounded admission
    /// attempts all lose their race. No credit is consumed on any of these.
    #[must_use = "a successful reservation must remain owned with its allocation"]
    pub fn try_reserve(&self, pool: BudgetPool, bytes: usize) -> Result<Reservation, BudgetError> {
        if bytes == 0 {
            return Err(BudgetError::ZeroBytes);
        }
        let counter = self.counter(pool);
        let mut used = counter.used.load(Ordering::Acquire);
        for _ in 0..MAX_ADMISSION_ATTEMPTS {
            let next = used.checked_add(bytes).ok_or(BudgetError::Overflow)?;
            if next > counter.limit {
                self.record("refuse", pool, bytes, used);
                return Err(BudgetError::Exhausted {
                    pool,
                    requested: bytes,
                    used,
                    limit: counter.limit,
                });
            }
            match counter
                .used
                .compare_exchange(used, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => {
                    self.record("reserve", pool, bytes, next);
                    return Ok(Reservation {
                        owner: self.clone(),
                        pool,
                        bytes,
                    });
                }
                Err(actual) => used = actual,
            }
        }
        Err(BudgetError::Contended { pool })
    }
}

/// A unique charge. Moving the token transfers responsibility without changing
/// accounting. Dropping it releases exactly once. Do not release before its
/// backing allocation; prefer [`Self::attach`] when handing a payload onward.
#[must_use = "dropping the reservation releases its allocation credit"]
#[derive(Debug)]
pub struct Reservation {
    owner: ByteBudget,
    pool: BudgetPool,
    bytes: usize,
}

impl Reservation {
    /// Current accounting domain.
    pub fn pool(&self) -> BudgetPool {
        self.pool
    }

    /// Conservative charge retained by this token.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Whether this token belongs to the given aggregate owner.
    pub fn belongs_to(&self, owner: &ByteBudget) -> bool {
        self.owner.same_owner(owner)
    }

    /// Move between this owner's pools. Reserve destination before releasing
    /// source: temporary double charging is conservative, never an uncharged gap.
    /// On refusal this token and both pools remain unchanged by this operation.
    ///
    /// # Errors
    ///
    /// Propagates the destination reservation's failure unchanged:
    /// [`BudgetError::Overflow`], [`BudgetError::Exhausted`] or
    /// [`BudgetError::Contended`]. A same-pool request is a no-op and cannot
    /// fail. On refusal this token keeps its original pool and charge.
    pub fn try_reclassify(&mut self, destination: BudgetPool) -> Result<(), BudgetError> {
        if destination == self.pool {
            return Ok(());
        }
        let mut next = self.owner.try_reserve(destination, self.bytes)?;
        std::mem::swap(self, &mut next);
        drop(next); // Old source credit, only after destination credit is owned.
        Ok(())
    }

    /// Attach the charge to already-admitted, exclusively owned backing storage.
    /// Reserve before constructing `value`; the declared charge must include its
    /// retained capacities and this shared wrapper's allocation overhead. Copies
    /// of the resulting handle share the payload and its one charge. An external
    /// alias of `value`'s backing storage is not tracked by this wrapper.
    pub fn attach<T>(self, value: T) -> Charged<T> {
        Charged {
            inner: Arc::new(Retained {
                value,
                reservation: self,
            }),
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        // Every subtract owns one prior successful addition. Tokens cannot be
        // forged or cloned; transfer swaps whole tokens. Other releases therefore
        // cannot consume these bytes. One atomic operation avoids retrying in Drop.
        let previous = self
            .owner
            .counter(self.pool)
            .used
            .fetch_sub(self.bytes, Ordering::AcqRel);
        assert!(
            previous.checked_sub(self.bytes).is_some(),
            "byte credit ownership invariant"
        );
        self.owner
            .record("release", self.pool, self.bytes, previous - self.bytes);
    }
}

struct Retained<T> {
    // Declaration order is semantic: destroy the payload before releasing credit,
    // including while its destructor runs. Do not reorder these fields.
    value: T,
    reservation: Reservation,
}

/// Shared ownership of one payload and its charge, released by the final alias.
/// No mutable/unwrap API can detach the payload from its permit. Interior
/// mutation that grows owned storage still requires a separately admitted bound.
#[must_use = "the last payload handle releases its byte credit"]
pub struct Charged<T> {
    inner: Arc<Retained<T>>,
}

impl<T> Clone for Charged<T> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<T> Deref for Charged<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.inner.value
    }
}

impl<T> fmt::Debug for Charged<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Charged")
            .field("pool", &self.pool())
            .field("bytes", &self.bytes())
            .finish_non_exhaustive()
    }
}

impl<T> Charged<T> {
    /// Current accounting domain shared by all aliases.
    pub fn pool(&self) -> BudgetPool {
        self.inner.reservation.pool()
    }

    /// Charge shared by all aliases, counted once.
    pub fn bytes(&self) -> usize {
        self.inner.reservation.bytes()
    }

    /// Whether this retained payload belongs to the given aggregate owner.
    pub fn belongs_to(&self, owner: &ByteBudget) -> bool {
        self.inner.reservation.belongs_to(owner)
    }

    /// Reclassify only when this is the sole retaining handle. Existing aliases
    /// might still be queued as completions; they cannot lose their pool charge.
    /// A same-pool request is a harmless no-op even while aliases exist.
    ///
    /// # Errors
    ///
    /// Returns [`BudgetError::Aliased`] when another handle still shares this
    /// payload, otherwise propagates the reservation's
    /// [`BudgetError::Overflow`], [`BudgetError::Exhausted`] or
    /// [`BudgetError::Contended`]. On refusal nothing is reclassified.
    pub fn try_reclassify(&mut self, destination: BudgetPool) -> Result<(), BudgetError> {
        if destination == self.pool() {
            return Ok(());
        }
        Arc::get_mut(&mut self.inner)
            .ok_or(BudgetError::Aliased)?
            .reservation
            .try_reclassify(destination)
    }
}

#[cfg(test)]
#[path = "runtime_budget_tests.rs"]
mod tests;
