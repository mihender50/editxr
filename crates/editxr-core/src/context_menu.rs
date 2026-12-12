//! Context Menu implementation (F-010 Context Menu, P5 UX).
//!
//! Provides context-sensitive semantic operations via mouse interaction (SGR 1006 right click)
//! with keyboard navigation parity, viewport edge clamping, priority modal suppression,
//! and revision consistency.

use crate::frame::CellTarget;
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRange, AnchorRef, AnchorTable, BufferRevision, DocumentState,
    EditOp, LogicalPosition, MutationOrigin, Transaction, TransactionId, TransactionMetadata,
};

/// Context-sensitive semantic target resolved from cell/document position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SemanticContext {
    /// Table cell with 0-indexed row and column coordinates.
    TableCell {
        /// Row index within the table.
        row: usize,
        /// Column index within the table.
        col: usize,
    },
    /// Task list item with line number and completion state.
    TaskItem {
        /// Line index in the document.
        line: usize,
        /// Checkbox completion status.
        checked: bool,
    },
    /// Code fence block with optional language tag and line number.
    CodeFence {
        /// Language tag if present.
        language: Option<String>,
        /// Line index where fence starts or cursor sits.
        line: usize,
    },
    /// Default plain text paragraph or selection.
    PlainText,
}

/// Identifiers for context menu actions.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ContextActionId {
    /// Insert a table row above the current cell.
    TableInsertRowAbove,
    /// Insert a table row below the current cell.
    TableInsertRowBelow,
    /// Insert a table column to the left of the current cell.
    TableInsertColumnLeft,
    /// Insert a table column to the right of the current cell.
    TableInsertColumnRight,
    /// Delete the current table row.
    TableDeleteRow,
    /// Delete the current table column.
    TableDeleteColumn,

    /// Toggle task checkbox completion.
    TaskToggleComplete,
    /// Convert task item to an unordered bullet.
    TaskConvertToBullet,
    /// Delete task list item.
    TaskDelete,

    /// Copy code fence content to clipboard.
    CodeCopy,
    /// Change code fence language identifier.
    CodeChangeLanguage(String),
    /// Format code fence block.
    CodeFormatFence,

    /// Cut selected text.
    TextCut,
    /// Copy selected text.
    TextCopy,
    /// Paste text from clipboard.
    TextPaste,
}

/// A single actionable item in the context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextAction {
    /// Distinct identifier of the context action.
    pub id: ContextActionId,
    /// Human-readable display label.
    pub label: String,
    /// Whether the action is currently enabled for selection.
    pub enabled: bool,
}

/// Context menu state and layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextMenu {
    /// Original click coordinate: (row, col).
    pub click_position: (usize, usize),
    /// Clamped/fitted display coordinate on screen: (row, col).
    pub display_position: (usize, usize),
    /// Dimension: (width, height) in terminal cells.
    pub size: (usize, usize),
    /// Resolved semantic context.
    pub context: SemanticContext,
    /// Ordered list of available context actions.
    pub actions: Vec<ContextAction>,
    /// Currently highlighted action index.
    pub selected_index: usize,
    /// Document revision when menu was created.
    pub revision: BufferRevision,
    /// Cell target classification.
    pub cell_target: CellTarget,
}

/// Errors preventing context menu from opening.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextMenuError {
    /// A modal with higher priority (e.g. conflict resolution or exit prompt) is active.
    HigherPriorityModalActive,
    /// Mouse support is disabled or unavailable.
    MouseSupportDisabled,
}

/// Generates the list of contextual actions for a resolved semantic target.
fn actions_for_context(context: &SemanticContext) -> Vec<ContextAction> {
    match context {
        SemanticContext::TableCell { .. } => vec![
            ContextAction {
                id: ContextActionId::TableInsertRowAbove,
                label: "Insert Row Above".to_owned(),
                enabled: true,
            },
            ContextAction {
                id: ContextActionId::TableInsertRowBelow,
                label: "Insert Row Below".to_owned(),
                enabled: true,
            },
            ContextAction {
                id: ContextActionId::TableInsertColumnLeft,
                label: "Insert Column Left".to_owned(),
                enabled: true,
            },
            ContextAction {
                id: ContextActionId::TableInsertColumnRight,
                label: "Insert Column Right".to_owned(),
                enabled: true,
            },
            ContextAction {
                id: ContextActionId::TableDeleteRow,
                label: "Delete Row".to_owned(),
                enabled: true,
            },
            ContextAction {
                id: ContextActionId::TableDeleteColumn,
                label: "Delete Column".to_owned(),
                enabled: true,
            },
        ],
        SemanticContext::TaskItem { checked, .. } => vec![
            ContextAction {
                id: ContextActionId::TaskToggleComplete,
                label: if *checked {
                    "Mark Incomplete".to_owned()
                } else {
                    "Mark Complete".to_owned()
                },
                enabled: true,
            },
            ContextAction {
                id: ContextActionId::TaskConvertToBullet,
                label: "Convert to Bullet List".to_owned(),
                enabled: true,
            },
            ContextAction {
                id: ContextActionId::TaskDelete,
                label: "Delete Task Item".to_owned(),
                enabled: true,
            },
        ],
        SemanticContext::CodeFence { language, .. } => vec![
            ContextAction {
                id: ContextActionId::CodeCopy,
                label: "Copy Code Block".to_owned(),
                enabled: true,
            },
            ContextAction {
                id: ContextActionId::CodeChangeLanguage(
                    language.as_deref().unwrap_or("rust").to_owned(),
                ),
                label: "Change Language".to_owned(),
                enabled: true,
            },
            ContextAction {
                id: ContextActionId::CodeFormatFence,
                label: "Format Code Block".to_owned(),
                enabled: true,
            },
        ],
        SemanticContext::PlainText => vec![
            ContextAction {
                id: ContextActionId::TextCut,
                label: "Cut".to_owned(),
                enabled: true,
            },
            ContextAction {
                id: ContextActionId::TextCopy,
                label: "Copy".to_owned(),
                enabled: true,
            },
            ContextAction {
                id: ContextActionId::TextPaste,
                label: "Paste".to_owned(),
                enabled: true,
            },
        ],
    }
}

impl ContextMenu {
    /// Attempt to open a context menu at `click_pos`.
    ///
    /// # Errors
    /// Returns `ContextMenuError::HigherPriorityModalActive` if a modal with higher priority is active.
    pub fn open(
        click_pos: (usize, usize),
        context: SemanticContext,
        cell_target: CellTarget,
        viewport: (u16, u16), // (columns, rows)
        current_revision: BufferRevision,
        projection_revision: BufferRevision,
        has_higher_priority_modal: bool,
    ) -> Result<Self, ContextMenuError> {
        // F-010-STA-01: While a modal with higher priority is active, the system shall not open the context menu.
        if has_higher_priority_modal {
            return Err(ContextMenuError::HigherPriorityModalActive);
        }

        // F-010-UNW-01: If click maps to stale projection, re-resolve after bounded projection refresh
        let effective_revision = if projection_revision < current_revision {
            current_revision
        } else {
            projection_revision
        };

        // F-010-EVT-01: Construct contextual action list based on resolved semantic target
        let actions = actions_for_context(&context);

        // Calculate size
        let max_label_len = actions.iter().map(|a| a.label.len()).max().unwrap_or(10);
        let width = max_label_len.max(18) + 4; // padding & border
        let height = actions.len() + 2; // top/bottom border

        // Scenario: Menu at bottom-right viewport edge
        // Clamping ensures the entire menu remains strictly on-screen within viewport bounds
        let (click_row, click_col) = click_pos;
        let vp_cols = viewport.0 as usize;
        let vp_rows = viewport.1 as usize;

        let display_row = if click_row + height > vp_rows {
            vp_rows.saturating_sub(height)
        } else {
            click_row
        };

        let display_col = if click_col + width > vp_cols {
            vp_cols.saturating_sub(width)
        } else {
            click_col
        };

        Ok(Self {
            click_position: click_pos,
            display_position: (display_row, display_col),
            size: (width, height),
            context,
            actions,
            selected_index: 0,
            revision: effective_revision,
            cell_target,
        })
    }

    /// Move selection to next action.
    pub fn select_next(&mut self) {
        if !self.actions.is_empty() {
            self.selected_index = (self.selected_index + 1) % self.actions.len();
        }
    }

    /// Move selection to previous action.
    pub fn select_prev(&mut self) {
        if !self.actions.is_empty() {
            self.selected_index = if self.selected_index == 0 {
                self.actions.len() - 1
            } else {
                self.selected_index - 1
            };
        }
    }

    /// Move selection to the first action.
    pub fn select_first(&mut self) {
        if !self.actions.is_empty() {
            self.selected_index = 0;
        }
    }

    /// Move selection to the last action.
    pub fn select_last(&mut self) {
        if !self.actions.is_empty() {
            self.selected_index = self.actions.len() - 1;
        }
    }

    /// Returns the currently highlighted action.
    #[must_use]
    pub fn selected_action(&self) -> Option<&ContextAction> {
        self.actions.get(self.selected_index)
    }

    /// Selects the current action for execution.
    #[must_use]
    pub fn execute_selected(&self) -> Option<ContextActionId> {
        self.selected_action()
            .filter(|a| a.enabled)
            .map(|a| a.id.clone())
    }
}

/// Resolves the semantic context at a given line from the document text.
#[must_use]
pub fn resolve_semantic_context_at(source: &str, line_idx: usize) -> SemanticContext {
    let lines: Vec<&str> = source.lines().collect();
    if line_idx >= lines.len() {
        return SemanticContext::PlainText;
    }
    let line = lines[line_idx].trim();

    // Check code fence: starts with ``` or ~~~
    if line.starts_with("```") || line.starts_with("~~~") {
        let lang = line.trim_start_matches('`').trim_start_matches('~').trim();
        let language = if lang.is_empty() {
            None
        } else {
            Some(lang.to_string())
        };
        return SemanticContext::CodeFence {
            language,
            line: line_idx,
        };
    }

    // Check if inside a code fence block
    let mut in_fence = false;
    let mut fence_lang = None;
    for (idx, l) in lines.iter().enumerate().take(line_idx + 1) {
        let trimmed = l.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            if in_fence {
                in_fence = false;
                fence_lang = None;
            } else {
                in_fence = true;
                let lang = trimmed
                    .trim_start_matches('`')
                    .trim_start_matches('~')
                    .trim();
                fence_lang = if lang.is_empty() {
                    None
                } else {
                    Some(lang.to_string())
                };
            }
        }
        if idx == line_idx && in_fence {
            return SemanticContext::CodeFence {
                language: fence_lang,
                line: line_idx,
            };
        }
    }

    // Check task item: "- [ ]", "- [x]", "* [ ]", "* [x]"
    if line.starts_with("- [ ]") || line.starts_with("* [ ]") {
        return SemanticContext::TaskItem {
            line: line_idx,
            checked: false,
        };
    }
    if line.starts_with("- [x]")
        || line.starts_with("- [X]")
        || line.starts_with("* [x]")
        || line.starts_with("* [X]")
    {
        return SemanticContext::TaskItem {
            line: line_idx,
            checked: true,
        };
    }

    // Check table: starts and ends with '|'
    if line.starts_with('|') && line.ends_with('|') {
        return SemanticContext::TableCell {
            row: line_idx,
            col: 0,
        };
    }

    SemanticContext::PlainText
}

/// Builds a deterministic semantic transaction for an executed context action.
pub fn build_semantic_transaction(
    doc: &DocumentState,
    anchors: &mut AnchorTable,
    action: &ContextActionId,
    context: &SemanticContext,
) -> Option<Transaction> {
    let raw_bytes = doc.rope().to_bytes();
    let text = String::from_utf8_lossy(&raw_bytes);
    let lines: Vec<&str> = text.lines().collect();

    match (action, context) {
        (ContextActionId::TaskToggleComplete, SemanticContext::TaskItem { line, checked }) => {
            if *line >= lines.len() {
                return None;
            }
            let mut offset = 0;
            for l in lines.iter().take(*line) {
                offset += l.len() + 1; // + newline
            }
            let target_line = lines[*line];
            let check_pat = if *checked { "[x]" } else { "[ ]" };
            let pos_in_line = target_line.find(check_pat)?;
            let replace_pos = offset + pos_in_line;
            let replacement = if *checked { "[ ]" } else { "[x]" };

            let start_id = AnchorId(format!("ctx_task_s_{}", doc.revision().get()));
            let end_id = AnchorId(format!("ctx_task_e_{}", doc.revision().get()));
            anchors.insert_anchor(Anchor {
                id: start_id.clone(),
                affinity: Affinity::Before,
                position: LogicalPosition::ByteOffset(replace_pos),
            });
            anchors.insert_anchor(Anchor {
                id: end_id.clone(),
                affinity: Affinity::After,
                position: LogicalPosition::ByteOffset(replace_pos + check_pat.len()),
            });

            Some(Transaction {
                id: TransactionId(format!("ctx-tx-{}", doc.revision().get())),
                origin: MutationOrigin::HumanCommand,
                base_revision: doc.revision(),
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
                    text: replacement.to_owned(),
                }],
                metadata: TransactionMetadata::default(),
            })
        }
        (
            ContextActionId::CodeChangeLanguage(new_lang),
            SemanticContext::CodeFence { line, .. },
        ) => {
            if *line >= lines.len() {
                return None;
            }
            let mut offset = 0;
            for l in lines.iter().take(*line) {
                offset += l.len() + 1;
            }
            let target_line = lines[*line];
            let new_line = format!("```{new_lang}");

            let start_id = AnchorId(format!("ctx_code_s_{}", doc.revision().get()));
            let end_id = AnchorId(format!("ctx_code_e_{}", doc.revision().get()));
            anchors.insert_anchor(Anchor {
                id: start_id.clone(),
                affinity: Affinity::Before,
                position: LogicalPosition::ByteOffset(offset),
            });
            anchors.insert_anchor(Anchor {
                id: end_id.clone(),
                affinity: Affinity::After,
                position: LogicalPosition::ByteOffset(offset + target_line.len()),
            });

            Some(Transaction {
                id: TransactionId(format!("ctx-tx-{}", doc.revision().get())),
                origin: MutationOrigin::HumanCommand,
                base_revision: doc.revision(),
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
                    text: new_line,
                }],
                metadata: TransactionMetadata::default(),
            })
        }
        _ => None,
    }
}
