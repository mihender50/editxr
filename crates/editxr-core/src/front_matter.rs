//! Front matter editing and metadata manipulation (F-040).
//!
//! Supports detecting, parsing, and updating YAML (`---`) and TOML (`+++`) front matter blocks
//! in Markdown documents while strictly preserving canonical rope identity, single-writer revision
//! advancement, and failure atomicity.

use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRange, AnchorRef, AnchorTable, BufferRevision, EditOp,
    LogicalPosition, MutationOrigin, Transaction, TransactionId, TransactionMetadata,
};
use std::ops::Range;

/// Format of document front matter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontMatterFormat {
    /// YAML front matter delimited by `---`.
    Yaml,
    /// TOML front matter delimited by `+++`.
    Toml,
}

/// Structured descriptor of a front matter block in a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontMatterBlock {
    /// Format of the front matter.
    pub format: FrontMatterFormat,
    /// Full byte span of the block including opening and closing delimiters.
    pub full_span: Range<usize>,
    /// Byte span of the content body (between the delimiters).
    pub content_span: Range<usize>,
    /// Raw text content of the body.
    pub raw_content: String,
}

/// Errors that can occur during front matter operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrontMatterError {
    /// Front matter opening delimiter found, but closing delimiter is missing.
    UnclosedFrontMatter,
    /// Key not found in front matter.
    KeyNotFound(String),
    /// Content syntax is invalid.
    InvalidSyntax(String),
}

/// Parses front matter block at the beginning of a Markdown document.
///
/// # Errors
///
/// Returns [`FrontMatterError::UnclosedFrontMatter`] if an opening delimiter is found without a closing one.
pub fn parse_front_matter(source: &str) -> Result<Option<FrontMatterBlock>, FrontMatterError> {
    parse_front_matter_inner(source, false)
}

/// Parses front matter for the editor, including a closed block with no content lines.
///
/// The general parser intentionally retains its historical handling of adjacent opening and
/// closing delimiters. This editor entry point recognizes an adjacent empty block only when no
/// later delimiter candidate exists, so later candidates keep precedence as in the shared
/// parser, including the existing unclosed result for malformed candidates.
///
/// # Errors
///
/// Returns [`FrontMatterError::UnclosedFrontMatter`] when the opening delimiter has no valid
/// closing delimiter.
pub fn parse_front_matter_for_edit(
    source: &str,
) -> Result<Option<FrontMatterBlock>, FrontMatterError> {
    parse_front_matter_inner(source, true)
}

fn parse_front_matter_inner(
    source: &str,
    allow_empty_adjacent_block: bool,
) -> Result<Option<FrontMatterBlock>, FrontMatterError> {
    let (delim, format) = if source.starts_with("---\n") || source.starts_with("---\r\n") {
        ("---", FrontMatterFormat::Yaml)
    } else if source.starts_with("+++\n") || source.starts_with("+++\r\n") {
        ("+++", FrontMatterFormat::Toml)
    } else {
        return Ok(None);
    };

    let open_len = if source.starts_with(&format!("{delim}\r\n")) {
        delim.len() + 2
    } else {
        delim.len() + 1
    };

    let close_candidate = find_close_candidate(source, open_len, delim);
    let immediate_close = allow_empty_adjacent_block
        && source[open_len..].strip_prefix(delim).is_some_and(|tail| {
            (tail.is_empty() || tail.starts_with('\n') || tail.starts_with("\r\n"))
                && close_candidate.is_none()
        });
    let close_start = if immediate_close {
        open_len
    } else {
        close_candidate.ok_or(FrontMatterError::UnclosedFrontMatter)?
    };

    let after_delim = &source[close_start + delim.len()..];
    let close_end = if after_delim.starts_with("\r\n") {
        close_start + delim.len() + 2
    } else if after_delim.starts_with('\n') {
        close_start + delim.len() + 1
    } else if after_delim.is_empty() {
        close_start + delim.len()
    } else {
        return Err(FrontMatterError::UnclosedFrontMatter);
    };

    let content_end = if close_start == open_len {
        close_start
    } else if source[..close_start].ends_with("\r\n") {
        close_start - 2
    } else if source[..close_start].ends_with('\n') {
        close_start - 1
    } else {
        close_start
    };

    Ok(Some(FrontMatterBlock {
        format,
        full_span: 0..close_end,
        content_span: open_len..content_end,
        raw_content: source[open_len..content_end].to_string(),
    }))
}

fn find_close_candidate(source: &str, open_len: usize, delim: &str) -> Option<usize> {
    let search_lf = format!("\n{delim}");
    let search_crlf = format!("\r\n{delim}");
    if let Some(pos) = source[open_len..].find(&search_lf) {
        Some(open_len + pos + 1)
    } else {
        source[open_len..]
            .find(&search_crlf)
            .map(|pos| open_len + pos + 2)
    }
}

/// Updates or sets a top-level `key: value` pair in a YAML front matter block,
/// or inserts a new YAML front matter block if none exists.
///
/// # Errors
///
/// Returns [`FrontMatterError`] if the front matter is unclosed or malformed.
pub fn build_set_property_transaction(
    source: &str,
    key: &str,
    value: &str,
    base_rev: BufferRevision,
    anchors: &mut AnchorTable,
) -> Result<Transaction, FrontMatterError> {
    if key.trim().is_empty() || key.contains(':') || key.chars().any(char::is_control) {
        return Err(FrontMatterError::InvalidSyntax("Invalid key name".into()));
    }

    if let Some(block) = parse_front_matter(source)? {
        let mut lines: Vec<String> = block.raw_content.lines().map(String::from).collect();
        let key_prefix = format!("{key}:");
        let mut found = false;
        for line in &mut lines {
            let matches_key = match block.format {
                FrontMatterFormat::Yaml => line.starts_with(&key_prefix),
                FrontMatterFormat::Toml => line.trim_start().starts_with(&key_prefix),
            };
            if matches_key {
                *line = format!("{key}: {value}");
                found = true;
                break;
            }
        }
        if !found {
            lines.push(format!("{key}: {value}"));
        }
        let new_body = lines.join("\n");
        let (delim, delim_str) = match block.format {
            FrontMatterFormat::Yaml => ("---\n", "---"),
            FrontMatterFormat::Toml => ("+++\n", "+++"),
        };
        let new_full_block = format!("{delim}{new_body}\n{delim_str}\n");

        let start_id = AnchorId(format!("fm_start_{}", base_rev.get()));
        let end_id = AnchorId(format!("fm_end_{}", base_rev.get()));
        let _ = anchors.insert_anchor(Anchor {
            id: start_id.clone(),
            affinity: Affinity::Before,
            position: LogicalPosition::ByteOffset(block.full_span.start),
        });
        let _ = anchors.insert_anchor(Anchor {
            id: end_id.clone(),
            affinity: Affinity::After,
            position: LogicalPosition::ByteOffset(block.full_span.end),
        });

        Ok(Transaction {
            id: TransactionId(format!("tx-fm-update-{}", base_rev.get())),
            base_revision: base_rev,
            metadata: TransactionMetadata::default(),
            origin: MutationOrigin::HumanInput,
            ops: vec![EditOp::ReplaceRange {
                range: AnchorRange {
                    start: AnchorRef {
                        anchor_id: start_id,
                        affinity: Affinity::Before,
                    },
                    end: AnchorRef {
                        anchor_id: end_id,
                        affinity: Affinity::After,
                    },
                },
                text: new_full_block,
            }],
        })
    } else {
        let new_block = format!("---\n{key}: {value}\n---\n");
        let anchor_id = AnchorId(format!("fm_insert_{}", base_rev.get()));
        let _ = anchors.insert_anchor(Anchor {
            id: anchor_id.clone(),
            affinity: Affinity::Before,
            position: LogicalPosition::ByteOffset(0),
        });

        Ok(Transaction {
            id: TransactionId(format!("tx-fm-insert-{}", base_rev.get())),
            base_revision: base_rev,
            metadata: TransactionMetadata::default(),
            origin: MutationOrigin::HumanInput,
            ops: vec![EditOp::InsertText {
                at: AnchorRef {
                    anchor_id,
                    affinity: Affinity::Before,
                },
                text: new_block,
            }],
        })
    }
}
