//! Terminal Resize and Viewport Reflow (F-031).
//!
//! Enforces:
//! - F-031-UBI-01: Canonical source, revision, capability, and single-writer invariants are untouched by resize.
//! - F-031-UBI-02: User-visible layout consistent with current buffer revision and workspace identity.
//! - F-031-EVT-01: Recalculate viewport and dependent layout upon terminal resize.
//! - F-031-STA-01: Degradation of UI chrome before sacrificing editable content when width is narrow.
//! - F-031-UNW-01: Coalesce resize storms to preserve input responsiveness.

use std::collections::VecDeque;

use editxr_document::{BufferRevision, DocumentRope};
use unicode_segmentation::UnicodeSegmentation;

use crate::fragment::{
    admit_capacity, allocation_bytes, FragmentContext, FragmentError, FragmentInput,
    FragmentRequest, FragmentSource, ProjectionFragment,
};

/// Display-column clipping for an already bounded row, without splitting an EGC.
fn fragment_columns(
    text: &str,
    columns: &std::ops::Range<usize>,
) -> Result<std::ops::Range<usize>, FragmentError> {
    let mut column = 0usize;
    let mut start = text.len();
    let mut end = text.len();
    let mut found_start = false;
    for (byte, cluster) in text.grapheme_indices(true) {
        let next = column.saturating_add(grapheme_column_width(cluster));
        if (column < columns.start && columns.start < next)
            || (column < columns.end && columns.end < next)
        {
            return Err(FragmentError::InvalidWindow);
        }
        if column == columns.start && !found_start {
            start = byte;
            found_start = true;
        }
        if column == columns.end {
            end = byte;
            break;
        }
        column = next;
    }
    Ok(start..end)
}

struct FragmentReflow<'a> {
    request: &'a FragmentRequest,
    items: Vec<WrappedVisualLine>,
    visual_row: usize,
    source_line: usize,
    source_byte: usize,
    width: usize,
}

impl FragmentReflow<'_> {
    fn emit(&mut self, text: &str, column: usize, unwrapped: bool) -> Result<(), FragmentError> {
        if self.request.rows.contains(&self.visual_row) {
            let clip = fragment_columns(text, &self.request.columns)?;
            self.items.push(WrappedVisualLine {
                source_line_idx: self.source_line,
                source_col_start: column + clip.start,
                source_byte_start: self.source_byte + column + clip.start,
                source_byte_end: self.source_byte + column + clip.end,
                text: text[clip].to_owned(),
                unwrapped,
            });
        }
        self.visual_row += 1;
        Ok(())
    }

    fn push_line(&mut self, raw: &str, unwrapped: bool) -> Result<(), FragmentError> {
        let text = raw
            .strip_suffix('\n')
            .map_or(raw, |line| line.strip_suffix('\r').unwrap_or(line));
        if text.is_empty() || unwrapped {
            self.emit(text, 0, unwrapped)?;
        } else {
            // Only this admitted input line is segmented, never a document index.
            let graphemes: Vec<&str> = text.graphemes(true).collect();
            let mut at = 0;
            let mut byte = 0;
            while at < graphemes.len() && self.visual_row < self.request.rows.end {
                let mut end = at;
                let mut columns = 0;
                while end < graphemes.len() {
                    let width = grapheme_column_width(graphemes[end]);
                    if columns + width > self.width && end > at {
                        break;
                    }
                    columns += width;
                    end += 1;
                }
                if end < graphemes.len() {
                    if let Some(space) = graphemes[at..end].iter().rposition(|&g| g == " ") {
                        if space > 0 {
                            end = at + space + 1;
                        }
                    }
                }
                let bytes: usize = graphemes[at..end].iter().map(|g| g.len()).sum();
                self.emit(&text[byte..byte + bytes], byte, false)?;
                byte += bytes;
                at = end;
            }
        }
        self.source_byte += raw.len();
        self.source_line += 1;
        Ok(())
    }
}

/// Returns the terminal display column width of a Unicode character.
///
/// Returns 2 for CJK ideographs, Hangul, fullwidth forms, and wide emojis/symbols;
/// 0 for combining marks; 1 for all other characters.
#[must_use]
pub fn char_column_width(c: char) -> usize {
    if c == '\0' {
        return 0;
    }
    // CJK ideographs, Hangul, Fullwidth forms
    if matches!(
        c,
        '\u{1100}'..='\u{115F}'
            | '\u{2329}'
            | '\u{232A}'
            | '\u{2E80}'..='\u{303E}'
            | '\u{3040}'..='\u{A4CF}'
            | '\u{AC00}'..='\u{D7A3}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FE10}'..='\u{FE19}'
            | '\u{FE30}'..='\u{FE6F}'
            | '\u{FF01}'..='\u{FF60}'
            | '\u{FFE0}'..='\u{FFE6}'
            | '\u{20000}'..='\u{2FFFD}'
            | '\u{30000}'..='\u{3FFFD}'
    ) {
        return 2;
    }
    // Emojis and miscellaneous wide symbols
    if matches!(
        c,
        '\u{1F1E6}'..='\u{1F1FF}'
            | '\u{1F300}'..='\u{1F5FF}'
            | '\u{1F600}'..='\u{1F64F}'
            | '\u{1F680}'..='\u{1F6FF}'
            | '\u{1F700}'..='\u{1F77F}'
            | '\u{1F780}'..='\u{1F7FF}'
            | '\u{1F800}'..='\u{1F8FF}'
            | '\u{1F900}'..='\u{1F9FF}'
            | '\u{1FA00}'..='\u{1FA6F}'
            | '\u{1FA70}'..='\u{1FAFF}'
            | '\u{2600}'..='\u{26FF}'
            | '\u{2700}'..='\u{27BF}'
    ) {
        return 2;
    }
    // Combining characters take 0 visual width
    if matches!(
        c,
        '\u{0300}'..='\u{036F}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE20}'..='\u{FE2F}'
    ) {
        return 0;
    }
    1
}

/// Returns the visual column width of an extended grapheme cluster.
#[must_use]
pub fn grapheme_column_width(g: &str) -> usize {
    if g.is_empty() {
        return 0;
    }
    // Emoji-presentation selector, combining enclosing keycap, or a pair of
    // regional indicators (a flag) make a two-column cluster.
    let regional_indicators = g
        .chars()
        .filter(|c| ('\u{1F1E6}'..='\u{1F1FF}').contains(c))
        .count();
    let is_lone_selector = g.chars().count() == 1;
    if (!is_lone_selector && g.contains(['\u{FE0F}', '\u{20E3}'])) || regional_indicators >= 2 {
        return 2;
    }
    let mut width = 0;
    for c in g.chars() {
        let cw = char_column_width(c);
        if cw > width {
            width = cw;
        }
    }
    width.max(1)
}

/// UI chrome degradation levels (F-031-STA-01).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UiChromeLevel {
    /// Full chrome: line number gutter, status bar, borders, side padding (columns >= 80).
    #[default]
    Full,
    /// Compact chrome: reduced gutter, collapsed borders (40 <= columns < 80).
    Compact,
    /// Minimal chrome: chrome completely stripped to devote 100% of width to editable text (columns < 40).
    Minimal,
}

/// Chrome policy calculating available editable width and degradation level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChromePolicy {
    /// Minimum width below which chrome is compact.
    pub compact_threshold: u16,
    /// Minimum width below which chrome is stripped completely.
    pub minimal_threshold: u16,
    /// Minimum editable content columns guaranteed.
    pub min_editable_cols: u16,
    /// Whether the line number gutter should be shown if width permits.
    pub show_gutter: bool,
}

impl Default for ChromePolicy {
    fn default() -> Self {
        Self {
            compact_threshold: 80,
            minimal_threshold: 40,
            min_editable_cols: 10,
            show_gutter: true,
        }
    }
}

impl ChromePolicy {
    /// Evaluates the chrome level for a given terminal width.
    #[must_use]
    pub fn level_for_width(&self, width: u16) -> UiChromeLevel {
        if width >= self.compact_threshold {
            UiChromeLevel::Full
        } else if width >= self.minimal_threshold {
            UiChromeLevel::Compact
        } else {
            UiChromeLevel::Minimal
        }
    }

    /// Computes gutter width in columns for the given terminal width and document line count.
    #[must_use]
    pub fn gutter_width(&self, terminal_width: u16, line_count: usize) -> u16 {
        if !self.show_gutter {
            return 0;
        }
        match self.level_for_width(terminal_width) {
            UiChromeLevel::Full => {
                let digits = u16::try_from(line_count.max(1).to_string().len()).unwrap_or(8);
                // Line numbers + separator space
                digits.saturating_add(2).max(4)
            }
            UiChromeLevel::Compact => 2,
            UiChromeLevel::Minimal => 0,
        }
    }

    /// Computes effective editable content width (columns) after deducting chrome.
    #[must_use]
    pub fn content_width(&self, terminal_width: u16, line_count: usize) -> u16 {
        let gutter = self.gutter_width(terminal_width, line_count);
        let border_padding = match self.level_for_width(terminal_width) {
            UiChromeLevel::Full => 2,
            UiChromeLevel::Compact | UiChromeLevel::Minimal => 0,
        };
        let available = terminal_width.saturating_sub(gutter + border_padding);
        available.max(self.min_editable_cols.min(terminal_width))
    }
}

/// A wrapped visual line in reflowed layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrappedVisualLine {
    /// Original line index in the source rope.
    pub source_line_idx: usize,
    /// Byte offset within the source line where this visual line starts.
    pub source_col_start: usize,
    /// Byte offset range in source document corresponding to this visual line [start, end).
    pub source_byte_start: usize,
    /// End byte offset in source document.
    pub source_byte_end: usize,
    /// Visual text content.
    pub text: String,
    /// A table row occupies one visual row and uses horizontal panning.
    pub unwrapped: bool,
}

/// Reflow layout state for a viewport (F-031-EVT-01).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflowLayout {
    /// Terminal width in cells.
    pub terminal_width: u16,
    /// Terminal height in cells.
    pub terminal_height: u16,
    /// Active chrome level.
    pub chrome_level: UiChromeLevel,
    /// Gutter width in columns.
    pub gutter_width: u16,
    /// Content width available for text reflow.
    pub content_width: u16,
    /// Content height available for text viewport.
    pub content_height: u16,
    /// Buffer revision reflected in this layout.
    pub revision: BufferRevision,
    /// Reflowed visual lines.
    pub visual_lines: Vec<WrappedVisualLine>,
    /// Vertical scroll offset (top visual line index visible in viewport).
    pub scroll_row: usize,
    /// Horizontal scroll offset (for wide tables / un-wrapped blocks).
    pub scroll_col: usize,
}

impl ReflowLayout {
    /// Projects only a bounded context window and returns requested visual rows.
    ///
    /// Rows are relative to the supplied checkpoint, while every source
    /// coordinate remains absolute. Reflow starts at the anchored source line;
    /// it does not infer the visual-row count of an unrequested prefix.
    /// Unwrapped source lines are a sorted, bounded list of absolute row ids.
    /// This entry point never calls the whole-document compute functions.
    ///
    /// # Errors
    /// Returns a typed context, range, input or output-capacity outcome.
    pub fn compute_fragment<S: FragmentSource + ?Sized>(
        source: &S,
        request: &FragmentRequest,
        context: Option<&FragmentContext>,
        terminal_width: u16,
        policy: &ChromePolicy,
        unwrapped_lines: &[usize],
    ) -> Result<ProjectionFragment<WrappedVisualLine>, FragmentError> {
        let input = FragmentInput::read(source, request, context)?;
        let max_rows = request.rows.len().min(input.text().len().saturating_add(1));
        if unwrapped_lines.len() > input.text().len().saturating_add(1)
            || unwrapped_lines.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(FragmentError::InvalidWindow);
        }
        let output_bound = std::mem::size_of::<ProjectionFragment<WrappedVisualLine>>()
            .saturating_add(allocation_bytes(
                max_rows,
                std::mem::size_of::<WrappedVisualLine>(),
            ))
            .saturating_add(allocation_bytes(input.text().len(), 1))
            .saturating_add(max_rows.saturating_mul(64));
        let peak = admit_capacity(
            request,
            input.text().len(),
            output_bound,
            allocation_bytes(
                if input.text().is_empty() {
                    0
                } else {
                    input.text().len().saturating_mul(2).max(4)
                },
                std::mem::size_of::<&str>(),
            ),
        )?;
        let mut items = Vec::new();
        items
            .try_reserve_exact(max_rows)
            .map_err(|_| FragmentError::Allocation)?;
        let mut build = FragmentReflow {
            request,
            items,
            visual_row: 0,
            source_line: input.first_source_line,
            source_byte: request.source.start,
            width: usize::from(policy.content_width(terminal_width, source.len_lines())).max(1),
        };
        let mut visited_rows = 0;
        if !request.rows.is_empty() && !request.columns.is_empty() {
            for raw in input.text().split_inclusive('\n') {
                if build.visual_row >= request.rows.end {
                    break;
                }
                let unwrapped = unwrapped_lines.binary_search(&build.source_line).is_ok();
                build.push_line(raw, unwrapped)?;
                visited_rows += 1;
            }
            if input.at_document_end
                && (input.text().is_empty() || input.text().ends_with('\n'))
                && build.visual_row < request.rows.end
            {
                build.push_line("", false)?;
                visited_rows += 1;
            }
        }
        let mut work = input.work;
        work.visited_rows = visited_rows;
        work.peak_capacity_bound = peak;
        work.retained_bytes = std::mem::size_of::<ProjectionFragment<WrappedVisualLine>>()
            + allocation_bytes(
                build.items.capacity(),
                std::mem::size_of::<WrappedVisualLine>(),
            )
            + build
                .items
                .iter()
                .map(|row| allocation_bytes(row.text.capacity(), 1))
                .sum::<usize>();
        debug_assert!(work.retained_bytes <= output_bound);
        Ok(ProjectionFragment {
            items: build.items,
            work,
        })
    }

    /// Recomputes reflow layout from document rope, geometry, and policy.
    #[must_use]
    pub fn compute(
        rope: &DocumentRope,
        revision: BufferRevision,
        terminal_width: u16,
        terminal_height: u16,
        policy: &ChromePolicy,
    ) -> Self {
        Self::compute_with_unwrapped_lines(
            rope,
            revision,
            terminal_width,
            terminal_height,
            policy,
            &[],
        )
    }

    /// Computes a layout while keeping selected source lines on one visual row.
    #[must_use]
    pub fn compute_with_unwrapped_lines(
        rope: &DocumentRope,
        revision: BufferRevision,
        terminal_width: u16,
        terminal_height: u16,
        policy: &ChromePolicy,
        unwrapped_lines: &[bool],
    ) -> Self {
        let line_count = rope.len_lines();
        let chrome_level = policy.level_for_width(terminal_width);
        let gutter_width = policy.gutter_width(terminal_width, line_count);
        let content_width = policy.content_width(terminal_width, line_count);
        let status_height = match chrome_level {
            UiChromeLevel::Full | UiChromeLevel::Compact => 1,
            UiChromeLevel::Minimal => 0,
        };
        let content_height = terminal_height.saturating_sub(status_height).max(1);

        let mut visual_lines = Vec::new();
        let mut line_byte_start = 0;

        for line_idx in 0..line_count {
            let Some(full_line_str) = rope.line_to_string(line_idx) else {
                break;
            };
            let line_len_bytes = full_line_str.len();
            let mut line_str = full_line_str.clone();

            // Strip trailing newline from visual rendering
            if line_str.ends_with('\n') {
                line_str.pop();
                if line_str.ends_with('\r') {
                    line_str.pop();
                }
            }

            if line_str.is_empty() {
                visual_lines.push(WrappedVisualLine {
                    source_line_idx: line_idx,
                    source_col_start: 0,
                    source_byte_start: line_byte_start,
                    source_byte_end: line_byte_start,
                    text: String::new(),
                    unwrapped: false,
                });
            } else if unwrapped_lines.get(line_idx).copied().unwrap_or(false) {
                visual_lines.push(WrappedVisualLine {
                    source_line_idx: line_idx,
                    source_col_start: 0,
                    source_byte_start: line_byte_start,
                    source_byte_end: line_byte_start + line_str.len(),
                    text: line_str,
                    unwrapped: true,
                });
            } else {
                // Wrap text at content_width
                let wrap_limit = (content_width as usize).max(1);
                let graphemes: Vec<&str> = line_str.graphemes(true).collect();
                let mut g_idx = 0;
                let mut current_offset = line_byte_start;

                while g_idx < graphemes.len() {
                    let mut chunk_g_end = g_idx;
                    let mut chunk_width = 0;
                    while chunk_g_end < graphemes.len() {
                        let gw = grapheme_column_width(graphemes[chunk_g_end]);
                        if chunk_width + gw > wrap_limit && chunk_g_end > g_idx {
                            break;
                        }
                        chunk_width += gw;
                        chunk_g_end += 1;
                    }

                    // Word wrap on whitespace if possible
                    if chunk_g_end < graphemes.len() {
                        if let Some(space_pos) = graphemes[g_idx..chunk_g_end]
                            .iter()
                            .rposition(|&g| g == " ")
                        {
                            if space_pos > 0 {
                                chunk_g_end = g_idx + space_pos + 1;
                            }
                        }
                    }

                    let chunk_text: String = graphemes[g_idx..chunk_g_end].concat();
                    let chunk_byte_len = chunk_text.len();
                    visual_lines.push(WrappedVisualLine {
                        source_line_idx: line_idx,
                        source_col_start: current_offset.saturating_sub(line_byte_start),
                        source_byte_start: current_offset,
                        source_byte_end: current_offset + chunk_byte_len,
                        text: chunk_text,
                        unwrapped: false,
                    });
                    current_offset += chunk_byte_len;
                    g_idx = chunk_g_end;
                }
            }
            line_byte_start += line_len_bytes;
        }

        Self {
            terminal_width,
            terminal_height,
            chrome_level,
            gutter_width,
            content_width,
            content_height,
            revision,
            visual_lines,
            scroll_row: 0,
            scroll_col: 0,
        }
    }

    /// Maps a source byte offset to a visual (row, col) coordinate in this reflow layout.
    #[must_use]
    pub fn source_to_visual(&self, offset: usize) -> Option<(usize, usize)> {
        for (row_idx, line) in self.visual_lines.iter().enumerate() {
            let next_is_same_line = self
                .visual_lines
                .get(row_idx + 1)
                .is_some_and(|next| next.source_line_idx == line.source_line_idx);
            let in_range = if next_is_same_line {
                offset >= line.source_byte_start && offset < line.source_byte_end
            } else {
                offset >= line.source_byte_start && offset <= line.source_byte_end
            };
            if in_range {
                let offset_in_line = offset.saturating_sub(line.source_byte_start);
                let mut byte_accum = 0;
                let mut col_accum = 0;
                for g in line.text.graphemes(true) {
                    if byte_accum >= offset_in_line {
                        break;
                    }
                    byte_accum += g.len();
                    col_accum += grapheme_column_width(g);
                }
                let pan = if line.unwrapped { self.scroll_col } else { 0 };
                let visual_col = (self.gutter_width as usize) + col_accum.saturating_sub(pan);
                return Some((row_idx, visual_col));
            }
        }
        if let Some((row_idx, last_line)) = self.visual_lines.iter().enumerate().next_back() {
            let col = last_line
                .text
                .graphemes(true)
                .map(grapheme_column_width)
                .sum::<usize>();
            let pan = if last_line.unwrapped {
                self.scroll_col
            } else {
                0
            };
            Some((
                row_idx,
                (self.gutter_width as usize) + col.saturating_sub(pan),
            ))
        } else {
            Some((0, self.gutter_width as usize))
        }
    }

    /// Total number of reflowed visual lines.
    #[must_use]
    pub fn visual_line_count(&self) -> usize {
        self.visual_lines.len()
    }

    /// Returns the source line index for a given visual row.
    #[must_use]
    pub fn source_line_for_visual_row(&self, visual_row: usize) -> Option<usize> {
        self.visual_lines.get(visual_row).map(|l| l.source_line_idx)
    }

    /// Returns the range of visual rows corresponding to a given source line.
    #[must_use]
    pub fn visual_rows_for_source_line(&self, source_line: usize) -> std::ops::Range<usize> {
        let mut start = None;
        let mut end = 0;
        for (idx, line) in self.visual_lines.iter().enumerate() {
            if line.source_line_idx == source_line {
                if start.is_none() {
                    start = Some(idx);
                }
                end = idx + 1;
            } else if start.is_some() {
                break;
            }
        }
        match start {
            Some(s) => s..end,
            None => 0..0,
        }
    }

    /// Maps a visual (row, col) coordinate to a document byte offset.
    #[must_use]
    pub fn visual_to_source(&self, visual_row: usize, visual_col: usize) -> Option<usize> {
        let line = self.visual_lines.get(visual_row)?;
        let is_non_final_chunk = self
            .visual_lines
            .get(visual_row + 1)
            .is_some_and(|next| next.source_line_idx == line.source_line_idx);
        let content_col = visual_col.saturating_sub(self.gutter_width as usize)
            + if line.unwrapped { self.scroll_col } else { 0 };
        let mut byte_accum = 0;
        let mut col_accum = 0;
        let graphemes: Vec<&str> = line.text.graphemes(true).collect();
        for (idx, &g) in graphemes.iter().enumerate() {
            let gw = grapheme_column_width(g);
            if is_non_final_chunk && idx + 1 == graphemes.len() {
                break;
            }
            if col_accum + gw > content_col {
                break;
            }
            byte_accum += g.len();
            col_accum += gw;
        }
        Some(line.source_byte_start + byte_accum)
    }

    /// Maps a visual (row, col) coordinate to (`source_line_idx`, `byte_col_in_line`).
    #[must_use]
    pub fn visual_to_source_point(
        &self,
        visual_row: usize,
        visual_col: usize,
    ) -> Option<(usize, usize)> {
        let line = self.visual_lines.get(visual_row)?;
        let is_non_final_chunk = self
            .visual_lines
            .get(visual_row + 1)
            .is_some_and(|next| next.source_line_idx == line.source_line_idx);
        let content_col = visual_col.saturating_sub(self.gutter_width as usize)
            + if line.unwrapped { self.scroll_col } else { 0 };
        let mut byte_in_chunk = 0;
        let mut col_accum = 0;
        let graphemes: Vec<&str> = line.text.graphemes(true).collect();
        for (idx, &g) in graphemes.iter().enumerate() {
            let gw = grapheme_column_width(g);
            if is_non_final_chunk && idx + 1 == graphemes.len() {
                break;
            }
            if col_accum + gw > content_col {
                break;
            }
            byte_in_chunk += g.len();
            col_accum += gw;
        }
        let col_in_line = line.source_col_start + byte_in_chunk;
        Some((line.source_line_idx, col_in_line))
    }

    /// Maps a source point (`source_line`, `byte_col`) to a visual (row, col) coordinate.
    #[must_use]
    pub fn source_point_to_visual(
        &self,
        source_line: usize,
        byte_col: usize,
    ) -> Option<(usize, usize)> {
        let rows = self.visual_rows_for_source_line(source_line);
        if rows.is_empty() {
            return None;
        }
        for r in rows.clone() {
            let line = &self.visual_lines[r];
            let chunk_byte_len = line.source_byte_end.saturating_sub(line.source_byte_start);
            let next_r = r + 1;
            let is_last_chunk = next_r == rows.end;
            if byte_col >= line.source_col_start
                && (byte_col < line.source_col_start + chunk_byte_len
                    || (is_last_chunk && byte_col <= line.source_col_start + chunk_byte_len))
            {
                let byte_in_chunk = byte_col - line.source_col_start;
                let mut byte_accum = 0;
                let mut col_accum = 0;
                for g in line.text.graphemes(true) {
                    if byte_accum >= byte_in_chunk {
                        break;
                    }
                    byte_accum += g.len();
                    col_accum += grapheme_column_width(g);
                }
                let pan = if line.unwrapped { self.scroll_col } else { 0 };
                return Some((
                    r,
                    (self.gutter_width as usize) + col_accum.saturating_sub(pan),
                ));
            }
        }
        let last_r = rows.end.saturating_sub(1);
        let last_line = &self.visual_lines[last_r];
        let col = last_line
            .text
            .graphemes(true)
            .map(grapheme_column_width)
            .sum::<usize>();
        let pan = if last_line.unwrapped {
            self.scroll_col
        } else {
            0
        };
        Some((
            last_r,
            (self.gutter_width as usize) + col.saturating_sub(pan),
        ))
    }
}

/// Resize event coalescer for resize storm prevention (F-031-UNW-01).
#[derive(Debug)]
pub struct ResizeCoalescer {
    /// Pending terminal resize (latest dimensions wins).
    pending_resize: Option<(u16, u16)>,
    /// Number of coalesced resize events in current burst.
    coalesced_count: usize,
    /// Pending input events (e.g. keystrokes) that must remain responsive.
    input_queue: VecDeque<String>,
}

impl Default for ResizeCoalescer {
    fn default() -> Self {
        Self::new()
    }
}

impl ResizeCoalescer {
    /// Creates a new resize coalescer.
    #[must_use]
    pub fn new() -> Self {
        Self {
            pending_resize: None,
            coalesced_count: 0,
            input_queue: VecDeque::new(),
        }
    }

    /// Pushes a resize event. Successive resizes overwrite pending dimensions without queue growth.
    pub fn push_resize(&mut self, columns: u16, rows: u16) {
        self.pending_resize = Some((columns, rows));
        self.coalesced_count += 1;
    }

    /// Pushes a user keyboard input event.
    pub fn push_input(&mut self, key: impl Into<String>) {
        self.input_queue.push_back(key.into());
    }

    /// Total number of resize events coalesced in the current storm.
    #[must_use]
    pub fn coalesced_count(&self) -> usize {
        self.coalesced_count
    }

    /// Flushes and returns the single coalesced resize event (if any), resetting the count.
    pub fn flush_resize(&mut self) -> Option<(u16, u16)> {
        self.coalesced_count = 0;
        self.pending_resize.take()
    }

    /// Pops the next input event to guarantee inputs are not blocked by resize bursts.
    pub fn pop_input(&mut self) -> Option<String> {
        self.input_queue.pop_front()
    }

    /// Checks if there are pending input events.
    #[must_use]
    pub fn has_pending_inputs(&self) -> bool {
        !self.input_queue.is_empty()
    }
}
