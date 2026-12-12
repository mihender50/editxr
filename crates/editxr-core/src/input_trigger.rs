//! Input Triggers engine (spec §13.2, F-004, EARS-EVT-01..02, STA-01, UNW-01).
//!
//! Evaluates keystroke input at block starts, converting literal delimiters into
//! corresponding semantic block kinds (Headings, Lists, Blockquotes) while respecting:
//! - INV-001: The source rope remains canonical and stores the typed delimiter.
//! - INV-004: Only the single-writer reducer commits the resulting transaction.
//! - INV-005: Monotonic buffer revision advance on each committed trigger.
//! - F-004-EVT-02: Backspace on an empty transformed block reverts to paragraph semantics.
//! - F-004-STA-01: Bracketed paste suppresses trigger recognition by default.
//! - F-004-UNW-01: Ineligible contexts (code fences, tables) receive literal text only.

use editxr_document::{
    Affinity, AnchorId, AnchorRef, BufferRevision, ClientId, EditOp, MutationOrigin, Transaction,
    TransactionId, TransactionMetadata,
};

/// A block kind token ("Heading1", "Paragraph", "UnorderedList"...): stored and
/// compared, never reasoned about. It was `editxr_semantic::BlockKind` until
/// ADR-040 stage 2(c) retired that crate; the trigger table is its only user.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlockKind(pub String);

impl BlockKind {
    /// A kind token from anything string-like.
    pub fn new(kind: impl Into<String>) -> Self {
        Self(kind.into())
    }
}

use crate::state::DocumentKey;

/// Longest line prefix, in bytes, that recognition will look at (INV-011).
///
/// The longest delimiter is `u64::MAX` followed by `". "` (22 bytes); a
/// caret further into the line than this cannot be a block-start trigger.
pub const MAX_TRIGGER_PREFIX_BYTES: usize = 32;

/// The reducer-owned typed-input mode (ADR-037): which trigger a human TYPED to
/// completion at a block start, bound to the document lifetime and the exact
/// committed revision it was recognised at.
///
/// Derived editing state, not a second document: the Markdown bytes stay
/// canonical (INV-001). It is only ever installed by
/// `AppCommand::TypedInputCommitted`, which the per-key typing path alone
/// sends, so a paste (ADR-036) cannot install one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedTriggerMode {
    /// Document lifetime the mode belongs to.
    pub document_key: DocumentKey,
    /// Committed revision at which the delimiter completed.
    pub revision: BufferRevision,
    /// Row of the transformed block's first line.
    pub row: usize,
    /// The recognised trigger.
    pub trigger: TriggerMatch,
}

/// Whether the supplied preceding source lines leave a top-level code fence
/// open (F-004-UNW-01). Lines may include their LF, CRLF or CR terminator.
///
/// Applies `CommonMark` §4.5's fence-line rules: at most three leading ASCII
/// spaces, matching delimiter and minimum closing length, spaces/tabs only
/// after a closer, and no backtick in a backtick opener's info string.
/// This scanner does not parse containing lists, blockquotes or HTML blocks.
#[must_use]
pub fn is_inside_code_fence<'a>(lines_above: impl IntoIterator<Item = &'a str>) -> bool {
    let mut open: Option<(u8, usize)> = None;
    for line in lines_above {
        // Rope lines retain terminators; these are not closer info text.
        let line = line.strip_suffix('\n').unwrap_or(line);
        let line = line.strip_suffix('\r').unwrap_or(line);
        let indent = line.bytes().take_while(|byte| *byte == b' ').count();
        if indent > 3 {
            continue;
        }
        let trimmed = &line[indent..];
        let Some(first) = trimmed
            .bytes()
            .next()
            .filter(|byte| matches!(byte, b'`' | b'~'))
        else {
            continue;
        };
        let run_len = trimmed.bytes().take_while(|byte| *byte == first).count();
        if run_len < 3 {
            continue;
        }
        // The counted prefix is ASCII, so the slice starts at a char boundary.
        let after_run = &trimmed[run_len..];
        match open {
            None if first != b'`' || !after_run.contains('`') => {
                open = Some((first, run_len));
            }
            Some((open_ch, open_len))
                if first == open_ch
                    && run_len >= open_len
                    && after_run.bytes().all(|byte| matches!(byte, b' ' | b'\t')) =>
            {
                open = None;
            }
            _ => {}
        }
    }
    open.is_some()
}

/// Semantic kind of input trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockTriggerKind {
    /// Markdown heading with level 1 through 6 (`# ` .. `###### `).
    Heading(u8),
    /// Unordered bullet list item (`- ` or `* `).
    UnorderedList,
    /// Ordered list item with starting number (`1. `, `2. `, etc.).
    OrderedList(u64),
    /// Blockquote marker (`> `).
    Blockquote,
    /// Task list checkbox item (`- [ ] `).
    TaskList,
}

/// A recognized input trigger match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerMatch {
    /// Categorized trigger kind.
    pub kind: BlockTriggerKind,
    /// The literal delimiter sequence (e.g. `"# "`).
    pub delimiter: String,
    /// Resulting semantic block kind token.
    pub semantic_block_kind: BlockKind,
}

/// Detects whether `line_prefix` forms a completed input trigger sequence.
///
/// A trigger sequence is complete when the required delimiter characters are
/// immediately followed by their terminating delimiter (typically a space).
#[must_use]
pub fn detect_trigger(line_prefix: &str) -> Option<TriggerMatch> {
    // Heading triggers: # to ###### followed by space
    if let Some(rest) = line_prefix.strip_prefix('#') {
        let mut level: u8 = 1;
        let mut chars = rest.chars();
        while let Some('#') = chars.clone().next() {
            level = level.saturating_add(1);
            chars.next();
            if level > 6 {
                return None;
            }
        }
        if chars.next() == Some(' ') {
            let delimiter = "#".repeat(level as usize) + " ";
            let kind_name = format!("Heading{level}");
            return Some(TriggerMatch {
                kind: BlockTriggerKind::Heading(level),
                delimiter,
                semantic_block_kind: BlockKind::new(kind_name),
            });
        }
    }

    // Task list trigger: "- [ ] "
    if line_prefix.starts_with("- [ ] ") {
        return Some(TriggerMatch {
            kind: BlockTriggerKind::TaskList,
            delimiter: "- [ ] ".to_owned(),
            semantic_block_kind: BlockKind::new("TaskList"),
        });
    }

    // Unordered list triggers: "- " or "* "
    if line_prefix.starts_with("- ") {
        return Some(TriggerMatch {
            kind: BlockTriggerKind::UnorderedList,
            delimiter: "- ".to_owned(),
            semantic_block_kind: BlockKind::new("UnorderedList"),
        });
    }
    if line_prefix.starts_with("* ") {
        return Some(TriggerMatch {
            kind: BlockTriggerKind::UnorderedList,
            delimiter: "* ".to_owned(),
            semantic_block_kind: BlockKind::new("UnorderedList"),
        });
    }

    // Blockquote trigger: "> "
    if line_prefix.starts_with("> ") {
        return Some(TriggerMatch {
            kind: BlockTriggerKind::Blockquote,
            delimiter: "> ".to_owned(),
            semantic_block_kind: BlockKind::new("Blockquote"),
        });
    }

    // Ordered list trigger: digits followed by ". "
    if let Some(dot_idx) = line_prefix.find(". ") {
        let num_str = &line_prefix[..dot_idx];
        if !num_str.is_empty() && num_str.chars().all(|c| c.is_ascii_digit()) {
            if let Ok(num) = num_str.parse::<u64>() {
                let delimiter = format!("{num}. ");
                return Some(TriggerMatch {
                    kind: BlockTriggerKind::OrderedList(num),
                    delimiter,
                    semantic_block_kind: BlockKind::new("OrderedList"),
                });
            }
        }
    }

    None
}

/// Evaluates whether the current editing context is eligible for trigger transformation.
///
/// Enforces:
/// - F-004-STA-01: Suppressed while bracketed paste is active.
/// - F-004-UNW-01: Suppressed inside code fences, code blocks, and tables.
#[must_use]
pub fn is_eligible_context(current_block_kind: &BlockKind, in_bracketed_paste: bool) -> bool {
    if in_bracketed_paste {
        return false;
    }
    let kind = current_block_kind.0.as_str();
    !matches!(
        kind,
        "CodeBlock" | "CodeFence" | "Table" | "TableCell" | "RawHtml"
    )
}

/// Evaluates whether Backspace on an empty transformed block reverts it to paragraph semantics.
///
/// Enforces F-004-EVT-02:
/// When the structural marker at an empty transformed block is removed, reverts to paragraph semantics.
#[must_use]
pub fn revert_empty_block_on_backspace(
    current_block_kind: &BlockKind,
    line_content: &str,
) -> Option<BlockKind> {
    let trimmed = line_content.trim();
    let is_empty_block = trimmed.is_empty()
        || trimmed == "#"
        || trimmed == "##"
        || trimmed == "###"
        || trimmed == "####"
        || trimmed == "#####"
        || trimmed == "######"
        || trimmed == "-"
        || trimmed == "*"
        || trimmed == ">"
        || trimmed == "- [ ]";

    if is_empty_block
        && (current_block_kind.0.starts_with("Heading")
            || current_block_kind.0 == "UnorderedList"
            || current_block_kind.0 == "OrderedList"
            || current_block_kind.0 == "Blockquote"
            || current_block_kind.0 == "TaskList")
    {
        Some(BlockKind::new("Paragraph"))
    } else {
        None
    }
}

/// Constructs a single-writer semantic transaction inserting the trigger delimiter into canonical rope.
#[must_use]
pub fn make_trigger_transaction(
    base_revision: BufferRevision,
    anchor_id: AnchorId,
    delimiter: &str,
) -> Transaction {
    Transaction {
        id: TransactionId(format!("trigger-{}", base_revision.get())),
        origin: MutationOrigin::Agent {
            client_id: ClientId("input-trigger".into()),
        },
        base_revision,
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id,
                affinity: Affinity::After,
            },
            text: delimiter.to_owned(),
        }],
        metadata: TransactionMetadata::default(),
    }
}
