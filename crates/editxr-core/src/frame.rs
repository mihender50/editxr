//! The golden-frame value (EX-002-g1, spec §32.3, §26.1).
//!
//! A frame is a **value**, never a terminal: a grid of cells plus the
//! frame-level facts a reader needs to reproduce it. Nothing here opens a file
//! descriptor, a PTY or a backend, because a harness that requires a terminal
//! can only be tested by having one.
//!
//! This type lives in `editxr-core` and the comparison lives in
//! `editxr-testkit` (founder ruling OQ-g1-2, 2026-09-14). That split needs **no
//! change to `docs/architecture/dependency-direction.toml`**: `editxr-testkit`
//! is already allowed to see `editxr-core`, so a caller builds a frame value and
//! hands it to the comparison.
//!
//! # What a cell carries, and why each field is here
//!
//! §32.3 names glyph and style modifiers. This type carries more, and each
//! addition has a named reason rather than a preference:
//!
//! - **Colour, per cell** (hq confirmed OQ-g1-8). `EARS-DLT-014` is "critical
//!   state shall not be communicated by color alone". A frame without colour
//!   makes that clause undecidable *in both directions*: a reviewer cannot tell
//!   whether colour is carrying state, so cannot tell whether a non-colour
//!   discriminator is also present, and a frame that looks clean reads as
//!   compliant. §32.3 is **not** amended and still names only modifiers, so this
//!   requirement is recorded here and in the unit's packet.
//! - **The [`CellTarget`] discriminant** (hq ruled OQ-g1-9 IN). §11.3 classifies
//!   every projected cell as Source / Synthetic / Padding. Carrying the tag makes
//!   `EARS-DLT-016` a machine-checkable predicate over a capability pair —
//!   Synthetic cells may differ, Source cells must not — and gives `EARS-DLT-004`
//!   a countable basis. Designed in now it is one field; retrofitted later it is
//!   a rewrite of every stored golden.
//! - **The ambiguous-width policy**, at frame level. §11.4 l. 788 defines it as
//!   *terminal configuration*, so cell occupancy is not a function of the text
//!   alone. An artifact that does not record the policy is not reproducible, and
//!   the harness's first property fails with nobody having made a mistake.
//! - **The capability set**, at frame level. `EARS-DLT-015` needs one scene under
//!   several capability sets and `EARS-DLT-016` needs those frames diffable as
//!   pairs; a matrix whose members do not declare their own capability set
//!   cannot be compared as a matrix.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::io::Write;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Allocation observations for one runtime, including uninstalled candidates.
#[derive(Clone, Default)]
pub struct FrameObserver(Arc<FrameObservation>);

#[derive(Default)]
struct FrameObservation {
    live: AtomicUsize,
    peak: AtomicUsize,
    events: AtomicUsize,
    slots: AtomicUsize,
    tracing: AtomicBool,
    trace: Mutex<Option<File>>,
}

impl fmt::Debug for FrameObserver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrameObserver")
            .field("live", &self.live())
            .field("peak", &self.peak())
            .finish()
    }
}

impl FrameObserver {
    /// Number of live dense cell-grid allocations observed, not slot tokens.
    pub fn live(&self) -> usize {
        self.0.live.load(Ordering::Acquire)
    }
    /// Maximum simultaneously live observed grids.
    pub fn peak(&self) -> usize {
        self.0.peak.load(Ordering::Acquire)
    }
    /// Record an additional physical mirror allocation owned by a renderer.
    pub fn allocation(&self) -> FrameAllocation {
        let live = self.0.live.fetch_add(1, Ordering::AcqRel) + 1;
        self.0.peak.fetch_max(live, Ordering::AcqRel);
        self.record("mirror_allocate", 0, 0);
        FrameAllocation(self.clone())
    }
    /// Attach an already privately-created, caller-owned proof log.
    pub fn trace_to(&self, file: File) {
        *self
            .0
            .trace
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(file);
        self.0.tracing.store(true, Ordering::Release);
    }
    pub(crate) fn slots(&self, slots: usize) {
        self.0.slots.store(slots, Ordering::Release);
    }
    /// Emit numeric lifecycle evidence. Output is capped; no document text is logged.
    pub fn record(&self, stage: &'static str, capacity: usize, spent: usize) {
        self.event(stage, capacity, spent, 0);
    }
    /// Acknowledge a bounded proof command by its monotonic sequence number.
    pub fn probe(&self, stage: &'static str, sequence: usize) {
        self.event(stage, 0, 0, sequence);
    }
    fn event(&self, stage: &'static str, capacity: usize, spent: usize, sequence: usize) {
        if !self.0.tracing.load(Ordering::Acquire) {
            return;
        }
        let Ok(event) = self
            .0
            .events
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |event| {
                (event <= 100_000).then(|| event + 1)
            })
        else {
            return;
        };
        let stage = if event == 100_000 {
            "trace_limit"
        } else {
            stage
        };
        if let Some(file) = self
            .0
            .trace
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
        {
            let _ = writeln!(file, "{{\"event\":\"{stage}\",\"live\":{},\"peak\":{},\"slots\":{},\"capacity\":{capacity},\"spent\":{spent},\"sequence\":{sequence}}}", self.live(), self.peak(), self.0.slots.load(Ordering::Acquire));
        }
    }
    /// Run a frame builder with a conservative cumulative allocation envelope.
    /// Replaced cells are not refunded: temporary copies must fit too.
    pub fn build<R>(&self, capacity: usize, build: impl FnOnce() -> R) -> R {
        struct Restore(Option<BuildContext>);
        impl Drop for Restore {
            fn drop(&mut self) {
                BUILD_CONTEXT.with(|current| {
                    current.replace(self.0.take());
                });
            }
        }
        let context = BuildContext {
            observer: self.clone(),
            budget: Arc::new(BuildBudget {
                capacity,
                spent: AtomicUsize::new(0),
                refused: AtomicBool::new(false),
                attempted: AtomicUsize::new(0),
            }),
            minted: Rc::new(RefCell::new(HashMap::new())),
        };
        let budget = Arc::clone(&context.budget);
        self.record("build_enter", capacity, 0);
        let previous = BUILD_CONTEXT.with(|current| current.replace(Some(context)));
        let _restore = Restore(previous);
        let result = build();
        self.record("build_exit", capacity, budget.spent.load(Ordering::Acquire));
        result
    }
}

/// A physical renderer mirror is counted until its last owned storage is dropped.
pub struct FrameAllocation(FrameObserver);
impl Drop for FrameAllocation {
    fn drop(&mut self) {
        self.0 .0.live.fetch_sub(1, Ordering::AcqRel);
        self.0.record("mirror_drop", 0, 0);
    }
}

#[derive(Clone)]
struct BuildContext {
    observer: FrameObserver,
    budget: Arc<BuildBudget>,
    minted: Rc<RefCell<HashMap<(usize, usize), usize>>>,
}
struct BuildBudget {
    capacity: usize,
    spent: AtomicUsize,
    refused: AtomicBool,
    attempted: AtomicUsize,
}
pub(crate) fn construction_record_bytes() -> usize {
    std::mem::size_of::<BuildBudget>() + 2 * std::mem::size_of::<usize>()
}
thread_local! { static BUILD_CONTEXT: RefCell<Option<BuildContext>> = const { RefCell::new(None) }; }

fn padded_allocation_bytes(bytes: usize) -> Option<usize> {
    if bytes == 0 {
        return Some(0);
    }
    bytes
        .checked_add(crate::frame_budget::ALLOCATION_HEADER_BYTES)
        .and_then(|bytes| bytes.checked_add(crate::frame_budget::ALLOCATION_ALIGNMENT - 1))
        .map(|bytes| bytes & !(crate::frame_budget::ALLOCATION_ALIGNMENT - 1))
}

fn charge_budget_allocations(
    budget: &BuildBudget,
    observer: Option<&FrameObserver>,
    sizes: impl IntoIterator<Item = usize>,
) -> bool {
    let mut total = Some(0usize);
    for size in sizes {
        total = total.and_then(|sum| {
            padded_allocation_bytes(size).and_then(|padded| sum.checked_add(padded))
        });
    }
    if total == Some(0) {
        return true;
    }
    let before = budget.spent.load(Ordering::Acquire);
    if !budget.refused.load(Ordering::Acquire) {
        let after = total
            .and_then(|charged| before.checked_add(charged))
            .filter(|after| *after <= budget.capacity);
        if let Some(after) = after {
            budget.spent.store(after, Ordering::Release);
            return true;
        }
    }
    if !budget.refused.swap(true, Ordering::AcqRel) {
        budget.attempted.store(
            total
                .and_then(|charged| before.checked_add(charged))
                .unwrap_or(usize::MAX),
            Ordering::Release,
        );
        if let Some(observer) = observer {
            observer.record("construction_refused", budget.capacity, before);
        }
    }
    false
}

fn charge_frame_allocations(sizes: impl IntoIterator<Item = usize>) -> bool {
    BUILD_CONTEXT.with(|current| {
        let current = current.borrow();
        let Some(context) = current.as_ref() else {
            return true;
        };
        charge_budget_allocations(&context.budget, Some(&context.observer), sizes)
    })
}

fn charge_frame_allocation(bytes: usize) -> bool {
    charge_frame_allocations([bytes])
}

fn record_minted_buffer(ptr: usize, byte_cap: usize) {
    if byte_cap == 0 {
        return;
    }
    BUILD_CONTEXT.with(|current| {
        if let Some(context) = current.borrow().as_ref() {
            *context
                .minted
                .borrow_mut()
                .entry((ptr, byte_cap))
                .or_insert(0) += 1;
        }
    });
}

fn record_minted_capabilities(tokens: &[String], vec_capacity: usize) {
    let vec_bytes = vec_capacity.saturating_mul(std::mem::size_of::<String>());
    if vec_bytes > 0 {
        record_minted_buffer(tokens.as_ptr() as usize, vec_bytes);
    }
    for token in tokens {
        let cap = token.capacity();
        if cap > 0 {
            record_minted_buffer(token.as_ptr() as usize, cap);
        }
    }
}

fn has_minted_buffer(budget: Option<&Arc<BuildBudget>>, ptr: usize, byte_cap: usize) -> bool {
    if byte_cap == 0 {
        return true;
    }
    BUILD_CONTEXT.with(|current| {
        let current = current.borrow();
        let Some(context) = current.as_ref() else {
            return false;
        };
        if budget.is_some_and(|budget| !Arc::ptr_eq(&context.budget, budget)) {
            return false;
        }
        let found = context
            .minted
            .borrow()
            .get(&(ptr, byte_cap))
            .is_some_and(|count| *count > 0);
        found
    })
}

fn claim_minted_buffer(budget: Option<&Arc<BuildBudget>>, ptr: usize, byte_cap: usize) -> bool {
    if byte_cap == 0 {
        return true;
    }
    BUILD_CONTEXT.with(|current| {
        let current = current.borrow();
        let Some(context) = current.as_ref() else {
            return false;
        };
        if budget.is_some_and(|budget| !Arc::ptr_eq(&context.budget, budget)) {
            return false;
        }
        let mut minted = context.minted.borrow_mut();
        if let Some(count) = minted.get_mut(&(ptr, byte_cap)) {
            if *count > 1 {
                *count -= 1;
            } else {
                minted.remove(&(ptr, byte_cap));
            }
            true
        } else {
            false
        }
    })
}

fn frame_glyph(text: &str) -> String {
    if charge_frame_allocation(text.len()) {
        let owned = text.to_owned();
        record_minted_buffer(owned.as_ptr() as usize, owned.capacity());
        owned
    } else {
        String::new()
    }
}

/// Nonsemantic lifetime data: never part of frame equality or golden hashes.
#[derive(Default)]
struct FrameRuntime {
    observer: Option<FrameObserver>,
    budget: Option<Arc<BuildBudget>>,
    grid: bool,
    backing: Option<crate::frame_budget::WeakFrame>,
    label_precharge_available: bool,
}
impl FrameRuntime {
    fn new(grid: bool) -> Self {
        let context = BUILD_CONTEXT.with(|context| context.borrow().clone());
        let mut runtime = Self {
            observer: context.as_ref().map(|context| context.observer.clone()),
            budget: context.map(|context| context.budget),
            grid,
            backing: None,
            label_precharge_available: false,
        };
        runtime.allocated();
        runtime
    }
    fn allocated(&mut self) {
        if let Some(observer) = self.observer.as_ref().filter(|_| self.grid) {
            let live = observer.0.live.fetch_add(1, Ordering::AcqRel) + 1;
            observer.0.peak.fetch_max(live, Ordering::AcqRel);
            observer.record("allocate", 0, 0);
        }
    }
    fn release_grid_observation(&mut self) {
        if self.grid {
            if let Some(observer) = self.observer.as_ref() {
                observer.0.live.fetch_sub(1, Ordering::AcqRel);
                observer.record("drop", 0, 0);
            }
            self.grid = false;
        }
    }
}
impl Drop for FrameRuntime {
    fn drop(&mut self) {
        self.release_grid_observation();
    }
}
impl PartialEq for FrameRuntime {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}
impl Eq for FrameRuntime {}
impl std::hash::Hash for FrameRuntime {
    fn hash<H: std::hash::Hasher>(&self, _: &mut H) {}
}
impl fmt::Debug for FrameRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FrameRuntime")
    }
}

/// A cell's foreground or background colour.
///
/// [`Color::Default`] is its own variant and is **not** black. The distinction
/// is load-bearing for `EARS-DLT-014`: "this cell sets no colour" and "this cell
/// is explicitly black" are different facts, and collapsing them would hide
/// exactly the state the clause is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Color {
    /// No colour set; the terminal's own default.
    #[default]
    Default,
    /// An indexed colour: the ANSI 16 and the 256-colour cube.
    Indexed(u8),
    /// A 24-bit colour.
    Rgb(u8, u8, u8),
}

impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Default => f.write_str("default"),
            Self::Indexed(i) => write!(f, "indexed({i})"),
            Self::Rgb(r, g, b) => write!(f, "rgb({r},{g},{b})"),
        }
    }
}

/// The §32.3 style modifiers a cell may carry.
///
/// Eight bools rather than a bitmask so that adding a ninth is an additive
/// change to this struct and to one character of the stored form, not a
/// renumbering of every golden.
///
/// `clippy::struct_excessive_bools` fires here and is allowed deliberately. The
/// lint's two suggested shapes are both wrong for this type: modifiers
/// **combine**, so an enum cannot express a bold-and-underlined cell; and a
/// bitmask would make the stored form a number, so adding a ninth modifier
/// would renumber every golden ever written. Eight named bools keep the
/// addition additive in one struct and one character in one line.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Modifiers {
    /// Bold.
    pub bold: bool,
    /// Dim / faint.
    pub dim: bool,
    /// Italic.
    pub italic: bool,
    /// Underline.
    pub underline: bool,
    /// Blink.
    pub blink: bool,
    /// Reverse video.
    pub reverse: bool,
    /// Hidden / concealed.
    pub hidden: bool,
    /// Strikethrough.
    pub strikethrough: bool,
}

impl Modifiers {
    /// The stored form: eight slots, each its own letter or `-`.
    ///
    /// Fixed width and fixed order, so a one-modifier change is a one-character
    /// change inside one line rather than a re-flow.
    #[must_use]
    pub fn to_slots(self) -> String {
        let flags = [
            (self.bold, 'b'),
            (self.dim, 'd'),
            (self.italic, 'i'),
            (self.underline, 'u'),
            (self.blink, 'l'),
            (self.reverse, 'r'),
            (self.hidden, 'h'),
            (self.strikethrough, 's'),
        ];
        flags
            .iter()
            .map(|(on, c)| if *on { *c } else { '-' })
            .collect()
    }
}

/// What a projected cell is showing (spec §11.3).
///
/// **The discriminant only.** Wave 3's `editxr-projection` owns the rich cell
/// target — the byte range, the anchor reference and the payload; this tag is
/// what a golden frame needs and is deliberately all it carries. When projection
/// lands, its type maps onto this one rather than replacing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CellTarget {
    /// The cell shows source text.
    Source,
    /// The cell shows something the projection added: decoration, a marker, a
    /// rendered substitution.
    Synthetic,
    /// The cell is padding — the continuation column of a wide glyph, or blank
    /// space with no source behind it.
    #[default]
    Padding,
}

impl CellTarget {
    /// The stored form.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Synthetic => "synthetic",
            Self::Padding => "padding",
        }
    }
}

/// One terminal cell.
///
/// `glyph` is a **grapheme cluster**, not a `char`: `e` + U+0301 is one glyph in
/// one cell, and a ZWJ family emoji is one glyph in two. `width` is how many
/// columns it occupies, which is not derivable from the text alone — see the
/// ambiguous-width policy on [`Frame`].
#[derive(Debug, PartialEq, Eq, Hash, Default)]
pub struct Cell {
    /// The grapheme cluster shown, or a single space for a blank cell.
    pub glyph: String,
    /// Columns occupied: 0 for the continuation column of a wide glyph, 1 for a
    /// narrow one, 2 for a wide one.
    pub width: u8,
    /// Foreground colour.
    pub fg: Color,
    /// Background colour.
    pub bg: Color,
    /// Style modifiers.
    pub modifiers: Modifiers,
    /// What the cell is showing (§11.3).
    pub target: CellTarget,
}

impl Clone for Cell {
    fn clone(&self) -> Self {
        Self {
            glyph: frame_glyph(&self.glyph),
            width: self.width,
            fg: self.fg,
            bg: self.bg,
            modifiers: self.modifiers,
            target: self.target,
        }
    }
}

impl Cell {
    /// A blank cell: one space, no colour, no modifiers, padding.
    ///
    /// This is the cell a frame is filled with, and the one the stored form
    /// omits — only cells differing from it are written.
    #[must_use]
    pub fn blank() -> Self {
        Self {
            glyph: frame_glyph(" "),
            width: 1,
            fg: Color::Default,
            bg: Color::Default,
            modifiers: Modifiers::default(),
            target: CellTarget::Padding,
        }
    }

    /// A source cell showing `glyph` at the given width, with no styling.
    #[must_use]
    pub fn source(glyph: &str, width: u8) -> Self {
        Self {
            glyph: frame_glyph(glyph),
            width,
            fg: Color::Default,
            bg: Color::Default,
            modifiers: Modifiers::default(),
            target: CellTarget::Source,
        }
    }
}

/// How the terminal treats East Asian Ambiguous width (spec §11.4 l. 788).
///
/// Recorded per frame because §11.4 defines it as **terminal configuration**:
/// two runs of the same frame value under two policies legitimately produce
/// different cell counts, so an artifact without it is not reproducible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AmbiguousWidth {
    /// Ambiguous-width characters occupy one column.
    #[default]
    Narrow,
    /// Ambiguous-width characters occupy two columns.
    Wide,
}

impl AmbiguousWidth {
    /// The stored form.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Narrow => "narrow",
            Self::Wide => "wide",
        }
    }
}

/// The terminal capabilities a frame was rendered under.
///
/// **An ordered set of opaque tokens.** The harness stores them, compares them
/// byte for byte, and never interprets them (hq ruling, 2026-09-14): what a
/// capability *is* belongs to Wave 3's renderer, and a harness that understood
/// capabilities would be deciding a question that is not yet asked. Ordered so
/// that two frames declaring the same capabilities in different order still
/// compare equal.
#[derive(Debug, PartialEq, Eq, Hash, Default)]
pub struct CapabilitySet(Vec<String>);

impl Clone for CapabilitySet {
    fn clone(&self) -> Self {
        if self.0.is_empty() {
            return Self(Vec::new());
        }
        let in_build = BUILD_CONTEXT.with(|current| current.borrow().is_some());
        if !in_build {
            return Self(self.0.clone());
        }
        let vec_bytes = self.0.len().saturating_mul(std::mem::size_of::<String>());
        let fits = charge_frame_allocations(
            std::iter::once(vec_bytes).chain(self.0.iter().map(String::capacity)),
        );
        if !fits {
            return Self(Vec::new());
        }
        let out = self.0.clone();
        record_minted_capabilities(&out, out.capacity());
        Self(out)
    }
}

impl CapabilitySet {
    /// An empty set: no capabilities declared.
    #[must_use]
    pub fn none() -> Self {
        Self(Vec::new())
    }

    /// A set from tokens, de-duplicated and ordered.
    #[must_use]
    pub fn from_tokens<I, S>(tokens: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let in_build = BUILD_CONTEXT.with(|current| current.borrow().is_some());
        if !in_build {
            let mut out: Vec<String> = tokens.into_iter().map(Into::into).collect();
            out.sort();
            out.dedup();
            out.shrink_to_fit();
            return Self(out);
        }
        let iter = tokens.into_iter();
        let (lower, upper) = iter.size_hint();
        let mut out: Vec<String> = Vec::new();
        if lower > 0 && upper == Some(lower) {
            if !charge_frame_allocation(lower.saturating_mul(std::mem::size_of::<String>())) {
                return Self(Vec::new());
            }
            out.reserve_exact(lower);
        }
        for raw in iter {
            let token: String = raw.into();
            if out.binary_search(&token).is_ok() {
                continue;
            }
            if out.len() == out.capacity() {
                let next = out.capacity().saturating_mul(2).max(4);
                if !charge_frame_allocation(next.saturating_mul(std::mem::size_of::<String>())) {
                    return Self(Vec::new());
                }
                out.reserve_exact(next - out.len());
            }
            if !charge_frame_allocation(token.capacity()) {
                return Self(Vec::new());
            }
            let idx = out.binary_search(&token).unwrap_err();
            out.insert(idx, token);
        }
        record_minted_capabilities(&out, out.capacity());
        Self(out)
    }

    /// The tokens, in order.
    pub fn tokens(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }

    /// Whether no capability is declared.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The stored form: comma-separated tokens, or `none`.
    #[must_use]
    pub fn to_field(&self) -> String {
        if self.0.is_empty() {
            "none".to_owned()
        } else {
            self.tokens().collect::<Vec<_>>().join(",")
        }
    }
}

/// A position in the grid, zero-based.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CellPosition {
    /// Row, zero-based from the top.
    pub row: u16,
    /// Column, zero-based from the left.
    pub col: u16,
}

impl fmt::Display for CellPosition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "r={} c={}", self.row, self.col)
    }
}

/// An out-of-bounds cell write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutOfBounds {
    /// The position that was asked for.
    pub position: CellPosition,
    /// The frame's width.
    pub width: u16,
    /// The frame's height.
    pub height: u16,
}

impl fmt::Display for OutOfBounds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} is outside a {}x{} frame",
            self.position, self.width, self.height
        )
    }
}

impl std::error::Error for OutOfBounds {}

/// Document gutter awaiting composition at the terminal renderer boundary.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LineNumberGutter {
    /// Decimal line-count width plus one separating space, before clipping.
    pub width: u16,
    /// One source-line label per document screen row; continuation rows are blank.
    pub labels: Vec<Option<usize>>,
    /// Optional per-row Git diff marker glyph (`+`, `~`, `_`, ` `) composed in the gutter separator column (`R935-GIT-02`).
    pub diff_markers: Vec<Option<char>>,
    /// Overlay cells whose positions remain absolute after document shifting.
    pub overlays: Vec<(CellPosition, Cell)>,
}

// The number and its padding are ASCII, so the byte boundary before the
// rightmost digits is also a character boundary even for a multibyte marker.
fn visible_gutter_label(line: usize, marker: char, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let mut label = format!("{line:>digits$}{marker}", digits = width - 1);
    let number_end = label.len() - marker.len_utf8();
    let start = number_end.saturating_sub(width - 1);
    label.drain(..start);
    label
}

/// A rendered frame: a dense grid of cells plus the facts needed to reproduce it.
///
/// Dense rather than sparse on purpose. The comparison's cell count is then the
/// area it actually walked, so "how many cells were examined" is a measurement
/// rather than a bookkeeping value — which is what makes a vacuous comparison
/// distinguishable from a real one. The *stored* form is sparse: only cells that
/// differ from [`Cell::blank`] are written.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct Frame {
    width: u16,
    height: u16,
    cursor: Option<CellPosition>,
    width_policy: AmbiguousWidth,
    capabilities: CapabilitySet,
    cells: Vec<Option<Cell>>,
    blank: Cell,
    line_numbers: Option<LineNumberGutter>,
    // Semantic gutter identity survives consumption of composition payloads.
    line_number_width: u16,
    // Destroy payloads before releasing their physical allocation observation.
    runtime: FrameRuntime,
}

impl Frame {
    fn charge_clone_allocations(&self) -> bool {
        let cells_bytes = self
            .cells
            .capacity()
            .saturating_mul(std::mem::size_of::<Option<Cell>>());
        let blank_bytes = self.blank.glyph.capacity();
        let caps_vec_bytes = self
            .capabilities
            .0
            .capacity()
            .saturating_mul(std::mem::size_of::<String>());
        let gutter_vec_bytes = self.line_numbers.as_ref().map_or([0, 0, 0], |gutter| {
            [
                gutter
                    .labels
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Option<usize>>()),
                gutter
                    .diff_markers
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Option<char>>()),
                gutter
                    .overlays
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(CellPosition, Cell)>()),
            ]
        });
        charge_frame_allocations(
            [cells_bytes, blank_bytes, caps_vec_bytes]
                .into_iter()
                .chain(gutter_vec_bytes)
                .chain(
                    self.cells
                        .iter()
                        .flatten()
                        .map(|cell| cell.glyph.capacity()),
                )
                .chain(self.capabilities.0.iter().map(String::capacity))
                .chain(
                    self.line_numbers
                        .iter()
                        .flat_map(|gutter| gutter.overlays.iter())
                        .map(|(_, cell)| cell.glyph.capacity()),
                ),
        )
    }

    fn empty_refused_clone(&self, runtime: FrameRuntime) -> Self {
        Self {
            width: 0,
            height: 0,
            cursor: None,
            width_policy: self.width_policy,
            capabilities: CapabilitySet::none(),
            cells: Vec::new(),
            blank: Cell {
                glyph: String::new(),
                width: self.blank.width,
                fg: self.blank.fg,
                bg: self.blank.bg,
                modifiers: self.blank.modifiers,
                target: self.blank.target,
            },
            line_numbers: None,
            line_number_width: 0,
            runtime,
        }
    }
}

impl Clone for Frame {
    fn clone(&self) -> Self {
        let fits = self.charge_clone_allocations();
        let mut runtime = FrameRuntime::new(fits && !self.cells.is_empty());
        if runtime.observer.is_none() {
            runtime.observer.clone_from(&self.runtime.observer);
            runtime.allocated();
        }
        if !fits {
            return self.empty_refused_clone(runtime);
        }
        // Every glyph and capability buffer has already been charged above;
        // Cell::clone and CapabilitySet::clone charge too.
        let copy_cell = |cell: &Cell| Cell {
            glyph: cell.glyph.clone(),
            width: cell.width,
            fg: cell.fg,
            bg: cell.bg,
            modifiers: cell.modifiers,
            target: cell.target,
        };
        Self {
            width: self.width,
            height: self.height,
            cursor: self.cursor,
            width_policy: self.width_policy,
            capabilities: CapabilitySet(self.capabilities.0.clone()),
            cells: self
                .cells
                .iter()
                .map(|cell| cell.as_ref().map(&copy_cell))
                .collect(),
            blank: copy_cell(&self.blank),
            line_numbers: self.line_numbers.as_ref().map(|gutter| LineNumberGutter {
                width: gutter.width,
                labels: gutter.labels.clone(),
                diff_markers: gutter.diff_markers.clone(),
                overlays: gutter
                    .overlays
                    .iter()
                    .map(|(pos, cell)| (*pos, copy_cell(cell)))
                    .collect(),
            }),
            line_number_width: self.line_number_width,
            runtime,
        }
    }
}

impl Frame {
    /// A frame of blank cells.
    ///
    /// A zero width or height is allowed and produces a **zero-area** frame,
    /// which the comparison treats as vacuous rather than as something that can
    /// match. Rejecting it here would move that decision out of the place that
    /// reports outcomes.
    #[must_use]
    pub fn blank(width: u16, height: u16, width_policy: AmbiguousWidth) -> Self {
        let area = usize::from(width) * usize::from(height);
        let fits = charge_frame_allocations([
            area.saturating_mul(std::mem::size_of::<Option<Cell>>()),
            usize::from(height).saturating_mul(std::mem::size_of::<Option<usize>>()),
            1,
        ]);
        Self {
            width: if fits { width } else { 0 },
            height: if fits { height } else { 0 },
            cursor: None,
            width_policy,
            capabilities: CapabilitySet::none(),
            cells: if fits { vec![None; area] } else { Vec::new() },
            blank: Cell {
                glyph: if fits { " ".to_owned() } else { String::new() },
                width: 1,
                fg: Color::Default,
                bg: Color::Default,
                modifiers: Modifiers::default(),
                target: CellTarget::Padding,
            },
            line_numbers: None,
            line_number_width: 0,
            runtime: {
                let mut runtime = FrameRuntime::new(fits && area != 0);
                runtime.label_precharge_available = fits;
                runtime
            },
        }
    }

    /// Whether construction admission rejected an allocation before copying it.
    pub fn construction_refused(&self) -> bool {
        self.runtime
            .budget
            .as_ref()
            .is_some_and(|budget| budget.refused.load(Ordering::Acquire))
    }

    pub(crate) fn construction_refusal(&self) -> Option<(usize, usize)> {
        self.runtime
            .budget
            .as_ref()
            .filter(|budget| budget.refused.load(Ordering::Acquire))
            .map(|budget| (budget.attempted.load(Ordering::Acquire), budget.capacity))
    }

    pub(crate) fn bind_backing(&mut self, backing: crate::frame_budget::WeakFrame) {
        self.runtime.backing = Some(backing);
    }

    /// A nonowning view of the exact charged backing, never a detached cell copy.
    pub fn weak_backing(&self) -> Option<crate::frame_budget::WeakFrame> {
        self.runtime
            .backing
            .as_ref()
            .filter(|weak| {
                weak.upgrade().is_some_and(|frame| {
                    std::ptr::eq(std::ptr::from_ref(&*frame), std::ptr::from_ref(self))
                })
            })
            .cloned()
    }

    /// Whether a runtime is observing this physical grid (including refusal notices).
    pub fn observed_allocation(&self) -> bool {
        self.runtime.observer.is_some()
    }

    /// Track a renderer's independently owned grid, so a copied cache cannot escape the witness.
    pub fn observe_mirror(&self) -> Option<FrameAllocation> {
        self.runtime
            .observer
            .as_ref()
            .map(FrameObserver::allocation)
    }

    /// Allocated capacities exposed by owned vectors and glyph strings, excluding allocator internals.
    pub fn owned_capacity_bytes(&self) -> Option<usize> {
        let mut bytes = self
            .cells
            .capacity()
            .checked_mul(std::mem::size_of::<Option<Cell>>())?
            .checked_add(self.blank.glyph.capacity())?;
        for cell in self.cells.iter().flatten() {
            bytes = bytes.checked_add(cell.glyph.capacity())?;
        }
        if let Some(gutter) = &self.line_numbers {
            bytes = bytes
                .checked_add(
                    gutter
                        .labels
                        .capacity()
                        .checked_mul(std::mem::size_of::<Option<usize>>())?,
                )?
                .checked_add(
                    gutter
                        .diff_markers
                        .capacity()
                        .checked_mul(std::mem::size_of::<Option<char>>())?,
                )?
                .checked_add(
                    gutter
                        .overlays
                        .capacity()
                        .checked_mul(std::mem::size_of::<(CellPosition, Cell)>())?,
                )?;
            for (_, cell) in &gutter.overlays {
                bytes = bytes.checked_add(cell.glyph.capacity())?;
            }
        }
        bytes = bytes.checked_add(
            self.capabilities
                .0
                .capacity()
                .checked_mul(std::mem::size_of::<String>())?,
        )?;
        for capability in &self.capabilities.0 {
            bytes = bytes.checked_add(capability.capacity())?;
        }
        Some(bytes)
    }

    /// Exact padded allocation bytes across every heap buffer owned by this frame
    /// (dense cell grid, blank glyph, cell glyphs, capability vector and tokens,
    /// gutter labels, diff markers, overlays vector and overlay cell glyphs).
    pub fn owned_padded_bytes(&self) -> Option<usize> {
        let mut bytes = padded_allocation_bytes(
            self.cells
                .capacity()
                .checked_mul(std::mem::size_of::<Option<Cell>>())?,
        )?
        .checked_add(padded_allocation_bytes(self.blank.glyph.capacity())?)?;
        for cell in self.cells.iter().flatten() {
            bytes = bytes.checked_add(padded_allocation_bytes(cell.glyph.capacity())?)?;
        }
        if let Some(gutter) = &self.line_numbers {
            bytes = bytes
                .checked_add(padded_allocation_bytes(
                    gutter
                        .labels
                        .capacity()
                        .checked_mul(std::mem::size_of::<Option<usize>>())?,
                )?)?
                .checked_add(padded_allocation_bytes(
                    gutter
                        .diff_markers
                        .capacity()
                        .checked_mul(std::mem::size_of::<Option<char>>())?,
                )?)?
                .checked_add(padded_allocation_bytes(
                    gutter
                        .overlays
                        .capacity()
                        .checked_mul(std::mem::size_of::<(CellPosition, Cell)>())?,
                )?)?;
            for (_, cell) in &gutter.overlays {
                bytes = bytes.checked_add(padded_allocation_bytes(cell.glyph.capacity())?)?;
            }
        }
        bytes = bytes.checked_add(padded_allocation_bytes(
            self.capabilities
                .0
                .capacity()
                .checked_mul(std::mem::size_of::<String>())?,
        )?)?;
        for capability in &self.capabilities.0 {
            bytes = bytes.checked_add(padded_allocation_bytes(capability.capacity())?)?;
        }
        Some(bytes)
    }

    fn charge_allocations(&self, sizes: impl IntoIterator<Item = usize>) -> bool {
        if let Some(budget) = self.runtime.budget.as_ref() {
            charge_budget_allocations(budget, self.runtime.observer.as_ref(), sizes)
        } else {
            charge_frame_allocations(sizes)
        }
    }

    fn charge_allocation(&self, bytes: usize) -> bool {
        self.charge_allocations([bytes])
    }

    fn claim_or_charge_string(&self, text: &str, cap: usize) -> bool {
        if cap == 0 {
            return true;
        }
        if claim_minted_buffer(self.runtime.budget.as_ref(), text.as_ptr() as usize, cap) {
            return true;
        }
        self.charge_allocation(cap)
    }

    fn set_precharged_cell(&mut self, position: CellPosition, cell: Cell) {
        if let Some(i) = self.index(position) {
            self.cells[i] = (cell != self.blank).then_some(cell);
        }
    }

    fn clear_after_refusal(&mut self) {
        self.width = 0;
        self.height = 0;
        self.cursor = None;
        self.capabilities = CapabilitySet::none();
        self.cells = Vec::new();
        self.blank.glyph = String::new();
        self.line_numbers = None;
        self.line_number_width = 0;
        self.runtime.label_precharge_available = false;
        self.runtime.release_grid_observation();
    }

    pub(crate) fn observe_with(&mut self, observer: &FrameObserver) {
        if self.runtime.observer.is_none() {
            self.runtime.observer = Some(observer.clone());
            self.runtime.allocated();
        }
    }

    /// Compose the gutter by moving cells in their existing grid, without a candidate copy.
    pub fn compose_in_place(&mut self) {
        if self.construction_refused() {
            self.line_numbers = None;
            return;
        }
        let cursor = self.display_cursor();
        let Some(gutter) = self.line_numbers.take() else {
            return;
        };
        let offset = gutter.width.min(self.width);
        let mut buf = [0u8; 4];
        for row in 0..gutter.labels.len().min(usize::from(self.height)) {
            let width = usize::from(self.width);
            let offset = usize::from(offset);
            let start = row * width;
            {
                let cells = &mut self.cells[start..start + width];
                for (col, cell) in cells
                    .iter_mut()
                    .enumerate()
                    .take(width.saturating_sub(offset))
                {
                    if usize::from(cell.as_ref().unwrap_or(&self.blank).width)
                        > width.saturating_sub(offset + col)
                    {
                        *cell = None;
                    }
                }
                cells.rotate_right(offset);
                for cell in &mut cells[..offset] {
                    *cell = None;
                }
            }
            if let Some(line) = gutter.labels[row] {
                if !self.charge_allocation(usize::from(gutter.width)) {
                    break;
                }
                let marker = gutter.diff_markers.get(row).and_then(|m| *m).unwrap_or(' ');
                let label = visible_gutter_label(line, marker, offset);
                let mut refused = false;
                for (col, ch) in label.chars().take(offset).enumerate() {
                    if !self.charge_allocation(ch.len_utf8()) {
                        refused = true;
                        break;
                    }
                    let mut cell = Cell {
                        glyph: ch.encode_utf8(&mut buf).to_owned(),
                        width: 1,
                        fg: Color::Default,
                        bg: Color::Default,
                        modifiers: Modifiers::default(),
                        target: CellTarget::Synthetic,
                    };
                    cell.modifiers.dim = true;
                    self.cells[start + col] = Some(cell);
                }
                if refused {
                    break;
                }
            }
        }
        if !self.construction_refused() {
            for (position, cell) in gutter.overlays {
                self.set_precharged_cell(position, cell);
            }
        }
        self.cursor = cursor;
    }

    /// The frame's width in columns.
    #[must_use]
    pub const fn width(&self) -> u16 {
        self.width
    }

    /// The frame's height in rows.
    #[must_use]
    pub const fn height(&self) -> u16 {
        self.height
    }

    /// Columns times rows. Zero for a zero-area frame.
    #[must_use]
    pub fn area(&self) -> usize {
        self.cells.len()
    }

    /// The cursor position, if the frame has one.
    #[must_use]
    pub const fn cursor(&self) -> Option<CellPosition> {
        self.cursor
    }

    /// Sets the cursor position.
    pub fn set_cursor(&mut self, cursor: Option<CellPosition>) {
        self.cursor = cursor;
    }

    /// The ambiguous-width policy in force.
    #[must_use]
    pub const fn width_policy(&self) -> AmbiguousWidth {
        self.width_policy
    }

    /// The declared capability set.
    #[must_use]
    pub const fn capabilities(&self) -> &CapabilitySet {
        &self.capabilities
    }

    /// Declares the capability set this frame was rendered under.
    pub fn set_capabilities(&mut self, capabilities: CapabilitySet) {
        if self.construction_refused() {
            return;
        }
        let vec_ptr = capabilities.0.as_ptr() as usize;
        let vec_bytes = capabilities
            .0
            .capacity()
            .saturating_mul(std::mem::size_of::<String>());
        let budget = self.runtime.budget.as_ref();
        let vec_minted = has_minted_buffer(budget, vec_ptr, vec_bytes);
        let vec_charge = if !vec_minted && vec_bytes > 0 {
            vec_bytes
        } else {
            0
        };
        let ok = self.charge_allocations(std::iter::once(vec_charge).chain(
            capabilities.0.iter().map(|token| {
                let cap = token.capacity();
                if cap > 0 && !has_minted_buffer(budget, token.as_ptr() as usize, cap) {
                    cap
                } else {
                    0
                }
            }),
        ));
        if !ok {
            return;
        }
        let budget = self.runtime.budget.as_ref();
        if vec_minted && vec_bytes > 0 {
            let _ = claim_minted_buffer(budget, vec_ptr, vec_bytes);
        }
        for token in &capabilities.0 {
            let cap = token.capacity();
            if cap > 0 {
                let _ = claim_minted_buffer(budget, token.as_ptr() as usize, cap);
            }
        }
        self.capabilities = capabilities;
    }

    /// Attach source labels without changing document coordinates.
    pub fn set_line_numbers(&mut self, width: u16, mut labels: Vec<Option<usize>>) {
        if self.construction_refused() {
            return;
        }
        labels.truncate(usize::from(self.height.saturating_sub(1)));
        let precharged = if self.runtime.label_precharge_available {
            usize::from(self.height)
        } else {
            0
        };
        let additional = labels
            .capacity()
            .saturating_sub(precharged)
            .saturating_mul(std::mem::size_of::<Option<usize>>());
        if !self.charge_allocation(additional) {
            return;
        }
        self.runtime.label_precharge_available = false;
        self.line_number_width = width;
        self.line_numbers = Some(LineNumberGutter {
            width,
            labels,
            diff_markers: Vec::new(),
            overlays: Vec::new(),
        });
    }

    /// Attach per-row Git diff marker glyphs (`+`, `~`, `_`, ` `) to the active gutter (`R935-GIT-02`).
    pub fn set_gutter_diff_markers(&mut self, mut markers: Vec<Option<char>>) {
        if self.construction_refused() {
            return;
        }
        let Some((label_len, gutter_width)) = self
            .line_numbers
            .as_ref()
            .map(|gutter| (gutter.labels.len(), gutter.width))
        else {
            return;
        };
        markers.truncate(label_len);
        let markers_bytes = markers
            .capacity()
            .saturating_mul(std::mem::size_of::<Option<char>>());
        let Some(gutter) = self.line_numbers.as_ref() else {
            return;
        };
        let marker_col = gutter_width.saturating_sub(1);
        let ok = self.charge_allocations(
            std::iter::once(markers_bytes).chain(
                markers
                    .iter()
                    .enumerate()
                    .filter_map(move |(row, marker)| {
                        let ch = (*marker)?;
                        if gutter_width == 0 {
                            return None;
                        }
                        #[allow(clippy::cast_possible_truncation)]
                        let row_u16 = row as u16;
                        let matches = gutter
                            .overlays
                            .iter()
                            .filter(|(pos, _)| pos.row == row_u16 && pos.col == marker_col)
                            .count();
                        Some(std::iter::repeat_n(ch.len_utf8(), matches))
                    })
                    .flatten(),
            ),
        );
        if !ok {
            return;
        }
        let Some(gutter) = self.line_numbers.as_mut() else {
            return;
        };
        if gutter.width > 0 {
            let marker_col = gutter.width.saturating_sub(1);
            let mut buf = [0u8; 4];
            for (row, marker) in markers.iter().enumerate() {
                let Some(ch) = *marker else {
                    continue;
                };
                #[allow(clippy::cast_possible_truncation)]
                let row_u16 = row as u16;
                let glyph_str = ch.encode_utf8(&mut buf);
                for (pos, cell) in &mut gutter.overlays {
                    if pos.row == row_u16 && pos.col == marker_col {
                        glyph_str.clone_into(&mut cell.glyph);
                    }
                }
            }
        }
        gutter.diff_markers = markers;
    }

    /// Logical gutter width, including after its labels have been composed into cells.
    #[must_use]
    pub const fn line_number_width(&self) -> u16 {
        self.line_number_width
    }

    /// The optional document gutter awaiting terminal composition.
    #[must_use]
    pub const fn line_numbers(&self) -> Option<&LineNumberGutter> {
        self.line_numbers.as_ref()
    }

    /// The visible frame after shifting document cells into the gutter layout
    /// and applying absolute overlays. Tests can inspect the same cells the
    /// terminal paints; a gutter-free frame is borrowed without allocation.
    #[must_use]
    pub fn composed(&self) -> Cow<'_, Self> {
        let Some(gutter) = &self.line_numbers else {
            return Cow::Borrowed(self);
        };
        let width = self.width;
        let offset = gutter.width.min(width);
        let mut frame = Self::blank(width, self.height, self.width_policy);
        if frame.construction_refused() {
            return Cow::Owned(frame);
        }
        if let Some(observer) = &self.runtime.observer {
            frame.observe_with(observer);
        }
        frame.set_capabilities(self.capabilities.clone());
        if frame.construction_refused() {
            frame.clear_after_refusal();
            return Cow::Owned(frame);
        }
        frame.line_number_width = self.line_number_width;
        let mut buf = [0u8; 4];
        for row in 0..self.height {
            let document_row = usize::from(row) < gutter.labels.len();
            let shift = if document_row { offset } else { 0 };
            for col in 0..width.saturating_sub(shift) {
                let Some(cell) = self.cell(CellPosition { row, col }) else {
                    continue;
                };
                if cell == &self.blank {
                    continue;
                }
                // A wide leading cell must not spill past the clipped right edge.
                if document_row && u16::from(cell.width) > width.saturating_sub(col + shift) {
                    continue;
                }
                let _ = frame.set_cell(
                    CellPosition {
                        row,
                        col: col + shift,
                    },
                    cell.clone(),
                );
                if frame.construction_refused() {
                    frame.clear_after_refusal();
                    return Cow::Owned(frame);
                }
            }
            if document_row {
                let marker = gutter
                    .diff_markers
                    .get(usize::from(row))
                    .and_then(|m| *m)
                    .unwrap_or(' ');
                let label = gutter.labels[usize::from(row)].map_or_else(String::new, |line| {
                    visible_gutter_label(line, marker, usize::from(offset))
                });
                for (col, ch) in label.chars().take(usize::from(offset)).enumerate() {
                    let Ok(col) = u16::try_from(col) else {
                        continue;
                    };
                    let mut cell = Cell::source(ch.encode_utf8(&mut buf), 1);
                    cell.target = CellTarget::Synthetic;
                    cell.modifiers.dim = true;
                    let _ = frame.set_cell(CellPosition { row, col }, cell);
                    if frame.construction_refused() {
                        frame.clear_after_refusal();
                        return Cow::Owned(frame);
                    }
                }
            }
        }
        for (position, cell) in &gutter.overlays {
            let _ = frame.set_cell(*position, cell.clone());
            if frame.construction_refused() {
                frame.clear_after_refusal();
                return Cow::Owned(frame);
            }
        }
        frame.set_cursor(self.display_cursor());
        Cow::Owned(frame)
    }

    /// The final caret position, shared by cell and graphics rendering.
    #[must_use]
    pub fn display_cursor(&self) -> Option<CellPosition> {
        let mut cursor = self.cursor?;
        if cursor.col >= self.width || cursor.row >= self.height {
            return None;
        }
        if let Some(gutter) = &self.line_numbers {
            if usize::from(cursor.row) < gutter.labels.len() {
                let shift = gutter.width.min(self.width);
                if shift >= self.width {
                    // No content column is left beside the gutter.
                    return None;
                }
                // Clamp, not drop: the editor clamps a caret past the right edge
                // to the last column, and the gutter must not hide it there.
                cursor.col = cursor.col.saturating_add(shift).min(self.width - 1);
            }
        }
        Some(cursor)
    }

    /// Record an absolute overlay cell, retaining underlying document cells.
    ///
    /// With no gutter this is identical to `set_cell`.
    ///
    /// # Errors
    /// Returns `OutOfBounds` for a position outside this frame.
    pub fn set_overlay_cell(
        &mut self,
        position: CellPosition,
        cell: Cell,
    ) -> Result<(), OutOfBounds> {
        if self.index(position).is_none() {
            return Err(OutOfBounds {
                position,
                width: self.width,
                height: self.height,
            });
        }
        if let Some(grow_to) = self.line_numbers.as_ref().map(|gutter| {
            (gutter.overlays.len() == gutter.overlays.capacity())
                .then(|| gutter.overlays.capacity().saturating_mul(2).max(4))
        }) {
            let glyph_cap = cell.glyph.capacity();
            let glyph_minted = has_minted_buffer(
                self.runtime.budget.as_ref(),
                cell.glyph.as_ptr() as usize,
                glyph_cap,
            );
            let glyph_charge = if !glyph_minted && glyph_cap > 0 {
                glyph_cap
            } else {
                0
            };
            let vec_charge = grow_to.map_or(0, |next| {
                next.saturating_mul(std::mem::size_of::<(CellPosition, Cell)>())
            });
            if !self.charge_allocations([vec_charge, glyph_charge]) {
                return Ok(());
            }
            if glyph_minted && glyph_cap > 0 {
                let _ = claim_minted_buffer(
                    self.runtime.budget.as_ref(),
                    cell.glyph.as_ptr() as usize,
                    glyph_cap,
                );
            }
            if let Some(gutter) = self.line_numbers.as_mut() {
                if let Some(next) = grow_to {
                    gutter.overlays.reserve_exact(next - gutter.overlays.len());
                }
                gutter.overlays.push((position, cell));
            }
            Ok(())
        } else {
            self.set_cell(position, cell)
        }
    }

    /// The cell at `position`, or `None` when it is outside the frame.
    #[must_use]
    pub fn cell(&self, position: CellPosition) -> Option<&Cell> {
        self.index(position)
            .map(|i| self.cells[i].as_ref().unwrap_or(&self.blank))
    }

    /// Writes a cell.
    ///
    /// # Errors
    ///
    /// [`OutOfBounds`] when `position` is outside the frame. Reported rather
    /// than panicked on, for the reason `editxr-document` gives: a panic is a
    /// crash, not a report.
    pub fn set_cell(&mut self, position: CellPosition, cell: Cell) -> Result<(), OutOfBounds> {
        let Some(i) = self.index(position) else {
            return Err(OutOfBounds {
                position,
                width: self.width,
                height: self.height,
            });
        };
        if cell == self.blank {
            let cap = cell.glyph.capacity();
            if cap > 0 {
                let _ = claim_minted_buffer(
                    self.runtime.budget.as_ref(),
                    cell.glyph.as_ptr() as usize,
                    cap,
                );
            }
            self.cells[i] = None;
            return Ok(());
        }
        if !self.claim_or_charge_string(&cell.glyph, cell.glyph.capacity()) {
            return Ok(());
        }
        self.cells[i] = Some(cell);
        Ok(())
    }

    /// Every position in the frame, row-major.
    pub fn positions(&self) -> impl Iterator<Item = CellPosition> + '_ {
        let width = self.width;
        (0..self.height).flat_map(move |row| (0..width).map(move |col| CellPosition { row, col }))
    }

    fn index(&self, position: CellPosition) -> Option<usize> {
        if position.row >= self.height || position.col >= self.width {
            return None;
        }
        Some(usize::from(position.row) * usize::from(self.width) + usize::from(position.col))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::borrow::Cow;

    // traceability: F-054-STA-01 - the observer counts physical deep copies independently of slot tokens and releases on drop.
    #[test]
    fn physical_observer_sees_deep_copies_and_scope_unwind() {
        let observer = FrameObserver::default();
        let first = observer.build(4096, || Frame::blank(2, 2, AmbiguousWidth::Narrow));
        let second = first.clone();
        let third = second.clone();
        assert_eq!(observer.live(), 3);
        assert_eq!(observer.peak(), 3);
        drop((first, second, third));
        assert_eq!(observer.live(), 0);
        let caught = std::panic::catch_unwind(|| {
            observer.build(4096, || {
                let _frame = Frame::blank(2, 2, AmbiguousWidth::Narrow);
                panic!("intentional builder unwind");
            });
        });
        assert!(caught.is_err());
        assert_eq!(observer.live(), 0);
        let unobserved = Frame::blank(2, 2, AmbiguousWidth::Narrow);
        assert!(!unobserved.observed_allocation());
        assert_eq!(observer.live(), 0);
    }

    // traceability: F-054-UBI-02 - construction refuses at capacity plus one before copying the offered glyph.
    #[test]
    fn construction_envelope_checks_exact_boundary_before_copy() {
        let observer = FrameObserver::default();
        assert!(std::mem::size_of::<Option<Cell>>() <= std::mem::size_of::<Cell>());
        let first = observer.build(4096, || Frame::blank(1, 1, AmbiguousWidth::Narrow));
        let initial = first
            .runtime
            .budget
            .as_ref()
            .unwrap()
            .spent
            .load(Ordering::Acquire);
        drop(first);
        // One 16-byte glyph incurs the declared 16-byte header: exactly 32.
        let exact = observer.build(initial + 32, || {
            let mut frame = Frame::blank(1, 1, AmbiguousWidth::Narrow);
            frame
                .set_cell(
                    CellPosition { row: 0, col: 0 },
                    Cell::source("0123456789abcdef", 1),
                )
                .unwrap();
            frame
        });
        assert!(!exact.construction_refused());
        assert_eq!(
            exact.cell(CellPosition { row: 0, col: 0 }).unwrap().glyph,
            "0123456789abcdef"
        );
        let refused = observer.build(initial + 31, || {
            let mut frame = Frame::blank(1, 1, AmbiguousWidth::Narrow);
            frame
                .set_cell(
                    CellPosition { row: 0, col: 0 },
                    Cell::source("0123456789abcdef", 1),
                )
                .unwrap();
            frame
        });
        assert!(refused.construction_refused());
        assert_eq!(
            refused
                .cell(CellPosition { row: 0, col: 0 })
                .unwrap()
                .glyph
                .capacity(),
            0
        );
        drop((exact, refused));
        assert_eq!(observer.live(), 0);
    }

    // traceability: F-054-STA-01 - in-place gutter composition equals the old allocating oracle at narrow Unicode edges and overlays.
    #[test]
    fn in_place_gutter_matches_composed_oracle_without_a_grid_copy() {
        for width in [1, 2, 3, 8] {
            for glyph in ["A", "界", "e\u{301}", "👨‍👩‍👧‍👦"] {
                let observer = FrameObserver::default();
                let mut frame = observer.build(8192, || {
                    let mut frame = Frame::blank(width, 3, AmbiguousWidth::Narrow);
                    frame
                        .set_cell(
                            CellPosition { row: 0, col: 0 },
                            Cell::source(
                                glyph,
                                if glyph == "界" || glyph.starts_with('👨') {
                                    2
                                } else {
                                    1
                                },
                            ),
                        )
                        .unwrap();
                    if width > 1 {
                        let mut cell = Cell::blank();
                        cell.width = 0;
                        frame
                            .set_cell(CellPosition { row: 0, col: 1 }, cell)
                            .unwrap();
                    }
                    frame.set_cursor(Some(CellPosition {
                        row: 0,
                        col: width - 1,
                    }));
                    frame.set_line_numbers(2, vec![Some(1), None]);
                    frame
                        .set_overlay_cell(CellPosition { row: 1, col: 0 }, Cell::source("X", 1))
                        .unwrap();
                    frame
                });
                // Oracle is deliberately outside this observer; only the shipping in-place operation is counted.
                let mut unobserved = Frame::blank(width, 3, AmbiguousWidth::Narrow);
                for position in frame.positions() {
                    unobserved
                        .set_cell(position, frame.cell(position).unwrap().clone())
                        .unwrap();
                }
                unobserved.set_cursor(frame.cursor());
                unobserved.set_line_numbers(2, vec![Some(1), None]);
                unobserved
                    .set_overlay_cell(CellPosition { row: 1, col: 0 }, Cell::source("X", 1))
                    .unwrap();
                let expected = unobserved.composed();
                frame.compose_in_place();
                assert_eq!(&frame, &*expected, "width={width}, glyph={glyph}");
                assert_eq!(observer.peak(), 1);
                drop(frame);
                assert_eq!(observer.live(), 0);
            }
        }
    }

    // traceability: F-056-UBI-01 - the core oracle exposes shifted cells and absolute overlays without mutating source.
    #[test]
    fn composed_frame_exposes_gutter_shift_and_absolute_overlay() {
        let mut source = Frame::blank(8, 2, AmbiguousWidth::Narrow);
        source
            .set_cell(CellPosition { row: 0, col: 0 }, Cell::source("A", 1))
            .unwrap();
        source
            .set_cell(CellPosition { row: 0, col: 1 }, Cell::source("B", 1))
            .unwrap();
        source.set_line_numbers(2, vec![Some(1)]);
        let overlay = Cell::source("X", 1);
        source
            .set_overlay_cell(CellPosition { row: 0, col: 2 }, overlay.clone())
            .unwrap();

        let composed = source.composed();
        assert_eq!(
            composed.cell(CellPosition { row: 0, col: 2 }),
            Some(&overlay)
        );
        assert_eq!(
            composed
                .cell(CellPosition { row: 0, col: 3 })
                .unwrap()
                .glyph,
            "B"
        );
        assert_eq!(
            composed
                .cell(CellPosition { row: 0, col: 0 })
                .unwrap()
                .target,
            CellTarget::Synthetic
        );
        assert!(composed.line_numbers().is_none());
        assert_eq!(
            source.cell(CellPosition { row: 0, col: 0 }).unwrap().glyph,
            "A"
        );

        let plain = Frame::blank(8, 2, AmbiguousWidth::Narrow);
        assert!(matches!(plain.composed(), Cow::Borrowed(_)));
    }

    // traceability: untraced - R935-GIT-02 set_gutter_diff_markers composes '+', '~', '_', ' ' in both composed() and compose_in_place()
    #[test]
    fn set_gutter_diff_markers_composes_in_oracle_and_in_place() {
        let mut frame = Frame::blank(8, 4, AmbiguousWidth::Narrow);
        for row in 0..3 {
            frame
                .set_cell(CellPosition { row, col: 0 }, Cell::source("X", 1))
                .unwrap();
        }
        frame.set_line_numbers(2, vec![Some(1), Some(2), Some(3)]);
        frame.set_gutter_diff_markers(vec![Some('+'), Some('~'), Some('_')]);

        let composed = frame.composed();
        assert_eq!(
            composed
                .cell(CellPosition { row: 0, col: 1 })
                .unwrap()
                .glyph,
            "+"
        );
        assert_eq!(
            composed
                .cell(CellPosition { row: 1, col: 1 })
                .unwrap()
                .glyph,
            "~"
        );
        assert_eq!(
            composed
                .cell(CellPosition { row: 2, col: 1 })
                .unwrap()
                .glyph,
            "_"
        );

        let expected = composed.into_owned();
        frame.compose_in_place();
        assert_eq!(frame, expected);
    }
}
