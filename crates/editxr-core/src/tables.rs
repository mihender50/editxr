//! `editxr-tables`
//!
//! Table model with spreadsheet-style navigation and source-preserving serialization (spec §14, F-009).
//!
//! Enforces:
//! - F-009-UBI-01 / F-009-UBI-02: Single-writer invariants and revision monotonicity.
//! - F-009-EVT-01: Tab and Shift+Tab spreadsheet-style cell traversal.
//! - F-009-EVT-02: Enter key from final cell appends a new row.
//! - F-009-EVT-03: Incremental column width recalculation when cell content changes.
//! - F-009-STA-01: Horizontal panning for tables wider than viewport width without truncating source.
//! - F-009-UNW-01: Structural serialization bounded strictly to the table block.
//! - F-009-STA-02 / F-009-UNW-02: the one definition of a row, a cell and a delimiter row that
//!   the projection in `editxr-core` and [`TableModel::parse`] both read ([`split_row`],
//!   [`parse_delimiter_row`]).

use std::collections::HashMap;
use std::fmt;
use std::ops::Range;

/// Crate name, exposed so the workspace smoke test can confirm linkage.
pub const CRATE_NAME: &str = "editxr-tables";

/// Alignment of a table column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TableAlignment {
    /// Left aligned (`:---`).
    Left,
    /// Center aligned (`:---:`).
    Center,
    /// Right aligned (`---:`).
    Right,
    /// Unspecified / default alignment (`---`).
    #[default]
    None,
}

impl TableAlignment {
    /// Parses an alignment indicator from a delimiter row cell.
    #[must_use]
    pub fn parse(cell: &str) -> Self {
        let trimmed = cell.trim();
        let starts_colon = trimmed.starts_with(':');
        let ends_colon = trimmed.ends_with(':');
        match (starts_colon, ends_colon) {
            (true, true) => Self::Center,
            (true, false) => Self::Left,
            (false, true) => Self::Right,
            (false, false) => Self::None,
        }
    }

    /// Parses a delimiter-row cell strictly: optional colon, one or more
    /// hyphens, optional colon, nothing else. `None` for anything else.
    ///
    /// [`TableAlignment::parse`] answers "which side?" for text that is already
    /// known to be a delimiter cell; this answers "is it one?".
    #[must_use]
    pub fn try_parse(cell: &str) -> Option<Self> {
        let trimmed = cell.trim_matches([' ', '\t']);
        let inner = trimmed.strip_prefix(':').unwrap_or(trimmed);
        let inner = inner.strip_suffix(':').unwrap_or(inner);
        if inner.is_empty() || !inner.bytes().all(|b| b == b'-') {
            return None;
        }
        Some(Self::parse(trimmed))
    }

    /// Formats the alignment indicator into standard Markdown syntax.
    #[must_use]
    pub fn to_delimiter(self, width: usize) -> String {
        let dashes = width
            .saturating_sub(match self {
                Self::Center => 2,
                Self::Left | Self::Right => 1,
                Self::None => 0,
            })
            .max(1);

        let d_str = "-".repeat(dashes);
        match self {
            Self::Left => format!(":{d_str}"),
            Self::Center => format!(":{d_str}:"),
            Self::Right => format!("{d_str}:"),
            Self::None => d_str,
        }
    }
}

/// Zero-based cell coordinate within a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CellCoord {
    /// Row index (0 represents the first data row, header is separate).
    pub row: usize,
    /// Column index.
    pub col: usize,
}

/// Computes visual display width of text accounting for CJK and emojis.
#[must_use]
pub fn display_width(text: &str) -> usize {
    text.chars()
        .map(|ch| {
            let u = ch as u32;
            if (0x1100..=0x115F).contains(&u)
                || (0x2E80..=0xA4CF).contains(&u)
                || (0xAC00..=0xD7A3).contains(&u)
                || (0xF900..=0xFAFF).contains(&u)
                || (0xFE10..=0xFE19).contains(&u)
                || (0xFE30..=0xFE6F).contains(&u)
                || (0xFF00..=0xFF60).contains(&u)
                || (0xFFE0..=0xFFE6).contains(&u)
                || (0x1F300..=0x1F64F).contains(&u)
                || (0x1F680..=0x1F6FF).contains(&u)
            {
                2
            } else {
                1
            }
        })
        .sum()
}

/// Why an edit was refused (F-009-UBI-01, F-009-UBI-02).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableEditError {
    /// The edit was based on an older revision of the table.
    Stale {
        /// The revision the edit was based on.
        expected: u64,
        /// The revision the table is at.
        actual: u64,
    },
    /// The coordinate names no cell.
    OutOfRange(CellCoord),
}

impl fmt::Display for TableEditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stale { expected, actual } => write!(
                f,
                "stale table edit: based on revision {expected}, table is at revision {actual}"
            ),
            Self::OutOfRange(coord) => {
                write!(f, "no cell at row {} column {}", coord.row, coord.col)
            }
        }
    }
}

impl std::error::Error for TableEditError {}

/// Structured Markdown table model.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TableModel {
    /// Counts accepted edits; never moves backwards (F-009-UBI-02).
    revision: u64,
    /// Column header strings.
    pub headers: Vec<String>,
    /// Column alignment rules.
    pub alignments: Vec<TableAlignment>,
    /// Data rows containing string cell values.
    pub rows: Vec<Vec<String>>,
}

impl TableModel {
    /// Creates a new table model.
    #[must_use]
    pub fn new(
        headers: Vec<String>,
        alignments: Vec<TableAlignment>,
        rows: Vec<Vec<String>>,
    ) -> Self {
        Self {
            revision: 0,
            headers,
            alignments,
            rows,
        }
    }

    /// The revision of this table: how many edits it has accepted.
    ///
    /// An agent or a deferred caller records it when it reads the table and
    /// passes it back through [`TableModel::set_cell_at`]; an edit based on any
    /// other revision is refused.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Edits one cell, but only if the table is still at `base_revision`.
    ///
    /// Returns the new revision. A refused edit changes nothing, including the
    /// revision (F-009-UBI-01: no stale write reaches canonical state).
    ///
    /// # Errors
    ///
    /// [`TableEditError::Stale`] when `base_revision` is not the current
    /// revision; [`TableEditError::OutOfRange`] when `coord` names no cell.
    pub fn set_cell_at(
        &mut self,
        base_revision: u64,
        coord: CellCoord,
        value: impl Into<String>,
    ) -> Result<u64, TableEditError> {
        if base_revision != self.revision {
            return Err(TableEditError::Stale {
                expected: base_revision,
                actual: self.revision,
            });
        }
        if self.set_cell(coord, value) {
            Ok(self.revision)
        } else {
            Err(TableEditError::OutOfRange(coord))
        }
    }

    /// Number of data rows (excluding header).
    #[must_use]
    pub fn num_rows(&self) -> usize {
        self.rows.len()
    }

    /// Number of columns.
    #[must_use]
    pub fn num_cols(&self) -> usize {
        self.headers.len()
    }

    /// Access cell content by coordinate.
    #[must_use]
    pub fn get_cell(&self, coord: CellCoord) -> Option<&str> {
        self.rows
            .get(coord.row)
            .and_then(|row| row.get(coord.col))
            .map(String::as_str)
    }

    /// Mutate cell content by coordinate (F-009-EVT-03).
    pub fn set_cell(&mut self, coord: CellCoord, value: impl Into<String>) -> bool {
        if let Some(row) = self.rows.get_mut(coord.row) {
            if let Some(cell) = row.get_mut(coord.col) {
                *cell = value.into();
                self.revision += 1;
                return true;
            }
        }
        false
    }

    /// Spreadsheet-style next cell navigation on `Tab` (F-009-EVT-01).
    ///
    /// Moves to next column on same row, or wraps to first column on next row.
    #[must_use]
    pub fn next_cell(&self, coord: CellCoord) -> Option<CellCoord> {
        let cols = self.num_cols();
        let rows = self.num_rows();
        if coord.col >= cols || coord.row >= rows {
            return None;
        }

        if coord.col + 1 < cols {
            Some(CellCoord {
                row: coord.row,
                col: coord.col + 1,
            })
        } else if coord.row + 1 < rows {
            Some(CellCoord {
                row: coord.row + 1,
                col: 0,
            })
        } else {
            None
        }
    }

    /// Spreadsheet-style previous cell navigation on `Shift+Tab` (F-009-EVT-01).
    ///
    /// Moves to previous column on same row, or wraps to last column on previous row.
    #[must_use]
    pub fn prev_cell(&self, coord: CellCoord) -> Option<CellCoord> {
        let cols = self.num_cols();
        let rows = self.num_rows();
        if coord.col >= cols || coord.row >= rows {
            return None;
        }

        if coord.col > 0 {
            Some(CellCoord {
                row: coord.row,
                col: coord.col - 1,
            })
        } else if coord.row > 0 {
            Some(CellCoord {
                row: coord.row - 1,
                col: cols - 1,
            })
        } else {
            None
        }
    }

    /// Appends a new data row (F-009-EVT-02: Enter key from final cell).
    pub fn append_row(&mut self) -> CellCoord {
        let cols = self.num_cols();
        let new_row = vec![String::new(); cols];
        self.rows.push(new_row);
        self.revision += 1;
        CellCoord {
            row: self.rows.len() - 1,
            col: 0,
        }
    }

    /// Inserts a new column at `col_idx`.
    pub fn insert_column(&mut self, col_idx: usize, header: &str) {
        let insert_at = col_idx.min(self.headers.len());
        self.headers.insert(insert_at, header.to_string());
        if insert_at < self.alignments.len() {
            self.alignments.insert(insert_at, TableAlignment::None);
        } else {
            self.alignments.push(TableAlignment::None);
        }
        for row in &mut self.rows {
            if insert_at < row.len() {
                row.insert(insert_at, String::new());
            } else {
                row.push(String::new());
            }
        }
        self.revision += 1;
    }

    /// Deletes a column at `col_idx`.
    pub fn delete_column(&mut self, col_idx: usize) -> bool {
        if col_idx < self.headers.len() && self.headers.len() > 1 {
            self.headers.remove(col_idx);
            if col_idx < self.alignments.len() {
                self.alignments.remove(col_idx);
            }
            for row in &mut self.rows {
                if col_idx < row.len() {
                    row.remove(col_idx);
                }
            }
            self.revision += 1;
            true
        } else {
            false
        }
    }

    /// Computes column widths based on cell content, headers, and min width (§14.2, F-009-EVT-03).
    #[must_use]
    pub fn column_widths(&self, min_width: usize, padding: usize) -> Vec<usize> {
        let cols = self.num_cols();
        let mut widths = vec![min_width; cols];

        // Measure headers
        for (i, h) in self.headers.iter().enumerate() {
            widths[i] = widths[i].max(display_width(h));
        }

        // Measure data cells
        for row in &self.rows {
            for (i, cell) in row.iter().enumerate().take(cols) {
                widths[i] = widths[i].max(display_width(cell));
            }
        }

        // Add padding
        widths.into_iter().map(|w| w + padding).collect()
    }

    /// Computes total visual width in columns (including borders and pipes).
    #[must_use]
    pub fn total_visual_width(&self, min_width: usize, padding: usize) -> usize {
        let widths = self.column_widths(min_width, padding);
        if widths.is_empty() {
            return 0;
        }
        // Total = 1 (leading pipe) + sum(col_width + 1 (trailing pipe))
        widths.iter().sum::<usize>() + widths.len() + 1
    }

    /// Calculates horizontal panning offset to keep active cell visible (F-009-STA-01).
    #[must_use]
    pub fn horizontal_pan_offset(
        &self,
        target_col: usize,
        viewport_width: usize,
        min_width: usize,
        padding: usize,
    ) -> usize {
        let widths = self.column_widths(min_width, padding);
        if target_col >= widths.len() || viewport_width == 0 {
            return 0;
        }

        // Calculate visual start and end of target_col
        let mut col_start: usize = 1;
        for w in widths.iter().take(target_col) {
            col_start += w + 1;
        }
        let col_end = col_start + widths[target_col];

        if col_end > viewport_width {
            col_end.saturating_sub(viewport_width)
        } else {
            0
        }
    }

    /// Parses a standard Markdown table string into a `TableModel`.
    ///
    /// `None` unless the text is exactly one table: a header row, a valid
    /// delimiter row ([`parse_delimiter_row`]) with the header's cell count, and
    /// body rows that each have that cell count too. Blank lines before and
    /// after are ignored; a blank line between rows ends the table, so the text
    /// is not one table. An escaped pipe or a pipe inside a code span stays in
    /// its cell ([`split_row`]) and the cell keeps the source bytes.
    ///
    /// A ragged body row used to be padded or truncated, and truncating drops
    /// the source of an extra cell on [`TableModel::serialize`]; the projection
    /// in `editxr-core` reads the same rule, so what it draws as a table is
    /// exactly what parses as one.
    #[must_use]
    pub fn parse(markdown: &str) -> Option<Self> {
        // Trim only ASCII space and tab, the projection's row rule (#294): Unicode
        // whitespace such as U+3000 or NBSP stays and is classified by split_row.
        let mut lines: Vec<&str> = markdown
            .lines()
            .map(|l| l.trim_matches([' ', '\t']))
            .collect();
        while lines.first().is_some_and(|l| l.is_empty()) {
            lines.remove(0);
        }
        while lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        if lines.len() < 2 {
            return None;
        }

        let headers = row_cells(lines[0])?;
        let alignments = parse_delimiter_row(lines[1])?;
        if alignments.len() != headers.len() {
            return None;
        }

        let mut rows = Vec::with_capacity(lines.len() - 2);
        for line in &lines[2..] {
            let row = row_cells(line)?;
            if row.len() != headers.len() {
                return None;
            }
            rows.push(row);
        }

        Some(Self {
            revision: 0,
            headers,
            alignments,
            rows,
        })
    }

    /// Serializes the table model to a standard Markdown table string (§14.3).
    #[must_use]
    pub fn serialize(&self) -> String {
        let widths = self.column_widths(3, 0);
        let mut out = String::new();

        // Headers
        out.push('|');
        for (i, h) in self.headers.iter().enumerate() {
            let w = widths.get(i).copied().unwrap_or(3);
            let pad = w.saturating_sub(display_width(h));
            out.push(' ');
            out.push_str(h);
            out.push_str(&" ".repeat(pad));
            out.push_str(" |");
        }
        out.push('\n');

        // Delimiters
        out.push('|');
        for (i, align) in self.alignments.iter().enumerate() {
            let w = widths.get(i).copied().unwrap_or(3);
            out.push(' ');
            out.push_str(&align.to_delimiter(w));
            out.push_str(" |");
        }
        out.push('\n');

        // Data rows
        for row in &self.rows {
            out.push('|');
            for (i, cell) in row.iter().enumerate() {
                let w = widths.get(i).copied().unwrap_or(3);
                let pad = w.saturating_sub(display_width(cell));
                out.push(' ');
                out.push_str(cell);
                out.push_str(&" ".repeat(pad));
                out.push_str(" |");
            }
            out.push('\n');
        }

        out
    }
}

impl fmt::Display for TableModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.serialize())
    }
}

/// The trimmed text of every cell of `line`, or `None` if it is not a row.
fn row_cells(line: &str) -> Option<Vec<String>> {
    let row = split_row(line)?;
    Some(
        (0..row.cells.len())
            .map(|i| line[row.trimmed(line, i)].to_string())
            .collect(),
    )
}

/// One table row cut into cells: where the separators are and which bytes
/// lie between them.
///
/// Every range is a byte range into the line passed to [`split_row`], on
/// character boundaries, so a caller maps cell text back to source bytes
/// without re-reading the line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitRow {
    /// Byte offset of each separator pipe, in order. A leading and a trailing
    /// pipe are included when the line has them.
    pub pipes: Vec<usize>,
    /// Byte range of each cell between separators, whitespace included.
    pub cells: Vec<Range<usize>>,
    /// Whether the line starts with a separator pipe (after any indent).
    pub leading_pipe: bool,
    /// Whether the line ends with a separator pipe (before any trailing blanks).
    pub trailing_pipe: bool,
}

impl SplitRow {
    /// The byte range of cell `index` without its surrounding blanks.
    ///
    /// An all-blank cell is the empty range at the cell's start.
    ///
    /// # Panics
    ///
    /// If `index` is not a cell of this row, or `line` is not the line the row
    /// was split from.
    #[must_use]
    pub fn trimmed(&self, line: &str, index: usize) -> Range<usize> {
        let raw = self.cells[index].clone();
        let text = &line[raw.clone()];
        let lead = text.len() - text.trim_start_matches([' ', '\t']).len();
        let content = text.trim_matches([' ', '\t']);
        if content.is_empty() {
            return raw.start..raw.start;
        }
        let start = raw.start + lead;
        start..start + content.len()
    }
}

/// Cuts `line` into table cells, or `None` if it holds no separator pipe.
///
/// A separator pipe is a `|` that is neither escaped by an odd run of
/// backslashes nor inside a code span. A code span is a run of backticks closed
/// by a run of the same length later on the line; an unclosed run is literal
/// backticks. A leading and a trailing pipe are optional, as in GFM; `|` alone
/// has no cell and is not a row.
#[must_use]
pub fn split_row(line: &str) -> Option<SplitRow> {
    let pipes = scan_pipes(line.as_bytes(), &mut 0);
    if pipes.is_empty() {
        return None;
    }

    let end = line.trim_end_matches([' ', '\t']).len();
    let first = line.len() - line.trim_start_matches([' ', '\t']).len();
    let leading_pipe = pipes.first() == Some(&first);
    let trailing_pipe = pipes.last().is_some_and(|&p| p + 1 == end);

    let mut cells = Vec::with_capacity(pipes.len() + 1);
    let mut start = if leading_pipe { first + 1 } else { 0 };
    for &pipe in pipes.iter().skip(usize::from(leading_pipe)) {
        cells.push(start..pipe);
        start = pipe + 1;
    }
    if !trailing_pipe {
        cells.push(start..end.max(start));
    }
    if cells.is_empty() {
        return None;
    }
    Some(SplitRow {
        pipes,
        cells,
        leading_pipe,
        trailing_pipe,
    })
}

/// Separator pipe offsets of `bytes`; `steps` counts scanner work (test seam).
///
/// Closing runs come from [`BacktickRuns`], built once, so the scan is linear.
fn scan_pipes(bytes: &[u8], steps: &mut usize) -> Vec<usize> {
    let mut pipes: Vec<usize> = Vec::new();
    let mut runs: Option<BacktickRuns> = None;
    let mut i = 0;
    while i < bytes.len() {
        *steps += 1;
        match bytes[i] {
            b'\\' => i += 2,
            b'`' => {
                let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
                *steps += run;
                let index = runs.get_or_insert_with(|| BacktickRuns::build(bytes, steps));
                i = match index.closing(i + run, run, steps) {
                    Some(after_close) => after_close,
                    None => i + run,
                };
            }
            b'|' => {
                pipes.push(i);
                i += 1;
            }
            _ => i += 1,
        }
    }
    pipes
}

/// Every maximal backtick run of a line, indexed by length.
///
/// Opening runs are looked up in increasing offset order, so each length keeps
/// a cursor that only moves forward: all lookups together cost at most the
/// number of runs, instead of a suffix walk per opener.
struct BacktickRuns {
    /// Run length -> (start offsets in ascending order, cursor into them).
    by_len: HashMap<usize, (Vec<usize>, usize)>,
}

impl BacktickRuns {
    fn build(bytes: &[u8], steps: &mut usize) -> Self {
        let mut by_len: HashMap<usize, (Vec<usize>, usize)> = HashMap::new();
        let mut j = 0;
        while j < bytes.len() {
            *steps += 1;
            if bytes[j] == b'`' {
                let len = bytes[j..].iter().take_while(|&&b| b == b'`').count();
                *steps += len;
                by_len.entry(len).or_default().0.push(j);
                j += len;
            } else {
                j += 1;
            }
        }
        Self { by_len }
    }

    /// The byte just past the first run of exactly `run` backticks starting at
    /// or after `from`, if one exists. `from` must not decrease per `run`.
    fn closing(&mut self, from: usize, run: usize, steps: &mut usize) -> Option<usize> {
        let (starts, cursor) = self.by_len.get_mut(&run)?;
        while *cursor < starts.len() && starts[*cursor] < from {
            *steps += 1;
            *cursor += 1;
        }
        starts.get(*cursor).map(|&start| start + run)
    }
}

/// The alignments of a delimiter row, or `None` if `line` is not one.
///
/// Every cell must be accepted by [`TableAlignment::try_parse`]. The cell
/// count is the caller's to compare with the header's.
#[must_use]
pub fn parse_delimiter_row(line: &str) -> Option<Vec<TableAlignment>> {
    let row = split_row(line)?;
    (0..row.cells.len())
        .map(|i| TableAlignment::try_parse(&line[row.cells[i].clone()]))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pre-#295 scanner, kept verbatim as the output and work reference:
    /// every opening run walks the whole remaining suffix for a closer.
    fn reference_scan_pipes(bytes: &[u8], steps: &mut usize) -> Vec<usize> {
        fn closing(bytes: &[u8], from: usize, run: usize, steps: &mut usize) -> Option<usize> {
            let mut j = from;
            while j < bytes.len() {
                *steps += 1;
                if bytes[j] == b'`' {
                    let len = bytes[j..].iter().take_while(|&&b| b == b'`').count();
                    *steps += len;
                    if len == run {
                        return Some(j + len);
                    }
                    j += len;
                } else {
                    j += 1;
                }
            }
            None
        }
        let mut pipes = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            *steps += 1;
            match bytes[i] {
                b'\\' => i += 2,
                b'`' => {
                    let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
                    *steps += run;
                    i = closing(bytes, i + run, run, steps).unwrap_or(i + run);
                }
                b'|' => {
                    pipes.push(i);
                    i += 1;
                }
                _ => i += 1,
            }
        }
        pipes
    }

    /// The #295 line: backtick runs of length 1..=n, each then `x`, then `|a|`.
    fn adversarial_line(n: usize) -> String {
        let mut line = String::new();
        for len in 1..=n {
            line.push_str(&"`".repeat(len));
            line.push('x');
        }
        line.push_str("|a|");
        line
    }

    // traceability: F-009-UBI-03 - the indexed scanner returns the same pipes as the pre-#295 scanner on generated lines (editxr #295).
    #[test]
    fn indexed_scan_matches_the_reference_scan_on_generated_lines() {
        const ALPHABET: [&str; 10] = ["`", "``", "|", "\\", "a", " ", "\t", "é", "日", "\u{1F600}"];
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = move |bound: usize| -> usize {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            usize::try_from(state % bound as u64).unwrap_or(0)
        };
        for case in 0..20_000_u32 {
            let pieces = next(40);
            let mut line = String::new();
            for _ in 0..pieces {
                line.push_str(ALPHABET[next(ALPHABET.len())]);
            }
            if case % 50 == 0 {
                // Long backtick runs of varying length around pipes.
                for _ in 0..next(6) {
                    line.push_str(&"`".repeat(next(70)));
                    line.push('|');
                }
            }
            let (mut a, mut b) = (0, 0);
            assert_eq!(
                scan_pipes(line.as_bytes(), &mut a),
                reference_scan_pipes(line.as_bytes(), &mut b),
                "pipes differ for {line:?}"
            );
        }
        for n in [1, 2, 3, 10, 60] {
            let line = adversarial_line(n);
            let (mut a, mut b) = (0, 0);
            assert_eq!(
                scan_pipes(line.as_bytes(), &mut a),
                reference_scan_pipes(line.as_bytes(), &mut b),
                "adversarial n={n}"
            );
        }
    }

    // traceability: F-009-UBI-03 - scanner work on the #295 line is linear in line length, and the pre-#295 scanner is not (editxr #295).
    #[test]
    fn scan_work_is_linear_on_the_unmatched_run_line_and_the_reference_is_not() {
        let mut ratios = Vec::new();
        for n in [100, 200, 400, 800] {
            let line = adversarial_line(n);
            let len = line.len();
            let (mut new_steps, mut old_steps) = (0, 0);
            let new = scan_pipes(line.as_bytes(), &mut new_steps);
            let old = reference_scan_pipes(line.as_bytes(), &mut old_steps);
            assert_eq!(new, old);
            assert!(
                new_steps <= 4 * len,
                "n={n}: {new_steps} steps for {len} bytes"
            );
            ratios.push(old_steps / len);
        }
        // The reference does more work per byte as the line grows (quadratic);
        // the same ratio for the indexed scanner is bounded above.
        assert!(
            ratios.windows(2).all(|w| w[1] > w[0]) && ratios[3] >= 6 * ratios[0],
            "reference steps/byte should grow with size: {ratios:?}"
        );
    }

    // traceability: F-009-UBI-03 - matched equal-length spans stay linear when closers are far away or repeated (editxr #295).
    #[test]
    fn scan_work_is_linear_on_matched_and_repeated_runs() {
        for n in [1_000, 4_000, 16_000] {
            let lines = [
                format!("{}|{}", "`a ".repeat(n), "`".repeat(n)),
                "``a|b`` ".repeat(n),
                "`|".repeat(n),
                format!("{}|", "`".repeat(n)),
            ];
            for line in lines {
                let mut steps = 0;
                scan_pipes(line.as_bytes(), &mut steps);
                assert!(
                    steps <= 4 * line.len(),
                    "{steps} steps for {} bytes",
                    line.len()
                );
            }
        }
    }

    // traceability: untraced - parse and serialize table roundtrip unit test
    #[test]
    fn test_table_parse_and_serialize() {
        let src = "| Item | Cost |\n| :--- | ---: |\n| Apple | $1.00 |\n";
        let model = TableModel::parse(src).expect("parse succeeds");
        assert_eq!(model.num_cols(), 2);
        assert_eq!(model.num_rows(), 1);
        assert_eq!(model.headers, vec!["Item", "Cost"]);
        assert_eq!(
            model.alignments,
            vec![TableAlignment::Left, TableAlignment::Right]
        );
        assert_eq!(model.get_cell(CellCoord { row: 0, col: 0 }), Some("Apple"));
        assert_eq!(model.get_cell(CellCoord { row: 0, col: 1 }), Some("$1.00"));
    }

    // traceability: untraced - tab navigation wraps across rows unit test
    #[test]
    fn test_tab_navigation() {
        let src = "| A | B |\n| --- | --- |\n| 1 | 2 |\n| 3 | 4 |\n";
        let model = TableModel::parse(src).unwrap();

        let c0 = CellCoord { row: 0, col: 0 };
        let c1 = model.next_cell(c0).unwrap();
        assert_eq!(c1, CellCoord { row: 0, col: 1 });

        let c2 = model.next_cell(c1).unwrap();
        assert_eq!(c2, CellCoord { row: 1, col: 0 });
    }
}
