use super::{parse_porcelain_blame, parse_porcelain_blame_checked, BlameParseError};

const OID: &str = "4827104b281f9a2e6e30b14c382b68c92f4e9188";

// traceability: untraced - issue #667 acceptance tests for porcelain blame records; F-016 covers Git status, not blame parsing (EX-667)
#[test]
fn r1067_667_bptc_01_truncated_porcelain_without_tab_content_line_is_refused() {
    let truncated = format!(
        "{OID} 1 10 1\nauthor Alex Rivera\nauthor-time 1726704000\nsummary fix parser\nfilename src/main.rs\n"
    );

    assert_eq!(
        parse_porcelain_blame_checked(&truncated, 10, 40),
        Err(BlameParseError::BadHeader)
    );
    assert_eq!(parse_porcelain_blame(&truncated, 10), None);
}

// traceability: untraced - issue #667 acceptance tests for porcelain blame records; F-016 covers Git status, not blame parsing (EX-667)
#[test]
fn r1067_667_bptc_02_empty_and_nonempty_tab_content_line_accepted_and_stops_metadata_scan() {
    let empty_content = format!(
        "{OID} 1 10 1\nauthor Alex Rivera\nauthor-time 1726704000\nsummary fix parser\nfilename src/main.rs\n\t\n"
    );
    let nonempty_content_with_trailing_metadata = format!(
        "{OID} 1 10 1\nauthor Alex Rivera\nauthor-time 1726704000\nsummary fix parser\nfilename src/main.rs\n\tcode\nauthor TrailingSpoof\nsummary trailing spoof\n"
    );

    assert!(parse_porcelain_blame_checked(&empty_content, 10, 40).is_ok());
    let parsed = parse_porcelain_blame_checked(&nonempty_content_with_trailing_metadata, 10, 40)
        .expect("a tab-prefixed source line completes the record");
    assert_eq!(parsed.author, "Alex Rivera");
    assert_eq!(parsed.summary, "fix parser");
}
