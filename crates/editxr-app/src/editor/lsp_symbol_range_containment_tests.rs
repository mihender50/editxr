//! Slice-local R1087-661-LSRG-01..03 acceptance tests (Refs #661).

use super::{
    parse_definition_result, parse_document_symbols, JsonValue, LspSymbolEntry, LspSymbolsOverlay,
    LspSymbolsResult, MAX_LSP_SYMBOLS,
};
use editxr_document::{DocumentRope, DocumentState};

const DOC_URI: &str = "file:///workspace/outline.rs";

fn json(raw: &str) -> JsonValue {
    JsonValue::parse(raw).expect("valid raw JSON test fixture")
}

fn range_obj(s_line: u32, s_char: u32, e_line: u32, e_char: u32) -> String {
    format!(
        r#"{{"start":{{"line":{s_line},"character":{s_char}}},"end":{{"line":{e_line},"character":{e_char}}}}}"#
    )
}

fn hier_with_range(
    name: &str,
    kind: u32,
    range_raw: &str,
    sel_raw: &str,
    children_raw: &str,
) -> String {
    format!(
        r#"{{"name":{},"kind":{kind},"range":{range_raw},"selectionRange":{sel_raw},"children":{children_raw}}}"#,
        JsonValue::String(name.to_owned()).serialize()
    )
}

fn hier_no_range(name: &str, kind: u32, sel_raw: &str, children_raw: &str) -> String {
    format!(
        r#"{{"name":{},"kind":{kind},"selectionRange":{sel_raw},"children":{children_raw}}}"#,
        JsonValue::String(name.to_owned()).serialize()
    )
}

fn flat_sym(name: &str, kind: u32, uri: &str, range_raw: &str) -> String {
    format!(
        r#"{{"name":{},"kind":{kind},"location":{{"uri":{},"range":{range_raw}}}}}"#,
        JsonValue::String(name.to_owned()).serialize(),
        JsonValue::String(uri.to_owned()).serialize()
    )
}

fn summary(entries: &[LspSymbolEntry]) -> Vec<(&str, &str, usize, u32, u32)> {
    entries
        .iter()
        .map(|e| (e.name.as_str(), e.kind, e.depth, e.line, e.character))
        .collect()
}

fn assert_malformed_and_reversed_outer_ranges() {
    let valid_sel = range_obj(1, 2, 1, 4);
    for bad_range in [
        "null",
        "7",
        r#""1:0-1:9""#,
        "[]",
        "{}",
        r#"{"start":{"line":1,"character":0}}"#,
        r#"{"end":{"line":1,"character":9}}"#,
        r#"{"start":{"line":"1","character":0},"end":{"line":1,"character":9}}"#,
        r#"{"start":{"line":-1,"character":0},"end":{"line":1,"character":9}}"#,
        r#"{"start":{"line":0,"character":0},"end":{"line":2147483648,"character":9}}"#,
        r#"{"start":{"line":1,"character":5},"end":{"line":1,"character":4}}"#,
        r#"{"start":{"line":2,"character":0},"end":{"line":1,"character":9}}"#,
        r#"{"start":{"line":0,"line":1,"character":0},"end":{"line":2,"character":9}}"#,
        r#"{"start":{"line":0,"character":0},"end":{"line":2,"character":9},"start":{"line":0,"character":0}}"#,
    ] {
        let bad = hier_with_range("bad-outer-range", 12, bad_range, &valid_sel, "[]");
        let good = hier_with_range("kept-sibling", 12, &range_obj(1, 0, 1, 6), &valid_sel, "[]");
        let arr = json(&format!("[{bad},{good}]"));
        let (syms, trunc) = parse_document_symbols(Some(&arr), DOC_URI, 10).unwrap();
        assert!(!trunc);
        assert_eq!(
            summary(&syms),
            vec![("kept-sibling", "fn", 1, 1, 2)],
            "LSRG-01/02 malformed or reversed supplied outer range must be rejected: {bad_range}"
        );
    }
}

fn assert_dropped_subtree_cap_boundaries(bad_parent_uncontained: &str) {
    let mut items_64 = vec![bad_parent_uncontained.to_owned()];
    for idx in 0..MAX_LSP_SYMBOLS {
        items_64.push(hier_with_range(
            &format!("sym-{idx:02}"),
            12,
            &range_obj(0, 0, 0, 10),
            &range_obj(0, 1, 0, 5),
            "[]",
        ));
    }
    let payload_64 = json(&format!("[{}]", items_64.join(",")));
    let (kept_64, trunc_64) = parse_document_symbols(Some(&payload_64), DOC_URI, 10).unwrap();
    assert_eq!(kept_64.len(), MAX_LSP_SYMBOLS);
    assert!(
        !trunc_64,
        "LSRG-02: 64 valid symbols after a dropped parent/subtree must not report truncated"
    );
    assert_eq!(kept_64[0].name, "sym-00");
    assert_eq!(kept_64[MAX_LSP_SYMBOLS - 1].name, "sym-63");

    let mut items_65 = items_64;
    items_65.push(hier_with_range(
        "sym-64",
        12,
        &range_obj(0, 0, 0, 10),
        &range_obj(0, 1, 0, 5),
        "[]",
    ));
    let payload_65 = json(&format!("[{}]", items_65.join(",")));
    let (kept_65, trunc_65) = parse_document_symbols(Some(&payload_65), DOC_URI, 10).unwrap();
    assert_eq!(kept_65.len(), MAX_LSP_SYMBOLS);
    assert!(
        trunc_65,
        "LSRG-02: 65th valid symbol after a dropped parent/subtree must report truncated"
    );
}

fn hier_r(name: &str, kind: u32, r: (u32, u32, u32, u32), s: (u32, u32, u32, u32)) -> String {
    hier_with_range(
        name,
        kind,
        &range_obj(r.0, r.1, r.2, r.3),
        &range_obj(s.0, s.1, s.2, s.3),
        "[]",
    )
}

// mutant: M-SRG-BYPASS skip supplied outer-range validation in SymbolWalk::visit; M-SRG-END check selection start only, ignoring its end.
// traceability: untraced - R1087-661-LSRG-01 R1087-661-LSRG-02 (#661) hierarchical DocumentSymbol with supplied range is retained only when range is a valid ordered LSP range containing selectionRange (including exact boundary equality); post-v1 #661 slice outside features.yaml.
#[test]
fn lsp_srg_01_supplied_range_contains_selection() {
    let child_of_outside = hier_r("outside-child", 13, (0, 0, 0, 2), (0, 0, 0, 1));
    let outside_gherkin = hier_with_range(
        "outside-gherkin",
        12,
        &range_obj(0, 0, 0, 2),
        &range_obj(0, 3, 0, 4),
        &format!("[{child_of_outside}]"),
    );
    let before_start_same_line = hier_r("before-start-same-line", 12, (1, 4, 1, 10), (1, 3, 1, 8));
    let after_end_same_line = hier_r("after-end-same-line", 12, (1, 2, 1, 8), (1, 2, 1, 9));
    let before_start_multiline = hier_r("before-start-multiline", 12, (2, 2, 4, 6), (1, 9, 3, 1));
    let after_end_multiline_col = hier_r("after-end-multiline-col", 12, (2, 2, 4, 6), (2, 2, 4, 7));
    let after_end_multiline_line =
        hier_r("after-end-multiline-line", 12, (2, 2, 4, 6), (3, 0, 5, 0));
    let exact_equal = hier_r("exact-equal", 12, (0, 0, 0, 4), (0, 0, 0, 4));
    let exact_point = hier_r("exact-point", 13, (1, 5, 1, 5), (1, 5, 1, 5));
    let touch_start = hier_r("touch-start", 6, (2, 2, 4, 8), (2, 2, 2, 5));
    let touch_end = hier_r("touch-end", 6, (2, 2, 4, 8), (4, 1, 4, 8));
    let interior_multiline = hier_r("interior-multiline", 5, (3, 1, 6, 9), (4, 3, 5, 2));

    let payload = json(&format!(
        "[{outside_gherkin},{before_start_same_line},{after_end_same_line},{before_start_multiline},{after_end_multiline_col},{after_end_multiline_line},{exact_equal},{exact_point},{touch_start},{touch_end},{interior_multiline}]"
    ));
    let (entries, truncated) = parse_document_symbols(Some(&payload), DOC_URI, 10).unwrap();
    assert!(!truncated);
    assert_eq!(
        summary(&entries),
        vec![
            ("exact-equal", "fn", 1, 0, 0),
            ("exact-point", "var", 1, 1, 5),
            ("touch-start", "meth", 1, 2, 2),
            ("touch-end", "meth", 1, 4, 1),
            ("interior-multiline", "class", 1, 4, 3),
        ],
        "LSRG-01: uncontained selections (before start or beyond end) must be dropped while exact-boundary and interior ranges remain"
    );
    assert_malformed_and_reversed_outer_ranges();
}

// mutant: M-SRG-PROMOTE visit children of a rejected supplied-range parent in SymbolWalk::visit.
// traceability: untraced - R1087-661-LSRG-02 (#661) rejecting a hierarchical parent for a malformed, reversed, or non-containing supplied range drops its entire subtree while preserving valid sibling order, depth, 64-entry cap, and truncated semantics; post-v1 #661 slice outside features.yaml.
#[test]
fn lsp_srg_02_invalid_parent_subtree_drops_without_losing_siblings() {
    let valid_grandchild = hier_with_range(
        "dropped-grandchild",
        13,
        &range_obj(1, 0, 1, 8),
        &range_obj(1, 2, 1, 5),
        "[]",
    );
    let valid_child_under_bad = hier_with_range(
        "dropped-child",
        6,
        &range_obj(1, 0, 1, 10),
        &range_obj(1, 1, 1, 6),
        &format!("[{valid_grandchild}]"),
    );
    let bad_parent_uncontained = hier_with_range(
        "bad-parent-uncontained",
        5,
        &range_obj(1, 0, 1, 4),
        &range_obj(1, 2, 1, 5),
        &format!("[{valid_child_under_bad}]"),
    );
    let bad_parent_reversed = hier_with_range(
        "bad-parent-reversed",
        5,
        &range_obj(3, 5, 2, 1),
        &range_obj(2, 2, 2, 4),
        &format!("[{valid_child_under_bad}]"),
    );
    let bad_mid_child = hier_with_range(
        "bad-mid-child",
        6,
        "null",
        &range_obj(2, 0, 2, 3),
        &format!("[{valid_grandchild}]"),
    );
    let good_mid_sibling = hier_with_range(
        "good-mid-sibling",
        6,
        &range_obj(2, 0, 2, 9),
        &range_obj(2, 4, 2, 7),
        "[]",
    );
    let good_outer_parent = hier_with_range(
        "good-outer-parent",
        5,
        &range_obj(0, 0, 5, 0),
        &range_obj(0, 1, 0, 6),
        &format!("[{bad_mid_child},{good_mid_sibling}]"),
    );
    let trailing_sibling = hier_with_range(
        "trailing-sibling",
        12,
        &range_obj(4, 0, 4, 10),
        &range_obj(4, 2, 4, 8),
        "[]",
    );

    let tree = json(&format!(
        "[{bad_parent_uncontained},{good_outer_parent},{bad_parent_reversed},{trailing_sibling}]"
    ));
    let (entries, truncated) = parse_document_symbols(Some(&tree), DOC_URI, 10).unwrap();
    assert!(!truncated);
    assert_eq!(
        summary(&entries),
        vec![
            ("good-outer-parent", "class", 1, 0, 1),
            ("good-mid-sibling", "meth", 2, 2, 4),
            ("trailing-sibling", "fn", 1, 4, 2),
        ],
        "LSRG-02: invalid parent and its entire subtree must be dropped without losing valid siblings or depths"
    );
    assert_dropped_subtree_cap_boundaries(&bad_parent_uncontained);
}

// mutant: M-SRG-BYPASS skip supplied outer-range validation in SymbolWalk::visit (allows null-range symbol beside legacy missing-range control).
// traceability: untraced - R1087-661-LSRG-03 (#661) legacy missing-range hierarchical symbols, valid flat SymbolInformation entries, LocationLink definition parsing, and buffer/caret/history state are preserved while explicit invalid range entries are filtered out; post-v1 #661 slice outside features.yaml.
#[test]
fn lsp_srg_03_legacy_missing_range_and_flat_controls() {
    let legacy_child = hier_no_range("legacy-child", 13, &range_obj(1, 2, 1, 6), "[]");
    let legacy_parent = hier_no_range(
        "legacy-no-range",
        5,
        &range_obj(0, 0, 0, 5),
        &format!("[{legacy_child}]"),
    );
    let explicit_null_range = hier_with_range(
        "explicit-null-range",
        12,
        "null",
        &range_obj(2, 0, 2, 4),
        "[]",
    );
    let flat_same = flat_sym("flat-local", 12, DOC_URI, &range_obj(3, 1, 3, 5));
    let flat_foreign = flat_sym(
        "flat-foreign",
        12,
        "file:///workspace/other.rs",
        &range_obj(3, 1, 3, 5),
    );

    let mixed = json(&format!(
        "[{legacy_parent},{explicit_null_range},{flat_same},{flat_foreign}]"
    ));
    let (entries, truncated) = parse_document_symbols(Some(&mixed), DOC_URI, 10).unwrap();
    assert!(!truncated);
    assert_eq!(
        summary(&entries),
        vec![
            ("legacy-no-range", "class", 1, 0, 0),
            ("legacy-child", "var", 2, 1, 2),
            ("flat-local", "fn", 1, 3, 1),
        ],
        "LSRG-03: legacy missing-range hierarchy and local flat SymbolInformation are preserved while explicit null range and foreign flat symbols are dropped"
    );

    let valid_link = json(&format!(
        r#"[{{"targetUri":"{DOC_URI}","targetRange":{},"targetSelectionRange":{}}}]"#,
        range_obj(0, 0, 2, 5),
        range_obj(1, 1, 1, 4)
    ));
    assert_eq!(parse_definition_result(Some(&valid_link)).unwrap().len(), 1);
    let invalid_link = json(&format!(
        r#"[{{"targetUri":"{DOC_URI}","targetRange":{},"targetSelectionRange":{}}}]"#,
        range_obj(0, 0, 0, 2),
        range_obj(0, 3, 0, 4)
    ));
    assert!(parse_definition_result(Some(&invalid_link)).is_err());

    let doc = DocumentState::new(
        DocumentRope::from_bytes("fn alpha() {}\nfn beta() {}\n\n\n".as_bytes()).unwrap(),
    );
    let before_doc = doc.clone();
    let (overlay_syms, overlay_trunc) = parse_document_symbols(Some(&mixed), DOC_URI, 4).unwrap();
    let overlay = LspSymbolsOverlay::new(LspSymbolsResult {
        revision: doc.revision(),
        symbols: overlay_syms,
        truncated: overlay_trunc,
    });
    assert_eq!(overlay.revision(), before_doc.revision());
    assert_eq!(overlay.symbols().len(), 3);
    assert_eq!(doc, before_doc);
}
