//! Forward Tab / Shift+Tab navigation and Enter-from-final-cell row append in a
//! pipe-table body: source byte positions via [`TableModel::next_cell`],
//! [`TableModel::prev_cell`], and the shared [`split_row`] cell ranges
//! (F-009-EVT-01, F-009-EVT-02).

use crate::tables::{split_row, CellCoord, TableModel};

/// The first content byte of the next body cell after `(line_in_block, byte_col)`.
///
/// `block_lines` is the contiguous table block (header, delimiter, body rows).
/// `line_in_block` is an index into `block_lines`. Navigation applies only when
/// that line is a body row (index ≥ 2) and the byte lies in a cell of that row.
/// Returns `None` for invalid blocks, header/delimiter rows, non-body targets,
/// or the last cell in the table.
#[must_use]
pub fn next_body_cell_in_block(
    block_lines: &[&str],
    line_in_block: usize,
    byte_col: usize,
) -> Option<(usize, usize)> {
    if line_in_block < 2 || line_in_block >= block_lines.len() {
        return None;
    }
    let block = block_lines.join("\n");
    let model = TableModel::parse(&block)?;
    let body_row = line_in_block - 2;
    let line = block_lines[line_in_block];
    let row = split_row(line)?;
    if row.cells.len() != model.num_cols() {
        return None;
    }
    let col = cell_at_byte(line, &row, byte_col)?;
    let next = model.next_cell(CellCoord { row: body_row, col })?;
    let target_line = 2 + next.row;
    let target_line_text = block_lines.get(target_line)?;
    let target_row = split_row(target_line_text)?;
    if next.col >= target_row.cells.len() {
        return None;
    }
    let range = target_row.trimmed(target_line_text, next.col);
    Some((target_line, range.start))
}

/// The first content byte of the previous body cell before `(line_in_block, byte_col)`.
///
/// `block_lines` is the contiguous table block (header, delimiter, body rows).
/// `line_in_block` is an index into `block_lines`. Navigation applies only when
/// that line is a body row (index ≥ 2) and the byte lies in a cell of that row.
/// Returns `None` for invalid blocks, header/delimiter rows, non-body targets,
/// or the first body cell of the first body row.
#[must_use]
pub fn prev_body_cell_in_block(
    block_lines: &[&str],
    line_in_block: usize,
    byte_col: usize,
) -> Option<(usize, usize)> {
    if line_in_block < 2 || line_in_block >= block_lines.len() {
        return None;
    }
    let block = block_lines.join("\n");
    let model = TableModel::parse(&block)?;
    let body_row = line_in_block - 2;
    let line = block_lines[line_in_block];
    let row = split_row(line)?;
    if row.cells.len() != model.num_cols() {
        return None;
    }
    let col = cell_at_byte(line, &row, byte_col)?;
    let prev = model.prev_cell(CellCoord { row: body_row, col })?;
    let target_line = 2 + prev.row;
    let target_line_text = block_lines.get(target_line)?;
    let target_row = split_row(target_line_text)?;
    if prev.col >= target_row.cells.len() {
        return None;
    }
    let range = target_row.trimmed(target_line_text, prev.col);
    Some((target_line, range.start))
}

/// Appends one empty body row when Enter is pressed in the terminal table cell.
///
/// Returns the serialized block lines, the target line index inside the block,
/// and the first content byte of the new row's first cell. `None` when the caret
/// is not in the last body cell, the block is invalid, or the row is not body.
#[must_use]
pub fn append_row_from_final_cell_in_block(
    block_lines: &[&str],
    line_in_block: usize,
    byte_col: usize,
) -> Option<(Vec<String>, usize, usize)> {
    if line_in_block < 2 || line_in_block >= block_lines.len() {
        return None;
    }
    let block = block_lines.join("\n");
    let mut model = TableModel::parse(&block)?;
    let body_row = line_in_block - 2;
    let line = block_lines[line_in_block];
    let row = split_row(line)?;
    if row.cells.len() != model.num_cols() {
        return None;
    }
    let col = cell_at_byte(line, &row, byte_col)?;
    let coord = CellCoord { row: body_row, col };
    if model.next_cell(coord).is_some() {
        return None;
    }
    let new_coord = model.append_row();
    let appended = model
        .serialize()
        .lines()
        .map(str::trim_end)
        .rfind(|line| !line.is_empty())?
        .to_string();
    let mut new_lines: Vec<String> = block_lines.iter().map(ToString::to_string).collect();
    new_lines.push(appended);
    let target_line = new_lines.len() - 1;
    let target_line_text = new_lines.get(target_line)?;
    let target_row = split_row(target_line_text)?;
    if new_coord.col >= target_row.cells.len() {
        return None;
    }
    let range = target_row.trimmed(target_line_text, new_coord.col);
    Some((new_lines, target_line, range.start))
}

fn cell_at_byte(line: &str, row: &crate::tables::SplitRow, byte_col: usize) -> Option<usize> {
    for (index, raw) in row.cells.iter().enumerate() {
        if raw.contains(&byte_col) {
            return Some(index);
        }
    }
    (0..row.cells.len()).find(|&index| {
        let trimmed = row.trimmed(line, index);
        trimmed.contains(&byte_col) || (trimmed.is_empty() && byte_col == row.cells[index].start)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block<'a>(lines: &'a [&'a str]) -> Vec<&'a str> {
        lines.to_vec()
    }

    // traceability: F-009-EVT-01
    #[test]
    fn tab_advances_to_next_body_cell_byte() {
        let lines = block(&["| Key | Value |", "| --- | --- |", "| a | b |", "| c | d |"]);
        let (line, col) = next_body_cell_in_block(&lines, 2, 3).expect("a -> b");
        assert_eq!(line, 2);
        assert_eq!(&lines[line][col..=col], "b");
    }

    // traceability: F-009-EVT-01
    #[test]
    fn tab_wraps_to_next_row_first_cell() {
        let lines = block(&["| Key | Value |", "| --- | --- |", "| a | b |", "| c | d |"]);
        let b_col = lines[2].find('b').expect("b");
        let (line, col) = next_body_cell_in_block(&lines, 2, b_col).expect("b -> c");
        assert_eq!(line, 3);
        assert_eq!(&lines[line][col..=col], "c");
    }
}
