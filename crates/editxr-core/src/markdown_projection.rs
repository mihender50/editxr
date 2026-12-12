//! Turning Markdown source into what the reader sees (spec §11.2, INV-008).
//!
//! The editor has always drawn the document's bytes: on 2026-09-28 the founder
//! opened a `.md` in the release build and saw `# Heading`, backticks and all.
//! This module is the step that was missing — it classifies each source line,
//! decides which bytes are *syntax* rather than *content*, and hands the
//! renderer a run of glyphs that carry their own styling and remember where
//! each came from.
//!
//! # Why this lives in `editxr-core` and not in the app
//!
//! `docs/architecture/dependency-direction.toml` allows `editxr-app` to reach
//! `core`, `document`, `terminal`, `ipc`, `fs`, and `diagram` — **not**
//! `parser`, `semantic` or `projection`. `editxr-core` already depends on
//! `semantic` and `projection` (ADR-038). Putting the projection in the app
//! would have needed a new architecture edge and an ADR to justify it; putting
//! it here needs neither, and sits next to the reducer that owns the document
//! anyway.
//!
//! # Why the mapping is here rather than `editxr-projection::ProjectionMap`
//!
//! That type is real, bidirectional and tested, and it is the right tool for a
//! wrapped viewport addressed from the start of the source. The interactive
//! editor is neither: it **truncates** long lines rather than wrapping them
//! (`editor.rs`, `if screen_c >= width { break }`) and its screen row 0 is
//! `scroll_offset`, not source line 0. Routing the caret through a map that
//! wraps, while rendering with one that truncates, would agree only while
//! every line is short and the view unscrolled — and would put the caret in
//! the wrong column the first time either stopped being true.
//!
//! So rendering and caret placement are computed from **one** function here,
//! [`MarkdownProjection::project_line`]. They cannot drift, because there is
//! nothing to drift from.
//!
//! # INV-008: hidden syntax is projection only
//!
//! Nothing in this module mutates or returns source. A hidden marker is
//! *omitted from the projected glyphs*; the bytes stay exactly where they
//! were.
//!
//! Every glyph carries the `source_col` it came from, and
//! [`normalise_source_col`] is what turns that into a keystroke landing on
//! the byte the reader thought they were pointing at. The #150 review caught
//! this paragraph claiming the second half while only the first was wired:
//! `source_col` existed and **no edit path read it**. It is read now — by
//! `EditorApp::engage_caret` and `EditorApp::source_col_for_screen` — so the
//! sentence describes the code rather than the intention.

use crate::frame::{AmbiguousWidth, Color, Modifiers};
use crate::link_editing::parse_links_in_line;
use crate::tables::{parse_delimiter_row, split_row, SplitRow, TableAlignment};
use crate::terminal_harness::grapheme_width;
use editxr_projection::UnicodeSegmentation;
use std::ops::Range;

// The app reaches the shared seam through core, preserving the dependency DAG.
use editxr_projection::fragment::{admit_capacity, allocation_bytes, FragmentInput};
pub use editxr_projection::fragment::{
    FragmentContext, FragmentError, FragmentIdentity, FragmentLimits, FragmentRequest,
    FragmentSource, MarkdownCheckpoint, MarkdownCheckpointProvider, MarkdownCheckpointStart,
    MarkdownContextRequest, MarkdownProviderLimits, MarkdownReferenceUpdate, ProjectionFragment,
    ProvidedMarkdownContext,
};

/// Caller-established Markdown parser state at the bounded window's start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkdownFragmentStart {
    /// Actual document start; front matter recognition is permitted here.
    DocumentStart,
    /// Known top-level block boundary from a matching parser checkpoint.
    /// A mere physical newline does not establish this state.
    BlockBoundary,
    /// Known fenced-code checkpoint without retaining preceding text.
    FencedCode {
        /// Backtick or tilde marker from the established opening fence.
        marker: char,
        /// Opening marker run length.
        length: usize,
    },
}

/// Explicit bounded semantic context, never discovered by a prefix scan.
///
/// Callers supply an established checkpoint with their immutable source lease.
/// The adapter checks identity and anchor; it cannot establish that invented
/// parser state describes text outside the declared window. Other states,
/// such as a partially known table, need a wider bounded context starting at
/// an established boundary, or `ContextRequired`.
#[derive(Debug, Clone)]
pub struct MarkdownFragmentContext {
    /// Shared source/window identity.
    pub source: FragmentContext,
    /// Semantic state at the window start.
    pub start: MarkdownFragmentStart,
    /// At most `MAX_DEFINITIONS` established reference-label hashes.
    pub reference_hashes: Vec<u64>,
    /// Whether those hashes cover all definitions relevant to this fragment.
    pub references_complete: bool,
}

/// Optional engaged line, bound to the same immutable source as the request.
#[derive(Debug, Clone, Copy)]
pub struct RevealedFragmentCaret {
    /// Document and revision identity, never just a reused line number.
    pub identity: FragmentIdentity,
    /// Absolute canonical source line (not a fragment-relative row).
    pub source_line: usize,
    /// UTF-8 byte column in line content, permitting the end-of-line caret.
    pub byte_column: usize,
}

impl MarkdownFragmentContext {
    /// Moves a bounded provider result into core without copying its catalogue.
    /// Upstream parser/index evidence remains the authority for semantic state.
    ///
    /// # Errors
    /// Returns `ContextRequired` for a state core cannot resume.
    pub fn from_provided(
        provided: ProvidedMarkdownContext,
    ) -> Result<(FragmentRequest, Self), FragmentError> {
        let start = match provided.start {
            MarkdownCheckpointStart::DocumentStart => MarkdownFragmentStart::DocumentStart,
            MarkdownCheckpointStart::BlockBoundary => MarkdownFragmentStart::BlockBoundary,
            MarkdownCheckpointStart::FencedCode { marker, length } => {
                MarkdownFragmentStart::FencedCode { marker, length }
            }
            MarkdownCheckpointStart::Unsupported => return Err(FragmentError::ContextRequired),
        };
        Ok((
            provided.request,
            Self {
                source: provided.source,
                start,
                reference_hashes: provided.reference_hashes,
                references_complete: provided.references_complete,
            },
        ))
    }
}

/// Requested rich row; context classification never escapes in the result.
#[derive(Debug)]
pub struct MarkdownFragmentLine {
    /// Absolute canonical source line.
    pub source_line: usize,
    /// Absolute source byte offset at the beginning of that line.
    pub source_byte_start: usize,
    /// Absolute end of line content, for padding/empty-fragment caret anchors.
    pub source_byte_end: usize,
    /// First retained display column in the cold row.
    pub first_column: usize,
    /// Complete glyph clusters with original source-column offsets and styles.
    pub glyphs: Vec<ProjectedGlyph>,
}

mod inline_extras;
pub use inline_extras::LINK_FG;

/// Colour per heading level, `#` first.
///
/// **Distinct per level, and that is a correctness requirement rather than a
/// decoration.** `heading_style` used to ignore the level, so an `## H2` and
/// an `# H1` drew identical cells -- and an undo that changed one into the
/// other changed the file while the screen stayed the same. The #150 round-2
/// review found exactly that (`Ctrl+Z` on a line the caret had left), and no
/// amount of caret work fixes it while two different documents can produce
/// one frame.
///
/// All six are in the base sixteen, so they survive a terminal with no
/// 256-colour support rather than degrading to something unreadable.
const HEADING_FG_BY_LEVEL: [u8; 6] = [4, 6, 5, 2, 3, 1];

/// Foreground colour for delimiters in the raw-source view (bright black / dim grey).
/// The rendered view never uses it, engaged lines included (F-057 scopes it to raw).
pub const DELIMITER_FG: u8 = 8;

/// The colour for level `level` (1-based), clamped into the table.
fn heading_fg(level: u8) -> u8 {
    let idx = usize::from(level.max(1) - 1).min(HEADING_FG_BY_LEVEL.len() - 1);
    HEADING_FG_BY_LEVEL[idx]
}

/// Background for code. 236 is a dark grey from the 256-colour cube; the
/// acceptance check asserts only that it is *not* the default, so a terminal
/// that renders it differently still passes.
const CODE_BG: u8 = 236;

/// What a source line is, decided once per document scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    /// An ATX heading and its level: `## Title` is `Heading(2)`.
    Heading(u8),
    /// A line of three or more backticks or tildes, opening or closing a
    /// fenced block.
    FenceDelimiter,
    /// A line inside a fenced block.
    CodeBody,
    /// A line of an indented code block (`CommonMark` 4.4): four columns of
    /// indent after a blank line or another such line, outside a list. Its
    /// text is literal and its content carries the code background (#546).
    IndentedCode,
    /// A line of a raw HTML block (`CommonMark` 4.6). Drawn exactly as
    /// written, no inline markup applied (#552, spec v3.0 R-008).
    HtmlBlock,
    /// The title line of a setext heading (`Title` over `=====` or `-----`),
    /// with its level (1 for `=`, 2 for `-`). Drawn like an ATX heading of
    /// that level (#542). Only the line directly above the underline is the
    /// title; earlier lines of a longer paragraph stay plain.
    SetextHeading(u8),
    /// The `=====` or `-----` line under a setext title. Hidden in the rendered
    /// view (it draws no glyph, like a fence), shown as written on the caret
    /// line and in the raw view.
    SetextUnderline(u8),
    /// A link reference definition on a line of its own, `[label]: dest "title"`
    /// (#548). It produces no output in the rendered view.
    LinkDefinition,
    /// A paragraph line that ends in a backslash and is continued by another
    /// paragraph line: the backslash is a hard line break and is hidden in the
    /// rendered view (#547). A trailing backslash that ends its paragraph is
    /// literal and stays a `Plain` line.
    PlainHardBreak,
    /// A list item. `indent` is how many leading spaces precede the marker,
    /// `ordered` distinguishes `1.` from `-`/`*`/`+`, and `marker_len` is how
    /// many characters the marker and its trailing space occupy.
    ListItem {
        /// Leading spaces before the marker; nesting is by indent width.
        indent: usize,
        /// How many characters the marker plus its one trailing space takes.
        marker_len: usize,
        /// `1.` style rather than a bullet.
        ordered: bool,
    },
    /// A thematic break: `---`, `***`, `___`, or any of them spaced (`- - -`).
    /// Drawn as a run of rule glyphs, one per source character.
    ThematicBreak,
    /// A block quote line. `prefix_len` is how many bytes of `>` markers (and
    /// their optional whitespace columns, and up to three leading spaces)
    /// open the line; the rest is the quoted content.
    BlockQuote {
        /// Bytes of marker prefix, always on a character boundary.
        prefix_len: usize,
    },
    /// A markerless paragraph line continuing an open block quote.
    LazyBlockQuote {
        /// Number of quote markers on the preceding explicit quote line.
        depth: usize,
        /// A trailing backslash followed by another paragraph line is hidden.
        hard_break: bool,
    },
    /// An image reference `![alt](src){width=Wc height=Hc}` occupying its own
    /// line, with the footprint in cells the author asked for.
    ///
    /// Only the size lives here so that `LineKind` stays `Copy`: the alt text and
    /// the source path are re-parsed from the line when it is rendered. The
    /// projection is cached on the document revision, so that costs one parse per
    /// image per *changed* frame, not per frame.
    Image {
        /// Width in cells, border included.
        width: u16,
        /// Height in cells, border included.
        height: u16,
    },
    /// A row of a pipe table (F-009-STA-02).
    ///
    /// `id` indexes the column layout the scan kept for the table, so the row's
    /// own text is all [`MarkdownProjection::project_line`] needs. A table
    /// draws one screen row per source line (unlike an image block), so
    /// [`MarkdownProjection::screen_rows`] stays 1 and no column arithmetic in
    /// the editor changes.
    Table {
        /// Which table of the document this row belongs to, in document order.
        id: u32,
        /// Which row of the table it is.
        row: TableRow,
    },
    /// Anything else.
    Plain,
}

impl LineKind {
    /// The heading level of an ATX or setext heading line.
    #[must_use]
    pub fn heading_level(self) -> Option<u8> {
        match self {
            Self::Heading(level) | Self::SetextHeading(level) => Some(level),
            _ => None,
        }
    }
}

/// Which row of a pipe table a line is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableRow {
    /// The first line: the column names.
    Header,
    /// The line of hyphens under the header.
    Delimiter,
    /// Any line below the delimiter row.
    Body,
}

/// One glyph on its way to a cell.
///
/// `source_col` is the **byte offset of this glyph within its source line**.
///
/// Byte, not character index, and the distinction is load-bearing:
/// `EditorApp::cursor_col` is a byte offset (`current_byte_offset` adds it to
/// a sum of `line.len()`, and `end` sets it to `line.len()`), so a character
/// index here would disagree with every caret in the editor by one column per
/// earlier multi-byte character. The review of #150 caught that as finding 10;
/// the two numbers now mean the same thing.
///
/// Hidden syntax never produces a `ProjectedGlyph` at all (INV-008).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectedGlyph {
    /// The character to draw.
    pub ch: char,
    /// Byte offset of `ch` within its source line.
    pub source_col: usize,
    /// How many **source** bytes this glyph stands for.
    ///
    /// Usually `ch.len_utf8()`, but not for a synthetic glyph: a list
    /// bullet draws `\u{2022}` (three bytes) in place of a `-` (one), and
    /// using the drawn length to find the end of the line put the caret at
    /// byte 3 of a two-byte line -- not a character boundary at all. What
    /// matters downstream is always the source.
    pub source_len: usize,
    /// Foreground colour.
    pub fg: Color,
    /// Background colour.
    pub bg: Color,
    /// Style modifiers.
    pub modifiers: Modifiers,
    /// The rest of a grapheme cluster whose first scalar value is `ch`: a
    /// combining mark, a variation selector, the tail of a ZWJ sequence. It is
    /// drawn in the same cell as `ch`. `None` for every glyph outside a table.
    pub tail: Option<Box<str>>,
    /// Screen columns this glyph covers: 1 for an ordinary glyph, 2 for a wide
    /// cluster, 0 for the column that continues the wide cluster before it.
    ///
    /// A continuation glyph keeps the one-glyph-one-column rule that
    /// [`caret_screen_col`] and [`source_col_at`] rely on: a glyph's index in
    /// the run is its screen column. Only table rows produce a value other
    /// than 1.
    pub columns: u8,
}

impl ProjectedGlyph {
    /// The text this glyph draws: `ch` and its cluster tail, or nothing for a
    /// continuation column.
    #[must_use]
    pub fn text(&self) -> String {
        if self.columns == 0 {
            return String::new();
        }
        let mut text = String::with_capacity(4);
        text.push(self.ch);
        if let Some(tail) = &self.tail {
            text.push_str(tail);
        }
        text
    }
}

/// A whole document's line classification.
///
/// One `Vec<LineKind>`, rebuilt from the top whenever the document changes.
///
/// # Why there is no incremental rescan
///
/// Round 3 added one: a per-line cache that resumed from the edited line and
/// stopped once the classification converged. It was **wrong**, and wrong in
/// the way position-indexed caches always are -- it spliced a range of the
/// same length, so an Enter or a Backspace that joins two lines left every
/// entry below shifted by one. `para one` drew as `a one`, `## S` drew as a
/// bullet, and 60 of 80 random ten-key runs diverged from a fresh scan.
///
/// It was also arguing about the wrong number. Timing the pieces separately
/// put the per-keystroke cost in READING the document, not in classifying it;
/// an incremental rescan makes the classification cheaper and leaves the read
/// where it was. The figures are in the PR body, where they carry a date and
/// can be corrected -- a number quoted in a comment rots silently, and an
/// earlier version of this one did. What survives without a number: the
/// cheapest way to never shift an index wrongly is to have no index to shift.
///
/// The cache that remains is keyed on the document REVISION, so an idle
/// frame -- the common case, sixty times a second -- does no work at all.
#[derive(Debug, Clone, Default)]
pub struct MarkdownProjection {
    kinds: Vec<LineKind>,
    /// One layout per table, indexed by the `id` in [`LineKind::Table`].
    tables: Vec<TableLayout>,
    /// Virtual screen rows drawn after one source line (#493): `(line, rows)`.
    /// Not document text; the rows own no caret position.
    reserved: Option<(usize, usize)>,
    fallback_line_count: usize,
    /// Hashes of the link reference definition labels (at most
    /// `MAX_DEFINITIONS`), so a reference link is projected only when it has
    /// a definition (#548).
    refs: Box<[u64]>,
}

/// What every row of one table needs to know about the others: the column
/// widths and the alignment the delimiter row asked for. Computed once per
/// scan, which is once per document revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableLayout {
    /// Width of each column in screen columns, padding excluded.
    pub widths: Vec<usize>,
    /// Alignment of each column.
    pub alignments: Vec<TableAlignment>,
}

/// A document scan in progress: lines pushed in order, kinds out at the end.
///
/// The editor reads the whole document on every keystroke, so how the lines
/// arrive matters as much as what is done with them. An indexed read --
/// `line_to_string(idx)` for each `idx` -- pays a tree descent *and* an
/// allocation per line; pushing them in order pays neither. This shape is
/// what lets the caller stream lines in without collecting them.
///
/// The fence state is the only thing carried across lines, which is the whole
/// reason a document scan exists rather than a per-line call.
#[derive(Debug, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct MarkdownScan {
    kinds: Vec<LineKind>,
    fence: Option<(char, usize)>,
    tables: Vec<TableLayout>,
    /// The line above, if it could be a table header: plain text with a
    /// separator pipe. Its text waits in `header_text` for the delimiter row.
    header_line: Option<usize>,
    header_text: String,
    /// The table the lines just pushed belong to, until a line ends it.
    open: Option<OpenTable>,
    /// A line has been pushed (the front matter fence is only line one).
    first_line_done: bool,
    /// Line index of an opening `---` on line one whose closing `---` has not
    /// arrived: YAML front matter, drawn literally.
    front_matter_open: Option<usize>,
    /// The line just pushed belongs to a paragraph inside a list item or
    /// block quote (its own marker line or a continuation), which a setext
    /// underline cannot turn into a heading.
    container_para: bool,
    /// Depth of an open paragraph inside a quote; non-paragraph quote content is `None`.
    quote_para: Option<usize>,
    /// An explicit fenced block inside a quote, including its nesting depth.
    quote_fence: Option<(char, usize, usize)>,
    /// The previous line was a `Plain` line ending in a backslash.
    pending_break: bool,
    /// Label hashes of the definitions seen so far.
    refs: Vec<u64>,
    /// The line being pushed is a front matter fence (never a paragraph line).
    fence_line: bool,
    /// The previous line can be continued by a paragraph line: a non-blank
    /// paragraph, image-only, quote or list line (a quote or list paragraph continues
    /// lazily). Headings, fences, rules, table rows, code and HTML blocks are
    /// not, and neither is a blank line. Indented code and a type 7 HTML
    /// block may not interrupt a paragraph (`CommonMark` 4.4, 4.6).
    prev_para_like: bool,
    /// A list item has been seen and no unindented non-list line has ended it,
    /// so an indented line is list content, not code.
    in_list: bool,
    /// How the open HTML block ends, if one is open.
    html_end: Option<HtmlEnd>,
}

/// What ends an open HTML block (`CommonMark` 4.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HtmlEnd {
    /// A blank line (start conditions 6 and 7).
    Blank,
    /// A line containing this lowercase text (start conditions 1 to 5).
    Contains(&'static str),
}

/// A table whose rows are still arriving.
#[derive(Debug, Clone, Copy)]
struct OpenTable {
    /// Index into `MarkdownScan::tables`.
    id: usize,
    /// Line index of the header row.
    first_line: usize,
    /// A body row had the wrong cell count. The whole block turns plain when
    /// it ends (F-009-UNW-02).
    ragged: bool,
}

impl MarkdownScan {
    /// A scan that will not reallocate for the first `lines` lines.
    #[must_use]
    pub fn with_capacity(lines: usize) -> Self {
        Self {
            kinds: Vec::with_capacity(lines),
            ..Self::default()
        }
    }

    /// Classifies the next line. Line terminators are accepted and trimmed.
    pub fn push_line(&mut self, raw: &str) {
        #[cfg(test)]
        record_projection_work(1);
        let line = raw.trim_end_matches(&['\r', '\n'][..]);
        self.fence_line = false;
        let run = fence_delimiter(line);
        // CommonMark section 4.5: a closing fence is the same character, at
        // least as long, and carries NO info string. "```js" inside an open
        // "```" fence is content (editxr #257).
        let closes = matches!(
            (self.fence, run),
            (Some((open_ch, open_len)), Some(run))
                if run.ch == open_ch && run.len >= open_len && !run.has_info
        );
        let html = self.fence.is_none() && self.html_block_line(line);
        // A setext underline needs a plain paragraph line right above it, in
        // no container (the same `prev_para_like` that gates indented code).
        let setext_ok = self.prev_para_like
            && !self.container_para
            && self.front_matter_open.is_none()
            && matches!(self.kinds.last(), Some(LineKind::Plain));
        let lazy_depth = self
            .quote_para
            .filter(|_| self.container_para && self.prev_para_like && !line.trim().is_empty());
        let kind = if html {
            LineKind::HtmlBlock
        } else if closes {
            self.fence = None;
            LineKind::FenceDelimiter
        } else if self.fence.is_none() && run.is_some() {
            self.fence = run.map(|r| (r.ch, r.len));
            LineKind::FenceDelimiter
        } else if self.fence.is_some() {
            LineKind::CodeBody
        } else if self.indented_code_line(line) {
            LineKind::IndentedCode
        } else if let Some(level) = atx_heading_level(line) {
            LineKind::Heading(level)
        } else if let Some(level) = setext_ok.then(|| setext_underline_level(line)).flatten() {
            LineKind::SetextUnderline(level)
        } else if let Some(image) = image_line_kind(line) {
            image
        } else if let Some(kind) = self.thematic_break_kind(line) {
            kind
        } else if let Some(prefix_len) = block_quote_prefix(line) {
            LineKind::BlockQuote { prefix_len }
        } else if let Some(kind) = list_item_kind(line) {
            kind
        } else if self.link_definition_line(line) {
            LineKind::LinkDefinition
        } else if let Some(depth) = lazy_depth {
            LineKind::LazyBlockQuote {
                depth,
                hard_break: false,
            }
        } else {
            LineKind::Plain
        };
        let blank = line.trim().is_empty();
        let was_container_para = self.container_para;
        if matches!(kind, LineKind::ListItem { .. }) {
            self.in_list = true;
        } else if !blank && indent_columns(line) == 0 {
            self.in_list = false;
        }
        self.first_line_done = true;
        if let LineKind::SetextUnderline(level) = kind {
            if let Some(title) = self.kinds.last_mut() {
                *title = LineKind::SetextHeading(level);
            }
        }
        self.push_kind(kind, line);
        let last = self.kinds.last().copied();
        self.finish_paragraph_state(last, line, blank, was_container_para);
    }

    /// Carry hard breaks and open-container state after the line kind settles.
    fn finish_paragraph_state(
        &mut self,
        last: Option<LineKind>,
        line: &str,
        blank: bool,
        was_container_para: bool,
    ) {
        let broke = std::mem::take(&mut self.pending_break);
        if broke && !blank && self.kinds.len() >= 2 {
            let prev = self.kinds.len() - 2;
            // An explicit quoted heading interrupts the lazy paragraph; its
            // preceding backslash is literal rather than a hard break.
            let starts_quote_heading = matches!(last,
                Some(LineKind::BlockQuote { prefix_len })
                    if atx_heading_level(&line[prefix_len..]).is_some());
            match (self.kinds[prev], last) {
                (LineKind::Plain, Some(LineKind::Plain)) => {
                    self.kinds[prev] = LineKind::PlainHardBreak;
                }
                (
                    LineKind::LazyBlockQuote { depth, .. },
                    Some(LineKind::LazyBlockQuote { .. } | LineKind::BlockQuote { .. }),
                ) if !starts_quote_heading => {
                    self.kinds[prev] = LineKind::LazyBlockQuote {
                        depth,
                        hard_break: true,
                    };
                }
                _ => {}
            }
        }
        self.pending_break = matches!(
            last,
            Some(LineKind::Plain | LineKind::LazyBlockQuote { .. })
        ) && ends_in_hard_break(line);
        self.quote_para = match last {
            Some(LineKind::BlockQuote { prefix_len }) => {
                let depth = line[..prefix_len]
                    .bytes()
                    .filter(|byte| *byte == b'>')
                    .count();
                let inner = &line[prefix_len..];
                let (inner_column, first_tab_end) = block_quote_inner_column(line, prefix_len);
                if let Some((ch, len, fenced_depth)) = self.quote_fence {
                    if fenced_depth == depth {
                        let closes = fence_delimiter(inner)
                            .is_some_and(|run| run.ch == ch && run.len >= len && !run.has_info);
                        if closes {
                            self.quote_fence = None;
                        }
                        None
                    } else {
                        self.quote_fence = None;
                        self.quote_inner_paragraph_depth(inner, depth, inner_column, first_tab_end)
                    }
                } else {
                    let prior = self.quote_para;
                    let next =
                        self.quote_inner_paragraph_depth(inner, depth, inner_column, first_tab_end);
                    // An explicit line that continues an open paragraph keeps
                    // the depth the paragraph started at: `> > a` then `> b`
                    // is still inside the inner quote for a lazy line below. A
                    // deeper marker opens a nested quote, so the larger depth
                    // wins. A list item starts a new block at its own depth.
                    match (next, prior) {
                        (Some(depth), Some(open))
                            if !list_item_can_interrupt_paragraph(
                                inner,
                                inner_column,
                                first_tab_end,
                            ) =>
                        {
                            Some(depth.max(open))
                        }
                        (next, _) => next,
                    }
                }
            }
            Some(LineKind::LazyBlockQuote { depth, .. }) => Some(depth),
            _ => {
                self.quote_fence = None;
                None
            }
        };
        self.container_para = match last {
            Some(LineKind::ListItem { .. }) => true,
            Some(LineKind::BlockQuote { .. } | LineKind::LazyBlockQuote { .. }) => {
                self.quote_para.is_some()
            }
            Some(LineKind::Plain | LineKind::PlainHardBreak) => {
                !blank && (was_container_para || self.in_list)
            }
            _ => false,
        };
        self.prev_para_like = !blank
            && !self.fence_line
            && (!matches!(last, Some(LineKind::BlockQuote { .. })) || self.quote_para.is_some())
            && matches!(
                self.kinds.last(),
                Some(
                    LineKind::Plain
                        | LineKind::PlainHardBreak
                        | LineKind::Image { .. }
                        | LineKind::BlockQuote { .. }
                        | LineKind::LazyBlockQuote { .. }
                        | LineKind::ListItem { .. }
                )
            );
    }

    /// Reuse the scanner's paragraph/block classifiers on the content after
    /// explicit quote markers. A fence or block start cannot continue lazily.
    fn quote_inner_paragraph_depth(
        &mut self,
        inner: &str,
        depth: usize,
        inner_column: usize,
        first_tab_end: Option<usize>,
    ) -> Option<usize> {
        if let Some(run) = fence_delimiter(inner) {
            self.quote_fence = Some((run.ch, run.len, depth));
            return None;
        }
        if inner.trim().is_empty()
            || atx_heading_level(inner).is_some()
            || is_thematic_break(inner)
            || (self.quote_para == Some(depth)
                && is_quote_setext_underline(inner, inner_column, first_tab_end))
            || (self.quote_para.is_none_or(|open| open < depth)
                && is_empty_list_item(inner, inner_column, first_tab_end))
            || (self.quote_para.is_none() && indent_columns(inner) >= 4)
            || (self.quote_para.is_none() && inline_extras::definition_label_hash(inner).is_some())
            || html_block_start(inner, self.quote_para.is_some()).is_some()
        {
            return None;
        }
        Some(depth)
    }

    /// Whether `line` continues or opens an indented code block: four columns
    /// of indent and some text, after anything that is not a paragraph
    /// (a blank line, a heading, a closed fence, a rule, a table, another code
    /// line; never the first line of a document), and not inside a list (where the indent
    /// is list content). Blank lines between code lines keep the block open.
    fn indented_code_line(&self, line: &str) -> bool {
        if self.front_matter_open.is_some()
            || line.trim().is_empty()
            || indent_columns(line) < 4
            || self.in_list
        {
            return false;
        }
        self.first_line_done && !self.prev_para_like
    }

    /// Whether `line` belongs to a raw HTML block, opening or ending one as
    /// the `CommonMark` 4.6 start and end conditions say. Types 1 to 6 may
    /// interrupt a paragraph; type 7 (a lone tag) may not.
    fn html_block_line(&mut self, line: &str) -> bool {
        if let Some(end) = self.html_end {
            match end {
                HtmlEnd::Blank if line.trim().is_empty() => {
                    self.html_end = None;
                    return false;
                }
                HtmlEnd::Blank => {}
                HtmlEnd::Contains(pat) => {
                    if line.to_ascii_lowercase().contains(pat) {
                        self.html_end = None;
                    }
                }
            }
            return true;
        }
        if self.front_matter_open.is_some() || indent_columns(line) >= 4 {
            return false;
        }
        let Some(start) = html_block_start(line, self.prev_para_like) else {
            return false;
        };
        match start {
            HtmlEnd::Contains(pat) if line.to_ascii_lowercase().contains(pat) => {}
            end => self.html_end = Some(end),
        }
        true
    }

    /// Whether `line` is a link reference definition worth hiding: it cannot
    /// interrupt a paragraph, stays out of list items, and the scan keeps room
    /// for its label (`MAX_DEFINITIONS`, #548).
    fn link_definition_line(&mut self, line: &str) -> bool {
        if self.prev_para_like || self.front_matter_open.is_some() {
            return false;
        }
        if self.in_list && line.starts_with(' ') {
            return false;
        }
        let Some(hash) = inline_extras::definition_label_hash(line) else {
            return false;
        };
        if self.refs.contains(&hash) {
            return true;
        }
        if self.refs.len() >= inline_extras::MAX_DEFINITIONS {
            return false;
        }
        self.refs.push(hash);
        true
    }

    /// `ThematicBreak` if `line` is one here. The delimiters of YAML front
    /// matter stay literal (source-oriented, R-008). A dash run under a plain
    /// paragraph line never reaches here: it is a setext underline (#542).
    fn thematic_break_kind(&mut self, line: &str) -> Option<LineKind> {
        if !self.first_line_done && line.trim_end() == "---" {
            self.front_matter_open = Some(self.kinds.len());
            self.fence_line = true;
            return None;
        }
        // Only the closing fence is special inside front matter; every other
        // line is classified as usual, so a `---` that never closes leaves the
        // lines after it free to be rules (line one is repaired in `finish`).
        if self.front_matter_open.is_some() && matches!(line.trim_end(), "---" | "...") {
            self.front_matter_open = None;
            self.fence_line = true;
            return None;
        }
        if !is_thematic_break(line) {
            return None;
        }
        Some(LineKind::ThematicBreak)
    }

    /// Settles the tables around one line of base kind `kind`.
    ///
    /// Only a `Plain` line can belong to a table: a heading, list item, image,
    /// fence line or code line ends the table above it. A table needs one line
    /// of lookahead -- the header is a pipe line until the delimiter row under
    /// it proves otherwise -- so the header is retagged when the delimiter row
    /// arrives.
    fn push_kind(&mut self, kind: LineKind, line: &str) {
        let plain = kind == LineKind::Plain;
        let row = if plain && line.contains('|') {
            split_row(line)
        } else {
            None
        };

        if let (Some(open), Some(row)) = (self.open.as_mut(), row.as_ref()) {
            let layout = &mut self.tables[open.id];
            if row.cells.len() == layout.widths.len() {
                for (k, width) in layout.widths.iter_mut().enumerate() {
                    *width = (*width).max(cell_columns(&line[row.trimmed(line, k)]));
                }
            } else {
                open.ragged = true;
            }
            let id = u32::try_from(open.id).unwrap_or(u32::MAX);
            self.kinds.push(LineKind::Table {
                id,
                row: TableRow::Body,
            });
            return;
        }
        self.close_table();

        if let (Some(header_line), Some(row)) = (self.header_line.take(), row.as_ref()) {
            if let Some(layout) = self.table_layout(line, row) {
                let id = self.tables.len();
                self.tables.push(layout);
                self.open = Some(OpenTable {
                    id,
                    first_line: header_line,
                    ragged: false,
                });
                let id = u32::try_from(id).unwrap_or(u32::MAX);
                self.kinds[header_line] = LineKind::Table {
                    id,
                    row: TableRow::Header,
                };
                self.kinds.push(LineKind::Table {
                    id,
                    row: TableRow::Delimiter,
                });
                return;
            }
        }
        if row.is_some() {
            self.header_line = Some(self.kinds.len());
            self.header_text.clear();
            self.header_text.push_str(line);
        }
        self.kinds.push(kind);
    }

    /// The layout of the table whose header waits in `header_text`, if `line`
    /// is the delimiter row under it.
    fn table_layout(&self, line: &str, delimiter: &SplitRow) -> Option<TableLayout> {
        let alignments = parse_delimiter_row(line)?;
        let header = split_row(&self.header_text)?;
        if alignments.len() != header.cells.len() || delimiter.cells.len() != alignments.len() {
            return None;
        }
        let widths = (0..header.cells.len())
            .map(|k| cell_columns(&self.header_text[header.trimmed(&self.header_text, k)]))
            .collect();
        Some(TableLayout { widths, alignments })
    }

    /// Ends the open table. A ragged one turns plain, header and all.
    fn close_table(&mut self) {
        if let Some(open) = self.open.take() {
            if open.ragged {
                for kind in &mut self.kinds[open.first_line..] {
                    *kind = LineKind::Plain;
                }
            }
        }
    }

    /// The finished classification.
    #[must_use]
    pub fn finish(mut self) -> MarkdownProjection {
        self.close_table();
        // A `---` on line one that never closes is not front matter: it is a rule.
        if let Some(at) = self.front_matter_open {
            self.kinds[at] = LineKind::ThematicBreak;
        }
        MarkdownProjection {
            kinds: self.kinds,
            tables: self.tables,
            reserved: None,
            fallback_line_count: 0,
            refs: self.refs.into_boxed_slice(),
        }
    }
}

impl MarkdownProjection {
    /// Projects requested rich rows from explicit bounded context.
    ///
    /// No cache credit or whole-document classification is required. This is
    /// the seam for streaming uncached visible rows into an admitted frame.
    /// Insufficient context is typed, never replaced with `unallocated_plain`.
    ///
    /// # Errors
    /// Returns a range, context or capacity outcome without partial rows.
    pub fn project_fragment<S: FragmentSource + ?Sized>(
        source: &S,
        request: &FragmentRequest,
        context: Option<&MarkdownFragmentContext>,
    ) -> Result<ProjectionFragment<MarkdownFragmentLine>, FragmentError> {
        Self::project_fragment_revealed(source, request, context, None)
    }

    /// Projects an optional engaged line using the cold renderer's reveal mode.
    /// All source access remains within the shared bounded fragment input.
    ///
    /// # Errors
    /// In addition to fragment admission, rejects stale/out-of-window carets
    /// and UTF-8-interior columns before publishing any rows.
    pub fn project_fragment_revealed<S: FragmentSource + ?Sized>(
        source: &S,
        request: &FragmentRequest,
        context: Option<&MarkdownFragmentContext>,
        revealed: Option<RevealedFragmentCaret>,
    ) -> Result<ProjectionFragment<MarkdownFragmentLine>, FragmentError> {
        let context = context.ok_or(FragmentError::ContextRequired)?;
        if context.reference_hashes.len() > inline_extras::MAX_DEFINITIONS
            || allocation_bytes(context.reference_hashes.capacity(), 8).saturating_add(
                if request.source.is_empty() {
                    0
                } else {
                    request.source.len().saturating_mul(2).max(8)
                },
            ) > request.limits.input_bytes
        {
            return Err(FragmentError::InputLimit);
        }
        let input = FragmentInput::read(source, request, Some(&context.source))?;
        validate_fragment_caret(&input, request, revealed)?;
        let lines = input.lines().count();
        let classification_bound =
            Self::estimate_retained_bytes(lines, Self::pipe_bytes(input.text()));
        let longest_line = input.lines().map(str::len).max().unwrap_or(0);
        let most_pipes = input.lines().map(Self::pipe_bytes).max().unwrap_or(0);
        let scan_peak = admit_capacity(
            request,
            input.text().len(),
            0,
            classification_bound
                .saturating_mul(4)
                .saturating_add(longest_line.saturating_mul(16))
                .saturating_add(most_pipes.saturating_mul(128)),
        )?;
        let mut scan = fragment_scan_start(context, lines, request)?;
        if input.text().contains('[')
            && !context.references_complete
            && !(request.source.start == 0 && input.at_document_end)
        {
            return Err(FragmentError::ContextRequired);
        }
        for line in input.lines() {
            scan.push_line(line);
        }
        // A later table row can change earlier widths/raggedness; a later
        // fence can resolve front matter. Neither may be guessed at a cut.
        if !input.at_document_end
            && (scan.open.is_some()
                || scan.front_matter_open.is_some()
                || (request.rows.end >= lines && scan.prev_para_like))
        {
            return Err(FragmentError::ContextRequired);
        }
        let projection = scan.finish();
        let (max_rows, output_bound, output_peak) =
            fragment_admit_output(&projection, &input, request, classification_bound, revealed)?;
        let items = fragment_project_rows(&projection, &input, request, max_rows, revealed)?;
        let mut work = input.work;
        work.visited_rows = lines;
        work.peak_capacity_bound = scan_peak.max(output_peak);
        work.retained_bytes = std::mem::size_of::<ProjectionFragment<MarkdownFragmentLine>>()
            + allocation_bytes(
                items.capacity(),
                std::mem::size_of::<MarkdownFragmentLine>(),
            )
            + items
                .iter()
                .map(|row| {
                    allocation_bytes(row.glyphs.capacity(), std::mem::size_of::<ProjectedGlyph>())
                        + row
                            .glyphs
                            .iter()
                            .filter_map(|glyph| glyph.tail.as_ref())
                            .map(|tail| allocation_bytes(tail.len(), 1))
                            .sum::<usize>()
                })
                .sum::<usize>();
        debug_assert!(work.retained_bytes <= output_bound);
        Ok(ProjectionFragment { items, work })
    }

    /// Hashes one reference definition using the adapter's label normalization.
    /// Upstream authoritative indices may use this for their bounded catalogue;
    /// a hash says nothing about document-wide completeness. Oversized inputs
    /// are refused without parsing. At most 48 hashes fit the shared context.
    #[must_use]
    pub fn fragment_reference_hash(definition: &str) -> Option<u64> {
        (definition.len() <= editxr_projection::fragment::MAX_INPUT_BYTES)
            .then(|| inline_extras::definition_label_hash(definition))
            .flatten()
    }

    /// Classifies every line of `source` in one pass.
    ///
    /// Fenced blocks are the only construct needing state across lines, which
    /// is the whole reason this is a document scan and not a per-line call.
    #[must_use]
    pub fn scan(source: &str) -> Self {
        Self::scan_lines(source.split('\n'))
    }

    /// Classifies lines that are already separated.
    ///
    /// This is what the editor calls, and it takes an ITERATOR rather than a
    /// collected `Vec<String>` on purpose: collecting allocated one `String`
    /// per line of the document on every keystroke, and that allocation was
    /// the cost round 2's finding 4 chased -- however clever the scan
    /// downstream was. Figures in the PR body, dated.
    ///
    /// It also exists rather than taking a `&str` of the whole document
    /// because the only whole-document accessor on `DocumentRope` is
    /// `to_bytes()`, which **prepends the BOM when the file has one** -- every
    /// offset after it would shift by three bytes and the first line would
    /// stop looking like a heading.
    ///
    /// Each line is accepted with or without its terminator; both are trimmed.
    #[must_use]
    pub fn scan_lines<I, S>(lines: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut scan = MarkdownScan::default();
        for raw in lines {
            scan.push_line(raw.as_ref());
        }
        scan.finish()
    }

    /// What line `index` is, or [`LineKind::Plain`] past the end.
    #[must_use]
    pub fn kind(&self, index: usize) -> LineKind {
        self.kinds.get(index).copied().unwrap_or(LineKind::Plain)
    }

    /// How many lines were scanned, or the plain-line count of an unallocated fallback projection.
    #[must_use]
    pub fn len(&self) -> usize {
        if self.kinds.is_empty() {
            self.fallback_line_count
        } else {
            self.kinds.len()
        }
    }

    /// Whether the scan found no lines at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.kinds.is_empty() && self.fallback_line_count == 0
    }

    /// Returns an unallocated plain-line projection of `lines` lines without heap allocation (F-053).
    #[must_use]
    pub fn unallocated_plain(lines: usize) -> Self {
        Self {
            kinds: Vec::new(),
            tables: Vec::new(),
            reserved: None,
            fallback_line_count: lines,
            refs: Box::default(),
        }
    }

    /// Returns the exact retained heap bytes for verification and testing (F-053).
    #[cfg(test)]
    #[must_use]
    pub fn retained_bytes(&self) -> usize {
        let base = std::mem::size_of::<Self>();
        let kinds_heap = self
            .kinds
            .capacity()
            .saturating_mul(std::mem::size_of::<LineKind>());
        let mut tables_heap = self
            .tables
            .capacity()
            .saturating_mul(std::mem::size_of::<TableLayout>());
        for table in &self.tables {
            tables_heap = tables_heap
                .saturating_add(
                    table
                        .widths
                        .capacity()
                        .saturating_mul(std::mem::size_of::<usize>()),
                )
                .saturating_add(
                    table
                        .alignments
                        .capacity()
                        .saturating_mul(std::mem::size_of::<TableAlignment>()),
                );
        }
        let refs_heap = self.refs.len().saturating_mul(std::mem::size_of::<u64>());
        base.saturating_add(kinds_heap)
            .saturating_add(tables_heap)
            .saturating_add(refs_heap)
    }

    /// How many `|` bytes `line` holds. A table row needs a separator pipe
    /// (`tables::split_row`), so the sum over a document bounds the tables
    /// and columns the scan can retain. Escaped and code-span pipes are counted
    /// too, which only over-counts.
    #[must_use]
    pub fn pipe_bytes(line: &str) -> usize {
        line.bytes().filter(|&b| b == b'|').count()
    }

    /// Conservative pre-allocation estimate of retained bytes for a document with
    /// `lines` lines and `pipes` total `|` bytes (F-053).
    ///
    /// The estimate follows what the scan retains instead of charging every
    /// document byte. Every line costs one `LineKind`. Table state exists only
    /// where a header row holds a pipe: a table's columns number at most one
    /// more than the pipes in its header, so at most `2 * pipes` over the whole
    /// document, and there are at most `min(pipes, lines / 2)` tables. Ordinary
    /// prose without pipes therefore costs `lines * size_of::<LineKind>()` plus
    /// a constant. Columns are charged a width and an alignment with spare
    /// capacity (12 bytes); each table is charged twice its layout size plus
    /// 64 bytes for the layout vector's growth and the minimum capacity of its
    /// two column vectors. Tests compare this with `retained_bytes`.
    #[must_use]
    pub fn estimate_retained_bytes(lines: usize, pipes: usize) -> usize {
        let base = std::mem::size_of::<Self>();
        let kinds = lines.saturating_mul(std::mem::size_of::<LineKind>());
        let tables = pipes.min(lines / 2);
        let per_table = std::mem::size_of::<TableLayout>()
            .saturating_mul(2)
            .saturating_add(64);
        let table_structs = tables.saturating_mul(per_table);
        let table_columns = pipes.saturating_mul(2).saturating_mul(12);
        base.saturating_add(kinds)
            .saturating_add(table_structs)
            .saturating_add(table_columns)
            .saturating_add(512)
            .max(1)
    }

    /// Projects one line into the glyphs that will become cells.
    ///
    /// `caret_col` is `Some` only for the line the caret has **engaged**.
    /// When it is, hidden markers are revealed: the reader has acted on that
    /// line and needs to see what they are editing.
    ///
    /// The rule the app applies is written on `EditorApp::caret_focus` — a
    /// line is revealed once the caret is placed on it by an act of the
    /// reader, never on open. #150 shipped this parameter always `None`,
    /// which left the sentence that used to sit here ("a marker you cannot
    /// see is a marker you cannot delete") describing an intention rather
    /// than the wiring. The reviewer was right to call it false; it is wired
    /// now, and `a_line_reveals_its_markers_on_the_first_act_and_never_on_open`
    /// pins both halves.
    #[must_use]
    pub fn project_line(
        &self,
        index: usize,
        text: &str,
        caret_col: Option<usize>,
    ) -> Vec<ProjectedGlyph> {
        self.project_line_styled(index, text, caret_col.is_some(), false)
    }

    /// The one projection path. `revealed` shows hidden markers; `raw` also
    /// draws every delimiter in `DELIMITER_FG`. The rendered view, engaged
    /// lines included, passes `raw = false` and so keeps its pre-F-057 look
    /// (F-057 specifies only the raw view's delimiter style).
    fn project_line_styled(
        &self,
        index: usize,
        text: &str,
        revealed: bool,
        raw: bool,
    ) -> Vec<ProjectedGlyph> {
        let refs: &[u64] = &self.refs;
        match self.kind(index) {
            // Every arm below that draws source text goes through
            // `cluster_glyphs`, so a combining mark shares its base's cell and
            // a wide cluster takes two (F-003-STA-02). The table arm does its
            // own clustering and is left as it was.
            LineKind::Heading(level) => {
                cluster_glyphs(text, project_heading(text, level, revealed, raw, refs))
            }
            LineKind::SetextHeading(level) => {
                cluster_glyphs(text, project_setext_title(text, level, revealed, raw, refs))
            }
            // The underline draws nothing in the rendered view (#542).
            LineKind::SetextUnderline(_) | LineKind::LinkDefinition if !revealed => Vec::new(),
            LineKind::SetextUnderline(_) | LineKind::LinkDefinition => cluster_glyphs(
                text,
                text.char_indices()
                    .map(|(source_col, ch)| {
                        let mut glyph = plain_glyph(ch, source_col);
                        if raw {
                            glyph.fg = Color::Indexed(DELIMITER_FG);
                        }
                        glyph
                    })
                    .collect(),
            ),
            LineKind::PlainHardBreak => {
                let mut glyphs = project_plain(text, revealed, raw, refs);
                // The trailing backslash is the break marker (#547).
                if !revealed && ends_in_hard_break(text) {
                    let last = text.len() - 1;
                    glyphs.retain(|g| g.source_col != last);
                }
                cluster_glyphs(text, glyphs)
            }
            LineKind::FenceDelimiter if raw => cluster_glyphs(text, project_fence_delimiter(text)),
            // The rendered view hides the fence and keeps only the info string
            // as a label; the caret line shows the fence as written (#545).
            LineKind::FenceDelimiter if !revealed => {
                cluster_glyphs(text, project_fence_label(text))
            }
            LineKind::FenceDelimiter | LineKind::CodeBody => {
                cluster_glyphs(text, project_code_line(text))
            }
            LineKind::IndentedCode => cluster_glyphs(text, project_indented_code(text, raw)),
            LineKind::HtmlBlock => cluster_glyphs(
                text,
                text.char_indices()
                    .map(|(source_col, ch)| plain_glyph(ch, source_col))
                    .collect(),
            ),
            LineKind::ListItem {
                indent,
                marker_len,
                ordered,
            } => cluster_glyphs(
                text,
                project_list_item(text, indent, marker_len, ordered, revealed, raw, refs),
            ),
            LineKind::ThematicBreak => cluster_glyphs(text, project_thematic_break(text, revealed)),
            LineKind::BlockQuote { prefix_len } => cluster_glyphs(
                text,
                project_block_quote(text, prefix_len, revealed, raw, refs),
            ),
            LineKind::LazyBlockQuote { depth, hard_break } => {
                let mut glyphs = cluster_glyphs(text, project_plain(text, revealed, raw, refs));
                if !revealed {
                    if hard_break && ends_in_hard_break(text) {
                        glyphs.retain(|glyph| glyph.source_col != text.len() - 1);
                    }
                    let mut quoted = Vec::with_capacity(depth.saturating_add(glyphs.len()));
                    for _ in 0..depth {
                        let mut bar = plain_glyph(QUOTE_BAR, 0);
                        bar.source_len = 0;
                        bar.fg = Color::Indexed(TABLE_BORDER_FG);
                        quoted.push(bar);
                    }
                    quoted.extend(glyphs);
                    return quoted;
                }
                glyphs
            }
            // An image block's rows are drawn by the app, which knows the
            // viewport and can read the file; the projection only says how tall
            // it is. Returning no glyphs here would blank the line, so the
            // revealed case falls back to the literal text, which is exactly what
            // the raw-source toggle wants.
            //
            // A table row is drawn as a table only in the rendered view and
            // only while the caret is elsewhere: an engaged row shows its
            // bytes (F-009-STA-03) and the raw view, which always reveals,
            // shows every row as written (F-009-STA-05). In raw view table rows
            // do NOT style link punctuation (F-057-STA-01).
            LineKind::Table { id, row } if !revealed => match self.tables.get(id as usize) {
                Some(layout) => project_table_row(layout, row, text),
                None => cluster_glyphs(text, project_plain(text, revealed, raw, refs)),
            },
            LineKind::Table { .. } if raw => {
                // Raw view: draw table rows verbatim without link styling.
                cluster_glyphs(text, project_plain(text, true, false, refs))
            }
            // An image block of its own is drawn by the app; its fallback text
            // keeps the image syntax (the inline form, #549, is projected).
            LineKind::Image { .. } => {
                cluster_glyphs(text, project_plain_with(text, revealed, raw, refs, false))
            }
            LineKind::Table { .. } | LineKind::Plain => {
                cluster_glyphs(text, project_plain(text, revealed, raw, refs))
            }
        }
    }

    /// Projects one line for raw view, retaining every literal character while
    /// applying distinct delimiter syntax highlighting.
    ///
    /// In raw view every delimiter is revealed and drawn in `DELIMITER_FG`.
    #[must_use]
    pub fn project_raw_line(&self, index: usize, text: &str) -> Vec<ProjectedGlyph> {
        self.project_line_styled(index, text, true, true)
    }

    /// How many screen rows the line at `index` occupies.
    ///
    /// One for every kind but an image block, which owns its requested height.
    /// Every caller that used to assume `scroll_offset + screen_row` must go
    /// through this or the block's rows are attributed to the wrong source line.
    #[must_use]
    pub fn screen_rows(&self, index: usize) -> usize {
        let own = match self.kind(index) {
            LineKind::Image { height, .. } => usize::from(height).max(1),
            _ => 1,
        };
        match self.reserved {
            Some((line, rows)) if line == index => own + rows,
            _ => own,
        }
    }

    /// Reserve `rows` virtual screen rows after source line `after_line` (#493).
    ///
    /// The rows belong to that line for hit-testing and scrolling but hold no text.
    /// `0` rows, or a line past the end, clears the reservation.
    pub fn set_reserved_rows(&mut self, after_line: usize, rows: usize) {
        self.reserved = (rows > 0 && after_line < self.len()).then_some((after_line, rows));
    }

    /// Replaces the footprint of the image block at `index`, and nothing else.
    ///
    /// The scan is pure text and cannot know an image's pixel size, so a bare
    /// reference leaves it with the documented default; the app, which can read
    /// the file header and knows the terminal, fits the box afterwards (IMF1).
    /// Returns whether `index` was an image block: any other line is left alone.
    pub fn set_image_footprint(&mut self, index: usize, width: u16, height: u16) -> bool {
        match self.kinds.get_mut(index) {
            Some(kind @ LineKind::Image { .. }) => {
                *kind = LineKind::Image { width, height };
                true
            }
            _ => false,
        }
    }

    /// The current `(line, rows)` reservation, if any.
    #[must_use]
    pub fn reserved_rows(&self) -> Option<(usize, usize)> {
        self.reserved
    }

    /// The source line shown at `screen_row`, counting from `first_line`, and
    /// which row of that line's block it is.
    ///
    /// `None` when the rows run out before `screen_row` — the viewport extends
    /// past the end of the document.
    #[must_use]
    pub fn line_at_screen_row(
        &self,
        first_line: usize,
        screen_row: usize,
        line_count: usize,
    ) -> Option<(usize, usize)> {
        let mut row = 0usize;
        for index in first_line..line_count {
            let height = self.screen_rows(index);
            if screen_row < row + height {
                return Some((index, screen_row - row));
            }
            row += height;
        }
        None
    }

    /// How many screen rows the lines `from..to` occupy in total.
    ///
    /// Used where the old code subtracted two line indices to get a row distance.
    #[must_use]
    pub fn screen_rows_between(&self, from: usize, to: usize) -> usize {
        (from..to).map(|i| self.screen_rows(i)).sum()
    }
}

fn validate_fragment_caret(
    input: &FragmentInput,
    request: &FragmentRequest,
    revealed: Option<RevealedFragmentCaret>,
) -> Result<(), FragmentError> {
    let Some(caret) = revealed else {
        return Ok(());
    };
    if caret.identity != request.identity {
        return Err(FragmentError::StaleContext);
    }
    let local = caret
        .source_line
        .checked_sub(input.first_source_line)
        .ok_or(FragmentError::InvalidWindow)?;
    let line = input
        .lines()
        .nth(local)
        .ok_or(FragmentError::InvalidWindow)?
        .trim_end_matches(['\r', '\n']);
    if !line.is_char_boundary(caret.byte_column) {
        return Err(FragmentError::InvalidWindow);
    }
    Ok(())
}

fn fragment_admit_output(
    projection: &MarkdownProjection,
    input: &FragmentInput,
    request: &FragmentRequest,
    classification_bound: usize,
    revealed: Option<RevealedFragmentCaret>,
) -> Result<(usize, usize, usize), FragmentError> {
    let mut rows = 0usize;
    let mut glyphs = 0usize;
    let mut source_bytes = 0usize;
    let mut max_full_glyphs = 0usize;
    let mut max_line_bytes = 0usize;
    for (index, raw) in input
        .lines()
        .enumerate()
        .filter(|(i, _)| request.rows.contains(i))
    {
        let line_bytes = raw.len();
        let full_glyphs = match projection.kind(index) {
            LineKind::Table { id, .. } => projection.tables.get(id as usize).map_or(
                line_bytes.saturating_mul(2).saturating_add(8),
                |layout| {
                    layout.widths.iter().fold(1usize, |sum, width| {
                        sum.saturating_add(*width).saturating_add(3)
                    })
                },
            ),
            _ => line_bytes.saturating_mul(2).saturating_add(8),
        };
        let full_glyphs =
            if revealed.is_some_and(|caret| caret.source_line == input.first_source_line + index) {
                full_glyphs.max(line_bytes.saturating_mul(2).saturating_add(8))
            } else {
                full_glyphs
            };
        rows += 1;
        glyphs = glyphs.saturating_add(
            full_glyphs
                .saturating_sub(request.columns.start)
                .min(request.columns.len()),
        );
        source_bytes = source_bytes.saturating_add(line_bytes);
        max_full_glyphs = max_full_glyphs.max(full_glyphs);
        max_line_bytes = max_line_bytes.max(line_bytes);
    }
    let output_bound = std::mem::size_of::<ProjectionFragment<MarkdownFragmentLine>>()
        .saturating_add(allocation_bytes(
            rows,
            std::mem::size_of::<MarkdownFragmentLine>(),
        ))
        .saturating_add(allocation_bytes(
            glyphs,
            std::mem::size_of::<ProjectedGlyph>(),
        ))
        .saturating_add(glyphs.saturating_mul(64))
        .saturating_add(rows.saturating_mul(64))
        .saturating_add(source_bytes.saturating_mul(4));
    let peak = admit_capacity(
        request,
        input.text().len(),
        output_bound,
        classification_bound
            .saturating_mul(4)
            .saturating_add(
                allocation_bytes(
                    max_full_glyphs.max(4),
                    std::mem::size_of::<ProjectedGlyph>(),
                )
                .saturating_mul(4),
            )
            .saturating_add(max_line_bytes.saturating_mul(128)),
    )?;
    Ok((rows, output_bound, peak))
}

fn fragment_scan_start(
    context: &MarkdownFragmentContext,
    lines: usize,
    request: &FragmentRequest,
) -> Result<MarkdownScan, FragmentError> {
    let mut scan = MarkdownScan::with_capacity(lines);
    match context.start {
        MarkdownFragmentStart::DocumentStart => {
            if request.source.start != 0 || context.source.first_source_line != 0 {
                return Err(FragmentError::ContextRequired);
            }
        }
        MarkdownFragmentStart::BlockBoundary => {
            if request.source.start == 0 {
                return Err(FragmentError::ContextRequired);
            }
            scan.first_line_done = true;
        }
        MarkdownFragmentStart::FencedCode { marker, length } => {
            if request.source.start == 0
                || !matches!(marker, '\u{60}' | '~')
                || !(3..=editxr_projection::fragment::MAX_INPUT_BYTES).contains(&length)
            {
                return Err(FragmentError::ContextRequired);
            }
            scan.first_line_done = true;
            scan.fence = Some((marker, length));
        }
    }
    scan.refs.clone_from(&context.reference_hashes);
    Ok(scan)
}

fn fragment_project_rows(
    projection: &MarkdownProjection,
    input: &FragmentInput,
    request: &FragmentRequest,
    max_rows: usize,
    revealed: Option<RevealedFragmentCaret>,
) -> Result<Vec<MarkdownFragmentLine>, FragmentError> {
    let mut items = Vec::new();
    items
        .try_reserve_exact(max_rows)
        .map_err(|_| FragmentError::Allocation)?;
    let mut offset = request.source.start;
    for (index, raw) in input.lines().enumerate() {
        if request.rows.contains(&index) && !request.columns.is_empty() {
            let line = raw.trim_end_matches(['\r', '\n']);
            let caret =
                revealed.filter(|caret| caret.source_line == input.first_source_line + index);
            let glyphs = projection.project_line(index, line, caret.map(|caret| caret.byte_column));
            let start = request.columns.start.min(glyphs.len());
            let end = request.columns.end.min(glyphs.len());
            if glyphs.get(start).is_some_and(|glyph| glyph.columns == 0)
                || glyphs.get(end).is_some_and(|glyph| glyph.columns == 0)
            {
                return Err(FragmentError::InvalidWindow);
            }
            let mut selected = Vec::new();
            selected
                .try_reserve_exact(end - start)
                .map_err(|_| FragmentError::Allocation)?;
            selected.extend(glyphs.into_iter().skip(start).take(end - start));
            items.push(MarkdownFragmentLine {
                source_line: input.first_source_line + index,
                source_byte_start: offset,
                source_byte_end: offset + line.len(),
                first_column: start,
                glyphs: selected,
            });
        }
        offset += raw.len();
    }
    Ok(items)
}

/// `LineKind::Image` if the whole line is an image reference.
///
/// The footprint falls back to the documented defaults when the author wrote no
/// attribute block: 40 cells wide, 4 high. The width default is clamped to the
/// viewport by the renderer, which is the only place that knows it.
fn image_line_kind(line: &str) -> Option<LineKind> {
    let parsed = crate::image_ref::parse_image_line(line)?;
    let (width, height) = parsed
        .cells
        .unwrap_or((DEFAULT_IMAGE_WIDTH, DEFAULT_IMAGE_HEIGHT));
    Some(LineKind::Image { width, height })
}

/// Default block width in cells when no attribute block is present.
pub const DEFAULT_IMAGE_WIDTH: u16 = 40;
/// Default block height in cells when no attribute block is present.
pub const DEFAULT_IMAGE_HEIGHT: u16 = 4;

/// Where the parts of an ATX heading line sit (byte offsets).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AtxParts {
    level: u8,
    /// First byte of the heading text: past the indent, the hashes and the
    /// one space after them.
    content_start: usize,
    /// First byte of the closing sequence (the blanks before the closing
    /// `#` run, the run and any trailing blanks), if the line has one.
    close_start: Option<usize>,
}

/// The ATX heading `line` is, if it is one.
///
/// `CommonMark` 4.2: up to three spaces of indent, one to six `#`, then at
/// least one space. `#Heading` with no space is **not** a heading, and neither
/// is `#######` or a four-space indent (that is indented code) -- getting this
/// wrong would hide a `#` the author meant to keep. An optional closing
/// sequence is a run of `#` preceded by a blank (or standing alone) and
/// followed only by blanks: `## Closed ##` is the heading `Closed`.
fn atx_parts(line: &str) -> Option<AtxParts> {
    let indent = line.bytes().take_while(|&b| b == b' ').count();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let hashes = rest.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) || rest.as_bytes().get(hashes) != Some(&b' ') {
        return None;
    }
    let content_start = indent + hashes + 1;
    let content = &line[content_start..];
    let trimmed = content.trim_end_matches([' ', '\t']);
    let before_run = trimmed.trim_end_matches('#');
    let has_run = before_run.len() < trimmed.len();
    let close_start = (has_run && (before_run.is_empty() || before_run.ends_with([' ', '\t'])))
        .then(|| content_start + before_run.trim_end_matches([' ', '\t']).len());
    Some(AtxParts {
        level: u8::try_from(hashes).ok()?,
        content_start,
        close_start,
    })
}

/// The ATX heading level of `line`, if it is one.
fn atx_heading_level(line: &str) -> Option<u8> {
    atx_parts(line).map(|p| p.level)
}

/// The level of the setext underline `line` is: 1 for a run of `=`, 2 for a
/// run of `-`, up to three spaces of indent and trailing blanks allowed
/// (`CommonMark` 4.3). Whether it has a paragraph to underline is the scan's
/// business.
fn setext_underline_level(line: &str) -> Option<u8> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let run = line[indent..].trim_end_matches([' ', '\t']);
    match run.as_bytes().first()? {
        b'=' if run.bytes().all(|b| b == b'=') => Some(1),
        b'-' if run.bytes().all(|b| b == b'-') => Some(2),
        _ => None,
    }
}

/// Whether `line` ends in an unescaped backslash, which is a hard line break
/// when another paragraph line follows (`CommonMark` 6.7).
fn ends_in_hard_break(line: &str) -> bool {
    line.bytes().rev().take_while(|b| *b == b'\\').count() % 2 == 1
}

/// A fence delimiter line: its character, its run length, and whether text
/// follows the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FenceRun {
    ch: char,
    len: usize,
    /// Anything but blanks after the run. An opener may carry an info string;
    /// a closer may not.
    has_info: bool,
}

/// How many columns of leading whitespace `line` has. A tab advances to the
/// next multiple of four, as `CommonMark` does.
fn indent_columns(line: &str) -> usize {
    let mut cols = 0;
    for c in line.chars() {
        match c {
            ' ' => cols += 1,
            '\t' => cols += 4 - cols % 4,
            _ => break,
        }
    }
    cols
}

/// The fence delimiter `line` is, if it is one.
///
/// Reporting the shape rather than a bool is what lets the scan close a fence
/// only with its own delimiter (finding 6), and only without an info string
/// (editxr #257).
fn fence_delimiter(line: &str) -> Option<FenceRun> {
    // CommonMark section 4.5: at most three spaces of indent. Four is an
    // indented code block, not a fence (editxr #257).
    if indent_columns(line) >= 4 {
        return None;
    }
    let trimmed = line.trim_start_matches([' ', '\t']);
    ['`', '~'].into_iter().find_map(|ch| {
        let len = trimmed.chars().take_while(|&x| x == ch).count();
        if len < 3 {
            return None;
        }
        // A run that is CLOSED on the same line is inline code, not a fence.
        //
        // ```` ```js``` ```` on one line used to open a fence that swallowed
        // the rest of the document -- every heading below it drew as code and
        // the document stopped rendering. CommonMark opens a fenced block
        // only when the opener ends the line.
        let rest: String = trimmed.chars().skip(len).collect();
        let closes_here = rest
            .char_indices()
            .any(|(at, c)| c == ch && rest[at..].chars().take_while(|&x| x == ch).count() >= len);
        (!closes_here).then(|| FenceRun {
            ch,
            len,
            // CommonMark section 4.5: a closing fence may be followed by
            // spaces or tabs only. `str::trim` would also strip U+00A0 and
            // other Unicode White_Space, closing fences CommonMark keeps open.
            has_info: !rest.trim_matches([' ', '\t']).is_empty(),
        })
    })
}

fn heading_style(level: u8) -> (Color, Color, Modifiers) {
    (
        Color::Indexed(heading_fg(level)),
        Color::Default,
        Modifiers {
            bold: true,
            ..Modifiers::default()
        },
    )
}

fn project_heading(
    text: &str,
    level: u8,
    revealed: bool,
    raw: bool,
    refs: &[u64],
) -> Vec<ProjectedGlyph> {
    // A stale caller may pass text that is no longer this heading: fall back
    // to the level's own marker length rather than slice blindly.
    let parts = atx_parts(text).filter(|p| p.level == level);
    let marker_len = parts.map_or(usize::from(level) + 1, |p| p.content_start);
    let close_start = parts.and_then(|p| p.close_start);
    heading_glyphs(text, level, (marker_len, close_start), revealed, raw, refs)
}

/// The title line of a setext heading: its indent is the only syntax on the
/// line, and the text runs the inline pass like an ATX heading's does (#542).
fn project_setext_title(
    text: &str,
    level: u8,
    revealed: bool,
    raw: bool,
    refs: &[u64],
) -> Vec<ProjectedGlyph> {
    let indent = text.len() - text.trim_start_matches(' ').len();
    heading_glyphs(text, level, (indent, None), revealed, raw, refs)
}

/// A heading line drawn in its level's style. `syntax` is the leading marker
/// length and the start of a closing sequence, both hidden unless revealed.
fn heading_glyphs(
    text: &str,
    level: u8,
    syntax: (usize, Option<usize>),
    revealed: bool,
    raw: bool,
    refs: &[u64],
) -> Vec<ProjectedGlyph> {
    let (fg, bg, modifiers) = heading_style(level);
    let (marker_len, close_start) = syntax;
    let mut out: Vec<ProjectedGlyph> = text
        .char_indices()
        .filter_map(|(source_col, ch)| {
            let delimiter = source_col < marker_len || close_start.is_some_and(|c| source_col >= c);
            if delimiter {
                if !revealed {
                    return None; // INV-008: hidden, not removed
                }
                if raw {
                    return Some(ProjectedGlyph {
                        ch,
                        source_col,
                        source_len: ch.len_utf8(),
                        fg: Color::Indexed(DELIMITER_FG),
                        bg,
                        modifiers,
                        tail: None,
                        columns: 1,
                    });
                }
            }
            Some(ProjectedGlyph {
                ch,
                source_col,
                source_len: ch.len_utf8(),
                fg,
                bg,
                modifiers,
                tail: None,
                columns: 1,
            })
        })
        .collect();
    // Emphasis, strong and code spans inside the heading text (#541). The raw
    // view keeps its earlier look for those (see the raw branch above).
    if raw {
        // Raw view: emphasis and code do not style in a heading, but link
        // and reference-link punctuation does (F-057, issue #388).
        let code = code_byte_ranges(text);
        style_link_punctuation(&mut out, text, &code);
        style_reference_brackets(&mut out, text, &code, refs);
    }
    if !raw && text.is_char_boundary(marker_len) {
        let chars: Vec<char> = text.chars().collect();
        let from = text[..marker_len].chars().count();
        apply_inline_after(&mut out, &chars, text, revealed, raw, from, refs);
    }
    out
}

fn project_fence_delimiter(text: &str) -> Vec<ProjectedGlyph> {
    text.char_indices()
        .map(|(source_col, ch)| ProjectedGlyph {
            ch,
            source_col,
            source_len: ch.len_utf8(),
            fg: Color::Indexed(DELIMITER_FG),
            bg: Color::Indexed(CODE_BG),
            modifiers: Modifiers::default(),
            tail: None,
            columns: 1,
        })
        .collect()
}

/// The rendered view of a fence delimiter line: nothing for a bare fence, the
/// info string (`rust` of `` ```rust ``) on the code background for an opener
/// that has one. The fence characters are hidden, not removed (INV-008).
fn project_fence_label(text: &str) -> Vec<ProjectedGlyph> {
    let lead = text.len() - text.trim_start_matches([' ', '\t']).len();
    let fence = text[lead..].chars().next().unwrap_or('`');
    let run = text[lead..].chars().take_while(|c| *c == fence).count();
    let after_run = lead + run * fence.len_utf8();
    let label_start = after_run
        + (text[after_run..].len() - text[after_run..].trim_start_matches([' ', '\t']).len());
    let label_end = label_start + text[label_start..].trim_end_matches([' ', '\t']).len();
    text[label_start..label_end]
        .char_indices()
        .map(|(at, ch)| ProjectedGlyph {
            ch,
            source_col: label_start + at,
            source_len: ch.len_utf8(),
            fg: Color::Default,
            bg: Color::Indexed(CODE_BG),
            modifiers: Modifiers::default(),
            tail: None,
            columns: 1,
        })
        .collect()
}

/// An indented code line: the four-column indent stays plain, the content
/// carries the code background, and no inline markup is read (#546). In the
/// raw view the text is the same and nothing is hidden.
fn project_indented_code(text: &str, raw: bool) -> Vec<ProjectedGlyph> {
    let lead = text.len() - text.trim_start_matches([' ', '\t']).len();
    text.char_indices()
        .map(|(source_col, ch)| {
            let mut glyph = plain_glyph(ch, source_col);
            if !raw && source_col >= lead {
                glyph.bg = Color::Indexed(CODE_BG);
            }
            glyph
        })
        .collect()
}

fn project_code_line(text: &str) -> Vec<ProjectedGlyph> {
    text.char_indices()
        .map(|(source_col, ch)| ProjectedGlyph {
            ch,
            source_col,
            source_len: ch.len_utf8(),
            fg: Color::Default,
            bg: Color::Indexed(CODE_BG),
            modifiers: Modifiers::default(),
            tail: None,
            columns: 1,
        })
        .collect()
}

/// The bullet drawn in place of a `-`, `*` or `+` list marker.
const BULLET: char = '\u{2022}';

/// Whether `line` is a list item, and the shape of its marker.
///
/// A marker needs its trailing space: `-word` is prose that starts with a
/// hyphen, and turning it into a bullet would silently rewrite what the
/// author wrote. `*` is accepted here even though it also opens emphasis,
/// because at line start followed by a space it is unambiguously a bullet --
/// `*em*` has no space after the first `*`.
fn list_item_kind(line: &str) -> Option<LineKind> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    let rest = &line[indent..];

    // Walked, never collected.
    //
    // This read `let rest: Vec<char> = line[indent..].chars().collect()`, so
    // every line that was not a heading or a fence -- almost every line --
    // allocated its whole text again as four bytes a character, on EVERY
    // keystroke, because the scan runs whenever the document revision moves.
    // At 100k lines that is the document rebuilt as a `Vec<char>` per key.
    // It is the same defect as round 2's per-line `String`: I found one
    // `collect()` in this path and left the other.
    let mut head = rest.chars();
    let first = head.next()?;
    if matches!(first, '-' | '*' | '+') && head.next().is_some_and(|ch| matches!(ch, ' ' | '\t')) {
        return Some(LineKind::ListItem {
            indent,
            marker_len: 2,
            ordered: false,
        });
    }

    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    let mut after = rest.chars().skip(digits);
    if (1..=9).contains(&digits)
        && matches!(after.next(), Some('.' | ')'))
        && after.next().is_some_and(|ch| matches!(ch, ' ' | '\t'))
    {
        return Some(LineKind::ListItem {
            indent,
            marker_len: digits + 2,
            ordered: true,
        });
    }
    None
}

/// Leading indentation columns and remaining slice for text inside a block quote,
/// accounting for source-column tab stops and a tab whose first column was
/// consumed as the quote marker's optional space.
fn quote_inner_indent(
    line: &str,
    source_col: usize,
    first_tab_end: Option<usize>,
) -> (usize, &str) {
    let mut bytes = 0;
    let mut column = source_col;
    for ch in line.chars() {
        match ch {
            ' ' => column += 1,
            '\t' => {
                column = if bytes == 0 {
                    first_tab_end.unwrap_or_else(|| (column / 4 + 1) * 4)
                } else {
                    (column / 4 + 1) * 4
                };
            }
            _ => break,
        }
        bytes += ch.len_utf8();
    }
    (column - source_col, &line[bytes..])
}

/// Whether `line` is a setext heading underline inside a block quote (`CommonMark` 4.3).
fn is_quote_setext_underline(line: &str, source_col: usize, first_tab_end: Option<usize>) -> bool {
    let (indent, rest) = quote_inner_indent(line, source_col, first_tab_end);
    indent < 4 && setext_underline_level(rest).is_some()
}

/// Whether `line` is an empty bullet or ordered list item inside a block quote (`CommonMark` 5.2).
fn is_empty_list_item(line: &str, source_col: usize, first_tab_end: Option<usize>) -> bool {
    let (indent, rest) = quote_inner_indent(line, source_col, first_tab_end);
    if indent >= 4 {
        return false;
    }
    let bytes = rest.as_bytes();
    if matches!(bytes.first(), Some(b'-' | b'*' | b'+')) {
        return bytes[1..].iter().all(|b| matches!(b, b' ' | b'\t'));
    }
    let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    (1..=9).contains(&digits)
        && matches!(bytes.get(digits), Some(b'.' | b')'))
        && bytes[digits + 1..]
            .iter()
            .all(|b| matches!(b, b' ' | b'\t'))
}

/// Whether `line` is a list item that can interrupt an open paragraph.
/// `CommonMark` permits bullets with content and ordered items starting at 1;
/// an empty item or an ordered item starting at 2 continues the paragraph.
/// `source_col` is the visual column where `line` starts; `first_tab_end` is
/// supplied when its first tab already consumed the quote marker's one column.
fn list_item_can_interrupt_paragraph(
    line: &str,
    source_col: usize,
    first_tab_end: Option<usize>,
) -> bool {
    // Indentation is measured in source columns, because quote parsing slices
    // away its prefix while tabs still advance to source tab stops.
    let (indent, rest) = quote_inner_indent(line, source_col, first_tab_end);
    if indent >= 4 {
        return false;
    }
    let Some(LineKind::ListItem {
        marker_len,
        ordered,
        ..
    }) = list_item_kind(rest)
    else {
        return false;
    };
    let Some(content) = rest.get(marker_len..) else {
        return false;
    };
    if content
        .trim_matches(|ch| matches!(ch, ' ' | '\t'))
        .is_empty()
    {
        return false;
    }
    if !ordered {
        return true;
    }
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    let start = rest.get(..digits).unwrap_or_default();
    let delimiter = rest.chars().nth(digits);
    matches!(delimiter, Some('.' | ')')) && start.parse::<u64>().ok() == Some(1)
}

/// An ordinary glyph: the character, its column, no styling.
fn plain_glyph(ch: char, source_col: usize) -> ProjectedGlyph {
    ProjectedGlyph {
        ch,
        source_col,
        source_len: ch.len_utf8(),
        fg: Color::Default,
        bg: Color::Default,
        modifiers: Modifiers::default(),
        tail: None,
        columns: 1,
    }
}

/// A list item: the indent is kept, the marker becomes a bullet.
///
/// The bullet is drawn **in the marker's own first column**, not appended, so
/// nothing shifts and every surviving glyph still carries the `source_col` it
/// came from. An ordered marker keeps its digits -- the number is content the
/// author chose -- and takes the heading colour so it reads as structure.
fn project_list_item(
    text: &str,
    indent: usize,
    marker_len: usize,
    ordered: bool,
    revealed: bool,
    raw: bool,
    refs: &[u64],
) -> Vec<ProjectedGlyph> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::with_capacity(chars.len());
    for (source_col, ch) in text.char_indices() {
        if raw && revealed && source_col >= indent && source_col < indent + marker_len {
            out.push(ProjectedGlyph {
                ch,
                source_col,
                source_len: ch.len_utf8(),
                fg: Color::Indexed(DELIMITER_FG),
                bg: Color::Default,
                modifiers: Modifiers::default(),
                tail: None,
                columns: 1,
            });
            continue;
        }
        if revealed || source_col < indent || source_col >= indent + marker_len {
            out.push(plain_glyph(ch, source_col));
            continue;
        }
        if ordered {
            if ch == ' ' {
                out.push(plain_glyph(ch, source_col));
            } else {
                out.push(ProjectedGlyph {
                    ch,
                    source_col,
                    source_len: ch.len_utf8(),
                    fg: Color::Indexed(heading_fg(1)),
                    bg: Color::Default,
                    modifiers: Modifiers::default(),
                    tail: None,
                    columns: 1,
                });
            }
        } else if source_col == indent {
            out.push(ProjectedGlyph {
                ch: BULLET,
                // The marker it replaces is one byte, whatever the bullet
                // costs to draw.
                source_col,
                source_len: ch.len_utf8(),
                fg: Color::Indexed(heading_fg(1)),
                bg: Color::Default,
                modifiers: Modifiers::default(),
                tail: None,
                columns: 1,
            });
        } else {
            out.push(plain_glyph(ch, source_col));
        }
        // The bullet marker's trailing space is drawn, so the bullet does not
        // touch the text (#539).
    }
    if !revealed {
        project_task_marker(&mut out, text, indent + marker_len);
    }
    if raw {
        style_task_marker_brackets(&mut out, text, indent + marker_len);
    }
    // The marker's own characters are structure, not emphasis. `* item *em*`
    // used to lose its bullet, because the leading `*` paired with the `*`
    // that opens `*em*` (round 2, finding 5).
    apply_inline_after(
        &mut out,
        &chars,
        text,
        revealed,
        raw,
        indent + marker_len,
        refs,
    );
    out
}

/// Ballot box drawn for an unchecked task, U+2610.
const TASK_OPEN: char = '\u{2610}';
/// Ballot box with check drawn for a checked task, U+2611.
const TASK_DONE: char = '\u{2611}';

/// A GFM task marker at byte `at` (`[ ]`, `[x]`, `[X]`, then a space or the end
/// of the line) is drawn as one box glyph on the `[` column; the rest of the
/// bracket is hidden. Display only: the bytes are untouched.
fn project_task_marker(out: &mut Vec<ProjectedGlyph>, text: &str, at: usize) {
    let Some(rest) = text.get(at..) else { return };
    let b = rest.as_bytes();
    if b.len() < 3 || b[0] != b'[' || b[2] != b']' || !matches!(b[1], b' ' | b'x' | b'X') {
        return;
    }
    if b.get(3).is_some_and(|c| *c != b' ') {
        return;
    }
    let box_ch = if b[1] == b' ' { TASK_OPEN } else { TASK_DONE };
    out.retain(|g| g.source_col != at + 1 && g.source_col != at + 2);
    if let Some(g) = out.iter_mut().find(|g| g.source_col == at) {
        g.ch = box_ch;
    }
}

/// Raw view only: the `[` and `]` of a GFM task marker at byte `at` (the same
/// shape [`project_task_marker`] accepts) in `DELIMITER_FG`; the space or `x`
/// between them stays ordinary text (F-057, issue #388).
fn style_task_marker_brackets(out: &mut [ProjectedGlyph], text: &str, at: usize) {
    let Some(rest) = text.get(at..) else { return };
    let b = rest.as_bytes();
    if b.len() < 3 || b[0] != b'[' || b[2] != b']' || !matches!(b[1], b' ' | b'x' | b'X') {
        return;
    }
    if b.get(3).is_some_and(|c| *c != b' ') {
        return;
    }
    for glyph in out.iter_mut() {
        if glyph.source_col == at || glyph.source_col == at + 2 {
            glyph.fg = Color::Indexed(DELIMITER_FG);
        }
    }
}

/// Block-level tag names that open a type 6 HTML block (`CommonMark` 4.6).
const HTML_BLOCK_TAGS: &[&str] = &[
    "address",
    "article",
    "aside",
    "base",
    "basefont",
    "blockquote",
    "body",
    "caption",
    "center",
    "col",
    "colgroup",
    "dd",
    "details",
    "dialog",
    "dir",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "frame",
    "frameset",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hr",
    "html",
    "iframe",
    "legend",
    "li",
    "link",
    "main",
    "menu",
    "menuitem",
    "nav",
    "noframes",
    "ol",
    "optgroup",
    "option",
    "p",
    "param",
    "search",
    "section",
    "summary",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "title",
    "tr",
    "track",
    "ul",
];

/// How the HTML block `line` opens ends, if `line` opens one (`CommonMark` 4.6
/// start conditions 1 to 7). `continues_block` (the previous line was not
/// blank: a paragraph, or a quote or list line a paragraph may continue
/// lazily) stops type 7, which may not interrupt a paragraph.
fn html_block_start(line: &str, continues_block: bool) -> Option<HtmlEnd> {
    let rest = line.trim_start_matches([' ', '\t']);
    let rest = rest.strip_prefix('<')?;
    let lower = rest.to_ascii_lowercase();
    // 2 to 5: comment, processing instruction, declaration, CDATA.
    if lower.starts_with("!--") {
        return Some(HtmlEnd::Contains("-->"));
    }
    if lower.starts_with('?') {
        return Some(HtmlEnd::Contains("?>"));
    }
    if lower.starts_with("![cdata[") {
        return Some(HtmlEnd::Contains("]]>"));
    }
    if lower.starts_with('!') && lower[1..].starts_with(|c: char| c.is_ascii_alphabetic()) {
        return Some(HtmlEnd::Contains(">"));
    }
    let closing = lower.starts_with('/');
    let name_part = if closing { &lower[1..] } else { &lower[..] };
    let name_len = name_part
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-')
        .count();
    let name = &name_part[..name_len];
    if name.is_empty() || !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return None;
    }
    let after = &name_part[name_len..];
    // 1: raw text elements (an opening tag only).
    if !closing && matches!(name, "script" | "pre" | "style" | "textarea") {
        let ends_name = after.is_empty() || after.starts_with([' ', '\t', '>']);
        if ends_name {
            return Some(HtmlEnd::Contains(match name {
                "script" => "</script>",
                "pre" => "</pre>",
                "style" => "</style>",
                _ => "</textarea>",
            }));
        }
    }
    // 6: a block-level tag name, then a blank, `>`, `/>` or the end of line.
    if HTML_BLOCK_TAGS.contains(&name)
        && (after.is_empty() || after.starts_with([' ', '\t', '>']) || after.starts_with("/>"))
    {
        return Some(HtmlEnd::Blank);
    }
    // 7: one complete open or closing tag alone on the line.
    let raw_text_tag = matches!(name, "script" | "pre" | "style" | "textarea");
    if !continues_block
        && !raw_text_tag
        && lone_html_tag(&rest[usize::from(closing)..][name_len..], closing)
    {
        return Some(HtmlEnd::Blank);
    }
    None
}

/// Whether `after_name` (the text after a tag name) completes an open tag, or
/// a closing tag when `closing`, and only blanks follow it.
#[allow(clippy::many_single_char_names)]
fn lone_html_tag(after_name: &str, closing: bool) -> bool {
    let b = after_name.as_bytes();
    let blank = |c: u8| matches!(c, b' ' | b'\t');
    let mut i = 0;
    if closing {
        while b.get(i).is_some_and(|c| blank(*c)) {
            i += 1;
        }
        return b.get(i) == Some(&b'>') && after_name[i + 1..].trim_matches([' ', '\t']).is_empty();
    }
    loop {
        #[cfg(test)]
        record_projection_work(1);
        let start = i;
        while b.get(i).is_some_and(|c| blank(*c)) {
            i += 1;
        }
        match b.get(i) {
            Some(b'>') => return after_name[i + 1..].trim_matches([' ', '\t']).is_empty(),
            Some(b'/') => {
                return b.get(i + 1) == Some(&b'>')
                    && after_name[i + 2..].trim_matches([' ', '\t']).is_empty();
            }
            Some(c) if i > start && (c.is_ascii_alphabetic() || *c == b'_' || *c == b':') => {
                i += 1;
                while b.get(i).is_some_and(|c| {
                    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b':' | b'-')
                }) {
                    i += 1;
                }
                // Optional value: blanks, `=`, blanks, then a quoted or bare value.
                let mut j = i;
                while b.get(j).is_some_and(|c| blank(*c)) {
                    j += 1;
                }
                if b.get(j) == Some(&b'=') {
                    j += 1;
                    while b.get(j).is_some_and(|c| blank(*c)) {
                        j += 1;
                    }
                    match b.get(j) {
                        Some(q @ (b'"' | b'\'')) => {
                            let Some(end) = after_name[j + 1..].find(char::from(*q)) else {
                                return false;
                            };
                            i = j + 1 + end + 1;
                        }
                        Some(_) => {
                            let len = b[j..]
                                .iter()
                                .take_while(|c| {
                                    !matches!(
                                        c,
                                        b' ' | b'\t' | b'"' | b'\'' | b'=' | b'<' | b'>' | b'`'
                                    )
                                })
                                .count();
                            if len == 0 {
                                return false;
                            }
                            i = j + len;
                        }
                        None => return false,
                    }
                }
            }
            _ => return false,
        }
    }
}

/// Whether `line` is a thematic break: up to three spaces, then three or more
/// of one of `-`, `*`, `_`, optionally spaced, and nothing else (`CommonMark` 4.1).
fn is_thematic_break(line: &str) -> bool {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return false;
    }
    let mut marks = 0;
    let mut kind = None;
    for c in line[indent..].chars() {
        #[cfg(test)]
        record_projection_work(1);
        match c {
            ' ' => {}
            '-' | '*' | '_' if kind.is_none() || kind == Some(c) => {
                kind = Some(c);
                marks += 1;
            }
            _ => return false,
        }
    }
    marks >= 3
}

/// A rule: every source character from the first mark to the last becomes one
/// rule glyph on its own column, so the line keeps its length and the caret
/// and click mapping stay one-to-one.
fn project_thematic_break(text: &str, revealed: bool) -> Vec<ProjectedGlyph> {
    let last_mark = text.trim_end().len();
    let first_mark = text.len() - text.trim_start_matches(' ').len();
    text.char_indices()
        .map(|(source_col, ch)| {
            let mut glyph = plain_glyph(ch, source_col);
            if !revealed && source_col >= first_mark && source_col < last_mark {
                glyph.ch = RULE;
                glyph.fg = Color::Indexed(TABLE_BORDER_FG);
            }
            glyph
        })
        .collect()
}

/// The glyph a thematic break is drawn with.
const RULE: char = '\u{2500}';
/// The bar a block quote level is drawn with, in place of its `>`.
const QUOTE_BAR: char = '\u{2502}';

/// Byte length of the `>` prefix of a block quote line (up to three leading
/// spaces; a nested marker may follow its predecessor's optional whitespace
/// and up to three expanded indentation columns), or `None`.
fn block_quote_prefix(line: &str) -> Option<usize> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 || !line[indent..].starts_with('>') {
        return None;
    }
    let bytes = line.as_bytes();
    let mut at = indent;
    let mut column = indent;
    while bytes.get(at) == Some(&b'>') {
        let marker_column = column;
        at += 1;
        column += 1;
        if bytes.get(at) == Some(&b' ') {
            at += 1;
            column += 1;
        } else if bytes.get(at) == Some(&b'\t') {
            // Keep a tab in the inner text unless it actually separates two
            // quote markers. The nested-prefix probe below applies its full
            // tab-stop width, less the one column consumed by `>`.
            let probe_column = (column / 4 + 1) * 4;
            let mut probe_at = at + 1;
            let mut nested_column = probe_column;
            while let Some(blank) = bytes.get(probe_at) {
                match blank {
                    b' ' => nested_column += 1,
                    b'\t' => nested_column = (nested_column / 4 + 1) * 4,
                    _ => break,
                }
                probe_at += 1;
            }
            // One column is the marker and one is the optional quote-space;
            // only columns after both count toward CommonMark's 3-column cap.
            let residual_indent = nested_column.saturating_sub(marker_column + 2);
            if bytes.get(probe_at) == Some(&b'>') && residual_indent <= 3 {
                at = probe_at;
                column = nested_column;
                continue;
            }
            break;
        }

        // Whitespace beyond the marker's optional single space belongs to a
        // nested quote only when its expanded indentation is at most 3.
        let mut probe_at = at;
        let mut nested_column = column;
        while let Some(blank) = bytes.get(probe_at) {
            match blank {
                b' ' => nested_column += 1,
                b'\t' => nested_column = (nested_column / 4 + 1) * 4,
                _ => break,
            }
            probe_at += 1;
        }
        let residual_indent = nested_column.saturating_sub(marker_column + 2);
        if bytes.get(probe_at) == Some(&b'>') && residual_indent <= 3 {
            at = probe_at;
            column = nested_column;
            continue;
        }
        break;
    }
    Some(at)
}

/// Visual source column after a quote prefix. `prefix_len` is a byte count;
/// tabs in a nested prefix can make the corresponding source column larger.
/// If the inner text starts with a tab after `>`, it also returns that tab's
/// stop so its consumed quote-space column is not expanded a second time.
fn block_quote_inner_column(line: &str, prefix_len: usize) -> (usize, Option<usize>) {
    let prefix = &line[..prefix_len];
    let mut column = 0;
    for ch in prefix.chars() {
        if ch == '\t' {
            column = (column / 4 + 1) * 4;
        } else {
            column += 1;
        }
    }
    // If the optional quote-space is a tab, the tab remains in `inner`; give
    // the interruption parser both the post-consumption column and tab stop.
    if prefix.ends_with('>') && line[prefix_len..].starts_with('\t') {
        let tab_end = (column / 4 + 1) * 4;
        return (column + 1, Some(tab_end));
    }
    (column, None)
}

/// A block quote line: each `>` is drawn as a bar on its own column (its
/// optional space is kept), and the quoted content is projected as the line
/// it would be on its own, a list item or plain text, with columns shifted
/// back onto the source line.
fn project_block_quote(
    text: &str,
    prefix_len: usize,
    revealed: bool,
    raw: bool,
    refs: &[u64],
) -> Vec<ProjectedGlyph> {
    // `text` is the scanned line, but a stale caller could pass another: fall
    // back to plain text rather than slice inside a character.
    if !text.is_char_boundary(prefix_len) {
        return project_plain(text, revealed, raw, refs);
    }
    let mut out: Vec<ProjectedGlyph> = text[..prefix_len]
        .char_indices()
        .map(|(source_col, ch)| {
            let mut glyph = plain_glyph(ch, source_col);
            if !revealed && ch == '>' {
                glyph.ch = QUOTE_BAR;
                glyph.fg = Color::Indexed(TABLE_BORDER_FG);
            }
            glyph
        })
        .collect();
    let rest = &text[prefix_len..];
    let inner = match list_item_kind(rest) {
        Some(LineKind::ListItem {
            indent,
            marker_len,
            ordered,
        }) => project_list_item(rest, indent, marker_len, ordered, revealed, raw, refs),
        _ => project_plain(rest, revealed, raw, refs),
    };
    out.extend(inner.into_iter().map(|g| ProjectedGlyph {
        source_col: g.source_col + prefix_len,
        ..g
    }));
    out
}

/// One inline span: where its delimiters sit and what it means.
#[derive(Debug, Clone, Copy)]
struct InlineSpan {
    open_start: usize,
    open_end: usize,
    close_start: usize,
    close_end: usize,
    kind: InlineKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InlineKind {
    Strong,
    Emphasis,
    Code,
}

/// Whether the character at `index` is escaped by a backslash.
///
/// An ODD number of backslashes immediately before it escapes it; an even
/// number is backslashes escaping each other. `\*not em\*` is literal text
/// and used to draw as `not em` with both asterisks hidden -- the editor
/// swallowing exactly the characters the author wrote a backslash to keep.
fn is_escaped(chars: &[char], index: usize) -> bool {
    let mut backslashes = 0usize;
    let mut i = index;
    while i > 0 && chars[i - 1] == '\\' {
        #[cfg(test)]
        record_projection_work(1);
        backslashes += 1;
        i -= 1;
    }
    backslashes % 2 == 1
}

/// Finds matched inline spans.
///
/// Code spans come first (longest backtick run first), because their content
/// is literal: a double-backtick span may hold a single backtick, and a `*`
/// inside a code span is never emphasis. Emphasis and strong
/// emphasis are then paired by [`emphasis_spans`] over the characters no code
/// span took.
///
/// An **unmatched** delimiter yields no span and therefore stays literal: an
/// unclosed run is a typo in progress, and swallowing the character the author
/// just typed is the worst thing an editor can do.
fn inline_spans(chars: &[char]) -> Vec<InlineSpan> {
    let mut spans: Vec<InlineSpan> = Vec::new();
    let mut taken = vec![false; chars.len()];

    for len in [2usize, 1] {
        let mut open: Option<usize> = None;
        let mut i = 0;
        while i + len <= chars.len() {
            #[cfg(test)]
            record_projection_work(1);
            let run = (i..i + len).all(|j| chars[j] == '`' && !taken[j]);
            let bounded = run
                && chars.get(i + len) != Some(&'`')
                && (i == 0 || chars[i - 1] != '`')
                && !is_escaped(chars, i);
            if bounded {
                // A code span has no flanking rule: "`` a `b` c ``" opens with
                // a space after the delimiter and is still a code span.
                match open {
                    None => open = Some(i),
                    Some(o) if i > o + len => {
                        // CommonMark 6.1: content that begins and ends with a
                        // space, and is not all spaces, loses one from each
                        // side. The two spaces are drawn as part of the
                        // delimiters, i.e. hidden (#544).
                        let inner = &chars[o + len..i];
                        let pad = usize::from(
                            inner.len() >= 2
                                && inner.first() == Some(&' ')
                                && inner.last() == Some(&' ')
                                && inner.iter().any(|c| *c != ' '),
                        );
                        spans.push(InlineSpan {
                            open_start: o,
                            open_end: o + len + pad,
                            close_start: i - pad,
                            close_end: i + len,
                            kind: InlineKind::Code,
                        });
                        for slot in taken.iter_mut().take(i + len).skip(o) {
                            #[cfg(test)]
                            record_projection_work(1);
                            *slot = true;
                        }
                        open = None;
                    }
                    Some(_) => {}
                }
                i += len;
                continue;
            }
            i += 1;
        }
    }
    emphasis_spans(chars, &taken, &mut spans);
    spans
}

/// One run of `*` or `_` that may open or close emphasis.
struct DelimiterRun {
    ch: char,
    /// Characters of the run not yet used by a span: `start..end`.
    start: usize,
    end: usize,
    /// The run's length when it was found (the "multiple of 3" rule reads it).
    original: usize,
    can_open: bool,
    can_close: bool,
}

/// Pairs `*` and `_` runs into emphasis (one delimiter) and strong emphasis
/// (two), nesting and adjacency included: `***x***`, `**a *b***`,
/// `**a *b* c**` (`CommonMark` 6.2, the delimiter-stack algorithm).
///
/// Flanking is the whitespace form that was already in force: an opener needs
/// something non-blank after it and a closer something non-blank before it, so
/// `2 * 3 * 4` keeps both asterisks. `_` is not emphasis INSIDE a word, so
/// `my_var_name` keeps its underscores; `*` has no such rule. A backslash-escaped
/// delimiter is literal. Characters in `taken` (code spans) are never read.
fn emphasis_spans(chars: &[char], taken: &[bool], spans: &mut Vec<InlineSpan>) {
    let mut runs: Vec<DelimiterRun> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        #[cfg(test)]
        record_projection_work(1);
        let ch = chars[i];
        if !matches!(ch, '*' | '_') || taken[i] || is_escaped(chars, i) {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < chars.len() && chars[j] == ch && !taken[j] {
            #[cfg(test)]
            record_projection_work(1);
            j += 1;
        }
        let before = i.checked_sub(1).map(|k| chars[k]);
        let after = chars.get(j).copied();
        let intraword = ch == '_'
            && before.is_some_and(char::is_alphanumeric)
            && after.is_some_and(char::is_alphanumeric);
        runs.push(DelimiterRun {
            ch,
            start: i,
            end: j,
            original: j - i,
            can_open: !intraword && after.is_some_and(|c| !c.is_whitespace()),
            can_close: !intraword && before.is_some_and(|c| !c.is_whitespace()),
        });
        i = j;
    }

    // Indices into `runs` that are still candidates, in order.
    let mut stack: Vec<usize> = Vec::new();
    // CommonMark's `openers_bottom`: once a closer of some kind has found no
    // opener, no later closer of that kind can use a run before it, so a line
    // of many unmatched delimiters is not rescanned per closer.
    let mut bottoms = [0usize; 12];
    for at in 0..runs.len() {
        if runs[at].can_close {
            let key = usize::from(runs[at].ch == '_') * 6
                + usize::from(runs[at].can_open) * 3
                + runs[at].original % 3;
            while runs[at].start < runs[at].end {
                let floor = bottoms[key];
                let found = (0..stack.len())
                    .rev()
                    .take_while(|&k| stack[k] >= floor)
                    .find(|&k| {
                        #[cfg(test)]
                        record_projection_work(1);
                        let (open, close) = (&runs[stack[k]], &runs[at]);
                        // CommonMark's "multiple of 3" rule.
                        let odd_match = (open.can_close || close.can_open)
                            && (open.original + close.original) % 3 == 0
                            && !(open.original % 3 == 0 && close.original % 3 == 0);
                        open.ch == close.ch && open.can_open && open.end > open.start && !odd_match
                    });
                let Some(slot) = found else {
                    bottoms[key] = at;
                    break;
                };
                let o = stack[slot];
                let used = if runs[o].end - runs[o].start >= 2 && runs[at].end - runs[at].start >= 2
                {
                    2
                } else {
                    1
                };
                spans.push(InlineSpan {
                    open_start: runs[o].end - used,
                    open_end: runs[o].end,
                    close_start: runs[at].start,
                    close_end: runs[at].start + used,
                    kind: if used == 2 {
                        InlineKind::Strong
                    } else {
                        InlineKind::Emphasis
                    },
                });
                runs[o].end -= used;
                runs[at].start += used;
                // Runs between the pair can no longer match anything.
                stack.truncate(slot + 1);
                if runs[o].end == runs[o].start {
                    stack.pop();
                }
            }
        }
        if runs[at].can_open && runs[at].end > runs[at].start {
            stack.push(at);
        }
    }
}

/// [`apply_inline`] restricted to the part of the line at or after `from`
/// characters, so a list marker's own `*` is never read as emphasis.
fn apply_inline_after(
    out: &mut Vec<ProjectedGlyph>,
    chars: &[char],
    text: &str,
    revealed: bool,
    raw: bool,
    from: usize,
    refs: &[u64],
) {
    let from = from.min(chars.len());
    let tail_chars: Vec<char> = chars[from..].to_vec();
    let tail_text: String = tail_chars.iter().collect();
    let offset = text
        .char_indices()
        .nth(from)
        .map_or(text.len(), |(byte, _)| byte);
    let mut tail: Vec<ProjectedGlyph> = out
        .iter()
        .filter(|g| g.source_col >= offset)
        .map(|g| ProjectedGlyph {
            source_col: g.source_col - offset,
            ..g.clone()
        })
        .collect();
    apply_inline(
        &mut tail,
        &tail_chars,
        &tail_text,
        revealed,
        raw,
        (refs, true),
    );
    out.retain(|g| g.source_col < offset);
    out.extend(tail.into_iter().map(|g| ProjectedGlyph {
        source_col: g.source_col + offset,
        ..g
    }));
}

/// Per-byte coverage of the inline spans of one line, built from range
/// differences in one pass over the spans and one prefix sum over the bytes.
/// A glyph is then classified by one lookup, where testing it against every
/// span was glyphs x spans. Each effect a span has is idempotent (set a flag
/// or a colour), so the union of the covering spans is exactly the result of
/// applying every span in turn.
struct SpanCoverage {
    /// Per byte: [marker, bold, italic, code background, delimiter colour].
    counts: Vec<[i32; 5]>,
}

impl SpanCoverage {
    const MARKER: usize = 0;
    const BOLD: usize = 1;
    const ITALIC: usize = 2;
    const CODE: usize = 3;
    const DELIM: usize = 4;

    fn new(len: usize, spans: &[InlineSpan], revealed: bool, raw: bool) -> Self {
        #[cfg(test)]
        record_projection_work(spans.len().saturating_add(len));
        let mut counts = vec![[0i32; 5]; len + 1];
        let mut add = |range: Range<usize>, slot: usize| {
            if range.start < range.end {
                counts[range.start][slot] += 1;
                counts[range.end.min(len)][slot] -= 1;
            }
        };
        for span in spans {
            let content = span.open_end..span.close_start;
            let markers = [
                span.open_start..span.open_end,
                span.close_start..span.close_end,
            ];
            let kind_slot = match span.kind {
                InlineKind::Strong => Some(Self::BOLD),
                InlineKind::Emphasis => Some(Self::ITALIC),
                InlineKind::Code => None,
            };
            for marker in &markers {
                add(marker.clone(), Self::MARKER);
            }
            // A marker takes the kind's style in the revealed view, and only
            // the delimiter colour (plus bold or italic) in the raw view.
            let styled_markers = revealed && !raw;
            let apply_kind =
                |add: &mut dyn FnMut(Range<usize>, usize), range: Range<usize>| match kind_slot {
                    Some(slot) => add(range, slot),
                    None => add(range, Self::CODE),
                };
            apply_kind(&mut add, content);
            for marker in &markers {
                if styled_markers {
                    apply_kind(&mut add, marker.clone());
                } else if raw {
                    add(marker.clone(), Self::DELIM);
                    if let Some(slot) = kind_slot {
                        add(marker.clone(), slot);
                    }
                }
            }
        }
        let mut running = [0i32; 5];
        for entry in &mut counts {
            for (slot, total) in running.iter_mut().enumerate() {
                *total += entry[slot];
                entry[slot] = *total;
            }
        }
        Self { counts }
    }

    fn is_marker(&self, col: usize) -> bool {
        self.counts.get(col).is_some_and(|c| c[Self::MARKER] > 0)
    }

    fn style(&self, glyph: &mut ProjectedGlyph) {
        let Some(c) = self.counts.get(glyph.source_col) else {
            return;
        };
        if c[Self::BOLD] > 0 {
            glyph.modifiers.bold = true;
        }
        if c[Self::ITALIC] > 0 {
            glyph.modifiers.italic = true;
        }
        if c[Self::CODE] > 0 {
            glyph.bg = Color::Indexed(CODE_BG);
        }
        if c[Self::DELIM] > 0 {
            glyph.fg = Color::Indexed(DELIMITER_FG);
        }
    }
}

/// Styles already-projected glyphs and drops the delimiter glyphs.
///
/// `inline_spans` works in CHARACTER indices, because delimiter runs are
/// counted in characters; glyphs carry BYTE offsets. `byte_of` is the bridge,
/// built once, so neither side has to know the other's units. Mixing the two
/// silently is finding 10 of the #150 review.
fn apply_inline(
    out: &mut Vec<ProjectedGlyph>,
    chars: &[char],
    text: &str,
    revealed: bool,
    raw: bool,
    (refs, images): (&[u64], bool),
) {
    let spans = inline_spans(chars);
    if spans.is_empty() {
        if raw {
            style_link_punctuation(out, text, &[]);
            style_reference_brackets(out, text, &[], refs);
        } else if !revealed {
            hide_link_syntax(out, text, &[]);
            inline_extras::project(out, text, &[], refs, images);
        }
        return;
    }
    let mut byte_of: Vec<usize> = text.char_indices().map(|(b, _)| b).collect();
    byte_of.push(text.len());
    let spans: Vec<InlineSpan> = spans
        .iter()
        .map(|span| InlineSpan {
            open_start: byte_of[span.open_start],
            open_end: byte_of[span.open_end],
            close_start: byte_of[span.close_start],
            close_end: byte_of[span.close_end],
            kind: span.kind,
        })
        .collect();
    // One pass over the spans fills per-byte coverage counts, so each glyph is
    // classified once, whatever the number of spans (R5-LIN-01, R5-LIN-05).
    let cover = SpanCoverage::new(text.len(), &spans, revealed, raw);
    if !revealed {
        out.retain(|g| !cover.is_marker(g.source_col));
    }
    for glyph in out.iter_mut() {
        cover.style(glyph);
    }
    if raw || !revealed {
        let code: Vec<Range<usize>> = spans
            .iter()
            .filter(|s| s.kind == InlineKind::Code)
            .map(|s| s.open_start..s.close_end)
            .collect();
        if raw {
            style_link_punctuation(out, text, &code);
            style_reference_brackets(out, text, &code, refs);
        } else {
            hide_link_syntax(out, text, &code);
            inline_extras::project(out, text, &code, refs, images);
        }
    }
}

/// Whether the byte before `start` is an unescaped `!`, which makes the
/// construct at `start` an image rather than a link. An odd run of
/// backslashes escapes the `!`; an even run escapes itself (the same rule as
/// `is_escaped`).
fn preceded_by_image_bang(bytes: &[u8], start: usize) -> bool {
    let Some(at) = start.checked_sub(1) else {
        return false;
    };
    let backslashes = bytes[..at]
        .iter()
        .rev()
        .take_while(|b| **b == b'\\')
        .count();
    bytes[at] == b'!' && backslashes % 2 == 0
}

/// Rendered view, caret elsewhere: drops the glyphs of each inline link's
/// opening `[` and its `](target "title")` tail, so the line draws the label
/// only (issue #535, scenario "Render emphasis and links"). The bytes stay in
/// the source; only the glyphs go, exactly as for an emphasis marker, so
/// caret mapping across the gap is the one the emphasis markers already use.
///
/// Links are found by [`parse_links_in_line`], the parser link activation
/// uses. Left visible: a link that starts inside a code span in `code`, an
/// image (`![alt](src)`, which has its own handling) and a link with an empty
/// label (hiding it would leave nothing to draw or click).
fn hide_link_syntax(out: &mut Vec<ProjectedGlyph>, text: &str, code: &[Range<usize>]) {
    // Most lines hold no link; skip the parse for them.
    if !text.contains('[') {
        return;
    }
    let bytes = text.as_bytes();
    let code_mask = inline_extras::Mask::from_ranges(bytes.len(), code);
    let mut hidden = inline_extras::Mask::new(bytes.len());
    let mut any_hidden = false;
    for link in parse_links_in_line(text) {
        // `parse_links_in_line` returns the label as the verbatim slice between
        // `[` and `]`, so the `]` sits at `start + 1 + label.len()`.
        let label_start = link.span.start + 1;
        let label_end = label_start + link.text.len();
        // A code span that holds the start of the link, or the `]` or the end
        // of its tail, would be half eaten by hiding; the whole link stays.
        let in_code = |at: usize| code_mask.has(at);
        if link.text.is_empty()
            || in_code(link.span.start)
            || in_code(label_end)
            || in_code(link.span.end - 1)
            || preceded_by_image_bang(bytes, link.span.start)
        {
            continue;
        }
        hidden.set(link.span.start..label_start);
        hidden.set(label_end..link.span.end);
        any_hidden = true;
    }
    if any_hidden {
        out.retain(|g| !hidden.has(g.source_col));
    }
}

/// Raw view only: draws the punctuation of each inline link or image
/// reference, `[`, `]`, `(`, `)` and an unescaped leading `!`, in
/// `DELIMITER_FG`, leaving the label and the target as ordinary text (F-057,
/// issue #236). Links are found by [`parse_links_in_line`], the parser link
/// activation uses, so the editor styles what it can activate. A link that
/// starts inside a code span in `code` (byte ranges) is code, not a link.
/// Headings do not run inline styling today, so a link in a heading is not
/// styled either.
fn style_link_punctuation(out: &mut [ProjectedGlyph], text: &str, code: &[Range<usize>]) {
    let bytes = text.as_bytes();
    let code_mask = inline_extras::Mask::from_ranges(bytes.len(), code);
    let mut styled = inline_extras::Mask::new(bytes.len());
    for link in parse_links_in_line(text) {
        if code_mask.has(link.span.start) {
            continue;
        }
        let label_end = link.span.start + 1 + link.text.len();
        let mut columns = vec![link.span.start, label_end, label_end + 1, link.span.end - 1];
        let bang = link.span.start.checked_sub(1);
        if let Some(at) = bang {
            // An odd run of backslashes escapes the `!`; an even run escapes
            // itself (the same rule as `is_escaped`).
            let backslashes = bytes[..at]
                .iter()
                .rev()
                .take_while(|b| **b == b'\\')
                .count();
            let escaped = backslashes % 2 == 1;
            if bytes[at] == b'!' && !escaped {
                columns.push(at);
            }
        }
        for column in columns {
            styled.set(column..column + 1);
        }
    }
    for glyph in out.iter_mut() {
        if styled.has(glyph.source_col) {
            glyph.fg = Color::Indexed(DELIMITER_FG);
        }
    }
}

/// Raw view only: draws the `[` and `]` of each defined reference link in
/// `DELIMITER_FG` (F-057, issue #388); the label and key stay ordinary text.
fn style_reference_brackets(
    out: &mut [ProjectedGlyph],
    text: &str,
    code: &[Range<usize>],
    refs: &[u64],
) {
    let columns = inline_extras::raw_reference_brackets(text, code, refs);
    if columns.is_empty() {
        return;
    }
    let mut styled = inline_extras::Mask::new(text.len());
    for column in columns {
        styled.set(column..column + 1);
    }
    for glyph in out.iter_mut() {
        if styled.has(glyph.source_col) {
            glyph.fg = Color::Indexed(DELIMITER_FG);
        }
    }
}

/// Byte ranges (open marker start to close marker end) of the code spans in `text`.
fn code_byte_ranges(text: &str) -> Vec<Range<usize>> {
    let chars: Vec<char> = text.chars().collect();
    let mut byte_of: Vec<usize> = text.char_indices().map(|(b, _)| b).collect();
    byte_of.push(text.len());
    inline_spans(&chars)
        .iter()
        .filter(|s| s.kind == InlineKind::Code)
        .map(|s| byte_of[s.open_start]..byte_of[s.close_end])
        .collect()
}

/// A plain line, with inline spans styled and their delimiters hidden.
fn project_plain(text: &str, revealed: bool, raw: bool, refs: &[u64]) -> Vec<ProjectedGlyph> {
    project_plain_with(text, revealed, raw, refs, true)
}

/// [`project_plain`], with inline images projected only when `images`.
fn project_plain_with(
    text: &str,
    revealed: bool,
    raw: bool,
    refs: &[u64],
    images: bool,
) -> Vec<ProjectedGlyph> {
    let chars: Vec<char> = text.chars().collect();
    #[cfg(test)]
    record_projection_work(chars.len());
    let mut out: Vec<ProjectedGlyph> = text
        .char_indices()
        .map(|(source_col, ch)| plain_glyph(ch, source_col))
        .collect();
    apply_inline(&mut out, &chars, text, revealed, raw, (refs, images));
    out
}

/// Foreground of a table's border glyphs. It is not `DELIMITER_FG`: that colour
/// marks syntax the rendered view hides, and a table border is not syntax the
/// reader sees through.
const TABLE_BORDER_FG: u8 = 244;

/// Screen columns one grapheme cluster takes inside a table cell.
///
/// A tab or any other control character is one blank column, so the terminal
/// never expands it. A cluster the width table gives no width (a lone
/// combining mark) still takes one column, so every cluster owns a cell.
fn cluster_columns(cluster: &str) -> u8 {
    if cluster.chars().next().is_some_and(char::is_control) {
        return 1;
    }
    grapheme_width(cluster, AmbiguousWidth::Narrow).clamp(1, 2)
}

/// Screen columns of a cell's text, counted by grapheme cluster.
fn cell_width(text: &str) -> usize {
    text.graphemes(true)
        .map(|cluster| usize::from(cluster_columns(cluster)))
        .sum()
}

/// The glyphs one table cell draws, `source_col` relative to the cell text.
///
/// Inline markup in a cell is projected like any other line (GFM 4.10, issue
/// #550): emphasis, strong and code markers are hidden and their text styled,
/// link syntax is hidden down to its label, and `\|` draws as `|` (the
/// backslash is hidden; the pipe is not a separator, see `split_row`). The
/// bytes stay in the file, so a hidden character has no glyph and a click
/// lands on a glyph that stands for a byte, as for any projected line.
fn cell_glyphs(cell: &str) -> Vec<ProjectedGlyph> {
    let chars: Vec<char> = cell.chars().collect();
    let mut run = cluster_glyphs(cell, project_plain(cell, false, false, &[]));
    if cell.contains('\\') {
        let mut byte_of: Vec<usize> = cell.char_indices().map(|(b, _)| b).collect();
        byte_of.push(cell.len());
        run.retain(|g| {
            let index = byte_of.partition_point(|&b| b < g.source_col);
            !(g.ch == '\\' && chars.get(index + 1) == Some(&'|') && !is_escaped(&chars, index))
        });
    }
    run
}

/// Whether a cell can hold anything [`cell_glyphs`] changes. Most cells hold
/// none of these, and then the cell's text is its drawing.
fn cell_has_markup(cell: &str) -> bool {
    cell.contains(['*', '_', '`', '\\', '[', '<', '!', '&'])
}

/// Screen columns a table cell draws, markup hidden.
fn cell_columns(cell: &str) -> usize {
    if !cell_has_markup(cell) {
        return cell_width(cell);
    }
    cell_glyphs(cell)
        .iter()
        .map(|g| usize::from(g.columns))
        .sum()
}

/// Every extended grapheme cluster of `text` with the byte offset it starts at
/// and the screen columns it takes, by the same rule a table cell uses
/// ([`cluster_columns`]): 1 for a base with its marks, 2 for a wide cluster, 1
/// for a control character.
///
/// The single source of display width for everything outside a table that has
/// to line text up: the body glyph run, the overlay boxes, the palette dialog,
/// and the caret and click mapping of a line drawn as its bytes (F-003-STA-02).
pub fn display_clusters(text: &str) -> impl Iterator<Item = (usize, &str, u8)> {
    text.grapheme_indices(true)
        .map(|(offset, cluster)| (offset, cluster, cluster_columns(cluster)))
}

/// Screen columns `text` takes, counted by grapheme cluster (F-031-STA-02).
#[must_use]
pub fn text_columns(text: &str) -> usize {
    cell_width(text)
}

/// The longest prefix of `text` made of whole clusters that fits in `max`
/// screen columns. A cluster that would straddle the limit is left out whole,
/// so a combining mark is never parted from its base.
#[must_use]
pub fn prefix_within_columns(text: &str, max: usize) -> &str {
    let mut used = 0usize;
    for (offset, _, columns) in display_clusters(text) {
        used += usize::from(columns);
        if used > max {
            return &text[..offset];
        }
    }
    text
}

/// `text` cut to `width` screen columns by whole clusters and padded with
/// spaces up to exactly `width` columns, or one short when a wide cluster
/// would have straddled the edge.
#[must_use]
pub fn fit_columns(text: &str, width: usize) -> String {
    let kept = prefix_within_columns(text, width);
    let mut out = String::with_capacity(width + (kept.len() - kept.chars().count()));
    out.push_str(kept);
    for _ in text_columns(kept)..width {
        out.push(' ');
    }
    out
}

/// Gives every grapheme cluster of `text` one glyph in a run of per-scalar
/// glyphs, the way a table cell does (F-003-STA-02, F-009-STA-04).
///
/// A glyph that starts a cluster takes the cluster's columns; the scalars after
/// it, adjacent in the source and still drawn, move into its `tail` and are
/// drawn in its cell; a wide cluster is followed by the 0-column continuation
/// glyph, so a glyph's index in the run stays its screen column. A mark whose
/// base is not drawn (hidden syntax in front of it) stays a glyph of its own,
/// one column wide. Pure ASCII has nothing to merge and comes back as it was.
fn cluster_glyphs(text: &str, glyphs: Vec<ProjectedGlyph>) -> Vec<ProjectedGlyph> {
    if text.is_ascii() {
        return glyphs;
    }
    let clusters: Vec<(usize, usize, u8)> = display_clusters(text)
        .map(|(start, cluster, columns)| (start, start + cluster.len(), columns))
        .collect();
    let mut out: Vec<ProjectedGlyph> = Vec::with_capacity(glyphs.len());
    let mut head: Option<usize> = None;
    let mut continuation: Option<ProjectedGlyph> = None;
    let mut at = 0usize;
    for glyph in glyphs {
        while at + 1 < clusters.len() && clusters[at].1 <= glyph.source_col {
            at += 1;
        }
        let (start, _, columns) = clusters.get(at).copied().unwrap_or((0, 0, 1));
        let adjacent =
            head.is_some_and(|h| out[h].source_col + out[h].source_len == glyph.source_col);
        if glyph.source_col != start && adjacent {
            if let Some(h) = head {
                let mut tail = out[h].tail.take().map(String::from).unwrap_or_default();
                tail.push(glyph.ch);
                out[h].tail = Some(tail.into());
                out[h].source_len += glyph.source_len;
            }
            continue;
        }
        out.extend(continuation.take());
        let mut glyph = glyph;
        if glyph.source_col == start {
            glyph.columns = columns;
            if columns == 2 {
                let mut next = glyph.clone();
                next.ch = ' ';
                next.tail = None;
                next.source_len = 0;
                next.columns = 0;
                continuation = Some(next);
            }
        }
        out.push(glyph);
        head = Some(out.len() - 1);
    }
    out.extend(continuation);
    out
}

/// One glyph of a table row.
fn table_glyph(
    ch: char,
    source: (usize, usize),
    columns: u8,
    fg: Color,
    modifiers: Modifiers,
) -> ProjectedGlyph {
    ProjectedGlyph {
        ch,
        source_col: source.0,
        source_len: source.1,
        fg,
        bg: Color::Default,
        modifiers,
        tail: None,
        columns,
    }
}

/// The nearest character boundary of `text` at or before `at`.
fn boundary_at_or_before(text: &str, mut at: usize) -> usize {
    at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// Draws one row of a pipe table: cells padded to the column widths the whole
/// table needs, between box-drawing borders (F-009-STA-02).
///
/// Every glyph keeps the byte it stands for (INV-008, F-009-UBI-04). A border
/// stands for its pipe. A cell cluster stands for its own bytes. Padding stands
/// for no byte, but sits at the start or the end of the cell's trimmed text, so
/// a click anywhere in a cell lands inside that cell. A row whose text no longer
/// splits into the table's cell count is drawn as plain text; that cannot
/// happen for text from the scanned revision.
fn project_table_row(layout: &TableLayout, row: TableRow, text: &str) -> Vec<ProjectedGlyph> {
    let Some(split) = split_row(text).filter(|s| s.cells.len() == layout.widths.len()) else {
        return cluster_glyphs(text, project_plain(text, false, false, &[]));
    };
    let border_fg = Color::Indexed(TABLE_BORDER_FG);
    let plain = Modifiers::default();
    let bold = Modifiers {
        bold: true,
        ..Modifiers::default()
    };
    let cells = layout.widths.len();
    // The pipe a border stands for. A row without a leading or trailing pipe
    // draws that border over no byte.
    let border_source = |k: usize| -> (usize, usize) {
        let index = if split.leading_pipe {
            Some(k)
        } else {
            k.checked_sub(1)
        };
        match index.and_then(|i| split.pipes.get(i)) {
            Some(&pipe) => (pipe, 1),
            None if k == 0 => (split.cells[0].start, 0),
            None => (text.len(), 0),
        }
    };
    let mut out = Vec::new();

    if row == TableRow::Delimiter {
        for k in 0..=cells {
            let (left, middle, right) = ('├', '┼', '┤');
            let ch = if k == 0 {
                left
            } else if k == cells {
                right
            } else {
                middle
            };
            out.push(table_glyph(ch, border_source(k), 1, border_fg, plain));
            if k == cells {
                break;
            }
            let range = split.trimmed(text, k);
            for j in 0..layout.widths[k] + 2 {
                let at = boundary_at_or_before(text, range.start + j.min(range.len()));
                out.push(table_glyph('─', (at, 0), 1, border_fg, plain));
            }
        }
        return out;
    }

    let text_style = if row == TableRow::Header { bold } else { plain };
    for k in 0..=cells {
        out.push(table_glyph('│', border_source(k), 1, border_fg, plain));
        if k == cells {
            break;
        }
        let range = split.trimmed(text, k);
        let cell = &text[range.clone()];
        let run = cell_glyphs(cell);
        let drawn: usize = run.iter().map(|g| usize::from(g.columns)).sum();
        let spare = layout.widths[k].saturating_sub(drawn);
        let (before, after) = match layout.alignments.get(k).copied().unwrap_or_default() {
            TableAlignment::Right => (spare, 0),
            TableAlignment::Center => (spare / 2, spare - spare / 2),
            TableAlignment::Left | TableAlignment::None => (0, spare),
        };
        for _ in 0..=before {
            out.push(table_glyph(' ', (range.start, 0), 1, Color::Default, plain));
        }
        for mut glyph in run {
            glyph.source_col += range.start;
            if glyph.ch.is_control() {
                glyph.ch = ' ';
            }
            glyph.modifiers.bold |= text_style.bold;
            out.push(glyph);
        }
        for _ in 0..=after {
            out.push(table_glyph(' ', (range.end, 0), 1, Color::Default, plain));
        }
    }
    out
}

/// # The caret mapping, defined once
///
/// A rendered row and its source line are **different coordinate systems**.
/// `# Rendered Heading` is eighteen characters of source drawn as sixteen
/// columns of screen, because the `# ` marker is projected away (INV-008).
/// Two numbers therefore exist for one caret, and the three functions below
/// are the only place either is derived from the other.
///
/// They are here, next to [`MarkdownProjection::project_line`], for the same
/// reason PR 1 refused to borrow `editxr-projection::ProjectionMap`: a caret
/// resolved against glyphs the renderer did not draw is a caret in the wrong
/// place, and the cheapest way to guarantee it was drawn is to read the very
/// same glyph run.
///
/// The screen column a caret at `caret_col` of this line belongs in.
///
/// This is the other half of [`MarkdownProjection::project_line`] and reads
/// the same glyph run, so the caret cannot land somewhere the renderer did not
/// draw. A caret past the last glyph sits one column after it, which is where
/// a caret at end-of-line belongs.
#[must_use]
pub fn caret_screen_col(glyphs: &[ProjectedGlyph], caret_col: usize) -> usize {
    for (screen_col, glyph) in glyphs.iter().enumerate() {
        if glyph.source_col >= caret_col {
            return screen_col;
        }
    }
    glyphs.len()
}

/// The source column shown at screen column `screen_col`.
///
/// The inverse of [`caret_screen_col`] wherever a glyph was drawn. Past the
/// last glyph it returns the byte offset just past that glyph.
///
/// # Why `line_len` and not "one past the last glyph"
///
/// It used to return `last.source_col + 1`, which adds one BYTE to a byte
/// offset. Past a multi-byte character that lands **inside** it: on
/// `"# café"` a click beyond the end produced an offset in the middle of the
/// `é`, and every key typed afterwards was rejected silently because the
/// rope refused a non-boundary insert. Round 2 of the #150 review found it
/// on `é`, a combining sequence, CJK and an emoji. The end of a line is not
/// "one more than the last glyph"; it is the line's length.
#[must_use]
pub fn source_col_at(glyphs: &[ProjectedGlyph], screen_col: usize) -> usize {
    match glyphs.get(screen_col) {
        Some(glyph) => glyph.source_col,
        // Past the last glyph: its offset plus ITS OWN length in bytes.
        //
        // It used to be `source_col + 1`, which adds one byte to a byte
        // offset and therefore lands INSIDE a multi-byte character. On
        // "# café" a click beyond the end produced an offset in the middle of
        // the `é`, and every key typed afterwards was rejected silently
        // because the rope refuses a non-boundary insert. `len_utf8` is the
        // distance to the next boundary, which is what "past this glyph"
        // means for any character.
        None => glyphs
            .last()
            .map_or(0, |glyph| glyph.source_col + glyph.source_len),
    }
}

/// The byte offset of character number `char_index` in `line`.
///
/// For a RAW (revealed or raw-view) line, where the screen column is a
/// character index into the line itself and no projection stands between the
/// two. Past the end it is the line's byte length.
///
/// This exists because `source_col_for_screen` used to `return
/// screen_col.min(line_len)` for such lines -- a character index used as a
/// byte offset, which on `"# héllo"` put the caret one character early and
/// drew it at column 8 of a 7-character line.
#[must_use]
pub fn byte_of_char(line: &str, char_index: usize) -> usize {
    line.char_indices()
        .nth(char_index)
        .map_or(line.len(), |(byte, _)| byte)
}

/// The byte offset one character AFTER `byte_col` in `line`.
///
/// Total: a `byte_col` that is past the end, or that has somehow landed inside
/// a character, still yields a real character boundary. Clamping is not the
/// caret's repair strategy -- every writer moves between boundaries now -- but
/// a total function here means a caret that arrives wrong is corrected rather
/// than panicking a slice in the middle of someone's document.
#[must_use]
pub fn next_char_boundary(line: &str, byte_col: usize) -> usize {
    line.char_indices()
        .map(|(byte, ch)| byte + ch.len_utf8())
        .find(|&end| end > byte_col)
        .unwrap_or(line.len())
}

/// The byte offset one character BEFORE `byte_col` in `line`.
///
/// Total for the same reason as [`next_char_boundary`]; at or before the start
/// of the line it is 0.
#[must_use]
pub fn prev_char_boundary(line: &str, byte_col: usize) -> usize {
    line.char_indices()
        .map(|(byte, _)| byte)
        .take_while(|&byte| byte < byte_col)
        .last()
        .unwrap_or(0)
}

/// The byte offset of the grapheme boundary one cluster AFTER `byte_col` in
/// `line`, by the same cluster boundaries [`display_clusters`] draws with
/// (F-005-EVT-01): a base with its combining marks is one step, a wide
/// cluster one step, never an intermediate scalar position.
///
/// Total for the same reason as [`next_char_boundary`]; a `byte_col` that has
/// somehow landed inside a cluster steps past the whole cluster, and one at
/// or past the end of the line stays at the end.
#[must_use]
pub fn next_cluster_boundary(line: &str, byte_col: usize) -> usize {
    let mut boundaries =
        display_clusters(line).map(|(start, cluster, _)| (start, start + cluster.len()));
    let mut previous = 0usize;
    for (start, end) in boundaries.by_ref() {
        if byte_col < start {
            return previous;
        }
        previous = end;
        if byte_col < end {
            return end;
        }
    }
    previous
}

/// The byte offset of the grapheme boundary one cluster BEFORE `byte_col` in
/// `line`, the reverse of [`next_cluster_boundary`].
///
/// Total for the same reason as [`prev_char_boundary`]; a `byte_col` that has
/// somehow landed inside a cluster snaps back to that cluster's start, and
/// one at or before the start of the line is 0.
#[must_use]
pub fn prev_cluster_boundary(line: &str, byte_col: usize) -> usize {
    let mut previous = 0usize;
    for (start, _cluster, _) in display_clusters(line) {
        if byte_col <= start {
            return previous;
        }
        previous = start;
    }
    previous
}

/// The source column an edit at `caret_col` should actually land on.
///
/// **This is the function the editing half turns on.** When a caret sits at a
/// source column the projection hides, the reader is not looking at that
/// column -- they are looking at the first column that survived. Editing at
/// the stored number puts their keystroke somewhere they cannot see.
///
/// On `# Rendered Heading` with the marker hidden, a caret at source column 0
/// is *drawn* over the `R`. Typing there without this function inserts at
/// offset 0 -- before the `#` -- which lands two characters from where the
/// reader was looking and stops the line being a heading at all.
///
/// # Why it needs `line_len`
///
/// Because "the first surviving column at or after the caret" does not always
/// exist, and the two cases where it does not are both real:
///
/// * a **marker-only line**. `"# "` projects to no glyphs whatever, so there
///   is nothing at or after the caret; without the line's length the caret
///   stays at 0 and a keystroke lands before the `#`, giving `"x# "`.
/// * a caret inside a **trailing** hidden run, such as the closing `**` of
///   `has **bold**`. Nothing is drawn at or after it either.
///
/// In both the answer is the end of the line, which is a column the reader
/// can see the caret at and one that is always a character boundary. Round 2
/// of the #150 review found both; the version without `line_len` returned the
/// caret unchanged and therefore returned a hidden column.
///
/// It remains a **no-op wherever nothing is hidden**: if a glyph already sits
/// at `caret_col`, that column comes back unchanged, which is what makes it
/// safe to apply on every edit path.
#[must_use]
pub fn normalise_source_col(glyphs: &[ProjectedGlyph], caret_col: usize, line_len: usize) -> usize {
    for glyph in glyphs {
        if glyph.source_col >= caret_col {
            return glyph.source_col;
        }
    }
    line_len
}

#[cfg(test)]
thread_local! {
    static PROJECTION_WORK_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PROJECTION_WORK_LIMIT: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    static QUADRATIC_URL_RECOUNT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
#[inline]
pub(crate) fn record_projection_work(steps: usize) {
    PROJECTION_WORK_COUNT.with(|cell| {
        let next = cell.get().saturating_add(steps);
        cell.set(next);
        PROJECTION_WORK_LIMIT.with(|limit| {
            assert!(
                next <= limit.get(),
                "projection work {next} exceeded linear work ceiling {}",
                limit.get()
            );
        });
    });
}

#[cfg(test)]
pub(crate) fn with_projection_work_limit<R>(limit: usize, run: impl FnOnce() -> R) -> R {
    struct Reset(usize);
    impl Drop for Reset {
        fn drop(&mut self) {
            PROJECTION_WORK_LIMIT.with(|limit| limit.set(self.0));
        }
    }
    let old = PROJECTION_WORK_LIMIT.with(|cell| cell.replace(limit));
    let _reset = Reset(old);
    run()
}

#[cfg(test)]
pub(crate) fn reset_projection_work_count() {
    PROJECTION_WORK_COUNT.with(|cell| cell.set(0));
}

#[cfg(test)]
pub(crate) fn projection_work_count() -> usize {
    PROJECTION_WORK_COUNT.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(crate) fn quadratic_url_recount_enabled() -> bool {
    QUADRATIC_URL_RECOUNT.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(crate) fn with_quadratic_url_recount<R>(f: impl FnOnce() -> R) -> R {
    struct ResetGuard(bool);
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            QUADRATIC_URL_RECOUNT.with(|cell| cell.set(self.0));
        }
    }
    let prev = QUADRATIC_URL_RECOUNT.with(|cell| {
        let old = cell.get();
        cell.set(true);
        old
    });
    let _guard = ResetGuard(prev);
    f()
}

#[cfg(test)]
#[path = "markdown_projection_tests.rs"]
mod tests;

#[cfg(test)]
mod p3fix_536_83a859_tests {
    use super::{LineKind, MarkdownProjection, QUOTE_BAR};

    fn rendered_text(source: &str, line_idx: usize) -> String {
        let projection = MarkdownProjection::scan(source);
        let line = source.lines().nth(line_idx).unwrap_or_default();
        projection
            .project_line(line_idx, line, None)
            .into_iter()
            .map(|glyph| glyph.ch)
            .collect()
    }

    // mutant: removing empty-list-item or setext-underline checks in quote_inner_paragraph_depth classifies following plain text as LazyBlockQuote with a synthetic quote bar
    // traceability: untraced - #536 P3 [af79de9c31db] empty list markers and setext underlines in quotes; spec/traceability/features.yaml is protected
    #[test]
    fn nonparagraph_quote_content_does_not_lend_a_quote_bar_to_following_plain_text() {
        for source in [
            "> -\nfoo",
            "> - \nfoo",
            "> *\nfoo",
            "> +\nfoo",
            "> 1.\nfoo",
            "> 1)\nfoo",
            "> 123456789.\nfoo",
            ">    -\nfoo",
            "> # h\n> -\nfoo",
            "> a\n> > -\nfoo",
            "> a\n> ===\nfoo",
            "> a\n> ---\nfoo",
            "> a\n> -\nfoo",
            "> a\n> --\nfoo",
            "> a\n>    ===\nfoo",
            "> > a\n> > ===\nfoo",
        ] {
            let projection = MarkdownProjection::scan(source);
            let lines: Vec<&str> = source.lines().collect();
            let last = lines.len() - 1;
            assert_eq!(
                projection.kind(last),
                LineKind::Plain,
                "expected trailing foo in {source:?} to classify as Plain"
            );
            let glyphs = projection.project_line(last, lines[last], None);
            let drawn: String = glyphs.iter().map(|g| g.ch).collect();
            assert_eq!(drawn, "foo", "no synthetic quote bar for {source:?}");
            assert!(!glyphs.iter().any(|g| g.ch == QUOTE_BAR));
            for (idx, raw_line) in lines.iter().enumerate() {
                let raw_text: String = projection
                    .project_raw_line(idx, raw_line)
                    .into_iter()
                    .map(|g| g.ch)
                    .collect();
                assert_eq!(raw_text, *raw_line, "raw source preserved for {source:?}");
                let revealed_text: String = projection
                    .project_line(idx, raw_line, Some(0))
                    .into_iter()
                    .map(|g| g.ch)
                    .collect();
                assert_eq!(
                    revealed_text, *raw_line,
                    "revealed source preserved for {source:?}"
                );
            }
        }

        // Boundary controls: 4-column indent, 10-digit marker, non-empty list item,
        // non-interrupting empty marker after open paragraph, and shallower/unpaired `===`.
        assert_eq!(rendered_text("> a\n>     -\nfoo", 2), "\u{2502}foo");
        assert_eq!(rendered_text("> a\n>     ===\nfoo", 2), "\u{2502}foo");
        assert_eq!(rendered_text("> 1234567890.\nfoo", 1), "\u{2502}foo");
        assert_eq!(rendered_text("> - item\nfoo", 1), "\u{2502}foo");
        assert_eq!(rendered_text("> 1. item\nfoo", 1), "\u{2502}foo");
        assert_eq!(rendered_text("> a\n> *\nfoo", 2), "\u{2502}foo");
        assert_eq!(rendered_text("> a\n> 1.\nfoo", 2), "\u{2502}foo");
        assert_eq!(rendered_text("> ===\nfoo", 1), "\u{2502}foo");
        assert_eq!(rendered_text("> > a\n> ===\nfoo", 2), "\u{2502}\u{2502}foo");
    }
}

/// Progress from one explicitly bounded incremental producer turn.
#[derive(Debug, Clone, Copy)]
pub struct MarkdownProducerProgress {
    /// Immutable source lease represented by this producer.
    pub identity: FragmentIdentity,
    /// Next absolute source line to process.
    pub next_source_line: usize,
    /// Next source byte; a following turn must start its declared window here.
    pub next_byte: usize,
    /// True only after contiguous source coverage reaches actual EOF.
    pub complete: bool,
    /// This turn's deterministic reads, visits and conservative capacity bound.
    pub work: editxr_projection::fragment::FragmentWork,
}

/// Incremental producer for the bounded checkpoint store.
///
/// Start at document origin, schedule `advance` on successive explicit windows,
/// then `publish` when the requested context is established. Each turn reads
/// only complete lines inside its declared window and processes at most 128
/// rows. Reference completeness requires contiguous coverage through EOF;
/// a local window never proves absence of off-window definitions.
///
/// The scanner retains only its finite carry state, two lookbehind kinds and
/// the current bounded table/header hints. It does not retain source text or a
/// classification/checkpoint vector proportional to document length. A required
/// context too large for the fragment seam refuses instead of guessing a state.
/// The caller supplies the matching immutable lease on every turn. A revision
/// change requires a new producer; stale calls do not advance this one.
#[derive(Debug)]
pub struct MarkdownCheckpointProducer {
    identity: FragmentIdentity,
    limits: MarkdownProviderLimits,
    target: Range<usize>,
    next_line: usize,
    next_byte: usize,
    anchor_line: usize,
    anchor_byte: usize,
    anchor_state: MarkdownCheckpointStart,
    target_anchor: Option<(usize, usize, MarkdownCheckpointStart)>,
    checkpoint: Option<MarkdownCheckpoint>,
    scan: MarkdownScan,
    complete: bool,
    failed: Option<FragmentError>,
    last_work: editxr_projection::fragment::FragmentWork,
}

impl MarkdownCheckpointProducer {
    /// Creates a producer at a proven document origin, not an invented newline.
    ///
    /// # Errors
    /// Refuses reversed/empty target rows or capacities above the shared bounds.
    pub fn new(
        identity: FragmentIdentity,
        target: Range<usize>,
        limits: MarkdownProviderLimits,
    ) -> Result<Self, FragmentError> {
        let _ = MarkdownCheckpointProvider::new(identity, limits)?;
        if target.start >= target.end {
            return Err(FragmentError::InvalidWindow);
        }
        if limits.retained_bytes < std::mem::size_of::<Self>() {
            return Err(FragmentError::OutputLimit);
        }
        Ok(Self {
            identity,
            limits,
            target,
            next_line: 0,
            next_byte: 0,
            anchor_line: 0,
            anchor_byte: 0,
            anchor_state: MarkdownCheckpointStart::DocumentStart,
            target_anchor: None,
            checkpoint: None,
            scan: MarkdownScan::default(),
            complete: false,
            failed: None,
            last_work: editxr_projection::fragment::FragmentWork::default(),
        })
    }

    /// Returns the cursor for the caller's next independently scheduled turn.
    #[must_use]
    pub fn progress(&self) -> MarkdownProducerProgress {
        MarkdownProducerProgress {
            identity: self.identity,
            next_source_line: self.next_line,
            next_byte: self.next_byte,
            complete: self.complete,
            work: self.last_work,
        }
    }

    /// Parses only the caller-declared next window, never an implicit prefix.
    ///
    /// A caller may schedule further turns using `progress`; this call never
    /// retries or loops to EOF beyond its row/byte limits. Capacity failures
    /// fuse the producer so it cannot later publish a partial reference index.
    ///
    /// # Errors
    /// Refuses stale leases, discontinuous windows, oversized complete lines,
    /// unsupported capacities and reference catalogues above 48 definitions.
    pub fn advance<S: FragmentSource + ?Sized>(
        &mut self,
        source: &S,
        identity: FragmentIdentity,
        window: Range<usize>,
        max_rows: usize,
    ) -> Result<MarkdownProducerProgress, FragmentError> {
        if identity != self.identity {
            return Err(FragmentError::StaleContext);
        }
        if let Some(error) = self.failed {
            return Err(error);
        }
        if self.complete {
            return Ok(self.progress());
        }
        if window.start != self.next_byte
            || window.end < window.start
            || window.end > source.len_bytes()
            || self.target.end > source.len_lines()
            || !(1..=128).contains(&max_rows)
        {
            return Err(FragmentError::InvalidWindow);
        }
        if window.len() > self.limits.input_bytes {
            return Err(FragmentError::InputLimit);
        }
        let result = self.advance_window(source, window, max_rows);
        if let Err(error) = result {
            self.failed = Some(error);
        }
        result
    }

    fn advance_window<S: FragmentSource + ?Sized>(
        &mut self,
        source: &S,
        window: Range<usize>,
        max_rows: usize,
    ) -> Result<MarkdownProducerProgress, FragmentError> {
        let mut work = editxr_projection::fragment::FragmentWork::default();
        while self.next_line < source.len_lines() && work.visited_rows < max_rows {
            let end = if self.next_line + 1 == source.len_lines() {
                source.len_bytes()
            } else {
                source.byte_of_row(self.next_line + 1)
            };
            if end > window.end {
                break;
            }
            let bytes = end
                .checked_sub(self.next_byte)
                .ok_or(FragmentError::InvalidWindow)?;
            if work
                .input_bytes
                .saturating_add(bytes)
                .saturating_mul(2)
                .max(8)
                > self.limits.input_bytes
                && bytes != 0
            {
                return Err(FragmentError::InputLimit);
            }
            let raw = source.copy_window(self.next_byte..end)?;
            if raw.len() != bytes || raw.capacity() > self.limits.input_bytes {
                return Err(FragmentError::InputLimit);
            }
            let peak = self.admit_line(&raw)?;
            self.check_reference_overflow(raw.trim_end_matches(['\r', '\n']))?;
            if self.next_line == self.target.start {
                self.target_anchor = Some((self.anchor_line, self.anchor_byte, self.anchor_state));
            }
            self.scan.push_line(&raw);
            self.next_line += 1;
            self.next_byte = end;
            work.input_bytes += bytes;
            work.reads += 1;
            work.visited_rows += 1;
            work.peak_capacity_bound = work.peak_capacity_bound.max(peak);
            if let Some(state) = self.supported_boundary() {
                self.finish_target_context(source.len_lines());
                self.anchor_line = self.next_line;
                self.anchor_byte = self.next_byte;
                self.anchor_state = state;
                let refs = std::mem::take(&mut self.scan.refs);
                self.scan = MarkdownScan {
                    first_line_done: true,
                    refs,
                    ..Default::default()
                };
                if let MarkdownCheckpointStart::FencedCode { marker, length } = state {
                    self.scan.fence = Some((marker, length));
                }
            } else {
                self.compact_scan();
            }
        }
        self.complete = self.next_line == source.len_lines();
        if self.complete {
            self.finish_target_context(source.len_lines());
        }
        if work.visited_rows == 0 && !self.complete {
            return Err(FragmentError::InputLimit);
        }
        work.retained_bytes = self.retained_charge();
        self.last_work = work;
        Ok(self.progress())
    }

    fn finish_target_context(&mut self, total_lines: usize) {
        if self.checkpoint.is_some() || self.next_line < self.target.end {
            return;
        }
        let Some((line, byte, start)) = self.target_anchor else {
            return;
        };
        self.checkpoint = Some(MarkdownCheckpoint {
            source: FragmentContext {
                identity: self.identity,
                source: byte..self.next_byte,
                first_source_line: line,
            },
            end_source_line: self.next_line.min(total_lines),
            start,
        });
    }

    fn supported_boundary(&self) -> Option<MarkdownCheckpointStart> {
        let scan = &self.scan;
        if scan.front_matter_open.is_some()
            || scan.open.is_some()
            || scan.header_line.is_some()
            || scan.html_end.is_some()
            || scan.in_list
            || scan.container_para
            || scan.quote_para.is_some()
            || scan.quote_fence.is_some()
        {
            return None;
        }
        if let Some((marker, length)) = scan.fence {
            return Some(MarkdownCheckpointStart::FencedCode { marker, length });
        }
        (!scan.prev_para_like && !scan.pending_break)
            .then_some(MarkdownCheckpointStart::BlockBoundary)
    }

    fn compact_scan(&mut self) {
        let discard = self.scan.kinds.len().saturating_sub(2);
        self.scan.kinds.drain(..discard);
        self.scan.header_line = self
            .scan
            .header_line
            .map(|line| line.saturating_sub(discard));
        self.scan.front_matter_open = self.scan.front_matter_open.map(|_| 0);
        if let Some(open) = self.scan.open.as_mut() {
            open.first_line = open.first_line.saturating_sub(discard);
            // Completed table layouts are released on every turn below, so
            // only this currently open layout is needed by the carry state.
            if open.id != 0 {
                let table = self.scan.tables.swap_remove(open.id);
                self.scan.tables.clear();
                self.scan.tables.push(table);
                open.id = 0;
            }
            for kind in &mut self.scan.kinds {
                if let LineKind::Table { id, .. } = kind {
                    *id = 0;
                }
            }
        } else {
            self.scan.tables.clear();
        }
        if self.scan.header_line.is_none() {
            self.scan.header_text = String::new();
        }
    }

    fn retained_charge(&self) -> usize {
        std::mem::size_of::<Self>()
            + allocation_bytes(self.scan.kinds.capacity(), std::mem::size_of::<LineKind>())
            + allocation_bytes(
                self.scan.tables.capacity(),
                std::mem::size_of::<TableLayout>(),
            )
            + self
                .scan
                .tables
                .iter()
                .map(|table| {
                    allocation_bytes(table.widths.capacity(), std::mem::size_of::<usize>())
                        + allocation_bytes(
                            table.alignments.capacity(),
                            std::mem::size_of::<TableAlignment>(),
                        )
                })
                .sum::<usize>()
            + allocation_bytes(self.scan.header_text.capacity(), 1)
            + allocation_bytes(self.scan.refs.capacity(), 8)
    }

    fn admit_line(&self, raw: &str) -> Result<usize, FragmentError> {
        let pipes = MarkdownProjection::pipe_bytes(raw)
            .saturating_add(MarkdownProjection::pipe_bytes(&self.scan.header_text));
        let bound = self
            .retained_charge()
            .saturating_add(allocation_bytes(raw.len().saturating_mul(2), 1))
            .saturating_add(raw.len().saturating_mul(16))
            .saturating_add(pipes.saturating_mul(256))
            .saturating_add(4096);
        if bound > self.limits.retained_bytes || bound > editxr_projection::fragment::MAX_WORK_BYTES
        {
            Err(FragmentError::OutputLimit)
        } else {
            Ok(bound)
        }
    }

    fn check_reference_overflow(&self, line: &str) -> Result<(), FragmentError> {
        let scan = &self.scan;
        let eligible = !scan.prev_para_like
            && scan.front_matter_open.is_none()
            && scan.fence.is_none()
            && scan.html_end.is_none()
            && !(scan.in_list && line.starts_with(' '));
        if eligible && scan.refs.len() >= inline_extras::MAX_DEFINITIONS {
            if let Some(hash) = inline_extras::definition_label_hash(line) {
                if !scan.refs.contains(&hash) {
                    return Err(FragmentError::InputLimit);
                }
            }
        }
        Ok(())
    }

    /// Publishes only established target context and the honest index status.
    /// A non-reference consumer can use an early checkpoint; reference users
    /// must wait for complete EOF coverage. No parser/index guess is required.
    ///
    /// # Errors
    /// Refuses incomplete target context, failed producers or oversized context.
    pub fn publish(&self, store: &mut MarkdownCheckpointProvider) -> Result<(), FragmentError> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        let checkpoint = self
            .checkpoint
            .as_ref()
            .ok_or(FragmentError::ContextRequired)?;
        if checkpoint
            .source
            .source
            .len()
            .saturating_mul(2)
            .saturating_add(allocation_bytes(self.scan.refs.capacity(), 8))
            > self.limits.input_bytes
        {
            return Err(FragmentError::InputLimit);
        }
        store.replace_evidence(
            std::slice::from_ref(checkpoint),
            Some(MarkdownReferenceUpdate {
                identity: self.identity,
                hashes: &self.scan.refs,
                complete: self.complete,
            }),
        )?;
        Ok(())
    }
}
