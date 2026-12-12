//! Positive ASCII-decimal blame header boundaries (BHD-01..03, editxr#667).

use editxr_core::git::blame::{parse_porcelain_blame_checked, BlameParseError, BlameTooltip};

const OID: &str = "4827104b281f9a2e6e30b14c382b68c92f4e9188";

fn record(oid: &str, original: &str, final_line: &str, count: &str) -> String {
    format!("{oid} {original} {final_line} {count}\nauthor Ann\nauthor-mail <a@example.com>\nauthor-time -1\nsummary subject\nfilename f.md\n\tbody\n")
}

// traceability: untraced - BHD-01 header coordinate refusal boundary (editxr#667)
// mutant: M1_PARSE_ONLY or M2_ALLOW_ZERO restores malformed attribution.
#[test]
fn bhd_01_nondecimal_and_zero_refused() {
    let mut cases = Vec::new();
    for field in 0..3 {
        for bad in ["+1", "-1", "", "１", "١", "1\t", "1\u{a0}", "1_0", "1.0"] {
            let mut fields = ["1", "1", "1"];
            fields[field] = bad;
            cases.push((record(OID, fields[0], fields[1], fields[2]), 1));
        }
    }
    cases.extend([
        (record(OID, "0", "1", "1"), 1),
        (record(OID, "1", "0", "1"), 0),
        (record(OID, "1", "0", "1"), 1),
        (record(OID, "1", "1", "1"), 0),
        (record(OID, "00", "01", "01"), 1),
    ]);
    let mut violations = Vec::new();
    for (input, target) in cases {
        let before = input.clone();
        let actual = parse_porcelain_blame_checked(&input, target, 40);
        if actual != Err(BlameParseError::BadHeader) {
            violations.push(format!(
                "{:?} target={target}: {actual:?}",
                input.lines().next()
            ));
        }
        assert_eq!(input, before, "owned input must remain unchanged");
    }
    assert_eq!(violations, Vec::<String>::new(), "expected exact BadHeader");
}

// traceability: untraced - BHD-01/BHD-03 full tooltip, numeric boundaries and OID precedence (editxr#667)
// mutant: M3_REJECT_LEADING_ZERO rejects a compatible complete tooltip.
#[test]
fn bhd_02_valid_and_precedence() {
    for oid in [OID.to_owned(), "a".repeat(64)] {
        for (original, final_line, count, target) in [
            ("1".to_owned(), "1".to_owned(), "1", 1),
            ("0007".to_owned(), "0003".to_owned(), "0001", 3),
            (
                usize::MAX.to_string(),
                usize::MAX.to_string(),
                "1",
                usize::MAX,
            ),
        ] {
            let input = record(&oid, &original, &final_line, count);
            let before = input.clone();
            assert_eq!(
                parse_porcelain_blame_checked(&input, target, oid.len()),
                Ok(BlameTooltip {
                    line_number: target,
                    commit_hash: oid.clone(),
                    author: "Ann".to_owned(),
                    author_mail: Some("a@example.com".to_owned()),
                    timestamp: -1,
                    summary: "subject".to_owned(),
                }),
                "complete tooltip for {original} {final_line} {count}"
            );
            assert_eq!(input, before);
        }
    }
    assert_eq!(
        parse_porcelain_blame_checked(&record(OID, "1", "2", "1"), 1, 40),
        Err(BlameParseError::LineMismatch)
    );
    for count in ["0", "2", "0002"] {
        assert_eq!(
            parse_porcelain_blame_checked(&record(OID, "1", "1", count), 1, 40),
            Err(BlameParseError::BadHeader)
        );
    }
    let overflow = format!("{}0", usize::MAX);
    for field in 0..3 {
        let mut fields = ["1", "1", "1"];
        fields[field] = &overflow;
        assert_eq!(
            parse_porcelain_blame_checked(&record(OID, fields[0], fields[1], fields[2]), 1, 40),
            Err(BlameParseError::BadHeader)
        );
    }
    for len in [40, 64] {
        for numeric in [["1", "1", "1"], ["+1", "0", "2"]] {
            assert_eq!(
                parse_porcelain_blame_checked(
                    &record(&"0".repeat(len), numeric[0], numeric[1], numeric[2]),
                    0,
                    len
                ),
                Err(BlameParseError::Uncommitted)
            );
            for invalid_oid in ["g".repeat(len), "A".repeat(len), "a".repeat(len - 1)] {
                assert_eq!(
                    parse_porcelain_blame_checked(
                        &record(&invalid_oid, numeric[0], numeric[1], numeric[2]),
                        0,
                        len
                    ),
                    Err(BlameParseError::BadHeader)
                );
            }
        }
    }
    assert_eq!(
        parse_porcelain_blame_checked("", 0, 40),
        Err(BlameParseError::Empty)
    );
}
