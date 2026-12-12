//! BAR-01..03: single-line blame refuses extra attribution records (editxr#667).

use editxr_core::git::blame::{
    parse_porcelain_blame, parse_porcelain_blame_checked, BlameParseError, BlameTooltip,
};

const OID: &str = "4827104b281f9a2e6e30b14c382b68c92f4e9188";

fn record(oid: &str, content: &str) -> String {
    format!("{oid} 1 10 1\nauthor Alex Rivera\nauthor-mail <admin@example.com>\nauthor-time 1726704000\nsummary fix parser\nfilename src/main.rs\n\t{content}")
}

fn tooltip(oid: &str) -> BlameTooltip {
    BlameTooltip {
        line_number: 10,
        commit_hash: oid.to_owned(),
        author: "Alex Rivera".into(),
        author_mail: Some("admin@example.com".into()),
        timestamp: 1_726_704_000,
        summary: "fix parser".into(),
    }
}

// traceability: untraced - BAR-01 additional attribution is not a single-line result (editxr#667).
// mutant: M1_FIRST_CONTENT_BREAK and M2_TABS_ONLY publish the first of multiple records.
#[test]
fn bar_01_second_record_and_source_are_refused() {
    let mut violations = Vec::new();
    for oid in [OID.to_owned(), "a".repeat(64)] {
        for content in ["", "body 猫 e\u{301}"] {
            for other_oid in [OID.to_owned(), "b".repeat(64), "0".repeat(40)] {
                for fields in ["1 10 1", "8 99 2", "0 0 0", "0001 0010 0001"] {
                    let second_header = format!("{other_oid} {fields}");
                    for tail in [
                        second_header.clone(),
                        format!("{second_header}\n"),
                        format!("{second_header}\nauthor Other\nauthor-time -1\nsummary second\n\tother\n"),
                        format!("ignored tail\n{second_header}\n"),
                    ] {
                        let input = format!("{}\n{tail}", record(&oid, content));
                        let before = input.clone();
                        let actual = parse_porcelain_blame_checked(&input, 10, oid.len());
                        if actual != Err(BlameParseError::BadHeader)
                            || parse_porcelain_blame(&input, 10).is_some()
                        {
                            violations.push(format!("extra header {second_header:?}: {actual:?}"));
                        }
                        assert_eq!(input, before, "owned input must remain unchanged");
                    }
                }
            }
            for tail in ["\t", "\t\n", "\textra source", "unknown tail\n\tmore\n"] {
                for newline in ["\n", "\r\n"] {
                    let input = format!("{}{newline}{tail}", record(&oid, content));
                    let actual = parse_porcelain_blame_checked(&input, 10, oid.len());
                    if actual != Err(BlameParseError::BadHeader)
                        || parse_porcelain_blame(&input, 10).is_some()
                    {
                        violations.push(format!("extra content {tail:?}: {actual:?}"));
                    }
                }
            }
        }
    }
    assert_eq!(
        violations,
        Vec::<String>::new(),
        "BAR-01 requires exact BadHeader and wrapper None"
    );
}

// traceability: untraced - BAR-02/03 retain legacy ignored metadata and exact single-record values (editxr#667).
// mutant: M3_REJECT_METADATA_TAIL rejects the retained trailing spoof sample.
#[test]
fn bar_02_legacy_tail_and_single_record_controls() {
    let legacy = format!("{OID} 1 10 1\nauthor Alex Rivera\nauthor-time 1726704000\nsummary fix parser\nfilename src/main.rs\n\tcode\nauthor TrailingSpoof\nsummary trailing spoof\n");
    let mut expected_legacy = tooltip(OID);
    expected_legacy.author_mail = None;
    assert_eq!(
        parse_porcelain_blame_checked(&legacy, 10, 40),
        Ok(expected_legacy),
        "BAR-02 retains the exact first attribution despite trailing metadata"
    );
    for oid in [OID.to_owned(), "a".repeat(64)] {
        for content in [
            "",
            "code",
            "\tadditional tab INSIDE first content",
            &format!("{OID} 1 10 1"),
        ] {
            for ending in ["", "\n", "\r\n"] {
                let input = format!("{}{ending}", record(&oid, content));
                let before = input.clone();
                assert_eq!(
                    parse_porcelain_blame_checked(&input, 10, oid.len()),
                    Ok(tooltip(&oid))
                );
                assert_eq!(parse_porcelain_blame(&input, 10), Some(tooltip(&oid)));
                assert_eq!(input, before);
                let crlf = input.replace('\n', "\r\n");
                assert_eq!(
                    parse_porcelain_blame_checked(&crlf, 10, oid.len()),
                    Ok(tooltip(&oid))
                );
            }
        }
        let input = format!("{}\nunknown repeated\nunknown repeated\nauthor Other\nauthor Other\nauthor-time invalid\nsummary other\n", record(&oid, "body"));
        assert_eq!(
            parse_porcelain_blame_checked(&input, 10, oid.len()),
            Ok(tooltip(&oid))
        );
        assert_eq!(parse_porcelain_blame(&input, 10), Some(tooltip(&oid)));
    }
}

// traceability: untraced - BAR-03 retained error classes and additional-record BadHeader through both public APIs (editxr#667).
// mutant: M4_WRONG_TAIL_CLASS returns LineMismatch instead of BadHeader for extra records.
#[test]
fn bar_03_existing_error_classes() {
    let valid = record(OID, "body\n");
    for (input, target, error) in [
        (String::new(), 10, BlameParseError::Empty),
        (
            valid.replace(OID, &"0".repeat(40)),
            10,
            BlameParseError::Uncommitted,
        ),
        (valid.clone(), 11, BlameParseError::LineMismatch),
        (
            valid.replace("1 10 1", "+1 10 1"),
            10,
            BlameParseError::BadHeader,
        ),
        (
            valid.replace("1 10 1", "0 10 1"),
            10,
            BlameParseError::BadHeader,
        ),
        (
            valid.replace("1 10 1", "1 10 2"),
            10,
            BlameParseError::BadHeader,
        ),
        (
            valid.replace("author-time 1726704000", "author-time soon"),
            10,
            BlameParseError::BadTime,
        ),
        (
            valid.replace(
                "summary fix parser",
                "summary fix parser\nsummary fix parser",
            ),
            10,
            BlameParseError::BadHeader,
        ),
        (
            valid.replace("\tbody\n", ""),
            10,
            BlameParseError::BadHeader,
        ),
        (
            format!("{valid}{} 0 0 0\n", "0".repeat(64)),
            10,
            BlameParseError::BadHeader,
        ),
        (
            format!("{valid}{OID} 1 99 1\n"),
            10,
            BlameParseError::BadHeader,
        ),
    ] {
        let before = input.clone();
        assert_eq!(
            parse_porcelain_blame_checked(&input, target, 40),
            Err(error),
            "input={input:?}"
        );
        assert_eq!(parse_porcelain_blame(&input, target), None);
        assert_eq!(input, before);
    }
}
