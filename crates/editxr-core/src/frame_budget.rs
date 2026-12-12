//! ADR-007 frame admission and slot ownership (VP2-01), on top of the shared
//! runtime byte credits in [`crate::runtime_budget`].
//!
//! Accepted ADR-007 selects exactly two frame slots per editor instance across
//! every document and view, each at most 4 MiB of allocated capacity. At most
//! one slot is displayed and at most one is reserved, building or completed but
//! not yet installed. A completed frame transfers its building slot; it never
//! allocates a third. Before a job starts it reserves its slot **and** its
//! output bytes against ADR-013's aggregate effect/completion credit, so a
//! finished frame never needs an unbounded queue or a third allocation.
//!
//! Create one [`FrameSlotOwner`] per editor runtime from a clone of the ONE
//! runtime [`ByteBudget`], then clone the owner into every projection caller.
//! A second owner is a second pair of slots; integration must not do that per
//! view or per adapter. These atomics belong to the runtime, never to
//! deterministic `reduce`.
//!
//! Charges are caller-declared conservative allocation bounds: text bytes,
//! cell/source targets, row tables, style runs, container spare capacity, plus
//! this module's conservative per-allocation header and alignment policy. A
//! [`FrameCapacity`] is a numeric token; it does not prove what an arbitrary
//! payload allocates. Completion measures the retained capacities the
//! [`Frame`] value actually exposes and refuses a frame whose measured minimum
//! exceeds the declared payload bound, but hidden spare capacity, allocator
//! metadata and resident memory remain outside this module's knowledge.
//!
//! Admission makes at most 16 strong CAS attempts and never waits on a lock,
//! channel, clock or another thread. Two live backings refuse a new reservation
//! as typed pressure; nothing here evicts, reclaims or manufactures a slot. A
//! superseded displayed frame keeps its slot while any alias retains it, so a
//! renderer holding the old frame is visible as pressure rather than as a
//! detached uncharged payload. No canonical source lease can enter a frame: the
//! only payload type accepted is the lease-free [`Frame`] value.

use std::fmt;
use std::mem::size_of;
use std::ops::Deref;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::frame::{Cell, Frame, FrameObserver};
use crate::runtime_budget::{BudgetError, BudgetPool, ByteBudget, Reservation};

/// ADR-007: allocated capacity of one frame slot, not resident memory.
pub const MAX_FRAME_SLOT_BYTES: usize = 4 * 1024 * 1024;
/// ADR-007: frame slots per editor instance across all documents and views.
pub const FRAME_SLOT_COUNT: usize = 2;
/// ADR-007 VP2-01: accepted terminal rows are `1..=512`.
pub const MAX_FRAME_ROWS: u16 = 512;
/// ADR-007 VP2-01: accepted terminal columns are `1..=1024`.
pub const MAX_FRAME_COLUMNS: u16 = 1024;
/// ADR-007 VP2-01: checked rows-times-columns is at most this many cells.
pub const MAX_FRAME_CELLS: usize = 65_536;
/// Conservative per-allocation header charged to every nonzero component.
/// Selected policy, not an allocator measurement.
pub const ALLOCATION_HEADER_BYTES: usize = 16;
/// Conservative alignment every charged allocation is rounded up to.
/// Selected policy, not an allocator measurement; must be a power of two.
pub const ALLOCATION_ALIGNMENT: usize = 16;

const MAX_ADMISSION_ATTEMPTS: usize = 16;

// Packed slot state: bit 0 is the single pending (reserved/building/completed)
// slot; the remaining bits count live backings, at most FRAME_SLOT_COUNT.
const PENDING_BIT: usize = 1;
const LIVE_ONE: usize = 2;

const _: () = assert!(ALLOCATION_ALIGNMENT.is_power_of_two());
const _: () = assert!(FRAME_SLOT_COUNT == 2, "ADR-007 selects exactly two slots");

/// Admission, completion and installation refusals. A refusal never changes an
/// existing charge, slot or displayed frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameBudgetError {
    /// A zero dimension suspends frame construction until a positive geometry.
    ZeroGeometry {
        /// Requested rows.
        rows: u16,
        /// Requested columns.
        columns: u16,
    },
    /// Rows, columns or their checked product exceed accepted policy. No
    /// partial or truncated viewport is manufactured.
    GeometryTooLarge {
        /// Requested rows.
        rows: u16,
        /// Requested columns.
        columns: u16,
    },
    /// A frame needs at least one positive component charge.
    ZeroCharge,
    /// Checked capacity arithmetic overflowed.
    Overflow,
    /// The declared capacity does not fit one slot (ADR-007 `FrameCapacityExceeded`).
    FrameCapacityExceeded {
        /// Declared bytes including wrapper overhead.
        requested: usize,
        /// [`MAX_FRAME_SLOT_BYTES`].
        maximum: usize,
    },
    /// No free slot: the pending slot is held, or two backings are live. This
    /// is pressure to coalesce or defer under; it never evicts a frame.
    SlotPressure {
        /// Live backings observed, at most [`FRAME_SLOT_COUNT`].
        live: usize,
        /// Whether the single pending slot was already held.
        pending: bool,
    },
    /// The shared effect/completion credit refused the output reservation. The
    /// slot taken for this attempt has already been returned.
    CompletionCredit(BudgetError),
    /// Bounded admission attempts lost races; retry only via runtime scheduling.
    Contended,
    /// The built frame's measured minimum footprint exceeds the declared payload
    /// bound. The candidate is discarded; the displayed frame is untouched.
    PayloadExceedsCapacity {
        /// Measured minimum of the offered frame value.
        minimum: usize,
        /// Declared payload bytes, excluding wrapper overhead.
        capacity: usize,
    },
    /// A construction allocation was refused before copying glyph or grid bytes.
    ConstructionCapacityExceeded {
        /// Cumulative allocation envelope requested by this construction.
        requested: usize,
        /// Admitted payload envelope.
        capacity: usize,
    },
    /// Installation needs the sole handle to the completed frame.
    Aliased,
    /// The completed frame belongs to another slot owner.
    ForeignOwner,
}

impl fmt::Display for FrameBudgetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "frame slot refusal: {self:?}")
    }
}

impl std::error::Error for FrameBudgetError {}

/// A geometry accepted by ADR-007 VP2-01 before any allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FrameGeometry {
    rows: u16,
    columns: u16,
    cells: usize,
}

impl FrameGeometry {
    /// Accept rows `1..=512`, columns `1..=1024` and at most 65,536 cells.
    ///
    /// # Errors
    ///
    /// [`FrameBudgetError::ZeroGeometry`] suspends construction;
    /// [`FrameBudgetError::GeometryTooLarge`] refuses without truncation;
    /// [`FrameBudgetError::Overflow`] if the checked product cannot be formed.
    pub fn checked(rows: u16, columns: u16) -> Result<Self, FrameBudgetError> {
        if rows == 0 || columns == 0 {
            return Err(FrameBudgetError::ZeroGeometry { rows, columns });
        }
        if rows > MAX_FRAME_ROWS || columns > MAX_FRAME_COLUMNS {
            return Err(FrameBudgetError::GeometryTooLarge { rows, columns });
        }
        let cells = usize::from(rows)
            .checked_mul(usize::from(columns))
            .ok_or(FrameBudgetError::Overflow)?;
        if cells > MAX_FRAME_CELLS {
            return Err(FrameBudgetError::GeometryTooLarge { rows, columns });
        }
        Ok(Self {
            rows,
            columns,
            cells,
        })
    }

    /// Accepted rows.
    pub fn rows(self) -> u16 {
        self.rows
    }

    /// Accepted columns.
    pub fn columns(self) -> u16 {
        self.columns
    }

    /// Checked rows-times-columns.
    pub fn cells(self) -> usize {
        self.cells
    }
}

/// The ADR-007 allocation classes a frame charges to its slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChargeKind {
    /// The dense cell grid itself.
    CellGrid,
    /// Owned glyph text, including spare `String` capacity.
    GlyphText,
    /// Cell-to-source target records.
    SourceTargets,
    /// Row tables and visual-line records.
    RowTable,
    /// Style runs.
    StyleRuns,
    /// Any other owned container or metadata retained with the frame.
    Container,
}

/// One caller-declared conservative allocation bound.
///
/// `capacity_bytes` is the allocated capacity the caller will retain, spare
/// capacity included, not the logical length. Each nonzero charge is padded by
/// [`ALLOCATION_HEADER_BYTES`] and rounded up to [`ALLOCATION_ALIGNMENT`]
/// during [`FrameCapacity::checked`]. A zero charge represents an unallocated
/// empty container and contributes nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AllocationCharge {
    kind: ChargeKind,
    capacity_bytes: usize,
}

impl AllocationCharge {
    /// A charge for an arbitrary owned capacity the caller has computed.
    pub const fn new(kind: ChargeKind, capacity_bytes: usize) -> Self {
        Self {
            kind,
            capacity_bytes,
        }
    }

    /// The dense [`Cell`] grid for an accepted geometry, at `size_of::<Cell>()`
    /// per cell. Spare `Vec` capacity beyond the exact area is the caller's to
    /// add as a [`ChargeKind::Container`] charge.
    ///
    /// # Errors
    ///
    /// [`FrameBudgetError::Overflow`] if the checked product cannot be formed.
    pub fn cell_grid(geometry: FrameGeometry) -> Result<Self, FrameBudgetError> {
        let bytes = geometry
            .cells()
            .checked_mul(size_of::<Cell>())
            .ok_or(FrameBudgetError::Overflow)?;
        Ok(Self::new(ChargeKind::CellGrid, bytes))
    }

    /// Owned glyph text for every cell of an accepted geometry, charging each
    /// glyph as its own padded allocation of at most `max_glyph_capacity` bytes.
    /// [`Cell::blank`] retains a one-byte glyph, so a blank frame needs at least
    /// `max_glyph_capacity == 1`.
    ///
    /// # Errors
    ///
    /// [`FrameBudgetError::Overflow`] if the checked arithmetic cannot be formed.
    pub fn glyph_text(
        geometry: FrameGeometry,
        max_glyph_capacity: usize,
    ) -> Result<Self, FrameBudgetError> {
        let per_glyph = padded_allocation(max_glyph_capacity)?;
        let bytes = geometry
            .cells()
            .checked_mul(per_glyph)
            .ok_or(FrameBudgetError::Overflow)?;
        Ok(Self::new(ChargeKind::GlyphText, bytes))
    }

    /// The allocation class this charge covers.
    pub fn kind(self) -> ChargeKind {
        self.kind
    }

    /// The declared allocated capacity before header and alignment padding.
    pub fn capacity_bytes(self) -> usize {
        self.capacity_bytes
    }
}

/// A nonzero allocation padded by the header and rounded to the alignment;
/// zero stays zero because an empty container owns no allocation.
fn padded_allocation(capacity_bytes: usize) -> Result<usize, FrameBudgetError> {
    if capacity_bytes == 0 {
        return Ok(0);
    }
    capacity_bytes
        .checked_add(ALLOCATION_HEADER_BYTES)
        .and_then(|bytes| bytes.checked_add(ALLOCATION_ALIGNMENT - 1))
        .map(|bytes| bytes & !(ALLOCATION_ALIGNMENT - 1))
        .ok_or(FrameBudgetError::Overflow)
}

/// A checked, slot-admissible capacity: the padded sum of the caller's charges
/// plus this module's own shared backing allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameCapacity {
    payload_bytes: usize,
    bytes: usize,
}

impl FrameCapacity {
    /// Sum the charges with checked arithmetic, add the backing overhead and
    /// refuse anything that does not fit one 4 MiB slot. Nothing is allocated.
    ///
    /// # Errors
    ///
    /// [`FrameBudgetError::ZeroCharge`] without a positive component;
    /// [`FrameBudgetError::Overflow`] on checked arithmetic failure;
    /// [`FrameBudgetError::FrameCapacityExceeded`] above [`MAX_FRAME_SLOT_BYTES`].
    pub fn checked(charges: &[AllocationCharge]) -> Result<Self, FrameBudgetError> {
        let mut payload_bytes = 0usize;
        for charge in charges {
            payload_bytes = payload_bytes
                .checked_add(padded_allocation(charge.capacity_bytes)?)
                .ok_or(FrameBudgetError::Overflow)?;
        }
        if payload_bytes == 0 {
            return Err(FrameBudgetError::ZeroCharge);
        }
        let bytes = payload_bytes
            .checked_add(Self::backing_overhead_bytes())
            .ok_or(FrameBudgetError::Overflow)?;
        if bytes > MAX_FRAME_SLOT_BYTES {
            return Err(FrameBudgetError::FrameCapacityExceeded {
                requested: bytes,
                maximum: MAX_FRAME_SLOT_BYTES,
            });
        }
        Ok(Self {
            payload_bytes,
            bytes,
        })
    }

    /// Bytes charged to the slot and to the completion credit, overhead included.
    pub fn bytes(self) -> usize {
        self.bytes
    }

    /// The caller's padded component charges, excluding backing overhead. This
    /// is the bound a completed frame's measured minimum must fit.
    pub fn payload_bytes(self) -> usize {
        self.payload_bytes
    }

    /// The padded size of the shared backing allocation this module makes once
    /// per completed frame (its `Arc` counters plus the retained record).
    pub fn backing_overhead_bytes() -> usize {
        // Small compile-time constants: plain arithmetic cannot overflow here.
        let padded = |raw| {
            (raw + ALLOCATION_HEADER_BYTES + ALLOCATION_ALIGNMENT - 1) & !(ALLOCATION_ALIGNMENT - 1)
        };
        padded(size_of::<Backing>() + 2 * size_of::<usize>())
            + padded(crate::frame::construction_record_bytes())
    }
}

/// Caller-owned view identity carried with a frame for attribution.
///
/// This is not an admission input: ADR-007's slots are global across views.
/// The full ADR-007 identity key (workspace, document and open generation,
/// revision, parse and projection generations, viewport, focus, theme,
/// capabilities, width mode, tabstop) and its stale/pending decisions stay with
/// the caller that keys its maps; this module only carries the token through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FrameView {
    /// Caller-assigned view identity.
    pub view_id: u64,
    /// The caller's projection generation when the frame was reserved.
    pub projection_generation: u64,
}

/// Diagnostic snapshot of one owner's slots; never an admission check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotSnapshot {
    /// Backings currently holding a slot: pending, displayed and retained aliases.
    pub live_backings: usize,
    /// Whether the single pending slot is held.
    pub pending_held: bool,
    /// Number of installs so far; the latest [`DisplayedFrame`] carries it.
    pub installed_generation: u64,
}

#[derive(Debug)]
struct SlotInner {
    state: AtomicUsize,
    installs: AtomicU64,
    budget: ByteBudget,
    observer: FrameObserver,
}

/// The two ADR-007 frame slots of one editor. Cloning shares the same slots.
#[derive(Clone, Debug)]
pub struct FrameSlotOwner {
    inner: Arc<SlotInner>,
}

impl FrameSlotOwner {
    /// Create the editor's slot owner around a clone of the ONE runtime
    /// [`ByteBudget`]. Create it once; clone it into projection callers.
    pub fn new(budget: ByteBudget) -> Self {
        Self {
            inner: Arc::new(SlotInner {
                state: AtomicUsize::new(0),
                installs: AtomicU64::new(0),
                budget,
                observer: FrameObserver::default(),
            }),
        }
    }

    /// Identity check for callers that must share the same two slots.
    pub fn same_owner(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Observe actual cell-grid lifetimes for this owner, independently of slot tokens.
    pub fn observer(&self) -> FrameObserver {
        self.inner.observer.clone()
    }

    /// Whether completion credit is charged to the given aggregate owner.
    pub fn shares_budget(&self, budget: &ByteBudget) -> bool {
        self.inner.budget.same_owner(budget)
    }

    /// Diagnostic snapshot. Two loads are not one atomic observation.
    pub fn snapshot(&self) -> SlotSnapshot {
        let state = self.inner.state.load(Ordering::Acquire);
        SlotSnapshot {
            live_backings: state / LIVE_ONE,
            pending_held: state & PENDING_BIT != 0,
            installed_generation: self.inner.installs.load(Ordering::Acquire),
        }
    }

    /// Reserve the pending slot and the completion credit before a build starts.
    /// No frame is allocated by this call. The permit releases both on drop.
    ///
    /// # Errors
    ///
    /// [`FrameBudgetError::SlotPressure`] when the pending slot is held or two
    /// backings are live; [`FrameBudgetError::Contended`] after bounded lost
    /// races; [`FrameBudgetError::CompletionCredit`] when the shared credit
    /// refuses, in which case the slot taken here is returned before returning.
    #[must_use = "a successful reservation must remain owned until completed or cancelled"]
    pub fn try_reserve(
        &self,
        view: FrameView,
        capacity: FrameCapacity,
    ) -> Result<FrameBuildPermit, FrameBudgetError> {
        let slot = self.try_take_pending_slot()?;
        // On refusal `slot` drops here and returns the pending slot: rollback
        // is ownership, not a compensating call.
        let credit = self
            .inner
            .budget
            .try_reserve(BudgetPool::EffectCompletion, capacity.bytes())
            .map_err(FrameBudgetError::CompletionCredit)?;
        Ok(FrameBuildPermit {
            view,
            capacity,
            credit,
            slot,
        })
    }

    fn try_take_pending_slot(&self) -> Result<SlotToken, FrameBudgetError> {
        let mut state = self.inner.state.load(Ordering::Acquire);
        for _ in 0..MAX_ADMISSION_ATTEMPTS {
            let live = state / LIVE_ONE;
            let pending = state & PENDING_BIT != 0;
            if pending || live >= FRAME_SLOT_COUNT {
                return Err(FrameBudgetError::SlotPressure { live, pending });
            }
            let next = state + PENDING_BIT + LIVE_ONE;
            match self.inner.state.compare_exchange(
                state,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.inner.observer.slots(next / LIVE_ONE);
                    self.inner.observer.record("reserve", 0, 0);
                    return Ok(SlotToken {
                        owner: self.clone(),
                        displayed: AtomicBool::new(false),
                    });
                }
                Err(actual) => state = actual,
            }
        }
        Err(FrameBudgetError::Contended)
    }

    /// Install a completed frame as displayed. The built slot is transferred in
    /// place: no frame bytes are copied and no third backing is allocated. The
    /// completion credit is released; the frame stays charged to its slot. A
    /// previously displayed frame is not touched by this call: its slot is
    /// released when its last alias drops, and until then it is pressure.
    ///
    /// # Errors
    ///
    /// [`FrameBudgetError::Aliased`] while another handle to the completed frame
    /// exists and [`FrameBudgetError::ForeignOwner`] for another owner's frame.
    /// Both return the completed frame unchanged, still holding its slot and
    /// credit.
    pub fn try_install(&self, completed: CompletedFrame) -> Result<DisplayedFrame, InstallRefusal> {
        if !completed.belongs_to(self) {
            return Err(InstallRefusal {
                error: FrameBudgetError::ForeignOwner,
                completed,
            });
        }
        if Arc::strong_count(&completed.inner) != 1 {
            return Err(InstallRefusal {
                error: FrameBudgetError::Aliased,
                completed,
            });
        }
        // Weak painter views cannot upgrade a pending frame. After this sole
        // completed handle is installed they can borrow it without copying cells.
        completed.inner.slot.become_displayed();
        drop(
            completed
                .inner
                .credit
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take(),
        );
        completed.inner.installed.store(true, Ordering::Release);
        self.inner
            .observer
            .record("install", completed.inner.capacity.bytes(), 0);
        let generation = self.inner.installs.fetch_add(1, Ordering::AcqRel) + 1;
        Ok(DisplayedFrame {
            inner: completed.inner,
            generation,
        })
    }

    /// The latest install generation; the current [`DisplayedFrame`] carries it.
    pub fn installed_generation(&self) -> u64 {
        self.inner.installs.load(Ordering::Acquire)
    }
}

/// Ownership of one of the two slots. Pending tokens also own the pending bit.
#[derive(Debug)]
struct SlotToken {
    owner: FrameSlotOwner,
    displayed: AtomicBool,
}

impl SlotToken {
    /// Transfer the pending slot to displayed ownership: one atomic subtraction
    /// of the pending bit. The live count is unchanged, so no third slot exists.
    fn become_displayed(&self) {
        assert!(
            !self.displayed.swap(true, Ordering::AcqRel),
            "pending slot installs"
        );
        let previous = self
            .owner
            .inner
            .state
            .fetch_sub(PENDING_BIT, Ordering::AcqRel);
        assert!(
            previous & PENDING_BIT != 0,
            "pending frame slot ownership invariant"
        );
    }
}

impl Drop for SlotToken {
    fn drop(&mut self) {
        // Every subtraction owns one prior successful addition: tokens are
        // private, never cloned, and change role only through become_displayed.
        let pending = !self.displayed.load(Ordering::Acquire);
        let release = if pending {
            PENDING_BIT + LIVE_ONE
        } else {
            LIVE_ONE
        };
        let previous = self.owner.inner.state.fetch_sub(release, Ordering::AcqRel);
        assert!(
            previous / LIVE_ONE >= 1 && (!pending || previous & PENDING_BIT != 0),
            "frame slot ownership invariant"
        );
        self.owner
            .inner
            .observer
            .slots((previous - release) / LIVE_ONE);
        self.owner.inner.observer.record("release", 0, 0);
    }
}

/// RAII admission to build one frame: the pending slot plus its completion
/// credit. Dropping it, or [`Self::cancel`], releases both. Build the frame
/// within the declared capacity, then hand it to [`Self::complete`].
#[must_use = "dropping the permit cancels the reservation"]
#[derive(Debug)]
pub struct FrameBuildPermit {
    view: FrameView,
    capacity: FrameCapacity,
    // Declaration order is semantic: credit releases before the slot.
    credit: Reservation,
    slot: SlotToken,
}

impl FrameBuildPermit {
    /// Build within the reserved allocation envelope, without publishing a partial frame.
    pub fn build<R>(&self, build: impl FnOnce() -> R) -> R {
        self.slot
            .owner
            .inner
            .observer
            .build(self.capacity.payload_bytes(), build)
    }
    /// The view this build is attributed to.
    pub fn view(&self) -> FrameView {
        self.view
    }

    /// The admitted capacity the built frame must fit.
    pub fn capacity(&self) -> FrameCapacity {
        self.capacity
    }

    /// Whether this permit's slot belongs to the given owner.
    pub fn belongs_to(&self, owner: &FrameSlotOwner) -> bool {
        self.slot.owner.same_owner(owner)
    }

    /// Bind the built frame to the reserved slot. The slot is transferred, not
    /// reallocated; one small shared backing record is created and was charged
    /// as [`FrameCapacity::backing_overhead_bytes`].
    ///
    /// # Errors
    ///
    /// [`FrameBudgetError::ZeroGeometry`] and
    /// [`FrameBudgetError::GeometryTooLarge`] for a frame outside VP2-01;
    /// [`FrameBudgetError::PayloadExceedsCapacity`] when the frame's measured
    /// minimum footprint exceeds the declared payload bound;
    /// [`FrameBudgetError::Overflow`] if that measurement cannot be formed. On
    /// any refusal the candidate frame is discarded and the slot and credit are
    /// released; nothing partial is retained.
    pub fn complete(self, mut frame: Frame) -> Result<CompletedFrame, FrameBudgetError> {
        frame.observe_with(&self.slot.owner.inner.observer);
        if let Some((requested, capacity)) = frame.construction_refusal() {
            self.slot
                .owner
                .inner
                .observer
                .record("refuse", self.capacity.bytes(), 0);
            return Err(FrameBudgetError::ConstructionCapacityExceeded {
                requested,
                capacity,
            });
        }
        FrameGeometry::checked(frame.height(), frame.width())?;
        let minimum = minimum_footprint(&frame)?;
        if minimum > self.capacity.payload_bytes() {
            self.slot
                .owner
                .inner
                .observer
                .record("refuse", self.capacity.payload_bytes(), minimum);
            return Err(FrameBudgetError::PayloadExceedsCapacity {
                minimum,
                capacity: self.capacity.payload_bytes(),
            });
        }
        self.slot
            .owner
            .inner
            .observer
            .record("complete", self.capacity.payload_bytes(), minimum);
        let Self {
            view,
            capacity,
            credit,
            slot,
        } = self;
        Ok(CompletedFrame {
            inner: Arc::new_cyclic(|weak| {
                frame.bind_backing(WeakFrame(weak.clone()));
                Backing {
                    frame,
                    credit: Mutex::new(Some(credit)),
                    slot,
                    view,
                    capacity,
                    installed: AtomicBool::new(false),
                }
            }),
        })
    }

    /// Release the slot and the completion credit without a frame.
    pub fn cancel(self) {
        drop(self);
    }
}

/// Exact padded allocation bytes across every heap buffer owned by a [`Frame`]:
/// dense cell grid (including spare `Vec` capacity), blank glyph, every cell glyph,
/// capability vector and tokens, and gutter labels/diff markers/overlays/overlay glyphs.
fn minimum_footprint(frame: &Frame) -> Result<usize, FrameBudgetError> {
    frame.owned_padded_bytes().ok_or(FrameBudgetError::Overflow)
}

struct Backing {
    // Declaration order is semantic: destroy the payload first, then release the
    // completion credit (already None once displayed), then the slot. Do not
    // reorder these fields.
    frame: Frame,
    credit: Mutex<Option<Reservation>>,
    slot: SlotToken,
    view: FrameView,
    capacity: FrameCapacity,
    installed: AtomicBool,
}

/// A nonowning painter reference; it cannot keep a superseded slot alive.
#[derive(Clone, Debug)]
pub struct WeakFrame(Weak<Backing>);
impl WeakFrame {
    /// Temporarily borrow an installed frame. Pending/expired frames cannot be borrowed.
    pub fn upgrade(&self) -> Option<RetainedFrame> {
        self.0
            .upgrade()
            .filter(|backing| backing.installed.load(Ordering::Acquire))
            .map(RetainedFrame)
    }
}

/// A temporary immutable borrow retaining the original charged backing once.
pub struct RetainedFrame(Arc<Backing>);
impl Deref for RetainedFrame {
    type Target = Frame;
    fn deref(&self) -> &Frame {
        &self.0.frame
    }
}

/// A built frame awaiting installation. It still holds its slot and its
/// completion credit; a small descriptor may carry a clone across the
/// completion channel. Installation needs the sole handle; otherwise the last
/// handle releases both charges. No API detaches the frame from its charges.
#[must_use = "the last completed handle releases its slot and completion credit"]
pub struct CompletedFrame {
    inner: Arc<Backing>,
}

impl Clone for CompletedFrame {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl Deref for CompletedFrame {
    type Target = Frame;

    fn deref(&self) -> &Self::Target {
        &self.inner.frame
    }
}

impl fmt::Debug for CompletedFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompletedFrame")
            .field("view", &self.inner.view)
            .field("capacity", &self.inner.capacity)
            .finish_non_exhaustive()
    }
}

impl CompletedFrame {
    /// The view this frame is attributed to.
    pub fn view(&self) -> FrameView {
        self.inner.view
    }

    /// The admitted capacity charged for this frame.
    pub fn capacity(&self) -> FrameCapacity {
        self.inner.capacity
    }

    /// Whether this frame's slot belongs to the given owner.
    pub fn belongs_to(&self, owner: &FrameSlotOwner) -> bool {
        self.inner.slot.owner.same_owner(owner)
    }

    /// Whether this is the only handle, so installation can proceed.
    pub fn is_sole_handle(&self) -> bool {
        Arc::strong_count(&self.inner) == 1
    }
}

/// The installed frame. Clones share one backing and one slot; the slot is
/// released when the last clone drops. A superseded displayed frame is a
/// nonactionable visual artifact: check [`Self::is_current`] before letting its
/// map authorize input. No API detaches the frame from its slot.
#[must_use = "the last displayed handle releases its frame slot"]
pub struct DisplayedFrame {
    inner: Arc<Backing>,
    generation: u64,
}

impl Clone for DisplayedFrame {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            generation: self.generation,
        }
    }
}

impl Deref for DisplayedFrame {
    type Target = Frame;

    fn deref(&self) -> &Self::Target {
        &self.inner.frame
    }
}

impl fmt::Debug for DisplayedFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DisplayedFrame")
            .field("view", &self.inner.view)
            .field("capacity", &self.inner.capacity)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl DisplayedFrame {
    /// The view this frame is attributed to.
    pub fn view(&self) -> FrameView {
        self.inner.view
    }

    /// The admitted capacity still charged to this frame's slot.
    pub fn capacity(&self) -> FrameCapacity {
        self.inner.capacity
    }

    /// The install generation this frame was installed at.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Whether no later frame has been installed on this owner.
    pub fn is_current(&self) -> bool {
        self.inner.slot.owner.installed_generation() == self.generation
    }

    /// Whether this frame's slot belongs to the given owner.
    pub fn belongs_to(&self, owner: &FrameSlotOwner) -> bool {
        self.inner.slot.owner.same_owner(owner)
    }
}

/// An installation refusal hands the completed frame back unchanged.
#[must_use = "the returned completed frame still holds its slot and credit"]
#[derive(Debug)]
pub struct InstallRefusal {
    /// Why installation was refused.
    pub error: FrameBudgetError,
    /// The frame, still pending, still charged.
    pub completed: CompletedFrame,
}

impl fmt::Display for InstallRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "frame install refused: {}", self.error)
    }
}

#[cfg(test)]
#[path = "frame_budget_tests.rs"]
mod tests;

#[cfg(test)]
mod backing_view_tests {
    use super::*;
    use crate::AmbiguousWidth;

    // traceability: F-054-UNW-01 - pending weak views cannot acquire an alias across sole-handle installation.
    // mutant: let a weak view upgrade a pending completed backing.
    #[test]
    fn pending_weak_views_cannot_alias_install_and_expire_after_drop() {
        let owner = FrameSlotOwner::new(ByteBudget::default());
        let capacity =
            FrameCapacity::checked(&[AllocationCharge::new(ChargeKind::Container, 4096)]).unwrap();
        let permit = owner
            .try_reserve(
                FrameView {
                    view_id: 0,
                    projection_generation: 0,
                },
                capacity,
            )
            .unwrap();
        let frame = permit.build(|| Frame::blank(2, 2, AmbiguousWidth::Narrow));
        let completed = permit.complete(frame).unwrap();
        let weak = WeakFrame(Arc::downgrade(&completed.inner));
        assert!(
            weak.upgrade().is_none(),
            "pending payload must not escape through a weak handle"
        );
        let alias = completed.clone();
        let refusal = owner.try_install(alias).unwrap_err();
        assert_eq!(refusal.error, FrameBudgetError::Aliased);
        drop(refusal);
        let displayed = owner.try_install(completed).unwrap();
        let borrowed = weak.upgrade().expect("installed view may be borrowed");
        assert_eq!(borrowed.width(), 2);
        drop(displayed);
        assert_eq!(
            owner.observer().live(),
            1,
            "temporary borrow owns the same charged backing"
        );
        drop(borrowed);
        assert_eq!(owner.observer().live(), 0);
        assert_eq!(owner.snapshot().live_backings, 0);
        assert!(weak.upgrade().is_none());
    }
}
