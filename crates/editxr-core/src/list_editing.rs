//! List and Indentation Editing (F-037).
//!
//! Enforces:
//! - F-037-UBI-01: List / Indentation Editing preserves canonical rope, revision checks, and single-writer reducer.
//! - F-037-UNW-01: Failed preconditions preserve canonical document state without partial mutation.

use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRef, AnchorTable, BufferRevision, EditOp, LogicalPosition,
    MutationOrigin, Transaction, TransactionId, TransactionMetadata,
};

/// Resulting action when Enter is pressed on a list line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListEnterAction {
    /// Non-empty item: continue with new list item marker (e.g. "\n- ").
    Continue {
        /// The continuation string to insert at cursor.
        insertion: String,
        /// New cursor column after the inserted marker.
        cursor_col: usize,
    },
    /// Empty item: terminate list and revert marker to blank line.
    ExitList {
        /// Byte length of the empty marker to delete.
        delete_len: usize,
    },
}

/// Evaluates Enter keypress on a line for list continuation or exit (F-037).
///
/// Both `cursor_col` and `line.len()` are byte offsets within the UTF-8 line.
/// When the item contains text and the cursor is at the end of the line (`cursor_col == line.len()`),
/// returns `ListEnterAction::Continue`. Mid-line Enter returns `None` so the caller falls through
/// to a plain newline that splits the line without list continuation.
/// When the item is empty (just the list marker), returns `ListEnterAction::ExitList`.
#[must_use]
pub fn evaluate_list_enter(line: &str, cursor_col: usize) -> Option<ListEnterAction> {
    let trimmed_start = line.trim_start();
    let indent_len = line.len() - trimmed_start.len();
    let indent_str = &line[..indent_len];

    // Unordered list: - or *
    if let Some(rest) = trimmed_start
        .strip_prefix("- ")
        .or_else(|| trimmed_start.strip_prefix("* "))
    {
        if rest.trim().is_empty() {
            // Empty list item -> exit list
            return Some(ListEnterAction::ExitList {
                delete_len: line.len(),
            });
        }
        if cursor_col == line.len() {
            let marker = if trimmed_start.starts_with("- ") {
                "- "
            } else {
                "* "
            };
            let insertion = format!("\n{indent_str}{marker}");
            let new_col = indent_str.len() + marker.len();
            return Some(ListEnterAction::Continue {
                insertion,
                cursor_col: new_col,
            });
        }
    }

    // Ordered list: leading digits followed by ". " or ") ".
    let digit_len = trimmed_start.bytes().take_while(u8::is_ascii_digit).count();
    if digit_len > 0 {
        let delimiter = trimmed_start.as_bytes().get(digit_len).copied();
        let space = trimmed_start.as_bytes().get(digit_len + 1).copied();
        if matches!(delimiter, Some(b'.' | b')')) && space == Some(b' ') {
            let num_str = &trimmed_start[..digit_len];
            let num = num_str.parse::<u64>().ok()?;
            let rest = &trimmed_start[digit_len + 2..];
            if rest.trim().is_empty() {
                return Some(ListEnterAction::ExitList {
                    delete_len: line.len(),
                });
            }
            if cursor_col == line.len() {
                let next_num = num.saturating_add(1);
                let marker = format!("{next_num}{} ", delimiter? as char);
                let insertion = format!("\n{indent_str}{marker}");
                let new_col = indent_str.len() + marker.len();
                return Some(ListEnterAction::Continue {
                    insertion,
                    cursor_col: new_col,
                });
            }
        }
    }

    None
}

/// Indents a list line by 2 spaces (F-037).
#[must_use]
pub fn indent_list_line(line: &str) -> String {
    format!("  {line}")
}

/// Dedents a list line by up to 2 spaces (F-037).
#[must_use]
pub fn dedent_list_line(line: &str) -> String {
    if let Some(stripped) = line.strip_prefix("  ") {
        stripped.to_string()
    } else if let Some(stripped) = line.strip_prefix(' ') {
        stripped.to_string()
    } else {
        line.to_string()
    }
}

/// Builds a single transaction that continues a list item at the cursor byte offset (F-037).
pub fn build_list_continue_transaction(
    cursor_byte_offset: usize,
    insertion: &str,
    base_revision: BufferRevision,
    anchors: &mut AnchorTable,
) -> Transaction {
    let anchor_id = AnchorId(format!("list_cont_{cursor_byte_offset}"));
    let _ = anchors.insert_anchor(Anchor {
        id: anchor_id.clone(),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(cursor_byte_offset),
    });

    Transaction {
        id: TransactionId("tx-list-continue".to_string()),
        base_revision,
        metadata: TransactionMetadata::default(),
        origin: MutationOrigin::HumanInput,
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id,
                affinity: Affinity::After,
            },
            text: insertion.to_string(),
        }],
    }
}
