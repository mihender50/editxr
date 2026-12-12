//! Bounded unfocused rich-projection export planning for PDF and DOCX (#664).
//!
//! Enforces:
//! - R935-EXPORT-01: Immutable captured snapshot tuple `(document_key, workspace_id, revision, source_bytes)`.
//! - R935-EXPORT-02: Unfocused rich projection (`caret_col = None`) and fixed A4 print profile.
//! - R935-EXPORT-03: Fail-closed refusal of unsupported characters, blocks, and inline constructs.
//! - R935-EXPORT-11: Pre-allocation source byte, logical-line, page, output byte, and deadline bounds.

use std::fmt;
use std::ops::Range;
use std::time::{Duration, Instant};

use editxr_document::BufferRevision;

use crate::frame::Color;
use crate::link_editing::parse_links_in_line_checked;
use crate::markdown_projection::{LineKind, MarkdownProjection, ProjectedGlyph};
use crate::state::DocumentKey;

/// Maximum source snapshot bytes admitted for export (`64 KiB`).
pub const MAX_EXPORT_SOURCE_BYTES: usize = 64 * 1024;
/// Maximum logical lines admitted for export (`4,096`).
pub const MAX_EXPORT_LOGICAL_LINES: usize = 4_096;
/// Maximum planned pages admitted for export (`64`).
pub const MAX_EXPORT_PAGES: usize = 64;
/// Maximum encoded artifact bytes admitted for export (`8 MiB`).
pub const MAX_EXPORT_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
/// Local worker processing time budget (`2 seconds`).
pub const EXPORT_WORKER_BUDGET: Duration = Duration::from_secs(2);

/// Fixed A4 portrait width in points (`595 pt`).
pub const A4_WIDTH_PT: u16 = 595;
/// Fixed A4 portrait height in points (`842 pt`).
pub const A4_HEIGHT_PT: u16 = 842;
/// Fixed page margin in points (`36 pt` on all four sides).
pub const PRINT_MARGIN_PT: u16 = 36;
/// Fixed monospace body font size in points (`10 pt`).
pub const BODY_FONT_SIZE_PT: u16 = 10;
/// Fixed body line leading in points (`12 pt`).
pub const BODY_LEADING_PT: u16 = 12;
/// Fixed wrap width in body columns (`80` columns).
pub const WRAP_COLUMNS: usize = 80;
/// Fixed page break cadence in planned body lines (`60` lines per page).
pub const LINES_PER_PAGE: usize = 60;
/// Maximum body rows of an exported pipe table (`20`), excluding header and delimiter.
pub const MAX_TABLE_BODY_ROWS: usize = 20;

/// Supported local export output formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExportFormat {
    /// Portable Document Format 1.4.
    Pdf,
    /// Office Open XML `WordprocessingML` document.
    Docx,
}

impl ExportFormat {
    /// Short uppercase format label for user-visible notices.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pdf => "PDF",
            Self::Docx => "DOCX",
        }
    }

    /// Command palette identifier for this export format.
    #[must_use]
    pub const fn command_id(self) -> &'static str {
        match self {
            Self::Pdf => "file.export_pdf",
            Self::Docx => "file.export_docx",
        }
    }

    /// Command palette display title for this export format.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Pdf => "Export current document to PDF",
            Self::Docx => "Export current document to DOCX",
        }
    }
}

/// Immutable snapshot captured when an export is confirmed (R935-EXPORT-01).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedExportSnapshot {
    /// Originating document identity, or `None` for an untitled session.
    pub document_key: Option<DocumentKey>,
    /// Originating workspace identity token, if bound.
    pub workspace_id: Option<String>,
    /// Buffer revision at the moment export was confirmed.
    pub revision: BufferRevision,
    /// Full canonical source bytes (including unsaved edits and offscreen text).
    pub source_bytes: Vec<u8>,
}

/// Fixed print profile shared by the PDF and DOCX encoders (R935-EXPORT-02).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportProfile {
    /// Page width in points.
    pub page_width_pt: u16,
    /// Page height in points.
    pub page_height_pt: u16,
    /// Margin on all sides in points.
    pub margin_pt: u16,
    /// Monospace font size in points.
    pub font_size_pt: u16,
    /// Line leading in points.
    pub body_leading_pt: u16,
    /// Maximum body columns per planned line before wrapping.
    pub wrap_columns: usize,
    /// Maximum planned body lines per page before starting a new page.
    pub lines_per_page: usize,
}

impl ExportProfile {
    /// Returns the fixed A4 portrait monospace print profile.
    #[must_use]
    pub const fn fixed_a4() -> Self {
        Self {
            page_width_pt: A4_WIDTH_PT,
            page_height_pt: A4_HEIGHT_PT,
            margin_pt: PRINT_MARGIN_PT,
            font_size_pt: BODY_FONT_SIZE_PT,
            body_leading_pt: BODY_LEADING_PT,
            wrap_columns: WRAP_COLUMNS,
            lines_per_page: LINES_PER_PAGE,
        }
    }
}

impl Default for ExportProfile {
    fn default() -> Self {
        Self::fixed_a4()
    }
}

/// Resource bounds enforced across export planning and encoding (R935-EXPORT-11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportLimits {
    /// Maximum source snapshot size in bytes.
    pub max_source_bytes: usize,
    /// Maximum logical lines in the source snapshot.
    pub max_logical_lines: usize,
    /// Maximum planned pages.
    pub max_pages: usize,
    /// Maximum encoded artifact size in bytes.
    pub max_output_bytes: usize,
    /// Maximum local processing duration.
    pub worker_budget: Duration,
}

impl Default for ExportLimits {
    fn default() -> Self {
        Self {
            max_source_bytes: MAX_EXPORT_SOURCE_BYTES,
            max_logical_lines: MAX_EXPORT_LOGICAL_LINES,
            max_pages: MAX_EXPORT_PAGES,
            max_output_bytes: MAX_EXPORT_OUTPUT_BYTES,
            worker_budget: EXPORT_WORKER_BUDGET,
        }
    }
}

/// Block-level role of a planned export line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportBlockRole {
    /// An explicit blank line preserving paragraph separation.
    Blank,
    /// Body paragraph line.
    Paragraph,
    /// ATX heading line of level `1..=6`.
    Heading(u8),
    /// Literal fenced or indented code row, or a nonempty fence label (R935-EXPORT2-02).
    Code,
    /// Flat single-line bullet or ordered list item; the marker stays in the
    /// text as written and continuation rows hang by the marker length (R935-EXPORT3-01).
    ListItem,
    /// Isolated depth-1 single-line quote; the `>` marker stays in the text as
    /// written and continuation rows hang by the prefix length (R935-EXPORT4-01).
    BlockQuote,
    /// One source line of a simple pipe table, exported verbatim and never
    /// wrapped; header and delimiter rows included (R935-EXPORT5-01).
    Table,
}

/// Supported inline run styling in the first export eligibility profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExportRunStyle {
    /// Bold weight (`**strong**`, `__strong__`, or heading base style).
    pub bold: bool,
    /// Italic posture (`*emphasis*` or `_emphasis_`).
    pub italic: bool,
    /// Inline monospace code span (`` `code` ``).
    pub inline_code: bool,
}

/// A contiguous run of visible text sharing one [`ExportRunStyle`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportRun {
    /// Projected visible ASCII text (with Markdown delimiters removed).
    pub text: String,
    /// Inline style applied to `text`.
    pub style: ExportRunStyle,
}

/// One planned body line (up to `wrap_columns` wide) on an [`ExportPage`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportLine {
    /// Structural block role of the source line.
    pub role: ExportBlockRole,
    /// Styled runs making up the visible characters on this planned line.
    pub runs: Vec<ExportRun>,
    /// 1-based source line number this planned line originated from.
    pub source_line: usize,
    /// Whether this planned line is a wrapped continuation of `source_line`.
    pub wrapped_continuation: bool,
}

impl ExportLine {
    /// Concatenates the visible text across all runs on this line.
    #[must_use]
    pub fn visible_text(&self) -> String {
        let mut out = String::new();
        for run in &self.runs {
            out.push_str(&run.text);
        }
        out
    }
}

/// One paginated page of planned lines (at most `lines_per_page` lines).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportPage {
    /// 1-based page number.
    pub page_number: usize,
    /// Planned lines on this page.
    pub lines: Vec<ExportLine>,
}

/// Complete, immutable page and run plan for PDF and DOCX encoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportPlan {
    /// Fixed print profile used to lay out this plan.
    pub profile: ExportProfile,
    /// Number of logical source lines in the validated snapshot.
    pub logical_lines: usize,
    /// Paginated pages (always at least one page).
    pub pages: Vec<ExportPage>,
}

impl ExportPlan {
    /// Returns the visible text of every planned line across all pages in order.
    #[must_use]
    pub fn visible_lines(&self) -> Vec<String> {
        self.pages
            .iter()
            .flat_map(|page| page.lines.iter().map(ExportLine::visible_text))
            .collect()
    }
}

/// Structured refusal or budget failure returned when building an [`ExportPlan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportError {
    /// Snapshot exceeds `max_source_bytes`.
    SourceTooLarge {
        /// Actual snapshot size in bytes.
        bytes: usize,
        /// Configured byte limit.
        limit: usize,
    },
    /// Snapshot exceeds `max_logical_lines`.
    TooManyLogicalLines {
        /// Observed line count at refusal.
        lines: usize,
        /// Configured logical line limit.
        limit: usize,
    },
    /// Layout exceeds `max_pages`.
    TooManyPages {
        /// Observed page count at refusal.
        pages: usize,
        /// Configured page limit.
        limit: usize,
    },
    /// Processing exceeded the worker deadline.
    DeadlineExceeded,
    /// Source contains a byte or character outside printable ASCII (`U+0020..=U+007E`) + `LF`/`CRLF`.
    UnsupportedCharacter {
        /// 1-based line number.
        line: usize,
        /// 1-based column number.
        column: usize,
        /// 0-based byte offset in the snapshot.
        byte_offset: usize,
        /// Bounded explanation of the rejected character.
        reason: String,
    },
    /// Source contains a Markdown block or inline construct outside the first eligibility profile.
    UnsupportedConstruct {
        /// 1-based line number.
        line: usize,
        /// 1-based column number.
        column: usize,
        /// 0-based byte offset in the snapshot.
        byte_offset: usize,
        /// Short machine-stable construct tag.
        construct: &'static str,
        /// Bounded explanation of the rejected construct.
        reason: String,
    },
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SourceTooLarge { bytes, limit } => write!(
                f,
                "Export refused: source size {bytes} bytes exceeds {limit}-byte limit"
            ),
            Self::TooManyLogicalLines { lines, limit } => write!(
                f,
                "Export refused: {lines} logical lines exceeds {limit}-line limit"
            ),
            Self::TooManyPages { pages, limit } => {
                write!(f, "Export refused: {pages} pages exceeds {limit}-page limit")
            }
            Self::DeadlineExceeded => {
                write!(f, "Export refused: export worker exceeded 2s budget")
            }
            Self::UnsupportedCharacter {
                line,
                column,
                byte_offset,
                reason,
            } => write!(
                f,
                "Export refused at line {line}, column {column} (byte {byte_offset}): {reason}"
            ),
            Self::UnsupportedConstruct {
                line,
                column,
                byte_offset,
                construct,
                reason,
            } => write!(
                f,
                "Export refused at line {line}, column {column} (byte {byte_offset}) [{construct}]: {reason}"
            ),
        }
    }
}

impl std::error::Error for ExportError {}

/// Builds an [`ExportPlan`] using [`ExportLimits::default`] and a fresh [`EXPORT_WORKER_BUDGET`].
///
/// # Errors
///
/// Returns [`ExportError`] if the snapshot violates any content eligibility rule or resource bound.
pub fn build_export_plan(snapshot: &[u8]) -> Result<ExportPlan, ExportError> {
    let limits = ExportLimits::default();
    build_export_plan_with_limits(snapshot, limits, Instant::now() + limits.worker_budget)
}

/// Builds an [`ExportPlan`] using [`ExportLimits::default`] and an explicit `deadline`.
///
/// # Errors
///
/// Returns [`ExportError`] if the snapshot violates any content eligibility rule, resource bound, or `deadline`.
pub fn build_export_plan_with_deadline(
    snapshot: &[u8],
    deadline: Instant,
) -> Result<ExportPlan, ExportError> {
    build_export_plan_with_limits(snapshot, ExportLimits::default(), deadline)
}

const CODE_BG_INDEX: u8 = 236;

/// Builds an [`ExportPlan`] with explicit [`ExportLimits`] and `deadline`.
///
/// # Errors
///
/// Returns [`ExportError`] before growing buffers when any limit or eligibility check fails.
#[allow(clippy::too_many_lines)]
pub fn build_export_plan_with_limits(
    snapshot: &[u8],
    limits: ExportLimits,
    deadline: Instant,
) -> Result<ExportPlan, ExportError> {
    check_deadline(deadline)?;
    if snapshot.len() > limits.max_source_bytes {
        return Err(ExportError::SourceTooLarge {
            bytes: snapshot.len(),
            limit: limits.max_source_bytes,
        });
    }

    let raw_lines = validate_and_split_ascii_lines(snapshot, limits.max_logical_lines, deadline)?;
    let logical_lines = raw_lines.len();

    if raw_lines.is_empty() {
        return Ok(ExportPlan {
            profile: ExportProfile::fixed_a4(),
            logical_lines: 0,
            pages: vec![ExportPage {
                page_number: 1,
                lines: Vec::new(),
            }],
        });
    }

    // Check for YAML front matter (opening `---` on line 1 closed by `---` or `...`).
    if raw_lines[0].text.trim_end() == "---"
        && raw_lines[1..]
            .iter()
            .any(|l| matches!(l.text.trim_end(), "---" | "..."))
    {
        return Err(ExportError::UnsupportedConstruct {
            line: 1,
            column: 1,
            byte_offset: 0,
            construct: "front_matter",
            reason: "YAML front matter is not supported in the first export profile".to_string(),
        });
    }

    let projection = MarkdownProjection::scan_lines(raw_lines.iter().map(|l| l.text));
    let profile = ExportProfile::fixed_a4();
    let mut pages: Vec<ExportPage> = Vec::with_capacity(1);
    pages.push(ExportPage {
        page_number: 1,
        lines: Vec::new(),
    });

    let mut validated_table: Option<u32> = None;
    for (idx, line_info) in raw_lines.iter().enumerate() {
        check_deadline(deadline)?;
        let line_num = idx + 1;
        let line_text = line_info.text;
        let line_offset = line_info.byte_offset;
        let prev_blank = idx == 0 || raw_lines[idx - 1].text.trim().is_empty();

        let kind = projection.kind(idx);
        // Code rows are literal data already classified by the core scan: no
        // inline eligibility scan runs inside them (R935-EXPORT2-02).
        let is_code = matches!(
            kind,
            LineKind::FenceDelimiter | LineKind::CodeBody | LineKind::IndentedCode
        );

        validate_block_eligibility(
            kind,
            line_text,
            line_num,
            line_offset,
            prev_blank,
            profile.wrap_columns,
        )?;
        if matches!(kind, LineKind::ThematicBreak) {
            // Classified thematic breaks that fit within `wrap_columns` export
            // their exact ASCII source marker bytes (including indentation and
            // internal/trailing spaces, without newline terminators) as one
            // unstyled Paragraph row (PV-EXRULE-01, PV-EXRULE-02).
            push_planned_line(
                &mut pages,
                ExportLine {
                    role: ExportBlockRole::Paragraph,
                    runs: vec![ExportRun {
                        text: line_text.to_string(),
                        style: ExportRunStyle::default(),
                    }],
                    source_line: line_num,
                    wrapped_continuation: false,
                },
                profile,
                limits.max_pages,
            )?;
            continue;
        }
        if let LineKind::Table { id, .. } = kind {
            // Table lines stay literal source text: no inline scan, no
            // projection, no wrapping (R935-EXPORT5-01). The whole table is
            // vetted at its first line, so refusal is all-or-nothing.
            if validated_table != Some(id) {
                validate_table(&projection, &raw_lines, idx, id)?;
                validated_table = Some(id);
            }
            push_planned_line(
                &mut pages,
                ExportLine {
                    role: ExportBlockRole::Table,
                    runs: vec![ExportRun {
                        text: line_text.to_string(),
                        style: ExportRunStyle::default(),
                    }],
                    source_line: line_num,
                    wrapped_continuation: false,
                },
                profile,
                limits.max_pages,
            )?;
            continue;
        }
        if !is_code {
            let eligibility =
                validate_inline_eligibility(line_text, line_num, line_offset, deadline);
            check_deadline(deadline)?;
            eligibility?;
        }

        let list_marker_len = match kind {
            LineKind::ListItem { marker_len, .. } => {
                validate_list_continuation(&projection, &raw_lines, idx)?;
                Some(marker_len)
            }
            LineKind::BlockQuote { prefix_len } => {
                validate_blockquote(&projection, &raw_lines, idx, prefix_len)?;
                Some(prefix_len)
            }
            _ => None,
        };

        let role = match kind {
            _ if is_code => ExportBlockRole::Code,
            LineKind::ListItem { .. } => ExportBlockRole::ListItem,
            LineKind::BlockQuote { .. } => ExportBlockRole::BlockQuote,
            LineKind::Heading(level) => ExportBlockRole::Heading(level),
            _ if line_text.trim().is_empty() => ExportBlockRole::Blank,
            _ => ExportBlockRole::Paragraph,
        };

        let mut glyphs = projection.project_line(idx, line_text, None);
        check_deadline_after_projection(deadline)?;
        if let Some(marker_len) = list_marker_len {
            // The rendered view swaps a bullet, quote or task marker for a
            // glyph: put the source characters back as written (flat items have
            // indent 0).
            let bytes = line_text.as_bytes();
            for glyph in &mut glyphs {
                if glyph.source_col < marker_len {
                    glyph.ch = char::from(bytes[glyph.source_col]);
                }
            }
            if let Some(template) = glyphs
                .get(marker_len)
                .filter(|g| g.source_col == marker_len && matches!(g.ch, '\u{2610}' | '\u{2611}'))
                .cloned()
            {
                glyphs.splice(
                    marker_len..=marker_len,
                    (marker_len..marker_len + 3).map(|col| ProjectedGlyph {
                        ch: char::from(bytes[col]),
                        source_col: col,
                        ..template.clone()
                    }),
                );
            }
        }
        // A fence delimiter that projects to nothing (bare or closing fence)
        // plans no row; a nonempty projection is the plain fixed code label.
        if matches!(kind, LineKind::FenceDelimiter) && glyphs.iter().all(|g| g.columns == 0) {
            continue;
        }
        for glyph in &glyphs {
            if !is_code && glyph.modifiers.strikethrough {
                return Err(ExportError::UnsupportedConstruct {
                    line: line_num,
                    column: glyph.source_col + 1,
                    byte_offset: line_offset + glyph.source_col,
                    construct: "strikethrough",
                    reason: "strikethrough formatting is not supported in the first export profile"
                        .to_string(),
                });
            }
        }

        let wrapped = wrap_projected_glyphs(
            &glyphs,
            role,
            line_num,
            profile.wrap_columns,
            list_marker_len.unwrap_or(0),
        );
        check_deadline(deadline)?;
        for planned_line in wrapped {
            push_planned_line(&mut pages, planned_line, profile, limits.max_pages)?;
        }
    }

    check_deadline(deadline)?;
    Ok(ExportPlan {
        profile,
        logical_lines,
        pages,
    })
}

#[derive(Debug, Clone, Copy)]
struct SourceLineSlice<'a> {
    text: &'a str,
    byte_offset: usize,
}

#[cfg(test)]
thread_local! {
    static TEST_DEADLINE_NOW: std::cell::RefCell<Option<Box<dyn FnMut() -> Instant>>> =
        std::cell::RefCell::new(None);
    static TEST_POST_PROJECTION_CHECK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    // FLAKE-SWEEP4: a virtual clock that answers EVERY deadline check, so a test observes the
    // check sequence instead of racing a wall clock.
    static TEST_VIRTUAL_CLOCK: std::cell::RefCell<Option<Box<dyn FnMut() -> Instant>>> =
        std::cell::RefCell::new(None);
}

fn deadline_now() -> Instant {
    #[cfg(test)]
    if let Some(now) =
        TEST_VIRTUAL_CLOCK.with(|clock| clock.borrow_mut().as_mut().map(|read| read()))
    {
        return now;
    }
    #[cfg(test)]
    if TEST_POST_PROJECTION_CHECK.with(std::cell::Cell::get) {
        if let Some(now) =
            TEST_DEADLINE_NOW.with(|clock| clock.borrow_mut().as_mut().map(|read| read()))
        {
            return now;
        }
    }
    Instant::now()
}

fn check_deadline(deadline: Instant) -> Result<(), ExportError> {
    if deadline_now() > deadline {
        Err(ExportError::DeadlineExceeded)
    } else {
        Ok(())
    }
}

fn check_deadline_after_projection(deadline: Instant) -> Result<(), ExportError> {
    #[cfg(test)]
    TEST_POST_PROJECTION_CHECK.with(|phase| phase.set(true));
    let result = check_deadline(deadline);
    #[cfg(test)]
    TEST_POST_PROJECTION_CHECK.with(|phase| phase.set(false));
    result
}

fn validate_and_split_ascii_lines(
    snapshot: &[u8],
    max_logical_lines: usize,
    deadline: Instant,
) -> Result<Vec<SourceLineSlice<'_>>, ExportError> {
    if snapshot.is_empty() {
        return Ok(Vec::new());
    }

    let mut lines: Vec<SourceLineSlice<'_>> = Vec::new();
    let mut line_num = 1usize;
    let mut col_num = 1usize;
    let mut line_start = 0usize;
    let mut idx = 0usize;

    while idx < snapshot.len() {
        if idx.trailing_zeros() >= 12 {
            check_deadline(deadline)?;
        }
        let b = snapshot[idx];
        match b {
            b'\n' => {
                let end = if idx > line_start && snapshot[idx - 1] == b'\r' {
                    idx - 1
                } else {
                    idx
                };
                push_checked_source_line(&mut lines, snapshot, line_start, end, max_logical_lines)?;
                line_num += 1;
                col_num = 1;
                line_start = idx + 1;
            }
            b'\r' => {
                if snapshot.get(idx + 1) != Some(&b'\n') {
                    return Err(ExportError::UnsupportedCharacter {
                        line: line_num,
                        column: col_num,
                        byte_offset: idx,
                        reason: "bare carriage return (CR without LF) is not supported".to_string(),
                    });
                }
            }
            b'\t' => {
                return Err(ExportError::UnsupportedCharacter {
                    line: line_num,
                    column: col_num,
                    byte_offset: idx,
                    reason: "tab character (U+0009) is not supported; use spaces".to_string(),
                });
            }
            0x20..=0x7E => {
                col_num += 1;
            }
            0x80..=0xFF => {
                return Err(ExportError::UnsupportedCharacter {
                    line: line_num,
                    column: col_num,
                    byte_offset: idx,
                    reason: format!(
                        "non-ASCII byte 0x{b:02X} is outside the printable ASCII export profile"
                    ),
                });
            }
            _ => {
                return Err(ExportError::UnsupportedCharacter {
                    line: line_num,
                    column: col_num,
                    byte_offset: idx,
                    reason: format!(
                        "control character 0x{b:02X} is outside the printable ASCII export profile"
                    ),
                });
            }
        }
        idx += 1;
    }

    if line_start < snapshot.len() {
        push_checked_source_line(
            &mut lines,
            snapshot,
            line_start,
            snapshot.len(),
            max_logical_lines,
        )?;
    }

    Ok(lines)
}

fn push_checked_source_line<'a>(
    lines: &mut Vec<SourceLineSlice<'a>>,
    snapshot: &'a [u8],
    start: usize,
    end: usize,
    max_logical_lines: usize,
) -> Result<(), ExportError> {
    let next_count = lines.len() + 1;
    if next_count > max_logical_lines {
        return Err(ExportError::TooManyLogicalLines {
            lines: next_count,
            limit: max_logical_lines,
        });
    }
    let text = std::str::from_utf8(&snapshot[start..end]).map_err(|_| {
        ExportError::UnsupportedCharacter {
            line: next_count,
            column: 1,
            byte_offset: start,
            reason: "non-ASCII UTF-8 sequence is outside the printable ASCII export profile"
                .to_string(),
        }
    })?;
    lines.push(SourceLineSlice {
        text,
        byte_offset: start,
    });
    Ok(())
}

fn validate_block_eligibility(
    kind: LineKind,
    line_text: &str,
    line_num: usize,
    line_offset: usize,
    prev_blank: bool,
    wrap_columns: usize,
) -> Result<(), ExportError> {
    let refusal = match kind {
        // Quote lines are vetted by `validate_blockquote` before this runs.
        // Pipe tables are vetted as a whole by `validate_table`.
        LineKind::BlockQuote { .. }
        | LineKind::Table { .. }
        | LineKind::Heading(_)
        | LineKind::FenceDelimiter
        | LineKind::CodeBody
        | LineKind::IndentedCode => None,
        LineKind::Plain => {
            if prev_blank && line_text.starts_with("    ") && !line_text.trim().is_empty() {
                Some((
                    1,
                    "indented_code",
                    "indented code blocks are not supported in the first export profile",
                ))
            } else if !line_text.trim().is_empty()
                && (line_text.ends_with('\\') || line_text.ends_with("  "))
            {
                let col = line_text.len();
                Some((
                    col,
                    "hard_break",
                    "hard line breaks are not supported in the first export profile",
                ))
            } else {
                None
            }
        }
        LineKind::HtmlBlock => Some((
            1,
            "html",
            "raw HTML blocks and comments are not supported in the first export profile",
        )),
        LineKind::SetextHeading(_) | LineKind::SetextUnderline(_) => Some((
            1,
            "setext_heading",
            "setext headings are not supported; use ATX '#' headings",
        )),
        LineKind::LinkDefinition => Some((
            1,
            "link_definition",
            "link reference definitions are not supported in the first export profile",
        )),
        LineKind::PlainHardBreak => Some((
            line_text.len().max(1),
            "hard_break",
            "hard line breaks are not supported in the first export profile",
        )),
        LineKind::ListItem { indent, .. } => {
            if indent > 0 {
                Some((
                    indent + 1,
                    "list_nested",
                    "nested list items are not supported in the export profile",
                ))
            } else {
                None
            }
        }
        LineKind::ThematicBreak => {
            if line_text.len() > wrap_columns {
                Some((
                    wrap_columns + 1,
                    "thematic_break",
                    "thematic breaks wider than 80 columns are not supported in the export profile",
                ))
            } else {
                None
            }
        }
        LineKind::LazyBlockQuote { .. } => Some((
            1,
            "blockquote_multiline",
            "multi-line and lazy blockquotes are not supported in the export profile",
        )),
        LineKind::Image { .. } => Some((
            1,
            "image",
            "images are not supported in the first export profile",
        )),
    };

    if let Some((column, construct, reason)) = refusal {
        return Err(ExportError::UnsupportedConstruct {
            line: line_num,
            column,
            byte_offset: line_offset + column.saturating_sub(1),
            construct,
            reason: reason.to_string(),
        });
    }
    Ok(())
}

/// Accepts only an isolated depth-1 single-line quote (R935-EXPORT4-03): one
/// `>` and at most one space, plain non-empty remainder, no quote line before
/// or after. Each refusal names the first offending position.
fn validate_blockquote(
    projection: &MarkdownProjection,
    raw_lines: &[SourceLineSlice<'_>],
    idx: usize,
    prefix_len: usize,
) -> Result<(), ExportError> {
    let line = &raw_lines[idx];
    let text = line.text;
    let refuse = |column: usize, construct: &'static str, reason: &str| {
        Err(ExportError::UnsupportedConstruct {
            line: idx + 1,
            column,
            byte_offset: line.byte_offset + column - 1,
            construct,
            reason: reason.to_string(),
        })
    };
    let marker_only = prefix_len == 1 || (prefix_len == 2 && text.as_bytes()[1] == b' ');
    if !text.starts_with('>') || !marker_only {
        let column = text[..prefix_len]
            .match_indices('>')
            .nth(1)
            .map_or(1, |(at, _)| at + 1);
        return refuse(
            column,
            "blockquote_nested",
            "nested or indented blockquote prefixes are not supported in the export profile",
        );
    }
    let rest = &text[prefix_len..];
    if rest.trim().is_empty() {
        return refuse(
            1,
            "blockquote_empty",
            "empty blockquote lines are not supported in the export profile",
        );
    }
    let inner = MarkdownProjection::scan_lines(std::iter::once(rest));
    if !matches!(inner.kind(0), LineKind::Plain)
        || rest.trim_start().starts_with('|')
        || rest.starts_with("    ")
        || rest.starts_with('\t')
    {
        return refuse(
            prefix_len + 1,
            "blockquote_container",
            "block syntax inside a blockquote is not supported in the export profile",
        );
    }
    if rest.ends_with('\\') || rest.ends_with("  ") {
        return refuse(
            text.len(),
            "hard_break",
            "hard line breaks are not supported in the first export profile",
        );
    }
    if let Some(next) = raw_lines.get(idx + 1) {
        if matches!(
            projection.kind(idx + 1),
            LineKind::BlockQuote { .. } | LineKind::LazyBlockQuote { .. }
        ) {
            return Err(ExportError::UnsupportedConstruct {
                line: idx + 2,
                column: 1,
                byte_offset: next.byte_offset,
                construct: "blockquote_multiline",
                reason: "multi-line and lazy blockquotes are not supported in the export profile"
                    .to_string(),
            });
        }
    }
    Ok(())
}

/// Vets one whole simple pipe table before any of its rows is planned
/// (R935-EXPORT5-02, R935-EXPORT5-03). Lines are checked in source order and
/// the first offender wins: more than 22 lines (`table_rows`, column 1), a line
/// wider than 80 columns (`table_wide`, column 81), or an inline-syntax byte
/// (`table_inline`).
fn validate_table(
    projection: &MarkdownProjection,
    raw_lines: &[SourceLineSlice<'_>],
    start: usize,
    id: u32,
) -> Result<(), ExportError> {
    let max_lines = MAX_TABLE_BODY_ROWS + 2;
    let mut idx = start;
    while idx < raw_lines.len()
        && matches!(projection.kind(idx), LineKind::Table { id: other, .. } if other == id)
    {
        let line = &raw_lines[idx];
        let refuse = |column: usize, construct: &'static str, reason: &str| {
            Err(ExportError::UnsupportedConstruct {
                line: idx + 1,
                column,
                byte_offset: line.byte_offset + column - 1,
                construct,
                reason: reason.to_string(),
            })
        };
        if idx - start >= max_lines {
            return refuse(
                1,
                "table_rows",
                "tables with more than 20 body rows are not supported in the export profile",
            );
        }
        if line.text.len() > WRAP_COLUMNS {
            return refuse(
                WRAP_COLUMNS + 1,
                "table_wide",
                "table lines wider than 80 columns are not supported in the export profile",
            );
        }
        if let Some(at) = line.text.bytes().position(|b| {
            matches!(
                b,
                b'`' | b'[' | b']' | b'<' | b'>' | b'\\' | b'*' | b'_' | b'~'
            )
        }) {
            return refuse(
                at + 1,
                "table_inline",
                "inline syntax inside table cells is not supported in the export profile",
            );
        }
        idx += 1;
    }
    Ok(())
}

/// Refuses a flat list item directly followed by a non-blank plain, indented or
/// lazy continuation line (R935-EXPORT3-03). The refusal points at that line.
fn validate_list_continuation(
    projection: &MarkdownProjection,
    raw_lines: &[SourceLineSlice<'_>],
    idx: usize,
) -> Result<(), ExportError> {
    let Some(next) = raw_lines.get(idx + 1) else {
        return Ok(());
    };
    if next.text.trim().is_empty() {
        return Ok(());
    }
    if matches!(
        projection.kind(idx + 1),
        LineKind::Plain | LineKind::PlainHardBreak | LineKind::IndentedCode
    ) {
        return Err(ExportError::UnsupportedConstruct {
            line: idx + 2,
            column: 1,
            byte_offset: next.byte_offset,
            construct: "list_continuation",
            reason: "list item continuation lines are not supported in the export profile"
                .to_string(),
        });
    }
    Ok(())
}

/// Counts actual scan work, not merely source offsets: restarted searches
/// must still observe expiry before another 4096 visited bytes.
struct LineDeadline {
    deadline: Instant,
    remaining: usize,
}

impl LineDeadline {
    fn step(&mut self) -> Result<(), ExportError> {
        self.remaining -= 1;
        if self.remaining == 0 {
            check_deadline(self.deadline)?;
            self.remaining = 4096;
        }
        Ok(())
    }
}

fn find_byte(
    bytes: &[u8],
    from: usize,
    needle: u8,
    work: &mut LineDeadline,
) -> Result<Option<usize>, ExportError> {
    for (i, byte) in bytes.iter().enumerate().skip(from) {
        work.step()?;
        if *byte == needle {
            return Ok(Some(i));
        }
    }
    Ok(None)
}

#[allow(clippy::too_many_lines)]
fn validate_inline_eligibility(
    line_text: &str,
    line_num: usize,
    line_offset: usize,
    deadline: Instant,
) -> Result<(), ExportError> {
    let mut work = LineDeadline {
        deadline,
        remaining: 4096,
    };
    let code_ranges = backtick_code_ranges(line_text, &mut work)?;
    let in_code = |pos: usize| {
        let next = code_ranges.partition_point(|r| r.start <= pos);
        next > 0 && pos < code_ranges[next - 1].end
    };

    for link in parse_links_in_line_checked(line_text, &mut || work.step())? {
        if !in_code(link.span.start) {
            if link.span.start > 0 && line_text.as_bytes()[link.span.start - 1] == b'!' {
                let col = link.span.start;
                return Err(ExportError::UnsupportedConstruct {
                    line: line_num,
                    column: col,
                    byte_offset: line_offset + col - 1,
                    construct: "image",
                    reason: "inline images are not supported in the first export profile"
                        .to_string(),
                });
            }
            let col = link.span.start + 1;
            return Err(ExportError::UnsupportedConstruct {
                line: line_num,
                column: col,
                byte_offset: line_offset + link.span.start,
                construct: "link",
                reason: "inline links are not supported in the first export profile".to_string(),
            });
        }
    }

    let bytes = line_text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        work.step()?;
        if in_code(i) {
            i += 1;
            continue;
        }
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'!' && bytes.get(i + 1) == Some(&b'[') {
            if let Some(close_bracket) = find_unescaped_byte(bytes, i + 2, b']', &mut work)? {
                if matches!(bytes.get(close_bracket + 1), Some(b'(' | b'[')) {
                    return Err(ExportError::UnsupportedConstruct {
                        line: line_num,
                        column: i + 1,
                        byte_offset: line_offset + i,
                        construct: "image",
                        reason: "inline images are not supported in the first export profile"
                            .to_string(),
                    });
                }
            }
        }
        if bytes[i] == b'[' {
            if let Some(close_bracket) = find_unescaped_byte(bytes, i + 1, b']', &mut work)? {
                if bytes.get(close_bracket + 1) == Some(&b'[')
                    && find_unescaped_byte(bytes, close_bracket + 2, b']', &mut work)?.is_some()
                {
                    return Err(ExportError::UnsupportedConstruct {
                        line: line_num,
                        column: i + 1,
                        byte_offset: line_offset + i,
                        construct: "link",
                        reason: "reference links are not supported in the first export profile"
                            .to_string(),
                    });
                }
            }
        }
        if bytes[i] == b'~' && bytes.get(i + 1) == Some(&b'~') {
            if let Some(close_tilde) = find_double_tilde(bytes, i + 2, &mut work)? {
                if close_tilde > i + 2 {
                    return Err(ExportError::UnsupportedConstruct {
                        line: line_num,
                        column: i + 1,
                        byte_offset: line_offset + i,
                        construct: "strikethrough",
                        reason:
                            "strikethrough formatting is not supported in the first export profile"
                                .to_string(),
                    });
                }
            }
        }
        if bytes[i] == b'<' {
            if let Some(close_angle) =
                find_byte(bytes, i + 1, b'>', &mut work)?.map(|at| at - i - 1)
            {
                let inner = &line_text[i + 1..i + 1 + close_angle];
                if is_autolink_inner(inner) {
                    return Err(ExportError::UnsupportedConstruct {
                        line: line_num,
                        column: i + 1,
                        byte_offset: line_offset + i,
                        construct: "link",
                        reason: "autolinks are not supported in the first export profile"
                            .to_string(),
                    });
                }
                if is_html_tag_or_comment_inner(inner) {
                    return Err(ExportError::UnsupportedConstruct {
                        line: line_num,
                        column: i + 1,
                        byte_offset: line_offset + i,
                        construct: "html",
                        reason:
                            "inline HTML tags and comments are not supported in the first export profile"
                                .to_string(),
                    });
                }
            }
        }
        i += 1;
    }

    Ok(())
}

fn backtick_code_ranges(
    line: &str,
    work: &mut LineDeadline,
) -> Result<Vec<Range<usize>>, ExportError> {
    let bytes = line.as_bytes();
    let mut ranges = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        work.step()?;
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'`' {
            let start = i;
            let mut ticks = 0usize;
            while i < bytes.len() && bytes[i] == b'`' {
                work.step()?;
                ticks += 1;
                i += 1;
            }
            let mut search = i;
            let mut closed = None;
            while search < bytes.len() {
                work.step()?;
                if bytes[search] == b'`' {
                    let close_start = search;
                    let mut close_ticks = 0usize;
                    while search < bytes.len() && bytes[search] == b'`' {
                        work.step()?;
                        close_ticks += 1;
                        search += 1;
                    }
                    if close_ticks == ticks {
                        closed = Some(close_start + close_ticks);
                        break;
                    }
                } else {
                    search += 1;
                }
            }
            if let Some(end) = closed {
                ranges.push(start..end);
                i = end;
            }
        } else {
            i += 1;
        }
    }
    Ok(ranges)
}

fn find_unescaped_byte(
    bytes: &[u8],
    mut idx: usize,
    needle: u8,
    work: &mut LineDeadline,
) -> Result<Option<usize>, ExportError> {
    while idx < bytes.len() {
        work.step()?;
        if bytes[idx] == b'\\' {
            idx += 2;
            continue;
        }
        if bytes[idx] == needle {
            return Ok(Some(idx));
        }
        idx += 1;
    }
    Ok(None)
}

fn find_double_tilde(
    bytes: &[u8],
    mut idx: usize,
    work: &mut LineDeadline,
) -> Result<Option<usize>, ExportError> {
    while idx + 1 < bytes.len() {
        work.step()?;
        if bytes[idx] == b'\\' {
            idx += 2;
            continue;
        }
        if bytes[idx] == b'~' && bytes[idx + 1] == b'~' {
            return Ok(Some(idx));
        }
        idx += 1;
    }
    Ok(None)
}

fn is_autolink_inner(inner: &str) -> bool {
    if inner.is_empty() || inner.bytes().any(|b| b <= b' ' || b == b'<' || b == b'>') {
        return false;
    }
    let lower = inner.to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || (inner.contains('@') && !inner.starts_with('/') && !inner.starts_with('!'))
}

fn is_html_tag_or_comment_inner(inner: &str) -> bool {
    if inner.starts_with("!--") || inner.starts_with('?') || inner.starts_with('!') {
        return true;
    }
    let tag = inner.strip_prefix('/').unwrap_or(inner);
    let Some(first) = tag.as_bytes().first() else {
        return false;
    };
    first.is_ascii_alphabetic()
}

fn glyph_style(glyph: &ProjectedGlyph, role: ExportBlockRole) -> ExportRunStyle {
    if role == ExportBlockRole::Code {
        return ExportRunStyle::default();
    }
    let heading_bold = matches!(role, ExportBlockRole::Heading(_));
    ExportRunStyle {
        bold: heading_bold || glyph.modifiers.bold,
        italic: glyph.modifiers.italic,
        inline_code: matches!(glyph.bg, Color::Indexed(CODE_BG_INDEX)),
    }
}

fn wrap_projected_glyphs(
    glyphs: &[ProjectedGlyph],
    role: ExportBlockRole,
    source_line: usize,
    wrap_columns: usize,
    hang: usize,
) -> Vec<ExportLine> {
    let visible: Vec<(char, ExportRunStyle)> = glyphs
        .iter()
        .filter(|g| g.columns > 0)
        .map(|g| (g.ch, glyph_style(g, role)))
        .collect();

    if visible.is_empty() {
        return vec![ExportLine {
            role,
            runs: Vec::new(),
            source_line,
            wrapped_continuation: false,
        }];
    }

    let first_step = wrap_columns.max(1);
    // Continuation rows of a list item begin with `hang` literal spaces and
    // carry that many fewer source characters (R935-EXPORT3-02).
    let hang = hang.min(first_step.saturating_sub(1));
    let next_step = first_step - hang;
    let mut chunks: Vec<&[(char, ExportRunStyle)]> = Vec::new();
    let (head, mut rest) = visible.split_at(first_step.min(visible.len()));
    chunks.push(head);
    while !rest.is_empty() {
        let (chunk, tail) = rest.split_at(next_step.min(rest.len()));
        chunks.push(chunk);
        rest = tail;
    }
    let mut out = Vec::new();
    for (chunk_idx, chunk) in chunks.into_iter().enumerate() {
        let mut runs: Vec<ExportRun> = Vec::new();
        if chunk_idx > 0 && hang > 0 {
            runs.push(ExportRun {
                text: " ".repeat(hang),
                style: ExportRunStyle::default(),
            });
        }
        for &(ch, style) in chunk {
            if let Some(last) = runs.last_mut() {
                if last.style == style {
                    last.text.push(ch);
                    continue;
                }
            }
            let mut text = String::with_capacity(chunk.len());
            text.push(ch);
            runs.push(ExportRun { text, style });
        }
        out.push(ExportLine {
            role,
            runs,
            source_line,
            wrapped_continuation: chunk_idx > 0,
        });
    }
    out
}

fn push_planned_line(
    pages: &mut Vec<ExportPage>,
    line: ExportLine,
    profile: ExportProfile,
    max_pages: usize,
) -> Result<(), ExportError> {
    let lines_per_page = profile.lines_per_page.max(1);
    let need_new_page = pages
        .last()
        .is_some_and(|page| page.lines.len() >= lines_per_page);
    if need_new_page {
        let next_page_num = pages.len() + 1;
        if next_page_num > max_pages {
            return Err(ExportError::TooManyPages {
                pages: next_page_num,
                limit: max_pages,
            });
        }
        pages.push(ExportPage {
            page_number: next_page_num,
            lines: Vec::with_capacity(lines_per_page),
        });
    }
    if let Some(last_page) = pages.last_mut() {
        last_page.lines.push(line);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

    // traceability: untraced - post-v1 R935 export slice (#664, R935-EXPORT-02 unfocused projection & styles)
    // mutant: project lines with revealed=true or drop bold/italic/inline-code run styles
    #[test]
    fn r935_core_plan_projects_headings_and_inline_styles_hiding_delimiters() {
        let source = concat!(
            "# Heading One\n",
            "## Heading *Two* with `code`\n",
            "### Heading Three ###\n",
            "#### Heading Four\n",
            "##### Heading Five\n",
            "###### Heading Six\n",
            "\n",
            "Plain paragraph with **bold**, *italic*, __strong__, _em_, and `inline_code`.\n",
        );
        let plan = build_export_plan(source.as_bytes()).expect("eligible markdown must plan");
        assert_eq!(plan.logical_lines, 8);
        assert_eq!(plan.pages.len(), 1);
        let lines = &plan.pages[0].lines;
        assert_eq!(lines.len(), 8);

        assert_eq!(lines[0].role, ExportBlockRole::Heading(1));
        assert_eq!(lines[0].visible_text(), "Heading One");
        assert!(lines[0].runs.iter().all(|r| r.style.bold));

        assert_eq!(lines[1].role, ExportBlockRole::Heading(2));
        assert_eq!(lines[1].visible_text(), "Heading Two with code");
        assert!(
            lines[1]
                .runs
                .iter()
                .any(|r| r.text == "Two" && r.style.bold && r.style.italic),
            "italic inside heading must preserve both bold and italic: {:?}",
            lines[1].runs
        );
        assert!(
            lines[1]
                .runs
                .iter()
                .any(|r| r.text == "code" && r.style.inline_code),
            "inline code inside heading must preserve inline_code: {:?}",
            lines[1].runs
        );

        assert_eq!(lines[2].role, ExportBlockRole::Heading(3));
        assert_eq!(lines[2].visible_text(), "Heading Three");
        assert_eq!(lines[3].role, ExportBlockRole::Heading(4));
        assert_eq!(lines[3].visible_text(), "Heading Four");
        assert_eq!(lines[4].role, ExportBlockRole::Heading(5));
        assert_eq!(lines[4].visible_text(), "Heading Five");
        assert_eq!(lines[5].role, ExportBlockRole::Heading(6));
        assert_eq!(lines[5].visible_text(), "Heading Six");

        assert_eq!(lines[6].role, ExportBlockRole::Blank);
        assert_eq!(lines[6].visible_text(), "");

        assert_eq!(lines[7].role, ExportBlockRole::Paragraph);
        assert_eq!(
            lines[7].visible_text(),
            "Plain paragraph with bold, italic, strong, em, and inline_code."
        );
        assert!(
            !lines[7].visible_text().contains('*')
                && !lines[7].visible_text().contains('`')
                && !lines[7].visible_text().contains("__"),
            "hidden markdown delimiters must not leak into projected runs"
        );
        assert!(lines[7]
            .runs
            .iter()
            .any(|r| r.text == "bold" && r.style.bold && !r.style.italic));
        assert!(lines[7]
            .runs
            .iter()
            .any(|r| r.text == "italic" && r.style.italic && !r.style.bold));
        assert!(lines[7]
            .runs
            .iter()
            .any(|r| r.text == "strong" && r.style.bold));
        assert!(lines[7]
            .runs
            .iter()
            .any(|r| r.text == "em" && r.style.italic));
        assert!(lines[7]
            .runs
            .iter()
            .any(|r| r.text == "inline_code" && r.style.inline_code));
    }

    // traceability: untraced - post-v1 R935 export slice (#664, R935-EXPORT-02 80/81 wrap and 60/61 page break)
    // mutant: truncate lines at 80 columns or fail to start a new page at line 61
    #[test]
    fn r935_core_plan_is_independent_of_focus_and_wraps_80_vs_81_and_paginates_60_vs_61() {
        let exact_80 = "A".repeat(80);
        let plan_80 = build_export_plan(exact_80.as_bytes()).expect("80 columns fits on one line");
        assert_eq!(plan_80.profile, ExportProfile::fixed_a4());
        assert_eq!(plan_80.pages.len(), 1);
        assert_eq!(plan_80.pages[0].lines.len(), 1);
        assert_eq!(plan_80.pages[0].lines[0].visible_text(), exact_80);
        assert!(!plan_80.pages[0].lines[0].wrapped_continuation);

        let line_81 = format!("{exact_80}Z");
        let plan_81 = build_export_plan(line_81.as_bytes()).expect("81st column wraps to line 2");
        assert_eq!(plan_81.pages.len(), 1);
        assert_eq!(plan_81.pages[0].lines.len(), 2);
        assert_eq!(plan_81.pages[0].lines[0].visible_text(), exact_80);
        assert!(!plan_81.pages[0].lines[0].wrapped_continuation);
        assert_eq!(plan_81.pages[0].lines[1].visible_text(), "Z");
        assert!(plan_81.pages[0].lines[1].wrapped_continuation);
        assert_eq!(plan_81.pages[0].lines[1].source_line, 1);

        let lines_60 = (1..=60)
            .map(|i| format!("Line number {i:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        let plan_60 = build_export_plan(lines_60.as_bytes()).expect("60 lines fit on 1 page");
        assert_eq!(plan_60.pages.len(), 1);
        assert_eq!(plan_60.pages[0].lines.len(), 60);

        let lines_61 = format!("{lines_60}\nLine number 61");
        let plan_61 = build_export_plan(lines_61.as_bytes()).expect("61st line starts page 2");
        assert_eq!(plan_61.pages.len(), 2);
        assert_eq!(plan_61.pages[0].page_number, 1);
        assert_eq!(plan_61.pages[0].lines.len(), 60);
        assert_eq!(plan_61.pages[1].page_number, 2);
        assert_eq!(plan_61.pages[1].lines.len(), 1);
        assert_eq!(plan_61.pages[1].lines[0].visible_text(), "Line number 61");

        // CRLF and LF produce identical plans.
        let crlf_61 = lines_61.replace('\n', "\r\n");
        let plan_crlf = build_export_plan(crlf_61.as_bytes()).expect("CRLF line endings supported");
        assert_eq!(plan_61, plan_crlf);
    }

    // traceability: untraced - post-v1 R935 export slice (#664, R935-EXPORT-03 unsupported content refusal)
    // mutant: silently strip or pass through unsupported markdown blocks, inline links, or non-ASCII bytes
    #[test]
    fn r935_core_plan_refuses_all_unsupported_characters_blocks_and_inline_constructs() {
        let cases: &[(&str, &str)] = &[
            ("Plain text with cafe\u{00e9}\n", "non-ASCII"),
            ("Line one\n\tTabbed line\n", "tab"),
            ("Bare CR\rhere\n", "carriage return"),
            ("Control\x07bell\n", "control character"),
            ("---\ntitle: front\n---\nBody\n", "front_matter"),
            ("  - nested item\n", "list_nested"),
            ("1. ordered item\n  2. nested\n", "list_nested"),
            ("  - [ ] nested task item\n", "list_nested"),
            (
                "| col1 | col2 |\n| --- | --- |\n| a_ | b |\n",
                "table_inline",
            ),
            ("![diagram](chart.png)\n", "image"),
            ("Inline ![icon](icon.png) in text\n", "image"),
            // The core scan classifies a first-line indent as plain text, not code.
            ("    indented_code_on_first_line();\n", "indented_code"),
            // Unsupported content after otherwise valid code still refuses the whole export.
            ("```\ncode\n```\n| a | `b` |\n| - | - |\n", "table_inline"),
            (
                "para\n\n    code\n\n- [x] task after code\nmore\n",
                "list_continuation",
            ),
            ("```\ncode\n```\n<div>raw html</div>\n", "html"),
            ("```\ncode\n```\nsee [x](http://example.com)\n", "link"),
            ("```\ncaf\u{e9}\n```\n", "non-ASCII"),
            ("```\ntab\there\n```\n", "tab"),
            ("<div>raw html block</div>\n", "html"),
            ("<!-- html comment -->\n", "html"),
            ("Inline <span>html</span> tag\n", "html"),
            ("See [example](https://example.com) link\n", "link"),
            ("Autolink <https://example.com> here\n", "link"),
            ("[ref]: https://example.com\n", "link_definition"),
            ("Ref [label][ref] use\n", "link"),
            ("> blockquote line\n> second\n", "blockquote_multiline"),
            (
                "---------------------------------------------------------------------------------\n",
                "thematic_break",
            ),
            ("Setext Heading\n==============\n", "setext_heading"),
            ("Hard break\\\nnext line\n", "hard_break"),
            ("Deleted ~~strikethrough~~ text\n", "strikethrough"),
        ];

        for &(input, expected_substring) in cases {
            let err = build_export_plan(input.as_bytes())
                .expect_err(&format!("input {input:?} must be refused"));
            let rendered = err.to_string();
            assert!(
                rendered.contains(expected_substring),
                "refusal {rendered:?} for {input:?} must mention {expected_substring:?}"
            );
            assert!(
                rendered.contains("line "),
                "refusal {rendered:?} must include source location"
            );
        }

        // Inert URL, plugin directive, and shell-looking payload in eligible plain/code text must succeed as data.
        let inert =
            "Visit https://example.com/path and `{{plugin:exec}}` or `$(rm -rf /)` safely.\n";
        let inert_plan = build_export_plan(inert.as_bytes()).expect("inert text data is eligible");
        assert_eq!(
            inert_plan.visible_lines(),
            vec!["Visit https://example.com/path and {{plugin:exec}} or $(rm -rf /) safely."]
        );
        let fit_break =
            build_export_plan(b"***\n").expect("<=80-column thematic break is eligible");
        assert_eq!(fit_break.visible_lines(), vec!["***"]);
        let task_plan =
            build_export_plan(b"para\n\n    code\n\n- [ ] task item\n- [x] task after code\n")
                .expect("flat task list items are eligible");
        assert_eq!(
            task_plan.visible_lines(),
            vec![
                "para",
                "",
                "    code",
                "",
                "- [ ] task item",
                "- [x] task after code"
            ]
        );
    }

    // traceability: untraced - post-v1 R935 export slice (#664, R935-EXPORT-11 exact N and N+1 budgets)
    // mutant: allow N+1 source bytes, logical lines, or pages or ignore expired worker deadline
    #[test]
    fn r935_core_plan_enforces_exact_n_and_n_plus_1_source_line_page_and_deadline_budgets() {
        // 1. Source bytes: 65,536 (N) vs 65,537 (N + 1)
        // Build 65,536 bytes across <= 3,840 lines so page count <= 64.
        // 1,024 lines of 64 bytes each (63 'a' + '\n') = 65,536 bytes, 1,024 lines (18 pages).
        let line_64 = format!("{}\n", "a".repeat(63));
        let source_exact = line_64.repeat(1024);
        assert_eq!(source_exact.len(), MAX_EXPORT_SOURCE_BYTES);
        let plan_source_n =
            build_export_plan(source_exact.as_bytes()).expect("exact 64 KiB source must pass");
        assert_eq!(plan_source_n.logical_lines, 1024);

        let mut source_plus_one = source_exact;
        source_plus_one.push('x');
        assert_eq!(source_plus_one.len(), MAX_EXPORT_SOURCE_BYTES + 1);
        assert_eq!(
            build_export_plan(source_plus_one.as_bytes()),
            Err(ExportError::SourceTooLarge {
                bytes: MAX_EXPORT_SOURCE_BYTES + 1,
                limit: MAX_EXPORT_SOURCE_BYTES,
            })
        );

        // 2. Logical lines: 4,096 (N) vs 4,097 (N + 1)
        // Isolate logical-line budget from the 64-page cap via ExportLimits { max_pages: 128, .. }
        // per Gherkin ("direct plan/encoder budget fixtures isolate otherwise unreachable combinations").
        let isolated_line_limits = ExportLimits {
            max_pages: 128,
            ..ExportLimits::default()
        };
        let lines_4096 = "x\n".repeat(MAX_EXPORT_LOGICAL_LINES);
        let plan_lines_n = build_export_plan_with_limits(
            lines_4096.as_bytes(),
            isolated_line_limits,
            Instant::now() + EXPORT_WORKER_BUDGET,
        )
        .expect("exact 4,096 logical lines must pass");
        assert_eq!(plan_lines_n.logical_lines, MAX_EXPORT_LOGICAL_LINES);

        let lines_4097 = "x\n".repeat(MAX_EXPORT_LOGICAL_LINES + 1);
        assert_eq!(
            build_export_plan_with_limits(
                lines_4097.as_bytes(),
                isolated_line_limits,
                Instant::now() + EXPORT_WORKER_BUDGET,
            ),
            Err(ExportError::TooManyLogicalLines {
                lines: MAX_EXPORT_LOGICAL_LINES + 1,
                limit: MAX_EXPORT_LOGICAL_LINES,
            })
        );
        // Under default limits, 4,097 logical lines also fails at the logical-line check before pagination.
        assert_eq!(
            build_export_plan(lines_4097.as_bytes()),
            Err(ExportError::TooManyLogicalLines {
                lines: MAX_EXPORT_LOGICAL_LINES + 1,
                limit: MAX_EXPORT_LOGICAL_LINES,
            })
        );

        // 3. Planned pages: 64 (N = 3,840 lines) vs 65 (N + 1 = 3,841 lines)
        let lines_3840 = "p\n".repeat(MAX_EXPORT_PAGES * LINES_PER_PAGE);
        let plan_pages_n =
            build_export_plan(lines_3840.as_bytes()).expect("exact 64 pages must pass");
        assert_eq!(plan_pages_n.pages.len(), MAX_EXPORT_PAGES);

        let lines_3841 = "p\n".repeat(MAX_EXPORT_PAGES * LINES_PER_PAGE + 1);
        assert_eq!(
            build_export_plan(lines_3841.as_bytes()),
            Err(ExportError::TooManyPages {
                pages: MAX_EXPORT_PAGES + 1,
                limit: MAX_EXPORT_PAGES,
            })
        );

        // 4. Worker deadline: active budget (N) vs expired deadline (N + 1)
        let expired = Instant::now()
            .checked_sub(Duration::from_millis(1))
            .unwrap();
        assert_eq!(
            build_export_plan_with_deadline(b"Hello\n", expired),
            Err(ExportError::DeadlineExceeded)
        );
    }

    // traceability: untraced - post-v1 R935 export slice 2 (#671, R935-EXPORT2-01/02 literal code rows)
    // mutant: trim code rows, hide blank code rows, or print raw fence markers instead of the projected label
    #[test]
    fn r935_export2_core_plan_keeps_literal_code_rows_labels_and_blank_rows() {
        let source = concat!(
            "# Title\n",
            "\n",
            "```rust\n",
            "fn main() {\n",
            "    let s = \"a  \";  \n",
            "\n",
            "}\n",
            "```\n",
            "\n",
            "Text\n",
            "\n",
            "    indented  \n",
            "    more **x** `y`\n",
            "\n",
            "```\n",
            "bare\n",
            "```\n",
        );
        let plan = build_export_plan(source.as_bytes()).expect("code blocks are eligible");
        assert_eq!(
            plan.visible_lines(),
            vec![
                "Title",
                "",
                "rust",
                "fn main() {",
                "    let s = \"a  \";  ",
                "",
                "}",
                "",
                "Text",
                "",
                "    indented  ",
                "    more **x** `y`",
                "",
                "bare",
            ]
        );
    }

    fn code_lines(plan: &ExportPlan) -> Vec<(ExportBlockRole, bool, String)> {
        plan.pages
            .iter()
            .flat_map(|page| page.lines.iter())
            .map(|l| (l.role, l.wrapped_continuation, l.visible_text()))
            .collect()
    }

    // traceability: untraced - post-v1 R935 export slice 2 (#671, R935-EXPORT2-02 code role on every code row)
    // mutant: plan fenced or indented code rows with Paragraph role, or give the fence label a non-code role
    #[test]
    fn r935_export2_core_plan_assigns_code_role_to_code_rows_and_labels_only() {
        let source = "para\n\n```py\nx = 1\n\n```\n\n    ind\n\nafter\n";
        let plan = build_export_plan(source.as_bytes()).expect("eligible");
        let got: Vec<(ExportBlockRole, String)> = code_lines(&plan)
            .into_iter()
            .map(|(r, _, t)| (r, t))
            .collect();
        let code = ExportBlockRole::Code;
        assert_eq!(
            got,
            vec![
                (ExportBlockRole::Paragraph, "para".to_string()),
                (ExportBlockRole::Blank, String::new()),
                (code, "py".to_string()),
                (code, "x = 1".to_string()),
                (code, String::new()),
                (ExportBlockRole::Blank, String::new()),
                (code, "    ind".to_string()),
                (ExportBlockRole::Blank, String::new()),
                (ExportBlockRole::Paragraph, "after".to_string()),
            ]
        );
        assert!(plan
            .pages
            .iter()
            .flat_map(|p| &p.lines)
            .filter(|l| l.role == code)
            .all(|l| l.runs.iter().all(|r| r.style == ExportRunStyle::default())));
    }

    // traceability: untraced - post-v1 R935 export slice 2 (#671, R935-EXPORT2-03 80/81 columns and 60/61 rows)
    // mutant: trim wrap-boundary spaces, drop the code role on continuations, or start the next page at row 62
    #[test]
    fn r935_export2_core_plan_wraps_code_at_80_81_and_pages_at_60_61_keeping_role_and_spaces() {
        let c79s = format!("{} ", "a".repeat(79));
        let c80 = "b".repeat(80);
        let c81 = format!("{c80}Z");
        let spaces = format!("{}tail", " ".repeat(80));
        let source = format!("```\n{c79s}\n{c80}\n{c81}\n{spaces}\n```\n");
        let plan = build_export_plan(source.as_bytes()).expect("eligible");
        let code = ExportBlockRole::Code;
        assert_eq!(
            code_lines(&plan),
            vec![
                (code, false, c79s),
                (code, false, c80.clone()),
                (code, false, c80),
                (code, true, "Z".to_string()),
                (code, false, " ".repeat(80)),
                (code, true, "tail".to_string()),
            ]
        );

        // 62 code rows (one blank): rows 1..=60 on page 1, row 61 starts page 2, no repeated label.
        let mut block = String::from("```\n");
        for i in 1..=62 {
            if i == 30 {
                block.push('\n');
            } else {
                let _ = writeln!(block, "row {i:02}");
            }
        }
        block.push_str("```\n");
        let plan = build_export_plan(block.as_bytes()).expect("eligible");
        assert_eq!(plan.pages.len(), 2);
        assert_eq!(plan.pages[0].lines.len(), 60);
        assert_eq!(plan.pages[1].lines.len(), 2);
        assert_eq!(plan.pages[0].lines[29].visible_text(), "");
        assert_eq!(plan.pages[0].lines[59].visible_text(), "row 60");
        assert_eq!(plan.pages[1].lines[0].visible_text(), "row 61");
        assert_eq!(plan.pages[1].lines[1].visible_text(), "row 62");
        assert!(plan
            .pages
            .iter()
            .flat_map(|p| &p.lines)
            .all(|l| l.role == code));
    }

    // traceability: untraced - post-v1 R935 export slice 2 (#671, R935-EXPORT2-01/02 literal data and EOF classification)
    // mutant: run the inline eligibility scan inside code, or drop an unclosed fence tail or an offscreen final code row
    #[test]
    fn r935_export2_core_plan_treats_code_punctuation_as_data_and_keeps_eof_code() {
        let literal = [
            "<div class=\"x\">&amp;</div>",
            "<!-- c -->",
            "https://e.com/a_b?x=1&y=2",
            "[x](http://e.com) ![i](p.png) [r][ref]",
            "**b** *i* ~~s~~ `k` \\ \\",
            "$(rm -rf /) {{plugin:exec}}  ",
            "  trailing and leading  ",
        ];
        let fenced = format!("```\n{}\n```\n", literal.join("\n"));
        let plan = build_export_plan(fenced.as_bytes()).expect("fenced literal code");
        assert_eq!(plan.visible_lines(), literal);

        let indented = format!("intro\n\n    {}\n", literal[0]);
        let plan = build_export_plan(indented.as_bytes()).expect("indented literal code");
        assert_eq!(
            plan.visible_lines(),
            vec![
                "intro".to_string(),
                String::new(),
                format!("    {}", literal[0])
            ]
        );

        // Unclosed fence keeps everything through EOF, after 70 offscreen rows.
        let mut open = String::from("```sh\n");
        for i in 0..70 {
            let _ = writeln!(open, "l{i}");
        }
        open.push_str("<last> & (x)");
        let plan = build_export_plan(open.as_bytes()).expect("unclosed fence");
        let lines = plan.visible_lines();
        assert_eq!(lines.len(), 72);
        assert_eq!(lines[0], "sh");
        assert_eq!(lines[71], "<last> & (x)");
        assert_eq!(plan.pages.len(), 2);

        // Outside code the same text still refuses (code context changes eligibility only).
        for outside in ["<div>x</div>\n", "see [x](http://e.com)\n", "a ~~s~~ b\n"] {
            assert!(build_export_plan(outside.as_bytes()).is_err(), "{outside}");
        }
    }

    // traceability: untraced - post-v1 R935 export slice 2 (#671, R935-EXPORT2-03/05 inherited budgets with code)
    // mutant: skip the page, logical-line, source-byte or deadline check for code rows
    #[test]
    fn r935_export2_core_plan_enforces_inherited_budgets_for_code_rows() {
        // Pages: 3,840 code rows (N) vs 3,841 (N + 1).
        let pages_n = format!(
            "```\n{}```\n",
            "c\n".repeat(MAX_EXPORT_PAGES * LINES_PER_PAGE)
        );
        assert_eq!(
            build_export_plan(pages_n.as_bytes())
                .expect("exact pages")
                .pages
                .len(),
            MAX_EXPORT_PAGES
        );
        let pages_over = format!(
            "```\n{}```\n",
            "c\n".repeat(MAX_EXPORT_PAGES * LINES_PER_PAGE + 1)
        );
        assert_eq!(
            build_export_plan(pages_over.as_bytes()),
            Err(ExportError::TooManyPages {
                pages: MAX_EXPORT_PAGES + 1,
                limit: MAX_EXPORT_PAGES,
            })
        );

        // Wrapping counts: 3,839 short rows plus one 80-column row fill 64 pages exactly;
        // the same final row at 81 columns wraps to a 3,841st row and is refused.
        let short = "c\n".repeat(MAX_EXPORT_PAGES * LINES_PER_PAGE - 1);
        let wrap_n = format!("```\n{short}{}\n```\n", "w".repeat(80));
        assert_eq!(
            build_export_plan(wrap_n.as_bytes())
                .expect("exact wrapped pages")
                .pages
                .len(),
            MAX_EXPORT_PAGES
        );
        let wrap_over = format!("```\n{short}{}\n```\n", "w".repeat(81));
        assert_eq!(
            build_export_plan(wrap_over.as_bytes()),
            Err(ExportError::TooManyPages {
                pages: MAX_EXPORT_PAGES + 1,
                limit: MAX_EXPORT_PAGES,
            })
        );

        // Logical lines: fence + 4,094 code rows + fence = 4,096 (N) vs 4,097 (N + 1), pages isolated.
        let limits = ExportLimits {
            max_pages: 128,
            ..ExportLimits::default()
        };
        let lines_n = format!("```\n{}```\n", "c\n".repeat(MAX_EXPORT_LOGICAL_LINES - 2));
        assert_eq!(
            build_export_plan_with_limits(
                lines_n.as_bytes(),
                limits,
                Instant::now() + EXPORT_WORKER_BUDGET
            )
            .expect("exact lines")
            .logical_lines,
            MAX_EXPORT_LOGICAL_LINES
        );
        let lines_over = format!("```\n{}```\n", "c\n".repeat(MAX_EXPORT_LOGICAL_LINES - 1));
        assert_eq!(
            build_export_plan_with_limits(
                lines_over.as_bytes(),
                limits,
                Instant::now() + EXPORT_WORKER_BUDGET
            ),
            Err(ExportError::TooManyLogicalLines {
                lines: MAX_EXPORT_LOGICAL_LINES + 1,
                limit: MAX_EXPORT_LOGICAL_LINES,
            })
        );

        // Source bytes: exactly 64 KiB of code (N) vs one more byte (N + 1).
        let mut bytes = format!("```\n{}", format!("{}\n", "a".repeat(63)).repeat(1_023));
        bytes.push_str("```\n");
        let pad = MAX_EXPORT_SOURCE_BYTES - bytes.len();
        bytes.push_str(&"b".repeat(pad));
        assert_eq!(bytes.len(), MAX_EXPORT_SOURCE_BYTES);
        assert!(build_export_plan(bytes.as_bytes()).is_ok());
        bytes.push('b');
        assert!(matches!(
            build_export_plan(bytes.as_bytes()),
            Err(ExportError::SourceTooLarge { .. })
        ));

        // Deadline.
        let expired = Instant::now()
            .checked_sub(Duration::from_millis(1))
            .unwrap();
        assert_eq!(
            build_export_plan_with_deadline(b"```\ncode\n```\n", expired),
            Err(ExportError::DeadlineExceeded)
        );
    }

    fn list_rows(plan: &ExportPlan) -> Vec<(ExportBlockRole, usize, bool, String)> {
        plan.pages
            .iter()
            .flat_map(|page| page.lines.iter())
            .map(|l| {
                (
                    l.role,
                    l.source_line,
                    l.wrapped_continuation,
                    l.visible_text(),
                )
            })
            .collect()
    }

    fn refusal(source: &str) -> (usize, usize, usize, &'static str) {
        match build_export_plan(source.as_bytes()) {
            Err(ExportError::UnsupportedConstruct {
                line,
                column,
                byte_offset,
                construct,
                ..
            }) => (line, column, byte_offset, construct),
            other => panic!("{source:?} must be refused as a construct, got {other:?}"),
        }
    }

    // traceability: untraced - post-v1 R935 export slice 3 (#671, R935-EXPORT3-01) flat items keep their marker text
    // mutant: recompute ordered numbers, substitute a bullet glyph, or drop the ListItem role
    #[test]
    fn export_plan_flat_bullets_and_ordered_items_keep_marker_text() {
        let source = concat!(
            "# Shopping\n",
            "- apple\n",
            "* pear\n",
            "+ fig\n",
            "3. pear\n",
            "7) plum\n",
            "123456789. nine digits\n",
            "\n",
            "1234567890. ten digits\n",
        );
        let plan = build_export_plan(source.as_bytes()).expect("flat lists eligible");
        let item = ExportBlockRole::ListItem;
        let got: Vec<(ExportBlockRole, String)> = list_rows(&plan)
            .into_iter()
            .map(|(r, _, _, t)| (r, t))
            .collect();
        assert_eq!(
            got,
            vec![
                (ExportBlockRole::Heading(1), "Shopping".to_string()),
                (item, "- apple".to_string()),
                (item, "* pear".to_string()),
                (item, "+ fig".to_string()),
                (item, "3. pear".to_string()),
                (item, "7) plum".to_string()),
                (item, "123456789. nine digits".to_string()),
                (ExportBlockRole::Blank, String::new()),
                // Ten digits is not a marker: plain paragraph text per the core scan.
                (
                    ExportBlockRole::Paragraph,
                    "1234567890. ten digits".to_string()
                ),
            ]
        );
        assert!(plan.visible_lines().iter().all(|l| l.is_ascii()));
    }

    // traceability: untraced - post-v1 R935 export slice 3 (#671, R935-EXPORT3-01) order, source lines, blank separation, inline styles, fences
    // mutant: renumber source lines, drop the blank row between items, or restyle inline runs in items
    #[test]
    fn export_plan_list_items_keep_source_line_order_and_numbers() {
        let source = "- one\n\n- **two** and `x`\n\n9. nine\n```\n- literal\n  - kept\n```\n";
        let plan = build_export_plan(source.as_bytes()).expect("eligible");
        let item = ExportBlockRole::ListItem;
        let code = ExportBlockRole::Code;
        assert_eq!(
            list_rows(&plan),
            vec![
                (item, 1, false, "- one".to_string()),
                (ExportBlockRole::Blank, 2, false, String::new()),
                (item, 3, false, "- two and x".to_string()),
                (ExportBlockRole::Blank, 4, false, String::new()),
                (item, 5, false, "9. nine".to_string()),
                (code, 7, false, "- literal".to_string()),
                (code, 8, false, "  - kept".to_string()),
            ]
        );
        let styled = &plan.pages[0].lines[2];
        let bold: Vec<&str> = styled
            .runs
            .iter()
            .filter(|r| r.style.bold)
            .map(|r| r.text.as_str())
            .collect();
        let code_runs: Vec<&str> = styled
            .runs
            .iter()
            .filter(|r| r.style.inline_code)
            .map(|r| r.text.as_str())
            .collect();
        assert_eq!(bold, vec!["two"]);
        assert_eq!(code_runs, vec!["x"]);
        // The marker run itself is plain.
        assert_eq!(styled.runs[0].text, "- ");
        assert_eq!(styled.runs[0].style, ExportRunStyle::default());
    }

    // traceability: untraced - post-v1 R935 export slice 3 (#671, R935-EXPORT3-02) hanging indent and 80/81 column edge
    // mutant: drop the hanging indent, indent by a fixed width, or let a continuation row exceed 80 columns
    #[test]
    fn export_plan_long_list_item_wraps_with_hanging_indent_within_80_columns() {
        let long = format!("- {}", "a".repeat(198));
        let plan = build_export_plan(format!("{long}\n").as_bytes()).expect("eligible");
        let rows = list_rows(&plan);
        let lens: Vec<usize> = rows.iter().map(|r| r.3.len()).collect();
        assert_eq!(lens, vec![80, 80, 44]);
        assert!(!rows[0].2);
        for row in &rows[1..] {
            assert_eq!(row.0, ExportBlockRole::ListItem);
            assert!(row.2, "continuation flag");
            assert_eq!(row.1, 1);
            assert!(row.3.starts_with("  a"), "{:?}", row.3);
        }
        let rejoined: String = rows
            .iter()
            .enumerate()
            .map(|(i, r)| {
                if i == 0 {
                    r.3.clone()
                } else {
                    r.3[2..].to_string()
                }
            })
            .collect();
        assert_eq!(rejoined, long);

        // 80 columns fits one row; 81 wraps its last character with the hang.
        let c80 = format!("- {}", "b".repeat(78));
        let c81 = format!("{c80}Z");
        assert_eq!(
            list_rows(&build_export_plan(format!("{c80}\n").as_bytes()).unwrap()).len(),
            1
        );
        let rows = list_rows(&build_export_plan(format!("{c81}\n").as_bytes()).unwrap());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].3, c80);
        assert_eq!(rows[1].3, "  Z");

        // A wider marker hangs by its own length: "12. " is 4 columns.
        let wide = format!("12. {}", "c".repeat(80));
        let rows = list_rows(&build_export_plan(format!("{wide}\n").as_bytes()).unwrap());
        assert_eq!(rows[0].3.len(), 80);
        assert_eq!(rows[1].3, "    cccc");
        // Widest marker: 9 digits, delimiter, space = 11, so continuations hold 69 characters.
        let widest = format!("123456789. {}", "d".repeat(139));
        let rows = list_rows(&build_export_plan(format!("{widest}\n").as_bytes()).unwrap());
        assert_eq!(
            rows.iter().map(|r| r.3.len()).collect::<Vec<_>>(),
            vec![80, 80, 12]
        );
        assert!(rows[1].3.starts_with("           d"));
    }

    // traceability: untraced - post-v1 R935 export slice 3 (#671, R935-EXPORT3-03) nested items refuse at the item
    // mutant: let an indented item through or report the wrong tag/position
    #[test]
    fn export_plan_refuses_nested_list_with_position() {
        assert_eq!(refusal("- a\n  - b\n"), (2, 3, 6, "list_nested"));
        assert_eq!(refusal("- a\n   1. deep\n"), (2, 4, 7, "list_nested"));
        assert_eq!(refusal("  - [ ] nested\n"), (1, 3, 2, "list_nested"));
        // The first offender wins even when a later line is also unsupported.
        assert_eq!(
            refusal("- a\n  * b\n- [ ] [c](d)\n"),
            (2, 3, 6, "list_nested")
        );
    }

    // traceability: untraced - r1052-671-export-task-list-items (#671, R1052-671-TASK-01/02/05 flat task items accepted as literal ASCII ListItem rows)
    // mutant: keep refusing `[X]`, strip the checkbox from the row text, or emit a non-ASCII ballot-box glyph
    #[test]
    fn r1052_671_task_01_02_05_core_plan_accepts_flat_task_list_items_as_literal_ascii_rows() {
        let gherkin = "- [ ] todo\n- [x] done\n1. [X] numbered\n";
        let gherkin_plan = build_export_plan(gherkin.as_bytes()).expect("flat task items eligible");
        let item = ExportBlockRole::ListItem;
        assert_eq!(
            list_rows(&gherkin_plan),
            vec![
                (item, 1, false, "- [ ] todo".to_string()),
                (item, 2, false, "- [x] done".to_string()),
                (item, 3, false, "1. [X] numbered".to_string()),
            ]
        );
        assert!(gherkin_plan.visible_lines().iter().all(|l| l.is_ascii()));

        // All checkbox spellings (`[ ] `, `[x] `, `[X] `), all marker kinds (`-`, `*`, `+`, `1.`, `9)`),
        // checkbox-only items (`- [ ] `), items after a paragraph and after a code fence, and lookalikes.
        let rich = concat!(
            "Opening paragraph\n",
            "- [ ] dash unchecked\n",
            "* [x] star lower checked\n",
            "+ [X] plus upper checked\n",
            "1. [ ] ordered dot\n",
            "9) [x] ordered paren\n",
            "- [ ] \n",
            "* [x] **bold** and *italic* and `code`\n",
            "```\n",
            "- [ ] fenced literal\n",
            "```\n",
            "- [X] right after fence\n",
            "\n",
            "Paragraph before indented code\n",
            "\n",
            "    indented code\n",
            "\n",
            "+ [ ] after indented code\n",
            "- [y] maybe\n",
            "- [] none\n",
            "- [x]done\n",
        );
        let plan = build_export_plan(rich.as_bytes()).expect("rich task list plan");
        assert_eq!(
            list_rows(&plan),
            vec![
                (
                    ExportBlockRole::Paragraph,
                    1,
                    false,
                    "Opening paragraph".to_string()
                ),
                (item, 2, false, "- [ ] dash unchecked".to_string()),
                (item, 3, false, "* [x] star lower checked".to_string()),
                (item, 4, false, "+ [X] plus upper checked".to_string()),
                (item, 5, false, "1. [ ] ordered dot".to_string()),
                (item, 6, false, "9) [x] ordered paren".to_string()),
                (item, 7, false, "- [ ] ".to_string()),
                (item, 8, false, "* [x] bold and italic and code".to_string()),
                (
                    ExportBlockRole::Code,
                    10,
                    false,
                    "- [ ] fenced literal".to_string()
                ),
                (item, 12, false, "- [X] right after fence".to_string()),
                (ExportBlockRole::Blank, 13, false, String::new()),
                (
                    ExportBlockRole::Paragraph,
                    14,
                    false,
                    "Paragraph before indented code".to_string()
                ),
                (ExportBlockRole::Blank, 15, false, String::new()),
                (
                    ExportBlockRole::Code,
                    16,
                    false,
                    "    indented code".to_string()
                ),
                (ExportBlockRole::Blank, 17, false, String::new()),
                (item, 18, false, "+ [ ] after indented code".to_string()),
                (item, 19, false, "- [y] maybe".to_string()),
                (item, 20, false, "- [] none".to_string()),
                (item, 21, false, "- [x]done".to_string()),
            ]
        );
        for line in plan.visible_lines() {
            assert!(line.is_ascii(), "non-ASCII in {line:?}");
            assert!(!line.contains('\u{2610}') && !line.contains('\u{2611}'));
        }
        let styled = &plan.pages[0].lines[7];
        assert_eq!(styled.runs[0].text, "* [x] ");
        assert_eq!(styled.runs[0].style, ExportRunStyle::default());
        assert!(styled.runs.iter().any(|r| r.style.bold && r.text == "bold"));
        assert!(styled
            .runs
            .iter()
            .any(|r| r.style.italic && r.text == "italic"));
        assert!(styled
            .runs
            .iter()
            .any(|r| r.style.inline_code && r.text == "code"));
    }

    // traceability: untraced - r1052-671-export-task-list-items (#671, R1052-671-TASK-02 wrapped task items hang by marker length)
    // mutant: change the hang width for task items (e.g. marker_len + 4) or move checkbox text off the first row
    #[test]
    fn r1052_671_task_02_core_plan_wraps_long_task_items_with_marker_length_hang() {
        // 80 columns (`- [ ] ` is 6 bytes + 74 'a' = 80) fits on one row; 81 wraps with 2-space marker hang.
        let c80 = format!("- [ ] {}", "a".repeat(74));
        assert_eq!(c80.len(), WRAP_COLUMNS);
        let c81 = format!("{c80}Z");
        let rows_80 = list_rows(&build_export_plan(format!("{c80}\n").as_bytes()).unwrap());
        assert_eq!(
            rows_80,
            vec![(ExportBlockRole::ListItem, 1, false, c80.clone())]
        );
        let rows_81 = list_rows(&build_export_plan(format!("{c81}\n").as_bytes()).unwrap());
        assert_eq!(
            rows_81,
            vec![
                (ExportBlockRole::ListItem, 1, false, c80),
                (ExportBlockRole::ListItem, 1, true, "  Z".to_string()),
            ]
        );

        // Ordered marker `"12. [x] "`: marker_len is 4 (`"12. "`), so continuation hangs by 4 spaces, not 8.
        let ord80 = format!("12. [x] {}", "b".repeat(72));
        assert_eq!(ord80.len(), WRAP_COLUMNS);
        let ord81 = format!("{ord80}W");
        let ord_rows = list_rows(&build_export_plan(format!("{ord81}\n").as_bytes()).unwrap());
        assert_eq!(
            ord_rows,
            vec![
                (ExportBlockRole::ListItem, 1, false, ord80),
                (ExportBlockRole::ListItem, 1, true, "    W".to_string()),
            ]
        );

        // Multi-wrap task item keeps `[X] ` on row 0 and hangs rows 1.. by marker_len (2).
        let multi = format!("* [X] {}", "c".repeat(194));
        let multi_rows = list_rows(&build_export_plan(format!("{multi}\n").as_bytes()).unwrap());
        assert_eq!(
            multi_rows.iter().map(|r| r.3.len()).collect::<Vec<_>>(),
            vec![80, 80, 44]
        );
        assert!(multi_rows[0].3.starts_with("* [X] c"));
        assert!(!multi_rows[0].2);
        for cont in &multi_rows[1..] {
            assert_eq!(cont.0, ExportBlockRole::ListItem);
            assert_eq!(cont.1, 1);
            assert!(cont.2);
            assert!(cont.3.starts_with("  c"), "{:?}", cont.3);
        }
    }

    // traceability: untraced - r1052-671-export-task-list-items (#671, R1052-671-TASK-03/04/05 nested, continued, and inline-unsupported task items refuse)
    // mutant: accept a nested task item, accept a continuation line after a task item, or skip the inline check after the checkbox
    #[test]
    fn r1052_671_task_03_04_05_core_plan_refuses_nested_continued_and_inline_unsupported_task_items(
    ) {
        // R1052-671-TASK-03: nested and continued task items still refuse with list_nested and list_continuation.
        assert_eq!(refusal("  - [ ] nested\n"), (1, 3, 2, "list_nested"));
        assert_eq!(refusal(" * [x] nested_star\n"), (1, 2, 1, "list_nested"));
        assert_eq!(
            refusal("- [ ] top\n   1. [X] deep\n"),
            (2, 4, 13, "list_nested")
        );
        assert_eq!(refusal("- [ ] a\nmore\n"), (2, 1, 8, "list_continuation"));
        assert_eq!(
            refusal("- [x] a\n  indented\n"),
            (2, 1, 8, "list_continuation")
        );
        assert_eq!(
            refusal("1. [X] a\n    deeper\n"),
            (2, 1, 9, "list_continuation")
        );

        // R1052-671-TASK-04: unsupported inline constructs after the checkbox refuse at the construct's position.
        assert_eq!(refusal("- [ ] see [a](b)\n"), (1, 11, 10, "link"));
        assert_eq!(refusal("- [x] ref [a][b]\n"), (1, 11, 10, "link"));
        assert_eq!(refusal("- [X] <https://example.com>\n"), (1, 7, 6, "link"));
        assert_eq!(refusal("- [x] ![i](j)\n"), (1, 7, 6, "image"));
        assert_eq!(refusal("* [X] <span>h</span>\n"), (1, 7, 6, "html"));
        assert_eq!(refusal("+ [ ] <!-- c -->\n"), (1, 7, 6, "html"));
        assert_eq!(refusal("1. [ ] ~~del~~\n"), (1, 8, 7, "strikethrough"));
        assert_eq!(
            refusal("- [ ] ok\n\nhard\\\nnext\n"),
            (3, 5, 14, "hard_break")
        );
    }

    // traceability: untraced - post-v1 R935 export slice 3 (#671, R935-EXPORT3-03) continuation lines refuse at the continuation
    // mutant: accept a plain, indented or lazy line after an item, or refuse a blank-separated paragraph
    #[test]
    fn export_plan_refuses_list_continuation_line() {
        assert_eq!(refusal("- item\ntext\n"), (2, 1, 7, "list_continuation"));
        assert_eq!(refusal("- item\n  more\n"), (2, 1, 7, "list_continuation"));
        assert_eq!(
            refusal("1. a\n2. b\nlazy\n"),
            (3, 1, 10, "list_continuation")
        );
        assert_eq!(
            refusal("- item\n    deeper\n"),
            (2, 1, 7, "list_continuation")
        );
        // A blank line, heading, fence or another item may follow; a paragraph after a blank is fine.
        for ok in [
            "- a\n\ntext\n",
            "- a\n# H\n",
            "- a\n```\nx\n```\n",
            "- a\n- b\n",
        ] {
            let plan = build_export_plan(ok.as_bytes());
            assert!(plan.is_ok(), "{ok:?} {plan:?}");
        }
    }

    // traceability: untraced - post-v1 R935 export slice 3 (#671, R935-EXPORT3-03 / PV-EXRULE-01..03) thematic breaks stay breaks, not list items
    // mutant: classify a spaced dash/star run as a list item or list continuation
    #[test]
    fn export_plan_thematic_break_dash_run_is_not_a_list() {
        let dash = build_export_plan(b"- - -\n").expect("spaced dash thematic break");
        assert_eq!(
            list_rows(&dash),
            vec![(ExportBlockRole::Paragraph, 1, false, "- - -".to_string())]
        );
        let after_item = build_export_plan(b"- a\n* * *\n").expect("break after list item");
        assert_eq!(
            list_rows(&after_item),
            vec![
                (ExportBlockRole::ListItem, 1, false, "- a".to_string()),
                (ExportBlockRole::Paragraph, 2, false, "* * *".to_string()),
            ]
        );
        let over_wide = format!("{}-\n", "- ".repeat(40));
        assert_eq!(refusal(&over_wide), (1, 81, 80, "thematic_break"));
    }

    // traceability: untraced - post-v1 R935 export slice 3 (#671, R935-EXPORT3-05) inherited limits with list rows
    // mutant: skip the page, line or deadline check for list rows, or move a limit by one
    #[test]
    fn export_plan_list_heavy_snapshot_respects_page_and_line_limits() {
        let full = "- x\n".repeat(MAX_EXPORT_PAGES * LINES_PER_PAGE);
        let plan = build_export_plan(full.as_bytes()).expect("exact pages");
        assert_eq!(plan.pages.len(), MAX_EXPORT_PAGES);
        let over = "- x\n".repeat(MAX_EXPORT_PAGES * LINES_PER_PAGE + 1);
        assert_eq!(
            build_export_plan(over.as_bytes()),
            Err(ExportError::TooManyPages {
                pages: MAX_EXPORT_PAGES + 1,
                limit: MAX_EXPORT_PAGES,
            })
        );
        // A wrapped final item counts every row: 3,839 + 2 rows is over.
        let short = "- x\n".repeat(MAX_EXPORT_PAGES * LINES_PER_PAGE - 1);
        let wrap_ok = format!("{short}- {}\n", "w".repeat(78));
        assert_eq!(
            build_export_plan(wrap_ok.as_bytes()).unwrap().pages.len(),
            MAX_EXPORT_PAGES
        );
        let wrap_over = format!("{short}- {}\n", "w".repeat(79));
        assert_eq!(
            build_export_plan(wrap_over.as_bytes()),
            Err(ExportError::TooManyPages {
                pages: MAX_EXPORT_PAGES + 1,
                limit: MAX_EXPORT_PAGES,
            })
        );
        let limits = ExportLimits {
            max_pages: 128,
            ..ExportLimits::default()
        };
        let lines_n = "- x\n".repeat(MAX_EXPORT_LOGICAL_LINES);
        assert_eq!(
            build_export_plan_with_limits(
                lines_n.as_bytes(),
                limits,
                Instant::now() + EXPORT_WORKER_BUDGET
            )
            .expect("exact lines")
            .logical_lines,
            MAX_EXPORT_LOGICAL_LINES
        );
        let lines_over = "- x\n".repeat(MAX_EXPORT_LOGICAL_LINES + 1);
        assert_eq!(
            build_export_plan(lines_over.as_bytes()),
            Err(ExportError::TooManyLogicalLines {
                lines: MAX_EXPORT_LOGICAL_LINES + 1,
                limit: MAX_EXPORT_LOGICAL_LINES,
            })
        );
        let expired = Instant::now()
            .checked_sub(Duration::from_millis(1))
            .unwrap();
        assert_eq!(
            build_export_plan_with_deadline(b"- a\n", expired),
            Err(ExportError::DeadlineExceeded)
        );
    }

    // traceability: untraced - post-v1 R935 export slice 4 (#664, R935-EXPORT4-01) isolated quotes keep marker text
    // mutant: substitute a bar glyph for the marker, drop the BlockQuote role, or strip the optional space
    #[test]
    fn export_plan_isolated_blockquote_keeps_marker_text() {
        let source = "# Title\n> wise words\n\nAfter a > b inline\n> **bold** and `code`\n";
        let plan = build_export_plan(source.as_bytes()).expect("eligible");
        let q = ExportBlockRole::BlockQuote;
        let got: Vec<(ExportBlockRole, String)> = list_rows(&plan)
            .into_iter()
            .map(|(r, _, _, t)| (r, t))
            .collect();
        assert_eq!(
            got,
            vec![
                (ExportBlockRole::Heading(1), "Title".to_string()),
                (q, "> wise words".to_string()),
                (ExportBlockRole::Blank, String::new()),
                (ExportBlockRole::Paragraph, "After a > b inline".to_string()),
                (q, "> bold and code".to_string()),
            ]
        );
        assert!(plan.visible_lines().iter().all(|l| l.is_ascii()));
        let styled = &plan.pages[0].lines[4];
        assert_eq!(styled.runs[0].text, "> ");
        assert_eq!(styled.runs[0].style, ExportRunStyle::default());
        assert!(styled.runs.iter().any(|r| r.style.bold && r.text == "bold"));
        assert!(styled
            .runs
            .iter()
            .any(|r| r.style.inline_code && r.text == "code"));
    }

    // traceability: untraced - post-v1 R935 export slice 4 (#664, R935-EXPORT4-01) no-space marker and CRLF
    // mutant: insert a space after the marker or keep the CR in the text
    #[test]
    fn export_plan_blockquote_without_space_after_marker_keeps_source_text() {
        let plan = build_export_plan(b">tight\n").expect("eligible");
        assert_eq!(plan.visible_lines(), vec![">tight".to_string()]);
        let plan = build_export_plan(b"> a\r\n\r\nb\r\n").expect("crlf");
        assert_eq!(
            plan.visible_lines(),
            vec!["> a".to_string(), String::new(), "b".to_string()]
        );
    }

    // traceability: untraced - post-v1 R935 export slice 4 (#664, R935-EXPORT4-01) order and source lines, fences stay code
    // mutant: renumber source lines or turn a quote inside a fence into a quote row
    #[test]
    fn export_plan_blockquote_rows_keep_source_line_order_and_numbers() {
        let source = "> one\n\n> two\n\n```\n> literal\n```\n";
        let plan = build_export_plan(source.as_bytes()).expect("eligible");
        let q = ExportBlockRole::BlockQuote;
        assert_eq!(
            list_rows(&plan),
            vec![
                (q, 1, false, "> one".to_string()),
                (ExportBlockRole::Blank, 2, false, String::new()),
                (q, 3, false, "> two".to_string()),
                (ExportBlockRole::Blank, 4, false, String::new()),
                (ExportBlockRole::Code, 6, false, "> literal".to_string()),
            ]
        );
    }

    // traceability: untraced - post-v1 R935 export slice 4 (#664, R935-EXPORT4-02) hanging indent and 80/81 column edge
    // mutant: drop the hanging indent, hang by a fixed width, or let a continuation exceed 80 columns
    #[test]
    fn export_plan_long_blockquote_wraps_with_hanging_indent_within_80_columns() {
        let long = format!("> {}", "a".repeat(198));
        let rows = list_rows(&build_export_plan(format!("{long}\n").as_bytes()).unwrap());
        assert_eq!(
            rows.iter().map(|r| r.3.len()).collect::<Vec<_>>(),
            vec![80, 80, 44]
        );
        assert!(!rows[0].2);
        for row in &rows[1..] {
            assert_eq!(row.0, ExportBlockRole::BlockQuote);
            assert!(row.2);
            assert!(row.3.starts_with("  a"));
        }
        let c80 = format!("> {}", "b".repeat(78));
        assert_eq!(
            list_rows(&build_export_plan(format!("{c80}\n").as_bytes()).unwrap()).len(),
            1
        );
        let rows = list_rows(&build_export_plan(format!("{c80}Z\n").as_bytes()).unwrap());
        assert_eq!(
            (rows[0].3.as_str(), rows[1].3.as_str()),
            (c80.as_str(), "  Z")
        );
        // Without the space the prefix is one column, so the hang is one space.
        let tight = format!(">{}", "c".repeat(100));
        let rows = list_rows(&build_export_plan(format!("{tight}\n").as_bytes()).unwrap());
        assert_eq!(rows[0].3.len(), 80);
        assert_eq!(rows[1].3, format!(" {}", "c".repeat(21)));
    }

    // traceability: untraced - post-v1 R935 export slice 4 (#664, R935-EXPORT4-03) nested prefixes refuse at the second marker
    // mutant: let `> >`, `>>` or an indented marker through, or report the wrong tag or position
    #[test]
    fn export_plan_refuses_nested_blockquote_with_position() {
        assert_eq!(refusal("> > x\n"), (1, 3, 2, "blockquote_nested"));
        assert_eq!(refusal("p\n\n>> x\n"), (3, 2, 4, "blockquote_nested"));
        assert_eq!(refusal("  > x\n"), (1, 1, 0, "blockquote_nested"));
    }

    // traceability: untraced - post-v1 R935 export slice 4 (#664, R935-EXPORT4-03) empty quote refuses
    // mutant: accept `>` or `> ` with no text
    #[test]
    fn export_plan_refuses_empty_blockquote_line() {
        assert_eq!(refusal(">\n"), (1, 1, 0, "blockquote_empty"));
        assert_eq!(refusal("a\n\n> \n"), (3, 1, 3, "blockquote_empty"));
    }

    // traceability: untraced - post-v1 R935 export slice 4 (#664, R935-EXPORT4-03) block syntax inside a quote refuses
    // mutant: accept a heading, list, fence, table row or thematic break remainder
    #[test]
    fn export_plan_refuses_blockquote_with_block_syntax_remainder() {
        for src in [
            "> # t\n",
            "> - x\n",
            "> 1. x\n",
            "> ```\n",
            "> | a | b |\n",
            "> ---\n",
            ">     code\n",
        ] {
            let (line, col, _, tag) = refusal(src);
            assert_eq!((line, col, tag), (1, 3, "blockquote_container"), "{src:?}");
        }
        assert_eq!(refusal(">- x\n"), (1, 2, 1, "blockquote_container"));
    }

    // traceability: untraced - post-v1 R935 export slice 4 (#664, R935-EXPORT4-03) adjacent and lazy quotes refuse at the next line
    // mutant: accept a quote followed by a quote or a lazy continuation
    #[test]
    fn export_plan_refuses_adjacent_and_lazy_blockquote_lines() {
        assert_eq!(refusal("> a\n> b\n"), (2, 1, 4, "blockquote_multiline"));
        assert_eq!(refusal("> a\nlazy\n"), (2, 1, 4, "blockquote_multiline"));
        assert_eq!(
            refusal("x\n\n> a\nlazy\n"),
            (4, 1, 7, "blockquote_multiline")
        );
        // A blank line or a heading ends the quote.
        for ok in ["> a\n\n> b\n", "> a\n# H\n", "> a\n```\nx\n```\n"] {
            assert!(build_export_plan(ok.as_bytes()).is_ok(), "{ok:?}");
        }
    }

    // traceability: untraced - post-v1 R935 export slice 4 (#664, R935-EXPORT4-05) inherited limits with quote rows
    // mutant: skip the page check for quote rows, or move the page limit by one
    #[test]
    fn export_plan_blockquote_heavy_snapshot_respects_page_and_line_limits() {
        let one = "> x\n\n";
        let full = one.repeat(MAX_EXPORT_PAGES * LINES_PER_PAGE / 2);
        let plan = build_export_plan(full.as_bytes()).expect("exact pages");
        assert_eq!(plan.pages.len(), MAX_EXPORT_PAGES);
        let over = format!("{full}> y\n");
        assert_eq!(
            build_export_plan(over.as_bytes()),
            Err(ExportError::TooManyPages {
                pages: MAX_EXPORT_PAGES + 1,
                limit: MAX_EXPORT_PAGES,
            })
        );
        let lines_over = one.repeat(MAX_EXPORT_LOGICAL_LINES / 2 + 1);
        assert_eq!(
            build_export_plan(lines_over.as_bytes()),
            Err(ExportError::TooManyLogicalLines {
                lines: MAX_EXPORT_LOGICAL_LINES + 1,
                limit: MAX_EXPORT_LOGICAL_LINES,
            })
        );
    }

    fn table_rows_of(plan: &ExportPlan) -> Vec<(ExportBlockRole, usize, bool, String)> {
        plan.pages
            .iter()
            .flat_map(|p| p.lines.iter())
            .map(|l| {
                (
                    l.role,
                    l.source_line,
                    l.wrapped_continuation,
                    l.visible_text(),
                )
            })
            .collect()
    }

    const TABLE3: &str = concat!(
        "# Prices\n",
        "| Name  | Qty | Price |\n",
        "|:------|:---:|------:|\n",
        "| apple |   3 |  1.50 |\n",
        "| pear  |     |  2.00 |\n",
        "| fig   |  12 | 10.25 |\n",
        "| plum  |   1 |  0.75 |\n",
    );

    // traceability: untraced - post-v1 R935 export slice 5 (#664, R935-EXPORT5-01) verbatim table rows
    // mutant: drop the delimiter row, re-project the aligned layout, or tag rows as Paragraph
    #[test]
    fn export_plan_simple_table_keeps_source_lines_verbatim_with_table_role() {
        let plan = build_export_plan(TABLE3.as_bytes()).expect("table eligible");
        let rows = table_rows_of(&plan);
        let src: Vec<&str> = TABLE3.lines().collect();
        assert_eq!(rows.len(), 7);
        assert_eq!(rows[0].0, ExportBlockRole::Heading(1));
        for (i, row) in rows.iter().enumerate().skip(1) {
            assert_eq!(row.0, ExportBlockRole::Table, "row {i}");
            assert_eq!(row.3, src[i], "row {i}");
        }
        // empty cell and alignment colons survive untouched
        assert_eq!(rows[4].3, "| pear  |     |  2.00 |");
        assert_eq!(rows[2].3, "|:------|:---:|------:|");
        // one-column table
        let one = build_export_plan(b"| a |\n| - |\n| x |\n").expect("one column");
        assert_eq!(
            table_rows_of(&one)
                .into_iter()
                .map(|r| r.3)
                .collect::<Vec<_>>(),
            vec!["| a |", "| - |", "| x |"]
        );
    }

    // traceability: untraced - post-v1 R935 export slice 5 (#664, R935-EXPORT5-01) line numbers, no wrapping, adjacency
    // mutant: wrap a table row, renumber source lines, or fuse two tables
    #[test]
    fn export_plan_table_rows_keep_source_line_numbers_and_are_not_wrapped() {
        let wide = format!("| {} |", "a".repeat(76));
        assert_eq!(wide.len(), 80);
        let src = format!(
            "{wide}\n|{}|\n| b |\n\nafter\n\n| c |\n| - |\n",
            "-".repeat(78)
        );
        let plan = build_export_plan(src.as_bytes()).expect("two tables");
        let rows = table_rows_of(&plan);
        assert_eq!(rows.len(), 8);
        let table_lines: Vec<(usize, bool, ExportBlockRole)> = rows
            .iter()
            .filter(|r| r.0 == ExportBlockRole::Table)
            .map(|r| (r.1, r.2, r.0))
            .collect();
        assert_eq!(
            table_lines.iter().map(|t| t.0).collect::<Vec<_>>(),
            vec![1, 2, 3, 7, 8]
        );
        assert!(table_lines.iter().all(|t| !t.1));
        assert_eq!(rows[0].3, wide);
        assert_eq!(rows[3].0, ExportBlockRole::Blank);
        assert_eq!(rows[4].0, ExportBlockRole::Paragraph);
        // a blank line before the table plans a Blank row first
        let after_blank = build_export_plan(b"text\n\n| a |\n| - |\n").expect("after blank");
        assert_eq!(table_rows_of(&after_blank)[1].0, ExportBlockRole::Blank);
        assert_eq!(table_rows_of(&after_blank)[2].0, ExportBlockRole::Table);
    }

    // traceability: untraced - post-v1 R935 export slice 5 (#664, R935-EXPORT5-02) 80/81 column edge
    // mutant: move the width limit by one or report the wrong column
    #[test]
    fn export_plan_table_line_at_80_columns_passes_and_81_refuses_table_wide() {
        let ok = format!("| {} |\n| - |\n", "a".repeat(76));
        assert!(build_export_plan(ok.as_bytes()).is_ok());
        let bad = format!("| {} |\n| - |\n", "a".repeat(77));
        assert_eq!(refusal(&bad), (1, 81, 80, "table_wide"));
        let bad_body = format!("| a |\n| - |\n| {} |\n", "b".repeat(77));
        assert_eq!(refusal(&bad_body), (3, 81, 12 + 80, "table_wide"));
    }

    // traceability: untraced - post-v1 R935 export slice 5 (#664, R935-EXPORT5-02) 20/21 body row edge
    // mutant: move the row limit by one or point at the wrong line
    #[test]
    fn export_plan_table_with_20_body_rows_passes_and_21_refuses_table_rows() {
        let build = |n: usize| {
            let mut s = String::from("| a |\n| - |\n");
            for _ in 0..n {
                s.push_str("| x |\n");
            }
            s
        };
        let plan = build_export_plan(build(20).as_bytes()).expect("20 body rows");
        assert_eq!(plan.visible_lines().len(), 22);
        // First line past the limit is the 23rd table line.
        assert_eq!(refusal(&build(21)), (23, 1, 12 + 20 * 6, "table_rows"));
        assert_eq!(refusal(&build(30)), (23, 1, 12 + 20 * 6, "table_rows"));
    }

    // traceability: untraced - post-v1 R935 export slice 5 (#664, R935-EXPORT5-03) inline bytes refuse at first position
    // mutant: let one inline character through or report a later position
    #[test]
    fn export_plan_refuses_table_inline_characters_with_first_position() {
        for ch in ['`', '[', ']', '<', '>', '\\', '*', '_', '~'] {
            let src = format!("| a | b |\n| - | - |\n| x{ch} | y |\n");
            assert_eq!(refusal(&src), (3, 4, 10 + 10 + 3, "table_inline"), "{ch:?}");
        }
        assert_eq!(
            refusal("| **b** | c |\n| - | - |\n"),
            (1, 3, 2, "table_inline")
        );
        assert_eq!(refusal("| a \\| b |\n| - |\n"), (1, 5, 4, "table_inline"));
        // first offender in line order wins over a later wide line
        let src = format!("| a |\n| - |\n| _ |\n| {} |\n", "b".repeat(80));
        assert_eq!(refusal(&src), (3, 3, 6 + 6 + 2, "table_inline"));
        // each table is vetted separately: a second table is refused on its own
        assert_eq!(
            refusal("| a |\n| - |\n\n| b |\n| - |\n| ~ |\n"),
            (6, 3, 27, "table_inline")
        );
        // delimiter-row colons, empty cells and plain punctuation stay eligible
        assert!(build_export_plan(b"| a | b |\n|:-:|--:|\n| | 1.5 (x) #1 & $ |\n").is_ok());
        // non-ASCII refuses with the character error before table tags
        assert!(matches!(
            build_export_plan("| a_ |\n| - |\n| caf\u{e9} |\n".as_bytes()),
            Err(ExportError::UnsupportedCharacter { .. })
        ));
    }

    // traceability: untraced - post-v1 R935 export slice 5 (#664, R935-EXPORT5-01) ragged table is plain text
    // mutant: treat a ragged block as a table
    #[test]
    fn export_plan_ragged_table_block_plans_as_paragraph_rows() {
        let plan = build_export_plan(b"| a | b |\n| - | - |\n| only |\n").expect("ragged is plain");
        let rows = table_rows_of(&plan);
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|r| r.0 == ExportBlockRole::Paragraph));
        assert_eq!(rows[2].3, "| only |");
        // ragged text is not table-vetted: inline syntax follows the ordinary path
        let plan = build_export_plan(b"| a | b |\n| - | - |\n| *x* |\n").expect("ragged plain");
        assert!(table_rows_of(&plan)
            .iter()
            .all(|r| r.0 != ExportBlockRole::Table));
    }

    // traceability: untraced - post-v1 R935 export slice 5 (#664, R935-EXPORT5-01) fenced table stays code
    // mutant: classify fenced table lines as Table or vet them
    #[test]
    fn export_plan_table_inside_code_fence_stays_code() {
        let plan = build_export_plan(b"```\n| a_ | `b` |\n| - | - |\n```\n").expect("code");
        let rows = table_rows_of(&plan);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.0 == ExportBlockRole::Code));
        assert_eq!(rows[0].3, "| a_ | `b` |");
    }

    // traceability: untraced - post-v1 R935 export slice 5 (#664, R935-EXPORT5-05) inherited limits with table rows
    // mutant: skip the page check for table rows, or move the page limit by one
    #[test]
    fn export_plan_table_heavy_snapshot_respects_page_and_line_limits() {
        // 22-line table + blank = 23 lines per block.
        let mut block = String::from("| a |\n| - |\n");
        block.push_str(&"| x |\n".repeat(20));
        block.push('\n');
        let n = MAX_EXPORT_PAGES * LINES_PER_PAGE / 23;
        let full = block.repeat(n);
        let plan = build_export_plan(full.as_bytes()).expect("fits");
        assert!(plan.pages.len() <= MAX_EXPORT_PAGES);
        let extra = MAX_EXPORT_PAGES * LINES_PER_PAGE - n * 23;
        // fill to exactly 64 pages with blank rows, then one more table row overflows
        let exact = format!("{full}{}", "\n".repeat(extra));
        let plan = build_export_plan(exact.as_bytes()).expect("exact pages");
        assert_eq!(plan.pages.len(), MAX_EXPORT_PAGES);
        assert_eq!(plan.pages[MAX_EXPORT_PAGES - 1].lines.len(), LINES_PER_PAGE);
        let over = format!("{exact}| a |\n| - |\n");
        assert_eq!(
            build_export_plan(over.as_bytes()),
            Err(ExportError::TooManyPages {
                pages: MAX_EXPORT_PAGES + 1,
                limit: MAX_EXPORT_PAGES,
            })
        );
        let lines_over = "| a |\n| - |\n\n".repeat(MAX_EXPORT_LOGICAL_LINES / 3 + 1);
        assert_eq!(
            build_export_plan(lines_over.as_bytes()),
            Err(ExportError::TooManyLogicalLines {
                lines: MAX_EXPORT_LOGICAL_LINES + 1,
                limit: MAX_EXPORT_LOGICAL_LINES,
            })
        );
    }

    // traceability: untraced - post-v1 R935 export slice 5 (#664, R935-EXPORT5-01) a table spanning a page break
    // mutant: split a table row across pages or drop a row at the break
    #[test]
    fn export_plan_table_spanning_page_break_keeps_every_row_whole() {
        let mut src = String::new();
        for i in 0..28 {
            write!(src, "para {i}\n\n").unwrap();
        }
        let before = src.lines().count();
        assert_eq!(before, 56);
        src.push_str("| a |\n| - |\n| x |\n| y |\n| z |\n| w |\n| v |\n");
        let plan = build_export_plan(src.as_bytes()).expect("plans");
        assert_eq!(plan.pages.len(), 2);
        let tbl: Vec<usize> = plan
            .pages
            .iter()
            .map(|p| {
                p.lines
                    .iter()
                    .filter(|l| l.role == ExportBlockRole::Table)
                    .count()
            })
            .collect();
        assert_eq!(tbl.iter().sum::<usize>(), 7);
        assert_eq!(tbl, vec![4, 3]);
        let got: Vec<String> = plan
            .pages
            .iter()
            .flat_map(|p| p.lines.iter())
            .filter(|l| l.role == ExportBlockRole::Table)
            .map(ExportLine::visible_text)
            .collect();
        assert_eq!(
            got,
            vec!["| a |", "| - |", "| x |", "| y |", "| z |", "| w |", "| v |"]
        );
    }
    /// Runs `run` with every deadline check answered by a virtual clock: read number `n` (1-based)
    /// returns `origin + offset(n)`. Returns the result and every instant the checks observed.
    fn run_with_virtual_clock<R>(
        origin: Instant,
        offset: impl Fn(u32) -> Duration + 'static,
        run: impl FnOnce() -> R,
    ) -> (R, Vec<Instant>) {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                TEST_VIRTUAL_CLOCK.with(|clock| *clock.borrow_mut() = None);
            }
        }
        let reads = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = std::rc::Rc::clone(&reads);
        TEST_VIRTUAL_CLOCK.with(|clock| {
            *clock.borrow_mut() = Some(Box::new(move || {
                let mut log = seen.borrow_mut();
                let at = origin + offset(u32::try_from(log.len()).unwrap_or(u32::MAX) + 1);
                log.push(at);
                at
            }));
        });
        let _reset = Reset;
        let out = run();
        let observed = reads.borrow().clone();
        (out, observed)
    }

    /// FLAKE-SWEEP4: the deadline checks are observed as an EVENT SEQUENCE on a virtual clock (no
    /// wall time, so no host load can move the result). The clock advances 1 ms per check against
    /// a 20 ms budget: the splitter alone cannot expire it, the in-line checks of these shapes must,
    /// and the scan must stop at the first check that observes expiry; a stall injected before the
    /// first check (the old 260 ms sleep) must be seen as expiry too.
    fn aud03b_latency_shape(pattern: &str) {
        let text = pattern.repeat(32 * 1024 / pattern.len());
        let budget = Duration::from_millis(20);
        for stall_before_first_check in [false, true] {
            let origin = Instant::now();
            let deadline = origin + budget;
            let (result, reads) = run_with_virtual_clock(
                origin,
                move |n| {
                    if stall_before_first_check && n == 1 {
                        Duration::from_millis(260)
                    } else {
                        Duration::from_millis(1) * n
                    }
                },
                || build_export_plan_with_deadline(text.as_bytes(), deadline),
            );
            let past = reads.iter().filter(|at| **at > deadline).count();
            assert_eq!(
                result,
                Err(ExportError::DeadlineExceeded),
                "long-line work hid its deadline: {pattern:?} (stall first: {stall_before_first_check}, {} checks)",
                reads.len()
            );
            assert!(
                (1..=2).contains(&past),
                "the scan kept checking after expiry: {pattern:?} saw {past} expired checks of {}",
                reads.len()
            );
        }

        // Deterministically expire only the post-projection check so skipping it fails
        // the AUD03B helper even when projection finishes within the 20 ms wall budget.
        let post_projection_deadline = Instant::now() + Duration::from_secs(60);
        TEST_DEADLINE_NOW.with(|clock| {
            *clock.borrow_mut() = Some(Box::new(move || {
                post_projection_deadline + Duration::from_millis(1)
            }));
        });
        let post_projection_result =
            build_export_plan_with_deadline(b"plain\n", post_projection_deadline);
        TEST_DEADLINE_NOW.with(|clock| *clock.borrow_mut() = None);
        assert_eq!(
            post_projection_result,
            Err(ExportError::DeadlineExceeded),
            "the post-projection check must observe expiry for {pattern:?}"
        );
    }

    // traceability: untraced - #671 AUD-03B-02 / #253 FLAKE-EXPDL2 audit latency regression, no manifest change.
    // mutant: ignore the deadline inside a line, skip the check after projection, or keep fixed 250 ms slack
    #[test]
    fn aud03b_code_spans_respect_latency_budget() {
        aud03b_latency_shape("`a");
    }
    // traceability: untraced - #671 AUD-03B-02 / #253 FLAKE-EXPDL2 emphasis projection cannot hide expiration.
    // mutant: skip the check after projection, or keep fixed 250 ms slack
    #[test]
    fn aud03b_emphasis_respects_latency_budget() {
        aud03b_latency_shape("*a");
    }
    // traceability: untraced - #671 AUD-03B-02 / #253 FLAKE-EXPDL2 unmatched link scan latency.
    // mutant: ignore the deadline inside a line, skip the check after projection, or keep fixed 250 ms slack
    #[test]
    fn aud03b_brackets_respect_latency_budget() {
        aud03b_latency_shape("[");
    }
    // traceability: untraced - #671 AUD-03B-02 / #253 FLAKE-EXPDL2 unmatched HTML eligibility scan latency.
    // mutant: ignore the deadline inside a line, skip the check after projection, or keep fixed 250 ms slack
    #[test]
    fn aud03b_angles_respect_latency_budget() {
        aud03b_latency_shape("<");
    }
    // traceability: untraced - #671 AUD-03B-02 / #253 FLAKE-EXPDL2 unmatched image scan latency.
    // mutant: ignore the deadline inside a line, skip the check after projection, or keep fixed 250 ms slack
    #[test]
    fn aud03b_images_respect_latency_budget() {
        aud03b_latency_shape("![");
    }

    // traceability: untraced - #671 AUD-03B-01 expired per-line work stops exactly at 4096 visits.
    #[test]
    fn aud03b_restarted_scan_checks_exact_work_boundary() {
        let mut work = LineDeadline {
            deadline: Instant::now().checked_sub(Duration::from_secs(1)).unwrap(),
            remaining: 4096,
        };
        for _ in 0..4095 {
            assert_eq!(work.step(), Ok(()));
        }
        assert_eq!(work.step(), Err(ExportError::DeadlineExceeded));
    }
    // traceability: untraced - #671 AUD-03B-03 code membership is end-exclusive before an unsupported link.
    #[test]
    fn aud03b_code_range_end_does_not_hide_a_link() {
        let result = build_export_plan(b"`a`[x](target)");
        assert!(
            matches!(
                result,
                Err(ExportError::UnsupportedConstruct {
                    construct: "link",
                    column: 4,
                    ..
                })
            ),
            "{result:?}"
        );
    }

    // traceability: untraced - audit follow-up to #671 (AUD-EXPORT-03, R935-EXPORT-11 deadline inside one long line)
    // mutant: ignore the deadline inside a line, or skip the check after projection
    #[test]
    fn audit_export_deadline_is_honoured_inside_a_single_long_line() {
        // FLAKE-SWEEP4: observed on a virtual clock (no wall time). The line splitter alone reads
        // the clock only about 8 times for 32 KiB, so expiry (26 checks at 4 ms against 100 ms)
        // needs the checks INSIDE the line: DeadlineExceeded after at most a couple of expired
        // checks; a scan that ignores the deadline inside the line returns Ok or keeps going.
        for unit in ["`a", "[", "<", "![", "*a"] {
            let line = unit.repeat(32 * 1024 / unit.len());
            let source = format!("{line}\n");
            let origin = Instant::now();
            let deadline = origin + Duration::from_millis(100);
            let (result, reads) = run_with_virtual_clock(
                origin,
                |n| Duration::from_millis(4) * n,
                || build_export_plan_with_deadline(source.as_bytes(), deadline),
            );
            let past = reads.iter().filter(|at| **at > deadline).count();
            assert_eq!(
                result,
                Err(ExportError::DeadlineExceeded),
                "unit {unit:?} ignored the deadline inside the line ({} checks)",
                reads.len()
            );
            assert!(
                (1..=2).contains(&past),
                "unit {unit:?} kept checking after expiry: {past} expired checks of {}",
                reads.len()
            );
        }

        // Deterministically expire only the post-projection check. If it is removed,
        // later checks use the real in-budget clock and the plan succeeds.
        let deadline = Instant::now() + Duration::from_secs(60);
        TEST_DEADLINE_NOW.with(|clock| {
            *clock.borrow_mut() = Some(Box::new(move || deadline + Duration::from_millis(1)));
        });
        let result = build_export_plan_with_deadline(b"plain\n", deadline);
        TEST_DEADLINE_NOW.with(|clock| *clock.borrow_mut() = None);
        assert_eq!(
            result,
            Err(ExportError::DeadlineExceeded),
            "the post-projection check must observe expiry"
        );
    }

    // traceability: untraced - audit follow-up to #671 (AUD-EXPORT-03 in-time plans unchanged)
    // mutant: change eligibility or plan output for lines longer than the check interval
    #[test]
    fn audit_export_long_line_in_time_plan_is_unchanged() {
        let line = "`a` b ".repeat(2000);
        let source = format!("{line}\n");
        let deadline = Instant::now() + Duration::from_secs(120);
        let plan = build_export_plan_with_deadline(source.as_bytes(), deadline)
            .expect("in-time plan succeeds");
        assert_eq!(
            plan.visible_lines().concat().replace(' ', ""),
            "ab".repeat(2000)
        );
        let linked = format!("{} [x](y)\n", "a".repeat(9000));
        assert!(matches!(
            build_export_plan_with_deadline(linked.as_bytes(), deadline),
            Err(ExportError::UnsupportedConstruct {
                construct: "link",
                ..
            })
        ));
    }

    // traceability: untraced - postv1-export-thematic-break (#664, PV-EXRULE-01 literal marker bytes, spaces, indentation, source_line, unstyled Paragraph)
    // mutant: emit projected rule glyphs, interpret * or _ as emphasis, strip spaces/indentation, or mark wrapped_continuation true
    #[test]
    fn pv_exrule_01_core_plan_keeps_literal_thematic_break_markers_spaces_and_indentation_unstyled()
    {
        let source = concat!(
            "Opening paragraph before separators.\n",
            "\n",
            "---\n",
            "\n",
            "***\n",
            "\n",
            "___\n",
            "\n",
            " - - -\n",
            "\n",
            "  *  *  *\n",
            "\n",
            "   _ _ _   \n",
            "\n",
            "Closing paragraph after **bold** text.\n",
        );
        let plan = build_export_plan(source.as_bytes()).expect("classified thematic breaks plan");
        assert_eq!(plan.logical_lines, 15);
        assert_eq!(plan.pages.len(), 1);
        let rows = list_rows(&plan);
        let p = ExportBlockRole::Paragraph;
        let b = ExportBlockRole::Blank;
        assert_eq!(
            rows,
            vec![
                (
                    p,
                    1,
                    false,
                    "Opening paragraph before separators.".to_string()
                ),
                (b, 2, false, String::new()),
                (p, 3, false, "---".to_string()),
                (b, 4, false, String::new()),
                (p, 5, false, "***".to_string()),
                (b, 6, false, String::new()),
                (p, 7, false, "___".to_string()),
                (b, 8, false, String::new()),
                (p, 9, false, " - - -".to_string()),
                (b, 10, false, String::new()),
                (p, 11, false, "  *  *  *".to_string()),
                (b, 12, false, String::new()),
                (p, 13, false, "   _ _ _   ".to_string()),
                (b, 14, false, String::new()),
                (
                    p,
                    15,
                    false,
                    "Closing paragraph after bold text.".to_string()
                ),
            ]
        );

        let lines = &plan.pages[0].lines;
        for (line_idx, expected_marker) in [
            (2usize, "---"),
            (4, "***"),
            (6, "___"),
            (8, " - - -"),
            (10, "  *  *  *"),
            (12, "   _ _ _   "),
        ] {
            let planned = &lines[line_idx];
            assert_eq!(planned.role, ExportBlockRole::Paragraph);
            assert!(!planned.wrapped_continuation);
            assert_eq!(
                planned.runs,
                vec![ExportRun {
                    text: expected_marker.to_string(),
                    style: ExportRunStyle::default(),
                }],
                "marker {expected_marker:?} must be one unstyled literal run"
            );
            assert!(
                !planned.visible_text().contains('\u{2500}')
                    && !planned.visible_text().contains('\n')
                    && !planned.visible_text().contains('\r'),
                "marker {expected_marker:?} must not contain graphical rules or newline terminators"
            );
        }

        // CRLF terminators are stripped from visible rows and produce the exact same plan.
        let crlf_source = source.replace('\n', "\r\n");
        let crlf_plan = build_export_plan(crlf_source.as_bytes()).expect("CRLF thematic breaks");
        assert_eq!(plan, crlf_plan);
    }

    // traceability: untraced - postv1-export-thematic-break (#664, PV-EXRULE-02 80/81 column width and inherited budgets)
    // mutant: wrap or truncate an 81-column thematic break, shift width bound by one, or bypass page/line/byte/deadline limits
    #[test]
    fn pv_exrule_02_core_plan_enforces_thematic_break_80_81_width_and_inherited_budgets() {
        let dash_80 = "-".repeat(WRAP_COLUMNS);
        let star_80 = "*".repeat(WRAP_COLUMNS);
        let under_80 = "_".repeat(WRAP_COLUMNS);
        let spaced_80 = format!("   {}-", "- ".repeat(38));
        assert_eq!(spaced_80.len(), WRAP_COLUMNS);

        let fit_src =
            format!("Before\n\n{dash_80}\n\n{star_80}\n\n{under_80}\n\n{spaced_80}\n\nAfter\n");
        let fit_plan = build_export_plan(fit_src.as_bytes()).expect("80-column breaks fit");
        assert_eq!(
            fit_plan.visible_lines(),
            vec!["Before", "", &dash_80, "", &star_80, "", &under_80, "", &spaced_80, "", "After"]
        );
        assert!(fit_plan
            .pages
            .iter()
            .flat_map(|p| &p.lines)
            .all(|l| !l.wrapped_continuation));

        for over in [
            format!("{dash_80}-"),
            format!("{star_80}*"),
            format!("{under_80}_"),
            format!("{spaced_80} "),
        ] {
            let src = format!("Intro\n\n{over}\n\nOutro\n");
            assert_eq!(
                refusal(&src),
                (3, WRAP_COLUMNS + 1, 7 + WRAP_COLUMNS, "thematic_break")
            );
        }

        // Page budget: 64 pages (3,840 rows) passes; 3,841st row via thematic break refuses TooManyPages.
        let base_rows = "p\n".repeat(MAX_EXPORT_PAGES * LINES_PER_PAGE - 2);
        let pages_exact = format!("{base_rows}\n---\n");
        let plan_pages = build_export_plan(pages_exact.as_bytes()).expect("exact 64 pages");
        assert_eq!(plan_pages.pages.len(), MAX_EXPORT_PAGES);
        assert_eq!(
            plan_pages.pages[MAX_EXPORT_PAGES - 1].lines[LINES_PER_PAGE - 1].visible_text(),
            "---"
        );
        assert_eq!(
            build_export_plan(format!("{pages_exact}***\n").as_bytes()),
            Err(ExportError::TooManyPages {
                pages: MAX_EXPORT_PAGES + 1,
                limit: MAX_EXPORT_PAGES,
            })
        );

        // Logical lines budget: 4,096 lines passes (isolated pages); 4,097 refuses TooManyLogicalLines.
        let limits = ExportLimits {
            max_pages: 128,
            ..ExportLimits::default()
        };
        let lines_exact = "***\n".repeat(MAX_EXPORT_LOGICAL_LINES);
        let now_budget = Instant::now() + EXPORT_WORKER_BUDGET;
        assert_eq!(
            build_export_plan_with_limits(lines_exact.as_bytes(), limits, now_budget)
                .expect("exact 4096 break lines")
                .logical_lines,
            MAX_EXPORT_LOGICAL_LINES
        );
        assert_eq!(
            build_export_plan_with_limits(
                format!("{lines_exact}***\n").as_bytes(),
                limits,
                now_budget
            ),
            Err(ExportError::TooManyLogicalLines {
                lines: MAX_EXPORT_LOGICAL_LINES + 1,
                limit: MAX_EXPORT_LOGICAL_LINES,
            })
        );

        // Source byte budget and expired deadline.
        let mut bytes_src = format!("{}\n", "-".repeat(63)).repeat(1_024);
        assert!(build_export_plan(bytes_src.as_bytes()).is_ok());
        bytes_src.push('-');
        assert_eq!(
            build_export_plan(bytes_src.as_bytes()),
            Err(ExportError::SourceTooLarge {
                bytes: MAX_EXPORT_SOURCE_BYTES + 1,
                limit: MAX_EXPORT_SOURCE_BYTES,
            })
        );
        let expired = Instant::now()
            .checked_sub(Duration::from_millis(1))
            .unwrap();
        assert_eq!(
            build_export_plan_with_deadline(b"Before\n\n---\n\nAfter\n", expired),
            Err(ExportError::DeadlineExceeded)
        );
    }

    // traceability: untraced - postv1-export-thematic-break (#664, PV-EXRULE-03 narrow classification boundary)
    // mutant: accept setext headings or front matter as thematic breaks, or reclassify fenced code/list items
    #[test]
    fn pv_exrule_03_core_plan_preserves_code_list_and_setext_classification_boundaries() {
        // 1. Similar marker bytes inside fenced and indented code stay Code (including >80 columns).
        let wide_code_rule = "-".repeat(85);
        let code_src = format!(
            "para\n\n```\n---\n***\n___\n{wide_code_rule}\n```\n\n    ---\n    * * *\n\n---\n"
        );
        let code_plan = build_export_plan(code_src.as_bytes()).expect("code and trailing break");
        let rows = list_rows(&code_plan);
        assert_eq!(
            rows,
            vec![
                (ExportBlockRole::Paragraph, 1, false, "para".to_string()),
                (ExportBlockRole::Blank, 2, false, String::new()),
                (ExportBlockRole::Code, 4, false, "---".to_string()),
                (ExportBlockRole::Code, 5, false, "***".to_string()),
                (ExportBlockRole::Code, 6, false, "___".to_string()),
                (ExportBlockRole::Code, 7, false, "-".repeat(80)),
                (ExportBlockRole::Code, 7, true, "-".repeat(5)),
                (ExportBlockRole::Blank, 9, false, String::new()),
                (ExportBlockRole::Code, 10, false, "    ---".to_string()),
                (ExportBlockRole::Code, 11, false, "    * * *".to_string()),
                (ExportBlockRole::Blank, 12, false, String::new()),
                (ExportBlockRole::Paragraph, 13, false, "---".to_string()),
            ]
        );

        // 2. List items using `-` or `*` keep ListItem role alongside a classified ThematicBreak.
        let list_src = "- dash item\n* star item\n\n- - -\n\n1. numbered item\n";
        let list_plan = build_export_plan(list_src.as_bytes()).expect("list and break");
        assert_eq!(
            list_rows(&list_plan),
            vec![
                (
                    ExportBlockRole::ListItem,
                    1,
                    false,
                    "- dash item".to_string()
                ),
                (
                    ExportBlockRole::ListItem,
                    2,
                    false,
                    "* star item".to_string()
                ),
                (ExportBlockRole::Blank, 3, false, String::new()),
                (ExportBlockRole::Paragraph, 4, false, "- - -".to_string()),
                (ExportBlockRole::Blank, 5, false, String::new()),
                (
                    ExportBlockRole::ListItem,
                    6,
                    false,
                    "1. numbered item".to_string()
                ),
            ]
        );

        // 3. Setext headings (`---` or `===` directly under a paragraph line) remain refused.
        assert_eq!(
            refusal("Setext Title\n---\nAfter\n"),
            (1, 1, 0, "setext_heading")
        );
        assert_eq!(
            refusal("Intro\n\nSubheading\n   ---\n"),
            (3, 1, 7, "setext_heading")
        );
        assert_eq!(refusal("Setext H1\n===\n"), (1, 1, 0, "setext_heading"));

        // 4. YAML front matter, 4-space first-line indent, and quoted `> ---` remain refused.
        assert_eq!(
            refusal("---\ntitle: doc\n---\nBody\n"),
            (1, 1, 0, "front_matter")
        );
        assert_eq!(refusal("    ---\n"), (1, 1, 0, "indented_code"));
        assert_eq!(refusal("> ---\n"), (1, 3, 2, "blockquote_container"));
    }
}
