//! Singleton blame metadata refusal and compatibility (BDM-01..03, editxr#667).

use std::fmt::Write as _;

use editxr_core::git::blame::{parse_porcelain_blame_checked, BlameParseError, BlameTooltip};

const OID: &str = "4827104b281f9a2e6e30b14c382b68c92f4e9188";
const UNIQUE: &str = "author Ann\nauthor-mail <a@example.com>\nauthor-time -1\nsummary subject\n";

fn record(oid: &str, metadata: &str, content: &str) -> String {
    format!("{oid} 7 3 1\n{metadata}filename f.md\n{content}")
}

fn expected(oid: &str) -> BlameTooltip {
    BlameTooltip {
        line_number: 3,
        commit_hash: oid.to_owned(),
        author: "Ann".to_owned(),
        author_mail: Some("a@example.com".to_owned()),
        timestamp: -1,
        summary: "subject".to_owned(),
    }
}

// traceability: untraced - BDM-01 duplicate singleton records are not attribution (editxr#667)
// mutant: M1_LAST_WINS removes guards; M2_IDENTICAL_ALLOWED accepts identical repeats.
#[test]
fn bdm_01_repeated_singletons_refused() {
    let mut violations = Vec::new();
    for (key, a, b) in [
        ("author", "Ann", "Bob"),
        ("author-mail", "<a@example.com>", "<b@example.com>"),
        ("author-time", "-1", "1700000000"),
        ("summary", "subject", "other"),
    ] {
        for (first, second) in [(a, a), (a, b), (b, a), ("", ""), ("", a), (a, "")] {
            let mut metadata = String::new();
            for line in UNIQUE.lines() {
                if !line.starts_with(&format!("{key} ")) {
                    metadata.push_str(line);
                    metadata.push('\n');
                }
            }
            write!(
                metadata,
                "{key} {first}\nunknown interposed\n{key} {second}\n"
            )
            .expect("writing metadata into an owned String");
            let input = record(OID, &metadata, "\tbody\n");
            let before = input.clone();
            let actual = parse_porcelain_blame_checked(&input, 3, 40);
            if actual != Err(BlameParseError::BadHeader) {
                violations.push(format!("{key}: {first:?} then {second:?}: {actual:?}"));
            }
            assert_eq!(input, before, "parser preserves owned input");
        }
    }
    for (first, second) in [("soon", "-1"), ("-1", "soon"), ("soon", "soon")] {
        let metadata = UNIQUE.replace(
            "author-time -1\n",
            &format!("author-time {first}\nauthor-time {second}\n"),
        );
        let actual = parse_porcelain_blame_checked(&record(OID, &metadata, "\tbody\n"), 3, 40);
        if actual != Err(BlameParseError::BadHeader) {
            violations.push(format!("author-time {first:?} then {second:?}: {actual:?}"));
        }
    }
    assert_eq!(violations, Vec::<String>::new(), "expected exact BadHeader");
}

// traceability: untraced - BDM-01/BDM-03 unique metadata and the first content boundary stay compatible (editxr#667)
// mutant: M3_SCAN_AFTER_CONTENT consumes metadata that must remain ignored.
#[test]
fn bdm_02_unique_unknown_and_content_boundary() {
    for oid in [OID.to_owned(), "a".repeat(64)] {
        let input = record(&oid, UNIQUE, "\tbody\n");
        let before = input.clone();
        assert_eq!(
            parse_porcelain_blame_checked(&input, 3, oid.len()),
            Ok(expected(&oid))
        );
        assert_eq!(input, before);
        let unknown = format!("unknown first\nunknown second\nauthor-tz +0000\nauthor-tz -0400\ncommitter Ann\ncommitter Bob\n{UNIQUE}");
        assert_eq!(
            parse_porcelain_blame_checked(&record(&oid, &unknown, "\t\n"), 3, oid.len()),
            Ok(expected(&oid))
        );
        let trailing = "\tbody\nauthor Mallory\nauthor Mallory\nauthor-mail <bad>\nauthor-time soon\nsummary changed\nsummary changed\n";
        assert_eq!(
            parse_porcelain_blame_checked(&record(&oid, UNIQUE, trailing), 3, oid.len()),
            Ok(expected(&oid))
        );
    }
    let mut fallback = expected(OID);
    fallback.author = "Unknown".to_owned();
    assert_eq!(
        parse_porcelain_blame_checked(
            &record(OID, &UNIQUE.replace("author Ann\n", ""), "\tbody\n"),
            3,
            40
        ),
        Ok(fallback)
    );
    let mut fallback = expected(OID);
    fallback.summary = "No commit message".to_owned();
    assert_eq!(
        parse_porcelain_blame_checked(
            &record(OID, &UNIQUE.replace("summary subject\n", ""), "\tbody\n"),
            3,
            40
        ),
        Ok(fallback)
    );
    let mut no_mail = expected(OID);
    no_mail.author_mail = None;
    assert_eq!(
        parse_porcelain_blame_checked(
            &record(
                OID,
                &UNIQUE.replace("author-mail <a@example.com>\n", ""),
                "\tbody\n"
            ),
            3,
            40
        ),
        Ok(no_mail)
    );
    for metadata in [
        UNIQUE.replace("author-time -1\n", ""),
        UNIQUE.replace("author-time -1", "author-time soon"),
    ] {
        assert_eq!(
            parse_porcelain_blame_checked(&record(OID, &metadata, "\tbody\n"), 3, 40),
            Err(BlameParseError::BadTime)
        );
    }
    assert_eq!(
        parse_porcelain_blame_checked(&record(OID, "author-time -1\n", "\tbody\n"), 3, 40),
        Err(BlameParseError::NoMetadata)
    );
    assert_eq!(
        parse_porcelain_blame_checked(
            &record(OID, "author \nsummary \nauthor-time -1\n", "\tbody\n"),
            3,
            40
        ),
        Err(BlameParseError::NoMetadata)
    );
    assert_eq!(
        parse_porcelain_blame_checked(&record(OID, UNIQUE, ""), 3, 40),
        Err(BlameParseError::BadHeader)
    );
}
