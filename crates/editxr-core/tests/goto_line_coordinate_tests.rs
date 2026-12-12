//! Issue-local B13-01 witnesses for the existing public Go To byte-coordinate API.
//! These are already-green library controls, not evidence of a binary input route.

use editxr_core::find_replace::validate_goto;
use editxr_document::{DocumentRope, DocumentState};

fn assert_literal_rows_preserve_state(source: &str, offsets: &[usize]) {
    let doc = DocumentState::new(DocumentRope::from_bytes(source.as_bytes()).unwrap());
    let before_bytes = doc.rope().to_bytes();
    let before_revision = doc.revision();
    assert_eq!(doc.rope().len_lines(), offsets.len(), "fixture {source:?}");
    for (row, &offset) in offsets.iter().enumerate() {
        assert_eq!(
            validate_goto(doc.rope(), row + 1),
            Some(offset),
            "literal byte start of row {} in {source:?}",
            row + 1
        );
        assert_eq!(doc.rope().to_bytes(), before_bytes);
        assert_eq!(doc.revision(), before_revision);
    }
    for invalid_row in [0, offsets.len() + 1, usize::MAX] {
        assert_eq!(
            validate_goto(doc.rope(), invalid_row),
            None,
            "invalid row {invalid_row} in {source:?}"
        );
        assert_eq!(doc.rope().to_bytes(), before_bytes);
        assert_eq!(doc.revision(), before_revision);
    }
}

// mutant: returning scalar-character offsets instead of source bytes fails row 2's literal 9.
// traceability: untraced - B13-01-01/03 issue-local Go To byte-offset witness; no new UI reach (EX-253).
#[test]
fn goto_multibyte_lf_rows_return_literal_byte_offsets_without_mutation() {
    // 4-byte emoji + ASCII e + 2-byte combining accent + CRLF = 9 bytes;
    // two CJK characters + LF = 7 more; the ZWJ emoji + LF = 12 more.
    assert_literal_rows_preserve_state("🙂e\u{301}\r\n漢字\n👩\u{200d}💻\n", &[0, 9, 16, 28]);
}

// mutant: counting CR as another delimiter fails the CRLF row start (3, not 2).
// traceability: untraced - B13-01-02/03 issue-local LF-only Go To row policy witness (EX-253).
#[test]
fn goto_crlf_and_unicode_separators_keep_lf_only_rows_without_mutation() {
    let cases: &[(&str, &[usize])] = &[
        ("A\r\nB\r\n", &[0, 3, 6]),
        ("A\rB\nC", &[0, 4]),
        ("a\u{2028}b\u{2029}c\nz", &[0, 10]),
        ("\r", &[0]),
        ("\u{2028}\u{2029}", &[0]),
        ("é\r\n🙂", &[0, 4]),
    ];
    for &(source, offsets) in cases {
        assert_literal_rows_preserve_state(source, offsets);
    }
}

// mutant: rejecting the final empty row fails the literal row 2 of a single LF.
// traceability: untraced - B13-01-02/03 issue-local empty/final/consecutive Go To row bounds witness (EX-253).
#[test]
fn goto_empty_final_and_consecutive_lf_rows_are_valid_without_mutation() {
    let cases: &[(&str, &[usize])] = &[
        ("", &[0]),
        ("\n", &[0, 1]),
        ("\n\n", &[0, 1, 2]),
        ("a\n\nb\n", &[0, 2, 3, 5]),
        ("x\n\n", &[0, 2, 3]),
        ("🙂\n", &[0, 5]),
        ("\r\n\r\n", &[0, 2, 4]),
    ];
    for &(source, offsets) in cases {
        assert_literal_rows_preserve_state(source, offsets);
    }
}
