//! Markdown rendered-view conformance harness (audit of 2026-10-14, Refs #535).
//!
//! Every file in `tests/md_conformance/NN-family.md` has an `NN-family.txt` beside it
//! holding, line for line, the text a properly rendered CommonMark/GFM document shows
//! on that line with the caret elsewhere (spec v3.0 R-008 for constructs outside the
//! v1 profile: those lines expect the literal source). The harness projects the file
//! through [`MarkdownProjection`], the same function the editor draws from
//! (`project_line`, `project_raw_line`), and compares the visible text.
//!
//! Expectation grammar for a `.txt` line: plain text is compared exactly (trailing
//! blanks are not visible and are trimmed from both sides); `@any<TAB>a<TAB>b` accepts
//! any listed alternative; `@rule` is a run of three or more rule glyphs;
//! `@rule-or-empty` also accepts nothing; `@bar <text>` is `<text>` after any quote
//! bars; `@unspecified` records a known defect whose correct layout is not yet fixed.
//!
//! Two kinds of line exist:
//!
//! * a line NOT in [`KNOWN_GAPS`] must match its expectation (a regression fails);
//! * a line IN [`KNOWN_GAPS`] is a filed defect (`issue`). It must still NOT match its
//!   expectation and must still draw exactly `observed`. When a fix lands the test
//!   fails and says to delete the entry: the table cannot go stale in either direction.
//!
//! `@bar` requires at least one quote bar glyph (a fix that just hides `>` with no bar
//! does not satisfy it: update the expectation deliberately). `@unspecified` gaps cannot be
//! detected as fixed automatically (their correct layout is not decided, e.g. table column
//! widths after cell markup is hidden); they are pins that fire when the drawn text changes.
//!
//! Deliberate departures from CommonMark/GFM that the `.txt` files encode as expectations:
//! `15-tables` lines 16-18 (a row with the wrong cell count turns the WHOLE block into plain
//! text: F-009-UNW-02, spec v3.0 line 5181; issue #551 was filed and withdrawn on that ground).
//! Defects that are style-only are not expressible as visible text; the fixed ones
//! (#540 `3)` marker colour, #542 setext title bold and colour, #546 indented code background,
//! #548 reference link and bare URL colour, #549 inline image label colour) are in `STYLE_PINS`.
//!
//! Out of scope here because the projection does not own them: image blocks
//! (drawn by the app), soft wrap of long lines (#467) and mermaid previews (#474).

use editxr_core::frame::Color;
use editxr_core::markdown_projection::{
    caret_screen_col, source_col_at, LineKind, MarkdownProjection, ProjectedGlyph,
};

/// Issues `KNOWN_GAPS` may cite (#551 was withdrawn: F-009-UNW-02 mandates what it reported).
const ISSUES: &[u32] = &[535];

#[allow(dead_code)]
/// One filed defect: the rendered view of `file`:`line` is wrong in the way `issue` describes.
struct Gap {
    file: &'static str,
    /// 1-based source line.
    line: usize,
    issue: u32,
    /// What a correct rendering shows (same grammar as the `.txt` files).
    expected: &'static str,
    /// What the rendered view draws today (pinned).
    observed: &'static str,
}

/// Defects found by the audit; every entry cites its GitHub issue.
/// #535 `<autolinks>` (fixed by R5, #253, row 13-links:6), #536 lazy block quote continuation.
/// (#540 ordered `)`, #542 setext headings, #544 code span padding, #545 fence
/// delimiters, #546 indented code, #547 escapes, hard breaks and entities, #548
/// reference links, definitions and bare URLs, #549 inline images and #552
/// HTML block interior are fixed and pinned by `STYLE_PINS` and the
/// rendered-text expectations.) (A table row with the
/// wrong cell count draws the whole block as plain text on purpose:
/// F-009-UNW-02.)
const KNOWN_GAPS: &[Gap] = &[];

/// (name, markdown source, expected visible text per line)
const FAMILIES: &[(&str, &str, &str)] = &[
    (
        "01-atx-headings",
        include_str!("md_conformance/01-atx-headings.md"),
        include_str!("md_conformance/01-atx-headings.txt"),
    ),
    (
        "02-setext-headings",
        include_str!("md_conformance/02-setext-headings.md"),
        include_str!("md_conformance/02-setext-headings.txt"),
    ),
    (
        "03-emphasis-strong",
        include_str!("md_conformance/03-emphasis-strong.md"),
        include_str!("md_conformance/03-emphasis-strong.txt"),
    ),
    (
        "04-strikethrough",
        include_str!("md_conformance/04-strikethrough.md"),
        include_str!("md_conformance/04-strikethrough.txt"),
    ),
    (
        "05-code-spans",
        include_str!("md_conformance/05-code-spans.md"),
        include_str!("md_conformance/05-code-spans.txt"),
    ),
    (
        "06-fenced-code",
        include_str!("md_conformance/06-fenced-code.md"),
        include_str!("md_conformance/06-fenced-code.txt"),
    ),
    (
        "07-indented-code",
        include_str!("md_conformance/07-indented-code.md"),
        include_str!("md_conformance/07-indented-code.txt"),
    ),
    (
        "08-blockquotes",
        include_str!("md_conformance/08-blockquotes.md"),
        include_str!("md_conformance/08-blockquotes.txt"),
    ),
    (
        "09-lists",
        include_str!("md_conformance/09-lists.md"),
        include_str!("md_conformance/09-lists.txt"),
    ),
    (
        "10-task-lists",
        include_str!("md_conformance/10-task-lists.md"),
        include_str!("md_conformance/10-task-lists.txt"),
    ),
    (
        "11-thematic-breaks",
        include_str!("md_conformance/11-thematic-breaks.md"),
        include_str!("md_conformance/11-thematic-breaks.txt"),
    ),
    (
        "12-breaks-escapes-entities",
        include_str!("md_conformance/12-breaks-escapes-entities.md"),
        include_str!("md_conformance/12-breaks-escapes-entities.txt"),
    ),
    (
        "13-links",
        include_str!("md_conformance/13-links.md"),
        include_str!("md_conformance/13-links.txt"),
    ),
    (
        "14a-images-inline",
        include_str!("md_conformance/14a-images-inline.md"),
        include_str!("md_conformance/14a-images-inline.txt"),
    ),
    (
        "15-tables",
        include_str!("md_conformance/15-tables.md"),
        include_str!("md_conformance/15-tables.txt"),
    ),
    (
        "16-footnotes",
        include_str!("md_conformance/16-footnotes.md"),
        include_str!("md_conformance/16-footnotes.txt"),
    ),
    (
        "17-html",
        include_str!("md_conformance/17-html.md"),
        include_str!("md_conformance/17-html.txt"),
    ),
    (
        "18-math",
        include_str!("md_conformance/18-math.md"),
        include_str!("md_conformance/18-math.txt"),
    ),
    (
        "19-front-matter",
        include_str!("md_conformance/19-front-matter.md"),
        include_str!("md_conformance/19-front-matter.txt"),
    ),
    (
        "19b-front-matter-toml",
        include_str!("md_conformance/19b-front-matter-toml.md"),
        include_str!("md_conformance/19b-front-matter-toml.txt"),
    ),
    (
        "20-mermaid",
        include_str!("md_conformance/20-mermaid.md"),
        include_str!("md_conformance/20-mermaid.txt"),
    ),
    (
        "21-unicode-markup",
        include_str!("md_conformance/21-unicode-markup.md"),
        include_str!("md_conformance/21-unicode-markup.txt"),
    ),
];

/// The corpus with CRLF normalised (a Windows checkout with autocrlf must not change what is scanned).
/// `⟦SP2⟧` materialises a two-space hard break without storing trailing whitespace
/// that pre-commit hooks would strip from the fixture.
fn corpus() -> Vec<(&'static str, String, String)> {
    FAMILIES
        .iter()
        .map(|(n, md, txt)| {
            (
                *n,
                md.replace("\r\n", "\n").replace("⟦SP2⟧", "  "),
                txt.replace("\r\n", "\n"),
            )
        })
        .collect()
}

fn family(name: &str) -> (String, String) {
    let (_, md, txt) = corpus()
        .into_iter()
        .find(|(n, _, _)| *n == name)
        .unwrap_or_else(|| panic!("unknown family {name}"));
    (md, txt)
}

fn visible(glyphs: &[ProjectedGlyph]) -> String {
    glyphs
        .iter()
        .map(ProjectedGlyph::text)
        .collect::<String>()
        .trim_end()
        .to_string()
}

fn matches(expected: &str, actual: &str) -> bool {
    const RULE: &str = "─━═▬—";
    let is_rule = |s: &str| s.chars().count() >= 3 && s.chars().all(|c| RULE.contains(c));
    if let Some(rest) = expected.strip_prefix("@any\t") {
        return rest.split('\t').any(|alt| alt == actual);
    }
    match expected {
        "@rule" => is_rule(actual),
        "@rule-or-empty" => actual.is_empty() || is_rule(actual),
        "@unspecified" => false,
        e if e.starts_with("@bar ") => {
            let rest = actual.trim_start_matches(|c| "│┃▎▌ ".contains(c));
            let prefix = &actual[..actual.len() - rest.len()];
            rest == &e["@bar ".len()..] && prefix.chars().any(|c| "│┃▎▌".contains(c))
        }
        e if e.starts_with('@') => panic!("unknown expectation directive {e:?}"),
        e => e == actual,
    }
}

fn gap_for(file: &str, line: usize) -> Option<&'static Gap> {
    KNOWN_GAPS.iter().find(|g| g.file == file && g.line == line)
}

/// Visible text of every line with the caret nowhere near it.
fn rendered_lines(source: &str) -> Vec<String> {
    let projection = MarkdownProjection::scan(source);
    source
        .lines()
        .enumerate()
        .map(|(i, line)| visible(&projection.project_line(i, line, None)))
        .collect()
}

fn expectations(txt: &str) -> Vec<&str> {
    txt.lines().collect()
}

// traceability: untraced - rendered-view conformance audit harness (Refs #535); spec/traceability/features.yaml is protected, so the manifest rows are not edited here
#[test]
fn the_corpus_and_the_gap_table_are_well_formed() {
    for (name, md, txt) in &corpus() {
        assert_eq!(
            md.lines().count(),
            txt.lines().count(),
            "{name}: the .txt must hold exactly one expectation per source line"
        );
    }
    for (i, gap) in KNOWN_GAPS.iter().enumerate() {
        let (md, txt) = family(gap.file);
        assert!(
            gap.line >= 1 && gap.line <= md.lines().count(),
            "{}:{} out of range",
            gap.file,
            gap.line
        );
        assert_eq!(
            txt.lines().nth(gap.line - 1),
            Some(gap.expected),
            "{}:{} (#{}) KNOWN_GAPS.expected must equal the .txt line",
            gap.file,
            gap.line,
            gap.issue
        );
        assert!(
            KNOWN_GAPS[i + 1..]
                .iter()
                .all(|o| !(o.file == gap.file && o.line == gap.line)),
            "{}:{} listed twice",
            gap.file,
            gap.line
        );
        assert!(
            ISSUES.contains(&gap.issue),
            "#{} is not a known open issue",
            gap.issue
        );
    }
}

// traceability: untraced - rendered-view conformance audit harness (Refs #535); spec/traceability/features.yaml is protected, so the manifest rows are not edited here
#[test]
fn every_passing_capability_renders_its_expected_visible_text() {
    let mut failures = Vec::new();
    for (name, md, txt) in &corpus() {
        let rendered = rendered_lines(md);
        for (i, (want, got)) in expectations(txt).iter().zip(&rendered).enumerate() {
            let line = i + 1;
            if gap_for(name, line).is_some() {
                continue;
            }
            if !matches(want, got) {
                failures.push(format!(
                    "{name}:{line}  source {:?}\n    expected {want:?}\n    rendered {got:?}",
                    md.lines().nth(i).unwrap_or_default()
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} rendered-view regressions:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

// traceability: untraced - rendered-view conformance audit harness (Refs #535); spec/traceability/features.yaml is protected, so the manifest rows are not edited here
#[test]
fn known_gaps_are_still_gaps_and_draw_what_the_issue_says() {
    let mut problems = Vec::new();
    for gap in KNOWN_GAPS {
        let (md, _) = family(gap.file);
        let got = &rendered_lines(&md)[gap.line - 1];
        if matches(gap.expected, got) {
            problems.push(format!(
                "{}:{} now renders correctly ({got:?}): the fix for #{} landed. Delete this entry from KNOWN_GAPS.",
                gap.file, gap.line, gap.issue
            ));
        } else if got != gap.observed {
            problems.push(format!(
                "{}:{} (#{}) changed from {:?} to {got:?}. If that is now correct, delete the entry and put the expected text in the .txt; otherwise update `observed`.",
                gap.file, gap.line, gap.issue, gap.observed
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

// traceability: untraced - rendered-view conformance audit harness (Refs #535); spec/traceability/features.yaml is protected, so the manifest rows are not edited here
#[test]
fn the_caret_line_reveals_its_source_and_the_raw_view_is_faithful() {
    let mut failures = Vec::new();
    for (name, md, _) in &corpus() {
        let projection = MarkdownProjection::scan(md);
        for (i, line) in md.lines().enumerate() {
            let want = line.trim_end();
            let revealed = visible(&projection.project_line(i, line, Some(0)));
            if revealed != want {
                failures.push(format!(
                    "{name}:{} caret line shows {revealed:?}, source is {want:?}",
                    i + 1
                ));
            }
            let raw = visible(&projection.project_raw_line(i, line));
            if raw != want {
                failures.push(format!(
                    "{name}:{} raw view shows {raw:?}, source is {want:?}",
                    i + 1
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// traceability: untraced - rendered-view conformance audit harness (Refs #535); spec/traceability/features.yaml is protected, so the manifest rows are not edited here
#[test]
fn every_drawn_glyph_points_at_the_source_byte_it_stands_for() {
    // INV-008 / F-003-UBI-01: hiding syntax must never mis-address the bytes that remain.
    let mut failures = Vec::new();
    for (name, md, _) in &corpus() {
        let projection = MarkdownProjection::scan(md);
        for (i, line) in md.lines().enumerate() {
            if matches!(projection.kind(i), LineKind::Table { .. }) {
                continue; // borders and padding are synthetic; table mapping has its own tests
            }
            let glyphs = projection.project_line(i, line, None);
            for (screen_col, g) in glyphs.iter().enumerate() {
                if g.columns == 0 {
                    continue;
                }
                let source_char = line
                    .get(g.source_col..)
                    .and_then(|rest| rest.chars().next());
                // A glyph that stands for a marker may be synthetic (bullet, checkbox, rule, quote
                // bar); a letter or digit may not: it must be the very character at its byte.
                if g.ch.is_alphanumeric() && source_char != Some(g.ch) {
                    failures.push(format!(
                        "{name}:{} glyph {:?} claims source byte {} which holds {source_char:?}",
                        i + 1,
                        g.ch,
                        g.source_col
                    ));
                }
                if source_col_at(&glyphs, screen_col) != g.source_col {
                    failures.push(format!(
                        "{name}:{} screen col {screen_col} does not map back to byte {}",
                        i + 1,
                        g.source_col
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// traceability: untraced - rendered-view conformance audit harness (Refs #535); spec/traceability/features.yaml is protected, so the manifest rows are not edited here
#[test]
fn the_caret_maps_across_hidden_markers_to_the_character_the_reader_points_at() {
    // Spot checks over real corpus lines: markers are skipped, the next glyph is the caret target.
    let (md, _) = family("03-emphasis-strong");
    let projection = MarkdownProjection::scan(&md);
    let glyphs = projection.project_line(1, md.lines().nth(1).unwrap(), None); // *italic star*
    assert_eq!(visible(&glyphs), "italic star");
    assert_eq!(
        caret_screen_col(&glyphs, 1),
        0,
        "byte 1 ('i') is the first drawn cell"
    );
    assert_eq!(source_col_at(&glyphs, 0), 1);
    assert_eq!(source_col_at(&glyphs, 5), 6, "the space after 'italic'");
    let glyphs = projection.project_line(3, md.lines().nth(3).unwrap(), None); // **bold star**
    assert_eq!(visible(&glyphs), "bold star");
    assert_eq!(caret_screen_col(&glyphs, 2), 0);
    assert_eq!(source_col_at(&glyphs, 4), 6);
    // a heading hides `## `: the first drawn cell is byte 3
    let (md, _) = family("01-atx-headings");
    let projection = MarkdownProjection::scan(&md);
    let glyphs = projection.project_line(2, md.lines().nth(2).unwrap(), None); // ## H2
    assert_eq!(visible(&glyphs), "H2");
    assert_eq!(source_col_at(&glyphs, 0), 3);
}

#[derive(Clone, Copy)]
enum Style {
    Bold,
    Italic,
    CodeBackground,
    Coloured,
}

/// (file, 1-based line, drawn text, style, whether EVERY glyph of the text must carry it (true) or NONE may (false))
const STYLE_PINS: &[(&str, usize, &str, Style, bool)] = &[
    ("01-atx-headings", 2, "H1", Style::Bold, true),
    ("01-atx-headings", 2, "H1", Style::Coloured, true),
    ("03-emphasis-strong", 2, "italic star", Style::Italic, true),
    (
        "03-emphasis-strong",
        3,
        "italic underscore",
        Style::Italic,
        true,
    ),
    ("03-emphasis-strong", 4, "bold star", Style::Bold, true),
    (
        "03-emphasis-strong",
        5,
        "bold underscore",
        Style::Bold,
        true,
    ),
    ("05-code-spans", 2, "code", Style::CodeBackground, true),
    ("05-code-spans", 3, "a`b", Style::CodeBackground, true),
    ("05-code-spans", 4, "padded", Style::CodeBackground, true),
    ("06-fenced-code", 2, "rust", Style::CodeBackground, true),
    (
        "07-indented-code",
        3,
        "indented code",
        Style::CodeBackground,
        true,
    ),
    (
        "07-indented-code",
        4,
        "second *line*",
        Style::CodeBackground,
        true,
    ),
    ("07-indented-code", 4, "line", Style::Italic, false),
    ("09-lists", 9, "3)", Style::Coloured, true),
    ("02-setext-headings", 3, "Setext One", Style::Bold, true),
    ("02-setext-headings", 3, "Setext One", Style::Coloured, true),
    ("02-setext-headings", 6, "Setext Two", Style::Bold, true),
    ("13-links", 5, "ref link", Style::Coloured, true),
    ("13-links", 5, "collapsed", Style::Coloured, true),
    ("13-links", 5, "1", Style::Coloured, true),
    (
        "13-links",
        7,
        "https://bare.example.org",
        Style::Coloured,
        true,
    ),
    ("14a-images-inline", 2, "alt text", Style::Coloured, true),
    ("14a-images-inline", 3, "sized", Style::Coloured, true),
    ("17-html", 6, "block *x*", Style::Italic, false),
    (
        "06-fenced-code",
        3,
        "fn main() { let p = **q; }",
        Style::CodeBackground,
        true,
    ),
    ("09-lists", 13, "bold", Style::Bold, true),
    (
        "19-front-matter",
        6,
        "After front matter",
        Style::Bold,
        true,
    ),
    ("21-unicode-markup", 2, "日本語", Style::Bold, true),
    ("21-unicode-markup", 2, "漢字", Style::CodeBackground, true),
    // negative controls: text outside the span must NOT carry the style
    ("03-emphasis-strong", 8, "a", Style::Italic, false),
    ("03-emphasis-strong", 8, "e", Style::Italic, false),
    ("03-emphasis-strong", 4, "bold star", Style::Italic, false),
    ("05-code-spans", 6, "y", Style::CodeBackground, false),
    ("05-code-spans", 6, "z", Style::CodeBackground, false),
    ("09-lists", 13, "item", Style::Bold, false),
    ("02-setext-headings", 1, "anchor", Style::Bold, false),
    ("13-links", 5, "and", Style::Coloured, false),
    ("13-links", 7, "bare", Style::Coloured, false),
    ("13-links", 7, "here", Style::Coloured, false),
    ("14a-images-inline", 2, "inline", Style::Coloured, false),
    ("14a-images-inline", 2, "mid", Style::Coloured, false),
    ("21-unicode-markup", 2, "and", Style::Bold, false),
];

// traceability: untraced - rendered-view conformance audit harness (Refs #535); spec/traceability/features.yaml is protected, so the manifest rows are not edited here
#[test]
fn styled_constructs_carry_their_style() {
    let mut failures = Vec::new();
    for &(file, line, text, style, want) in STYLE_PINS {
        let (md, _) = family(file);
        let projection = MarkdownProjection::scan(&md);
        let glyphs = projection.project_line(line - 1, md.lines().nth(line - 1).unwrap(), None);
        let drawn: Vec<&ProjectedGlyph> = glyphs.iter().filter(|g| g.columns != 0).collect();
        let chars: Vec<char> = drawn.iter().map(|g| g.ch).collect();
        let needle: Vec<char> = text.chars().collect();
        let Some(at) = chars
            .windows(needle.len())
            .position(|w| w == needle.as_slice())
        else {
            failures.push(format!("{file}:{line} {text:?} not drawn"));
            continue;
        };
        let m: &dyn Fn(&ProjectedGlyph) -> bool = match style {
            Style::Bold => &|g| g.modifiers.bold,
            Style::Italic => &|g| g.modifiers.italic,
            Style::CodeBackground => &|g| g.bg != Color::Default,
            Style::Coloured => &|g| g.fg != Color::Default,
        };
        let name = ["bold", "italic", "code background", "colour"][style as usize];
        let span = &drawn[at..at + needle.len()];
        if want && !span.iter().all(|g| m(g)) {
            failures.push(format!("{file}:{line} {text:?} lost its {name}"));
        }
        if !want && span.iter().any(|g| m(g)) {
            failures.push(format!("{file}:{line} {text:?} must not carry {name}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// traceability: untraced - rendered-view conformance audit harness (Refs #535); spec/traceability/features.yaml is protected, so the manifest rows are not edited here
#[test]
fn every_corpus_file_on_disk_is_registered_and_paired() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/md_conformance");
    let mut on_disk: Vec<String> = std::fs::read_dir(&dir)
        .expect("corpus directory")
        .map(|e| {
            e.expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    on_disk.sort();
    let mut registered: Vec<String> = FAMILIES
        .iter()
        .flat_map(|(n, _, _)| [format!("{n}.md"), format!("{n}.txt")])
        .collect();
    registered.sort();
    assert_eq!(
        on_disk, registered,
        "a corpus file is unregistered in FAMILIES or a registered file is missing"
    );
}
