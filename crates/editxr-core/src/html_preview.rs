//! Static sandboxed HTML preview planning and serialization (R935, #669).
//!
//! The preview is a read-only snapshot of one captured Markdown buffer. This module owns only the
//! pure part: the typed plan built from the existing Markdown classification and unfocused
//! projection, and the serializer that emits the generated wrapper. Files, jobs and launching live
//! in the app and fs crates.
//!
//! Enforces:
//! - R935-HTML-02: unfocused projection, declared rendered/fallback profile, source order, no
//!   silent omission of unsupported content.
//! - R935-HTML-03: separate text and attribute escaping steps and fixed allowed markup only.
//! - R935-HTML-04: exactly one `iframe` with an empty `sandbox`, early CSP in both documents.
//! - R935-HTML-07: input byte, logical-line, wrapper-byte and deadline bounds checked before the
//!   corresponding allocation or growth.

use std::fmt;
use std::time::{Duration, Instant};

use editxr_document::BufferRevision;

use crate::frame::Color;
use crate::front_matter::parse_front_matter;
use crate::link_editing::parse_links_in_line;
use crate::markdown_projection::{display_clusters, LineKind, MarkdownProjection, ProjectedGlyph};
use crate::state::DocumentKey;

/// Palette command id for the preview.
pub const PREVIEW_COMMAND_ID: &str = "preview.html";
/// Palette title for the preview.
pub const PREVIEW_COMMAND_TITLE: &str = "Preview: HTML snapshot";
/// Maximum snapshot bytes admitted (`64 KiB`).
pub const MAX_PREVIEW_SOURCE_BYTES: usize = 65_536;
/// Maximum logical lines admitted (`4,096`).
pub const MAX_PREVIEW_LOGICAL_LINES: usize = 4_096;
/// Maximum bytes of the final doubly escaped wrapper (`1 MiB`).
pub const MAX_PREVIEW_WRAPPER_BYTES: usize = 1_048_576;
/// Generation deadline (`2 seconds`).
pub const PREVIEW_GENERATION_BUDGET: Duration = Duration::from_secs(2);

/// Indexed background the projection gives inline code spans.
const CODE_BG_INDEX: u8 = 236;
/// Maximum columns in a rendered simple pipe table (`R1053-669-TBL-03`).
const MAX_SIMPLE_TABLE_COLUMNS: usize = 16;
/// Maximum body rows in a rendered simple pipe table (`R1053-669-TBL-03`).
const MAX_SIMPLE_TABLE_BODY_ROWS: usize = 256;

/// Child document policy: denies every resource load and all execution.
pub const CHILD_CSP: &str = "default-src 'none'; script-src 'none'; style-src 'none'; connect-src 'none'; img-src 'none'; font-src 'none'; media-src 'none'; object-src 'none'; frame-src 'none'; base-uri 'none'; form-action 'none'";
/// Wrapper policy: the child policy except `frame-src about:` for the sole inline srcdoc frame.
pub const WRAPPER_CSP: &str = "default-src 'none'; script-src 'none'; style-src 'none'; connect-src 'none'; img-src 'none'; font-src 'none'; media-src 'none'; object-src 'none'; frame-src about:; base-uri 'none'; form-action 'none'";

/// Immutable snapshot captured when the preview is requested (R935-HTML-01).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedPreviewSnapshot {
    /// Document-open identity at capture time.
    pub document_key: Option<DocumentKey>,
    /// Buffer revision at capture time.
    pub revision: BufferRevision,
    /// Whole canonical buffer, including unsaved and offscreen text.
    pub source_bytes: Vec<u8>,
}

/// Resource bounds (R935-HTML-07).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewLimits {
    /// Maximum snapshot bytes.
    pub max_source_bytes: usize,
    /// Maximum logical lines.
    pub max_logical_lines: usize,
    /// Maximum wrapper bytes.
    pub max_wrapper_bytes: usize,
}

impl Default for PreviewLimits {
    fn default() -> Self {
        Self {
            max_source_bytes: MAX_PREVIEW_SOURCE_BYTES,
            max_logical_lines: MAX_PREVIEW_LOGICAL_LINES,
            max_wrapper_bytes: MAX_PREVIEW_WRAPPER_BYTES,
        }
    }
}

/// Refusal or budget failure while generating a preview. No partial wrapper is ever returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewError {
    /// Snapshot exceeds the byte limit.
    SourceTooLarge {
        /// Observed bytes.
        bytes: usize,
        /// Limit.
        limit: usize,
    },
    /// Snapshot exceeds the logical line limit.
    TooManyLines {
        /// Observed lines at refusal.
        lines: usize,
        /// Limit.
        limit: usize,
    },
    /// The doubly escaped wrapper would exceed its byte limit.
    WrapperTooLarge {
        /// Limit.
        limit: usize,
    },
    /// The generation deadline passed.
    DeadlineExceeded,
    /// Snapshot is not valid UTF-8.
    InvalidUtf8,
}

impl fmt::Display for PreviewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SourceTooLarge { bytes, limit } => write!(
                f,
                "Preview refused: source size {bytes} bytes exceeds {limit}-byte limit"
            ),
            Self::TooManyLines { lines, limit } => write!(
                f,
                "Preview refused: {lines} logical lines exceeds {limit}-line limit"
            ),
            Self::WrapperTooLarge { limit } => {
                write!(f, "Preview refused: output exceeds {limit}-byte limit")
            }
            Self::DeadlineExceeded => write!(f, "Preview refused: generation exceeded 2s budget"),
            Self::InvalidUtf8 => write!(f, "Preview refused: document is not valid UTF-8"),
        }
    }
}

impl std::error::Error for PreviewError {}

/// A contiguous inline run sharing one style.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewRun {
    /// Projected visible text (delimiters and link destinations removed).
    pub text: String,
    /// Bold weight.
    pub bold: bool,
    /// Italic posture.
    pub italic: bool,
    /// Inline code span.
    pub code: bool,
    /// Strikethrough (`~~text~~`).
    pub strike: bool,
}

/// One source line of a paragraph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewLine {
    /// Styled runs of the line.
    pub runs: Vec<PreviewRun>,
    /// Whether a hard line break follows this line.
    pub hard_break: bool,
}

/// Why a block is shown as labelled escaped source instead of rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallbackKind {
    /// YAML/TOML front matter.
    FrontMatter,
    /// Bullet, ordered or task list lines.
    List,
    /// Pipe table rows.
    Table,
    /// Block quote lines.
    BlockQuote,
    /// A raw HTML block.
    RawHtml,
    /// An image reference, block or inline.
    Image,
    /// A link reference definition.
    LinkDefinition,
}

impl FallbackKind {
    /// Fixed visible label for the fallback block.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::FrontMatter => "Unsupported block: front matter (escaped source)",
            Self::List => "Unsupported block: list (escaped source)",
            Self::Table => "Unsupported block: table (escaped source)",
            Self::BlockQuote => "Unsupported block: blockquote (escaped source)",
            Self::RawHtml => "Unsupported block: raw HTML (escaped source)",
            Self::Image => "Unsupported block: image reference (escaped source)",
            Self::LinkDefinition => "Unsupported block: link definition (escaped source)",
        }
    }
}

/// One item of a rendered flat list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewListItem {
    /// The number as written for an ordered item; `None` for a bullet item.
    pub number: Option<u32>,
    /// Styled runs of the item text, marker removed.
    pub runs: Vec<PreviewRun>,
}

/// One block of the typed preview plan, in source order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewBlock {
    /// ATX or setext heading of level `1..=6`.
    Heading {
        /// Level.
        level: u8,
        /// Runs of the heading text.
        runs: Vec<PreviewRun>,
    },
    /// Paragraph of one or more source lines.
    Paragraph(Vec<PreviewLine>),
    /// Flat single-line blockquote holding one paragraph of one or more source lines.
    BlockQuote(Vec<PreviewLine>),
    /// Fenced or indented code, literal lines.
    Code {
        /// Nonempty fence info string, shown as a caption.
        info: Option<String>,
        /// Literal lines.
        lines: Vec<String>,
    },
    /// Thematic break.
    Rule,
    /// A flat list of single-line items (bullet or ordered, never mixed).
    List {
        /// Whether the items are ordered (`ol`) rather than bullets (`ul`).
        ordered: bool,
        /// Items in source order.
        items: Vec<PreviewListItem>,
    },
    /// A simple pipe table rendered as `thead` and `tbody` rows of cells.
    Table {
        /// Header cells (`th`) in column order.
        headers: Vec<Vec<PreviewRun>>,
        /// Body rows (`tr`), each holding `td` cells in column order.
        rows: Vec<Vec<Vec<PreviewRun>>>,
    },
    /// Labelled escaped source for an unsupported block.
    Fallback {
        /// Why this block is not rendered.
        kind: FallbackKind,
        /// Original source lines.
        lines: Vec<String>,
    },
}

/// Typed plan produced from one snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewPlan {
    /// Blocks in source order.
    pub blocks: Vec<PreviewBlock>,
    /// Logical lines in the snapshot.
    pub logical_lines: usize,
}

/// Generated wrapper document for one captured revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewWrapper {
    /// Originating document-open identity.
    pub document_key: Option<DocumentKey>,
    /// Captured revision.
    pub revision: BufferRevision,
    /// Complete wrapper HTML.
    pub html: String,
}

fn check_deadline(deadline: Instant) -> Result<(), PreviewError> {
    if Instant::now() > deadline {
        Err(PreviewError::DeadlineExceeded)
    } else {
        Ok(())
    }
}

struct SourceLine<'a> {
    text: &'a str,
    start: usize,
}

/// Splits on `LF`, dropping one `CR` before it; a final unterminated line counts.
fn split_lines(
    text: &str,
    max_lines: usize,
    deadline: Instant,
) -> Result<Vec<SourceLine<'_>>, PreviewError> {
    let mut lines: Vec<SourceLine<'_>> = Vec::new();
    let mut start = 0usize;
    while start < text.len() {
        if lines.len() % 256 == 0 {
            check_deadline(deadline)?;
        }
        let rest = &text[start..];
        let (raw, advance) = match rest.find('\n') {
            Some(pos) => (&rest[..pos], pos + 1),
            None => (rest, rest.len()),
        };
        if lines.len() + 1 > max_lines {
            return Err(PreviewError::TooManyLines {
                lines: lines.len() + 1,
                limit: max_lines,
            });
        }
        lines.push(SourceLine {
            text: raw.strip_suffix('\r').unwrap_or(raw),
            start,
        });
        start += advance;
    }
    Ok(lines)
}

fn is_double_tilde_at(visible: &[ProjectedGlyph], idx: usize) -> bool {
    if idx + 1 >= visible.len() {
        return false;
    }
    let first = &visible[idx];
    let second = &visible[idx + 1];
    if first.ch != '~'
        || second.ch != '~'
        || second.source_col != first.source_col + 1
        || matches!(first.bg, Color::Indexed(CODE_BG_INDEX))
        || matches!(second.bg, Color::Indexed(CODE_BG_INDEX))
    {
        return false;
    }
    let prev_adjacent_tilde = idx > 0
        && visible[idx - 1].ch == '~'
        && visible[idx - 1].source_col + 1 == first.source_col;
    let next_adjacent_tilde = idx + 2 < visible.len()
        && visible[idx + 2].ch == '~'
        && visible[idx + 2].source_col == second.source_col + 1;
    !prev_adjacent_tilde && !next_adjacent_tilde
}

fn project_tilde_strikethrough(
    glyphs: &[ProjectedGlyph],
    deadline: Instant,
) -> Result<Vec<ProjectedGlyph>, PreviewError> {
    check_deadline(deadline)?;
    let visible: Vec<ProjectedGlyph> = glyphs.iter().filter(|g| g.columns > 0).cloned().collect();
    let mut delim = vec![false; visible.len()];
    let mut struck = vec![false; visible.len()];
    let mut i = 0usize;
    while i + 1 < visible.len() {
        #[cfg(test)]
        record_tilde_scan_step();
        if i % 4096 == 0 {
            check_deadline(deadline)?;
        }
        if is_double_tilde_at(&visible, i)
            && i + 2 < visible.len()
            && !visible[i + 2].ch.is_whitespace()
        {
            check_deadline(deadline)?;
            let mut close = None;
            let mut j = i + 2;
            while j + 1 < visible.len() {
                #[cfg(test)]
                record_tilde_scan_step();
                if (j - i) % 4096 == 0 {
                    check_deadline(deadline)?;
                }
                if is_double_tilde_at(&visible, j) && !visible[j - 1].ch.is_whitespace() {
                    close = Some(j);
                    break;
                }
                j += 1;
            }
            if let Some(close_idx) = close {
                delim[i] = true;
                delim[i + 1] = true;
                delim[close_idx] = true;
                delim[close_idx + 1] = true;
                for slot in &mut struck[(i + 2)..close_idx] {
                    *slot = true;
                }
                i = close_idx + 2;
                continue;
            }
            // Closer validity (`is_double_tilde_at(&visible, j) && !visible[j - 1].ch.is_whitespace()`)
            // depends only on `j`, so once a scan from `i + 2` reaches the end of `visible` without
            // finding a closer, no later opener on this line can find a closer either.
            break;
        }
        i += 1;
    }
    Ok(visible
        .into_iter()
        .enumerate()
        .filter_map(|(idx, mut g)| {
            if delim[idx] {
                None
            } else {
                if struck[idx] {
                    g.modifiers.strikethrough = true;
                }
                Some(g)
            }
        })
        .collect())
}

#[cfg(test)]
std::thread_local! {
    static TILDE_SCAN_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn record_tilde_scan_step() {
    TILDE_SCAN_STEPS.with(|steps| steps.set(steps.get() + 1));
}

#[cfg(test)]
fn reset_tilde_scan_steps() {
    TILDE_SCAN_STEPS.with(|steps| steps.set(0));
}

#[cfg(test)]
fn read_tilde_scan_steps() -> usize {
    TILDE_SCAN_STEPS.with(std::cell::Cell::get)
}

fn glyph_runs(
    glyphs: &[ProjectedGlyph],
    heading: bool,
    deadline: Instant,
) -> Result<Vec<PreviewRun>, PreviewError> {
    let projected = project_tilde_strikethrough(glyphs, deadline)?;
    let mut runs: Vec<PreviewRun> = Vec::new();
    for glyph in &projected {
        // A heading element already carries its weight; do not repeat it as <strong>.
        let bold = !heading && glyph.modifiers.bold;
        let italic = glyph.modifiers.italic;
        let code = matches!(glyph.bg, Color::Indexed(CODE_BG_INDEX));
        let strike = glyph.modifiers.strikethrough;
        let text = glyph.text();
        if let Some(last) = runs.last_mut() {
            if last.bold == bold
                && last.italic == italic
                && last.code == code
                && last.strike == strike
            {
                last.text.push_str(&text);
                continue;
            }
        }
        runs.push(PreviewRun {
            text,
            bold,
            italic,
            code,
            strike,
        });
    }
    Ok(runs)
}

fn trim_trailing_spaces(runs: &mut Vec<PreviewRun>) {
    while let Some(last) = runs.last_mut() {
        let trimmed = last.text.trim_end_matches(' ').len();
        last.text.truncate(trimmed);
        if last.text.is_empty() {
            runs.pop();
        } else {
            break;
        }
    }
}

fn has_inline_image(text: &str) -> bool {
    parse_links_in_line(text)
        .iter()
        .any(|link| link.span.start > 0 && text.as_bytes()[link.span.start - 1] == b'!')
}

fn fallback_kind(kind: LineKind) -> Option<FallbackKind> {
    match kind {
        LineKind::ListItem { .. } => Some(FallbackKind::List),
        LineKind::Table { .. } => Some(FallbackKind::Table),
        LineKind::BlockQuote { .. } | LineKind::LazyBlockQuote { .. } => {
            Some(FallbackKind::BlockQuote)
        }
        LineKind::HtmlBlock => Some(FallbackKind::RawHtml),
        LineKind::Image { .. } => Some(FallbackKind::Image),
        LineKind::LinkDefinition => Some(FallbackKind::LinkDefinition),
        _ => None,
    }
}

/// Whether the item text after the marker opens a task checkbox, with or without text.
fn is_task_item(rest: &str) -> bool {
    ["[ ]", "[x]", "[X]"].iter().any(|open| {
        rest.strip_prefix(open)
            .is_some_and(|after| after.is_empty() || after.starts_with(' '))
    })
}

/// Walks the run of list lines that starts at `start`. Returns the index of the first line after
/// it and whether the whole run renders as lists: every line a flat, single-line item without an
/// inline image, and no non-blank continuation line right after the run.
fn list_run(
    projection: &MarkdownProjection,
    lines: &[SourceLine<'_>],
    start: usize,
) -> (usize, bool) {
    let mut ok = true;
    let mut at = start;
    while let Some(line) = lines.get(at) {
        let LineKind::ListItem { indent, .. } = projection.kind(at) else {
            break;
        };
        if indent != 0 || has_inline_image(line.text) {
            ok = false;
        }
        at += 1;
    }
    if let Some(next) = lines.get(at) {
        let continuation = !next.text.trim().is_empty()
            && matches!(
                projection.kind(at),
                LineKind::Plain | LineKind::PlainHardBreak | LineKind::IndentedCode
            );
        if continuation {
            ok = false;
        }
    }
    (at, ok)
}

fn opens_quote_block_marker(rest: &str) -> bool {
    let trimmed = rest.trim_end_matches([' ', '\t']);
    if trimmed.bytes().all(|b| b == b'=') || trimmed.bytes().all(|b| b == b'-') {
        return true;
    }
    if rest.starts_with("```") || rest.starts_with("~~~") {
        return true;
    }
    let bytes = rest.as_bytes();
    if matches!(bytes.first(), Some(b'-' | b'*' | b'+'))
        && bytes.get(1).is_none_or(|b| matches!(b, b' ' | b'\t'))
    {
        return true;
    }
    let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if (1..=9).contains(&digits)
        && matches!(bytes.get(digits), Some(b'.' | b')'))
        && bytes
            .get(digits + 1)
            .is_none_or(|b| matches!(b, b' ' | b'\t'))
    {
        return true;
    }
    let hashes = bytes.iter().take_while(|b| **b == b'#').count();
    (1..=6).contains(&hashes) && bytes.get(hashes).is_none_or(|b| matches!(b, b' ' | b'\t'))
}

fn is_simple_quote_line(line: &str, prefix_len: usize) -> bool {
    if !matches!(line.get(..prefix_len), Some(">" | "> ")) {
        return false;
    }
    let rest = &line[prefix_len..];
    if rest.trim().is_empty() || rest.starts_with([' ', '\t', '>', '|']) {
        return false;
    }
    if opens_quote_block_marker(rest)
        || is_task_item(rest)
        || has_inline_image(rest)
        || crate::tables::split_row(rest).is_some()
    {
        return false;
    }
    matches!(
        MarkdownProjection::scan_lines([rest]).kind(0),
        LineKind::Plain | LineKind::HtmlBlock
    )
}

/// Walks the run of quote lines that starts at `start`. Returns the index of the first line after
/// it and whether the whole run renders as a blockquote: every line is a depth-1 non-empty
/// `BlockQuote` without an inner block marker or inline image, no line is a `LazyBlockQuote`, and
/// no non-blank plain or indented continuation line follows the run.
fn quote_run(
    projection: &MarkdownProjection,
    lines: &[SourceLine<'_>],
    start: usize,
) -> (usize, bool) {
    let mut ok = true;
    let mut at = start;
    while let Some(line) = lines.get(at) {
        match projection.kind(at) {
            LineKind::BlockQuote { prefix_len } => {
                if !is_simple_quote_line(line.text, prefix_len) {
                    ok = false;
                }
            }
            LineKind::LazyBlockQuote { .. } => {
                ok = false;
            }
            _ => break,
        }
        at += 1;
    }
    if let Some(next) = lines.get(at) {
        let continuation = !next.text.trim().is_empty()
            && matches!(
                projection.kind(at),
                LineKind::Plain | LineKind::PlainHardBreak | LineKind::IndentedCode
            );
        if continuation {
            ok = false;
        }
    }
    (at, ok)
}

fn is_plain_line_kind(kind: LineKind) -> bool {
    matches!(kind, LineKind::Plain | LineKind::PlainHardBreak)
}

/// Whether `start` opens a table run: either classified as `LineKind::Table` by the projection or
/// reverted to plain lines by `MarkdownProjection::close_table` because a row was ragged.
fn starts_table_run(
    projection: &MarkdownProjection,
    lines: &[SourceLine<'_>],
    start: usize,
) -> bool {
    if matches!(projection.kind(start), LineKind::Table { .. }) {
        return true;
    }
    is_plain_line_kind(projection.kind(start))
        && crate::tables::split_row(lines[start].text).is_some()
        && lines.get(start + 1).is_some_and(|next| {
            is_plain_line_kind(projection.kind(start + 1))
                && crate::tables::parse_delimiter_row(next.text).is_some()
        })
}

/// Walks the table run starting at `start`. Returns the index of the first line after the table
/// and whether the table is simple (`R1053-669-TBL-01..03`).
fn table_run(
    projection: &MarkdownProjection,
    lines: &[SourceLine<'_>],
    start: usize,
) -> (usize, bool) {
    let mut end = start;
    if let LineKind::Table { id, .. } = projection.kind(start) {
        while end < lines.len()
            && matches!(projection.kind(end), LineKind::Table { id: row_id, .. } if row_id == id)
        {
            end += 1;
        }
    } else {
        end = (start + 2).min(lines.len());
        while end < lines.len()
            && is_plain_line_kind(projection.kind(end))
            && crate::tables::split_row(lines[end].text).is_some()
        {
            end += 1;
        }
    }

    let row_count = end.saturating_sub(start);
    let body_rows = row_count.saturating_sub(2);
    let header_cols = lines
        .get(start)
        .and_then(|l| crate::tables::split_row(l.text))
        .map_or(0, |s| s.cells.len());
    let has_delimiter = lines
        .get(start + 1)
        .and_then(|l| crate::tables::parse_delimiter_row(l.text))
        .is_some();

    let mut ok = row_count >= 3
        && (1..=MAX_SIMPLE_TABLE_BODY_ROWS).contains(&body_rows)
        && (1..=MAX_SIMPLE_TABLE_COLUMNS).contains(&header_cols)
        && has_delimiter;

    for line in &lines[start..end] {
        let Some(split) = crate::tables::split_row(line.text) else {
            ok = false;
            continue;
        };
        let has_escaped_pipe = split
            .cells
            .iter()
            .any(|cell| line.text[cell.clone()].contains(r"\|"));
        if split.cells.len() != header_cols || has_escaped_pipe || has_inline_image(line.text) {
            ok = false;
        }
    }

    if let Some(next) = lines.get(end) {
        let continuation = !next.text.trim().is_empty()
            && matches!(
                projection.kind(end),
                LineKind::Plain | LineKind::PlainHardBreak | LineKind::IndentedCode
            );
        if continuation {
            ok = false;
        }
    }

    (end, ok)
}

fn project_table_cells(
    line: &str,
    deadline: Instant,
) -> Result<Vec<Vec<PreviewRun>>, PreviewError> {
    let Some(split) = crate::tables::split_row(line) else {
        return Ok(Vec::new());
    };
    (0..split.cells.len())
        .map(|k| {
            let cell = &line[split.trimmed(line, k)];
            if cell.is_empty() {
                return Ok(Vec::new());
            }
            let prefixed = format!("x {cell}");
            let glyphs: Vec<ProjectedGlyph> = MarkdownProjection::scan_lines([prefixed.as_str()])
                .project_line(0, &prefixed, None)
                .into_iter()
                .filter(|g| g.source_col >= 2)
                .collect();
            glyph_runs(&glyphs, false, deadline)
        })
        .collect()
}

type PreviewTableRow = Vec<Vec<PreviewRun>>;

#[derive(Default)]
struct PlanBuilder {
    blocks: Vec<PreviewBlock>,
    paragraph: Vec<PreviewLine>,
    quote: Vec<PreviewLine>,
    /// The quote run being walked: (first line after it, whether it renders as a blockquote).
    quote_run: Option<(usize, bool)>,
    code: Option<(Option<String>, Vec<String>)>,
    indented: Vec<String>,
    fallback: Option<(FallbackKind, Vec<String>)>,
    list: Option<(bool, Vec<PreviewListItem>)>,
    /// The list run being walked: (first line after it, whether it renders as lists).
    list_run: Option<(usize, bool)>,
    table: Option<(PreviewTableRow, Vec<PreviewTableRow>)>,
    /// The table run being walked: (start line, first line after it, whether it renders as a table).
    table_run: Option<(usize, usize, bool)>,
}

impl PlanBuilder {
    fn flush_paragraph(&mut self) {
        if !self.paragraph.is_empty() {
            let mut lines = std::mem::take(&mut self.paragraph);
            if let Some(last) = lines.last_mut() {
                last.hard_break = false;
            }
            self.blocks.push(PreviewBlock::Paragraph(lines));
        }
    }

    /// Emits an open simple quote run (already bounded by `max_logical_lines` in `split_lines`).
    fn flush_quote(&mut self) {
        if !self.quote.is_empty() {
            let mut lines = std::mem::take(&mut self.quote);
            if let Some(last) = lines.last_mut() {
                last.hard_break = false;
            }
            self.blocks.push(PreviewBlock::BlockQuote(lines));
        }
    }

    fn flush_indented(&mut self) {
        if !self.indented.is_empty() {
            let lines = std::mem::take(&mut self.indented);
            self.blocks.push(PreviewBlock::Code { info: None, lines });
        }
    }

    fn flush_fallback(&mut self) {
        if let Some((kind, lines)) = self.fallback.take() {
            self.blocks.push(PreviewBlock::Fallback { kind, lines });
        }
    }

    fn flush_list(&mut self) {
        if let Some((ordered, items)) = self.list.take() {
            self.blocks.push(PreviewBlock::List { ordered, items });
        }
    }

    fn flush_table(&mut self) {
        if let Some((headers, rows)) = self.table.take() {
            self.blocks.push(PreviewBlock::Table { headers, rows });
        }
    }

    /// Ends every open run-style block except an open fence.
    fn flush_open_blocks(&mut self) {
        self.flush_paragraph();
        self.flush_quote();
        self.flush_indented();
        self.flush_fallback();
        self.flush_list();
        self.flush_table();
    }

    fn flush_all(&mut self) {
        self.flush_open_blocks();
        if let Some((info, lines)) = self.code.take() {
            self.blocks.push(PreviewBlock::Code { info, lines });
        }
    }

    fn push_fallback(&mut self, kind: FallbackKind, line: &str) {
        self.flush_paragraph();
        self.flush_quote();
        self.flush_indented();
        self.flush_list();
        self.flush_table();
        match &mut self.fallback {
            Some((open, lines)) if *open == kind => lines.push(line.to_string()),
            _ => {
                self.flush_fallback();
                self.fallback = Some((kind, vec![line.to_string()]));
            }
        }
    }
}

fn fence_info(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    let info = trimmed.trim_start_matches(['`', '~']).trim();
    normalize_label(info.chars())
}

/// Builds the typed plan from a snapshot.
///
/// # Errors
///
/// Returns [`PreviewError`] before growing buffers when a limit, the UTF-8 requirement or the
/// deadline fails.
pub fn build_preview_plan(
    snapshot: &[u8],
    limits: PreviewLimits,
    deadline: Instant,
) -> Result<PreviewPlan, PreviewError> {
    check_deadline(deadline)?;
    if snapshot.len() > limits.max_source_bytes {
        return Err(PreviewError::SourceTooLarge {
            bytes: snapshot.len(),
            limit: limits.max_source_bytes,
        });
    }
    let text = std::str::from_utf8(snapshot).map_err(|_| PreviewError::InvalidUtf8)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let lines = split_lines(text, limits.max_logical_lines, deadline)?;
    let projection = MarkdownProjection::scan_lines(lines.iter().map(|l| l.text));

    // Front matter is a labelled source block; its lines are consumed first.
    let mut first = 0usize;
    let mut builder = PlanBuilder::default();
    if let Ok(Some(block)) = parse_front_matter(text) {
        let end = block.full_span.end;
        let count = lines.iter().take_while(|l| l.start < end).count();
        if count > 0 {
            builder.blocks.push(PreviewBlock::Fallback {
                kind: FallbackKind::FrontMatter,
                lines: lines[..count].iter().map(|l| l.text.to_string()).collect(),
            });
            first = count;
        }
    }

    let mut in_fence = false;
    for idx in first..lines.len() {
        if idx % 64 == 0 {
            check_deadline(deadline)?;
        }
        let kind = projection.kind(idx);
        add_line(
            &mut builder,
            &projection,
            &lines,
            idx,
            kind,
            &mut in_fence,
            deadline,
        )?;
    }
    builder.flush_all();
    Ok(PreviewPlan {
        blocks: builder.blocks,
        logical_lines: lines.len(),
    })
}

#[allow(clippy::too_many_lines)] // one arm per classified line kind
fn add_line(
    builder: &mut PlanBuilder,
    projection: &MarkdownProjection,
    lines: &[SourceLine<'_>],
    idx: usize,
    kind: LineKind,
    in_fence: &mut bool,
    deadline: Instant,
) -> Result<(), PreviewError> {
    let line = lines[idx].text;
    // An open fence owns every line until its closing delimiter.
    if *in_fence {
        match kind {
            LineKind::FenceDelimiter => {
                *in_fence = false;
                if let Some((info, lines)) = builder.code.take() {
                    builder.blocks.push(PreviewBlock::Code { info, lines });
                }
            }
            _ => {
                if let Some((_, lines)) = &mut builder.code {
                    lines.push(line.to_string());
                }
            }
        }
        return Ok(());
    }
    if let LineKind::ListItem {
        marker_len,
        ordered,
        ..
    } = kind
    {
        let (end, renders) = match builder.list_run {
            Some((end, renders)) if idx < end => (end, renders),
            _ => list_run(projection, lines, idx),
        };
        builder.list_run = Some((end, renders));
        if renders {
            builder.flush_paragraph();
            builder.flush_quote();
            builder.flush_indented();
            builder.flush_fallback();
            builder.flush_table();
            let glyphs: Vec<ProjectedGlyph> = projection
                .project_line(idx, line, None)
                .into_iter()
                .filter(|g| g.source_col >= marker_len)
                .collect();
            let mut runs = glyph_runs(&glyphs, false, deadline)?;
            trim_trailing_spaces(&mut runs);
            let number = if ordered {
                let digits: String = line.chars().take_while(char::is_ascii_digit).collect();
                digits.parse::<u32>().ok()
            } else {
                None
            };
            match &mut builder.list {
                Some((open, items)) if *open == ordered => {
                    items.push(PreviewListItem { number, runs });
                }
                _ => {
                    builder.flush_list();
                    builder.list = Some((ordered, vec![PreviewListItem { number, runs }]));
                }
            }
            return Ok(());
        }
    }
    if let LineKind::BlockQuote { prefix_len } = kind {
        let (end, renders) = match builder.quote_run {
            Some((end, renders)) if idx < end => (end, renders),
            _ => {
                builder.flush_quote();
                quote_run(projection, lines, idx)
            }
        };
        builder.quote_run = Some((end, renders));
        if renders {
            builder.flush_paragraph();
            builder.flush_indented();
            builder.flush_fallback();
            builder.flush_list();
            builder.flush_table();
            let hard = line.ends_with("  ");
            let glyphs: Vec<ProjectedGlyph> = projection
                .project_line(idx, line, None)
                .into_iter()
                .filter(|g| g.source_col >= prefix_len)
                .collect();
            let mut runs = glyph_runs(&glyphs, false, deadline)?;
            if hard {
                trim_trailing_spaces(&mut runs);
            }
            // Line count is bounded up front by `limits.max_logical_lines` in `split_lines`.
            builder.quote.push(PreviewLine {
                runs,
                hard_break: hard,
            });
            return Ok(());
        }
    }
    let in_table = matches!(builder.table_run, Some((_, end, _)) if idx < end);
    if in_table || starts_table_run(projection, lines, idx) {
        let (start, end, renders) = match builder.table_run {
            Some((start, end, renders)) if idx < end => (start, end, renders),
            _ => {
                builder.flush_table();
                let (end, renders) = table_run(projection, lines, idx);
                (idx, end, renders)
            }
        };
        builder.table_run = Some((start, end, renders));
        if renders {
            builder.flush_paragraph();
            builder.flush_quote();
            builder.flush_indented();
            builder.flush_fallback();
            builder.flush_list();
            if idx == start {
                builder.flush_table();
                builder.table = Some((project_table_cells(line, deadline)?, Vec::new()));
            } else if idx > start + 1 {
                if let Some((_, rows)) = &mut builder.table {
                    rows.push(project_table_cells(line, deadline)?);
                }
            }
        } else {
            builder.push_fallback(FallbackKind::Table, line);
        }
        return Ok(());
    }
    if let Some(fallback) = fallback_kind(kind) {
        builder.push_fallback(fallback, line);
        return Ok(());
    }
    match kind {
        LineKind::FenceDelimiter => {
            builder.flush_open_blocks();
            *in_fence = true;
            builder.code = Some((fence_info(line), Vec::new()));
        }
        LineKind::CodeBody => {
            // A body row outside a tracked fence is still literal code.
            builder.flush_open_blocks();
            builder.indented.push(line.to_string());
        }
        LineKind::IndentedCode => {
            builder.flush_paragraph();
            builder.flush_quote();
            builder.flush_fallback();
            builder.flush_list();
            builder.flush_table();
            let stripped = line
                .strip_prefix("    ")
                .unwrap_or(line.trim_start_matches('\t'));
            builder.indented.push(stripped.to_string());
        }
        LineKind::Heading(level) | LineKind::SetextHeading(level) => {
            builder.flush_open_blocks();
            let glyphs = projection.project_line(idx, line, None);
            builder.blocks.push(PreviewBlock::Heading {
                level: level.clamp(1, 6),
                runs: glyph_runs(&glyphs, true, deadline)?,
            });
        }
        LineKind::SetextUnderline(_) => builder.flush_open_blocks(),
        LineKind::ThematicBreak => {
            builder.flush_open_blocks();
            builder.blocks.push(PreviewBlock::Rule);
        }
        _ => {
            if line.trim().is_empty() {
                builder.flush_open_blocks();
            } else if has_inline_image(line) {
                builder.push_fallback(FallbackKind::Image, line);
            } else {
                builder.flush_quote();
                builder.flush_indented();
                builder.flush_fallback();
                builder.flush_list();
                builder.flush_table();
                let hard = matches!(kind, LineKind::PlainHardBreak) || line.ends_with("  ");
                let glyphs = projection.project_line(idx, line, None);
                let mut runs = glyph_runs(&glyphs, false, deadline)?;
                if hard {
                    trim_trailing_spaces(&mut runs);
                }
                builder.paragraph.push(PreviewLine {
                    runs,
                    hard_break: hard,
                });
            }
        }
    }
    Ok(())
}

/// Bounded output buffer: refuses to grow past its limit.
struct BoundedHtml {
    buf: String,
    limit: usize,
}

impl BoundedHtml {
    fn new(limit: usize) -> Self {
        Self {
            buf: String::new(),
            limit,
        }
    }

    fn push(&mut self, s: &str) -> Result<(), PreviewError> {
        if self.buf.len().saturating_add(s.len()) > self.limit {
            return Err(PreviewError::WrapperTooLarge { limit: self.limit });
        }
        self.buf.push_str(s);
        Ok(())
    }

    /// Escapes `text` for an HTML text node or a quoted attribute value.
    fn push_escaped(&mut self, text: &str, deadline: Instant) -> Result<(), PreviewError> {
        for (i, ch) in text.chars().enumerate() {
            if i % 4096 == 0 {
                check_deadline(deadline)?;
            }
            let mut tmp = [0u8; 4];
            let piece: &str = match ch {
                '&' => "&amp;",
                '<' => "&lt;",
                '>' => "&gt;",
                '"' => "&quot;",
                '\'' => "&#39;",
                '\0' => "\u{fffd}",
                other => other.encode_utf8(&mut tmp),
            };
            self.push(piece)?;
        }
        Ok(())
    }
}

/// Escapes `text` for HTML text content (and quoted attribute values).
#[must_use]
pub fn escape_html(text: &str) -> String {
    let mut out = BoundedHtml::new(usize::MAX);
    // Unbounded limit and a far deadline cannot fail.
    let _ = out.push_escaped(text, Instant::now() + Duration::from_secs(3600));
    out.buf
}

fn push_runs(
    out: &mut BoundedHtml,
    runs: &[PreviewRun],
    deadline: Instant,
) -> Result<(), PreviewError> {
    for run in runs {
        if run.strike {
            out.push("<del>")?;
        }
        if run.bold {
            out.push("<strong>")?;
        }
        if run.italic {
            out.push("<em>")?;
        }
        if run.code {
            out.push("<code>")?;
        }
        out.push_escaped(&run.text, deadline)?;
        if run.code {
            out.push("</code>")?;
        }
        if run.italic {
            out.push("</em>")?;
        }
        if run.bold {
            out.push("</strong>")?;
        }
        if run.strike {
            out.push("</del>")?;
        }
    }
    Ok(())
}

fn push_lines(
    out: &mut BoundedHtml,
    lines: &[String],
    deadline: Instant,
) -> Result<(), PreviewError> {
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            out.push("\n")?;
        }
        out.push_escaped(line, deadline)?;
    }
    Ok(())
}

/// Serializes paragraph lines into `out` within its `limit` and `deadline`.
fn push_paragraph(
    out: &mut BoundedHtml,
    lines: &[PreviewLine],
    deadline: Instant,
) -> Result<(), PreviewError> {
    out.push("<p>")?;
    for (i, line) in lines.iter().enumerate() {
        check_deadline(deadline)?;
        if i > 0 {
            out.push("\n")?;
        }
        push_runs(out, &line.runs, deadline)?;
        if line.hard_break {
            out.push("<br>")?;
        }
    }
    // Bounded by `out.limit` inside `BoundedHtml::push`.
    out.push("</p>")
}

fn push_block(
    out: &mut BoundedHtml,
    block: &PreviewBlock,
    deadline: Instant,
) -> Result<(), PreviewError> {
    check_deadline(deadline)?;
    match block {
        PreviewBlock::Heading { level, runs } => {
            let tag = format!("h{}", (*level).clamp(1, 6));
            out.push("<")?;
            out.push(&tag)?;
            out.push(">")?;
            push_runs(out, runs, deadline)?;
            out.push("</")?;
            out.push(&tag)?;
            out.push(">")?;
        }
        PreviewBlock::Paragraph(lines) => push_paragraph(out, lines, deadline)?,
        PreviewBlock::BlockQuote(lines) => {
            // Bounded by `out.limit` inside `BoundedHtml::push`.
            out.push("<blockquote>")?;
            push_paragraph(out, lines, deadline)?;
            out.push("</blockquote>")?;
        }
        PreviewBlock::Code { info, lines } => {
            if let Some(info) = info {
                out.push("<p><em>Code fence: ")?;
                out.push_escaped(info, deadline)?;
                out.push("</em></p>")?;
            }
            out.push("<pre><code>")?;
            push_lines(out, lines, deadline)?;
            out.push("</code></pre>")?;
        }
        PreviewBlock::Rule => out.push("<hr>")?,
        PreviewBlock::List { ordered, items } => {
            let tag = if *ordered { "ol" } else { "ul" };
            out.push("<")?;
            out.push(tag)?;
            out.push(">")?;
            for item in items {
                check_deadline(deadline)?;
                match item.number {
                    Some(number) => {
                        out.push("<li value=\"")?;
                        out.push(&number.to_string())?;
                        out.push("\">")?;
                    }
                    None => out.push("<li>")?,
                }
                push_runs(out, &item.runs, deadline)?;
                out.push("</li>")?;
            }
            out.push("</")?;
            out.push(tag)?;
            out.push(">")?;
        }
        PreviewBlock::Table { headers, rows } => {
            out.push("<table><thead><tr>")?;
            for cell in headers {
                check_deadline(deadline)?;
                out.push("<th>")?;
                push_runs(out, cell, deadline)?;
                out.push("</th>")?;
            }
            out.push("</tr></thead><tbody>")?;
            for row in rows {
                check_deadline(deadline)?;
                out.push("<tr>")?;
                for cell in row {
                    check_deadline(deadline)?;
                    out.push("<td>")?;
                    push_runs(out, cell, deadline)?;
                    out.push("</td>")?;
                }
                out.push("</tr>")?;
            }
            out.push("</tbody></table>")?;
        }
        PreviewBlock::Fallback { kind, lines } => {
            out.push("<section><p><strong>")?;
            out.push(kind.label())?;
            out.push("</strong></p><pre>")?;
            push_lines(out, lines, deadline)?;
            out.push("</pre></section>")?;
        }
    }
    Ok(())
}

/// Maximum Unicode scalar values in the normalized first-H1 `<title>` label, including `U+2026`
/// when clipped (`PV-HTMLH1-03`).
const MAX_TITLE_LABEL_SCALARS: usize = 80;

fn is_bidi_formatting_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

fn is_title_space_or_control(ch: char) -> bool {
    ch.is_control() || ch.is_whitespace() || matches!(ch, '\u{2028}' | '\u{2029}')
}

fn normalize_heading_label(runs: &[PreviewRun]) -> Option<String> {
    normalize_label(runs.iter().flat_map(|run| run.text.chars()))
}

fn normalize_label(chars: impl Iterator<Item = char>) -> Option<String> {
    let mut norm = String::new();
    let mut scalars = 0usize;
    let mut pending_space = false;
    for ch in chars {
        if is_bidi_formatting_control(ch) {
            continue;
        }
        if is_title_space_or_control(ch) {
            if scalars > 0 {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            pending_space = false;
            norm.push(' ');
            scalars += 1;
        }
        norm.push(ch);
        scalars += 1;
        if scalars > MAX_TITLE_LABEL_SCALARS {
            break;
        }
    }
    if norm.is_empty() {
        return None;
    }
    if scalars > MAX_TITLE_LABEL_SCALARS {
        let mut kept_scalars = 0usize;
        let mut cut_byte = 0usize;
        for (_, cluster, _) in display_clusters(&norm) {
            let cluster_scalars = cluster.chars().count();
            if kept_scalars + cluster_scalars < MAX_TITLE_LABEL_SCALARS {
                kept_scalars += cluster_scalars;
                cut_byte += cluster.len();
            } else {
                break;
            }
        }
        norm.truncate(cut_byte);
        norm.push('\u{2026}');
    }
    Some(norm)
}

fn first_h1_title_label(plan: &PreviewPlan) -> Option<String> {
    plan.blocks.iter().find_map(|block| match block {
        PreviewBlock::Heading { level: 1, runs } => normalize_heading_label(runs),
        _ => None,
    })
}

fn serialize_child(
    plan: &PreviewPlan,
    revision: BufferRevision,
    limit: usize,
    deadline: Instant,
) -> Result<String, PreviewError> {
    let title_label = first_h1_title_label(plan);
    let mut out = BoundedHtml::new(limit);
    out.push("<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">")?;
    out.push("<meta http-equiv=\"Content-Security-Policy\" content=\"")?;
    out.push(CHILD_CSP)?;
    out.push("\"><title>editxr HTML preview, snapshot of revision ")?;
    out.push(&revision.get().to_string())?;
    if let Some(label) = title_label.as_deref() {
        out.push(": ")?;
        out.push_escaped(label, deadline)?;
    }
    out.push("</title></head><body><p><strong>editxr HTML preview</strong>: read-only static snapshot of revision ")?;
    out.push(&revision.get().to_string())?;
    out.push("</p><hr>")?;
    for block in &plan.blocks {
        push_block(&mut out, block, deadline)?;
    }
    out.push("</body></html>")?;
    Ok(out.buf)
}

/// Serializes the plan into the wrapper: one empty-sandbox `iframe` whose `srcdoc` holds the
/// escaped child document. The child is text-escaped first, then escaped again as an attribute.
///
/// # Errors
///
/// Returns [`PreviewError`] if the child or the final wrapper would exceed the byte limit or the
/// deadline passes. Nothing partial is returned.
pub fn serialize_preview_wrapper(
    plan: &PreviewPlan,
    revision: BufferRevision,
    limits: PreviewLimits,
    deadline: Instant,
) -> Result<String, PreviewError> {
    let title_label = first_h1_title_label(plan);
    let child = serialize_child(plan, revision, limits.max_wrapper_bytes, deadline)?;
    let mut out = BoundedHtml::new(limits.max_wrapper_bytes);
    out.push("<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">")?;
    out.push("<meta http-equiv=\"Content-Security-Policy\" content=\"")?;
    out.push(WRAPPER_CSP)?;
    out.push("\"><title>editxr HTML preview, snapshot of revision ")?;
    out.push(&revision.get().to_string())?;
    if let Some(label) = title_label.as_deref() {
        out.push(": ")?;
        out.push_escaped(label, deadline)?;
    }
    // Fixed presentational size: the CSP forbids style, and the default frame is only 300x150.
    out.push("</title></head><body><iframe sandbox=\"\" width=\"100%\" height=\"900\" srcdoc=\"")?;
    out.push_escaped(&child, deadline)?;
    out.push("\"></iframe></body></html>")?;
    Ok(out.buf)
}

/// Builds the wrapper for a captured snapshot.
///
/// # Errors
///
/// Returns [`PreviewError`] when a limit, the deadline or the UTF-8 requirement fails.
pub fn build_preview_wrapper(
    snapshot: &CapturedPreviewSnapshot,
    limits: PreviewLimits,
    deadline: Instant,
) -> Result<PreviewWrapper, PreviewError> {
    let plan = build_preview_plan(&snapshot.source_bytes, limits, deadline)?;
    let html = serialize_preview_wrapper(&plan, snapshot.revision, limits, deadline)?;
    Ok(PreviewWrapper {
        document_key: snapshot.document_key,
        revision: snapshot.revision,
        html,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- independent minimal HTML tokenizer (test only; shares no code with the serializer) ----

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Tok {
        Start(String, Vec<(String, String)>),
        End(String),
        Text(String),
    }

    fn decode_entities(raw: &str) -> String {
        let mut out = String::new();
        let mut rest = raw;
        while let Some(pos) = rest.find('&') {
            out.push_str(&rest[..pos]);
            let tail = &rest[pos..];
            let semi = tail.find(';').expect("entity must end with ;");
            let name = &tail[1..semi];
            match name {
                "amp" => out.push('&'),
                "lt" => out.push('<'),
                "gt" => out.push('>'),
                "quot" => out.push('"'),
                "#39" => out.push('\''),
                other => panic!("unexpected entity &{other};"),
            }
            rest = &tail[semi + 1..];
        }
        out.push_str(rest);
        out
    }

    fn tokenize(html: &str) -> Vec<Tok> {
        let mut toks = Vec::new();
        let mut rest = html;
        while !rest.is_empty() {
            if let Some(stripped) = rest.strip_prefix('<') {
                if let Some(after) = stripped.strip_prefix("!doctype html>") {
                    rest = after;
                    continue;
                }
                if let Some(end) = stripped.strip_prefix('/') {
                    let close = end.find('>').expect("unterminated end tag");
                    toks.push(Tok::End(end[..close].to_string()));
                    rest = &end[close + 1..];
                    continue;
                }
                let mut chars = stripped.char_indices();
                let name_end = chars
                    .find(|(_, c)| c.is_whitespace() || *c == '>')
                    .map(|(i, _)| i)
                    .expect("unterminated tag");
                let name = stripped[..name_end].to_string();
                assert!(
                    name.chars().all(|c| c.is_ascii_alphanumeric()),
                    "odd tag name {name:?}"
                );
                let mut cursor = &stripped[name_end..];
                let mut attrs = Vec::new();
                loop {
                    cursor = cursor.trim_start();
                    if let Some(after) = cursor.strip_prefix('>') {
                        rest = after;
                        break;
                    }
                    let eq = cursor.find('=').expect("attribute without value");
                    let key = cursor[..eq].trim().to_string();
                    let after_eq = &cursor[eq + 1..];
                    let after_quote = after_eq.strip_prefix('"').expect("unquoted attribute");
                    let close = after_quote.find('"').expect("unterminated attribute");
                    attrs.push((key, decode_entities(&after_quote[..close])));
                    cursor = &after_quote[close + 1..];
                }
                toks.push(Tok::Start(name, attrs));
            } else {
                let end = rest.find('<').unwrap_or(rest.len());
                toks.push(Tok::Text(decode_entities(&rest[..end])));
                rest = &rest[end..];
            }
        }
        toks
    }

    fn wrapper_for(src: &str) -> String {
        let snap = CapturedPreviewSnapshot {
            document_key: None,
            revision: BufferRevision::from_u64(7),
            source_bytes: src.as_bytes().to_vec(),
        };
        build_preview_wrapper(&snap, PreviewLimits::default(), far())
            .unwrap()
            .html
    }

    fn far() -> Instant {
        Instant::now() + Duration::from_secs(30)
    }

    /// Returns (wrapper tokens, child tokens, raw child text).
    fn decode(html: &str) -> (Vec<Tok>, Vec<Tok>, String) {
        let outer = tokenize(html);
        let srcdoc: Vec<String> = outer
            .iter()
            .filter_map(|t| match t {
                Tok::Start(n, attrs) if n == "iframe" => attrs
                    .iter()
                    .find(|(k, _)| k == "srcdoc")
                    .map(|(_, v)| v.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(srcdoc.len(), 1, "exactly one srcdoc frame");
        let child = tokenize(&srcdoc[0]);
        (outer, child, srcdoc[0].clone())
    }

    const ALLOWED_CHILD_TAGS: &[&str] = &[
        "html",
        "head",
        "meta",
        "title",
        "body",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "p",
        "blockquote",
        "br",
        "strong",
        "em",
        "code",
        "del",
        "pre",
        "hr",
        "section",
        "ul",
        "ol",
        "li",
        "table",
        "thead",
        "tbody",
        "tr",
        "th",
        "td",
    ];

    fn body_text(toks: &[Tok]) -> String {
        let mut in_body = false;
        let mut out = String::new();
        for t in toks {
            match t {
                Tok::Start(n, _) if n == "body" => in_body = true,
                Tok::Text(s) if in_body => out.push_str(s),
                _ => {}
            }
        }
        out
    }

    fn assert_child_allowlist(child: &[Tok]) {
        for t in child {
            if let Tok::Start(n, attrs) = t {
                assert!(
                    ALLOWED_CHILD_TAGS.contains(&n.as_str()),
                    "tag {n} not allowed"
                );
                if n == "meta" {
                    let keys: Vec<_> = attrs.iter().map(|(k, _)| k.as_str()).collect();
                    assert!(
                        keys == ["charset"] || keys == ["http-equiv", "content"],
                        "meta attrs {keys:?}"
                    );
                } else if n == "html" {
                    assert_eq!(attrs, &vec![("lang".to_string(), "en".to_string())]);
                } else if n == "li" {
                    // The only attribute the child may carry besides html/meta: a digits-only value.
                    assert!(
                        attrs.is_empty()
                            || (attrs.len() == 1
                                && attrs[0].0 == "value"
                                && !attrs[0].1.is_empty()
                                && attrs[0].1.chars().all(|c| c.is_ascii_digit())),
                        "li attrs {attrs:?}"
                    );
                } else {
                    assert!(attrs.is_empty(), "tag {n} must carry no attributes");
                }
            }
        }
    }

    // traceability: untraced - R935-HTML-03/04 wrapper structure (#669)
    // mutant: drop the sandbox attribute, or give it a token, or emit a second iframe
    #[test]
    fn wrapper_has_exactly_one_empty_sandbox_srcdoc_frame_and_early_policies() {
        let html = wrapper_for("# Title\n\nbody\n");
        let (outer, child, raw_child) = decode(&html);
        let frames: Vec<_> = outer
            .iter()
            .filter_map(|t| match t {
                Tok::Start(n, a) if n == "iframe" => Some(a.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(frames.len(), 1);
        let keys: Vec<_> = frames[0].iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["sandbox", "width", "height", "srcdoc"]);
        assert_eq!(frames[0][0].1, "", "sandbox must be empty: no allow tokens");
        assert_eq!(frames[0][1].1, "100%");
        assert_eq!(frames[0][2].1, "900");
        // No script, no other frame-like element, no URL-bearing attribute anywhere.
        for t in outer.iter().chain(child.iter()) {
            if let Tok::Start(n, attrs) = t {
                assert!(
                    !["script", "object", "embed", "form", "a", "img", "link", "base"]
                        .contains(&n.as_str()),
                    "forbidden element {n}"
                );
                for (k, _) in attrs {
                    assert!(!k.starts_with("on"), "event handler {k}");
                    assert!(!["href", "src", "action", "style", "data"].contains(&k.as_str()));
                }
            }
        }
        // Wrapper: charset then CSP, both before the frame and before any body content.
        let metas: Vec<_> = outer
            .iter()
            .filter_map(|t| match t {
                Tok::Start(n, a) if n == "meta" => Some(a.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(metas.len(), 2);
        assert_eq!(metas[0], vec![("charset".to_string(), "utf-8".to_string())]);
        assert_eq!(
            metas[1],
            vec![
                (
                    "http-equiv".to_string(),
                    "Content-Security-Policy".to_string()
                ),
                ("content".to_string(), WRAPPER_CSP.to_string())
            ]
        );
        assert!(html.find("Content-Security-Policy").unwrap() < html.find("<iframe").unwrap());
        assert!(html.find("charset").unwrap() < html.find("Content-Security-Policy").unwrap());
        // Child: the same, with the exact child policy.
        assert!(raw_child.starts_with("<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\""));
        assert!(raw_child.contains(&format!("content=\"{CHILD_CSP}\"")));
        assert!(
            raw_child.find("Content-Security-Policy").unwrap() < raw_child.find("<body>").unwrap()
        );
        assert_child_allowlist(&child);
    }

    // traceability: untraced - R935-HTML-04 exact policies
    // mutant: weaken the child or wrapper CSP (allow a resource class, drop a directive)
    #[test]
    fn policies_match_the_spec_exactly_and_differ_only_in_frame_src() {
        let directives = [
            "default-src 'none'",
            "script-src 'none'",
            "style-src 'none'",
            "connect-src 'none'",
            "img-src 'none'",
            "font-src 'none'",
            "media-src 'none'",
            "object-src 'none'",
            "frame-src 'none'",
            "base-uri 'none'",
            "form-action 'none'",
        ];
        assert_eq!(CHILD_CSP, directives.join("; "));
        let mut wrapper = directives.map(String::from);
        wrapper[8] = "frame-src about:".into();
        assert_eq!(WRAPPER_CSP, wrapper.join("; "));
        for csp in [CHILD_CSP, WRAPPER_CSP] {
            assert!(!csp.contains("unsafe") && !csp.contains("http") && !csp.contains('*'));
            assert!(!csp.contains("sandbox"), "meta sandbox is not enforced");
            assert!(!csp.contains("data:") && !csp.contains("file:"));
        }
    }

    // traceability: untraced - R935-HTML-02 supported profile and offscreen content
    // mutant: render only a bounded prefix of the buffer
    #[test]
    fn supported_profile_renders_whole_snapshot_including_offscreen_text() {
        let mut src = String::from("# Heading *one*\n\nPlain **bold** and *ital* and `code`.\n");
        for _ in 0..300 {
            src.push('\n');
        }
        src.push_str("Offscreen final paragraph.\n");
        let (_, child, _) = decode(&wrapper_for(&src));
        assert_child_allowlist(&child);
        let has = |open: &str| {
            child
                .iter()
                .any(|t| matches!(t, Tok::Start(n, _) if n == open))
        };
        assert!(has("h1") && has("strong") && has("em") && has("code") && has("p"));
        let text = body_text(&child);
        assert!(text.contains("Heading one"), "{text}");
        assert!(text.contains("Plain bold and ital and code."), "{text}");
        assert!(text.find("Plain").unwrap() < text.find("Offscreen final paragraph.").unwrap());
        assert!(text.contains("revision 7"));
        // Delimiters are projected away, not shown.
        assert!(!text.contains("**") && !text.contains('`'));
    }

    // traceability: untraced - R935-HTML-02 setext, rule, code, hard break
    // mutant: treat setext underline as paragraph text, or drop thematic break
    #[test]
    fn headings_rules_code_and_breaks_render_in_source_order() {
        let src = "Setext Title\n============\n\nfirst line  \nsecond line\\\nthird\n\n---\n\n```rust\nlet x = \"</pre>\";\n    keep indent\n```\n\n    indented <b>code</b>\n    more\n\n## Two\n";
        let (_, child, _) = decode(&wrapper_for(src));
        assert_child_allowlist(&child);
        let names: Vec<String> = child
            .iter()
            .filter_map(|t| match t {
                Tok::Start(n, _)
                    if ![
                        "html", "head", "meta", "title", "body", "strong", "em", "code",
                    ]
                    .contains(&n.as_str()) =>
                {
                    Some(n.clone())
                }
                _ => None,
            })
            .collect();
        // intro paragraph and rule are fixed chrome; then document blocks in order.
        assert_eq!(
            names,
            ["p", "hr", "h1", "p", "br", "br", "hr", "p", "pre", "pre", "h2"],
            "block order"
        );
        let text = body_text(&child);
        assert!(!text.contains("====="));
        assert!(text.contains("Setext Title"));
        assert!(text.contains("Code fence: rust"));
        assert!(text.contains("let x = \"</pre>\";\n    keep indent"));
        assert!(
            text.contains("indented <b>code</b>\nmore") || text.contains("indented <b>code</b>")
        );
        assert!(
            child
                .iter()
                .filter(|t| matches!(t, Tok::Start(n, _) if n == "br"))
                .count()
                >= 2
        );
        assert!(text.find("Setext").unwrap() < text.find("Two").unwrap());
    }

    // traceability: untraced - R935-HTML-02/03 hostile text, unsupported blocks, link destinations
    // mutant: skip text escaping, skip attribute escaping, emit link destinations or hrefs
    #[test]
    fn hostile_content_is_escaped_inert_labelled_and_in_order() {
        let src = concat!(
            "<script>alert(1)</script> & \"q\" 'a' </iframe><iframe src=x>\n",
            "\n",
            "Inline <b onclick=\"x()\">tag</b> and [file](file:///etc/passwd) [http](http://evil.test/a) ",
            "[js](javascript:alert(1)) [data](data:text/html,<script>1</script>)\n",
            "\n",
            "| a | b |\n|---|---|\n| 1 \\| 2 | 3 |\n",
            "\n",
            "![alt text](file:///secret.png)\n",
            "\n",
            "- item one\n  - item two\n",
            "\n",
            ">> quoted\n",
            "\n",
            "<div onclick=\"x()\">raw block</div>\n",
            "\n",
            "[ref]: http://ref.test/\n",
            "\n",
            "Mixed ![inline img](http://img.test/p.png) text\n",
            "\n",
            "closing </body></html> payload \" srcdoc=\"x\n",
        );
        let html = wrapper_for(src);
        assert!(!html.contains("<script"));
        assert!(!html.contains("<iframe src"));
        assert!(
            !html.contains("evil.test"),
            "destinations never reach output"
        );
        // Rendered links keep only their label; fallback blocks show source as escaped text, so
        // their destinations may appear as inert text (checked below) but never as markup.
        assert!(!html.contains("etc/passwd") && !html.contains("javascript:"));
        assert!(!html.contains("data:text/html"));
        let (outer, child, _) = decode(&html);
        assert_eq!(
            outer
                .iter()
                .filter(|t| matches!(t, Tok::Start(n, _) if n == "iframe"))
                .count(),
            1
        );
        assert_child_allowlist(&child);
        let text = body_text(&child);
        // Raw HTML survives as visible escaped text.
        assert!(text.contains("<script>alert(1)</script> & \"q\" 'a' </iframe><iframe src=x>"));
        assert!(text.contains("<b onclick=\"x()\">tag</b>"));
        // Link labels visible, destinations not.
        for label in ["file", "http", "js", "data"] {
            assert!(text.contains(label));
        }
        // Unsupported blocks labelled with original source, in original order.
        let order = [
            "Unsupported block: table",
            "| 1 \\| 2 | 3 |",
            "Unsupported block: image reference",
            "![alt text](file:///secret.png)",
            "Unsupported block: list",
            "  - item two",
            "Unsupported block: blockquote",
            ">> quoted",
            "Unsupported block: raw HTML",
            "<div onclick=\"x()\">raw block</div>",
            "Unsupported block: link definition",
            "[ref]: http://ref.test/",
            "![inline img](http://img.test/p.png)",
            "closing </body></html> payload \" srcdoc=\"x",
        ];
        let mut at = 0usize;
        for needle in order {
            let pos = text[at..]
                .find(needle)
                .unwrap_or_else(|| panic!("{needle:?} missing/out of order in {text:?}"));
            at += pos + needle.len();
        }
    }

    // traceability: untraced - R935-HTML-03 separate text then attribute escaping
    // mutant: escape the child only once (drop the attribute escape step) or only the attribute
    #[test]
    fn text_and_attribute_escaping_are_two_separate_steps() {
        let html = wrapper_for("a <b> & \"c\"\n");
        // Text step: &lt;b&gt; ; attribute step escapes the ampersands of that again.
        assert!(
            html.contains("&amp;lt;b&amp;gt; &amp;amp; &amp;quot;c&amp;quot;"),
            "{html}"
        );
        assert!(!html.contains("<b>"));
        assert_eq!(escape_html("<&>\"'\0"), "&lt;&amp;&gt;&quot;&#39;\u{fffd}");
        // After one decode the child is the text-escaped form; after two it is the source.
        let (_, child, _) = decode(&html);
        assert!(body_text(&child).contains("a <b> & \"c\""));
    }

    // traceability: untraced - R935-HTML-02 CRLF, Unicode, BOM, code truth, state independence
    // mutant: keep CR in line text, drop non-ASCII, or let caret state change the output
    #[test]
    fn crlf_unicode_and_bom_are_preserved_as_source_truth() {
        let lf = wrapper_for("# H\u{e9}llo \u{4e16}\u{754c}\n\n```\nA\n\u{1f600} b\n```\n");
        let crlf =
            wrapper_for("# H\u{e9}llo \u{4e16}\u{754c}\r\n\r\n```\r\nA\r\n\u{1f600} b\r\n```\r\n");
        let bom = {
            let mut bytes = vec![0xEF, 0xBB, 0xBF];
            bytes.extend_from_slice(
                "# H\u{e9}llo \u{4e16}\u{754c}\n\n```\nA\n\u{1f600} b\n```\n".as_bytes(),
            );
            build_preview_wrapper(
                &CapturedPreviewSnapshot {
                    document_key: None,
                    revision: BufferRevision::from_u64(7),
                    source_bytes: bytes,
                },
                PreviewLimits::default(),
                far(),
            )
            .unwrap()
            .html
        };
        assert_eq!(lf, crlf);
        assert_eq!(lf, bom);
        let (_, child, _) = decode(&lf);
        let text = body_text(&child);
        assert!(text.contains("H\u{e9}llo \u{4e16}\u{754c}"));
        assert!(text.contains("A\n\u{1f600} b"));
        assert!(!text.contains('\r'));
    }

    // traceability: untraced - R935-HTML-02 front matter and unclosed fence stay visible
    // mutant: swallow front matter, or drop an unterminated fence body
    #[test]
    fn front_matter_and_unterminated_fence_remain_visible() {
        let (_, child, _) = decode(&wrapper_for(
            "---\ntitle: T\n---\n\nbody\n\n```\nnever closed\n",
        ));
        let text = body_text(&child);
        let a = text.find("Unsupported block: front matter").unwrap();
        let b = text.find("title: T").unwrap();
        let c = text.find("body").unwrap();
        let d = text.find("never closed").unwrap();
        assert!(a < b && b < c && c < d);
    }

    // ---- flat lists (r1051-669-flat-lists) ----

    fn body_tokens(src: &str) -> Vec<Tok> {
        let (_, child, _) = decode(&wrapper_for(src));
        assert_child_allowlist(&child);
        let start = child
            .iter()
            .position(|t| matches!(t, Tok::Start(n, _) if n == "body"))
            .expect("body");
        // Skip the fixed banner paragraph and rule that open every child body.
        let rule = child[start..]
            .iter()
            .position(|t| matches!(t, Tok::Start(n, _) if n == "hr"))
            .expect("banner rule");
        child[start + rule + 1..].to_vec()
    }

    fn s(name: &str) -> Tok {
        Tok::Start(name.to_string(), Vec::new())
    }
    fn e(name: &str) -> Tok {
        Tok::End(name.to_string())
    }
    fn t(text: &str) -> Tok {
        Tok::Text(text.to_string())
    }
    fn li_value(n: &str) -> Tok {
        Tok::Start("li".to_string(), vec![("value".to_string(), n.to_string())])
    }

    // traceability: untraced - R1051-669-LIST-01 flat bullet list renders as ul/li (#669)
    // mutant: keep the labelled source fallback, drop the styling, keep the marker text
    #[test]
    fn flat_bullet_items_render_as_a_ul_with_styled_li() {
        let toks = body_tokens("- apple\n- **pear** and `fig`\n");
        let want = vec![
            s("ul"),
            s("li"),
            t("apple"),
            e("li"),
            s("li"),
            s("strong"),
            t("pear"),
            e("strong"),
            t(" and "),
            s("code"),
            t("fig"),
            e("code"),
            e("li"),
            e("ul"),
        ];
        assert_eq!(toks[..want.len()], want[..], "{toks:?}");
        let (_, child, _) = decode(&wrapper_for("- apple\n- pear\n"));
        let text = body_text(&child);
        assert!(!text.contains("Unsupported block: list"));
        assert!(!text.contains("- apple"), "marker text must not be shown");
    }

    // traceability: untraced - R1051-669-LIST-02 ordered items keep their written numbers (#669)
    // mutant: recompute the numbers, drop the value attribute, show the marker text
    #[test]
    fn flat_ordered_items_render_as_an_ol_with_written_numbers() {
        let toks = body_tokens("3. three\n7) seven\n");
        let want = [
            s("ol"),
            li_value("3"),
            t("three"),
            e("li"),
            li_value("7"),
            t("seven"),
            e("li"),
            e("ol"),
        ];
        assert_eq!(toks[..want.len()], want[..], "{toks:?}");
    }

    // traceability: untraced - R1051-669-LIST-03 kind change or blank line starts a new list (#669)
    // mutant: merge bullet and ordered items into one list, or keep a list open across a blank line
    #[test]
    fn kind_change_and_blank_line_start_new_lists_in_order() {
        let toks = body_tokens("- a\n1. b\n\n- c\n");
        let opens: Vec<&str> = toks
            .iter()
            .filter_map(|x| match x {
                Tok::Start(n, _) if n == "ul" || n == "ol" => Some(n.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(opens, ["ul", "ol", "ul"], "{toks:?}");
        let texts: Vec<&str> = toks
            .iter()
            .filter_map(|x| match x {
                Tok::Text(v) if !v.trim().is_empty() => Some(v.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, ["a", "b", "c"]);
    }

    // traceability: untraced - R1051-669-LIST-04 R1060-669-TASK-01/04 nested and continuation runs stay source while flat task runs render (#669)
    // mutant: render a nested run or a continued run as a list, or restore the flat task exclusion in list_run
    #[test]
    fn nested_task_and_continued_runs_stay_labelled_source() {
        for src in ["- a\n  - b\n", "- a\ncontinued\n", "- a\n    code\n"] {
            let (_, child, _) = decode(&wrapper_for(src));
            let text = body_text(&child);
            assert!(
                text.contains("Unsupported block: list"),
                "{src:?} -> {text:?}"
            );
            let lists = child
                .iter()
                .any(|x| matches!(x, Tok::Start(n, _) if n == "ul" || n == "ol" || n == "li"));
            assert!(!lists, "{src:?} must not render as a list");
        }
        // Control: flat bullet and flat task shapes without a blocker render as ul.
        for flat in [
            "- a\n- b\n",
            "- [ ] t\n",
            "- [x]\n",
            "* [X] done\n",
            "- a\n- [ ] t\n",
        ] {
            assert!(
                body_tokens(flat)
                    .iter()
                    .any(|x| matches!(x, Tok::Start(n, _) if n == "ul")),
                "{flat:?} must render as ul"
            );
        }
        // A run followed by a blank line and a paragraph is not a continuation.
        assert!(body_tokens("- a\n\npara\n")
            .iter()
            .any(|x| matches!(x, Tok::Start(n, _) if n == "ul")));
    }

    // traceability: untraced - R1051-669-LIST-05 hostile item text stays inert (#669)
    // mutant: skip text escaping inside items, emit link destinations, add attributes to li
    #[test]
    fn hostile_item_text_is_escaped_and_destinations_are_dropped() {
        let html = wrapper_for(
            "- <script>x</script> [l](javascript:x) </ul><b onclick=\"q\">\n1. a & b \"q\"\n",
        );
        assert!(!html.contains("<script"));
        assert!(!html.contains("javascript:"));
        let (_, child, _) = decode(&html);
        assert_child_allowlist(&child);
        let text = body_text(&child);
        assert!(
            text.contains("<script>x</script> l </ul><b onclick=\"q\">"),
            "{text:?}"
        );
        assert!(text.contains("a & b \"q\""));
        let opens = child
            .iter()
            .filter(|x| matches!(x, Tok::Start(n, _) if n == "ul"))
            .count();
        assert_eq!(opens, 1, "a payload cannot add or close lists");
    }

    // traceability: untraced - R1051-669-LIST-06 list blocks obey the same bounds (#669)
    // mutant: skip the wrapper byte bound or the deadline check for list blocks
    #[test]
    fn list_blocks_count_against_the_wrapper_bound_and_the_deadline() {
        let src = "- item number\n".repeat(400);
        let snap = CapturedPreviewSnapshot {
            document_key: None,
            revision: BufferRevision::from_u64(1),
            source_bytes: src.as_bytes().to_vec(),
        };
        let tight = PreviewLimits {
            max_wrapper_bytes: 2_000,
            ..PreviewLimits::default()
        };
        assert!(matches!(
            build_preview_wrapper(&snap, tight, far()),
            Err(PreviewError::WrapperTooLarge { .. })
        ));
        let past = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
        assert_eq!(
            build_preview_wrapper(&snap, PreviewLimits::default(), past),
            Err(PreviewError::DeadlineExceeded)
        );
        assert!(build_preview_wrapper(&snap, PreviewLimits::default(), far()).is_ok());
    }

    // traceability: untraced - R935-HTML-07 byte, line and wrapper bounds on both sides
    // mutant: off-by-one on any bound, or check after allocating
    #[test]
    fn source_line_and_wrapper_limits_pass_at_the_limit_and_fail_one_over() {
        let limits = PreviewLimits::default();
        let ok = |bytes: &[u8], l: PreviewLimits| {
            build_preview_wrapper(
                &CapturedPreviewSnapshot {
                    document_key: None,
                    revision: BufferRevision::from_u64(1),
                    source_bytes: bytes.to_vec(),
                },
                l,
                far(),
            )
        };
        let exact = vec![b'a'; MAX_PREVIEW_SOURCE_BYTES];
        assert!(ok(&exact, limits).is_ok());
        let over = vec![b'a'; MAX_PREVIEW_SOURCE_BYTES + 1];
        assert_eq!(
            ok(&over, limits).unwrap_err(),
            PreviewError::SourceTooLarge {
                bytes: MAX_PREVIEW_SOURCE_BYTES + 1,
                limit: MAX_PREVIEW_SOURCE_BYTES
            }
        );
        // Exactly 4096 lines (with and without a trailing newline) pass; 4097 fail.
        let lines_ok = "x\n".repeat(MAX_PREVIEW_LOGICAL_LINES);
        assert!(ok(lines_ok.as_bytes(), limits).is_ok());
        let no_trailing = lines_ok.trim_end_matches('\n');
        assert!(ok(no_trailing.as_bytes(), limits).is_ok());
        let lines_over = "x\n".repeat(MAX_PREVIEW_LOGICAL_LINES + 1);
        assert_eq!(
            ok(lines_over.as_bytes(), limits).unwrap_err(),
            PreviewError::TooManyLines {
                lines: MAX_PREVIEW_LOGICAL_LINES + 1,
                limit: MAX_PREVIEW_LOGICAL_LINES
            }
        );
        // Wrapper bound: the exact produced length passes, one byte less fails, no partial output.
        let produced = ok(b"# t\n\nbody <&>\n", limits).unwrap().html.len();
        let tight = PreviewLimits {
            max_wrapper_bytes: produced,
            ..limits
        };
        assert!(ok(b"# t\n\nbody <&>\n", tight).is_ok());
        let under = PreviewLimits {
            max_wrapper_bytes: produced - 1,
            ..limits
        };
        assert_eq!(
            ok(b"# t\n\nbody <&>\n", under).unwrap_err(),
            PreviewError::WrapperTooLarge {
                limit: produced - 1
            }
        );
        // Worst-case expansion stays inside the default bound: 64 KiB of quotes doubly escapes
        // to ten bytes each, and a fallback-heavy document pays label markup per block.
        let quotes = "\"".repeat(MAX_PREVIEW_SOURCE_BYTES);
        let big = ok(quotes.as_bytes(), limits).unwrap().html.len();
        assert!(big > 600_000 && big <= MAX_PREVIEW_WRAPPER_BYTES, "{big}");
        let blocks = "![a](b)\n\n".repeat(MAX_PREVIEW_LOGICAL_LINES / 2);
        match ok(blocks.as_bytes(), limits) {
            Ok(w) => assert!(w.html.len() <= MAX_PREVIEW_WRAPPER_BYTES),
            Err(e) => assert_eq!(
                e,
                PreviewError::WrapperTooLarge {
                    limit: MAX_PREVIEW_WRAPPER_BYTES
                }
            ),
        }
    }

    // traceability: untraced - R935-HTML-07 deadline and UTF-8
    // mutant: ignore the deadline, or accept invalid UTF-8
    #[test]
    fn expired_deadline_and_invalid_utf8_fail_without_a_wrapper() {
        let snap = |bytes: &[u8]| CapturedPreviewSnapshot {
            document_key: None,
            revision: BufferRevision::from_u64(1),
            source_bytes: bytes.to_vec(),
        };
        let past = Instant::now()
            .checked_sub(Duration::from_millis(5))
            .unwrap();
        assert_eq!(
            build_preview_wrapper(&snap(b"# x\n"), PreviewLimits::default(), past).unwrap_err(),
            PreviewError::DeadlineExceeded
        );
        assert_eq!(
            build_preview_wrapper(&snap(&[0xff, 0xfe, b'x']), PreviewLimits::default(), far())
                .unwrap_err(),
            PreviewError::InvalidUtf8
        );
        assert!(PreviewError::DeadlineExceeded.to_string().contains("2s"));
    }

    // traceability: untraced - R935-HTML-02 empty snapshot still yields a valid labelled wrapper
    // mutant: omit the revision label
    #[test]
    fn empty_snapshot_still_identifies_the_captured_revision() {
        let html = wrapper_for("");
        let (_, child, _) = decode(&html);
        assert!(body_text(&child).contains("revision 7"));
        assert!(html.contains("<title>editxr HTML preview, snapshot of revision 7</title>"));
    }

    // Evidence helper, not a gate: writes the production wrapper for the real-browser witness.
    // Run: EDITXR_HTML_PREVIEW_WITNESS_DIR=<dir> EDITXR_HTML_PREVIEW_WITNESS_PORT=<port> cargo test -p editxr-core witness -- --ignored
    // traceability: untraced - evidence generator for the R935-HTML-04 browser witness
    #[test]
    #[ignore = "evidence generator; needs EDITXR_HTML_PREVIEW_WITNESS_DIR"]
    fn witness_fixture_writer() {
        let Ok(dir) = std::env::var("EDITXR_HTML_PREVIEW_WITNESS_DIR") else {
            return;
        };
        let port = std::env::var("EDITXR_HTML_PREVIEW_WITNESS_PORT").unwrap_or_else(|_| "1".into());
        let mut positive = String::from("# Witness Heading\n\nPlain text with **strong words**, *emphasis words* and `inline_code()`.\n\n```\nfenced <code> & block\n```\n");
        positive.push_str(&"\nfiller paragraph\n".repeat(60));
        positive.push_str("\nOffscreen final paragraph.\n");
        let adversarial = format!(
            "# Hostile\n\n<script>document.title='pwned'</script> <img src=\"http://127.0.0.1:{port}/raw-img\"> </iframe><iframe src=\"http://127.0.0.1:{port}/raw-frame\">\n\n[http link](http://127.0.0.1:{port}/link) [file link](file:///etc/hosts) [js link](javascript:document.title='pwned') [data link](data:text/html,<script>document.title='pwned'</script>)\n\n![inline](http://127.0.0.1:{port}/inline-img)\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n- list item\n\n<form action=\"http://127.0.0.1:{port}/form\"><input></form>\n\nTail \" srcdoc=\"x\n"
        );
        for (name, src) in [
            ("positive.html", positive),
            ("adversarial.html", adversarial),
        ] {
            let wrapper = build_preview_wrapper(
                &CapturedPreviewSnapshot {
                    document_key: None,
                    revision: BufferRevision::from_u64(42),
                    source_bytes: src.into_bytes(),
                },
                PreviewLimits::default(),
                far(),
            )
            .unwrap();
            std::fs::write(std::path::Path::new(&dir).join(name), wrapper.html).unwrap();
        }
    }

    // ---- first-H1 document title (postv1-html-preview-first-h1-title, #669) ----

    fn title_text(toks: &[Tok]) -> String {
        let mut in_title = false;
        let mut count = 0usize;
        let mut out = String::new();
        for t in toks {
            match t {
                Tok::Start(n, attrs) if n == "title" => {
                    assert!(attrs.is_empty(), "title must carry no attributes");
                    in_title = true;
                    count += 1;
                }
                Tok::End(n) if n == "title" => in_title = false,
                Tok::Text(s) if in_title => out.push_str(s),
                _ => {}
            }
        }
        assert_eq!(count, 1, "exactly one <title> element");
        out
    }

    fn both_titles(html: &str) -> (String, String) {
        let (outer, child, _) = decode(html);
        assert_child_allowlist(&child);
        (title_text(&outer), title_text(&child))
    }

    fn plain_run(text: &str) -> PreviewRun {
        PreviewRun {
            text: text.to_string(),
            bold: false,
            italic: false,
            code: false,
            strike: false,
        }
    }

    // traceability: untraced - PV-HTMLH1-01/04/05 first nonempty H1 labels both titles (#669)
    // mutant: take any heading level, take last H1, stop at empty H1, or label only one document
    #[test]
    fn pv_htmlh1_01_04_first_nonempty_h1_labels_both_titles_and_ignores_other_blocks() {
        for (src, want_label) in [
            (
                "intro\n\n# First *Title*\n\n## Sub\n\n# Second\n",
                "First Title",
            ),
            ("Setext Title\n===\n\n# Later ATX\n", "Setext Title"),
            (
                "#\n\n#   \t  \n\n# \u{202e}\u{0007} \n\n# Real **Bold** `code_span` [Link](https://evil.test/path)\n\n# Trailing H1\n",
                "Real Bold code_span Link",
            ),
            ("# `only_code`\n", "only_code"),
            ("# ![Diagram](https://evil.test/img.png)\n", "Diagram"),
        ] {
            let html = wrapper_for(src);
            let (outer_title, child_title) = both_titles(&html);
            let expected = format!("editxr HTML preview, snapshot of revision 7: {want_label}");
            assert_eq!(outer_title, expected, "source {src:?}");
            assert_eq!(child_title, outer_title, "source {src:?}");
            assert!(!html.contains("evil.test"));
        }

        // Only empty/whitespace H1s or non-H1 blocks keep the unmodified revision-only title.
        for no_label_src in [
            "#\n\n# \n",
            "## H2 only\n\n```\n# not a heading\n```\n",
            "Setext H2\n---\n\n### H3\n\n    # indented code\n\n- # list item\n\n> # quote\n",
        ] {
            let unlabelled = wrapper_for(no_label_src);
            let (u_outer, u_child) = both_titles(&unlabelled);
            assert_eq!(
                u_outer, "editxr HTML preview, snapshot of revision 7",
                "source {no_label_src:?} must not add a title label"
            );
            assert_eq!(u_child, u_outer);
        }

        // Direct plan serialization proves the label derives only from PreviewPlan runs.
        let custom_plan = PreviewPlan {
            blocks: vec![
                PreviewBlock::Heading {
                    level: 2,
                    runs: vec![plain_run("Wrong H2")],
                },
                PreviewBlock::Heading {
                    level: 1,
                    runs: vec![plain_run(" \t\n\u{202e} ")],
                },
                PreviewBlock::Heading {
                    level: 1,
                    runs: vec![plain_run("Plan"), plain_run("   Label")],
                },
            ],
            logical_lines: 3,
        };
        let from_plan = serialize_preview_wrapper(
            &custom_plan,
            BufferRevision::from_u64(19),
            PreviewLimits::default(),
            far(),
        )
        .unwrap();
        let (plan_outer, plan_child) = both_titles(&from_plan);
        assert_eq!(
            plan_outer,
            "editxr HTML preview, snapshot of revision 19: Plan Label"
        );
        assert_eq!(plan_child, plan_outer);
    }

    // traceability: untraced - PV-HTMLH1-02/03 normalization and 80-scalar grapheme clipping (#669)
    // mutant: skip normalization, clip by bytes, split a grapheme cluster, or omit ellipsis
    #[test]
    fn pv_htmlh1_02_03_normalization_and_80_scalar_cluster_clipping() {
        let prefix = "editxr HTML preview, snapshot of revision 7: ";
        let label_for = |src: &str| -> String {
            let html = wrapper_for(src);
            let (outer, child) = both_titles(&html);
            assert_eq!(outer, child);
            outer
                .strip_prefix(prefix)
                .expect("expected labelled title")
                .to_string()
        };

        // Exact 79 and 80 scalar boundaries (ASCII and multi-byte UTF-8): no clipping, no ellipsis.
        let s79 = "a".repeat(MAX_TITLE_LABEL_SCALARS - 1);
        assert_eq!(label_for(&format!("# {s79}\n")), s79);
        let s80 = "a".repeat(MAX_TITLE_LABEL_SCALARS);
        assert_eq!(label_for(&format!("# {s80}\n")), s80);
        let s80_trailing = format!("# {s80}   \t\u{202e}\u{0007}  \r\n");
        assert_eq!(label_for(&s80_trailing), s80);
        let mb80 = "\u{00e9}".repeat(80); // 80 scalars, 160 UTF-8 bytes
        let mb80_label = label_for(&format!("# {mb80}\n"));
        assert_eq!(mb80_label.chars().count(), 80);
        assert!(!mb80_label.ends_with('\u{2026}'));
        assert_eq!(mb80_label, mb80);

        // 81 and 400 scalars: clipped to 79 scalars + U+2026 = 80 scalars.
        let s81 = "a".repeat(MAX_TITLE_LABEL_SCALARS + 1);
        let want_clipped_a = format!("{}\u{2026}", "a".repeat(79));
        let got_81 = label_for(&format!("# {s81}\n"));
        assert_eq!(got_81.chars().count(), 80);
        assert_eq!(got_81, want_clipped_a);
        let s400 = "x".repeat(400);
        let got_400 = label_for(&format!("# {s400}\n"));
        assert_eq!(got_400.chars().count(), 80);
        assert_eq!(got_400, format!("{}\u{2026}", "x".repeat(79)));

        // Combining-mark cluster at the cut: 78 'a' + "e\u{0301}" = 80 scalars fits unclipped;
        // adding 1 more scalar ('b', total 81) must drop the whole 2-scalar "e\u{0301}" cluster
        // rather than splitting 'e' from '\u{0301}'.
        let comb_80 = format!("{}e\u{0301}", "a".repeat(78));
        assert_eq!(label_for(&format!("# {comb_80}\n")), comb_80);
        let comb_81 = format!("{}e\u{0301}b", "a".repeat(78));
        let got_comb_81 = label_for(&format!("# {comb_81}\n"));
        assert_eq!(got_comb_81, format!("{}\u{2026}", "a".repeat(78)));
        assert_eq!(got_comb_81.chars().count(), 79);

        // ZWJ emoji cluster at the cut (3 scalars: U+1F468, U+200D, U+1F4BB):
        // At 76 'a' + emoji (79 scalars) + "xy" (81 scalars total), the emoji cluster fits before '…';
        // at 77 'a' + emoji (80 scalars) + "x" (81 scalars total), the emoji cluster is dropped whole.
        let zwj = "\u{1f468}\u{200d}\u{1f4bb}";
        let zwj_fits = format!("{}{zwj}xy", "a".repeat(76));
        let got_zwj_fits = label_for(&format!("# {zwj_fits}\n"));
        assert_eq!(got_zwj_fits, format!("{}{zwj}\u{2026}", "a".repeat(76)));
        assert_eq!(got_zwj_fits.chars().count(), 80);

        let zwj_cut = format!("{}{zwj}x", "a".repeat(77));
        let got_zwj_cut = label_for(&format!("# {zwj_cut}\n"));
        assert_eq!(got_zwj_cut, format!("{}\u{2026}", "a".repeat(77)));
        assert_eq!(got_zwj_cut.chars().count(), 78);

        // When not even the first grapheme cluster fits in 79 scalars, the label is the single U+2026.
        let giant_cluster = format!("a{}", "\u{0301}".repeat(80));
        assert_eq!(label_for(&format!("# {giant_cluster}\n")), "\u{2026}");

        // Control characters (Cc), tabs, newlines, U+2028/U+2029, bidi controls and ZWNJ/ZWJ in runs.
        let plan = PreviewPlan {
            blocks: vec![PreviewBlock::Heading {
                level: 1,
                runs: vec![PreviewRun {
                    text: " \t\u{0000}A\u{202e}B\t\n\r\u{0007}\u{001f}\u{007f}\u{0085}\u{009f}\u{2028}\u{2029} \u{061c}\u{200e}\u{200f}\u{202a}\u{202b}\u{202c}\u{202d}\u{2066}\u{2067}\u{2068}\u{2069} C\u{200c}D \u{1f469}\u{200d}\u{1f52c} \t ".into(),
                    bold: false,
                    italic: false,
                    code: false,
                    strike: false,
                }],
            }],
            logical_lines: 1,
        };
        let html = serialize_preview_wrapper(
            &plan,
            BufferRevision::from_u64(7),
            PreviewLimits::default(),
            far(),
        )
        .unwrap();
        let (outer, child) = both_titles(&html);
        assert_eq!(outer, child);
        let norm_label = outer.strip_prefix(prefix).unwrap();
        assert_eq!(norm_label, "AB C\u{200c}D \u{1f469}\u{200d}\u{1f52c}");
        assert!(!norm_label.chars().any(char::is_control));
        assert!(!norm_label.contains("  "));
    }

    // traceability: untraced - PV-HTMLH1-04/07 hostile heading text stays inert in both docs (#669)
    // mutant: skip push_escaped on the title label, or alter CSP/sandbox/allowlist
    #[test]
    fn pv_htmlh1_04_07_hostile_heading_text_stays_escaped_and_inert_in_both_documents() {
        let html = wrapper_for("# </title><script>alert(1)</script> \" & ' \u{0000} \u{202e} x\n");
        assert!(!html.contains("<script"));
        assert!(!html.contains('\0'));
        // Wrapper has single-escaped title; srcdoc has double-escaped child title; neither title
        // retains NUL or the bidi override U+202E.
        let expected_escaped =
            "&lt;/title&gt;&lt;script&gt;alert(1)&lt;/script&gt; &quot; &amp; &#39; x";
        assert!(
            html.contains(&format!(
                "<title>editxr HTML preview, snapshot of revision 7: {expected_escaped}</title>"
            )),
            "{html}"
        );
        assert!(
            html.contains(&format!(
                "&lt;title&gt;editxr HTML preview, snapshot of revision 7: {}&lt;/title&gt;",
                escape_html(expected_escaped)
            )),
            "{html}"
        );

        let (outer, child, raw_child) = decode(&html);
        assert_child_allowlist(&child);
        for t in outer.iter().chain(child.iter()) {
            if let Tok::Start(n, attrs) = t {
                assert!(
                    !["script", "object", "embed", "form", "a", "img", "link", "base"]
                        .contains(&n.as_str()),
                    "forbidden element {n}"
                );
                for (k, _) in attrs {
                    assert!(!k.starts_with("on"), "event handler {k}");
                }
            }
        }
        assert!(html.contains(&format!("content=\"{WRAPPER_CSP}\"")));
        assert!(raw_child.contains(&format!("content=\"{CHILD_CSP}\"")));

        let (outer_title, child_title) = both_titles(&html);
        assert!(!outer_title.contains('\u{202e}'));
        assert!(!outer_title.contains('\0'));
        assert_eq!(
            outer_title,
            "editxr HTML preview, snapshot of revision 7: </title><script>alert(1)</script> \" & ' x"
        );
        assert_eq!(child_title, outer_title);
    }

    // traceability: untraced - PV-HTMLH1-06 title label obeys wrapper byte limit and deadline (#669)
    // mutant: bypass BoundedHtml::push for the title label or ignore the deadline
    #[test]
    fn pv_htmlh1_06_title_label_obeys_wrapper_byte_limit_and_deadline() {
        // Same body byte length (<h2> vs <h1>), differing only in whether the <title> is labelled.
        let unlabelled_plan = PreviewPlan {
            blocks: vec![PreviewBlock::Heading {
                level: 2,
                runs: vec![PreviewRun {
                    text: "Bounded Title Label".into(),
                    bold: false,
                    italic: false,
                    code: false,
                    strike: false,
                }],
            }],
            logical_lines: 1,
        };
        let labelled_plan = PreviewPlan {
            blocks: vec![PreviewBlock::Heading {
                level: 1,
                runs: vec![PreviewRun {
                    text: "Bounded Title Label".into(),
                    bold: false,
                    italic: false,
                    code: false,
                    strike: false,
                }],
            }],
            logical_lines: 1,
        };
        let rev = BufferRevision::from_u64(7);
        let unlabelled_len =
            serialize_preview_wrapper(&unlabelled_plan, rev, PreviewLimits::default(), far())
                .unwrap()
                .len();
        let labelled_len =
            serialize_preview_wrapper(&labelled_plan, rev, PreviewLimits::default(), far())
                .unwrap()
                .len();
        assert!(
            labelled_len > unlabelled_len,
            "H1 title label must increase wrapper length over identical-body H2"
        );

        // A limit that fits the unlabelled title (same body length) or is 1 byte short of the
        // labelled wrapper must fail with WrapperTooLarge and produce no partial document.
        for limit in [unlabelled_len, labelled_len - 1] {
            let tight = PreviewLimits {
                max_wrapper_bytes: limit,
                ..PreviewLimits::default()
            };
            assert!(
                serialize_preview_wrapper(&unlabelled_plan, rev, tight, far()).is_ok(),
                "unlabelled wrapper must fit in {limit}"
            );
            assert_eq!(
                serialize_preview_wrapper(&labelled_plan, rev, tight, far()).unwrap_err(),
                PreviewError::WrapperTooLarge { limit }
            );
        }

        // Exact labelled_len succeeds.
        let exact = PreviewLimits {
            max_wrapper_bytes: labelled_len,
            ..PreviewLimits::default()
        };
        assert!(serialize_preview_wrapper(&labelled_plan, rev, exact, far()).is_ok());

        // Expired deadline fails on serialize_preview_wrapper and build_preview_wrapper.
        let past = Instant::now()
            .checked_sub(Duration::from_millis(5))
            .unwrap();
        assert_eq!(
            serialize_preview_wrapper(&labelled_plan, rev, PreviewLimits::default(), past)
                .unwrap_err(),
            PreviewError::DeadlineExceeded
        );
    }

    // ---- flat single-line blockquotes (r1052-669-html-blockquotes, #669) ----

    // traceability: untraced - R1052-669-BQ-01 simple quote run renders as blockquote/p (#669)
    // mutant: keep the labelled source fallback, drop the styling, or leave the > marker in the text
    #[test]
    fn simple_quote_run_renders_as_a_blockquote_with_one_paragraph() {
        let src = "> one **two**\n> and `three` *four*\n";
        let plan = build_preview_plan(src.as_bytes(), PreviewLimits::default(), far()).unwrap();
        assert_eq!(plan.blocks.len(), 1, "{plan:?}");
        assert!(
            matches!(&plan.blocks[0], PreviewBlock::BlockQuote(lines) if lines.len() == 2),
            "{plan:?}"
        );

        let toks = body_tokens(src);
        let want = [
            s("blockquote"),
            s("p"),
            t("one "),
            s("strong"),
            t("two"),
            e("strong"),
            t("\nand "),
            s("code"),
            t("three"),
            e("code"),
            t(" "),
            s("em"),
            t("four"),
            e("em"),
            e("p"),
            e("blockquote"),
        ];
        assert_eq!(toks[..want.len()], want[..], "{toks:?}");

        let tight = body_tokens(">tight  \n>next\n");
        let want_tight = [
            s("blockquote"),
            s("p"),
            t("tight"),
            s("br"),
            t("\nnext"),
            e("p"),
            e("blockquote"),
        ];
        assert_eq!(tight[..want_tight.len()], want_tight[..], "{tight:?}");

        let (_, child, _) = decode(&wrapper_for("> one **two**\n> and `three`\n"));
        let text = body_text(&child);
        assert!(!text.contains("Unsupported block: blockquote"), "{text:?}");
        assert!(
            !text.contains("> one") && !text.contains("> and") && !text.contains('>'),
            "quote marker text must not be shown: {text:?}"
        );
    }

    // traceability: untraced - R1052-669-BQ-02 blank line starts a new blockquote (#669)
    // mutant: keep a quote run open across a blank line and merge the two runs into one blockquote
    #[test]
    fn blank_line_separates_quote_runs_into_distinct_blockquotes() {
        let plan = build_preview_plan(b"> a\n\n> b\n", PreviewLimits::default(), far()).unwrap();
        assert_eq!(plan.blocks.len(), 2, "{plan:?}");
        let toks = body_tokens("> a\n\n> b\n");
        let want = [
            s("blockquote"),
            s("p"),
            t("a"),
            e("p"),
            e("blockquote"),
            s("blockquote"),
            s("p"),
            t("b"),
            e("p"),
            e("blockquote"),
        ];
        assert_eq!(toks[..want.len()], want[..], "{toks:?}");
    }

    // traceability: untraced - R1052-669-BQ-03 deep, empty, lazy, continued and block-marker quotes stay source (#669)
    // mutant: accept depth-2 quotes, empty quote lines, lazy continuations, or inner block markers as blockquote
    #[test]
    fn deep_empty_lazy_continued_and_block_marker_quotes_stay_labelled_source() {
        for src in [
            ">> deep\n",
            "> > deep\n",
            "> a\n>> deep\n",
            " > indented marker\n",
            ">\n",
            "> \n",
            "> a\n>\n> b\n",
            "> a\nlazy\n",
            "> a\nlazy\n> b\n",
            "> <script>x</script>\ncontinued\n",
            "> <script>x</script>\n    code\n",
            "> - item\n",
            "> * item\n",
            "> + item\n",
            "> -\n",
            "> 1. item\n",
            "> 1) item\n",
            "> 1.\n",
            "> - [ ] task\n",
            "> [ ] task\n",
            "> # heading\n",
            "> #\n",
            "> a\n> ===\n",
            "> a\n> ---\n",
            "> ---\n",
            "> ```\n",
            "> ~~~\n",
            "> | a | b |\n",
            "> a | b\n",
            "> [ref]: https://example.com\n",
            "> ![alt](img.png)\n",
            "> text ![alt](img.png)\n",
            ">     indented\n",
            ">\tindented\n",
        ] {
            let (_, child, _) = decode(&wrapper_for(src));
            let text = body_text(&child);
            assert!(
                text.contains("Unsupported block: blockquote"),
                "{src:?} -> {text:?}"
            );
            if src.starts_with("> a\n") {
                assert!(
                    text.contains("> a"),
                    "{src:?} must keep the whole run in the fallback block: {text:?}"
                );
            }
            let has_blockquote = child
                .iter()
                .any(|x| matches!(x, Tok::Start(n, _) if n == "blockquote"));
            assert!(!has_blockquote, "{src:?} must not render as a blockquote");
        }
        // Control: simple multi-line run and a run followed by a blank line + paragraph do render.
        assert!(body_tokens("> a\n> b\n")
            .iter()
            .any(|x| matches!(x, Tok::Start(n, _) if n == "blockquote")));
        assert!(body_tokens("> a\n\npara\n")
            .iter()
            .any(|x| matches!(x, Tok::Start(n, _) if n == "blockquote")));
    }

    // traceability: untraced - R1052-669-BQ-04 hostile quote text stays inert and attribute-free (#669)
    // mutant: skip text escaping in quotes, emit link destinations, or add an attribute to blockquote or p
    #[test]
    fn hostile_quote_text_is_escaped_and_destinations_are_dropped() {
        let gherkin = wrapper_for("> <script>x</script> [l](javascript:alert(1))\n");
        assert!(!gherkin.contains("<script"));
        assert!(!gherkin.contains("javascript:"));
        assert!(!gherkin.contains("alert(1)"));
        let (_, gherkin_child, gherkin_raw_child) = decode(&gherkin);
        assert_child_allowlist(&gherkin_child);
        assert!(
            gherkin_raw_child.contains("<blockquote><p>&lt;script&gt;x&lt;/script&gt; l"),
            "{gherkin_raw_child}"
        );

        let html = wrapper_for(
            "> <script>x</script> [l](javascript:x) </blockquote><p onclick=\"q\">\n> a & b \"q\" 's'\n",
        );
        assert!(!html.contains("<script"));
        assert!(!html.contains("javascript:"));
        let (_, child, raw_child) = decode(&html);
        assert_child_allowlist(&child);
        for tok in &child {
            if let Tok::Start(name, attrs) = tok {
                if name == "blockquote" || name == "p" {
                    assert!(
                        attrs.is_empty(),
                        "{name} must carry no attribute: {attrs:?}"
                    );
                }
            }
        }
        assert!(
            raw_child.contains(
                "<blockquote><p>&lt;script&gt;x&lt;/script&gt; l &lt;/blockquote&gt;&lt;p onclick=&quot;q&quot;&gt;\na &amp; b &quot;q&quot; &#39;s&#39;</p></blockquote>"
            ),
            "{raw_child}"
        );
        let text = body_text(&child);
        assert!(
            text.contains("<script>x</script> l </blockquote><p onclick=\"q\">"),
            "{text:?}"
        );
        assert!(text.contains("a & b \"q\" 's'"), "{text:?}");
        let quotes = child
            .iter()
            .filter(|x| matches!(x, Tok::Start(n, _) if n == "blockquote"))
            .count();
        assert_eq!(quotes, 1, "a payload cannot open or close blockquotes");
    }

    // traceability: untraced - R1052-669-BQ-05 quote blocks obey wrapper byte and deadline bounds (#669)
    // mutant: bypass BoundedHtml::push or skip the deadline check for blockquote blocks
    #[test]
    fn quote_blocks_count_against_the_wrapper_bound_and_the_deadline() {
        let mixed = body_tokens("# Heading\n\n> quoted line\n\n- bullet\n\npara\n");
        let block_opens: Vec<&str> = mixed
            .iter()
            .filter_map(|x| match x {
                Tok::Start(n, _) if ["h1", "blockquote", "p", "ul", "li"].contains(&n.as_str()) => {
                    Some(n.as_str())
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            block_opens,
            ["h1", "blockquote", "p", "ul", "li", "p"],
            "{mixed:?}"
        );

        let para_snap = CapturedPreviewSnapshot {
            document_key: None,
            revision: BufferRevision::from_u64(1),
            source_bytes: b"bounded quote line\n".to_vec(),
        };
        let exact_snap = CapturedPreviewSnapshot {
            document_key: None,
            revision: BufferRevision::from_u64(1),
            source_bytes: b"> bounded quote line\n".to_vec(),
        };
        let para_len = build_preview_wrapper(&para_snap, PreviewLimits::default(), far())
            .unwrap()
            .html
            .len();
        let full_len = build_preview_wrapper(&exact_snap, PreviewLimits::default(), far())
            .unwrap()
            .html
            .len();
        assert!(
            full_len > para_len,
            "blockquote wrapper ({full_len}) must exceed plain paragraph wrapper ({para_len})"
        );
        for limit in [para_len, full_len - 1] {
            let under = PreviewLimits {
                max_wrapper_bytes: limit,
                ..PreviewLimits::default()
            };
            assert!(
                build_preview_wrapper(&para_snap, under, far()).is_ok(),
                "plain paragraph must fit in {limit}"
            );
            assert_eq!(
                build_preview_wrapper(&exact_snap, under, far()).unwrap_err(),
                PreviewError::WrapperTooLarge { limit }
            );
        }
        let at_bound = PreviewLimits {
            max_wrapper_bytes: full_len,
            ..PreviewLimits::default()
        };
        assert!(build_preview_wrapper(&exact_snap, at_bound, far()).is_ok());

        let src = "> quote line\n".repeat(400);
        let snap = CapturedPreviewSnapshot {
            document_key: None,
            revision: BufferRevision::from_u64(1),
            source_bytes: src.as_bytes().to_vec(),
        };
        let tight = PreviewLimits {
            max_wrapper_bytes: 2_000,
            ..PreviewLimits::default()
        };
        assert!(matches!(
            build_preview_wrapper(&snap, tight, far()),
            Err(PreviewError::WrapperTooLarge { .. })
        ));
        let past = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
        assert_eq!(
            build_preview_wrapper(&snap, PreviewLimits::default(), past),
            Err(PreviewError::DeadlineExceeded)
        );
        assert!(build_preview_wrapper(&snap, PreviewLimits::default(), far()).is_ok());
    }

    // ---- strikethrough <del> rendering (r1059-669-html-strikethrough, #669) ----

    // traceability: untraced - R1059-669-HDEL-01 struck text renders as one <del> element and never merges with unstruck runs (#669)
    // mutant: omit strike from the glyph_runs merge comparison so struck and unstruck glyphs share one run, or omit the closing </del> tag
    #[test]
    fn r1059_669_hdel_01_struck_text_renders_as_del_element_and_splits_runs() {
        let src = "a ~~gone~~ b\n";
        let plan = build_preview_plan(src.as_bytes(), PreviewLimits::default(), far()).unwrap();
        assert_eq!(
            plan.blocks,
            vec![PreviewBlock::Paragraph(vec![PreviewLine {
                runs: vec![
                    PreviewRun {
                        text: "a ".to_string(),
                        bold: false,
                        italic: false,
                        code: false,
                        strike: false,
                    },
                    PreviewRun {
                        text: "gone".to_string(),
                        bold: false,
                        italic: false,
                        code: false,
                        strike: true,
                    },
                    PreviewRun {
                        text: " b".to_string(),
                        bold: false,
                        italic: false,
                        code: false,
                        strike: false,
                    },
                ],
                hard_break: false,
            }])]
        );

        let html = wrapper_for(src);
        let (_, child, raw_child) = decode(&html);
        assert_child_allowlist(&child);
        assert!(
            raw_child.contains("<p>a <del>gone</del> b</p>"),
            "{raw_child}"
        );
        assert_eq!(
            body_tokens(src),
            vec![
                s("p"),
                t("a "),
                s("del"),
                t("gone"),
                e("del"),
                t(" b"),
                e("p"),
                e("body"),
                e("html"),
            ]
        );
        assert!(!body_text(&child).contains("~~"));

        // Struck runs in headings, flat lists and blockquotes also wrap in <del>.
        let multi = "# ~~Head~~ plain\n\n- ~~item~~ end\n\n> ~~quote~~ end\n";
        let (_, multi_child, multi_raw) = decode(&wrapper_for(multi));
        assert_child_allowlist(&multi_child);
        assert!(
            multi_raw.contains("<h1><del>Head</del> plain</h1>"),
            "{multi_raw}"
        );
        assert!(
            multi_raw.contains("<ul><li><del>item</del> end</li></ul>"),
            "{multi_raw}"
        );
        assert!(
            multi_raw.contains("<blockquote><p><del>quote</del> end</p></blockquote>"),
            "{multi_raw}"
        );
    }

    // traceability: untraced - R1059-669-HDEL-02 text inside <del> is escaped identically to other preview text (#669)
    // mutant: write run.text unescaped inside <del>, or allow raw HTML inside struck text
    #[test]
    fn r1059_669_hdel_02_struck_text_is_escaped_and_inert() {
        let html_b = wrapper_for("~~<b>x</b>~~\n");
        let (_, child_b, raw_child_b) = decode(&html_b);
        assert_child_allowlist(&child_b);
        assert!(
            raw_child_b.contains("<p><del>&lt;b&gt;x&lt;/b&gt;</del></p>"),
            "{raw_child_b}"
        );
        assert!(!raw_child_b.contains("<b>"));

        let html_script = wrapper_for("~~<script>x</script>~~\n");
        assert!(!html_script.contains("<script>"));
        assert!(!html_script.contains("<script"));
        let (_, child_script, raw_child_script) = decode(&html_script);
        assert_child_allowlist(&child_script);
        assert!(
            raw_child_script.contains("<p><del>&lt;script&gt;x&lt;/script&gt;</del></p>"),
            "{raw_child_script}"
        );
        assert!(!raw_child_script.contains("<script>"));

        let hostile = wrapper_for("~~</del><img src=x onerror=y> & \"q\" 's'~~\n");
        let (_, child_hostile, raw_hostile) = decode(&hostile);
        assert_child_allowlist(&child_hostile);
        assert!(
            raw_hostile.contains(
                "<p><del>&lt;/del&gt;&lt;img src=x onerror=y&gt; &amp; &quot;q&quot; &#39;s&#39;</del></p>"
            ),
            "{raw_hostile}"
        );
        assert_eq!(
            body_tokens("~~</del><img src=x onerror=y> & \"q\" 's'~~\n"),
            vec![
                s("p"),
                s("del"),
                t("</del><img src=x onerror=y> & \"q\" 's'"),
                e("del"),
                e("p"),
                e("body"),
                e("html"),
            ]
        );
    }

    // traceability: untraced - R1059-669-HDEL-03 struck text combined with bold, italic or code nests <del> outermost (#669)
    // mutant: open <del> inside <strong>, <em> or <code>, or cross closing tags
    #[test]
    fn r1059_669_hdel_03_struck_text_with_bold_italic_and_code_nests_del_outermost() {
        let src = "~~**bold** and `code`~~\n";
        let html = wrapper_for(src);
        let (_, child, raw_child) = decode(&html);
        assert_child_allowlist(&child);
        assert!(
            raw_child
                .contains("<p><del><strong>bold</strong></del><del> and </del><del><code>code</code></del></p>"),
            "{raw_child}"
        );
        assert_eq!(
            body_tokens(src),
            vec![
                s("p"),
                s("del"),
                s("strong"),
                t("bold"),
                e("strong"),
                e("del"),
                s("del"),
                t(" and "),
                e("del"),
                s("del"),
                s("code"),
                t("code"),
                e("code"),
                e("del"),
                e("p"),
                e("body"),
                e("html"),
            ]
        );

        let all_styles = "~~***both*** and *ital*~~\n";
        assert_eq!(
            body_tokens(all_styles),
            vec![
                s("p"),
                s("del"),
                s("strong"),
                s("em"),
                t("both"),
                e("em"),
                e("strong"),
                e("del"),
                s("del"),
                t(" and "),
                e("del"),
                s("del"),
                s("em"),
                t("ital"),
                e("em"),
                e("del"),
                e("p"),
                e("body"),
                e("html"),
            ]
        );

        // Verify strict LIFO tag nesting and that <del> is never opened inside strong/em/code.
        for tok_stream in [body_tokens(src), body_tokens(all_styles)] {
            let mut stack: Vec<String> = Vec::new();
            for tok in tok_stream {
                match tok {
                    Tok::Start(name, _) => {
                        if name == "del" {
                            assert!(
                                !stack
                                    .iter()
                                    .any(|open| ["strong", "em", "code"].contains(&open.as_str())),
                                "<del> must be outermost relative to strong/em/code, stack={stack:?}"
                            );
                        }
                        stack.push(name);
                    }
                    Tok::End(name) if name == "body" || name == "html" => {}
                    Tok::End(name) => {
                        assert_eq!(
                            stack.pop().as_deref(),
                            Some(name.as_str()),
                            "crossed closing tag </{name}>"
                        );
                    }
                    Tok::Text(_) => {}
                }
            }
            assert!(stack.is_empty(), "unclosed tags: {stack:?}");
        }
    }

    // traceability: untraced - R1059-669-HDEL-04 documents without strikethrough produce byte-identical output (#669)
    // mutant: wrap unstruck runs in <del> or alter non-strikethrough tags
    #[test]
    fn r1059_669_hdel_04_documents_without_strikethrough_are_byte_identical() {
        let unstruck_src = concat!(
            "# Heading *one*\n\n",
            "Plain **bold** and *ital* and `code`.\n",
            "line one  \nline two\n\n",
            "---\n\n",
            "- bullet 1\n- bullet 2\n\n",
            "3. ordered\n\n",
            "> simple quote\n\n",
            "```rust\nfn main() {}\n```\n",
        );
        let plan =
            build_preview_plan(unstruck_src.as_bytes(), PreviewLimits::default(), far()).unwrap();
        for block in &plan.blocks {
            match block {
                PreviewBlock::Heading { runs, .. } => {
                    assert!(runs.iter().all(|r| !r.strike));
                }
                PreviewBlock::Paragraph(lines) | PreviewBlock::BlockQuote(lines) => {
                    assert!(lines.iter().flat_map(|l| &l.runs).all(|r| !r.strike));
                }
                PreviewBlock::List { items, .. } => {
                    assert!(items.iter().flat_map(|i| &i.runs).all(|r| !r.strike));
                }
                _ => {}
            }
        }
        let html = wrapper_for(unstruck_src);
        let (_, child, raw_child) = decode(&html);
        assert_child_allowlist(&child);
        assert!(!raw_child.contains("<del>") && !raw_child.contains("</del>"));
        assert!(!html.contains("del&gt;"));
        let expected_body = concat!(
            "<h1>Heading <em>one</em></h1>",
            "<p>Plain <strong>bold</strong> and <em>ital</em> and <code>code</code>.\n",
            "line one<br>\nline two</p>",
            "<hr>",
            "<ul><li>bullet 1</li><li>bullet 2</li></ul>",
            "<ol><li value=\"3\">ordered</li></ol>",
            "<blockquote><p>simple quote</p></blockquote>",
            "<p><em>Code fence: rust</em></p><pre><code>fn main() {}</code></pre>",
        );
        assert!(
            raw_child.ends_with(&format!("{expected_body}</body></html>")),
            "{raw_child}"
        );

        // Positive contrast on the same fixture with one struck span proves only the struck span changes.
        let with_strike = unstruck_src.replace("Plain **bold**", "Plain ~~struck~~ **bold**");
        let (_, _, raw_with_strike) = decode(&wrapper_for(&with_strike));
        assert_eq!(
            raw_with_strike,
            raw_child.replace(
                "Plain <strong>bold</strong>",
                "Plain <del>struck</del> <strong>bold</strong>"
            )
        );
    }

    // traceability: untraced - R1059-669-HDEL-05 <del> elements obey wrapper byte limit and deadline without unclosed tags (#669)
    // mutant: bypass BoundedHtml::push for <del> or </del> or ignore the deadline
    #[test]
    fn r1059_669_hdel_05_del_tags_obey_wrapper_byte_limit_and_deadline_without_unclosed_del() {
        let plain_snap = CapturedPreviewSnapshot {
            document_key: None,
            revision: BufferRevision::from_u64(1),
            source_bytes: b"bounded strike text\n".to_vec(),
        };
        let struck_snap = CapturedPreviewSnapshot {
            document_key: None,
            revision: BufferRevision::from_u64(1),
            source_bytes: b"~~bounded strike text~~\n".to_vec(),
        };
        let plain_len = build_preview_wrapper(&plain_snap, PreviewLimits::default(), far())
            .unwrap()
            .html
            .len();
        let struck_len = build_preview_wrapper(&struck_snap, PreviewLimits::default(), far())
            .unwrap()
            .html
            .len();
        assert!(
            struck_len > plain_len,
            "struck wrapper ({struck_len}) must exceed plain wrapper ({plain_len})"
        );

        // Boundary pair: struck_len succeeds with balanced <del>...</del>; struck_len - 1 and
        // plain_len fail with WrapperTooLarge and return no partial or unclosed <del>.
        let at_limit = PreviewLimits {
            max_wrapper_bytes: struck_len,
            ..PreviewLimits::default()
        };
        let ok_wrapper = build_preview_wrapper(&struck_snap, at_limit, far()).unwrap();
        let (_, ok_child, _) = decode(&ok_wrapper.html);
        assert_eq!(
            ok_child
                .iter()
                .filter(|t| matches!(t, Tok::Start(n, _) if n == "del"))
                .count(),
            1
        );
        assert_eq!(
            ok_child
                .iter()
                .filter(|t| matches!(t, Tok::End(n) if n == "del"))
                .count(),
            1
        );

        for limit in [plain_len, struck_len - 1] {
            let under = PreviewLimits {
                max_wrapper_bytes: limit,
                ..PreviewLimits::default()
            };
            assert!(
                build_preview_wrapper(&plain_snap, under, far()).is_ok(),
                "plain wrapper must fit in {limit}"
            );
            assert_eq!(
                build_preview_wrapper(&struck_snap, under, far()).unwrap_err(),
                PreviewError::WrapperTooLarge { limit }
            );
        }

        let past = Instant::now()
            .checked_sub(Duration::from_millis(5))
            .unwrap();
        assert_eq!(
            build_preview_wrapper(&struck_snap, PreviewLimits::default(), past).unwrap_err(),
            PreviewError::DeadlineExceeded
        );
    }

    // traceability: untraced - FHD6-01..03 load-safe linear tilde scan and deadline enforcement (#669)
    // mutant: rescan from every opener after an unclosed scan reaches the end, or omit check_deadline in project_tilde_strikethrough
    #[test]
    fn r1059_669_hdel_06_linear_tilde_scan_and_deadline_enforcement() {
        // 16,000 unclosed openers ("~~a " repeated 16,000 times = 64,000 bytes, inside MAX_PREVIEW_SOURCE_BYTES).
        // Each "~~" is preceded by a space after the first, so none is a valid closer.
        let mut line = "~~a ".repeat(16_000);
        line.push('\n');
        assert_eq!(line.len(), 64_001);

        // Count candidate positions visited by the actual pairing pass. This is isolated from
        // scheduler time and catches rescanning from every unclosed opener directly.
        let text = line.trim_end_matches('\n');
        let projection = MarkdownProjection::scan_lines([text]);
        let glyphs = projection.project_line(0, text, None);
        assert_eq!(glyphs.len(), 64_000);

        reset_tilde_scan_steps();
        let small = project_tilde_strikethrough(
            &glyphs[..4_000],
            Instant::now() + Duration::from_secs(120),
        )
        .expect("small unclosed-tilde scan must finish");
        let small_steps = read_tilde_scan_steps();
        assert_eq!(small.len(), 4_000);

        reset_tilde_scan_steps();
        let large = project_tilde_strikethrough(&glyphs, Instant::now() + Duration::from_secs(120))
            .expect("large unclosed-tilde scan must finish");
        let large_steps = read_tilde_scan_steps();
        assert_eq!(large.len(), 64_000);
        assert!(
            large_steps <= small_steps.saturating_mul(16).saturating_add(32),
            "16x input must visit at most 16x candidate positions plus fixed loop edges: small={small_steps}, large={large_steps}"
        );
        assert!(
            large_steps <= glyphs.len().saturating_mul(2).saturating_add(8),
            "unclosed input must be scanned linearly: {} candidate visits for {} glyphs",
            large_steps,
            glyphs.len()
        );

        let start = Instant::now();
        let hang_ceiling = Duration::from_secs(120);
        let deadline = start + hang_ceiling;
        let plan = build_preview_plan(line.as_bytes(), PreviewLimits::default(), deadline)
            .expect("64 KB unclosed-tilde line must succeed before the hang ceiling");
        let elapsed = start.elapsed();
        assert!(
            elapsed < hang_ceiling,
            "64 KB unclosed-tilde line exceeded the hang ceiling: {elapsed:?}"
        );
        assert_eq!(plan.logical_lines, 1);
        match &plan.blocks[0] {
            PreviewBlock::Paragraph(lines) => {
                assert_eq!(lines.len(), 1);
                assert_eq!(lines[0].runs.len(), 1);
                assert!(!lines[0].runs[0].strike);
            }
            other => panic!("expected paragraph block, got {other:?}"),
        }

        // Direct deadline check inside project_tilde_strikethrough on an expired deadline.
        let sample = "~~a ~~b~~\n";
        let proj = MarkdownProjection::scan_lines(["~~a ~~b~~"]);
        let glyphs = proj.project_line(0, &sample[..9], None);
        let past = Instant::now()
            .checked_sub(Duration::from_millis(5))
            .unwrap();
        assert_eq!(
            project_tilde_strikethrough(&glyphs, past).unwrap_err(),
            PreviewError::DeadlineExceeded
        );
    }

    // traceability: untraced - R1059-669-HDEL-01 P3-2 delimiter rules B4..B8 pinned (#669)
    // mutant: allow whitespace after opener (B4), allow whitespace before closer (B5), allow tildes in code spans (B6), allow triple tildes (B7), or ignore hidden syntax between tildes (B8)
    #[test]
    fn r1059_669_hdel_07_delimiter_rules_b4_to_b8_pinned() {
        for (src, want_p) in [
            // B4: opening ~~ followed by whitespace stays literal
            ("~~ spaced~~\n", "<p>~~ spaced~~</p>"),
            ("~~ ~~\n", "<p>~~ ~~</p>"),
            // B5: closing ~~ preceded by whitespace stays literal; later valid closer wins
            ("~~spaced ~~\n", "<p>~~spaced ~~</p>"),
            ("~~a ~~b~~\n", "<p><del>a ~~b</del></p>"),
            ("~~a ~~b~~ c~~\n", "<p><del>a ~~b</del> c~~</p>"),
            // B6: tildes inside inline code spans never act as strikethrough delimiters
            (
                "~~`code`~~ and `~~not~~`\n",
                "<p><del><code>code</code></del> and <code>~~not~~</code></p>",
            ),
            ("`~~` plain ~~\n", "<p><code>~~</code> plain ~~</p>"),
            ("~~plain `~~`\n", "<p>~~plain <code>~~</code></p>"),
            // B7: three or more adjacent tildes block a pair
            ("~~~triple~~~\n", "<p>~~~triple~~~</p>"),
            ("~~a~~~\n", "<p>~~a~~~</p>"),
            ("a ~~b~~~~c~~ d\n", "<p>a <del>b~~~~c</del> d</p>"),
            // B8: hidden escape syntax between two tildes blocks a pair
            ("\\~\\~esc\\~\\~\n", "<p>~~esc~~</p>"),
            ("~\\~esc~\\~\n", "<p>~~esc~~</p>"),
            ("~~a\\~\\~b~~\n", "<p><del>a~~b</del></p>"),
            // Additional probe cases: unclosed, multi-line, intra-word, link text, outer bold/italic
            ("~~unclosed\n", "<p>~~unclosed</p>"),
            ("~~line1\nline2~~\n", "<p>~~line1\nline2~~</p>"),
            ("x~~y~~z\n", "<p>x<del>y</del>z</p>"),
            ("[~~link~~](http://x.y)\n", "<p><del>link</del></p>"),
            (
                "**~~both~~** and *~~it~~*\n",
                "<p><del><strong>both</strong></del> and <del><em>it</em></del></p>",
            ),
        ] {
            let html = wrapper_for(src);
            let (_, child, raw_child) = decode(&html);
            assert_child_allowlist(&child);
            assert!(
                raw_child.contains(want_p),
                "src={src:?} expected {want_p:?} in {raw_child:?}"
            );
        }
    }

    // ---- simple pipe tables (r1053-669-html-tables, #669) ----

    // traceability: untraced - R1053-669-TBL-01 R1053-669-TBL-02 simple pipe table renders as table/thead/tbody (#669)
    // mutant: keep the labelled source fallback, render the delimiter row, drop cell trimming or inline styling
    #[test]
    fn simple_table_renders_as_table_with_thead_tbody_and_trimmed_styled_cells() {
        let src = "| a | **b** |\n| --- | :-: |\n| 1 | `two` |\n| 3 |  |\n";
        let plan = build_preview_plan(src.as_bytes(), PreviewLimits::default(), far()).unwrap();
        assert_eq!(plan.blocks.len(), 1, "{plan:?}");
        assert!(
            matches!(
                &plan.blocks[0],
                PreviewBlock::Table { headers, rows } if headers.len() == 2 && rows.len() == 2
            ),
            "{plan:?}"
        );

        let toks = body_tokens(src);
        let want = [
            s("table"),
            s("thead"),
            s("tr"),
            s("th"),
            t("a"),
            e("th"),
            s("th"),
            s("strong"),
            t("b"),
            e("strong"),
            e("th"),
            e("tr"),
            e("thead"),
            s("tbody"),
            s("tr"),
            s("td"),
            t("1"),
            e("td"),
            s("td"),
            s("code"),
            t("two"),
            e("code"),
            e("td"),
            e("tr"),
            s("tr"),
            s("td"),
            t("3"),
            e("td"),
            s("td"),
            e("td"),
            e("tr"),
            e("tbody"),
            e("table"),
        ];
        assert_eq!(toks[..want.len()], want[..], "{toks:?}");

        let (_, child, raw_child) = decode(&wrapper_for(src));
        assert!(
            raw_child.contains(
                "<table><thead><tr><th>a</th><th><strong>b</strong></th></tr></thead><tbody><tr><td>1</td><td><code>two</code></td></tr><tr><td>3</td><td></td></tr></tbody></table>"
            ),
            "{raw_child}"
        );
        let text = body_text(&child);
        assert!(!text.contains("Unsupported block: table"), "{text:?}");
        assert!(
            !text.contains('|'),
            "pipe must not appear in rendered table text: {text:?}"
        );
        assert!(
            !text.contains("---") && !text.contains(":-:"),
            "delimiter row must not appear in rendered table text: {text:?}"
        );

        // Two simple tables separated by a blank line render as two distinct tables in source order,
        // and italic styling works alongside bold and code.
        let two = "| h1 |\n| :-- |\n| *i1* |\n\n| h2 |\n| --: |\n| v2 |\n";
        let two_toks = body_tokens(two);
        let tables = two_toks
            .iter()
            .filter(|x| matches!(x, Tok::Start(n, _) if n == "table"))
            .count();
        assert_eq!(tables, 2, "{two_toks:?}");
    }

    // traceability: untraced - R1053-669-TBL-03 ragged, wide, long, escaped-pipe, imaged, bodyless and continued tables stay source (#669)
    // mutant: accept a ragged row, remove the 16-column or 256-row cap, accept an escaped pipe or inline image, or ignore a continuation line
    #[test]
    fn ragged_wide_long_escaped_pipe_imaged_header_only_and_continued_tables_stay_labelled_source()
    {
        let wide_17_header = format!(
            "| {} |\n",
            (1..=17)
                .map(|n| format!("c{n}"))
                .collect::<Vec<_>>()
                .join(" | ")
        );
        let wide_17_delim = format!(
            "| {} |\n",
            (1..=17).map(|_| "---").collect::<Vec<_>>().join(" | ")
        );
        let wide_17_body = format!(
            "| {} |\n",
            (1..=17)
                .map(|n| format!("v{n}"))
                .collect::<Vec<_>>()
                .join(" | ")
        );
        let wide_17 = format!("{wide_17_header}{wide_17_delim}{wide_17_body}");

        let long_257 = format!("| a | b |\n| --- | --- |\n{}", "| 1 | v |\n".repeat(257));

        for src in [
            // Ragged: short body row, long body row, short delimiter row, long delimiter row.
            "| a | b |\n| --- | --- |\n| 1 |\n",
            "| a | b |\n| --- | --- |\n| 1 | 2 |\n| 3 |\n",
            "| a | b |\n| --- | --- |\n| 1 | 2 | 3 |\n",
            "| a | b |\n| --- |\n| 1 | 2 |\n",
            "| a | b |\n| --- | --- | --- |\n| 1 | 2 |\n",
            // Wide: 17 columns (> 16).
            wide_17.as_str(),
            // Long: 257 body rows (> 256).
            long_257.as_str(),
            // Escaped pipe in body cell or header cell.
            "| a | b |\n| --- | --- |\n| a \\| b | 2 |\n",
            "| a \\| b | c |\n| --- | --- |\n| 1 | 2 |\n",
            // Inline image in body cell or header cell.
            "| a | b |\n| --- | --- |\n| ![i](x.png) | 2 |\n",
            "| ![i](x.png) | b |\n| --- | --- |\n| 1 | 2 |\n",
            // No body row (header + delimiter only).
            "| a | b |\n| --- | --- |\n",
            // Non-blank plain or indented continuation line immediately after the table.
            "| a | b |\n| --- | --- |\n| 1 | 2 |\ncontinued\n",
            "| a | b |\n| --- | --- |\n| 1 | 2 |\n    code\n",
        ] {
            let (_, child, _) = decode(&wrapper_for(src));
            let text = body_text(&child);
            assert!(
                text.contains("Unsupported block: table"),
                "{src:?} -> {text:?}"
            );
            let first_row = src.lines().next().unwrap();
            assert!(
                text.contains(first_row),
                "{src:?} must keep the header row in the fallback block: {text:?}"
            );
            let has_table_tag = child.iter().any(|x| {
                matches!(
                    x,
                    Tok::Start(n, _)
                        if ["table", "thead", "tbody", "tr", "th", "td"].contains(&n.as_str())
                )
            });
            assert!(!has_table_tag, "{src:?} must not render any table element");
        }

        // Exact boundary controls: 16 columns and 256 body rows DO render as a table.
        let cols_16 = {
            let h = (1..=16)
                .map(|n| format!("c{n}"))
                .collect::<Vec<_>>()
                .join(" | ");
            let d = (1..=16).map(|_| "---").collect::<Vec<_>>().join(" | ");
            let b = (1..=16)
                .map(|n| format!("v{n}"))
                .collect::<Vec<_>>()
                .join(" | ");
            format!("| {h} |\n| {d} |\n| {b} |\n")
        };
        assert!(body_tokens(&cols_16)
            .iter()
            .any(|x| matches!(x, Tok::Start(n, _) if n == "table")));

        let rows_256 = format!("| a | b |\n| --- | --- |\n{}", "| 1 | v |\n".repeat(256));
        assert!(body_tokens(&rows_256)
            .iter()
            .any(|x| matches!(x, Tok::Start(n, _) if n == "table")));
    }

    // traceability: untraced - R1053-669-TBL-04 hostile cell text stays inert and table tags carry no attributes (#669)
    // mutant: skip text escaping in cells, emit link destinations, or add an attribute to table/thead/tbody/tr/th/td
    #[test]
    fn hostile_table_cell_text_is_escaped_destinations_dropped_and_tags_carry_no_attributes() {
        let gherkin =
            wrapper_for("| h |\n| - |\n| <script>x</script> [l](javascript:alert(1)) |\n");
        assert!(!gherkin.contains("<script"));
        assert!(!gherkin.contains("javascript:"));
        assert!(!gherkin.contains("alert(1)"));
        let (_, gherkin_child, gherkin_raw_child) = decode(&gherkin);
        assert_child_allowlist(&gherkin_child);
        assert!(
            gherkin_raw_child.contains(
                "<table><thead><tr><th>h</th></tr></thead><tbody><tr><td>&lt;script&gt;x&lt;/script&gt; l)</td></tr></tbody></table>"
            ),
            "{gherkin_raw_child}"
        );

        let html = wrapper_for(
            "| <th onclick=\"q\">h</th> & \"q\" |\n| :---: |\n| <script>x</script> [l](javascript:x) </table><td align=\"left\"> 's' |\n",
        );
        assert!(!html.contains("<script"));
        assert!(!html.contains("javascript:"));
        let (_, child, raw_child) = decode(&html);
        assert_child_allowlist(&child);
        for tok in &child {
            if let Tok::Start(name, attrs) = tok {
                if ["table", "thead", "tbody", "tr", "th", "td"].contains(&name.as_str()) {
                    assert!(
                        attrs.is_empty(),
                        "{name} must carry no attribute: {attrs:?}"
                    );
                }
            }
        }
        assert!(
            raw_child.contains(
                "<table><thead><tr><th>&lt;th onclick=&quot;q&quot;&gt;h&lt;/th&gt; &amp; &quot;q&quot;</th></tr></thead><tbody><tr><td>&lt;script&gt;x&lt;/script&gt; l &lt;/table&gt;&lt;td align=&quot;left&quot;&gt; &#39;s&#39;</td></tr></tbody></table>"
            ),
            "{raw_child}"
        );
        let tables = child
            .iter()
            .filter(|x| matches!(x, Tok::Start(n, _) if n == "table"))
            .count();
        assert_eq!(tables, 1, "a cell payload cannot open or close tables");
    }

    // traceability: untraced - R1053-669-TBL-05 table blocks obey wrapper byte and deadline bounds (#669)
    // mutant: bypass BoundedHtml::push or skip the deadline check for table blocks
    #[test]
    fn table_blocks_count_against_the_wrapper_bound_and_the_deadline() {
        let mixed =
            body_tokens("# Heading\n\n> quoted line\n\n| h |\n| - |\n| c |\n\n- bullet\n\npara\n");
        let block_opens: Vec<&str> = mixed
            .iter()
            .filter_map(|x| match x {
                Tok::Start(n, _)
                    if [
                        "h1",
                        "blockquote",
                        "p",
                        "table",
                        "thead",
                        "tbody",
                        "tr",
                        "th",
                        "td",
                        "ul",
                        "li",
                    ]
                    .contains(&n.as_str()) =>
                {
                    Some(n.as_str())
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            block_opens,
            [
                "h1",
                "blockquote",
                "p",
                "table",
                "thead",
                "tr",
                "th",
                "tbody",
                "tr",
                "td",
                "ul",
                "li",
                "p"
            ],
            "{mixed:?}"
        );

        let para_snap = CapturedPreviewSnapshot {
            document_key: None,
            revision: BufferRevision::from_u64(1),
            source_bytes: b"h\nc\n".to_vec(),
        };
        let table_snap = CapturedPreviewSnapshot {
            document_key: None,
            revision: BufferRevision::from_u64(1),
            source_bytes: b"| h |\n| - |\n| c |\n".to_vec(),
        };
        let para_len = build_preview_wrapper(&para_snap, PreviewLimits::default(), far())
            .unwrap()
            .html
            .len();
        let full_len = build_preview_wrapper(&table_snap, PreviewLimits::default(), far())
            .unwrap()
            .html
            .len();
        assert!(
            full_len > para_len,
            "table wrapper ({full_len}) must exceed plain paragraph wrapper ({para_len})"
        );
        for limit in [para_len, full_len - 1] {
            let under = PreviewLimits {
                max_wrapper_bytes: limit,
                ..PreviewLimits::default()
            };
            assert!(
                build_preview_wrapper(&para_snap, under, far()).is_ok(),
                "plain paragraph must fit in {limit}"
            );
            assert_eq!(
                build_preview_wrapper(&table_snap, under, far()).unwrap_err(),
                PreviewError::WrapperTooLarge { limit }
            );
        }
        let at_bound = PreviewLimits {
            max_wrapper_bytes: full_len,
            ..PreviewLimits::default()
        };
        assert!(build_preview_wrapper(&table_snap, at_bound, far()).is_ok());

        let past = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
        assert_eq!(
            build_preview_wrapper(&table_snap, PreviewLimits::default(), past),
            Err(PreviewError::DeadlineExceeded)
        );
    }

    // ---- flat task-list items (r1060-669-html-task-list-items, #669) ----

    fn bold_run(text: &str) -> PreviewRun {
        PreviewRun {
            text: text.to_string(),
            bold: true,
            italic: false,
            code: false,
            strike: false,
        }
    }

    // traceability: untraced - R1060-669-TASK-01 R1060-669-TASK-02 flat task run renders as one list with U+2610/U+2611 glyphs and inline styles (#669)
    // mutant: restore is_task_item exclusion in list_run, drop the task glyph, or swap U+2610 and U+2611
    #[test]
    fn r1060_669_task_01_02_task_run_renders_as_one_list_with_glyphs_and_inline_styles() {
        let src = "- [ ] write\n- [x] **ship**\n- plain\n";
        let plan = build_preview_plan(src.as_bytes(), PreviewLimits::default(), far()).unwrap();
        assert_eq!(
            plan.blocks,
            vec![PreviewBlock::List {
                ordered: false,
                items: vec![
                    PreviewListItem {
                        number: None,
                        runs: vec![plain_run("\u{2610} write")],
                    },
                    PreviewListItem {
                        number: None,
                        runs: vec![plain_run("\u{2611} "), bold_run("ship")],
                    },
                    PreviewListItem {
                        number: None,
                        runs: vec![plain_run("plain")],
                    },
                ],
            }]
        );

        let html = wrapper_for(src);
        let (_, child, raw_child) = decode(&html);
        assert_child_allowlist(&child);
        assert!(!body_text(&child).contains("Unsupported block: list"));
        assert!(!raw_child.contains("[ ]") && !raw_child.contains("[x]"));
        assert_eq!(
            body_tokens(src),
            vec![
                s("ul"),
                s("li"),
                t("\u{2610} write"),
                e("li"),
                s("li"),
                t("\u{2611} "),
                s("strong"),
                t("ship"),
                e("strong"),
                e("li"),
                s("li"),
                t("plain"),
                e("li"),
                e("ul"),
                e("body"),
                e("html"),
            ]
        );

        let styled = "* [ ] *ital* and `code`\n+ [X] ~~gone~~\n";
        let (_, _, styled_raw) = decode(&wrapper_for(styled));
        assert!(
            styled_raw.contains(
                "<ul><li>\u{2610} <em>ital</em> and <code>code</code></li><li>\u{2611} <del>gone</del></li></ul>"
            ),
            "{styled_raw}"
        );
    }

    // traceability: untraced - R1060-669-TASK-01 R1060-669-TASK-02 bare task markers render glyph alone and ordered task items keep written numbers (#669)
    // mutant: restore is_task_item exclusion, drop the glyph on bare markers, swap U+2610 and U+2611, or emit extra li attributes
    #[test]
    fn r1060_669_task_01_02_bare_markers_and_ordered_task_items_render_glyphs_and_numbers() {
        for (bare_src, want_glyph) in [
            ("- [ ]\n", "\u{2610}"),
            ("- [ ]   \n", "\u{2610}"),
            ("- [x]\n", "\u{2611}"),
            ("* [X]\n", "\u{2611}"),
        ] {
            let plan =
                build_preview_plan(bare_src.as_bytes(), PreviewLimits::default(), far()).unwrap();
            assert_eq!(
                plan.blocks,
                vec![PreviewBlock::List {
                    ordered: false,
                    items: vec![PreviewListItem {
                        number: None,
                        runs: vec![plain_run(want_glyph)],
                    }],
                }],
                "bare_src={bare_src:?}"
            );
            assert_eq!(
                body_tokens(bare_src),
                vec![
                    s("ul"),
                    s("li"),
                    t(want_glyph),
                    e("li"),
                    e("ul"),
                    e("body"),
                    e("html"),
                ],
                "bare_src={bare_src:?}"
            );
        }

        let ord = "1. [X] done\n";
        let ord_plan = build_preview_plan(ord.as_bytes(), PreviewLimits::default(), far()).unwrap();
        assert_eq!(
            ord_plan.blocks,
            vec![PreviewBlock::List {
                ordered: true,
                items: vec![PreviewListItem {
                    number: Some(1),
                    runs: vec![plain_run("\u{2611} done")],
                }],
            }]
        );
        let (_, ord_child, _) = decode(&wrapper_for(ord));
        assert!(!body_text(&ord_child).contains("Unsupported block: list"));
        assert_eq!(
            body_tokens(ord),
            vec![
                s("ol"),
                li_value("1"),
                t("\u{2611} done"),
                e("li"),
                e("ol"),
                e("body"),
                e("html"),
            ]
        );

        let multi_ord = "4) [ ] open\n9. [x]\n";
        assert_eq!(
            body_tokens(multi_ord),
            vec![
                s("ol"),
                li_value("4"),
                t("\u{2610} open"),
                e("li"),
                li_value("9"),
                t("\u{2611}"),
                e("li"),
                e("ol"),
                e("body"),
                e("html"),
            ]
        );
    }

    // traceability: untraced - R1060-669-TASK-03 R1060-669-TASK-04 hostile task text stays inert with no input or task attributes while nested, imaged and continued runs stay source (#669)
    // mutant: emit input or task attributes on ul/ol/li, skip escaping, or accept nested, imaged or continued task runs in list_run
    #[test]
    fn r1060_669_task_03_04_hostile_task_text_is_inert_and_nested_imaged_or_continued_runs_stay_source(
    ) {
        let gherkin_hostile = "- [ ] <script>x</script> [l](javascript:alert(1))\n";
        let g_plan =
            build_preview_plan(gherkin_hostile.as_bytes(), PreviewLimits::default(), far())
                .unwrap();
        assert!(
            matches!(&g_plan.blocks[0], PreviewBlock::List { ordered: false, items } if items.len() == 1)
        );
        let g_html = wrapper_for(gherkin_hostile);
        assert!(!g_html.contains("<script") && !g_html.contains("<input"));
        assert!(!g_html.contains("javascript:") && !g_html.contains("alert(1)"));
        let (_, g_child, g_raw_child) = decode(&g_html);
        assert_child_allowlist(&g_child);
        assert!(
            g_raw_child.contains("<ul><li>\u{2610} &lt;script&gt;x&lt;/script&gt; l"),
            "{g_raw_child}"
        );

        let rich_hostile =
            "- [x] <input type=\"checkbox\" checked> [l](javascript:x) </li><li class=\"t\">&\"'\n3. [ ] ord\n";
        let r_html = wrapper_for(rich_hostile);
        assert!(!r_html.contains("<input") && !r_html.contains("javascript:"));
        let (_, r_child, r_raw_child) = decode(&r_html);
        assert_child_allowlist(&r_child);
        for tok in &r_child {
            if let Tok::Start(name, attrs) = tok {
                assert_ne!(name, "input", "child must carry no input element");
                match name.as_str() {
                    "ul" | "ol" => assert!(attrs.is_empty(), "{name} attrs {attrs:?}"),
                    "li" => assert!(
                        attrs.is_empty() || attrs == &vec![("value".to_string(), "3".to_string())],
                        "unexpected li attrs {attrs:?}"
                    ),
                    _ => {}
                }
            }
        }
        assert!(
            r_raw_child.contains(
                "<ul><li>\u{2611} &lt;input type=&quot;checkbox&quot; checked&gt; l &lt;/li&gt;&lt;li class=&quot;t&quot;&gt;&amp;&quot;&#39;</li></ul><ol><li value=\"3\">\u{2610} ord</li></ol>"
            ),
            "{r_raw_child}"
        );

        for (fallback_src, expected_run) in [
            (
                "- [ ] a\n  - [ ] nested\n",
                &["- [ ] a", "  - [ ] nested"][..],
            ),
            ("  - [ ] leading nested\n", &["  - [ ] leading nested"][..]),
            (
                "- plain\n  - [x] nested task\n",
                &["- plain", "  - [x] nested task"][..],
            ),
            ("- [x] a\ncontinued text\n", &["- [x] a"][..]),
            (
                "- [x] first\n- [ ] second\ncontinued text\n",
                &["- [x] first", "- [ ] second"][..],
            ),
            ("- [ ] a\n    indented continuation\n", &["- [ ] a"][..]),
            ("- [ ] ![alt](img.png)\n", &["- [ ] ![alt](img.png)"][..]),
            (
                "- [x] ok\n- [ ] see ![alt](img.png)\n",
                &["- [x] ok", "- [ ] see ![alt](img.png)"][..],
            ),
        ] {
            let fb_plan =
                build_preview_plan(fallback_src.as_bytes(), PreviewLimits::default(), far())
                    .unwrap();
            let expected_lines: Vec<String> =
                expected_run.iter().copied().map(str::to_string).collect();
            assert_eq!(
                fb_plan.blocks.first(),
                Some(&PreviewBlock::Fallback {
                    kind: FallbackKind::List,
                    lines: expected_lines,
                }),
                "fallback_src={fallback_src:?}"
            );
            if expected_run.len() == fallback_src.lines().count() {
                assert_eq!(fb_plan.blocks.len(), 1, "fallback_src={fallback_src:?}");
            }
            let (_, fb_child, _) = decode(&wrapper_for(fallback_src));
            let text = body_text(&fb_child);
            assert!(text.contains("Unsupported block: list"), "{fallback_src:?}");
            for line in fallback_src.lines() {
                assert!(text.contains(line), "missing {line:?} in {text:?}");
            }
            assert!(
                !fb_child.iter().any(
                    |x| matches!(x, Tok::Start(n, _) if ["ul", "ol", "li"].contains(&n.as_str()))
                ),
                "{fallback_src:?} must not render list elements"
            );
        }
    }

    // traceability: untraced - R1060-669-TASK-05 wrapper structure, CSPs, byte/line/deadline limits and non-task blocks stay unchanged (#669)
    // mutant: alter wrapper/CSP/non-task blocks, bypass wrapper byte or deadline checks on task items, or restore task exclusion
    #[test]
    fn r1060_669_task_05_wrapper_policies_limits_and_non_task_blocks_remain_unchanged() {
        let doc = "# Task Title\n\n- [ ] first\n- [x] second\n\n> simple quote\n\n> - [ ] quoted task\n\n| h |\n| - |\n| c |\n\n```rs\nlet x = 1;\n```\n";
        let html = wrapper_for(doc);
        let (outer, child, raw_child) = decode(&html);
        assert_child_allowlist(&child);
        assert!(html.contains(&format!("content=\"{WRAPPER_CSP}\"")));
        assert!(raw_child.contains(&format!("content=\"{CHILD_CSP}\"")));
        assert_eq!(
            both_titles(&html),
            (
                "editxr HTML preview, snapshot of revision 7: Task Title".into(),
                "editxr HTML preview, snapshot of revision 7: Task Title".into()
            )
        );
        let doc_toks = body_tokens(doc);
        let opens: Vec<&str> = doc_toks
            .iter()
            .filter_map(|x| match x {
                Tok::Start(n, _)
                    if ["h1", "ul", "li", "blockquote", "section", "table", "pre"]
                        .contains(&n.as_str()) =>
                {
                    Some(n.as_str())
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            opens,
            [
                "h1",
                "ul",
                "li",
                "li",
                "blockquote",
                "section",
                "pre",
                "table",
                "pre"
            ],
            "{opens:?}"
        );
        assert!(body_text(&child).contains("Unsupported block: blockquote"));
        assert_eq!(
            outer
                .iter()
                .filter(|t| matches!(t, Tok::Start(n, _) if n == "iframe"))
                .count(),
            1
        );

        let task_snap = CapturedPreviewSnapshot {
            document_key: None,
            revision: BufferRevision::from_u64(1),
            source_bytes: b"- [ ] bounded\n- [x] item\n".to_vec(),
        };
        let full_len = build_preview_wrapper(&task_snap, PreviewLimits::default(), far())
            .unwrap()
            .html
            .len();
        let exact = PreviewLimits {
            max_wrapper_bytes: full_len,
            ..PreviewLimits::default()
        };
        assert!(build_preview_wrapper(&task_snap, exact, far()).is_ok());
        let under = PreviewLimits {
            max_wrapper_bytes: full_len - 1,
            ..PreviewLimits::default()
        };
        assert_eq!(
            build_preview_wrapper(&task_snap, under, far()).unwrap_err(),
            PreviewError::WrapperTooLarge {
                limit: full_len - 1
            }
        );
        let past = Instant::now()
            .checked_sub(Duration::from_millis(5))
            .unwrap();
        assert_eq!(
            build_preview_wrapper(&task_snap, PreviewLimits::default(), past).unwrap_err(),
            PreviewError::DeadlineExceeded
        );
    }
}
