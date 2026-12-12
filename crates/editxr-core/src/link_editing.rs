//! Link editing and activation for Markdown documents (F-039).
//!
//! Provides utilities to parse inline Markdown links (`[label](url)`), validate link destinations
//! for safety, construct canonical single-transaction link edits, and generate activation requests.

use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRange, AnchorRef, AnchorTable, BufferRevision, EditOp,
    LogicalPosition, MutationOrigin, Transaction, TransactionId, TransactionMetadata,
};
use std::ops::Range;

/// Category of activated link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkKind {
    /// Web URL (`http` or `https`).
    Web(String),
    /// Local file or relative directory path.
    LocalPath(String),
    /// In-document anchor reference (e.g. `#section`).
    Anchor(String),
    /// Mailto URI.
    Mailto(String),
}

/// Reason a link destination target failed validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkValidationError {
    /// Destination is empty or whitespace-only.
    EmptyTarget,
    /// Destination contains disallowed or dangerous scheme (e.g. `javascript:`, `data:`).
    DisallowedScheme(String),
    /// Destination contains invalid control characters.
    InvalidCharacters,
}

/// Structured representation of a Markdown link (`[text](target)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownLink {
    /// Visible link text/label.
    pub text: String,
    /// Link destination URI or path.
    pub target: String,
    /// Byte span of the full `[text](target)` construct relative to line start.
    pub span: Range<usize>,
}

/// Validates a link destination URI or relative path for safe activation/storage.
///
/// # Errors
///
/// Returns a [`LinkValidationError`] if the target is empty, contains control characters,
/// or uses a disallowed scheme like `javascript:`.
pub fn validate_link_target(target: &str) -> Result<LinkKind, LinkValidationError> {
    if target.chars().any(char::is_control) {
        return Err(LinkValidationError::InvalidCharacters);
    }
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err(LinkValidationError::EmptyTarget);
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("vbscript:")
    {
        return Err(LinkValidationError::DisallowedScheme(trimmed.to_string()));
    }

    if lower.starts_with("http://") || lower.starts_with("https://") {
        Ok(LinkKind::Web(trimmed.to_string()))
    } else if lower.starts_with("mailto:") {
        Ok(LinkKind::Mailto(trimmed.to_string()))
    } else if lower.starts_with('#') {
        Ok(LinkKind::Anchor(trimmed.to_string()))
    } else {
        Ok(LinkKind::LocalPath(trimmed.to_string()))
    }
}

/// Parses all inline `[text](target)` links found in a line of Markdown.
#[must_use]
pub fn parse_links_in_line(line: &str) -> Vec<MarkdownLink> {
    match parse_links_in_line_checked(line, &mut || Ok::<(), std::convert::Infallible>(())) {
        Ok(links) => links,
        Err(never) => match never {},
    }
}

/// The same parser with interruptible, linear-time delimiter lookup. The
/// callback accounts for each byte visited, including the reverse index pass.
/// A missing closer is indexed once rather than searched for every opener.
pub(crate) fn parse_links_in_line_checked<E>(
    line: &str,
    check: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<MarkdownLink>, E> {
    // The common no-link path needs neither indexes nor allocations.
    if !line.contains('[') {
        return Ok(Vec::new());
    }
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut brackets = vec![len; len + 1];
    let mut parens = vec![len; len + 1];
    for i in (0..len).rev() {
        check()?;
        brackets[i] = if bytes[i] == b']' { i } else { brackets[i + 1] };
        parens[i] = if bytes[i] == b')' { i } else { parens[i + 1] };
    }
    let mut links = Vec::new();
    let mut i = 0;
    let mut preceding_backslashes_odd = false;
    while i < len {
        check()?;
        let byte = bytes[i];
        if byte == b'[' && !preceding_backslashes_odd {
            let text_end = brackets[i + 1];
            if text_end + 1 < len && bytes[text_end + 1] == b'(' {
                let target_end = parens[text_end + 2];
                if target_end < len {
                    links.push(MarkdownLink {
                        text: line[i + 1..text_end].to_string(),
                        target: line[text_end + 2..target_end].to_string(),
                        span: i..target_end + 1,
                    });
                    i = target_end + 1;
                    preceding_backslashes_odd = false;
                    continue;
                }
            }
        }
        preceding_backslashes_odd = byte == b'\\' && !preceding_backslashes_odd;
        i += 1;
    }
    Ok(links)
}

/// Finds a Markdown link overlapping or adjacent to a given byte offset in a line.
#[must_use]
pub fn find_link_at_offset(line: &str, byte_offset: usize) -> Option<MarkdownLink> {
    let links = parse_links_in_line(line);
    links
        .into_iter()
        .find(|link| byte_offset >= link.span.start && byte_offset <= link.span.end)
}

/// Builds a canonical single-transaction replacement for an existing Markdown link.
///
/// # Errors
///
/// Returns a [`LinkValidationError`] if `new_target` fails destination validation.
pub fn build_link_update_transaction(
    line_start_byte: usize,
    link: &MarkdownLink,
    new_text: &str,
    new_target: &str,
    base_rev: BufferRevision,
    anchors: &mut AnchorTable,
) -> Result<Transaction, LinkValidationError> {
    let _kind = validate_link_target(new_target)?;

    let abs_start = line_start_byte + link.span.start;
    let abs_end = line_start_byte + link.span.end;

    let anchor_start_id = AnchorId(format!("link_start_{abs_start}_{}", base_rev.get()));
    let anchor_end_id = AnchorId(format!("link_end_{abs_end}_{}", base_rev.get()));

    let _ = anchors.insert_anchor(Anchor {
        id: anchor_start_id.clone(),
        affinity: Affinity::Before,
        position: LogicalPosition::ByteOffset(abs_start),
    });
    let _ = anchors.insert_anchor(Anchor {
        id: anchor_end_id.clone(),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(abs_end),
    });

    let new_markdown = format!("[{new_text}]({new_target})");

    let op = EditOp::ReplaceRange {
        range: AnchorRange {
            start: AnchorRef {
                anchor_id: anchor_start_id,
                affinity: Affinity::Before,
            },
            end: AnchorRef {
                anchor_id: anchor_end_id,
                affinity: Affinity::After,
            },
        },
        text: new_markdown,
    };

    Ok(Transaction {
        id: TransactionId(format!("tx-link-edit-{}", base_rev.get())),
        base_revision: base_rev,
        metadata: TransactionMetadata::default(),
        origin: MutationOrigin::HumanInput,
        ops: vec![op],
    })
}

#[cfg(test)]
mod aud03b_equivalence {
    use super::*;
    fn reference_parse(line: &str) -> Vec<MarkdownLink> {
        let mut links = Vec::new();
        let bytes = line.as_bytes();
        let len = bytes.len();
        let mut i = 0;

        while i < len {
            if bytes[i] == b'[' {
                // Check not escaped (odd run of immediately preceding ASCII backslashes)
                let backslashes = bytes[..i].iter().rev().take_while(|&&b| b == b'\\').count();
                if backslashes % 2 == 1 {
                    i += 1;
                    continue;
                }
                // Look for closing ']'
                if let Some(close_bracket) = line[i + 1..].find(']') {
                    let text_end = i + 1 + close_bracket;
                    // Next char must be '('
                    if text_end + 1 < len && bytes[text_end + 1] == b'(' {
                        if let Some(close_paren) = line[text_end + 2..].find(')') {
                            let target_end = text_end + 2 + close_paren;
                            let text = &line[i + 1..text_end];
                            let target = &line[text_end + 2..target_end];

                            links.push(MarkdownLink {
                                text: text.to_string(),
                                target: target.to_string(),
                                span: i..target_end + 1,
                            });
                            i = target_end + 1;
                            continue;
                        }
                    }
                }
            }
            i += 1;
        }

        links
    }

    // traceability: untraced - #671 AUD-03B-03 original parser oracle on generated UTF-8/delimiter inputs.
    #[test]
    fn aud03b_link_parser_preserves_original_results_and_offsets() {
        let alphabet = ["[", "]", "(", ")", "\\", "é", "中"];
        for n in 0..7usize.pow(5) {
            let mut k = n;
            let mut text = String::new();
            for _ in 0..5 {
                text.push_str(alphabet[k % 7]);
                k /= 7;
            }
            text.push_str("[é](中)[nested[label](target) [bad]( [ok](yes)");
            assert_eq!(
                parse_links_in_line(&text),
                reference_parse(&text),
                "{text:?}"
            );
        }
    }
    // traceability: untraced - #671 AUD-03B-01 checks cover reverse indexing and forward scanning.
    #[test]
    fn aud03b_link_checks_account_for_work_and_interrupt_mid_line() {
        let text = "[".repeat(8192);
        let mut visits = 0;
        let result = parse_links_in_line_checked(&text, &mut || {
            visits += 1;
            if visits == 32 {
                Err("cancelled")
            } else {
                Ok(())
            }
        });
        assert_eq!(result, Err("cancelled"));
        assert_eq!(visits, 32);
        visits = 0;
        let links = parse_links_in_line_checked(&text, &mut || {
            visits += 1;
            Ok::<(), ()>(())
        })
        .unwrap();
        assert!(links.is_empty());
        assert_eq!(visits, 2 * text.len());
    }
}
