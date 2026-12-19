//! Markdown compiled into incremental, source-linked graph records (KG-02, #1420).
//!
//! This is pure and does no I/O. The app layer feeds it authorized file
//! revisions from the shared workspace inventory (DOCS-05,
//! `editxr-fs::workspace_index`). It reuses the existing Markdown boundaries:
//! [`MarkdownProjection`] decides line kinds (fences, indented code, HTML blocks,
//! headings), [`parse_front_matter`] finds metadata, and
//! [`parse_links_in_line`] with [`validate_link_target`] finds and vets links.
//!
//! - **R1.** [`compile`] emits bounded [`SourceRecord`]s. Each carries the
//!   revision, scope and a byte [`Span`] into the canonical text (BOM-free,
//!   line terminators kept, so spans match `editxr-document`). Code examples
//!   (fenced, indented, inline code spans, raw HTML) never produce links or
//!   declarations.
//! - **R2.** [`GraphStore::submit`] replaces a document's records atomically and
//!   returns the retracted and asserted ids. A revision at or below the stored
//!   one, or at or below a removal, is ignored.
//! - **R3.** Invalid UTF-8 and oversized input fail in isolation, with the
//!   reason in [`Coverage`]. Malformed metadata degrades to partial coverage.
//!   The input is borrowed immutably and never rewritten. Nothing is ever
//!   executed: directives such as `<!-- include -->`, shortcodes or
//!   `<script>` are inert text, and dangerous link schemes are reported and
//!   dropped.

use std::collections::{BTreeMap, BTreeSet};

use crate::front_matter::{parse_front_matter, FrontMatterError, FrontMatterFormat};
use crate::link_editing::{
    parse_links_in_line, validate_link_target, LinkKind, LinkValidationError,
};
use crate::markdown_projection::{LineKind, MarkdownProjection};

const BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// Per-document bounds (INV-011).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KgLimits {
    /// Largest accepted input, in bytes (BOM included).
    pub max_bytes: usize,
    /// Most records emitted for one document.
    pub max_records: usize,
    /// Longest accepted front matter value, in bytes.
    pub max_value_bytes: usize,
}

impl Default for KgLimits {
    fn default() -> Self {
        Self {
            max_bytes: 4 << 20,
            max_records: 100_000,
            max_value_bytes: 1024,
        }
    }
}

/// One authorized file revision.
#[derive(Debug, Clone, Copy)]
pub struct SourceRevision<'a> {
    /// Workspace-relative `/`-separated path (a DOCS-05 `RelPath`).
    pub path: &'a str,
    /// Monotonic revision of this path.
    pub revision: u64,
    /// The access scope the revision was read under (a KG-08 root).
    pub scope: &'a str,
    /// The file's bytes exactly as stored.
    pub bytes: &'a [u8],
}

/// Something the compiler could not fully process.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum CoverageIssue {
    /// The input is not UTF-8; `offset` is in the original bytes.
    InvalidUtf8 {
        /// First invalid byte.
        offset: usize,
    },
    /// The input exceeds [`KgLimits::max_bytes`].
    TooLarge {
        /// Input length.
        len: usize,
        /// The limit.
        max: usize,
    },
    /// Records stopped at [`KgLimits::max_records`].
    RecordBudget {
        /// The limit.
        max: usize,
    },
    /// Front matter opens but never closes; the whole text is treated as body.
    UnclosedFrontMatter,
    /// A front matter line is neither a property, a comment nor a nested line.
    MalformedFrontMatterLine {
        /// Zero-based line in the canonical text.
        line: usize,
    },
    /// A front matter value exceeds [`KgLimits::max_value_bytes`].
    ValueTooLong {
        /// Zero-based line in the canonical text.
        line: usize,
    },
    /// A link with a dangerous scheme (`javascript:`, `data:`, `vbscript:`).
    DisallowedLink {
        /// Canonical byte offset of the link's `[`.
        start: usize,
    },
}

/// How much of a document was compiled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Coverage {
    /// Everything.
    Complete,
    /// Records were emitted, but these parts were skipped.
    Partial(Vec<CoverageIssue>),
    /// No records were emitted.
    Failed(CoverageIssue),
}

/// A half-open byte range in the canonical (BOM-free) text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Span {
    /// First byte.
    pub start: usize,
    /// One past the last byte.
    pub end: usize,
}

/// Where a link points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkTarget {
    /// A workspace file. `path` is resolved against the source's directory,
    /// or `None` when it is absolute, escapes the workspace, or is not a path.
    Local {
        /// Resolved workspace-relative path.
        path: Option<String>,
        /// The `#fragment`, if any.
        fragment: Option<String>,
    },
    /// An `http(s)` URL.
    Web(String),
    /// A `mailto:` address.
    Mailto(String),
    /// An in-document anchor, without the `#`.
    Anchor(String),
}

/// What a record asserts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordKind {
    /// The document itself.
    Document,
    /// An ATX or setext heading with its GitHub-style unique anchor.
    Heading {
        /// 1 to 6.
        level: u8,
        /// Text without markers.
        title: String,
        /// Unique slug within the document.
        anchor: String,
    },
    /// An inline link outside any code example.
    Link {
        /// Link text as written.
        text: String,
        /// Where it points.
        target: LinkTarget,
    },
    /// The front matter block.
    FrontMatter {
        /// YAML or TOML.
        format: FrontMatterFormat,
    },
    /// A top-level front matter property, value kept as literal text.
    Property {
        /// Key.
        key: String,
        /// Literal value with matching quotes removed.
        value: String,
    },
    /// A typed-record declaration from the front matter `type` key.
    TypeDecl {
        /// The declared type.
        type_name: String,
    },
}

/// One source-linked assertion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRecord {
    /// Stable id: `<path>#doc`, `#h:<anchor>`, `#l:<n>`, `#fm`, `#p:<key>`, `#type`.
    pub id: String,
    /// Source path.
    pub path: String,
    /// Source revision.
    pub revision: u64,
    /// Access scope.
    pub scope: String,
    /// Canonical byte range.
    pub span: Span,
    /// The assertion.
    pub kind: RecordKind,
}

/// The records of one revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledDocument {
    /// Source path.
    pub path: String,
    /// Source revision.
    pub revision: u64,
    /// Access scope.
    pub scope: String,
    /// Whether the input started with a UTF-8 BOM (spans exclude it).
    pub bom: bool,
    /// Length of the original input, BOM included.
    pub original_len: usize,
    /// Records in source order, the document record first.
    pub records: Vec<SourceRecord>,
    /// What was skipped.
    pub coverage: Coverage,
}

impl CompiledDocument {
    /// The heading records, for outline and search views that share this parse.
    pub fn headings(&self) -> Vec<&SourceRecord> {
        self.records
            .iter()
            .filter(|r| matches!(r.kind, RecordKind::Heading { .. }))
            .collect()
    }
}

struct Emitter<'a> {
    src: &'a SourceRevision<'a>,
    max: usize,
    records: Vec<SourceRecord>,
    full: bool,
}

impl Emitter<'_> {
    fn push(&mut self, id: &str, span: Span, kind: RecordKind) -> bool {
        if self.records.len() >= self.max {
            self.full = true;
            return false;
        }
        self.records.push(SourceRecord {
            id: format!("{}#{id}", self.src.path),
            path: self.src.path.to_owned(),
            revision: self.src.revision,
            scope: self.src.scope.to_owned(),
            span,
            kind,
        });
        true
    }
}

/// Lines of `text[from..]` as `(offset, line without terminator or trailing CR)`.
fn lines_from(text: &str, from: usize) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut at = from;
    for raw in text[from..].split('\n') {
        out.push((at, raw.strip_suffix('\r').unwrap_or(raw)));
        at += raw.len() + 1;
    }
    out
}

fn line_number(text: &str, offset: usize) -> usize {
    text[..offset].bytes().filter(|&b| b == b'\n').count()
}

fn unquote(v: &str) -> &str {
    for q in ['"', '\''] {
        if v.len() >= 2 && v.starts_with(q) && v.ends_with(q) {
            return &v[1..v.len() - 1];
        }
    }
    v
}

fn atx_title(line: &str) -> String {
    let rest = line.trim_start_matches(' ');
    let content = rest.trim_start_matches('#');
    let content = content.strip_prefix(' ').unwrap_or(content);
    let trimmed = content.trim_end_matches([' ', '\t']);
    let before_run = trimmed.trim_end_matches('#');
    let title = if before_run.len() < trimmed.len()
        && (before_run.is_empty() || before_run.ends_with([' ', '\t']))
    {
        before_run
    } else {
        trimmed
    };
    title.trim().to_owned()
}

fn slug(title: &str) -> String {
    let mut s = String::new();
    for c in title.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() || c == '_' || c == '-' {
            s.push(c);
        } else if c.is_whitespace() {
            s.push('-');
        }
    }
    let s = s.trim_matches('-').to_owned();
    if s.is_empty() {
        "section".to_owned()
    } else {
        s
    }
}

/// `line` with every inline code span (matched backtick runs) blanked out,
/// byte for byte, so link offsets stay valid.
fn mask_inline_code(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = bytes.to_vec();
    let mut pos = 0;
    while pos < bytes.len() {
        if bytes[pos] != b'`' {
            pos += 1;
            continue;
        }
        let run = bytes[pos..].iter().take_while(|&&c| c == b'`').count();
        let mut cursor = pos + run;
        let mut close = None;
        while cursor < bytes.len() {
            if bytes[cursor] == b'`' {
                let other = bytes[cursor..].iter().take_while(|&&c| c == b'`').count();
                if other == run {
                    close = Some(cursor);
                    break;
                }
                cursor += other;
            } else {
                cursor += 1;
            }
        }
        match close {
            Some(end) => {
                out[pos..end + run].fill(b' ');
                pos = end + run;
            }
            None => pos += run,
        }
    }
    // Only whole code spans (delimited by ASCII backticks) were blanked.
    String::from_utf8(out).unwrap_or_else(|_| " ".repeat(line.len()))
}

fn resolve_local(source: &str, target: &str) -> LinkTarget {
    let (path_part, fragment) = match target.split_once('#') {
        Some((p, f)) => (p, (!f.is_empty()).then(|| f.to_owned())),
        None => (target, None),
    };
    let path_part = path_part.split_once('?').map_or(path_part, |(p, _)| p);
    if path_part.is_empty() {
        return LinkTarget::Local {
            path: Some(source.to_owned()),
            fragment,
        };
    }
    if path_part.starts_with('/') || path_part.contains(['\\', ':', '\0']) {
        return LinkTarget::Local {
            path: None,
            fragment,
        };
    }
    let mut stack: Vec<&str> = source.split('/').collect();
    stack.pop(); // the source file name
    for c in path_part.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                if stack.pop().is_none() {
                    return LinkTarget::Local {
                        path: None,
                        fragment,
                    };
                }
            }
            c => stack.push(c),
        }
    }
    let path = (!stack.is_empty()).then(|| stack.join("/"));
    LinkTarget::Local { path, fragment }
}

fn compile_front_matter(
    text: &str,
    fm: &crate::front_matter::FrontMatterBlock,
    limits: &KgLimits,
    em: &mut Emitter<'_>,
    issues: &mut Vec<CoverageIssue>,
) {
    let sep = match fm.format {
        FrontMatterFormat::Yaml => ':',
        FrontMatterFormat::Toml => '=',
    };
    let mut seen = BTreeSet::new();
    let first_line = line_number(text, fm.content_span.start);
    let body = &text[fm.content_span.clone()];
    for (k, (off, line)) in lines_from(body, 0).into_iter().enumerate() {
        let lineno = first_line + k;
        let start = fm.content_span.start + off;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || line.starts_with([' ', '\t']) {
            continue;
        }
        let Some((key, value)) = line.split_once(sep) else {
            issues.push(CoverageIssue::MalformedFrontMatterLine { line: lineno });
            continue;
        };
        let key = key.trim();
        if key.is_empty() || key.contains(char::is_whitespace) || !seen.insert(key.to_owned()) {
            issues.push(CoverageIssue::MalformedFrontMatterLine { line: lineno });
            continue;
        }
        let value = unquote(value.trim());
        if value.len() > limits.max_value_bytes {
            issues.push(CoverageIssue::ValueTooLong { line: lineno });
            continue;
        }
        let span = Span {
            start,
            end: start + line.len(),
        };
        let prop = RecordKind::Property {
            key: key.to_owned(),
            value: value.to_owned(),
        };
        if !em.push(&format!("p:{key}"), span, prop) {
            return;
        }
        if key == "type"
            && !value.is_empty()
            && !em.push(
                "type",
                span,
                RecordKind::TypeDecl {
                    type_name: value.to_owned(),
                },
            )
        {
            return;
        }
    }
}

fn link_target(source: &str, target: &str) -> Result<Option<LinkTarget>, ()> {
    match validate_link_target(target) {
        Ok(LinkKind::Web(s)) => Ok(Some(LinkTarget::Web(s))),
        Ok(LinkKind::Mailto(s)) => Ok(Some(LinkTarget::Mailto(s))),
        Ok(LinkKind::Anchor(s)) => Ok(Some(LinkTarget::Anchor(
            s.trim_start_matches('#').to_owned(),
        ))),
        Ok(LinkKind::LocalPath(s)) => Ok(Some(resolve_local(source, &s))),
        Err(LinkValidationError::DisallowedScheme(_)) => Err(()),
        Err(_) => Ok(None),
    }
}

/// Headings and links of the body, skipping every code-like line.
fn compile_body(
    path: &str,
    text: &str,
    body_start: usize,
    em: &mut Emitter<'_>,
    issues: &mut Vec<CoverageIssue>,
) {
    let lines = lines_from(text, body_start);
    let projection = MarkdownProjection::scan_lines(lines.iter().map(|(_, l)| *l));
    let mut anchors: BTreeSet<String> = BTreeSet::new();
    let mut link_no = 0usize;
    'lines: for (i, (off, line)) in lines.iter().enumerate() {
        if em.full {
            break;
        }
        let span = Span {
            start: *off,
            end: off + line.len(),
        };
        let kind = projection.kind(i);
        if let Some(level) = kind.heading_level() {
            let title = if matches!(kind, LineKind::Heading(_)) {
                atx_title(line)
            } else {
                line.trim().to_owned()
            };
            let base = slug(&title);
            let mut anchor = base.clone();
            let mut n = 0;
            while anchors.contains(&anchor) {
                n += 1;
                anchor = format!("{base}-{n}");
            }
            anchors.insert(anchor.clone());
            em.push(
                &format!("h:{anchor}"),
                span,
                RecordKind::Heading {
                    level,
                    title,
                    anchor,
                },
            );
            continue;
        }
        let code_like = matches!(
            kind,
            LineKind::FenceDelimiter
                | LineKind::CodeBody
                | LineKind::IndentedCode
                | LineKind::HtmlBlock
                | LineKind::LinkDefinition
                | LineKind::SetextUnderline(_)
                | LineKind::ThematicBreak
        );
        if code_like {
            continue;
        }
        let masked = mask_inline_code(line);
        for l in parse_links_in_line(&masked) {
            if l.span.start > 0 && line.as_bytes()[l.span.start - 1] == b'!' {
                continue; // an image, not a link
            }
            let text_start = l.span.start + 1;
            let text_end = text_start + l.text.len();
            let shown = &line[text_start..text_end];
            let target = &line[text_end + 2..l.span.end - 1];
            match link_target(path, target) {
                Err(()) => issues.push(CoverageIssue::DisallowedLink {
                    start: off + l.span.start,
                }),
                Ok(None) => {}
                Ok(Some(t)) => {
                    let link_span = Span {
                        start: off + l.span.start,
                        end: off + l.span.end,
                    };
                    if !em.push(
                        &format!("l:{link_no}"),
                        link_span,
                        RecordKind::Link {
                            text: shown.to_owned(),
                            target: t,
                        },
                    ) {
                        break 'lines;
                    }
                    link_no += 1;
                }
            }
        }
    }
}

/// Compiles one revision. Pure: the same input always gives the same output.
pub fn compile(src: &SourceRevision<'_>, limits: &KgLimits) -> CompiledDocument {
    let bom = src.bytes.starts_with(&BOM);
    let mut doc = CompiledDocument {
        path: src.path.to_owned(),
        revision: src.revision,
        scope: src.scope.to_owned(),
        bom,
        original_len: src.bytes.len(),
        records: Vec::new(),
        coverage: Coverage::Complete,
    };
    if src.bytes.len() > limits.max_bytes {
        doc.coverage = Coverage::Failed(CoverageIssue::TooLarge {
            len: src.bytes.len(),
            max: limits.max_bytes,
        });
        return doc;
    }
    let skip = if bom { BOM.len() } else { 0 };
    let text = match std::str::from_utf8(&src.bytes[skip..]) {
        Ok(t) => t,
        Err(e) => {
            doc.coverage = Coverage::Failed(CoverageIssue::InvalidUtf8 {
                offset: skip + e.valid_up_to(),
            });
            return doc;
        }
    };
    let mut em = Emitter {
        src,
        max: limits.max_records,
        records: Vec::new(),
        full: false,
    };
    let mut issues = Vec::new();
    em.push(
        "doc",
        Span {
            start: 0,
            end: text.len(),
        },
        RecordKind::Document,
    );

    let body_start = match parse_front_matter(text) {
        Ok(Some(fm)) => {
            let span = Span {
                start: fm.full_span.start,
                end: fm.full_span.end,
            };
            if em.push("fm", span, RecordKind::FrontMatter { format: fm.format }) {
                compile_front_matter(text, &fm, limits, &mut em, &mut issues);
            }
            fm.full_span.end
        }
        Ok(None) => 0,
        Err(
            FrontMatterError::UnclosedFrontMatter
            | FrontMatterError::InvalidSyntax(_)
            | FrontMatterError::KeyNotFound(_),
        ) => {
            issues.push(CoverageIssue::UnclosedFrontMatter);
            0
        }
    };

    compile_body(src.path, text, body_start, &mut em, &mut issues);
    if em.full {
        issues.push(CoverageIssue::RecordBudget {
            max: limits.max_records,
        });
    }
    doc.records = em.records;
    if !issues.is_empty() {
        doc.coverage = Coverage::Partial(issues);
    }
    doc
}

/// What a replacement changed, as record ids (sorted).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Delta {
    /// Ids whose previous assertion no longer holds.
    pub retracted: Vec<String>,
    /// Ids newly asserted or asserted with different content.
    pub asserted: Vec<String>,
}

/// Why a completion was ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stale {
    /// The store already holds this or a newer revision.
    OlderOrEqualRevision,
    /// The path was removed at this or a newer revision.
    Removed,
}

/// The outcome of [`GraphStore::submit`] or [`GraphStore::remove`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Applied {
    /// Applied atomically.
    Replaced(Delta),
    /// Ignored as out of order; nothing changed.
    Ignored(Stale),
}

/// The latest compiled revision of every document, with removal fences.
#[derive(Debug, Clone, Default)]
pub struct GraphStore {
    docs: BTreeMap<String, CompiledDocument>,
    removed: BTreeMap<String, u64>,
}

fn diff(old: &[SourceRecord], new: &[SourceRecord]) -> Delta {
    let key = |r: &SourceRecord| (r.span, r.kind.clone());
    let o: BTreeMap<&str, _> = old.iter().map(|r| (r.id.as_str(), key(r))).collect();
    let n: BTreeMap<&str, _> = new.iter().map(|r| (r.id.as_str(), key(r))).collect();
    Delta {
        retracted: o
            .iter()
            .filter(|(id, v)| n.get(*id) != Some(v))
            .map(|(id, _)| (*id).to_owned())
            .collect(),
        asserted: n
            .iter()
            .filter(|(id, v)| o.get(*id) != Some(v))
            .map(|(id, _)| (*id).to_owned())
            .collect(),
    }
}

impl GraphStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    fn stale(&self, path: &str, revision: u64) -> Option<Stale> {
        if self.removed.get(path).is_some_and(|&r| revision <= r) {
            return Some(Stale::Removed);
        }
        if self.docs.get(path).is_some_and(|d| revision <= d.revision) {
            return Some(Stale::OlderOrEqualRevision);
        }
        None
    }

    /// Replaces the document's records if `doc` is newer than anything seen.
    pub fn submit(&mut self, doc: CompiledDocument) -> Applied {
        if let Some(s) = self.stale(&doc.path, doc.revision) {
            return Applied::Ignored(s);
        }
        let old = self
            .docs
            .get(&doc.path)
            .map_or(&[][..], |d| d.records.as_slice());
        let delta = diff(old, &doc.records);
        self.docs.insert(doc.path.clone(), doc);
        Applied::Replaced(delta)
    }

    /// Retracts every record of `path` and fences out results at or below `revision`.
    pub fn remove(&mut self, path: &str, revision: u64) -> Applied {
        if let Some(s) = self.stale(path, revision) {
            return Applied::Ignored(s);
        }
        let old = self
            .docs
            .remove(path)
            .map(|d| d.records)
            .unwrap_or_default();
        self.removed.insert(path.to_owned(), revision);
        Applied::Replaced(diff(&old, &[]))
    }

    /// The stored revision of `path`.
    pub fn document(&self, path: &str) -> Option<&CompiledDocument> {
        self.docs.get(path)
    }

    /// Records of documents whose scope is in `scopes`.
    pub fn records(&self, scopes: &[&str]) -> Vec<&SourceRecord> {
        self.docs
            .values()
            .filter(|d| scopes.contains(&d.scope.as_str()))
            .flat_map(|d| d.records.iter())
            .collect()
    }

    /// Document-to-document link edges where both ends are known documents in
    /// `scopes`. A link to a hidden or unknown document yields no edge, so the
    /// two cases are indistinguishable.
    pub fn edges(&self, scopes: &[&str]) -> Vec<(String, String)> {
        let visible = |p: &str| {
            self.docs
                .get(p)
                .is_some_and(|d| scopes.contains(&d.scope.as_str()))
        };
        let mut out = BTreeSet::new();
        for d in self.docs.values().filter(|d| visible(&d.path)) {
            for r in &d.records {
                if let RecordKind::Link {
                    target: LinkTarget::Local { path: Some(p), .. },
                    ..
                } = &r.kind
                {
                    if visible(p) {
                        out.insert((d.path.clone(), p.clone()));
                    }
                }
            }
        }
        out.into_iter().collect()
    }
}
