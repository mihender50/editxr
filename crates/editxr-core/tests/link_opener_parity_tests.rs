//! LBP-01..03: inline link opener ASCII backslash parity (#426).

use editxr_core::link_editing::{find_link_at_offset, parse_links_in_line, MarkdownLink};

// traceability: untraced - LBP-01/LBP-02: 0..=6 preceding ASCII backslash runs before [text](target) with and without Unicode prefix produce exact link vectors and UTF-8 byte spans; slice forbids manifest edits (r1101-426).
#[test]
fn lbp_01_even_and_odd_runs_have_distinct_link_spans() {
    let link_literal = "[lbl](https://example.test/p)";
    for prefix in ["", "é中"] {
        for slashes in 0..=6 {
            let line = format!("{prefix}{}{link_literal}", "\\".repeat(slashes));
            let snapshot = line.clone();
            let links = parse_links_in_line(&line);
            assert_eq!(line, snapshot, "input line bytes must remain unchanged");
            if slashes % 2 == 0 {
                let start = prefix.len() + slashes;
                let expected = vec![MarkdownLink {
                    text: "lbl".to_string(),
                    target: "https://example.test/p".to_string(),
                    span: start..line.len(),
                }];
                assert_eq!(
                    links, expected,
                    "even run ({slashes} backslashes, prefix {prefix:?}) must recognize link in {line:?}"
                );
                assert_eq!(&line[links[0].span.clone()], link_literal);
            } else {
                assert_eq!(
                    links,
                    Vec::<MarkdownLink>::new(),
                    "odd run ({slashes} backslashes, prefix {prefix:?}) must suppress opener in {line:?}"
                );
            }
        }
    }
}

// traceability: untraced - LBP-02/LBP-03: interleaved odd/even/zero backslash runs, malformed trailing openers, and Unicode prefixes retain exact spans without leaking escape state across unrelated text; slice forbids manifest edits (r1101-426).
#[test]
fn lbp_02_separated_runs_do_not_leak_escape_state() {
    let line = concat!(
        "\\\\x[first](t1) ",
        "\\y[second](t2) ",
        "\\[escaped](no1) ",
        "\\\\[third](t3) ",
        "\\\\\\[escaped2](no2) ",
        "\\\\\\\\[fourth](t4) ",
        "\\\\[no_paren] ",
        "[fifth](t5) ",
        "\\é[sixth](t6) ",
        "\\\\中[seventh](t7) ",
        "[a](u1)[b](u2)\\\\[c](u3)\\[d](u4)[e](u5) ",
        "\\\\[trailing_malformed](no_close \\\\[",
    );

    let expected_pairs = [
        ("first", "t1"),
        ("second", "t2"),
        ("third", "t3"),
        ("fourth", "t4"),
        ("fifth", "t5"),
        ("sixth", "t6"),
        ("seventh", "t7"),
        ("a", "u1"),
        ("b", "u2"),
        ("c", "u3"),
        ("e", "u5"),
    ];

    let mut search_from = 0usize;
    let expected: Vec<MarkdownLink> = expected_pairs
        .into_iter()
        .map(|(text, target)| {
            let needle = format!("[{text}]({target})");
            let rel = line[search_from..]
                .find(&needle)
                .expect("expected literal must appear in test line");
            let start = search_from + rel;
            let end = start + needle.len();
            search_from = end;
            MarkdownLink {
                text: text.to_string(),
                target: target.to_string(),
                span: start..end,
            }
        })
        .collect();

    let links = parse_links_in_line(line);
    assert_eq!(links, expected, "complete parsed link vector must match");
    for link in &links {
        assert_eq!(
            &line[link.span.clone()],
            format!("[{}]({})", link.text, link.target)
        );
    }
}

// traceability: untraced - LBP-03: preserves simple-link grammar boundaries, non-decoding label escapes, linear no-closer scan, and find_link_at_offset caller behavior; slice forbids manifest edits (r1101-426).
#[test]
fn lbp_03_grammar_boundaries_and_offset_lookup_preserved() {
    // No label escape decoding: backslashes inside label remain verbatim.
    let line_label = "\\\\[a\\b](u)";
    assert_eq!(
        parse_links_in_line(line_label),
        vec![MarkdownLink {
            text: "a\\b".to_string(),
            target: "u".to_string(),
            span: 2..line_label.len(),
        }]
    );

    // No nested-parenthesis grammar change: target ends at first ')'.
    let line_paren = "\\\\[a](u(1))";
    assert_eq!(
        parse_links_in_line(line_paren),
        vec![MarkdownLink {
            text: "a".to_string(),
            target: "u(1".to_string(),
            span: 2..line_paren.len() - 1,
        }]
    );

    // Unclosed forms remain empty even after an even backslash run.
    assert!(parse_links_in_line("\\\\[unclosed(target)").is_empty());
    assert!(parse_links_in_line("\\\\[unclosed](target").is_empty());

    // Long repeated even-backslash openers with no closer complete linearly with no links.
    let many_openers = "\\\\[".repeat(2048);
    assert!(parse_links_in_line(&many_openers).is_empty());

    // Public offset helper reflects exact parity and UTF-8 spans.
    let even_line = "é\\\\[go](https://example.test)";
    let even_start = "é\\\\".len();
    assert_eq!(
        find_link_at_offset(even_line, even_start),
        Some(MarkdownLink {
            text: "go".to_string(),
            target: "https://example.test".to_string(),
            span: even_start..even_line.len(),
        })
    );
    let odd_line = "é\\\\\\[go](https://example.test)";
    assert_eq!(find_link_at_offset(odd_line, "é\\\\\\".len()), None);
}
