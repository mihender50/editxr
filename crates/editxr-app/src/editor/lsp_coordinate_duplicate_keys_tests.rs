//! Slice-local LCO-01..03 acceptance tests (Refs #661).
use super::{parse_definition_result, parse_document_symbols, parse_lsp_position, JsonValue};

const POSITION: &str = r#"{"line":0,"character":1}"#;
const RANGE: &str = r#"{"start":{"line":0,"character":1},"end":{"line":2,"character":3}}"#;

fn json(raw: &str) -> JsonValue {
    JsonValue::parse(raw).expect("private raw JSON fixture")
}

fn location(range: &str) -> String {
    format!(r#"{{"uri":"file:///coordinate.rs","range":{range}}}"#)
}

fn symbol(name: &str, range: &str, children: &str) -> String {
    format!(r#"{{"name":"{name}","kind":12,"selectionRange":{range},"children":{children}}}"#)
}

// traceability: untraced - LCO-01 slice-local post-v1 contract; protected manifest outside Touches (EX-661).
#[test]
fn lco_01_duplicate_position_keys_are_refused() {
    for position in [
        r#"{"line":0,"line":9,"character":1}"#,
        r#"{"line":0,"line":0,"character":1}"#,
        r#"{"line":0,"\u006cine":0,"character":1}"#,
        r#"{"line":0,"character":1,"character":2}"#,
        r#"{"line":0,"character":1,"character":1}"#,
        r#"{"line":0,"character":1,"char\u0061cter":1}"#,
    ] {
        let range = format!(r#"{{"start":{position},"end":{{"line":10,"character":3}}}}"#);
        let response = json(&location(&range));
        assert!(
            parse_definition_result(Some(&response)).is_err(),
            "LCO-01 duplicate decoded position must refuse: {position}"
        );
        let response = json(&location(RANGE));
        let targets = parse_definition_result(Some(&response)).unwrap();
        assert_eq!((targets[0].start_line, targets[0].start_char), (0, 1));
    }
}

// traceability: untraced - LCO-02 slice-local post-v1 contract; protected manifest outside Touches (EX-661).
#[test]
fn lco_02_duplicate_range_keys_do_not_publish_targets() {
    for key in ["start", "end", r"st\u0061rt", r"\u0065nd"] {
        let range = format!(
            r#"{{"start":{POSITION},"end":{{"line":2,"character":3}},"{key}":{POSITION}}}"#
        );
        for bad in [
            location(&range),
            format!(
                r#"{{"targetUri":"file:///coordinate.rs","targetRange":{range},"targetSelectionRange":{RANGE}}}"#
            ),
            format!(
                r#"{{"targetUri":"file:///coordinate.rs","targetRange":{RANGE},"targetSelectionRange":{range}}}"#
            ),
        ] {
            for entries in [
                format!("[{},{}]", location(RANGE), bad),
                format!("[{},{}]", bad, location(RANGE)),
            ] {
                assert!(
                    parse_definition_result(Some(&json(&entries))).is_err(),
                    "LCO-02 no partial definition list: {entries}"
                );
            }
        }
        let child = symbol("hidden child", RANGE, "[]");
        let bad = symbol("bad parent", &range, &format!("[{child}]"));
        let good = symbol("valid sibling", RANGE, "[]");
        let response = json(&format!("[{bad},{good}]"));
        let (symbols, truncated) =
            parse_document_symbols(Some(&response), "file:///coordinate.rs", 20).unwrap();
        assert_eq!(
            symbols.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["valid sibling"],
            "LCO-02 malformed parent and subtree must be omitted"
        );
        assert!(!truncated);
    }
}

// traceability: untraced - LCO-03 slice-local post-v1 contract; protected manifest outside Touches (EX-661).
#[test]
fn lco_03_unique_coordinate_and_extension_controls() {
    let extended = r#"{"start":{"line":0,"character":1,"extension":true},"end":{"line":2,"character":3},"extension":{"line":9,"line":9}}"#;
    let response = json(&format!(
        "[{},{}]",
        location(extended),
        location(r#"{"start":{"line":3,"character":0},"end":{"line":3,"character":0}}"#)
    ));
    let targets = parse_definition_result(Some(&response))
        .expect("LCO-03 unique extension keys remain valid");
    assert_eq!(
        targets
            .iter()
            .map(|t| (t.start_line, t.start_char, t.end_line, t.end_char))
            .collect::<Vec<_>>(),
        [(0, 1, 2, 3), (3, 0, 3, 0)]
    );
    for (number, expected) in [
        ("0", Some((0, 0))),
        ("2147483647", Some((2_147_483_647, 0))),
        ("2147483648", None),
        ("-1", None),
        ("0.5", None),
    ] {
        let position = json(&format!(r#"{{"line":{number},"character":0}}"#));
        assert_eq!(
            parse_lsp_position(Some(&position)),
            expected,
            "numeric control {number}"
        );
    }
    let reversed = json(&location(
        r#"{"start":{"line":2,"character":0},"end":{"line":1,"character":0}}"#,
    ));
    assert!(parse_definition_result(Some(&reversed)).is_err());
    let outside = json(&format!(
        r#"[{{"targetUri":"file:///coordinate.rs","targetRange":{RANGE},"targetSelectionRange":{{"start":{{"line":3,"character":0}},"end":{{"line":3,"character":0}}}}}}]"#
    ));
    assert!(parse_definition_result(Some(&outside)).is_err());
    let child = symbol("child", RANGE, "[]");
    let parent = symbol("parent", extended, &format!("[{child}]"));
    let sibling = symbol("sibling", RANGE, "[]");
    let response = json(&format!("[{parent},{sibling}]"));
    let (symbols, truncated) =
        parse_document_symbols(Some(&response), "file:///coordinate.rs", 20).unwrap();
    assert_eq!(
        symbols
            .iter()
            .map(|s| (s.name.as_str(), s.depth, s.line, s.character))
            .collect::<Vec<_>>(),
        [
            ("parent", 1, 0, 1),
            ("child", 2, 0, 1),
            ("sibling", 1, 0, 1)
        ]
    );
    assert!(!truncated);
}
