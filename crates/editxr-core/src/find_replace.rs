//! Find, Replace, and Go-To Engine (F-036).
//!
//! Enforces:
//! - F-036-UBI-01: Find / Replace / Go-To preserves canonical rope, revision checks, and single-writer reducer.
//! - F-036-UNW-01: Failed preconditions or invalid search/replace preserve canonical document state without partial mutation.

use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRange, AnchorRef, AnchorResolver, AnchorTable,
    BufferRevision, ClientId, DocumentRope, EditOp, LogicalPosition, MutationOrigin, Transaction,
    TransactionId, TransactionMetadata,
};
use std::collections::HashSet;

/// A match found in the canonical source text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchMatch {
    /// Start byte offset in canonical rope.
    pub byte_start: usize,
    /// End byte offset in canonical rope.
    pub byte_end: usize,
    /// Owning construct tag if mapped to semantic syntax (e.g. "bold", "code").
    pub owning_construct: Option<String>,
}

/// Most matches one Find search returns (R935).
pub const MAX_FIND_MATCHES: usize = 10_000;

/// Candidate namespace slots are deterministic and bounded. If every slot is
/// occupied for an endpoint, replace-all refuses before changing the table.
const MAX_REPLACE_ALL_ANCHOR_NAMESPACES: usize = 64;

/// The result of a capped search: at most [`MAX_FIND_MATCHES`] matches in
/// document order, and whether more existed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundMatches {
    /// The first matches in document order, at most [`MAX_FIND_MATCHES`].
    pub matches: Vec<SearchMatch>,
    /// True when the document held more than [`MAX_FIND_MATCHES`] matches.
    pub truncated: bool,
}

/// Finds literal occurrences of `needle`, stopping after [`MAX_FIND_MATCHES`].
///
/// Searches canonical raw text without stripping Markdown syntax delimiters (F-036).
#[must_use]
pub fn find_canonical_matches_capped(rope: &DocumentRope, needle: &str) -> FoundMatches {
    if needle.is_empty() {
        return FoundMatches {
            matches: Vec::new(),
            truncated: false,
        };
    }
    let bytes = rope.to_bytes();
    let text = String::from_utf8_lossy(&bytes);
    let mut matches = Vec::new();
    let mut truncated = false;
    let mut offset = 0;
    while let Some(pos) = text[offset..].find(needle) {
        if matches.len() == MAX_FIND_MATCHES {
            truncated = true;
            break;
        }
        let abs_start = offset + pos;
        let abs_end = abs_start + needle.len();

        let owning_construct = if needle == "**" || needle == "*" {
            Some("bold".to_string())
        } else if needle == "`" || needle == "```" {
            Some("code".to_string())
        } else {
            None
        };

        matches.push(SearchMatch {
            byte_start: abs_start,
            byte_end: abs_end,
            owning_construct,
        });
        offset = abs_end;
    }
    FoundMatches { matches, truncated }
}

/// Finds literal occurrences of `needle` in the canonical rope, at most
/// [`MAX_FIND_MATCHES`] of them. See [`find_canonical_matches_capped`].
#[must_use]
pub fn find_canonical_matches(rope: &DocumentRope, needle: &str) -> Vec<SearchMatch> {
    find_canonical_matches_capped(rope, needle).matches
}

/// Builds a single transaction that replaces all occurrences of `from` with `to` (F-036).
///
/// Returns None if `from` is empty, `from` and `to` are byte-identical (a
/// replacement that changes nothing builds no transaction and inserts no
/// anchors), no matches are found, or the match list is truncated at
/// [`MAX_FIND_MATCHES`] (replace-all never applies to a partial set). Text that
/// only looks equivalent but differs in bytes, such as composed versus
/// decomposed Unicode, is a real replacement.
pub fn build_replace_all_transaction(
    rope: &DocumentRope,
    base_revision: BufferRevision,
    anchors: &mut AnchorTable,
    from: &str,
    to: &str,
) -> Option<Transaction> {
    if from == to {
        return None;
    }
    let FoundMatches { matches, truncated } = find_canonical_matches_capped(rope, from);
    if matches.is_empty() || truncated {
        return None;
    }

    let endpoints = plan_replace_all_anchor_ids(anchors, &matches)?;
    let mut ops = Vec::with_capacity(matches.len());
    for (m, (start_id, end_id)) in matches.iter().zip(endpoints) {
        // The complete plan was checked against this table and all planned IDs
        // before the first insert, so these writes cannot displace an anchor.
        let displaced_start = anchors.insert_anchor(Anchor {
            id: start_id.clone(),
            affinity: Affinity::Before,
            position: LogicalPosition::ByteOffset(m.byte_start),
        });
        let displaced_end = anchors.insert_anchor(Anchor {
            id: end_id.clone(),
            affinity: Affinity::After,
            position: LogicalPosition::ByteOffset(m.byte_end),
        });
        debug_assert!(displaced_start.is_none() && displaced_end.is_none());

        ops.push(EditOp::ReplaceRange {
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
            text: to.to_string(),
        });
    }

    Some(Transaction {
        id: TransactionId("tx-replace-all".to_string()),
        base_revision,
        metadata: TransactionMetadata::default(),
        origin: MutationOrigin::Agent {
            client_id: ClientId("find_replace".to_string()),
        },
        ops,
    })
}

/// Plan all transaction-local endpoint IDs without mutating the supplied table.
///
/// Each endpoint searches the same finite, deterministic namespace. IDs already
/// present in the anchor table or reserved for this transaction are skipped.
fn plan_replace_all_anchor_ids(
    anchors: &AnchorTable,
    matches: &[SearchMatch],
) -> Option<Vec<(AnchorId, AnchorId)>> {
    let endpoint_count = matches.len().checked_mul(2)?;
    let mut planned_ids = HashSet::with_capacity(endpoint_count);
    let mut endpoints = Vec::with_capacity(matches.len());

    for (idx, found) in matches.iter().enumerate() {
        let start_id =
            next_replace_all_anchor_id(anchors, &mut planned_ids, "start", idx, found.byte_start)?;
        let end_id =
            next_replace_all_anchor_id(anchors, &mut planned_ids, "end", idx, found.byte_end)?;
        endpoints.push((start_id, end_id));
    }

    Some(endpoints)
}

fn next_replace_all_anchor_id(
    anchors: &AnchorTable,
    planned_ids: &mut HashSet<AnchorId>,
    endpoint: &str,
    match_index: usize,
    byte_offset: usize,
) -> Option<AnchorId> {
    for namespace in 0..MAX_REPLACE_ALL_ANCHOR_NAMESPACES {
        let candidate = AnchorId(format!(
            "replace_all_ns{namespace}_{endpoint}_{match_index}_{byte_offset}"
        ));
        if anchors.resolve(&candidate).is_none() && planned_ids.insert(candidate.clone()) {
            return Some(candidate);
        }
    }
    None
}

/// Validates a go-to target line (1-based) without mutating state.
///
/// Returns target byte offset if valid, or None if out of bounds.
#[must_use]
pub fn validate_goto(rope: &DocumentRope, target_line_1_based: usize) -> Option<usize> {
    if target_line_1_based == 0 {
        return None;
    }
    let total_lines = rope.len_lines();
    if target_line_1_based > total_lines {
        return None;
    }
    let target_line_0_based = target_line_1_based - 1;
    let mut current_line = 0;
    let mut current_byte = 0;
    for b in rope.to_bytes() {
        if current_line == target_line_0_based {
            return Some(current_byte);
        }
        if b == b'\n' {
            current_line += 1;
        }
        current_byte += 1;
    }
    Some(current_byte)
}
