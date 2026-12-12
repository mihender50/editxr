//! First-slice multi-cursor state, normalization, atomic transaction builder,
//! history cursor restoration, and frame cursor projection (`R935-MCUR-01..05`).

use editxr_core::command::{CursorByteRange, MultiCursorError};
use editxr_core::history::HistoryIntent;
use editxr_core::markdown_projection::{
    caret_screen_col, next_char_boundary, next_cluster_boundary, prev_char_boundary,
    prev_cluster_boundary,
};
use editxr_core::reducer::{
    build_multi_cursor_semantic_edit, post_multi_cursor_offsets, validate_multi_cursor_ranges,
};
use editxr_core::{AppCommand, CellPosition, Frame};
use editxr_document::TransactionId;

use super::overlay_text::column_of_byte;
use super::EditorApp;

/// Maximum number of secondary cursors retained in one editor session.
pub(crate) const MAX_SECONDARY_CURSORS: usize = 255;

/// Maximum number of multi-cursor undo/redo cursor-set snapshots retained per session.
const MAX_MULTI_CURSOR_HISTORY: usize = 256;

/// One secondary cursor (and optional selection anchor) in document `(row, byte_col)` coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct SecondaryCursor {
    /// Zero-based document line index.
    pub row: usize,
    /// Byte offset into `row`, always on a UTF-8 character boundary.
    pub col: usize,
    /// Optional selection anchor line index.
    pub selection_anchor_row: Option<usize>,
    /// Optional selection anchor byte column.
    pub selection_anchor_col: Option<usize>,
}

impl SecondaryCursor {
    /// Construct a point secondary cursor at `(row, col)`.
    #[must_use]
    pub const fn point(row: usize, col: usize) -> Self {
        Self {
            row,
            col,
            selection_anchor_row: None,
            selection_anchor_col: None,
        }
    }

    /// Construct a secondary cursor with an active selection from `(anchor_row, anchor_col)` to `(row, col)`.
    #[must_use]
    pub const fn with_selection(
        row: usize,
        col: usize,
        anchor_row: usize,
        anchor_col: usize,
    ) -> Self {
        Self {
            row,
            col,
            selection_anchor_row: Some(anchor_row),
            selection_anchor_col: Some(anchor_col),
        }
    }
}

/// Complete snapshot of primary and secondary cursors before or after a multi-cursor edit (`R935-MCUR-04`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CursorSetSnapshot {
    /// Primary cursor line index.
    pub primary_row: usize,
    /// Primary cursor byte offset in line.
    pub primary_col: usize,
    /// Primary selection anchor line index.
    pub primary_anchor_row: Option<usize>,
    /// Primary selection anchor byte offset in line.
    pub primary_anchor_col: Option<usize>,
    /// Secondary cursors in canonical order.
    pub secondary: Vec<SecondaryCursor>,
}

/// Recorded cursor set before and after one committed multi-cursor transaction (`R935-MCUR-04`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MultiCursorHistoryRecord {
    pub tx_id: TransactionId,
    pub before: CursorSetSnapshot,
    pub after: CursorSetSnapshot,
}

/// Multi-cursor state owned by `EditorApp`.
#[derive(Debug, Default, Clone)]
pub(super) struct MultiCursorState {
    pub(super) secondary: Vec<SecondaryCursor>,
    pub(super) history: Vec<MultiCursorHistoryRecord>,
    pub(super) history_restored: bool,
    pub(super) extending_selection: bool,
    generation: u64,
    occurrence: Option<OccurrenceContinuation>,
}

/// Direction of incremental occurrence selection (`PV-SELPREV-01..06`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OccurrenceDirection {
    Next,
    Previous,
}

/// Bounded selection metadata, never an alternative document authority.
#[derive(Debug, Clone)]
struct OccurrenceContinuation {
    target: editxr_core::state::SourceTarget,
    revision: editxr_document::BufferRevision,
    primary: (usize, usize, Option<usize>, Option<usize>),
    generation: u64,
    direction: OccurrenceDirection,
    literal: String,
    origin: usize,
    next: usize,
    wrapped: bool,
    exhausted: bool,
}

impl OccurrenceContinuation {
    fn next_range(
        &mut self,
        source: &str,
        boundaries: &[bool],
        occupied: &[CursorByteRange],
        work: &mut usize,
    ) -> Result<Option<CursorByteRange>, &'static str> {
        let prefix = occurrence_prefix(self.literal.as_bytes(), work)?;
        let first_window = match (self.direction, self.wrapped) {
            (OccurrenceDirection::Next, false) => self.next..source.len(),
            (OccurrenceDirection::Next, true) => self.next..self.origin,
            (OccurrenceDirection::Previous, false) => 0..self.next,
            (OccurrenceDirection::Previous, true) => self.origin..self.next,
        };
        let mut found = occurrence_scan_window(
            source.as_bytes(),
            self.literal.as_bytes(),
            &prefix,
            boundaries,
            first_window,
            occupied,
            self.direction,
            work,
        )?;
        if found.is_none() && !self.wrapped {
            self.wrapped = true;
            let wrap_window = match self.direction {
                OccurrenceDirection::Next => 0..self.origin,
                OccurrenceDirection::Previous => self.origin..source.len(),
            };
            found = occurrence_scan_window(
                source.as_bytes(),
                self.literal.as_bytes(),
                &prefix,
                boundaries,
                wrap_window,
                occupied,
                self.direction,
                work,
            )?;
        }
        Ok(found)
    }
}

pub(super) const OCCURRENCE_SOURCE_LIMIT: usize = 1_048_576;
pub(super) const OCCURRENCE_LITERAL_LIMIT: usize = 4096;
pub(super) const OCCURRENCE_WORK_LIMIT: usize = 8_388_608;
const OCCURRENCE_CURSOR_CAP: usize = {
    let cap = MAX_SECONDARY_CURSORS + 1;
    if editxr_core::reducer::MAX_MULTI_CURSOR_RANGES < cap {
        editxr_core::reducer::MAX_MULTI_CURSOR_RANGES
    } else {
        cap
    }
};

/// Validated search inputs shared by select-next, select-previous and select-all.
struct OccurrenceInput {
    target: editxr_core::state::SourceTarget,
    source: String,
    boundaries: Vec<bool>,
    occupied: Vec<CursorByteRange>,
    literal: String,
    primary: CursorByteRange,
}

fn spend(work: &mut usize, amount: usize) -> Result<(), &'static str> {
    *work = work
        .checked_sub(amount)
        .ok_or("Occurrence search work budget depleted")?;
    Ok(())
}

fn occurrence_equal(a: u8, b: u8, work: &mut usize) -> Result<bool, &'static str> {
    spend(work, 2)?; // each comparison inspects one source/prefix byte and one needle byte
    Ok(a == b)
}

// KMP retains only a needle-sized prefix table, not an all-matches collection.
fn occurrence_prefix(needle: &[u8], work: &mut usize) -> Result<Vec<usize>, &'static str> {
    let mut prefix = vec![0; needle.len()];
    let mut matched = 0;
    for i in 1..needle.len() {
        while matched > 0 && !occurrence_equal(needle[i], needle[matched], work)? {
            matched = prefix[matched - 1];
        }
        if occurrence_equal(needle[i], needle[matched], work)? {
            matched += 1;
        }
        prefix[i] = matched;
    }
    Ok(prefix)
}

fn occurrence_scan(
    source: &[u8],
    needle: &[u8],
    prefix: &[usize],
    boundaries: &[bool],
    window: std::ops::Range<usize>,
    occupied: &[CursorByteRange],
    work: &mut usize,
) -> Result<Option<CursorByteRange>, &'static str> {
    occurrence_scan_window(
        source,
        needle,
        prefix,
        boundaries,
        window,
        occupied,
        OccurrenceDirection::Next,
        work,
    )
}

#[allow(clippy::too_many_arguments)]
fn occurrence_scan_window(
    source: &[u8],
    needle: &[u8],
    prefix: &[usize],
    boundaries: &[bool],
    window: std::ops::Range<usize>,
    occupied: &[CursorByteRange],
    direction: OccurrenceDirection,
    work: &mut usize,
) -> Result<Option<CursorByteRange>, &'static str> {
    let mut matched = 0;
    // LIMIT: retain at most one candidate range while scanning, never a collection of matches.
    let mut latest = None;
    for i in window {
        while matched > 0 && !occurrence_equal(source[i], needle[matched], work)? {
            matched = prefix[matched - 1];
        }
        if occurrence_equal(source[i], needle[matched], work)? {
            matched += 1;
        }
        if matched == needle.len() {
            let end = i + 1;
            let start = end - needle.len();
            if boundaries[start] && boundaries[end] {
                let mut overlap = false;
                for range in occupied {
                    spend(work, 1)?;
                    if (range.start < end && start < range.end)
                        || (range.is_empty() && start <= range.start && range.start < end)
                    {
                        overlap = true;
                        break;
                    }
                }
                if !overlap {
                    let candidate = CursorByteRange::new(start, end);
                    if direction == OccurrenceDirection::Next {
                        return Ok(Some(candidate));
                    }
                    latest = Some(candidate);
                }
            }
            matched = prefix[matched - 1];
        }
    }
    Ok(latest)
}

impl EditorApp {
    #[cfg(test)]
    pub(super) fn has_occurrence_continuation(&self) -> bool {
        self.multi_cursor.occurrence.is_some()
    }

    pub(super) fn prepare_occurrence_job_control(&mut self) {
        self.retire_occurrence();
        self.cancel_modal_operator();
    }

    pub(super) fn retire_occurrence(&mut self) {
        self.multi_cursor.occurrence = None;
        self.multi_cursor.generation = self.multi_cursor.generation.wrapping_add(1);
    }

    fn occurrence_primary(&self) -> (usize, usize, Option<usize>, Option<usize>) {
        (
            self.cursor_row,
            self.cursor_col,
            self.selection_anchor_row,
            self.selection_anchor_col,
        )
    }

    pub(super) fn retire_stale_occurrence(&mut self) {
        let stale = self.multi_cursor.occurrence.as_ref().is_some_and(|c| {
            self.source_target().as_ref() != Some(&c.target)
                || self.editor_state.document.revision() != c.revision
                || self.occurrence_primary() != c.primary
                || self.multi_cursor.generation != c.generation
                || !self.raw_view
                || self.modal_editing.mode != super::modal_editing::Mode::Disabled
                || self.non_palette_modal_owns_input()
        });
        if stale {
            self.retire_occurrence();
        }
    }

    pub(super) fn select_next_occurrence(&mut self) {
        if let Err(reason) = self.select_next_occurrence_with_budget(OCCURRENCE_WORK_LIMIT) {
            self.notification = Some(reason.into());
        }
    }

    pub(super) fn select_next_occurrence_with_budget(
        &mut self,
        work: usize,
    ) -> Result<(), &'static str> {
        self.select_occurrence_with_budget(OccurrenceDirection::Next, work)
    }

    pub(super) fn select_previous_occurrence(&mut self) {
        if let Err(reason) = self.select_previous_occurrence_with_budget(OCCURRENCE_WORK_LIMIT) {
            self.notification = Some(reason.into());
        }
    }

    pub(super) fn select_previous_occurrence_with_budget(
        &mut self,
        work: usize,
    ) -> Result<(), &'static str> {
        self.select_occurrence_with_budget(OccurrenceDirection::Previous, work)
    }

    fn select_occurrence_with_budget(
        &mut self,
        direction: OccurrenceDirection,
        mut work: usize,
    ) -> Result<(), &'static str> {
        let input = self.occurrence_input(&mut work, true)?;
        let OccurrenceInput {
            target,
            source,
            boundaries,
            occupied,
            literal,
            primary,
        } = input;
        if self
            .multi_cursor
            .occurrence
            .as_ref()
            .is_some_and(|c| c.direction != direction)
        {
            self.multi_cursor.occurrence = None;
        }
        let origin = match direction {
            OccurrenceDirection::Next => primary.end,
            OccurrenceDirection::Previous => primary.start,
        };
        let mut continuation =
            self.multi_cursor
                .occurrence
                .clone()
                .unwrap_or_else(|| OccurrenceContinuation {
                    target,
                    revision: self.editor_state.document.revision(),
                    primary: self.occurrence_primary(),
                    generation: self.multi_cursor.generation,
                    direction,
                    literal,
                    origin,
                    next: origin,
                    wrapped: false,
                    exhausted: false,
                });
        if continuation.exhausted {
            return Err("No more occurrences");
        }
        let found = continuation.next_range(&source, &boundaries, &occupied, &mut work)?;
        let Some(range) = found else {
            continuation.exhausted = true;
            self.multi_cursor.occurrence = Some(continuation);
            return Err("No more occurrences");
        };
        let (ar, ac) = self.occurrence_row_col(range.start);
        let (row, col) = self.occurrence_row_col(range.end);
        if !self.add_secondary_selection(ar, ac, row, col) {
            return Err("Occurrence selection unavailable");
        }
        continuation.next = match direction {
            OccurrenceDirection::Next => range.end,
            OccurrenceDirection::Previous => range.start,
        };
        continuation.generation = self.multi_cursor.generation;
        self.multi_cursor.occurrence = Some(continuation);
        self.notification = None;
        Ok(())
    }

    pub(super) fn select_all_occurrences(&mut self) {
        if let Err(reason) = self.select_all_occurrences_with_budget(OCCURRENCE_WORK_LIMIT) {
            self.notification = Some(reason.into());
        }
    }

    /// Add every other whole-grapheme, nonoverlapping occurrence of the primary literal
    /// as one all-or-nothing change to the cursor set (`R935-MCUR3-01..05`).
    pub(super) fn select_all_occurrences_with_budget(
        &mut self,
        mut work: usize,
    ) -> Result<(), &'static str> {
        let input = self.occurrence_input(&mut work, false)?;
        let remaining = OCCURRENCE_CURSOR_CAP.saturating_sub(1 + self.multi_cursor.secondary.len());
        let prefix = occurrence_prefix(input.literal.as_bytes(), &mut work)?;
        // LIMIT: the candidate list holds at most remaining capacity plus one entry.
        let mut candidates: Vec<CursorByteRange> = Vec::new();
        let mut next = 0;
        while candidates.len() <= remaining {
            let Some(range) = occurrence_scan(
                input.source.as_bytes(),
                input.literal.as_bytes(),
                &prefix,
                &input.boundaries,
                next..input.source.len(),
                &input.occupied,
                &mut work,
            )?
            else {
                break;
            };
            next = range.end;
            candidates.push(range);
        }
        if candidates.is_empty() {
            return Err("No other occurrences");
        }
        if candidates.len() > remaining {
            return Err("Select all would exceed 256 cursors: nothing selected");
        }
        let mut merged = self.multi_cursor.secondary.clone();
        for range in &candidates {
            let (ar, ac) = self.occurrence_row_col(range.start);
            let (row, col) = self.occurrence_row_col(range.end);
            merged.push(SecondaryCursor::with_selection(row, col, ar, ac));
        }
        merged.sort_unstable();
        self.multi_cursor.secondary = merged;
        self.retire_occurrence(); // one generation bump, continuation retired
        self.notification = None;
        Ok(())
    }

    /// Shared admission, limits and literal extraction for select-next and select-all.
    fn occurrence_input(
        &mut self,
        work: &mut usize,
        enforce_cap: bool,
    ) -> Result<OccurrenceInput, &'static str> {
        self.retire_stale_occurrence();
        if !self.raw_view
            || self.modal_owns_input()
            || self.modal_editing.mode != super::modal_editing::Mode::Disabled
        {
            self.retire_occurrence();
            return Err("Occurrence selection requires ordinary raw source view");
        }
        if enforce_cap && self.multi_cursor.secondary.len() + 1 >= OCCURRENCE_CURSOR_CAP {
            return Err("Occurrence selection cursor limit reached");
        }
        let rope = self.editor_state.document.rope();
        if rope.len_bytes() > OCCURRENCE_SOURCE_LIMIT {
            return Err("Occurrence source exceeds 1048576 bytes");
        }
        let target = self
            .source_target()
            .ok_or("No active occurrence document")?;
        let (Some(anchor_row), Some(anchor_col)) =
            (self.selection_anchor_row, self.selection_anchor_col)
        else {
            return Err("Select a nonempty single-line literal of at most 4096 bytes");
        };
        if anchor_row != self.cursor_row
            || anchor_col == self.cursor_col
            || anchor_col.abs_diff(self.cursor_col) > OCCURRENCE_LITERAL_LIMIT
        {
            return Err("Select a nonempty single-line literal of at most 4096 bytes");
        }
        // Check the source bound BEFORE materializing any search view.
        let source = rope
            .slice_to_string(0..rope.len_bytes())
            .map_err(|_| "Invalid source")?;
        let occupied = self.occurrence_ranges(&source, work)?;
        let primary = occupied[0];
        let literal: String = source
            .get(primary.start..primary.end)
            .ok_or("Invalid occurrence selection")?
            .into();
        if literal.contains(['\r', '\n']) {
            return Err("Occurrence literals cannot cross a line break");
        }
        let cursor_row = self.cursor_row;
        if matches!(
            self.projection_mut().kind(cursor_row),
            editxr_core::markdown_projection::LineKind::Table { .. }
        ) {
            self.retire_occurrence();
            return Err("Occurrence selection is unavailable in tables");
        }
        spend(work, source.len())?;
        let mut boundaries = vec![false; source.len() + 1];
        for (offset, _, _) in editxr_core::markdown_projection::display_clusters(&source) {
            spend(work, 1)?;
            boundaries[offset] = true;
        }
        boundaries[source.len()] = true;
        if !boundaries[primary.start] || !boundaries[primary.end] {
            return Err("Occurrence selection must contain whole graphemes");
        }
        Ok(OccurrenceInput {
            target,
            source,
            boundaries,
            occupied,
            literal,
            primary,
        })
    }

    // Coordinates are validated against ONE bounded view, never a per-cursor line copy.
    fn occurrence_ranges(
        &self,
        source: &str,
        work: &mut usize,
    ) -> Result<Vec<CursorByteRange>, &'static str> {
        let rope = self.editor_state.document.rope();
        let offset = |row: usize, col: usize| -> Result<usize, &'static str> {
            if row >= self.line_count() {
                return Err("Invalid occurrence cursor range");
            }
            let start = rope.byte_of_row(row);
            let mut end = if row + 1 < self.line_count() {
                rope.byte_of_row(row + 1)
            } else {
                source.len()
            };
            if end > start && source.as_bytes()[end - 1] == b'\n' {
                end -= 1;
            }
            if end > start && source.as_bytes()[end - 1] == b'\r' {
                end -= 1;
            }
            if col > end - start || !source.is_char_boundary(start + col) {
                return Err("Invalid occurrence cursor range");
            }
            Ok(start + col)
        };
        let primary = SecondaryCursor {
            row: self.cursor_row,
            col: self.cursor_col,
            selection_anchor_row: self.selection_anchor_row,
            selection_anchor_col: self.selection_anchor_col,
        };
        let mut ranges = Vec::with_capacity(1 + self.multi_cursor.secondary.len());
        for cursor in std::iter::once(primary).chain(self.multi_cursor.secondary.iter().copied()) {
            spend(work, 1)?;
            let head = offset(cursor.row, cursor.col)?;
            let anchor = match (cursor.selection_anchor_row, cursor.selection_anchor_col) {
                (Some(row), Some(col)) => offset(row, col)?,
                (None, None) => head,
                _ => return Err("Invalid occurrence cursor range"),
            };
            // LIMIT: select_next_occurrence checks the inherited/256 total cap before this collection.
            ranges.push(CursorByteRange::new(anchor.min(head), anchor.max(head)));
        }
        Ok(ranges)
    }

    fn occurrence_row_col(&self, offset: usize) -> (usize, usize) {
        let rope = self.editor_state.document.rope();
        let (mut low, mut high) = (0, self.line_count());
        while low + 1 < high {
            let mid = usize::midpoint(low, high);
            if rope.byte_of_row(mid) <= offset {
                low = mid;
            } else {
                high = mid;
            }
        }
        (low, offset - rope.byte_of_row(low))
    }

    fn mc_coordinates_valid(&self) -> bool {
        let rope = self.editor_state.document.rope();
        let valid = |row: usize, col: usize| {
            if row >= rope.len_lines() {
                return false;
            }
            let start = rope.byte_of_row(row);
            let mut end = if row + 1 < rope.len_lines() {
                rope.byte_of_row(row + 1)
            } else {
                rope.len_bytes()
            };
            for ending in ["\n", "\r"] {
                if end > start && rope.slice_to_string(end - 1..end).as_deref() == Ok(ending) {
                    end -= 1;
                }
            }
            col <= end - start && rope.is_char_boundary(start + col)
        };
        let primary = SecondaryCursor {
            row: self.cursor_row,
            col: self.cursor_col,
            selection_anchor_row: self.selection_anchor_row,
            selection_anchor_col: self.selection_anchor_col,
        };
        std::iter::once(primary)
            .chain(self.multi_cursor.secondary.iter().copied())
            .all(|cursor| {
                valid(cursor.row, cursor.col)
                    && match (cursor.selection_anchor_row, cursor.selection_anchor_col) {
                        (Some(row), Some(col)) => valid(row, col),
                        (None, None) => true,
                        _ => false,
                    }
            })
    }

    fn mc_line_without_terminator(&self, row: usize) -> String {
        self.editor_state
            .document
            .rope()
            .line_to_string(row)
            .map(|s| s.trim_end_matches(&['\r', '\n'][..]).to_owned())
            .unwrap_or_default()
    }

    fn mc_clamp_point(&self, row: usize, col: usize) -> (usize, usize) {
        let clamped_row = row.min(self.line_count().saturating_sub(1));
        let line = self.mc_line_without_terminator(clamped_row);
        let mut clamped_col = col.min(line.len());
        if !line.is_char_boundary(clamped_col) {
            clamped_col = prev_char_boundary(&line, clamped_col);
        }
        (clamped_row, clamped_col)
    }

    fn mc_offset_for(&self, row: usize, col: usize) -> usize {
        let (r, c) = self.mc_clamp_point(row, col);
        self.editor_state.document.rope().byte_of_row(r) + c
    }

    fn mc_row_col_for_offset(&self, offset: usize) -> (usize, usize) {
        let rope = self.editor_state.document.rope();
        let clamped_offset = offset.min(rope.len_bytes());
        let (mut low, mut high) = (0, self.line_count());
        while low + 1 < high {
            let mid = usize::midpoint(low, high);
            if rope.byte_of_row(mid) <= clamped_offset {
                low = mid;
            } else {
                high = mid;
            }
        }
        let line = self.mc_line_without_terminator(low);
        let mut col = (clamped_offset - rope.byte_of_row(low)).min(line.len());
        if !line.is_char_boundary(col) {
            col = prev_char_boundary(&line, col);
        }
        (low, col)
    }

    fn primary_cursor_byte_range(&self) -> CursorByteRange {
        let caret = self.mc_offset_for(self.cursor_row, self.cursor_col);
        if let (Some(ar), Some(ac)) = (self.selection_anchor_row, self.selection_anchor_col) {
            let anchor = self.mc_offset_for(ar, ac);
            if anchor != caret {
                return CursorByteRange::new(anchor.min(caret), anchor.max(caret));
            }
        }
        CursorByteRange::point(caret)
    }

    fn secondary_cursor_byte_range(&self, cursor: &SecondaryCursor) -> CursorByteRange {
        let caret = self.mc_offset_for(cursor.row, cursor.col);
        if let (Some(ar), Some(ac)) = (cursor.selection_anchor_row, cursor.selection_anchor_col) {
            let anchor = self.mc_offset_for(ar, ac);
            if anchor != caret {
                return CursorByteRange::new(anchor.min(caret), anchor.max(caret));
            }
        }
        CursorByteRange::point(caret)
    }

    fn collect_all_cursor_ranges(&self) -> Vec<CursorByteRange> {
        let mut ranges = Vec::with_capacity(
            (1 + self.multi_cursor.secondary.len()).min(MAX_SECONDARY_CURSORS + 1),
        );
        ranges.push(self.primary_cursor_byte_range());
        for sec in self
            .multi_cursor
            .secondary
            .iter()
            .take(MAX_SECONDARY_CURSORS)
        {
            ranges.push(self.secondary_cursor_byte_range(sec));
        }
        ranges
    }

    /// Whether any secondary cursors are currently active.
    #[must_use]
    pub(crate) fn has_secondary_cursors(&self) -> bool {
        !self.multi_cursor.secondary.is_empty()
    }

    /// Active secondary cursors in canonical ascending `(row, col)` order.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn secondary_cursors(&self) -> &[SecondaryCursor] {
        &self.multi_cursor.secondary
    }

    /// Capture the current primary + secondary cursor set (`R935-MCUR-04`).
    #[must_use]
    pub(crate) fn cursor_set_snapshot(&self) -> CursorSetSnapshot {
        CursorSetSnapshot {
            primary_row: self.cursor_row,
            primary_col: self.cursor_col,
            primary_anchor_row: self.selection_anchor_row,
            primary_anchor_col: self.selection_anchor_col,
            secondary: self.multi_cursor.secondary.clone(),
        }
    }

    /// Restore a captured primary + secondary cursor set (`R935-MCUR-04`).
    pub(crate) fn restore_cursor_set_snapshot(&mut self, snapshot: &CursorSetSnapshot) {
        self.retire_occurrence();
        let (pr, pc) = self.mc_clamp_point(snapshot.primary_row, snapshot.primary_col);
        self.cursor_row = pr;
        self.cursor_col = pc;
        if let (Some(ar), Some(ac)) = (snapshot.primary_anchor_row, snapshot.primary_anchor_col) {
            let (car, cac) = self.mc_clamp_point(ar, ac);
            self.selection_anchor_row = Some(car);
            self.selection_anchor_col = Some(cac);
        } else {
            self.selection_anchor_row = None;
            self.selection_anchor_col = None;
        }
        self.multi_cursor.secondary.clear();
        for sec in &snapshot.secondary {
            let (sr, sc) = self.mc_clamp_point(sec.row, sec.col);
            let mut restored = SecondaryCursor::point(sr, sc);
            if let (Some(ar), Some(ac)) = (sec.selection_anchor_row, sec.selection_anchor_col) {
                let (car, cac) = self.mc_clamp_point(ar, ac);
                if (car, cac) != (sr, sc) {
                    restored.selection_anchor_row = Some(car);
                    restored.selection_anchor_col = Some(cac);
                }
            }
            if (restored.row, restored.col) != (self.cursor_row, self.cursor_col)
                || restored.selection_anchor_row.is_some()
            {
                self.multi_cursor.secondary.push(restored);
            }
        }
        self.multi_cursor.secondary.sort_unstable();
        self.multi_cursor.secondary.dedup();
    }

    /// Add a secondary cursor on the line below (`R935-MCUR-01`).
    pub(crate) fn add_cursor_below(&mut self) -> bool {
        let max_row = self
            .multi_cursor
            .secondary
            .iter()
            .map(|c| c.row)
            .max()
            .unwrap_or(self.cursor_row)
            .max(self.cursor_row);
        if max_row + 1 >= self.line_count() {
            return false;
        }
        self.add_secondary_cursor_at(max_row + 1, self.cursor_col)
    }

    /// Add a secondary cursor on the line above (`R935-MCUR-01`).
    pub(crate) fn add_cursor_above(&mut self) -> bool {
        let min_row = self
            .multi_cursor
            .secondary
            .iter()
            .map(|c| c.row)
            .min()
            .unwrap_or(self.cursor_row)
            .min(self.cursor_row);
        if min_row == 0 {
            return false;
        }
        self.add_secondary_cursor_at(min_row - 1, self.cursor_col)
    }

    /// Add a secondary cursor at `(row, col)`, snapping to UTF-8 character boundaries
    /// and deduplicating against primary and existing secondary cursors (`R935-MCUR-01`).
    pub(crate) fn add_secondary_cursor_at(&mut self, row: usize, col: usize) -> bool {
        self.retire_occurrence();
        if self.multi_cursor.secondary.len() >= MAX_SECONDARY_CURSORS {
            return false;
        }
        let (clamped_row, clamped_col) = self.mc_clamp_point(row, col);
        if (clamped_row, clamped_col) == (self.cursor_row, self.cursor_col)
            && self.selection_anchor_row.is_none()
        {
            return false;
        }
        let candidate = SecondaryCursor::point(clamped_row, clamped_col);
        if self.multi_cursor.secondary.contains(&candidate) {
            return false;
        }
        self.multi_cursor.secondary.push(candidate);
        self.multi_cursor.secondary.sort_unstable();
        true
    }

    /// Add a secondary cursor with a selection from `(anchor_row, anchor_col)` to `(row, col)`
    /// (`R935-MCUR-01`, `R935-MCUR-02`).
    pub(crate) fn add_secondary_selection(
        &mut self,
        anchor_row: usize,
        anchor_col: usize,
        row: usize,
        col: usize,
    ) -> bool {
        self.retire_occurrence();
        if self.multi_cursor.secondary.len() >= MAX_SECONDARY_CURSORS {
            return false;
        }
        let (car, cac) = self.mc_clamp_point(anchor_row, anchor_col);
        let (cr, cc) = self.mc_clamp_point(row, col);
        if (car, cac) == (cr, cc) {
            return self.add_secondary_cursor_at(cr, cc);
        }
        let candidate = SecondaryCursor::with_selection(cr, cc, car, cac);
        if self.multi_cursor.secondary.contains(&candidate) {
            return false;
        }
        self.multi_cursor.secondary.push(candidate);
        self.multi_cursor.secondary.sort_unstable();
        true
    }

    /// Remove the last secondary cursor while preserving the primary cursor (`R935-MCUR-01`).
    pub(crate) fn remove_last_secondary_cursor(&mut self) -> bool {
        self.retire_occurrence();
        self.multi_cursor.secondary.pop().is_some()
    }

    /// Clear all secondary cursors, collapsing back to the primary cursor (`R935-MCUR-01`).
    pub(crate) fn clear_secondary_cursors(&mut self) {
        self.retire_occurrence();
        self.multi_cursor.secondary.clear();
    }

    /// Whether horizontal movement keys (`left`, `right`, `home`, `end`) should move
    /// the entire multi-cursor set (`PV-MCMOVE-01..06`).
    pub(super) fn multi_cursor_horizontal_motion_active(&self) -> bool {
        self.has_secondary_cursors()
            && !self.multi_cursor.extending_selection
            && !self.modal_owns_input()
            && self.modal_editing.mode == super::modal_editing::Mode::Disabled
            && !self.emacs_preserves_selection()
    }

    fn step_horizontal_cursor(&self, row: usize, col: usize, key: &str) -> (usize, usize) {
        let (mut row, mut col) = self.mc_clamp_point(row, col);
        match key {
            "left" => {
                if col > 0 {
                    let line = self.mc_line_without_terminator(row);
                    col = prev_cluster_boundary(&line, col);
                } else if row > 0 {
                    row -= 1;
                    col = self.mc_line_without_terminator(row).len();
                }
            }
            "right" => {
                let line = self.mc_line_without_terminator(row);
                if col < line.len() {
                    col = next_cluster_boundary(&line, col);
                } else if row + 1 < self.line_count() {
                    row += 1;
                    col = 0;
                }
            }
            "home" => {
                col = 0;
            }
            "end" => {
                col = self.mc_line_without_terminator(row).len();
            }
            _ => {}
        }
        (row, col)
    }

    /// Move primary and secondary cursors horizontally (`left`, `right`, `home`, `end`),
    /// clear all selections, merge colliding positions, and preserve canonical order (`PV-MCMOVE-01..06`).
    pub(super) fn multi_cursor_move_horizontal(&mut self, key: &str) {
        if !self.multi_cursor_horizontal_motion_active() {
            return;
        }
        let (new_p_row, new_p_col) =
            self.step_horizontal_cursor(self.cursor_row, self.cursor_col, key);
        self.cursor_row = new_p_row;
        self.cursor_col = new_p_col;
        self.clear_selection();

        let mut moved =
            Vec::with_capacity(self.multi_cursor.secondary.len().min(MAX_SECONDARY_CURSORS));
        for sec in &self.multi_cursor.secondary {
            let (nr, nc) = self.step_horizontal_cursor(sec.row, sec.col, key);
            if (nr, nc) != (new_p_row, new_p_col) {
                moved.push(SecondaryCursor::point(nr, nc));
            }
        }
        moved.sort_unstable();
        moved.dedup();
        moved.truncate(MAX_SECONDARY_CURSORS);
        self.multi_cursor.secondary = moved;
        self.retire_occurrence();
    }

    /// Validate and commit a multi-cursor replacement from explicit byte ranges (`R935-MCUR-02`, `R935-MCUR-03`).
    #[allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)]
    pub(crate) fn try_apply_multi_cursor_ranges(
        &mut self,
        ranges: &[CursorByteRange],
        text: &str,
        tag: &str,
    ) -> Result<bool, MultiCursorError> {
        let normalized = validate_multi_cursor_ranges(self.editor_state.document.rope(), ranges)?;
        if self.readonly {
            self.notification = Some("Cannot edit: document is read-only".into());
            return Ok(false);
        }
        let Some(target) = self.source_target() else {
            return Ok(false);
        };
        self.retire_occurrence();
        let before_snapshot = self.cursor_set_snapshot();
        let primary_raw = self.primary_cursor_byte_range();
        let base_revision = self.editor_state.document.revision();
        let len_before = self.editor_state.document.rope().len_bytes();

        let (cmd, normalized_ranges) =
            build_multi_cursor_semantic_edit(target, base_revision, &normalized, text, tag)?;
        let AppCommand::SemanticEdit {
            transaction,
            anchors,
            ..
        } = cmd
        else {
            return Ok(false);
        };
        let tx_id = transaction.id.clone();

        if !self.commit_semantic_edit(transaction, anchors) {
            return Ok(false);
        }

        let len_after = self.editor_state.document.rope().len_bytes();
        let total_removed: usize = normalized_ranges
            .iter()
            .map(|r| r.end.saturating_sub(r.start))
            .sum();
        let total_inserted = (len_after + total_removed).saturating_sub(len_before);
        let inserted_per_op = total_inserted / normalized_ranges.len().max(1);

        // Compute each normalized range's post-commit caret offset and identify which one
        // corresponds to the primary cursor.
        let post_offsets = post_multi_cursor_offsets(&normalized_ranges, inserted_per_op);
        let mut primary_post_offset = post_offsets.first().copied().unwrap_or(0);
        let mut delta: isize = 0;
        for range in &normalized_ranges {
            let removed = range.end.saturating_sub(range.start);
            let start_shifted = (range.start as isize + delta).max(0) as usize;
            let caret_after = start_shifted + inserted_per_op;
            if range.start <= primary_raw.start && primary_raw.end <= range.end {
                primary_post_offset = caret_after;
                break;
            }
            delta += inserted_per_op as isize - removed as isize;
        }

        let (new_p_row, new_p_col) = self.mc_row_col_for_offset(primary_post_offset);
        self.cursor_row = new_p_row;
        self.cursor_col = new_p_col;
        self.selection_anchor_row = None;
        self.selection_anchor_col = None;
        self.goal_screen_col = None;

        self.multi_cursor.secondary.clear();
        for offset in post_offsets {
            if offset == primary_post_offset {
                continue;
            }
            let (r, c) = self.mc_row_col_for_offset(offset);
            if (r, c) != (self.cursor_row, self.cursor_col) {
                let sec = SecondaryCursor::point(r, c);
                if self.multi_cursor.secondary.len() < MAX_SECONDARY_CURSORS
                    && !self.multi_cursor.secondary.contains(&sec)
                {
                    self.multi_cursor.secondary.push(sec);
                }
            }
        }
        self.multi_cursor.secondary.sort_unstable();

        let after_snapshot = self.cursor_set_snapshot();
        if self.multi_cursor.history.len() >= MAX_MULTI_CURSOR_HISTORY {
            self.multi_cursor.history.remove(0);
        }
        self.multi_cursor.history.push(MultiCursorHistoryRecord {
            tx_id,
            before: before_snapshot,
            after: after_snapshot,
        });
        self.notification = None;
        Ok(true)
    }

    /// Preserve prompt/paste admission before the shared atomic edit path.
    pub(super) fn handle_multi_cursor_paste(&mut self, text: &str) {
        self.retire_stale_occurrence();
        if !self.has_secondary_cursors() {
            self.handle_paste(text);
            return;
        }
        if self.refuse_modal_paste_or_cut() {
            return;
        }
        if self.modal_owns_input() {
            self.notification =
                Some("Paste goes to the document: close the open prompt first".into());
            return;
        }
        if text.is_empty() {
            return;
        }
        if text.len() > self.paste_limit_bytes {
            self.notification = Some(format!(
                "Paste refused: {} bytes is over the {} byte paste limit (EDITXR_PASTE_LIMIT)",
                text.len(),
                self.paste_limit_bytes
            ));
            return;
        }
        self.user_scrolled = false;
        self.end_image_gesture_for_key("ctrl+v");
        let act = self.begin_caret_act("ctrl+v");
        self.multi_cursor_insert(text, "paste");
        self.end_caret_act("ctrl+v", act);
    }

    pub(super) fn multi_cursor_insert(&mut self, text: &str, tag: &str) -> bool {
        if !self.mc_coordinates_valid() {
            self.notification = Some("Invalid multi-cursor range".into());
            return false;
        }
        let ranges = self.collect_all_cursor_ranges();
        self.try_apply_multi_cursor_ranges(&ranges, text, tag)
            .unwrap_or(false)
    }

    fn backward_delete_range_for(&self, range: CursorByteRange) -> Option<CursorByteRange> {
        if !range.is_empty() {
            return Some(range);
        }
        let offset = range.start;
        if offset == 0 {
            return None;
        }
        let (row, col) = self.mc_row_col_for_offset(offset);
        let start = if col > 0 {
            let line = self.mc_line_without_terminator(row);
            let prev_col = prev_char_boundary(&line, col);
            offset.saturating_sub(col - prev_col)
        } else if row > 0 {
            let prev_line_start = self.editor_state.document.rope().byte_of_row(row - 1);
            let prev_line_len = self.mc_line_without_terminator(row - 1).len();
            prev_line_start + prev_line_len
        } else {
            0
        };
        (start < offset).then_some(CursorByteRange::new(start, offset))
    }

    fn forward_delete_range_for(&self, range: CursorByteRange) -> Option<CursorByteRange> {
        if !range.is_empty() {
            return Some(range);
        }
        let offset = range.start;
        let len_bytes = self.editor_state.document.rope().len_bytes();
        if offset >= len_bytes {
            return None;
        }
        let (row, col) = self.mc_row_col_for_offset(offset);
        let line = self.mc_line_without_terminator(row);
        let end = if col < line.len() {
            let next_col = next_char_boundary(&line, col);
            offset + (next_col - col)
        } else if row + 1 < self.line_count() {
            self.editor_state.document.rope().byte_of_row(row + 1)
        } else {
            offset
        };
        (offset < end).then_some(CursorByteRange::new(offset, end))
    }

    pub(super) fn multi_cursor_delete_backward(&mut self) -> bool {
        if !self.mc_coordinates_valid() {
            return false;
        }
        if self.readonly {
            self.notification = Some("Cannot edit: document is read-only".into());
            return false;
        }
        let raw_ranges = self.collect_all_cursor_ranges();
        let del_ranges: Vec<CursorByteRange> = raw_ranges
            .into_iter()
            .filter_map(|r| self.backward_delete_range_for(r))
            .collect();
        if del_ranges.is_empty() {
            return false;
        }
        self.try_apply_multi_cursor_ranges(&del_ranges, "", "del")
            .unwrap_or(false)
    }

    pub(super) fn multi_cursor_delete_forward(&mut self) -> bool {
        if !self.mc_coordinates_valid() {
            return false;
        }
        if self.readonly {
            self.notification = Some("Cannot edit: document is read-only".into());
            return false;
        }
        let raw_ranges = self.collect_all_cursor_ranges();
        let del_ranges: Vec<CursorByteRange> = raw_ranges
            .into_iter()
            .filter_map(|r| self.forward_delete_range_for(r))
            .collect();
        if del_ranges.is_empty() {
            return false;
        }
        self.try_apply_multi_cursor_ranges(&del_ranges, "", "delf")
            .unwrap_or(false)
    }

    pub(super) fn pending_history_tx_id(&self, intent: HistoryIntent) -> Option<TransactionId> {
        let history = self.editor_state.document.history();
        match intent {
            HistoryIntent::Undo => history
                .applied()
                .last()
                .map(|entry| entry.forward.id.clone()),
            HistoryIntent::Redo => history
                .redoable()
                .first()
                .map(|entry| entry.forward.id.clone()),
        }
    }

    pub(super) fn try_restore_multi_cursor_history(
        &mut self,
        intent: HistoryIntent,
        tx_id: Option<&TransactionId>,
    ) -> bool {
        let Some(tx_id) = tx_id else {
            return false;
        };
        let snapshot = self
            .multi_cursor
            .history
            .iter()
            .rev()
            .find(|record| &record.tx_id == tx_id)
            .map(|record| match intent {
                HistoryIntent::Undo => record.before.clone(),
                HistoryIntent::Redo => record.after.clone(),
            });
        let Some(snapshot) = snapshot else {
            return false;
        };
        self.restore_cursor_set_snapshot(&snapshot);
        self.multi_cursor.history_restored = true;
        true
    }

    fn secondary_caret_column(&self, row: usize, col: usize) -> usize {
        let rope = self.editor_state.document.rope();
        let line = rope.line_to_string(row).unwrap_or_default();
        let raw = line.trim_end_matches(&['\r', '\n'][..]);
        let Some(projection) = self
            .projection_ref()
            .filter(|_| !self.raw_view && !self.line_revealed(row))
        else {
            return column_of_byte(raw, col);
        };
        let glyphs = projection.project_line(row, raw, None);
        caret_screen_col(&glyphs, col)
    }

    fn visible_secondary_positions(&self, width: u16, text_height: usize) -> Vec<CellPosition> {
        if width == 0 || !self.has_secondary_cursors() {
            return Vec::new();
        }
        let mut positions =
            Vec::with_capacity(self.multi_cursor.secondary.len().min(MAX_SECONDARY_CURSORS));
        for sec in self
            .multi_cursor
            .secondary
            .iter()
            .take(MAX_SECONDARY_CURSORS)
        {
            if self.soft_wrap {
                if let Some(layout) = &self.reflow_layout_cache {
                    if let Some((vrow, vcol)) = layout.source_point_to_visual(sec.row, sec.col) {
                        if vrow >= self.scroll_offset && vrow < self.scroll_offset + text_height {
                            #[allow(clippy::cast_possible_truncation)]
                            let pos = CellPosition {
                                row: (vrow - self.scroll_offset) as u16,
                                col: (vcol as u16).min(width.saturating_sub(1)),
                            };
                            if !positions.contains(&pos) && positions.len() < MAX_SECONDARY_CURSORS
                            {
                                positions.push(pos);
                            }
                        }
                    }
                }
            } else if sec.row >= self.scroll_offset
                && self.screen_row_for_line(sec.row) < text_height
            {
                #[allow(clippy::cast_possible_truncation)]
                let screen_row = self.screen_row_for_line(sec.row) as u16;
                let caret_col = self.secondary_caret_column(sec.row, sec.col);
                #[allow(clippy::cast_possible_truncation)]
                let screen_col = (caret_col.saturating_sub(self.view_offsets.hscroll) as u16)
                    .min(width.saturating_sub(1));
                let pos = CellPosition {
                    row: screen_row,
                    col: screen_col,
                };
                if !positions.contains(&pos) && positions.len() < MAX_SECONDARY_CURSORS {
                    positions.push(pos);
                }
            }
        }
        positions
    }

    pub(super) fn paint_secondary_cursors(
        &self,
        frame: &mut Frame,
        width: u16,
        text_height: usize,
    ) {
        if !self.has_secondary_cursors() {
            return;
        }
        for pos in self.visible_secondary_positions(width, text_height) {
            if let Some(existing) = frame.cell(pos).cloned() {
                let mut highlighted = existing;
                highlighted.modifiers.reverse = true;
                let _ = frame.set_cell(pos, highlighted);
            }
        }
    }

    /// Visible `Frame` cell positions of active secondary cursors (`R935-MCUR-01`).
    #[cfg(test)]
    #[must_use]
    pub(crate) fn secondary_cursor_frame_positions(
        &self,
        width: u16,
        height: u16,
    ) -> Vec<CellPosition> {
        let text_height = (height as usize).saturating_sub(1).max(1);
        self.visible_secondary_positions(width, text_height)
    }
}
