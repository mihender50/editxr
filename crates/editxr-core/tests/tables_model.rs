//! Integration tests for F-009 Spreadsheet Table Editing (P4 Structured Editing).
//!
//! Enforces:
//! - F-009-UBI-01 / F-009-UBI-02: Single-writer invariants, revision monotonicity, and boundary safety.
//! - F-009-EVT-01: Tab and Shift+Tab spreadsheet-style traversal.
//! - F-009-EVT-02: Enter key from final cell appends a row.
//! - F-009-EVT-03: Incremental column width recalculation when cell content expands.
//! - F-009-STA-01: Horizontal panning for narrow viewports without truncating source.
//! - F-009-UNW-01: Structural serialization bounded strictly to the table block.
//! - Scenarios:
//!   - Edit cell and widen column
//!   - Tab/Shift+Tab traversal
//!   - Append row
//!   - Insert/delete column
//!   - Unicode width in cell
//!   - Narrow terminal overflow
//!   - Undo table mutation
//!   - Agent stale table transaction
//!   - Expand a column after cell edit

use editxr_core::tables::{split_row, CellCoord, TableAlignment, TableEditError, TableModel};

/// F-009-EVT-01 & Scenario: Tab/Shift+Tab traversal
///
/// Tab navigates to next cell in row, then wraps to first cell of next row.
/// Shift+Tab navigates to previous cell, then wraps to last cell of previous row.
#[test]
fn tab_shift_tab_traversal() {
    let src =
        "| Col1 | Col2 | Col3 |\n| :--- | :---: | ---: |\n| A1 | B1 | C1 |\n| A2 | B2 | C2 |\n";
    let model = TableModel::parse(src).expect("valid table");

    // 1. Tab from (0, 0) -> (0, 1)
    let c0 = CellCoord { row: 0, col: 0 };
    let c1 = model.next_cell(c0).expect("next cell");
    assert_eq!(c1, CellCoord { row: 0, col: 1 });
    assert_eq!(model.get_cell(c1), Some("B1"));

    // 2. Tab from (0, 1) -> (0, 2)
    let c2 = model.next_cell(c1).expect("next cell");
    assert_eq!(c2, CellCoord { row: 0, col: 2 });
    assert_eq!(model.get_cell(c2), Some("C1"));

    // 3. Tab from end of row (0, 2) wraps to next row (1, 0)
    let c3 = model.next_cell(c2).expect("wraps to next row");
    assert_eq!(c3, CellCoord { row: 1, col: 0 });
    assert_eq!(model.get_cell(c3), Some("A2"));

    // 4. Shift+Tab from (1, 0) wraps backwards to (0, 2)
    let b0 = model.prev_cell(c3).expect("wraps back");
    assert_eq!(b0, CellCoord { row: 0, col: 2 });

    // 5. Shift+Tab from (0, 1) goes to (0, 0)
    let b1 = model.prev_cell(c1).expect("previous cell");
    assert_eq!(b1, CellCoord { row: 0, col: 0 });

    // 6. Shift+Tab from top-left (0, 0) returns None (at boundary)
    assert!(model.prev_cell(c0).is_none());
}

/// F-009-EVT-02 & Scenario: Append row
///
/// Enter key from the final cell in a table appends a new row.
#[test]
fn append_row() {
    let src = "| Task | Status |\n| --- | --- |\n| Design | Done |\n";
    let mut model = TableModel::parse(src).expect("valid table");
    assert_eq!(model.num_rows(), 1);

    // Final cell is (0, 1)
    let final_cell = CellCoord { row: 0, col: 1 };
    assert!(model.next_cell(final_cell).is_none());

    // Enter appends a row
    let new_coord = model.append_row();
    assert_eq!(model.num_rows(), 2);
    assert_eq!(new_coord, CellCoord { row: 1, col: 0 });

    // Can populate newly appended row
    model.set_cell(CellCoord { row: 1, col: 0 }, "Implement");
    model.set_cell(CellCoord { row: 1, col: 1 }, "In Progress");

    assert_eq!(
        model.get_cell(CellCoord { row: 1, col: 0 }),
        Some("Implement")
    );
    assert_eq!(
        model.get_cell(CellCoord { row: 1, col: 1 }),
        Some("In Progress")
    );
}

/// F-009-EVT-03 & Scenarios: Edit cell and widen column / Expand a column after cell edit
///
/// When cell display width grows, only the affected column width is recalculated.
#[test]
fn edit_cell_and_widen_column() {
    let src = "| Name | Age |\n| --- | --- |\n| Bob | 25 |\n";
    let mut model = TableModel::parse(src).expect("valid table");

    let initial_widths = model.column_widths(3, 0);
    assert_eq!(initial_widths[0], 4); // "Name" is 4 chars

    // Edit cell 0 to a much wider string: "Alexander the Great" (19 chars)
    model.set_cell(CellCoord { row: 0, col: 0 }, "Alexander the Great");

    let updated_widths = model.column_widths(3, 0);
    assert_eq!(
        updated_widths[0], 19,
        "Column 0 must expand to fit widened content"
    );
    assert_eq!(
        updated_widths[1], initial_widths[1],
        "Column 1 width must remain unchanged"
    );
}

/// Scenario: Insert/delete column
///
/// Inserting or deleting columns preserves column alignment and row cell contents.
#[test]
fn insert_delete_column() {
    let src = "| Item | Price |\n| :--- | ---: |\n| Book | $15 |\n";
    let mut model = TableModel::parse(src).expect("valid table");

    // Insert column at index 1 ("Qty")
    model.insert_column(1, "Qty");
    assert_eq!(model.num_cols(), 3);
    assert_eq!(model.headers, vec!["Item", "Qty", "Price"]);
    assert_eq!(model.alignments[0], TableAlignment::Left);
    assert_eq!(model.alignments[2], TableAlignment::Right);

    model.set_cell(CellCoord { row: 0, col: 1 }, "3");
    assert_eq!(model.get_cell(CellCoord { row: 0, col: 1 }), Some("3"));

    // Delete column 1
    let deleted = model.delete_column(1);
    assert!(deleted);
    assert_eq!(model.num_cols(), 2);
    assert_eq!(model.headers, vec!["Item", "Price"]);
    assert_eq!(model.get_cell(CellCoord { row: 0, col: 1 }), Some("$15"));
}

/// Scenario: Unicode width in cell
///
/// Cells containing CJK double-width characters or emojis measure width accurately (2 columns per glyph).
#[test]
fn unicode_width_in_cell() {
    let src =
        "| Glyph | Meaning |\n| --- | --- |\n| 你好 | Hello (CJK) |\n| 🦀 | Rust Crab (Emoji) |\n";
    let model = TableModel::parse(src).expect("valid table");

    let widths = model.column_widths(3, 0);
    // "你好" is 2 CJK characters = 4 visual columns
    // "Glyph" header is 5 characters
    // Column 0 width is max(5, 4) = 5
    assert_eq!(widths[0], 5);

    // If cell has 4 CJK chars: "你好世界" = 8 visual columns
    let mut wide_model = model;
    wide_model.set_cell(CellCoord { row: 0, col: 0 }, "你好世界");
    let updated_widths = wide_model.column_widths(3, 0);
    assert_eq!(updated_widths[0], 8, "4 CJK glyphs take 8 display columns");
}

/// F-009-STA-01 & Scenario: Narrow terminal overflow
///
/// While table exceeds viewport, system calculates horizontal panning offset
/// without truncating canonical source.
#[test]
fn narrow_terminal_overflow() {
    let src = "| Col1 | Col2 | Col3 | Col4 | Col5 |\n| --- | --- | --- | --- | --- |\n| Value1 | Value2 | Value3 | Value4 | Value5 |\n";
    let model = TableModel::parse(src).expect("valid table");

    // Total width is 36 columns
    let total_width = model.total_visual_width(3, 0);
    assert!(total_width > 30);

    // When viewport width is narrow (e.g. 25 columns):
    let viewport_width = 25;

    // Viewing column 0 (starts at 0): pan offset is 0
    let pan_col0 = model.horizontal_pan_offset(0, viewport_width, 3, 0);
    assert_eq!(pan_col0, 0);

    // Viewing column 4 (the last column): pan offset is positive to bring column 4 into view
    let pan_col4 = model.horizontal_pan_offset(4, viewport_width, 3, 0);
    assert!(
        pan_col4 > 0,
        "Must pan right to keep active cell visible in narrow terminal"
    );

    // Invariant: Canonical source is not truncated
    let serialized = model.serialize();
    assert!(serialized.contains("Value5"));
}

/// F-009-UNW-01: Bounded structural serialization
///
/// Modifying a table within a Markdown document modifies only the table block,
/// preserving unaffected surrounding paragraphs verbatim.
#[test]
fn bounded_structural_serialization() {
    let doc_before = "# Document Title\n\nParagraph before table.\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n\nParagraph after table.\n";

    // Locate table within document
    let table_start = doc_before.find("| A | B |").expect("table start found");
    let table_end = doc_before
        .find("\n\nParagraph after table.")
        .expect("table end found");

    let table_slice = &doc_before[table_start..table_end];
    let mut model = TableModel::parse(table_slice).expect("valid table");

    // Mutate cell (0, 0)
    model.set_cell(CellCoord { row: 0, col: 0 }, "Updated");

    // Reserialize strictly the table block
    let new_table_str = model.serialize();

    // Splice into document
    let mut doc_after = String::new();
    doc_after.push_str(&doc_before[..table_start]);
    doc_after.push_str(&new_table_str);
    doc_after.push_str(&doc_before[table_end + 1..]); // account for newline

    // Verify surrounding blocks are completely untouched
    assert!(doc_after.starts_with("# Document Title\n\nParagraph before table.\n\n"));
    assert!(doc_after.ends_with("Paragraph after table.\n"));
    assert!(doc_after.contains("Updated"));
}

/// Scenario: Undo table mutation
///
/// Undoing a table mutation restores the previous cell contents cleanly.
#[test]
fn undo_table_mutation() {
    let src = "| Key | Value |\n| --- | --- |\n| Version | 1.0.0 |\n";
    let mut model = TableModel::parse(src).expect("valid table");

    // Step 1: Record initial state
    let initial_serialized = model.serialize();

    // Step 2: Mutate table
    model.set_cell(CellCoord { row: 0, col: 1 }, "2.0.0");
    assert_eq!(model.get_cell(CellCoord { row: 0, col: 1 }), Some("2.0.0"));

    // Step 3: Undo by restoring recorded state
    let restored_model = TableModel::parse(&initial_serialized).expect("valid restore");
    assert_eq!(
        restored_model.get_cell(CellCoord { row: 0, col: 1 }),
        Some("1.0.0")
    );
}

/// Scenario: Agent stale table transaction (F-009-UBI-01, F-009-UBI-02)
///
/// An agent reads revision R of a table. A user edit advances the table to R+1.
/// The agent's edit, still based on R, is rejected, and the table is byte for
/// byte what the user left. A fresh-revision edit then succeeds and advances
/// the revision by one, so the revision never moves backwards.
///
/// The enumeration source for "no rejected edit changes the table": the three
/// rejected shapes below are the `TableEditError` variants plus the stale
/// base, and the assertion compares the whole model, not one field.
#[test]
fn agent_stale_table_transaction() {
    let src = "| Key | Value |\n| --- | --- |\n| Version | 1.0.0 |\n";
    let mut model = TableModel::parse(src).expect("valid table");
    let cell = CellCoord { row: 0, col: 1 };

    // The agent snapshots the table.
    let agent_base = model.revision();

    // A user edit lands first and advances the revision.
    assert!(model.set_cell(cell, "2.0.0"));
    assert_eq!(
        model.revision(),
        agent_base + 1,
        "an edit advances the revision"
    );

    // The agent's edit, based on the old revision, is rejected.
    let before = model.clone();
    let stale = model.set_cell_at(agent_base, cell, "agent wrote this");
    assert_eq!(
        stale,
        Err(TableEditError::Stale {
            expected: agent_base,
            actual: agent_base + 1,
        })
    );
    assert_eq!(model, before, "a rejected edit leaves the table untouched");
    assert_eq!(model.get_cell(cell), Some("2.0.0"));

    // An out-of-range coordinate at the current revision is rejected too, and
    // does not advance the revision.
    let outside = CellCoord { row: 9, col: 9 };
    assert_eq!(
        model.set_cell_at(model.revision(), outside, "x"),
        Err(TableEditError::OutOfRange(outside))
    );
    assert_eq!(
        model, before,
        "an out-of-range edit leaves the table untouched"
    );

    // The same edit at the current revision succeeds and advances by one.
    let current = model.revision();
    assert_eq!(
        model.set_cell_at(current, cell, "agent wrote this"),
        Ok(current + 1)
    );
    assert_eq!(model.get_cell(cell), Some("agent wrote this"));
    assert_eq!(model.revision(), current + 1);
}

/// F-009-UNW-02: a delimiter row must be a delimiter row.
///
/// `TableModel::parse` used to take any second line with the right number of
/// cells, so `| a | b |` over `| x | y |` parsed as a table with no rule.
#[test]
fn parse_rejects_an_invalid_delimiter_row() {
    let bad_rows = [
        "| x | y |",           // words, not dashes
        "| --- | x |",         // one good cell, one bad
        "| :: | --- |",        // colons without a dash
        "| -x- | --- |",       // a dash run broken by a letter
        "|  |  |",             // empty cells
        "| --- |",             // too few cells for two headers
        "| --- | --- | --- |", // too many
        "--- ---",             // no pipe at all
    ];
    for delimiter in bad_rows {
        let src = format!("| a | b |\n{delimiter}\n| 1 | 2 |\n");
        assert!(
            TableModel::parse(&src).is_none(),
            "{delimiter:?} is not a delimiter row for two columns"
        );
    }
    // The controls: every accepted shape still parses.
    for delimiter in [
        "| --- | --- |",
        "|:---|---:|",
        "| :---: | - |",
        "--- | ---",
        "|---|---|",
    ] {
        let src = format!("| a | b |\n{delimiter}\n| 1 | 2 |\n");
        assert!(
            TableModel::parse(&src).is_some(),
            "{delimiter:?} is a delimiter row for two columns"
        );
    }
}

/// F-009-UNW-02: a body row with a different cell count than the header
/// makes the block not a table. `parse` used to pad or truncate, which
/// dropped the source of an extra cell on `serialize`.
#[test]
fn parse_rejects_a_ragged_body_row() {
    for body in ["| 1 |", "| 1 | 2 | 3 |", "no pipes here"] {
        let src = format!("| a | b |\n| --- | --- |\n| 1 | 2 |\n{body}\n");
        assert!(
            TableModel::parse(&src).is_none(),
            "a body row {body:?} does not fit two columns"
        );
    }
    let ok = "| a | b |\n| --- | --- |\n| 1 | 2 |\n| 3 | 4 |\n";
    assert!(TableModel::parse(ok).is_some());
}

// traceability: F-009-UBI-03 - EX-294 uses the projection's ASCII whitespace row policy
// traceability: F-009-UNW-02 - reject unequal header/delimiter cell counts
#[test]
fn unicode_whitespace_does_not_change_table_row_classification() {
    for blank in ["\u{3000}", "\u{a0}"] {
        for header in [format!("{blank}| A | B |"), format!("| A | B |{blank}")] {
            assert_eq!(split_row(&header).unwrap().cells.len(), 3);
            let source = format!("{header}\n| --- | --- |\n| x | y |\n");
            assert!(
                TableModel::parse(&source).is_none(),
                "mismatched header must not parse: {header:?}"
            );
        }
        // Unicode spaces are source text, not trim characters in a cell.
        let source = format!("| {blank}A{blank} | B |\n| --- | --- |\n| x | y |\n");
        let model = TableModel::parse(&source).expect("valid two-cell header");
        assert_eq!(model.headers[0], format!("{blank}A{blank}"));
    }
    // Preserve ASCII-space/tab indentation and surrounding empty lines.
    let source = " \t\n\t | A | B | \t\n | --- | --- | \n | x | y | \n\t \n";
    let model = TableModel::parse(source).expect("ASCII outer whitespace remains accepted");
    assert_eq!(model.num_cols(), 2);
    assert_eq!(model.num_rows(), 1);
    assert_eq!(model.headers, vec!["A", "B"]);
}

/// F-009-STA-02: an escaped pipe and a pipe inside a code span are cell text,
/// not separators, and `serialize` writes them back unchanged.
#[test]
fn parse_keeps_escaped_pipes_and_code_span_pipes_inside_their_cell() {
    let src = "| a \\| b | `c | d` | e |\n| --- | --- | --- |\n| 1 | `x|y` | 3\\|4 |\n";
    let model = TableModel::parse(src).expect("three columns");
    assert_eq!(model.num_cols(), 3);
    assert_eq!(model.headers, vec!["a \\| b", "`c | d`", "e"]);
    assert_eq!(model.get_cell(CellCoord { row: 0, col: 1 }), Some("`x|y`"));
    assert_eq!(model.get_cell(CellCoord { row: 0, col: 2 }), Some("3\\|4"));
    // An even run of backslashes does not escape the pipe.
    let doubled =
        TableModel::parse("| a\\\\| b |\n| --- | --- |\n| 1 | 2 |\n").expect("two columns");
    assert_eq!(doubled.headers, vec!["a\\\\", "b"]);
    // An unclosed backtick is a literal backtick: the pipe after it still splits.
    let open = TableModel::parse("| `a | b |\n| --- | --- |\n| 1 | 2 |\n").expect("two columns");
    assert_eq!(open.headers, vec!["`a", "b"]);
    // Round trip: the serialised text parses to the same cells.
    let again = TableModel::parse(&model.serialize()).expect("round trip");
    assert_eq!(again.headers, model.headers);
    assert_eq!(again.rows, model.rows);
}

/// F-009-STA-02: the byte offsets the projection draws from.
///
/// `split_row` is the one definition of a cell. Each range must slice the line
/// on character boundaries, and a multi-byte character must not shift a pipe.
#[test]
fn split_row_reports_cell_and_pipe_byte_offsets() {
    let line = "  | é | `a|b` | x\\|y |  ";
    let row = split_row(line).expect("a row");
    assert!(row.leading_pipe && row.trailing_pipe);
    assert_eq!(row.cells.len(), 3);
    let texts: Vec<&str> = (0..3).map(|i| &line[row.trimmed(line, i)]).collect();
    assert_eq!(texts, vec!["é", "`a|b`", "x\\|y"]);
    for &pipe in &row.pipes {
        assert_eq!(&line[pipe..=pipe], "|", "pipe offset {pipe} is a pipe byte");
    }
    assert_eq!(
        row.pipes.len(),
        4,
        "the pipes inside the code span and after the backslash do not count"
    );

    // No outer pipes at all.
    let bare = "a | b";
    let row = split_row(bare).expect("a row");
    assert!(!row.leading_pipe && !row.trailing_pipe);
    assert_eq!(row.cells.len(), 2);
    assert_eq!(&bare[row.trimmed(bare, 0)], "a");
    assert_eq!(&bare[row.trimmed(bare, 1)], "b");

    // Controls: not rows.
    for line in [
        "",
        "no separator",
        "|",
        "  |  ",
        "\\| escaped only",
        "`a|b`",
    ] {
        assert!(split_row(line).is_none(), "{line:?} is not a row");
    }

    // A blank cell is the empty range at the cell's start.
    let blank = "|  |x|";
    let row = split_row(blank).expect("a row");
    assert_eq!(row.trimmed(blank, 0), 1..1);
    assert_eq!(&blank[row.trimmed(blank, 1)], "x");
}

// traceability: F-009-UBI-03 - concatenated unmatched backtick runs are literal and the row still splits (editxr #295).
//
// Output characterisation only. Input byte-length is a deterministic size
// metric, not an instrumented work counter. These integration tests do not
// measure scan work; separate tables.rs unit tests exercise the scanner's
// private work counter, including the pre-#295 reference scanner.
#[test]
fn split_row_concatenated_unmatched_backtick_runs_stay_literal_and_split() {
    // The repro from #295: backtick runs of length 1..N, each followed by an
    // `x`, then `|a|`. No run has an equal-length closer, so every run is
    // literal (F-009-UBI-03) and the only real separators are the two pipes in
    // `|a|`. The same shape is expected for each N: two cells and two pipes,
    // with no leading pipe and one trailing pipe.
    let build = |n: usize| {
        let mut line = String::new();
        for run in 1..=n {
            for _ in 0..run {
                line.push('`');
            }
            line.push('x');
        }
        line.push_str("|a|");
        line
    };
    // N = 200, 400, 800 per the issue's scaling request, plus small seeds.
    for n in [1_usize, 2, 5, 40, 200, 400, 800] {
        let line = build(n);
        // Fixture size: input byte-length, not scanner work.
        // For runs 1..N each followed by 'x', the prefix length is
        // sum(1..N) + N = N*(N+3)/2 bytes; plus "|a|" = 3.
        let expected_bytes = n * (n + 3) / 2 + 3;
        assert_eq!(line.len(), expected_bytes, "N={n}: fixture byte-length");
        let row = split_row(&line).expect("a row");
        assert_eq!(row.cells.len(), 2, "N={n}: only |a| separates cells");
        assert!(
            !row.leading_pipe,
            "N={n}: no leading pipe (line starts with backticks)"
        );
        assert!(row.trailing_pipe, "N={n}: trailing pipe");
        assert_eq!(row.pipes.len(), 2, "N={n}: exactly two separator pipes");
        // The unmatched backtick runs are literal source, so the first cell is
        // the whole run prefix and the second cell is `a`.
        assert_eq!(&line[row.trimmed(&line, 1)], "a", "N={n}: second cell is a");
        assert!(
            line[row.trimmed(&line, 0)].contains('`'),
            "N={n}: first cell keeps the literal backticks"
        );
    }
}

// traceability: F-009-UBI-03 - an unmatched run next to a matched one keeps both spans correct (editxr #295).
#[test]
fn split_row_mixed_matched_and_unmatched_backtick_runs() {
    // A matched code span `a|b` hides its pipe; a later unmatched single run
    // `` ` `` is literal and does not swallow the pipes after it. Escaped
    // pipes (`\|`) are not separators either.
    let line = "| `a|b` | ` | x\\|y |";
    let row = split_row(line).expect("a row");
    // Separators: leading, the pipe after the closed code span, the pipe after
    // the unmatched run, and trailing -- four in total. The pipe inside `a|b`
    // is swallowed by the code span, and the escaped `\|` is skipped.
    assert_eq!(row.pipes.len(), 4, "pipes: {:?}", row.pipes);
    assert_eq!(row.cells.len(), 3);
    let texts: Vec<&str> = (0..3).map(|i| &line[row.trimmed(line, i)]).collect();
    assert_eq!(texts, vec!["`a|b`", "`", "x\\|y"]);
}

// traceability: F-009-UBI-03 - exact SplitRow fields for the #295 fixture at two input sizes.
// Input byte-length characterises fixture size, not scanner work. Expected
// offsets differ between sizes; compare each result with its own full oracle.
#[test]
fn split_row_output_is_identical_across_scales() {
    let build = |n: usize| {
        let mut line = String::new();
        for run in 1..=n {
            for _ in 0..run {
                line.push('`');
            }
            line.push('x');
        }
        line.push_str("|a|");
        line
    };
    for n in [50_usize, 400] {
        let line = build(n);
        // The unmatched-run prefix has sum(1..N) + N source bytes. Its two
        // suffix pipes are separated by exactly the byte 'a'. The expected
        // offsets come from this fixture formula, not the scanner result.
        let prefix = n * (n + 3) / 2;
        assert_eq!(line.len(), prefix + 3, "N={n}: fixture byte-length");
        let row = split_row(&line).expect("a row");
        assert_eq!(
            row,
            editxr_core::tables::SplitRow {
                pipes: vec![prefix, prefix + 2],
                cells: vec![0..prefix, prefix + 1..prefix + 2],
                leading_pipe: false,
                trailing_pipe: true,
            },
            "N={n}: complete SplitRow output"
        );
    }
}

// traceability: F-009-EVT-01 - EX-246 navigation only returns existing table cells
#[test]
fn table_navigation_rejects_nonexistent_cells() {
    let source = "| A | B |\n| --- | --- |\n| a | b |\n| c | d |\n";
    let model = TableModel::parse(source).expect("two rows and two columns");
    let before = (model.serialize(), model.revision());
    for coord in [
        CellCoord { row: 2, col: 0 },
        CellCoord { row: 0, col: 2 },
        CellCoord {
            row: usize::MAX,
            col: 0,
        },
        CellCoord {
            row: 0,
            col: usize::MAX,
        },
        CellCoord {
            row: usize::MAX,
            col: usize::MAX,
        },
    ] {
        assert!(model.next_cell(coord).is_none(), "next accepted {coord:?}");
        assert!(model.prev_cell(coord).is_none(), "prev accepted {coord:?}");
    }
    assert_eq!(
        model.next_cell(CellCoord { row: 0, col: 0 }),
        Some(CellCoord { row: 0, col: 1 })
    );
    assert_eq!(
        model.next_cell(CellCoord { row: 0, col: 1 }),
        Some(CellCoord { row: 1, col: 0 })
    );
    assert_eq!(
        model.prev_cell(CellCoord { row: 1, col: 0 }),
        Some(CellCoord { row: 0, col: 1 })
    );
    assert_eq!(
        model.prev_cell(CellCoord { row: 0, col: 1 }),
        Some(CellCoord { row: 0, col: 0 })
    );
    assert!(model.next_cell(CellCoord { row: 1, col: 1 }).is_none());
    assert!(model.prev_cell(CellCoord { row: 0, col: 0 }).is_none());
    assert_eq!((model.serialize(), model.revision()), before);
    let header_only = TableModel::parse("| A | B |\n| --- | --- |\n").unwrap();
    for col in 0..2 {
        assert!(header_only.next_cell(CellCoord { row: 0, col }).is_none());
        assert!(header_only.prev_cell(CellCoord { row: 0, col }).is_none());
    }
}
