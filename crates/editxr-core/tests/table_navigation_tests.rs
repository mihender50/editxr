//! F-009-EVT-01: forward Tab body-cell byte targets via `TableModel::next_cell`.
//! F-009-EVT-02: Enter from final body cell appends one row.

use editxr_core::table_navigation::{
    append_row_from_final_cell_in_block, next_body_cell_in_block, prev_body_cell_in_block,
};

fn block<'a>(lines: &'a [&'a str]) -> Vec<&'a str> {
    lines.to_vec()
}

// traceability: F-009-EVT-01
#[test]
fn table_navigation_utf8_and_combining_mark_targets_content_start() {
    let e_acute = "e\u{0301}";
    let row2 = format!("| 界 | {e_acute} |");
    let owned = [
        "| Key | Value |".to_string(),
        "| --- | --- |".to_string(),
        row2,
        "| next | tail |".to_string(),
    ];
    let lines: Vec<&str> = owned.iter().map(String::as_str).collect();
    let line = lines[2];
    let key_start = line.find('界').expect("界");
    let (next_line, next_col) =
        next_body_cell_in_block(&lines, 2, key_start).expect("first body cell -> second");
    assert_eq!(next_line, 2);
    assert_eq!(&line[next_col..next_col + e_acute.len()], e_acute);
    let value_end = next_col + e_acute.len() - 1;
    let (wrap_line, wrap_col) =
        next_body_cell_in_block(&lines, 2, value_end).expect("wrap to next row");
    assert_eq!(wrap_line, 3);
    assert_eq!(&lines[wrap_line][wrap_col..wrap_col + 4], "next");
}

// traceability: F-009-EVT-01
#[test]
fn table_navigation_pipe_in_code_span_stays_in_one_cell() {
    let lines = block(&["| a | b |", "| --- | --- |", "| `x|y` | z |"]);
    let pipe_in_code = lines[2].find('|').expect("first pipe") + 3;
    let (line, col) = next_body_cell_in_block(&lines, 2, pipe_in_code).expect("code cell -> z");
    assert_eq!(line, 2);
    assert_eq!(&lines[line][col..=col], "z");
}

// traceability: F-009-EVT-01
#[test]
fn table_navigation_empty_cell_and_terminal_reject() {
    let lines = block(&["| a | b |", "| --- | --- |", "|  | last |"]);
    let empty = lines[2].find('|').unwrap() + 1;
    let (line, col) = next_body_cell_in_block(&lines, 2, empty).expect("empty -> last");
    assert_eq!(line, 2);
    assert_eq!(&lines[line][col..col + 4], "last");
    assert!(next_body_cell_in_block(&lines, 2, col + 3).is_none());
}

// traceability: F-009-EVT-01
#[test]
fn table_navigation_zero_width_empty_cell_then_next() {
    let rows = block(&["| a | b | c |", "| --- | --- | --- |", "| a || c |"]);
    let body = rows[2];
    let a_col = body.find('a').expect("a");
    let (body_idx, empty_col) =
        next_body_cell_in_block(&rows, 2, a_col).expect("a -> empty middle");
    assert_eq!(body_idx, 2);
    assert_eq!(empty_col, body.find("||").expect("||") + 1);
    let (body_idx, c_col) = next_body_cell_in_block(&rows, 2, empty_col).expect("empty -> c");
    assert_eq!(body_idx, 2);
    assert_eq!(&rows[body_idx][c_col..=c_col], "c");
}

// traceability: F-009-EVT-02
#[test]
fn enter_from_final_body_cell_appends_one_row_with_escaped_pipes() {
    let lines = block(&[
        "| a \\| b | `c | d` | e |",
        "| --- | --- | --- |",
        "| 1 | `x|y` | 3\\|4 |",
    ]);
    let col = lines[2].rfind('4').expect("3\\|4");
    let (new_lines, _target_line, _byte_col) =
        append_row_from_final_cell_in_block(&lines, 2, col).expect("append from last cell");
    assert_eq!(new_lines.len(), 4);
    assert!(new_lines[3].starts_with("| "));
}

// traceability: F-009-UNW-02
#[test]
fn enter_append_rejects_ragged_body_row_block() {
    let ragged = block(&["| a | b |", "| --- | --- |", "| only |"]);
    assert!(append_row_from_final_cell_in_block(&ragged, 2, 2).is_none());
}

// traceability: F-009-EVT-02
#[test]
fn enter_from_final_body_cell_appends_one_row() {
    let lines = block(&["| Key | Value |", "| --- | --- |", "| a | b |"]);
    let b_col = lines[2].find('b').expect("b");
    let (new_lines, target_line, byte_col) =
        append_row_from_final_cell_in_block(&lines, 2, b_col).expect("append from b");
    assert_eq!(new_lines.len(), 4);
    assert_eq!(target_line, 3);
    assert!(new_lines[3].starts_with("| "));
    assert_eq!(&new_lines[target_line][byte_col..=byte_col], " ");
    let a_col = lines[2].find('a').expect("a");
    assert!(append_row_from_final_cell_in_block(&lines, 2, a_col).is_none());
}

// traceability: F-009-EVT-01
#[test]
fn table_navigation_invalid_and_header_rows_reject() {
    let ragged = block(&["| a | b |", "| --- | --- |", "| only |"]);
    assert!(next_body_cell_in_block(&ragged, 2, 2).is_none());
    let valid = block(&["| a | b |", "| --- | --- |", "| x | y |"]);
    assert!(next_body_cell_in_block(&valid, 0, 2).is_none());
    assert!(next_body_cell_in_block(&valid, 1, 2).is_none());
}

// traceability: untraced - R1057-TSTP-01 core previous body cell within row including UTF-8 combining and code-span pipes; no protected manifest row changed.
// mutant: prev_body_cell_in_block returns the same cell coordinate instead of calling model.prev_cell.
#[test]
fn prev_body_cell_steps_back_within_row_and_handles_utf8_and_code_pipe() {
    let e_acute = "e\u{0301}";
    let row2 = format!("| 界 | {e_acute} | `x|y` |");
    let owned = [
        "| Key | Mid | Code |".to_string(),
        "| --- | --- | --- |".to_string(),
        row2,
    ];
    let lines: Vec<&str> = owned.iter().map(String::as_str).collect();
    let line = lines[2];
    let code_pipe_byte = line.find("`x|y`").expect("code cell") + 2;
    let (mid_line, mid_col) =
        prev_body_cell_in_block(&lines, 2, code_pipe_byte).expect("code cell -> mid cell");
    assert_eq!(mid_line, 2);
    assert_eq!(&line[mid_col..mid_col + e_acute.len()], e_acute);

    let (first_line, first_col) =
        prev_body_cell_in_block(&lines, 2, mid_col + e_acute.len() - 1).expect("mid cell -> first");
    assert_eq!(first_line, 2);
    assert_eq!(&line[first_col..first_col + '界'.len_utf8()], "界");

    let empty_rows = block(&["| a | b | c |", "| --- | --- | --- |", "| a || c |"]);
    let body = empty_rows[2];
    let c_col = body.find('c').expect("c");
    let (empty_line, empty_col) =
        prev_body_cell_in_block(&empty_rows, 2, c_col).expect("c -> empty middle");
    assert_eq!(empty_line, 2);
    assert_eq!(empty_col, body.find("||").expect("||") + 1);
    let (a_line, a_col) =
        prev_body_cell_in_block(&empty_rows, 2, empty_col).expect("empty middle -> a");
    assert_eq!(a_line, 2);
    assert_eq!(&body[a_col..=a_col], "a");
}

// traceability: untraced - R1057-TSTP-02 core previous body cell wraps from first cell of row 2 to last cell of row 1; no protected manifest row changed.
// mutant: prev_body_cell_in_block returns None when col == 0 instead of wrapping to the last cell of the row above.
#[test]
fn prev_body_cell_wraps_from_first_column_to_last_cell_of_row_above() {
    let lines = block(&["| Key | Value |", "| --- | --- |", "| a | b |", "| c | d |"]);
    let c_col = lines[3].find('c').expect("c");
    let (line, col) = prev_body_cell_in_block(&lines, 3, c_col).expect("c -> b on row above");
    assert_eq!(line, 2);
    assert_eq!(&lines[line][col..=col], "b");
}

// traceability: untraced - R1057-TSTP-03 core previous body cell returns None at first body cell, header, delimiter, out-of-bounds, and ragged rows; no protected manifest row changed.
// mutant: prev_body_cell_in_block allows line_in_block < 2 (header or delimiter row) instead of returning None.
#[test]
fn prev_body_cell_rejects_first_body_cell_header_delimiter_and_invalid_blocks() {
    let valid = block(&["| a | b |", "| --- | --- |", "| x | y |"]);
    let x_col = valid[2].find('x').expect("x");
    let max_line = valid.len() - 1;
    assert!(prev_body_cell_in_block(&valid, max_line, x_col).is_none());
    assert!(prev_body_cell_in_block(&valid, 0, 6).is_none());
    assert!(prev_body_cell_in_block(&valid, 1, 8).is_none());
    assert!(prev_body_cell_in_block(&valid, max_line + 1, 2).is_none());

    let ragged = block(&["| a | b |", "| --- | --- |", "| only |"]);
    assert!(prev_body_cell_in_block(&ragged, 2, 2).is_none());
}
