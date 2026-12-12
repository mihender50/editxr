//! Canonical table edits and body-cell keyboard navigation (F-009, issues #246/#253).

use editxr_core::markdown_projection::{LineKind, TableRow};
use editxr_core::table_navigation::{
    append_row_from_final_cell_in_block, next_body_cell_in_block, prev_body_cell_in_block,
};
use editxr_core::tables::{split_row, TableModel};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRange, AnchorRef, EditOp, LogicalPosition, MutationOrigin,
    Transaction, TransactionId, TransactionMetadata,
};

use super::EditorApp;

impl EditorApp {
    /// Moves the byte caret to the next body cell when Tab is pressed in a table.
    pub(super) fn try_tab_forward_table_cell(&mut self) -> bool {
        if self.raw_view {
            return false;
        }
        // GFM table rows always contain `|`. Skip the projection scan on ordinary
        // lines so Enter/Tab handling stays off the hot path (A-LN3 gutter repaint).
        if !self.current_line_content().contains('|') {
            return false;
        }
        self.refresh_projection();
        let row = self.cursor_row;
        let Some(projection) = self.projection_ref() else {
            return false;
        };
        let LineKind::Table {
            id,
            row: TableRow::Body,
        } = projection.kind(row)
        else {
            return false;
        };
        let Some((start, end)) = self.table_block_line_range(row, id) else {
            return false;
        };
        let block_storage: Vec<String> = (start..end)
            .filter_map(|i| self.editor_state.document.rope().line_to_string(i))
            .map(|mut line| {
                while line.ends_with('\n') || line.ends_with('\r') {
                    line.pop();
                }
                line
            })
            .collect();
        let block_lines: Vec<&str> = block_storage.iter().map(String::as_str).collect();
        let line_in_block = row - start;
        let Some((target_in_block, byte_col)) =
            next_body_cell_in_block(&block_lines, line_in_block, self.cursor_col)
        else {
            return false;
        };
        self.cursor_row = start + target_in_block;
        self.cursor_col = byte_col;
        self.clamp_cursor();
        true
    }

    /// Moves the byte caret to the previous body cell when Shift+Tab is pressed in a table.
    pub(super) fn try_shift_tab_previous_table_cell(&mut self) -> bool {
        if self.raw_view {
            return false;
        }
        if !self.current_line_content().contains('|') {
            return false;
        }
        self.refresh_projection();
        let row = self.cursor_row;
        let Some(projection) = self.projection_ref() else {
            return false;
        };
        let LineKind::Table {
            id,
            row: TableRow::Body,
        } = projection.kind(row)
        else {
            return false;
        };
        let Some((start, end)) = self.table_block_line_range(row, id) else {
            return false;
        };
        let block_storage: Vec<String> = (start..end)
            .filter_map(|i| self.editor_state.document.rope().line_to_string(i))
            .map(|mut line| {
                while line.ends_with('\n') || line.ends_with('\r') {
                    line.pop();
                }
                line
            })
            .collect();
        let block_lines: Vec<&str> = block_storage.iter().map(String::as_str).collect();
        let line_in_block = row - start;
        let Some((target_in_block, byte_col)) =
            prev_body_cell_in_block(&block_lines, line_in_block, self.cursor_col)
        else {
            return false;
        };
        self.cursor_row = start + target_in_block;
        self.cursor_col = byte_col;
        self.clamp_cursor();
        true
    }

    /// Appends one table body row when Enter is pressed in the terminal cell.
    pub(super) fn try_enter_append_table_row(&mut self) -> bool {
        if self.raw_view || self.readonly || self.modal_owns_input() {
            return false;
        }
        if self.selection_range().is_some() {
            return false;
        }
        if !self.current_line_content().contains('|') {
            return false;
        }
        self.refresh_projection();
        let row = self.cursor_row;
        let Some(projection) = self.projection_ref() else {
            return false;
        };
        let LineKind::Table {
            id,
            row: TableRow::Body,
        } = projection.kind(row)
        else {
            return false;
        };
        let Some((start, end)) = self.table_block_line_range(row, id) else {
            return false;
        };
        let block_storage: Vec<String> = (start..end)
            .filter_map(|i| self.editor_state.document.rope().line_to_string(i))
            .map(|mut line| {
                while line.ends_with('\n') || line.ends_with('\r') {
                    line.pop();
                }
                line
            })
            .collect();
        let block_lines: Vec<&str> = block_storage.iter().map(String::as_str).collect();
        let line_in_block = row - start;
        let Some((new_lines, target_in_block, byte_col)) =
            append_row_from_final_cell_in_block(&block_lines, line_in_block, self.cursor_col)
        else {
            return false;
        };
        let rope = self.editor_state.document.rope();
        let start_byte = rope.byte_of_row(start);
        let end_byte = rope.byte_of_row(end);
        // `byte_of_row(end)` is the start of the row after the table, so the replaced
        // range includes the newline terminating the last table row. Preserve it.
        let mut new_text = new_lines.join("\n");
        if end < rope.len_lines() {
            new_text.push('\n');
        }
        let revision = self.editor_state.document.revision();
        let start_id = AnchorId("table-append-start".to_owned());
        let end_id = AnchorId("table-append-end".to_owned());
        let anchors = vec![
            Anchor {
                id: start_id.clone(),
                affinity: Affinity::Before,
                position: LogicalPosition::ByteOffset(start_byte),
            },
            Anchor {
                id: end_id.clone(),
                affinity: Affinity::Before,
                position: LogicalPosition::ByteOffset(end_byte),
            },
        ];
        let tx = Transaction {
            id: TransactionId(format!("table-append-{}", revision.get())),
            origin: MutationOrigin::HumanInput,
            base_revision: revision,
            ops: vec![EditOp::ReplaceRange {
                range: AnchorRange {
                    start: AnchorRef {
                        anchor_id: start_id,
                        affinity: Affinity::Before,
                    },
                    end: AnchorRef {
                        anchor_id: end_id,
                        affinity: Affinity::Before,
                    },
                },
                text: new_text,
            }],
            metadata: TransactionMetadata::default(),
        };
        if !self.commit_semantic_edit(tx, anchors) {
            return false;
        }
        self.cursor_row = start + target_in_block;
        self.cursor_col = byte_col;
        self.clamp_cursor();
        self.notification = None;
        true
    }

    /// Inserts a blank column after the caret cell in the current projected table.
    pub(super) fn try_insert_table_column(&mut self) -> bool {
        if self.raw_view || self.readonly || self.modal_owns_input() {
            return false;
        }
        self.refresh_projection();
        let row = self.cursor_row;
        let Some(projection) = self.projection_ref() else {
            return false;
        };
        let LineKind::Table { id, .. } = projection.kind(row) else {
            return false;
        };
        let Some((start, end)) = self.table_block_line_range(row, id) else {
            return false;
        };
        // LIMIT: collect only the current table block, retaining its exact line endings.
        let Some(lines) = (start..end)
            .map(|line| self.editor_state.document.rope().line_to_string(line))
            .collect::<Option<Vec<_>>>()
        else {
            return false;
        };
        let Some(text) = column_insertion_text(&lines, row - start, self.cursor_col) else {
            return false;
        };
        let rope = self.editor_state.document.rope();
        let start_byte = rope.byte_of_row(start);
        // byte_of_row clamps past EOF to the last row's start. Count the retained
        // table bytes so a final row without a newline is replaced exactly once.
        let end_byte = start_byte + lines.iter().map(String::len).sum::<usize>();
        let revision = self.editor_state.document.revision();
        let start_id = AnchorId("table-column-start".to_owned());
        let end_id = AnchorId("table-column-end".to_owned());
        let anchors = vec![
            Anchor {
                id: start_id.clone(),
                affinity: Affinity::Before,
                position: LogicalPosition::ByteOffset(start_byte),
            },
            Anchor {
                id: end_id.clone(),
                affinity: Affinity::Before,
                position: LogicalPosition::ByteOffset(end_byte),
            },
        ];
        let tx = Transaction {
            id: TransactionId(format!("table-column-{}", revision.get())),
            origin: MutationOrigin::HumanInput,
            base_revision: revision,
            ops: vec![EditOp::ReplaceRange {
                range: AnchorRange {
                    start: AnchorRef {
                        anchor_id: start_id,
                        affinity: Affinity::Before,
                    },
                    end: AnchorRef {
                        anchor_id: end_id,
                        affinity: Affinity::Before,
                    },
                },
                text,
            }],
            metadata: TransactionMetadata::default(),
        };
        if !self.commit_semantic_edit(tx, anchors) {
            return false;
        }
        // Inserts are to the right of this cell: its original byte caret stays valid.
        self.goal_screen_col = None;
        self.selection_anchor_row = None;
        self.selection_anchor_col = None;
        self.engage_caret();
        self.notification = None;
        true
    }

    fn table_block_line_range(&self, at_row: usize, id: u32) -> Option<(usize, usize)> {
        let projection = self.projection_ref()?;
        let count = self.line_count();
        let mut start = at_row;
        while start > 0 {
            match projection.kind(start - 1) {
                LineKind::Table { id: prev, .. } if prev == id => start -= 1,
                _ => break,
            }
        }
        let mut end = at_row + 1;
        while end < count {
            match projection.kind(end) {
                LineKind::Table { id: next, .. } if next == id => end += 1,
                _ => break,
            }
        }
        Some((start, end))
    }
}

/// Prepare the whole edit before committing; retain original cell bytes and padding.
fn column_insertion_text(lines: &[String], caret_line: usize, byte_col: usize) -> Option<String> {
    let mut expected = TableModel::parse(&lines.concat())?;
    let current = lines.get(caret_line)?.trim_end_matches(['\r', '\n']);
    if !current.is_char_boundary(byte_col) {
        return None;
    }
    let cells = split_row(current)?;
    let column = cells.cells.iter().position(|range| {
        range.contains(&byte_col) || (range.is_empty() && byte_col == range.start)
    })?;
    let mut text = String::new();
    // LIMIT: add one fixed cell to each existing row; no other block is serialized.
    for (index, line) in lines.iter().enumerate() {
        let row = split_row(line.trim_end_matches(['\r', '\n']))?;
        let end = row.cells.get(column)?.end;
        let insertion = match (
            index == 1,
            column + 1 == expected.num_cols() && !row.trailing_pipe,
        ) {
            (true, true) => " | --- |",
            (true, false) => "| --- ",
            (false, true) => " |  |",
            (false, false) => "| ",
        };
        let mut changed = line.clone();
        changed.insert_str(end, insertion);
        text.push_str(&changed);
    }
    // The model is a validation oracle, never canonical state. Refuse before mutation
    // if source splicing changed an existing value or failed to add one empty column.
    expected.insert_column(column + 1, "");
    let actual = TableModel::parse(&text)?;
    (actual.headers == expected.headers
        && actual.alignments == expected.alignments
        && actual.rows == expected.rows)
        .then_some(text)
}
