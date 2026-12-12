//! Opt-in raw-source subset, not a Vim command interpreter (#663).
#[cfg(test)]
#[path = "modal_backward_find_tests.rs"]
mod modal_backward_find_tests;
#[cfg(test)]
#[path = "modal_bigword_tests.rs"]
mod modal_bigword_tests;
#[cfg(test)]
#[path = "modal_ctrl_bracket_tests.rs"]
mod modal_ctrl_bracket_tests;
#[cfg(test)]
#[path = "modal_enter_next_line_tests.rs"]
mod modal_enter_next_line_tests;
#[cfg(test)]
#[cfg(test)]
#[path = "modal_find_char_tests.rs"]
mod modal_find_char_tests;
#[cfg(test)]
#[path = "modal_grapheme_column_bar_tests.rs"]
mod modal_grapheme_column_bar_tests;
#[cfg(test)]
#[path = "modal_indent_line_tests.rs"]
mod modal_indent_line_tests;
#[cfg(test)]
#[path = "modal_last_nonblank_tests.rs"]
mod modal_last_nonblank_tests;
#[cfg(test)]
#[path = "modal_literal_join_tests.rs"]
mod modal_literal_join_tests;
#[cfg(test)]
#[path = "modal_lowercase_line_tests.rs"]
mod modal_lowercase_line_tests;
#[cfg(test)]
#[path = "modal_matching_bracket_tests.rs"]
mod modal_matching_bracket_tests;
#[cfg(test)]
#[path = "modal_next_nonblank_plus_tests.rs"]
mod modal_next_nonblank_plus_tests;
#[cfg(test)]
#[path = "modal_outdent_line_tests.rs"]
mod modal_outdent_line_tests;
#[cfg(test)]
#[path = "modal_previous_bigword_end_tests.rs"]
mod modal_previous_bigword_end_tests;
#[cfg(test)]
#[path = "modal_previous_nonblank_minus_tests.rs"]
mod modal_previous_nonblank_minus_tests;
#[cfg(test)]
#[path = "modal_previous_word_end_tests.rs"]
mod modal_previous_word_end_tests;
#[cfg(test)]
#[path = "modal_repeat_char_find_tests.rs"]
mod modal_repeat_char_find_tests;
#[cfg(test)]
#[path = "modal_replace_tests.rs"]
mod modal_replace_tests;
#[cfg(test)]
#[path = "modal_substitute_line_tests.rs"]
mod modal_substitute_line_tests;
#[cfg(test)]
#[path = "modal_substitute_tests.rs"]
mod modal_substitute_tests;
#[cfg(test)]
#[path = "modal_till_char_tests.rs"]
mod modal_till_char_tests;
#[cfg(test)]
#[path = "modal_toggle_case_tests.rs"]
mod modal_toggle_case_tests;
#[cfg(test)]
#[path = "modal_toggle_line_case_tests.rs"]
mod modal_toggle_line_case_tests;

#[cfg(test)]
#[path = "modal_uppercase_line_tests.rs"]
mod modal_uppercase_line_tests;

use super::{
    next_cluster_boundary, prev_cluster_boundary, text_columns, BufferRevision, EditorApp,
};
use editxr_core::history::HistoryIntent;
use editxr_core::state::DocumentKey;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Mode {
    #[default]
    Disabled,
    Normal,
    Insert,
    Visual,
}

/// Constant-size pending state: a bounded count (0 = none, else 1-99), the
/// digits seen so far, an optional d/c/g operator, a rejecting flag for a count
/// beyond two digits, and the context that started the sequence.
#[derive(Clone, Copy)]
pub(super) struct Pending {
    operator: Option<char>,
    count: u8,
    digits: u8,
    rejecting: bool,
    /// Set after a refused `g` sequence (`3g`, `dg`): the next key is part of
    /// the refused sequence and is consumed without replay (R935-MODAL4-05).
    refuse_next: bool,
    /// Set after the first `~` in the bare Normal-mode `g~~` sequence.
    toggle_line_case: bool,
    document: Option<DocumentKey>,
    revision: BufferRevision,
    position: usize,
    mode: Mode,
    anchor: Option<(usize, usize)>,
}

// Test-only facade delegates unchanged segmentation and observes yielded clusters.
// Repeated prefix scans therefore charge their actual repeated iterator work.
#[cfg(test)]
mod editxr_core {
    pub(super) use ::editxr_core::{history, state};

    pub(super) mod markdown_projection {
        pub(in crate::editor::modal_editing) fn display_clusters(
            text: &str,
        ) -> impl Iterator<Item = (usize, &str, u8)> {
            ::editxr_core::markdown_projection::display_clusters(text)
                .inspect(|_| super::super::record_motion_work(1))
        }
    }
}

#[cfg(test)]
thread_local! {
    static MOTION_WORK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn record_motion_work(steps: usize) {
    MOTION_WORK.with(|work| work.set(work.get().saturating_add(steps)));
}

#[cfg(test)]
pub(super) fn motion_work() -> usize {
    MOTION_WORK.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(super) fn reset_motion_work() {
    MOTION_WORK.with(|work| work.set(0));
}

const MAX_COUNT_DIGITS: u8 = 2;
const SNIFF_LIMIT: usize = 64 * 1024;
const PARAGRAPH_SCAN_LIMIT: usize = 65_536;
const BRACKET_SCAN_LIMIT: usize = 65_536;
const JOIN_LINE_LIMIT: usize = 64 * 1024;

/// Content length and exact terminator (`"\r\n"`, `"\n"` or empty) of a rope line.
fn split_terminator(line: &str) -> (usize, &'static str) {
    if line.ends_with("\r\n") {
        (line.len() - 2, "\r\n")
    } else if line.ends_with('\n') {
        (line.len() - 1, "\n")
    } else {
        (line.len(), "")
    }
}

/// R1052-663-PAR-01..03: a blank line has empty content or only spaces and tabs before its terminator.
fn is_blank_line(line: &str) -> bool {
    let content = split_terminator(line).0;
    line.as_bytes()[..content]
        .iter()
        .all(|b| matches!(*b, b' ' | b'\t'))
}

#[derive(Default)]
pub(super) struct ModalEditing {
    pub(super) mode: Mode,
    pub(super) pending: Option<Pending>,
    document: Option<DocumentKey>,
    /// Last completed f/F/t/T operand, session-only and reset with the mode/tab.
    last_char_find: Option<(char, char)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum WordClass {
    Whitespace,
    Word,
    Punctuation,
}

/// R935-MODAL3-01: one class per extended grapheme cluster.
pub(super) fn cluster_class(cluster: &str) -> WordClass {
    match cluster.chars().next() {
        _ if cluster.chars().all(char::is_whitespace) => WordClass::Whitespace,
        Some(c) if c.is_ascii_alphanumeric() || c == '_' || !c.is_ascii() => WordClass::Word,
        _ => WordClass::Punctuation,
    }
}

/// AUD-EDITING-01: the line segmented into clusters exactly once per motion
/// step, so each word motion is O(line length) and never re-scans from byte 0
/// for every cluster it steps over.
struct Clusters {
    starts: Vec<usize>,
    classes: Vec<WordClass>,
    len: usize,
}

impl Clusters {
    fn new(line: &str) -> Self {
        let mut starts = Vec::new();
        let mut classes = Vec::new();
        for (start, cluster, _) in editxr_core::markdown_projection::display_clusters(line) {
            starts.push(start);
            classes.push(cluster_class(cluster));
        }
        Self {
            starts,
            classes,
            len: line.len(),
        }
    }

    fn count(&self) -> usize {
        self.starts.len()
    }

    /// Index of the cluster that contains byte `at` (`at` < line length).
    fn containing(&self, at: usize) -> usize {
        self.starts
            .partition_point(|start| *start <= at)
            .saturating_sub(1)
    }

    fn byte(&self, index: usize) -> usize {
        self.starts.get(index).copied().unwrap_or(self.len)
    }
}

pub(super) fn word_next(line: &str, col: usize) -> usize {
    let clusters = Clusters::new(line);
    let col = col.min(line.len());
    if col >= line.len() {
        return line.len();
    }
    let n = clusters.count();
    let mut i = clusters.containing(col);
    let class = clusters.classes[i];
    if class != WordClass::Whitespace {
        while i < n && clusters.classes[i] == class {
            i += 1;
        }
    }
    while i < n && clusters.classes[i] == WordClass::Whitespace {
        i += 1;
    }
    clusters.byte(i)
}

pub(super) fn word_prev(line: &str, col: usize) -> usize {
    let clusters = Clusters::new(line);
    let col = col.min(line.len());
    let before = clusters.starts.partition_point(|start| *start < col);
    if before == 0 {
        return 0;
    }
    let mut i = before - 1;
    while i > 0 && clusters.classes[i] == WordClass::Whitespace {
        i -= 1;
    }
    let class = clusters.classes[i];
    if class == WordClass::Whitespace {
        return 0;
    }
    while i > 0 && clusters.classes[i - 1] == class {
        i -= 1;
    }
    clusters.byte(i)
}

/// Start of the last cluster of the next word run, or `line.len()`.
pub(super) fn word_end(line: &str, col: usize) -> usize {
    let clusters = Clusters::new(line);
    let col = col.min(line.len());
    if col >= line.len() {
        return line.len();
    }
    let n = clusters.count();
    let mut i = clusters.containing(col) + 1;
    while i < n && clusters.classes[i] == WordClass::Whitespace {
        i += 1;
    }
    if i >= n {
        return line.len();
    }
    let class = clusters.classes[i];
    while i + 1 < n && clusters.classes[i + 1] == class {
        i += 1;
    }
    clusters.byte(i)
}

/// R1184-663-MGE-01: start byte of the last grapheme of the nearest preceding
/// non-whitespace class run on `line` whose last-grapheme start is `< col`,
/// or `col` when no such run end exists.
pub(super) fn word_prev_end(line: &str, col: usize) -> usize {
    let clusters = Clusters::new(line);
    let col = col.min(line.len());
    let n = clusters.count();
    (0..n)
        .rev()
        .find(|&i| {
            clusters.starts[i] < col
                && clusters.classes[i] != WordClass::Whitespace
                && (i + 1 == n || clusters.classes[i + 1] != clusters.classes[i])
        })
        .map_or(col, |i| clusters.byte(i))
}

/// Start of the next whitespace-delimited run, or `line.len()`.
pub(super) fn bigword_next(line: &str, col: usize) -> usize {
    let clusters = Clusters::new(line);
    let col = col.min(line.len());
    if col >= line.len() {
        return line.len();
    }
    let n = clusters.count();
    let mut i = clusters.containing(col);
    if clusters.classes[i] != WordClass::Whitespace {
        while i < n && clusters.classes[i] != WordClass::Whitespace {
            i += 1;
        }
    }
    while i < n && clusters.classes[i] == WordClass::Whitespace {
        i += 1;
    }
    clusters.byte(i)
}

/// Start of the current run when inside it, otherwise the previous run; clamps at column 0.
pub(super) fn bigword_prev(line: &str, col: usize) -> usize {
    let clusters = Clusters::new(line);
    let col = col.min(line.len());
    let before = clusters.starts.partition_point(|start| *start < col);
    if before == 0 {
        return 0;
    }
    let mut i = before - 1;
    while i > 0 && clusters.classes[i] == WordClass::Whitespace {
        i -= 1;
    }
    if clusters.classes[i] == WordClass::Whitespace {
        return 0;
    }
    while i > 0 && clusters.classes[i - 1] != WordClass::Whitespace {
        i -= 1;
    }
    clusters.byte(i)
}

/// Start of the final grapheme in the current or next run, or `line.len()`.
pub(super) fn bigword_end(line: &str, col: usize) -> usize {
    let clusters = Clusters::new(line);
    let col = col.min(line.len());
    if col >= line.len() {
        return line.len();
    }
    let n = clusters.count();
    let mut i = clusters.containing(col);
    if clusters.classes[i] == WordClass::Whitespace {
        while i < n && clusters.classes[i] == WordClass::Whitespace {
            i += 1;
        }
        if i >= n {
            return line.len();
        }
    }
    while i + 1 < n && clusters.classes[i + 1] != WordClass::Whitespace {
        i += 1;
    }
    clusters.byte(i)
}

/// Start of the final grapheme of the nearest preceding whitespace-delimited run
/// whose final grapheme starts before `col`, or `col` when none exists.
pub(super) fn bigword_prev_end(line: &str, col: usize) -> usize {
    let clusters = Clusters::new(line);
    let col = col.min(line.len());
    let n = clusters.count();
    let before = clusters.starts.partition_point(|start| *start < col);
    (0..before)
        .rev()
        .find(|&i| {
            clusters.classes[i] != WordClass::Whitespace
                && (i + 1 == n || clusters.classes[i + 1] == WordClass::Whitespace)
        })
        .map_or(col, |i| clusters.byte(i))
}

/// R1189-663-MGC-01: start byte of the 1-based `ordinal`th whole grapheme on `line`,
/// clamped to the start of the final grapheme (or `0` when `line` is empty).
pub(super) fn grapheme_column_byte(line: &str, ordinal: u8) -> usize {
    editxr_core::markdown_projection::display_clusters(line)
        .take(usize::from(ordinal.clamp(1, 99)))
        .last()
        .map_or(0, |(start, _, _)| start)
}

impl ModalEditing {
    pub(super) fn label(&self) -> Option<String> {
        let base = match self.mode {
            Mode::Disabled => return None,
            Mode::Normal => "Normal",
            Mode::Insert => "Insert",
            Mode::Visual => "Visual",
        };
        Some(match self.pending {
            Some(p) if p.rejecting || p.refuse_next => format!("{base} ?"),
            Some(p) if p.count > 0 => format!("{base} {}", p.count),
            _ => base.to_string(),
        })
    }
}

impl EditorApp {
    /// Cancel the old tab's F and consume its stale operand once in the active
    /// driver. The refusal survives another tab switch without reviving a find
    /// when its original document/caret context happens to match again.
    pub(super) fn refuse_backward_find_after_tab_switch(&mut self, previous: &mut Self) {
        self.modal_editing.last_char_find = None;
        previous.modal_editing.last_char_find = None;
        if let Some(mut pending) = previous
            .modal_editing
            .pending
            .filter(|pending| pending.operator == Some('F'))
        {
            previous.modal_editing.pending = None;
            pending.refuse_next = true;
            self.modal_editing.pending = Some(pending);
        }
    }

    pub(super) fn sync_modal_subset(&mut self) {
        if self.modal_owns_input() {
            self.modal_editing.pending = None;
        }
        if self.modal_editing.mode != Mode::Disabled
            && (!self.raw_view || self.modal_editing.document != self.editor_state.document_key)
        {
            // R1075-663-MBF-03: retain only the old F operand long enough to refuse
            // it in the new context, rather than replaying it as ordinary typing.
            let cancelled_find = self
                .modal_editing
                .pending
                .filter(|pending| pending.operator == Some('F'));
            self.disable_modal_subset();
            self.modal_editing.pending = cancelled_find;
        }
    }

    pub(super) fn disable_modal_subset(&mut self) {
        let cancelled_find = if self.raw_view {
            None
        } else {
            self.modal_editing
                .pending
                .filter(|pending| pending.operator == Some('F'))
        };
        self.modal_editing = ModalEditing::default();
        self.modal_editing.pending = cancelled_find;
    }

    pub(super) fn toggle_modal_subset(&mut self) {
        if !self.raw_view || self.editor_state.conflict_modal.is_some() {
            return;
        }
        if self.modal_editing.mode == Mode::Disabled {
            self.modal_editing.document = self.editor_state.document_key;
            self.modal_editing.mode = Mode::Normal;
            self.modal_editing.pending = None;
            self.clear_selection();
        } else {
            self.disable_modal_subset();
        }
    }

    pub(super) fn cancel_modal_operator(&mut self) {
        self.modal_editing.pending = None;
        if self.modal_editing.mode == Mode::Visual {
            self.modal_editing.mode = Mode::Normal;
            self.clear_selection();
        }
    }

    pub(super) fn modal_visual_selection(&self) -> bool {
        self.modal_editing.mode == Mode::Visual
    }

    fn snap_modal_positions(&mut self) {
        fn snap(line: &str, col: usize) -> usize {
            let col = col.min(line.len());
            if col == line.len() {
                return col;
            }
            editxr_core::markdown_projection::display_clusters(line)
                .map(|(start, _, _)| start)
                .take_while(|start| *start <= col)
                .last()
                .unwrap_or(0)
        }
        self.cursor_row = self.cursor_row.min(self.line_count().saturating_sub(1));
        self.cursor_col = snap(&self.current_line_content(), self.cursor_col);
        if let (Some(row), Some(col)) = (self.selection_anchor_row, self.selection_anchor_col) {
            let row = row.min(self.line_count().saturating_sub(1));
            self.selection_anchor_row = Some(row);
            let line = self
                .editor_state
                .document
                .rope()
                .line_to_string(row)
                .unwrap_or_default();
            self.selection_anchor_col = Some(snap(line.trim_end_matches(&['\r', '\n'][..]), col));
        }
    }

    pub(super) fn modal_after_mouse(&mut self) {
        if self.modal_editing.mode != Mode::Disabled {
            self.modal_editing.pending = None;
            self.snap_modal_positions();
            self.modal_editing.mode = if self.selection_range().is_some() {
                Mode::Visual
            } else {
                Mode::Normal
            };
        }
    }

    pub(super) fn refuse_modal_paste_or_cut(&mut self) -> bool {
        self.sync_modal_subset();
        self.modal_editing.pending = None;
        if matches!(self.modal_editing.mode, Mode::Normal | Mode::Visual) {
            self.notification =
                Some("Paste/cut unavailable in Normal/Visual subset; use Insert".into());
            return true;
        }
        false
    }

    /// Match a delimiter using at most `BRACKET_SCAN_LIMIT` source bytes, without
    /// materializing the document or traversing unrelated lines.
    fn modal_match_bracket(&mut self) {
        let rope = self.editor_state.document.rope();
        let row = self.cursor_row;
        if row >= rope.len_lines() {
            return;
        }
        let start = rope.byte_of_row(row).saturating_add(self.cursor_col);
        let end = if row + 1 < rope.len_lines() {
            rope.byte_of_row(row + 1)
        } else {
            rope.len_bytes()
        };
        if start >= end || !rope.is_char_boundary(start) {
            return;
        }
        let mut work = 0usize;
        let mut found = None;
        let search_end = end.min(start.saturating_add(BRACKET_SCAN_LIMIT));
        if let Ok(chunks) = rope.byte_chunks(start..search_end) {
            let mut offset = start;
            'search: for chunk in chunks {
                for &byte in chunk {
                    work += 1;
                    #[cfg(test)]
                    record_motion_work(1);
                    if byte == b'\n' || byte == b'\r' {
                        break 'search;
                    }
                    if b"()[]{}".contains(&byte) {
                        found = Some((offset, byte));
                        break 'search;
                    }
                    offset += 1;
                }
            }
        }
        let Some((origin, bracket)) = found else {
            return;
        };
        let (open, close, forward) = match bracket {
            b'(' => (b'(', b')', true),
            b')' => (b'(', b')', false),
            b'[' => (b'[', b']', true),
            b']' => (b'[', b']', false),
            b'{' => (b'{', b'}', true),
            b'}' => (b'{', b'}', false),
            _ => return,
        };
        let remaining = BRACKET_SCAN_LIMIT.saturating_sub(work);
        let range = if forward {
            origin + 1
                ..rope
                    .len_bytes()
                    .min(origin.saturating_add(1).saturating_add(remaining))
        } else {
            origin.saturating_sub(remaining)..origin
        };
        let range_start = range.start;
        let mut depth = 1usize;
        let mut target = None;
        let iter: Box<dyn Iterator<Item = (usize, u8)> + '_> = if forward {
            let Ok(chunks) = rope.byte_chunks(range) else {
                return;
            };
            Box::new(
                chunks
                    .flat_map(|chunk| chunk.iter().copied())
                    .enumerate()
                    .map(move |(index, byte)| (range_start + index, byte)),
            )
        } else {
            Box::new(range.rev().filter_map(|offset| {
                rope.bytes_at(offset)
                    .ok()?
                    .first()
                    .map(|byte| (offset, *byte))
            }))
        };
        for (offset, byte) in iter {
            work += 1;
            #[cfg(test)]
            record_motion_work(1);
            if byte == if forward { open } else { close } {
                depth += 1;
            } else if byte == if forward { close } else { open } {
                depth -= 1;
                if depth == 0 {
                    target = Some(offset);
                    break;
                }
            }
        }
        let Some(target) = target else { return };
        let Some((row, col)) = Self::bracket_target_position(rope, target, work) else {
            return;
        };
        self.cursor_row = row;
        self.cursor_col = col;
        self.goal_screen_col = None;
        self.caret_focus = Some(row);
    }

    fn bracket_target_position(
        rope: &editxr_document::DocumentRope,
        target: usize,
        work: usize,
    ) -> Option<(usize, usize)> {
        let mut lo = 0usize;
        let mut hi = rope.len_lines();
        while lo + 1 < hi {
            let mid = lo + (hi - lo) / 2;
            if rope.byte_of_row(mid) <= target {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let row_start = rope.byte_of_row(lo);
        // An ASCII delimiter may be part of a preceding Unicode grapheme
        // (for example after a Prepend character). Refuse an interior target.
        if target > row_start
            && rope
                .bytes_at(target - 1)
                .ok()
                .and_then(|b| b.first())
                .is_some_and(|b| *b >= 128)
        {
            let prefix_len = target - row_start + 1;
            let validation_work = prefix_len.saturating_mul(2);
            if validation_work > BRACKET_SCAN_LIMIT.saturating_sub(work) {
                return None;
            }
            let prefix = rope.slice_to_string(row_start..target + 1).ok()?;
            #[cfg(test)]
            record_motion_work(validation_work);
            if !::editxr_core::markdown_projection::display_clusters(&prefix)
                .any(|(offset, _, _)| offset == target - row_start)
            {
                return None;
            }
        }
        Some((lo, target - row_start))
    }

    /// R1052-663-PAR-01..06: move by paragraph without per-row allocation, bounded by 65,536 rows.
    pub(super) fn modal_paragraph_motion(&mut self, forward: bool) -> bool {
        let total = self.line_count();
        let start_row = self.cursor_row.min(total.saturating_sub(1));
        let rope = self.editor_state.document.rope();
        let (target_row, target_col, hit_bound) = if forward {
            let bound_row = start_row.saturating_add(PARAGRAPH_SCAN_LIMIT);
            let mut row = 0usize;
            let mut in_paragraph = false;
            let mut target = None;
            let mut last_content_len = 0usize;
            rope.for_each_line(|line| {
                last_content_len = split_terminator(line).0;
                if target.is_none() && row >= start_row {
                    if row == start_row {
                        in_paragraph = !is_blank_line(line);
                    } else if row == bound_row {
                        target = Some((bound_row, 0, true));
                    } else if !is_blank_line(line) {
                        in_paragraph = true;
                    } else if in_paragraph {
                        target = Some((row, 0, false));
                    }
                }
                row += 1;
            });
            target.unwrap_or((total.saturating_sub(1), last_content_len, false))
        } else {
            let bound_row = start_row.saturating_sub(PARAGRAPH_SCAN_LIMIT);
            let mut row = 0usize;
            let mut last_blank = None;
            let mut blank_before_para = None;
            rope.for_each_line(|line| {
                if row >= bound_row && row <= start_row {
                    if is_blank_line(line) {
                        last_blank = Some(row);
                    } else {
                        blank_before_para = last_blank;
                    }
                }
                row += 1;
            });
            if let Some(r) = blank_before_para {
                (r, 0, false)
            } else if start_row >= PARAGRAPH_SCAN_LIMIT {
                (bound_row, 0, true)
            } else {
                (0, 0, false)
            }
        };
        self.cursor_row = target_row;
        self.cursor_col = target_col;
        if hit_bound {
            self.notification = Some("Paragraph motion stopped at the scan limit".into());
        }
        hit_bound
    }

    fn modal_motion(&mut self, key: &str) {
        if matches!(key, "{" | "}") {
            self.modal_paragraph_motion(key == "}");
            self.goal_screen_col = None;
            self.caret_focus = Some(self.cursor_row);
            return;
        }
        let line = self.current_line_content();
        let col = self.cursor_col.min(line.len());
        match key {
            "h" => self.cursor_col = prev_cluster_boundary(&line, col),
            "l" => self.cursor_col = next_cluster_boundary(&line, col).min(line.len()),
            "0" => self.cursor_col = 0,
            "^" => {
                self.cursor_col = editxr_core::markdown_projection::display_clusters(&line)
                    .find(|(_, cluster, _)| !matches!(*cluster, " " | "\t"))
                    .map_or(line.len(), |(start, _, _)| start);
            }
            "$" => self.cursor_col = line.len(),
            "g_" => {
                self.cursor_col = editxr_core::markdown_projection::display_clusters(&line)
                    .filter(|(_, cluster, _)| !matches!(*cluster, " " | "\t"))
                    .last()
                    .map_or(0, |(start, _, _)| start);
            }
            "w" => self.cursor_col = word_next(&line, col),
            "b" => self.cursor_col = word_prev(&line, col),
            "e" => self.cursor_col = word_end(&line, col),
            "W" => self.cursor_col = bigword_next(&line, col),
            "B" => self.cursor_col = bigword_prev(&line, col),
            "E" => self.cursor_col = bigword_end(&line, col),
            "G" | "gg" => {
                // R935-MODAL4-01: first or last logical row, column 0.
                self.cursor_row = if key == "gg" {
                    0
                } else {
                    self.line_count().saturating_sub(1)
                };
                self.cursor_col = 0;
            }
            "j" | "k" => {
                // Logical rows even when the display wraps; preserve the existing screen-column goal.
                let goal = *self
                    .goal_screen_col
                    .get_or_insert_with(|| text_columns(&line[..col]));
                self.cursor_row = if key == "j" {
                    self.cursor_row
                        .saturating_add(1)
                        .min(self.line_count().saturating_sub(1))
                } else {
                    self.cursor_row.saturating_sub(1)
                };
                let target = self.current_line_content();
                // AUD-EDITING-01: one segmentation pass, never a rescan per cluster.
                let mut pos = 0;
                let mut columns = 0;
                for (start, cluster, _) in
                    editxr_core::markdown_projection::display_clusters(&target)
                {
                    let width = text_columns(cluster);
                    if columns + width > goal {
                        break;
                    }
                    columns += width;
                    pos = start + cluster.len();
                }
                self.cursor_col = pos;
            }
            _ => unreachable!("finite motion caller"),
        }
        if !matches!(key, "j" | "k") {
            self.goal_screen_col = None;
        }
        self.caret_focus = Some(self.cursor_row);
    }

    /// R1186-663-MNL-01..04: move down `count` logical rows (clamped to the last row) and land on
    /// the first grapheme cluster other than ASCII space or tab, or content end on a blank row.
    fn modal_next_line_first_nonblank(&mut self, count: u8) {
        let final_row = self.line_count().saturating_sub(1);
        if self.cursor_row >= final_row {
            return;
        }
        self.cursor_row = self
            .cursor_row
            .saturating_add(usize::from(count.clamp(1, 99)))
            .min(final_row);
        let line = self.current_line_content();
        self.cursor_col = editxr_core::markdown_projection::display_clusters(&line)
            .find(|(_, cluster, _)| !matches!(*cluster, " " | "\t"))
            .map_or(line.len(), |(start, _, _)| start);
        self.goal_screen_col = None;
        self.caret_focus = Some(self.cursor_row);
    }

    /// R1187-663-MPL-01..04: move up `count` (1..=99) logical rows to the target
    /// row's first nonblank grapheme (`' '` / `'\t'` skipped), or content end on
    /// an all-blank row; no-op when already on row 0.
    fn modal_previous_line_first_nonblank(&mut self, count: u8) {
        if self.cursor_row == 0 {
            return;
        }
        self.cursor_row = self
            .cursor_row
            .saturating_sub(usize::from(count.clamp(1, 99)));
        let line = self.current_line_content();
        self.cursor_col = editxr_core::markdown_projection::display_clusters(&line)
            .find(|(_, cluster, _)| !matches!(*cluster, " " | "\t"))
            .map_or(line.len(), |(start, _, _)| start);
        self.goal_screen_col = None;
        self.caret_focus = Some(self.cursor_row);
    }

    /// At most 99 base steps; stops early once a step no longer moves or reaches the scan bound.
    fn modal_motion_counted(&mut self, key: &str, count: u8) {
        let mut step = 0;
        for _ in 0..count.clamp(1, 99) {
            let before = (self.cursor_row, self.cursor_col);
            if matches!(key, "{" | "}") {
                let hit_bound = self.modal_paragraph_motion(key == "}");
                self.goal_screen_col = None;
                self.caret_focus = Some(self.cursor_row);
                if hit_bound || (self.cursor_row, self.cursor_col) == before {
                    break;
                }
                continue;
            }
            if key == "E" && step > 0 {
                let line = self.current_line_content();
                let col = self.cursor_col.min(line.len());
                if bigword_end(&line, col) == col {
                    self.cursor_col = next_cluster_boundary(&line, col);
                }
            }
            self.modal_motion(key);
            step += 1;
            if (self.cursor_row, self.cursor_col) == before {
                break;
            }
        }
    }

    /// R1069-663-MFC / R1070-663-MTC / R1075-663-MBF:
    /// single-character find (`f`/`F`) or till (`t`/`T`) on the current line.
    fn modal_find_char(&mut self, operator: char, ch: char) {
        self.modal_editing.last_char_find = Some((operator, ch));
        self.modal_find_char_step(operator, ch, false);
    }

    fn modal_find_char_step(&mut self, operator: char, ch: char, repeating: bool) -> bool {
        let line = self.current_line_content();
        let col = self.cursor_col.min(line.len());
        let mut buf = [0u8; 4];
        let target = ch.encode_utf8(&mut buf);
        let found = match operator {
            'f' => editxr_core::markdown_projection::display_clusters(&line)
                .find(|(start, cluster, _)| *start > col && *cluster == target)
                .map(|(start, _, _)| start),
            't' => {
                let mut prev = None;
                let mut dest = None;
                for (start, cluster, _) in editxr_core::markdown_projection::display_clusters(&line)
                {
                    if start > col && cluster == target && (!repeating || prev != Some(col)) {
                        dest = prev;
                        break;
                    }
                    prev = Some(start);
                }
                dest
            }
            'F' => editxr_core::markdown_projection::display_clusters(&line)
                .take_while(|(start, _, _)| *start < col)
                .filter(|(_, cluster, _)| *cluster == target)
                .last()
                .map(|(start, _, _)| start),
            'T' => editxr_core::markdown_projection::display_clusters(&line)
                .take_while(|(start, _, _)| *start < col)
                .filter(|(start, cluster, _)| {
                    *cluster == target && (!repeating || *start + cluster.len() != col)
                })
                .last()
                .map(|(start, cluster, _)| start + cluster.len()),
            _ => None,
        };
        if let Some(start) = found {
            self.cursor_col = start;
            self.goal_screen_col = None;
            self.caret_focus = Some(self.cursor_row);
            true
        } else {
            false
        }
    }

    /// Repeats never replace the remembered direct motion, including after comma.
    fn modal_repeat_char_find(&mut self, reverse: bool, count: u8) {
        let Some((mut operator, ch)) = self.modal_editing.last_char_find else {
            return;
        };
        if reverse {
            operator = match operator {
                'f' => 'F',
                'F' => 'f',
                't' => 'T',
                'T' => 't',
                _ => unreachable!("only direct character finds are recorded"),
            };
        }
        for _ in 0..count.clamp(1, 99) {
            if !self.modal_find_char_step(operator, ch, true) {
                break;
            }
        }
    }

    fn modal_pending_context(
        &self,
    ) -> (
        Option<DocumentKey>,
        BufferRevision,
        usize,
        Mode,
        Option<(usize, usize)>,
    ) {
        (
            self.editor_state.document_key,
            self.editor_state.document.revision(),
            self.current_byte_offset(),
            self.modal_editing.mode,
            self.selection_anchor_row.zip(self.selection_anchor_col),
        )
    }

    /// True only when a nonempty range was committed.
    fn modal_delete(&mut self, start: usize, end: usize, change: bool) -> bool {
        self.modal_editing.mode = Mode::Normal;
        if start == end {
            self.clear_selection();
            return false;
        }
        if self.readonly {
            self.notification = Some("Cannot edit: document is read-only".into());
            return false;
        }
        let committed = self.commit_replace(start.min(end), start.max(end), "", "modal");
        if committed {
            self.clear_secondary_cursors();
        }
        if committed && change {
            self.modal_editing.mode = Mode::Insert;
        }
        committed
    }

    /// Terminator for `o` and `O`: the line's own, else the first one in the
    /// first 64 KiB of the document, else LF. Never a lone CR.
    pub(super) fn open_line_terminator(&self, row: usize) -> &'static str {
        let line = self
            .editor_state
            .document
            .rope()
            .line_to_string(row)
            .unwrap_or_default();
        match split_terminator(&line).1 {
            "" => {}
            own => return own,
        }
        let rope = self.editor_state.document.rope();
        let mut end = rope.len_bytes().min(SNIFF_LIMIT);
        while end > 0 && !rope.is_char_boundary(end) {
            end -= 1;
        }
        let head = rope.slice_to_string(0..end).unwrap_or_default();
        match head.find('\n') {
            Some(i) if i > 0 && head.as_bytes()[i - 1] == b'\r' => "\r\n",
            _ => "\n",
        }
    }

    /// `x` in Normal and `d` in Visual, shared with the Delete key.
    fn modal_delete_key(&mut self) {
        if self.modal_editing.mode == Mode::Visual {
            let (start, end) = self.selection_range().unwrap_or((0, 0));
            self.modal_delete(start, end, false);
            return;
        }
        let start = self.current_byte_offset();
        let line = self.current_line_content();
        let col = self.cursor_col.min(line.len());
        let end = start + next_cluster_boundary(&line, col).min(line.len()) - col;
        self.modal_delete(start, end, false);
    }

    /// R1066-663-MTC-01..04: toggle case across whole graphemes on the current line.
    fn modal_toggle_case(&mut self, count: u8) {
        if self.readonly {
            self.notification = Some("Cannot edit: document is read-only".into());
            return;
        }
        let start = self.current_byte_offset();
        let line = self.current_line_content();
        let col = self.cursor_col.min(line.len());
        let mut end = col;
        let mut toggled = String::new();
        for _ in 0..count {
            if end >= line.len() {
                break;
            }
            let next = next_cluster_boundary(&line, end).min(line.len());
            for ch in line[end..next].chars() {
                if ch.is_lowercase() {
                    toggled.extend(ch.to_uppercase());
                } else if ch.is_uppercase() {
                    toggled.extend(ch.to_lowercase());
                } else {
                    toggled.push(ch);
                }
            }
            end = next;
        }
        if end == col {
            return;
        }
        let original = &line[col..end];
        if toggled == original {
            self.cursor_col = end;
            self.goal_screen_col = None;
            self.caret_focus = Some(self.cursor_row);
            return;
        }
        if self.commit_replace(start, start + (end - col), &toggled, "modal-toggle-case") {
            self.clear_secondary_cursors();
        }
    }

    /// R1230-663-MTL-01..03: toggle ASCII case across the current line in one edit.
    fn modal_toggle_line_case(&mut self) {
        if self.readonly {
            self.notification = Some("Cannot edit: document is read-only".into());
            return;
        }
        let row = self.cursor_row.min(self.line_count().saturating_sub(1));
        let col = self.cursor_col;
        let line = self.current_line_content();
        let toggled: String = line
            .chars()
            .map(|ch| {
                if ch.is_ascii_lowercase() {
                    ch.to_ascii_uppercase()
                } else if ch.is_ascii_uppercase() {
                    ch.to_ascii_lowercase()
                } else {
                    ch
                }
            })
            .collect();
        if toggled == line {
            return;
        }
        let start = self.editor_state.document.rope().byte_of_row(row);
        if self.commit_replace(
            start,
            start + line.len(),
            &toggled,
            "modal-toggle-line-case",
        ) {
            self.clear_secondary_cursors();
            self.cursor_row = row;
            self.cursor_col = col;
            self.goal_screen_col = None;
            self.caret_focus = Some(row);
        }
    }

    /// R1068-663-MRC-01: `r` replaces one whole grapheme and keeps the caret on it.
    fn modal_replace_character(&mut self, key: &str) {
        let mut chars = key.chars();
        let Some(character) = chars.next() else {
            return;
        };
        if chars.next().is_some() || character.is_control() || text_columns(key) == 0 {
            self.notification = Some("Unsupported modal subset sequence".into());
            return;
        }
        if self.readonly {
            self.notification = Some("Cannot edit: document is read-only".into());
            return;
        }
        let line = self.current_line_content();
        let col = self.cursor_col.min(line.len());
        if col >= line.len() {
            return;
        }
        let end = next_cluster_boundary(&line, col).min(line.len());
        if end == col {
            return;
        }
        let row = self.cursor_row;
        let start = self.current_byte_offset();
        if self.commit_replace(start, start + end - col, key, "modal-replace") {
            self.clear_secondary_cursors();
            self.cursor_row = row;
            self.cursor_col = col;
            self.goal_screen_col = None;
            self.caret_focus = Some(row);
        }
    }

    /// R1065-663-MBKX-01..04: `X` and `{count}X` in Normal mode delete up to `count`
    /// grapheme clusters immediately before the caret on the current line content.
    fn modal_delete_prev_clusters(&mut self, count: u8) {
        let end = self.current_byte_offset();
        let line = self.current_line_content();
        let col = self.cursor_col.min(line.len());
        let mut prev = col;
        for _ in 0..count {
            prev = prev_cluster_boundary(&line, prev);
        }
        self.modal_delete(end - (col - prev), end, false);
    }

    /// R1059-663-MDEL-01..04: `D` in Normal mode deletes from the caret to the end of the line content.
    fn modal_delete_to_eol(&mut self) {
        let start = self.current_byte_offset();
        let content = self.modal_line_content_len();
        let col = self.cursor_col.min(content);
        self.modal_delete(start, start + (content - col), false);
    }

    /// R1253-663-MOD1-01/02: byte length of the line content, so only the real LF or CRLF
    /// terminator is excluded. A CR that is not part of the final CRLF is content.
    fn modal_line_content_len(&self) -> usize {
        let row = self.cursor_row.min(self.line_count().saturating_sub(1));
        let line = self
            .editor_state
            .document
            .rope()
            .line_to_string(row)
            .unwrap_or_default();
        split_terminator(&line).0
    }

    /// R1061-663-MCHG: `C` and `c$` preserve terminators and admit empty-range Insert only when writable.
    fn modal_change_to_eol(&mut self) {
        if self.readonly {
            self.notification = Some("Cannot edit: document is read-only".into());
            return;
        }
        let start = self.current_byte_offset();
        let content = self.modal_line_content_len();
        let col = self.cursor_col.min(content);
        let end = start + (content - col);
        self.modal_delete(start, end, true);
        if start == end {
            self.modal_editing.mode = Mode::Insert;
        }
    }

    /// R935-MODAL4-02: `dd` as exactly one range under the terminator contract.
    fn modal_delete_line(&mut self) {
        let row = self.cursor_row.min(self.line_count().saturating_sub(1));
        let rope = self.editor_state.document.rope();
        let start = rope.byte_of_row(row);
        let line = rope.line_to_string(row).unwrap_or_default();
        let (content, terminator) = split_terminator(&line);
        if terminator.is_empty() && content == 0 && row > 0 {
            // AUD-EDITING-02: the empty phantom last row has nothing to delete.
            self.modal_editing.mode = Mode::Normal;
            self.clear_selection();
            return;
        }
        let (range, new_row) = if !terminator.is_empty() {
            ((start, start + line.len()), row)
        } else if row > 0 {
            // Final line without a terminator: remove the previous terminator instead.
            let previous = rope.line_to_string(row - 1).unwrap_or_default();
            (
                (start - split_terminator(&previous).1.len(), start + content),
                row - 1,
            )
        } else {
            ((start, start + content), 0)
        };
        if self.modal_delete(range.0, range.1, false) {
            self.cursor_row = new_row;
            self.cursor_col = 0;
            self.goal_screen_col = None;
            self.caret_focus = Some(new_row);
        }
    }

    /// R935-MODAL4-03: `cc` deletes content only, never the terminator.
    fn modal_change_line(&mut self) {
        let row = self.cursor_row.min(self.line_count().saturating_sub(1));
        let rope = self.editor_state.document.rope();
        let start = rope.byte_of_row(row);
        let line = rope.line_to_string(row).unwrap_or_default();
        let content = split_terminator(&line).0;
        self.modal_delete(start, start + content, true);
    }

    /// R935-MODAL4-04: `o` / `O` as one insertion; Insert only after success.
    fn modal_open_line(&mut self, below: bool) {
        let row = self.cursor_row.min(self.line_count().saturating_sub(1));
        let terminator = self.open_line_terminator(row);
        let rope = self.editor_state.document.rope();
        let start = rope.byte_of_row(row);
        let at = if below {
            let line = rope.line_to_string(row).unwrap_or_default();
            start + split_terminator(&line).0
        } else {
            start
        };
        self.modal_editing.mode = Mode::Normal;
        if self.readonly {
            self.notification = Some("Cannot edit: document is read-only".into());
            return;
        }
        if self.commit_replace(at, at, terminator, "modal") {
            self.clear_secondary_cursors();
            if !below {
                self.cursor_row = row;
                self.cursor_col = 0;
            }
            self.goal_screen_col = None;
            self.caret_focus = Some(self.cursor_row);
            self.modal_editing.mode = Mode::Insert;
        }
    }

    /// R1053-663-JOIN-01..06: join the next row onto the caret row as one semantic edit.
    fn modal_join_line(&mut self) {
        let row = self.cursor_row.min(self.line_count().saturating_sub(1));
        let rope = self.editor_state.document.rope();
        let line = rope.line_to_string(row).unwrap_or_default();
        let (caret_content, terminator) = split_terminator(&line);
        let next_line = rope.line_to_string(row + 1).unwrap_or_default();
        if terminator.is_empty() || next_line.is_empty() {
            self.notification = Some("Nothing to join: last line".into());
            return;
        }
        let next_content = split_terminator(&next_line).0;
        let next_leading_blanks = next_line.as_bytes()[..next_content]
            .iter()
            .take_while(|b| matches!(**b, b' ' | b'\t'))
            .count();
        let next_tail_len = next_content - next_leading_blanks;
        let insert_space = !line.as_bytes()[..caret_content]
            .last()
            .is_none_or(|b| matches!(*b, b' ' | b'\t'))
            && next_tail_len > 0;
        let sep = if insert_space { " " } else { "" };
        if caret_content
            .saturating_add(sep.len())
            .saturating_add(next_tail_len)
            > JOIN_LINE_LIMIT
        {
            self.notification = Some("Join refused: line exceeds 64 KiB".into());
            return;
        }
        if self.readonly {
            self.notification = Some("Cannot edit: document is read-only".into());
            return;
        }
        let row_start = rope.byte_of_row(row);
        let replace_start = row_start + caret_content;
        let replace_end = row_start + line.len() + next_leading_blanks;
        if self.commit_replace(replace_start, replace_end, sep, "modal-join") {
            self.clear_secondary_cursors();
            self.cursor_row = row;
            self.cursor_col = caret_content;
            self.goal_screen_col = None;
            self.caret_focus = Some(row);
        }
    }

    /// R1188-663-MGJ-01..04: literally join the next logical line by removing only the current
    /// line terminator (`\n` or `\r\n`), without inserting spaces or trimming leading whitespace.
    fn modal_literal_join_line(&mut self) {
        let row = self.cursor_row.min(self.line_count().saturating_sub(1));
        let rope = self.editor_state.document.rope();
        let line = rope.line_to_string(row).unwrap_or_default();
        let (caret_content, terminator) = split_terminator(&line);
        if terminator.is_empty() {
            self.notification = Some("Nothing to join: last line".into());
            return;
        }
        let next_line = rope.line_to_string(row + 1).unwrap_or_default();
        let next_content = split_terminator(&next_line).0;
        if caret_content.saturating_add(next_content) > JOIN_LINE_LIMIT {
            self.notification = Some("Join refused: line exceeds 64 KiB".into());
            return;
        }
        if self.readonly {
            self.notification = Some("Cannot edit: document is read-only".into());
            return;
        }
        let row_start = rope.byte_of_row(row);
        let replace_start = row_start + caret_content;
        let replace_end = row_start + line.len();
        if self.commit_replace(replace_start, replace_end, "", "modal-join") {
            self.clear_secondary_cursors();
            self.cursor_row = row;
            self.cursor_col = caret_content;
            self.goal_screen_col = None;
            self.caret_focus = Some(row);
        }
    }

    /// R1228-663-MIL: indent the current logical line as one history operation.
    fn modal_indent_line(&mut self) {
        if self.readonly {
            self.notification = Some("Cannot edit: document is read-only".into());
            return;
        }
        let row = self.cursor_row;
        let col = self.cursor_col;
        let start = self.editor_state.document.rope().byte_of_row(row);
        if self.commit_replace(start, start, "    ", "modal-indent") {
            self.clear_secondary_cursors();
            self.cursor_row = row;
            self.cursor_col = col + 4;
            self.goal_screen_col = None;
            self.caret_focus = Some(row);
        }
    }

    fn modal_lowercase_line(&mut self) {
        if self.readonly {
            self.notification = Some("Cannot edit: document is read-only".into());
            return;
        }
        let row = self.cursor_row;
        let col = self.cursor_col;
        let rope = self.editor_state.document.rope();
        let Some(line) = rope.line_to_string(row) else {
            return;
        };
        let content = &line[..split_terminator(&line).0];
        let lower = content.to_ascii_lowercase();
        if lower == content {
            return;
        }
        let start = rope.byte_of_row(row);
        if self.commit_replace(start, start + content.len(), &lower, "modal-lowercase") {
            self.clear_secondary_cursors();
            self.cursor_row = row;
            self.cursor_col = col;
            self.goal_screen_col = None;
            self.caret_focus = Some(row);
        }
    }

    /// MOL-01..03: outdent at most four ASCII spaces in one semantic edit.
    fn modal_outdent_line(&mut self) {
        let row = self.cursor_row;
        let col = self.cursor_col;
        let line = self.current_line_content();
        let spaces = line
            .as_bytes()
            .iter()
            .take(4)
            .take_while(|b| **b == b' ')
            .count();
        if spaces == 0 {
            return;
        }
        if self.readonly {
            self.notification = Some("Cannot edit: document is read-only".into());
            return;
        }
        let start = self.editor_state.document.rope().byte_of_row(row);
        if self.commit_replace(start, start + spaces, "", "modal-outdent") {
            self.clear_secondary_cursors();
            self.cursor_row = row;
            self.cursor_col = col.saturating_sub(spaces);
            self.goal_screen_col = None;
            self.caret_focus = Some(row);
        }
    }

    /// Bare `gUU` uppercases ASCII on the current line without moving the caret.
    fn modal_uppercase_line(&mut self) {
        if self.readonly {
            self.notification = Some("Cannot edit: document is read-only".into());
            return;
        }
        let row = self.cursor_row;
        let col = self.cursor_col;
        let line = self.current_line_content();
        let mut upper = line.clone();
        upper.make_ascii_uppercase();
        if upper == line {
            return;
        }
        let start = self.editor_state.document.rope().byte_of_row(row);
        if self.commit_replace(start, start + line.len(), &upper, "modal-uppercase-line") {
            self.clear_secondary_cursors();
            self.cursor_row = row;
            self.cursor_col = col;
            self.goal_screen_col = None;
            self.caret_focus = Some(row);
        }
    }

    fn set_pending_operator(&mut self, operator: char) {
        let (document, revision, position, mode, anchor) = self.modal_pending_context();
        self.modal_editing.pending = Some(Pending {
            operator: Some(operator),
            count: 0,
            digits: 0,
            rejecting: false,
            refuse_next: false,
            toggle_line_case: false,
            document,
            revision,
            position,
            mode,
            anchor,
        });
    }

    fn modal_pending_g(&mut self, mut pending: Pending, key: &str, mode: Mode) {
        if pending.count == 0 && key == "u" {
            pending.operator = Some('U');
            pending.refuse_next = mode != Mode::Normal;
            self.modal_editing.pending = Some(pending);
        } else if pending.count == 0 && mode == Mode::Normal && key == "~" {
            pending.toggle_line_case = true;
            self.modal_editing.pending = Some(pending);
        } else if pending.count == 0 && matches!(key, "g" | "_") {
            self.modal_motion(if key == "g" { "gg" } else { "g_" });
        } else if pending.count == 0 && mode == Mode::Normal && key == "E" {
            let line = self.current_line_content();
            let col = self.cursor_col.min(line.len());
            self.cursor_col = bigword_prev_end(&line, col);
            self.goal_screen_col = None;
            self.caret_focus = Some(self.cursor_row);
        } else if pending.count == 0 && mode == Mode::Normal && key == "J" {
            self.modal_literal_join_line();
        } else if pending.count == 0 && mode == Mode::Normal && key == "e" {
            let line = self.current_line_content();
            let col = self.cursor_col.min(line.len());
            self.cursor_col = word_prev_end(&line, col);
            self.goal_screen_col = None;
            self.caret_focus = Some(self.cursor_row);
        } else {
            self.notification = Some("Unsupported modal subset sequence".into());
        }
    }

    // Keep gU uppercase distinct from the existing gu lowercase prefix.
    fn modal_pending_uppercase(&mut self, mut pending: Pending, key: &str, mode: Mode) -> bool {
        if pending.operator == Some('A') {
            if pending.count == 0 && mode == Mode::Normal && key == "U" {
                self.modal_uppercase_line();
            } else {
                self.notification = Some("Unsupported modal subset sequence".into());
            }
            return true;
        }
        if pending.operator == Some('g') && pending.count == 0 && mode == Mode::Normal && key == "U"
        {
            pending.operator = Some('A');
            self.modal_editing.pending = Some(pending);
            return true;
        }
        false
    }

    fn modal_pending_operator(
        &mut self,
        mut pending: Pending,
        operator: char,
        key: &str,
        mode: Mode,
    ) {
        if operator == 'U' {
            if mode == Mode::Normal && key == "u" {
                self.modal_lowercase_line();
            } else {
                self.notification = Some("Unsupported modal subset sequence".into());
            }
            return;
        }
        if operator == '>' {
            if pending.count == 0 && mode == Mode::Normal && key == ">" {
                self.modal_indent_line();
            } else {
                self.notification = Some("Unsupported modal subset sequence".into());
            }
            return;
        }
        if operator == '<' {
            if pending.count == 0 && mode == Mode::Normal && key == "<" {
                self.modal_outdent_line();
            } else {
                self.notification = Some("Unsupported modal subset sequence".into());
            }
            return;
        }
        if operator == 'r' {
            if pending.count > 0 || mode != Mode::Normal {
                self.notification = Some("Unsupported modal subset sequence".into());
            } else {
                self.modal_replace_character(key);
            }
            return;
        }
        if matches!(operator, 'f' | 'F' | 't' | 'T') {
            if pending.count > 0 || mode != Mode::Normal {
                self.notification = Some("Unsupported modal subset sequence".into());
            } else if let Some(ch) = super::text_input::printable(key) {
                self.modal_find_char(operator, ch);
            } else {
                self.notification = Some("Unsupported modal subset sequence".into());
            }
            return;
        }
        if key == "<" && matches!(operator, 'd' | 'c' | 'g') {
            pending.refuse_next = true;
            self.modal_editing.pending = Some(pending);
            self.notification = Some("Unsupported modal subset sequence".into());
            return;
        }
        if operator == 'g' {
            self.modal_pending_g(pending, key, mode);
            return;
        }
        let count = pending.count.max(1);
        if key.len() == 1 && key.starts_with(operator) {
            if pending.count > 0 {
                self.notification = Some("Unsupported modal subset sequence".into());
            } else if operator == 'd' {
                self.modal_delete_line();
            } else {
                self.modal_change_line();
            }
        } else if key == "g" {
            // `dgg` is refused whole: the second g belongs to the sequence.
            pending.refuse_next = true;
            self.modal_editing.pending = Some(pending);
            self.notification = Some("Unsupported modal subset sequence".into());
        } else if matches!(key, "h" | "l" | "w" | "b" | "e" | "W" | "B" | "E") {
            // R935-MODAL3-02: one range from the original caret to the counted target.
            self.modal_motion_counted(key, count);
            let mut end = self.current_byte_offset();
            if matches!(key, "e" | "E") && end == pending.position {
                return;
            }
            if matches!(key, "e" | "E") {
                let line = self.current_line_content();
                let col = self.cursor_col.min(line.len());
                end += next_cluster_boundary(&line, col).min(line.len()) - col;
            }
            self.modal_delete(pending.position, end, operator == 'c');
        } else if key == "0" && pending.count == 0 && mode == Mode::Normal {
            let line_start = pending.position.saturating_sub(self.cursor_col);
            self.modal_delete(line_start, pending.position, operator == 'c');
            if operator == 'c' && line_start == pending.position {
                if self.readonly {
                    self.notification = Some("Cannot edit: document is read-only".into());
                } else {
                    self.modal_editing.mode = Mode::Insert;
                }
            }
        } else if key == "$" && pending.count == 0 && mode == Mode::Normal {
            // R1253-663-MOD1-01..04: `d$` and `c$` act exactly like bare `D` and `C`.
            if operator == 'c' {
                self.modal_change_to_eol();
            } else {
                self.modal_delete_to_eol();
            }
        } else {
            self.notification = Some("Unsupported modal subset sequence".into());
        }
    }

    fn modal_pending_toggle_line_case(&mut self, pending: &Pending, key: &str, mode: Mode) {
        if pending.operator == Some('g') && pending.count == 0 && mode == Mode::Normal && key == "~"
        {
            self.modal_toggle_line_case();
        } else {
            self.notification = Some("Unsupported modal subset sequence".into());
        }
    }

    /// Resolves a pending count and/or operator against the next key.
    fn modal_pending_key(&mut self, mut pending: Pending, key: &str) {
        let (document, revision, position, mode, anchor) = self.modal_pending_context();
        if (pending.document, pending.revision, pending.position) != (document, revision, position)
            || (pending.mode, pending.anchor) != (mode, anchor)
        {
            self.notification = Some("Modal operator cancelled: document/caret changed".into());
            return;
        }
        if pending.refuse_next {
            if key == "u" && matches!(pending.operator, None | Some('d' | 'c')) {
                pending.operator = Some('U');
                self.modal_editing.pending = Some(pending);
            }
            self.notification = Some("Unsupported modal subset sequence".into());
            return;
        }
        if pending.toggle_line_case {
            self.modal_pending_toggle_line_case(&pending, key, mode);
            return;
        }
        let digit = key.len() == 1 && key.as_bytes()[0].is_ascii_digit();
        if pending.rejecting {
            if digit {
                self.modal_editing.pending = Some(pending);
            } else {
                self.notification = Some("Invalid modal count: use 1-99".into());
            }
            return;
        }
        if pending.operator.is_none() && digit {
            if pending.digits >= MAX_COUNT_DIGITS {
                pending.rejecting = true;
            } else {
                pending.count = pending.count * 10 + (key.as_bytes()[0] - b'0');
                pending.digits += 1;
            }
            self.modal_editing.pending = Some(pending);
            return;
        }
        if self.modal_pending_uppercase(pending, key, mode) {
            return;
        }
        if let Some(operator) = pending.operator {
            self.modal_pending_operator(pending, operator, key, mode);
            return;
        }
        let count = pending.count.max(1);
        match key {
            ";" | "," if mode == Mode::Normal => self.modal_repeat_char_find(key == ",", count),
            "h" | "j" | "k" | "l" | "w" | "b" | "e" | "{" | "}" => {
                self.modal_motion_counted(key, count);
            }
            "+" => self.modal_next_line_first_nonblank(count),
            "-" => self.modal_previous_line_first_nonblank(count),
            "G" => {
                // R1052-672-G-01..04: 1-based logical row N at column 0, clamped to the last row.
                self.modal_motion("G");
                self.cursor_row = usize::from(count).saturating_sub(1).min(self.cursor_row);
                self.caret_focus = Some(self.cursor_row);
            }
            "x" if mode == Mode::Normal => {
                let start = self.current_byte_offset();
                let line = self.current_line_content();
                let col = self.cursor_col.min(line.len());
                let mut end = col;
                for _ in 0..count {
                    end = next_cluster_boundary(&line, end).min(line.len());
                }
                self.modal_delete(start, start + end - col, false);
            }
            "X" if mode == Mode::Normal => self.modal_delete_prev_clusters(count),
            "~" if mode == Mode::Normal => self.modal_toggle_case(count),
            "|" if mode == Mode::Normal => {
                let line = self.current_line_content();
                self.cursor_col = grapheme_column_byte(&line, count);
                self.goal_screen_col = None;
                self.caret_focus = Some(self.cursor_row);
            }
            "<" if mode == Mode::Normal => {
                // Refuse counted `<<` as one sequence without replaying its suffix.
                pending.operator = Some('<');
                pending.refuse_next = true;
                self.modal_editing.pending = Some(pending);
                self.notification = Some("Unsupported modal subset sequence".into());
            }
            "g" => {
                // `3gg` is refused whole: consume the second g too.
                pending.refuse_next = true;
                self.modal_editing.pending = Some(pending);
            }
            "d" | "c" if mode == Mode::Normal => {
                pending.operator = Some(if key == "d" { 'd' } else { 'c' });
                self.modal_editing.pending = Some(pending);
            }
            "J" if mode == Mode::Normal => {
                self.notification = Some("J takes no count in this slice".into());
            }
            "r" if mode == Mode::Normal => {
                self.notification = Some("Unsupported modal subset sequence".into());
            }
            _ => self.notification = Some("Unsupported modal subset sequence".into()),
        }
    }

    /// AUD-EDITING-03: `Some(false)` hands navigation keys to the ordinary
    /// caret handler, `Some(true)` consumes Delete as `x` or `d`.
    fn modal_passthrough_key(&mut self, key: &str) -> Option<bool> {
        let visual = self.modal_editing.mode == Mode::Visual;
        let navigation = matches!(
            key,
            "up" | "down" | "left" | "right" | "home" | "end" | "page-up" | "page-down"
        ) || (visual
            && matches!(
                key,
                "shift+up" | "shift+down" | "shift+left" | "shift+right"
            ));
        if navigation {
            self.modal_editing.pending = None;
            return Some(false);
        }
        if key == "delete" {
            // Delete acts like `x` in Normal and like `d` in Visual.
            self.modal_editing.pending = None;
            self.snap_modal_positions();
            self.modal_delete_key();
            return Some(true);
        }
        None
    }

    /// Called only after existing prompt/history handlers. True means consumed.
    #[allow(clippy::too_many_lines)]
    pub(super) fn handle_modal_subset_key(&mut self, key: &str) -> bool {
        self.sync_modal_subset();
        if self.modal_editing.mode == Mode::Disabled {
            if self
                .modal_editing
                .pending
                .is_some_and(|pending| pending.operator == Some('F'))
            {
                if let Some(pending) = self.modal_editing.pending.take() {
                    self.modal_pending_key(pending, key);
                }
                return true;
            }
            return false;
        }
        if matches!(key, "esc" | "ctrl+[") {
            self.cancel_modal_operator();
            self.modal_editing.mode = Mode::Normal;
            self.clear_selection();
            self.clear_secondary_cursors();
            return true;
        }
        if matches!(key, "ctrl+s" | "ctrl+q" | "ctrl+p") {
            self.modal_editing.pending = None;
            return false;
        }
        if key == "ctrl+c"
            && self.modal_editing.pending.is_some_and(|pending| {
                matches!(pending.operator, Some('r' | 'f' | 'F' | 't' | 'T'))
            })
        {
            self.modal_editing.pending = None;
            return false;
        }
        if key == "ctrl+r"
            && self
                .modal_editing
                .pending
                .is_some_and(|p| matches!(p.operator, Some('r' | 'f' | 'F' | 't' | 'T')))
        {
            return false;
        }
        if self
            .modal_editing
            .pending
            .is_some_and(|pending| pending.operator == Some('r'))
        {
            if let Some(pending) = self.modal_editing.pending.take() {
                self.modal_pending_key(pending, key);
            }
            return true;
        }
        if self
            .modal_editing
            .pending
            .is_some_and(|p| p.operator == Some('F'))
            || (self.modal_editing.mode == Mode::Normal
                && self
                    .modal_editing
                    .pending
                    .is_some_and(|p| matches!(p.operator, Some('f' | 't' | 'T'))))
        {
            self.snap_modal_positions();
            if let Some(pending) = self.modal_editing.pending.take() {
                self.modal_pending_key(pending, key);
            }
            return true;
        }
        if key.starts_with("ctrl+") || key == "f1" || key.starts_with("alt+") {
            self.modal_editing.pending = None;
            return matches!(key, "ctrl+x" | "ctrl+v") && self.refuse_modal_paste_or_cut();
        }
        if self.modal_editing.mode == Mode::Insert {
            return false;
        }
        if let Some(consumed) = self.modal_passthrough_key(key) {
            return consumed;
        }
        if key == "%" && self.modal_editing.pending.is_none() {
            self.modal_match_bracket();
            return true;
        }
        self.snap_modal_positions();
        if let Some(pending) = self.modal_editing.pending.take() {
            self.modal_pending_key(pending, key);
            return true;
        }
        match key {
            k if k.len() == 1 && matches!(k.as_bytes()[0], b'1'..=b'9') => {
                let (document, revision, position, mode, anchor) = self.modal_pending_context();
                self.modal_editing.pending = Some(Pending {
                    operator: None,
                    count: key.as_bytes()[0] - b'0',
                    digits: 1,
                    rejecting: false,
                    refuse_next: false,
                    toggle_line_case: false,
                    document,
                    revision,
                    position,
                    mode,
                    anchor,
                });
            }
            "h" | "j" | "k" | "l" | "w" | "b" | "e" | "W" | "B" | "E" | "{" | "}" | "0" | "^"
            | "$" | "G" => {
                self.modal_motion(key);
            }
            "enter" if self.modal_editing.mode == Mode::Normal => {
                self.modal_next_line_first_nonblank(1);
            }
            "+" => self.modal_next_line_first_nonblank(1),
            "-" => {
                self.modal_previous_line_first_nonblank(1);
            }
            "o" | "O" if self.modal_editing.mode == Mode::Normal => {
                self.modal_open_line(key == "o");
            }
            "a" | "i" | "A" | "I" if self.modal_editing.mode == Mode::Normal => {
                // R1051-MODAL-A / R1058-663-MILE: append/insert at grapheme or line edges.
                match key {
                    "a" => self.modal_motion("l"),
                    "A" => self.modal_motion("$"),
                    "I" => self.modal_motion("^"),
                    _ => {}
                }
                self.modal_editing.mode = Mode::Insert;
            }
            "v" if self.modal_editing.mode == Mode::Normal => {
                self.selection_anchor_row = Some(self.cursor_row);
                self.selection_anchor_col = Some(self.cursor_col);
                self.modal_editing.mode = Mode::Visual;
            }
            "o" if self.modal_editing.mode == Mode::Visual => {
                if let Some((anchor_row, anchor_col)) =
                    self.selection_anchor_row.zip(self.selection_anchor_col)
                {
                    self.selection_anchor_row = Some(self.cursor_row);
                    self.selection_anchor_col = Some(self.cursor_col);
                    self.cursor_row = anchor_row;
                    self.cursor_col = anchor_col;
                } else {
                    self.notification = Some("Unsupported modal subset key".into());
                }
            }
            "d" | "c" if self.modal_editing.mode == Mode::Visual => {
                let (start, end) = self.selection_range().unwrap_or((0, 0));
                self.modal_delete(start, end, key == "c");
            }
            ";" | "," if self.modal_editing.mode == Mode::Normal => {
                self.modal_repeat_char_find(key == ",", 1);
            }
            "f" | "F" | "r" | "t" | "T" if self.modal_editing.mode == Mode::Normal => {
                if let Some(op) = key.chars().next() {
                    self.set_pending_operator(op);
                }
            }
            ">" if self.modal_editing.mode == Mode::Normal => {
                self.set_pending_operator('>');
            }
            "<" if self.modal_editing.mode == Mode::Normal => {
                self.set_pending_operator('<');
            }
            "g" | "d" | "c" => {
                if let Some(op) = key.chars().next() {
                    self.set_pending_operator(op);
                }
            }
            "x" if self.modal_editing.mode == Mode::Visual => self.modal_delete_key(),
            "x" if self.modal_editing.mode == Mode::Normal => self.modal_delete_key(),
            "X" if self.modal_editing.mode == Mode::Normal => self.modal_delete_prev_clusters(1),
            "~" if self.modal_editing.mode == Mode::Normal => self.modal_toggle_case(1),
            "~" if self.modal_editing.mode == Mode::Visual => {
                const MAX_VISUAL_TOGGLE_BYTES: usize = 64 * 1024;
                if self.readonly {
                    self.notification = Some("Cannot edit: document is read-only".into());
                } else if let Some((start, end)) = self.selection_range() {
                    if end - start > MAX_VISUAL_TOGGLE_BYTES {
                        self.notification =
                            Some("Case toggle refused: selection exceeds 64 KiB".into());
                    } else {
                        let selected = match self
                            .editor_state
                            .document
                            .rope()
                            .slice_to_string(start..end)
                        {
                            Ok(selected) => selected,
                            Err(error) => {
                                self.notification = Some(format!(
                                    "Cannot toggle case: invalid selection ({error})"
                                ));
                                return true;
                            }
                        };
                        let mut toggled = String::with_capacity(selected.len());
                        for (_, cluster, _) in
                            editxr_core::markdown_projection::display_clusters(&selected)
                        {
                            for ch in cluster.chars() {
                                if ch.is_lowercase() {
                                    toggled.extend(ch.to_uppercase());
                                } else if ch.is_uppercase() {
                                    toggled.extend(ch.to_lowercase());
                                } else {
                                    toggled.push(ch);
                                }
                            }
                        }
                        let finished = if toggled == selected {
                            self.clear_selection();
                            true
                        } else if self.commit_replace(
                            start,
                            end,
                            &toggled,
                            "modal-visual-toggle-case",
                        ) {
                            self.clear_secondary_cursors();
                            true
                        } else {
                            false
                        };
                        if finished {
                            let (row, col) = self.row_col_for_offset(start);
                            self.cursor_row = row;
                            self.cursor_col = col;
                            self.goal_screen_col = None;
                            self.caret_focus = Some(row);
                            self.modal_editing.mode = Mode::Normal;
                        }
                    }
                } else {
                    self.notification = Some("Unsupported modal subset key".into());
                }
            }
            "|" if self.modal_editing.mode == Mode::Normal => {
                let line = self.current_line_content();
                self.cursor_col = grapheme_column_byte(&line, 1);
                self.goal_screen_col = None;
                self.caret_focus = Some(self.cursor_row);
            }
            "D" if self.modal_editing.mode == Mode::Normal => self.modal_delete_to_eol(),
            "C" if self.modal_editing.mode == Mode::Normal => self.modal_change_to_eol(),
            "s" if self.modal_editing.mode == Mode::Normal => {
                // R1066-663-MSUB: substitute one whole grapheme, preserving the line terminator.
                if self.readonly {
                    self.notification = Some("Cannot edit: document is read-only".into());
                } else {
                    let start = self.current_byte_offset();
                    let line = self.current_line_content();
                    let col = self.cursor_col.min(line.len());
                    let end = start + next_cluster_boundary(&line, col).min(line.len()) - col;
                    self.modal_delete(start, end, true);
                    if start == end {
                        self.modal_editing.mode = Mode::Insert;
                    }
                }
            }
            // R1066-663-MSL: `S` is `cc`, one key; modal_change_line keeps the terminator.
            "S" if self.modal_editing.mode == Mode::Normal => self.modal_change_line(),
            "J" if self.modal_editing.mode == Mode::Normal => self.modal_join_line(),
            "u" if self.modal_editing.mode == Mode::Normal => {
                self.clear_selection();
                self.apply_history(HistoryIntent::Undo);
            }
            _ => self.notification = Some("Unsupported modal subset key".into()),
        }
        true
    }
}
