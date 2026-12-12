//! What the reader sees, and where their caret goes.
//!
//! The load-bearing pair here is `a_heading_hides_its_marker_and_goes_bold`
//! and `the_caret_line_reveals_its_marker`: together they are INV-008 — the
//! marker is *projected away*, not deleted, and it comes back the moment the
//! reader needs to edit it. A projection that dropped the bytes would pass the
//! first and fail the second.
//!
//! Every hiding test is paired with a control that must NOT hide, because a
//! projection that hid everything would satisfy "no literal `#` on screen"
//! perfectly and be useless.

use super::*;

// traceability: untraced - MCP-03/MCP-07 producer evidence resolves deep table context (EX-386).
// mutant: skip production and leave the evidence store empty.
#[test]
fn r1252_producer_resolves_deep_table_like_cold() {
    let text = format!(
        "{}\n| a | b |\n|---|---|\n| 中 | e\u{301} |\n\n",
        "prefix\n".repeat(150)
    );
    let rope = editxr_document::DocumentRope::from_bytes(text.as_bytes()).unwrap();
    let target = 153;
    let (request, context) = r1252_produced_context(&rope, target).unwrap();
    let actual = MarkdownProjection::project_fragment(&rope, &request, Some(&context)).unwrap();
    let cold = MarkdownProjection::scan(&text);
    assert_eq!(
        actual.items[0].glyphs,
        cold.project_line(target, text.lines().nth(target).unwrap(), None)
    );
}

fn r1250_request(
    source: Range<usize>,
    rows: Range<usize>,
    first_source_line: usize,
) -> (FragmentRequest, MarkdownFragmentContext) {
    let identity = FragmentIdentity {
        document: 19,
        revision: editxr_document::BufferRevision::INITIAL,
    };
    let request = FragmentRequest {
        identity,
        source: source.clone(),
        rows,
        columns: 0..128,
        limits: FragmentLimits::default(),
    };
    let context = MarkdownFragmentContext {
        source: FragmentContext {
            identity,
            source,
            first_source_line,
        },
        start: MarkdownFragmentStart::DocumentStart,
        reference_hashes: Vec::new(),
        references_complete: false,
    };
    (request, context)
}

// traceability: untraced - BPF-02/BPF-03 rich bounded heading survives full cache credit (EX-386).
// mutant: substitute unallocated_plain for the bounded rich projection.
#[test]
fn r1250_cache_pressure_fragment_keeps_styled_h_not_literal_hash() {
    use crate::runtime_budget::{BudgetPool, ByteBudget, MAX_POOL_BYTES};
    let heading = "# Héllo 中\n";
    let source = format!("{heading}{}", "unrequested suffix\n".repeat(4096));
    let rope = editxr_document::DocumentRope::from_bytes(source.as_bytes()).unwrap();
    let budget = ByteBudget::default();
    let _full_cache = budget
        .try_reserve(BudgetPool::ProjectionCache, MAX_POOL_BYTES)
        .unwrap();
    let (request, context) = r1250_request(0..heading.len(), 0..1, 0);
    let fragment = MarkdownProjection::project_fragment(&rope, &request, Some(&context)).unwrap();
    let cold = MarkdownProjection::scan(&source).project_line(0, heading.trim_end(), None);
    assert_eq!(fragment.items.len(), 1);
    let row = &fragment.items[0];
    assert_eq!(row.glyphs[0].ch, 'H');
    assert!(row.glyphs[0].modifiers.bold);
    assert_eq!(row.glyphs, cold);
    assert_eq!(row.source_byte_start, 0);
    assert_eq!(row.source_byte_end, heading.trim_end().len());
    assert_eq!(row.source_line, 0);
    for column in 0..cold.len() {
        assert_eq!(
            source_col_at(&row.glyphs, column),
            source_col_at(&cold, column)
        );
    }
    assert_eq!(fragment.work.input_bytes, heading.len());
    assert_eq!(fragment.work.visited_rows, 1);
    assert_eq!(budget.used(BudgetPool::ProjectionCache), MAX_POOL_BYTES);
    assert_eq!(rope.to_bytes(), source.as_bytes());
}

// traceability: untraced - BPF-03 bounded rows match rich cold styles and Unicode maps (EX-386).
// mutant: replace the bounded classification with plain lines.
#[test]
fn r1250_bounded_markdown_matches_cold_unicode_table_and_fence_rows() {
    for source in [
        "# e\u{301} 中 👩‍💻\r\n",
        "| a | b |\n|---|---|\n|中|e\u{301}|\n",
        "\u{60}\u{60}\u{60}rust\n# code\n\u{60}\u{60}\u{60}\n# after\n",
    ] {
        let rope = editxr_document::DocumentRope::from_bytes(source.as_bytes()).unwrap();
        let cold = MarkdownProjection::scan(source);
        let before = rope.to_bytes();
        for (index, raw) in source.split('\n').enumerate() {
            let (request, context) = r1250_request(0..rope.len_bytes(), index..index + 1, 0);
            let fragment =
                MarkdownProjection::project_fragment(&rope, &request, Some(&context)).unwrap();
            assert_eq!(fragment.items.len(), 1);
            let row = &fragment.items[0];
            let expected = cold.project_line(index, raw.trim_end_matches('\r'), None);
            assert_eq!(row.glyphs, expected, "source {source:?}, row {index}");
            assert_eq!(row.source_line, index);
            assert_eq!(row.source_byte_start, rope.byte_of_row(index));
            for column in 0..expected.len() {
                assert_eq!(
                    source_col_at(&row.glyphs, column),
                    source_col_at(&expected, column)
                );
            }
            assert!(fragment.work.retained_bytes <= request.limits.output_bytes);
            assert!(
                fragment.work.peak_capacity_bound <= editxr_projection::fragment::MAX_WORK_BYTES
            );
        }
        assert_eq!(rope.to_bytes(), before);
    }
}

// traceability: untraced - BPF-03/BPF-04 explicit fence checkpoint preserves absolute maps (EX-386).
// mutant: ignore the supplied fenced-code start state.
#[test]
fn r1250_nonzero_fence_context_is_explicit_and_revision_bound() {
    let source = "prefix\n\u{60}\u{60}\u{60}rust\n# literal\n\u{60}\u{60}\u{60}\n# after\n";
    let rope = editxr_document::DocumentRope::from_bytes(source.as_bytes()).unwrap();
    let (request, mut context) = r1250_request(rope.byte_of_row(2)..rope.len_bytes(), 0..1, 2);
    context.start = MarkdownFragmentStart::FencedCode {
        marker: '\u{60}',
        length: 3,
    };
    assert!(matches!(
        MarkdownProjection::project_fragment(&rope, &request, None),
        Err(FragmentError::ContextRequired)
    ));
    let result = MarkdownProjection::project_fragment(&rope, &request, Some(&context)).unwrap();
    let cold = MarkdownProjection::scan(source).project_line(2, "# literal", None);
    assert_eq!(result.items[0].glyphs, cold);
    assert_eq!(result.items[0].source_line, 2);
    assert_eq!(result.items[0].source_byte_start, rope.byte_of_row(2));
    context.source.identity.revision = context.source.identity.revision.next();
    assert!(matches!(
        MarkdownProjection::project_fragment(&rope, &request, Some(&context)),
        Err(FragmentError::StaleContext)
    ));
    let block_source = "earlier\n\n# heading\n";
    let block = editxr_document::DocumentRope::from_bytes(block_source.as_bytes()).unwrap();
    let (request, mut context) = r1250_request(block.byte_of_row(2)..block.len_bytes(), 0..1, 2);
    context.start = MarkdownFragmentStart::BlockBoundary;
    let result = MarkdownProjection::project_fragment(&block, &request, Some(&context)).unwrap();
    assert_eq!(
        result.items[0].glyphs,
        MarkdownProjection::scan(block_source).project_line(2, "# heading", None)
    );
    assert_eq!(result.items[0].source_byte_start, block.byte_of_row(2));
}

// traceability: untraced - BPF-04 incomplete context is typed without a partial map (EX-386).
// mutant: finish an open table/front-matter context at the fragment cut.
#[test]
fn r1250_incomplete_markdown_context_never_becomes_a_plain_partial_result() {
    for (source, cut) in [
        ("| a |\n|---|\n| longer |\n\nsuffix", "| a |\n|---|\n".len()),
        ("---\nkey: value\n---\nsuffix", "---\n".len()),
        ("paragraph\ncontinued\n", "paragraph\n".len()),
        ("[link]\n\n[link]: target\n", "[link]\n".len()),
    ] {
        let rope = editxr_document::DocumentRope::from_bytes(source.as_bytes()).unwrap();
        let (request, context) = r1250_request(0..cut, 0..1, 0);
        assert!(
            matches!(
                MarkdownProjection::project_fragment(&rope, &request, Some(&context)),
                Err(FragmentError::ContextRequired)
            ),
            "source {source:?}"
        );
    }
}

// traceability: untraced - BPF-04 Markdown output and EGC limits fail without partial rows (EX-386).
// mutant: bypass shared output admission or split a wide glyph boundary.
#[test]
fn r1250_markdown_capacity_and_cluster_edges_are_typed() {
    let rope = editxr_document::DocumentRope::from_bytes("中 e\u{301}\n".as_bytes()).unwrap();
    let (mut request, context) = r1250_request(0..rope.len_bytes(), 0..1, 0);
    request.limits.output_bytes = 0;
    assert!(matches!(
        MarkdownProjection::project_fragment(&rope, &request, Some(&context)),
        Err(FragmentError::OutputLimit)
    ));
    request.limits = FragmentLimits::default();
    request.columns = 1..4;
    assert!(matches!(
        MarkdownProjection::project_fragment(&rope, &request, Some(&context)),
        Err(FragmentError::InvalidWindow)
    ));
}

/// The text the glyphs draw: each cluster's scalars, nothing for the
/// continuation of a wide one (F-003-STA-02).
fn glyph_text(glyphs: &[ProjectedGlyph]) -> String {
    glyphs.iter().map(ProjectedGlyph::text).collect()
}

// traceability: F-003-STA-01
#[test]
fn a_heading_hides_its_marker_and_goes_bold() {
    let src = "# Rendered Heading\n";
    let p = MarkdownProjection::scan(src);
    assert_eq!(p.kind(0), LineKind::Heading(1));

    let glyphs = p.project_line(0, "# Rendered Heading", None);
    assert_eq!(
        glyph_text(&glyphs),
        "Rendered Heading",
        "the '# ' marker must not reach the screen"
    );
    assert!(
        glyphs.iter().all(|g| g.modifiers.bold),
        "every heading glyph is bold"
    );
    assert!(
        glyphs.iter().all(|g| g.fg == Color::Indexed(4)),
        "heading text carries the heading colour"
    );
}

// traceability: F-009-UNW-02, F-003-STA-02 - malformed table fallback retains grapheme cell geometry
#[test]
fn malformed_table_row_fallback_preserves_wide_and_combining_clusters() {
    let projection = MarkdownProjection::scan("| a | b |\n|---|---|\n| x | y |\n");
    let row = "| 界e\u{301} |";
    let glyphs = projection.project_line(2, row, None);
    let expected = MarkdownProjection::scan(row).project_line(0, row, None);
    assert_eq!(glyph_text(&glyphs), row);
    assert!(!glyphs
        .iter()
        .any(|glyph| matches!(glyph.ch, '│' | '├' | '┼' | '┤')));
    assert_eq!(
        glyphs, expected,
        "the fallback must use the same clustered plain projection"
    );
    let wide = glyphs.iter().position(|glyph| glyph.ch == '界').unwrap();
    assert_eq!(glyphs[wide].columns, 2);
    assert_eq!(glyphs[wide + 1].columns, 0);
    assert_eq!(source_col_at(&glyphs, wide + 1), row.find('界').unwrap());
    assert_eq!(source_col_at(&glyphs, glyphs.len()), row.len());
    let valid = "| x | y |";
    assert!(projection
        .project_line(2, valid, None)
        .iter()
        .any(|glyph| glyph.ch == '│'));
}

// traceability: F-003-EVT-01
#[test]
fn the_caret_line_reveals_its_marker() {
    let p = MarkdownProjection::scan("# Rendered Heading\n");
    let glyphs = p.project_line(0, "# Rendered Heading", Some(3));
    assert_eq!(
        glyph_text(&glyphs),
        "# Rendered Heading",
        "the caret's own line shows the syntax it is editing"
    );
}

// traceability: F-003-STA-01
#[test]
fn hiding_a_marker_does_not_lose_the_bytes_behind_it() {
    // INV-008: the projection omits, it does not delete. Every surviving
    // glyph still names the source column it came from, and those columns
    // are exactly the ones after the marker.
    let p = MarkdownProjection::scan("## Two\n");
    let glyphs = p.project_line(0, "## Two", None);
    let cols: Vec<usize> = glyphs.iter().map(|g| g.source_col).collect();
    assert_eq!(cols, vec![3, 4, 5], "source columns survive the hiding");
}

// traceability: untraced - control: a '#' that is not a heading must survive
#[test]
fn a_hash_that_is_not_a_heading_is_left_alone() {
    for line in [
        "#NoSpace",
        "####### seven",
        "text # middle",
        "    # code indent",
    ] {
        let p = MarkdownProjection::scan(&format!("{line}\n"));
        assert_eq!(p.kind(0), LineKind::Plain, "{line:?} is not an ATX heading");
        let glyphs = p.project_line(0, line, None);
        assert_eq!(
            glyph_text(&glyphs),
            line,
            "{line:?} must reach the screen unchanged"
        );
    }
}

// traceability: F-003-STA-01
#[test]
fn every_atx_level_is_a_heading_and_seven_is_not() {
    for level in 1..=6u8 {
        let line = format!("{} Title", "#".repeat(usize::from(level)));
        let p = MarkdownProjection::scan(&format!("{line}\n"));
        assert_eq!(p.kind(0), LineKind::Heading(level), "{line:?}");
        assert_eq!(glyph_text(&p.project_line(0, &line, None)), "Title");
    }
    let p = MarkdownProjection::scan("####### Title\n");
    assert_eq!(p.kind(0), LineKind::Plain, "seven hashes is not a heading");
}

// traceability: F-011-UBI-01
#[test]
fn a_fenced_block_gets_a_background_and_its_body_is_not_markdown() {
    let src = "before\n```rust\n# not a heading\n```\nafter\n";
    let p = MarkdownProjection::scan(src);
    assert_eq!(p.kind(0), LineKind::Plain);
    assert_eq!(p.kind(1), LineKind::FenceDelimiter);
    assert_eq!(p.kind(2), LineKind::CodeBody);
    assert_eq!(p.kind(3), LineKind::FenceDelimiter);
    assert_eq!(p.kind(4), LineKind::Plain);

    let body = p.project_line(2, "# not a heading", None);
    assert_eq!(
        glyph_text(&body),
        "# not a heading",
        "a '#' inside a fence is code, not a heading"
    );
    assert!(
        body.iter().all(|g| g.bg == Color::Indexed(236)),
        "code carries a background"
    );
    assert!(
        body.iter().all(|g| !g.modifiers.bold),
        "code is not styled as a heading"
    );
}

// traceability: untraced - control: text outside a fence keeps the default background
#[test]
fn plain_text_keeps_the_default_background() {
    let p = MarkdownProjection::scan("just words\n");
    let glyphs = p.project_line(0, "just words", None);
    assert!(
        glyphs.iter().all(|g| g.bg == Color::Default),
        "ordinary prose must not be tinted; otherwise the code background \
         means nothing"
    );
}

// traceability: F-011-UBI-01
#[test]
fn inline_code_hides_its_backticks_and_keeps_its_background() {
    let p = MarkdownProjection::scan("use `cargo` now\n");
    let glyphs = p.project_line(0, "use `cargo` now", None);
    assert_eq!(glyph_text(&glyphs), "use cargo now");
    let tinted: String = glyphs
        .iter()
        .filter(|g| g.bg == Color::Indexed(236))
        .map(|g| g.ch)
        .collect();
    assert_eq!(tinted, "cargo", "exactly the code span is tinted");
}

// traceability: untraced - control: an unclosed backtick must not swallow text
#[test]
fn a_lone_backtick_is_left_alone() {
    let p = MarkdownProjection::scan("half `open here\n");
    let glyphs = p.project_line(0, "half `open here", None);
    assert_eq!(
        glyph_text(&glyphs),
        "half `open here",
        "an unclosed span is a typo in progress; swallowing the character \
         the author just typed is the worst thing an editor can do"
    );
}

// traceability: F-003-UBI-01
#[test]
fn the_caret_column_follows_the_glyphs_that_were_drawn() {
    let p = MarkdownProjection::scan("# Heading\n");

    // Caret off this line: the marker is hidden, so source col 2 ('H') is
    // screen col 0.
    let hidden = p.project_line(0, "# Heading", None);
    assert_eq!(caret_screen_col(&hidden, 2), 0);
    assert_eq!(caret_screen_col(&hidden, 3), 1);

    // Caret on this line: the marker is revealed, so the columns agree again.
    let shown = p.project_line(0, "# Heading", Some(2));
    assert_eq!(caret_screen_col(&shown, 2), 2);

    // Past the end sits one column after the last glyph.
    assert_eq!(caret_screen_col(&hidden, 99), hidden.len());
}

// traceability: untraced - an empty document must not panic or invent lines
#[test]
fn an_empty_document_projects_to_nothing() {
    let p = MarkdownProjection::scan("");
    assert_eq!(p.kind(0), LineKind::Plain);
    assert_eq!(
        p.project_line(0, "", None),
        [] as [crate::markdown_projection::ProjectedGlyph; 0]
    );
    assert_eq!(caret_screen_col(&[], 0), 0);
}

// traceability: untraced - CRLF must not leave a stray marker classification
#[test]
fn crlf_lines_classify_the_same_as_lf() {
    let p = MarkdownProjection::scan("# Title\r\n```\r\ncode\r\n```\r\n");
    assert_eq!(p.kind(0), LineKind::Heading(1));
    assert_eq!(p.kind(1), LineKind::FenceDelimiter);
    assert_eq!(p.kind(2), LineKind::CodeBody);
}

// traceability: untraced - an unclosed fence must not swallow the rest of the file
#[test]
fn an_unclosed_fence_still_ends_at_the_last_line() {
    let p = MarkdownProjection::scan("```\ncode\nmore\n");
    assert_eq!(p.kind(1), LineKind::CodeBody);
    assert_eq!(p.kind(2), LineKind::CodeBody);
    assert_eq!(p.len(), 4, "split('\\n') yields a trailing empty line");
}

// ---------------------------------------------------------------------------
// EX-RICH-RENDER-2: emphasis, lists, and the caret mapping.
// ---------------------------------------------------------------------------

// traceability: F-003-STA-01
#[test]
fn strong_and_emphasis_hide_their_markers_and_style_the_text() {
    let p = MarkdownProjection::scan("has **bold** and *slant* here\n");
    let glyphs = p.project_line(0, "has **bold** and *slant* here", None);
    assert_eq!(glyph_text(&glyphs), "has bold and slant here");

    let styled = |f: fn(&ProjectedGlyph) -> bool| -> String {
        glyphs
            .iter()
            .filter(|g| f(g))
            .map(|g| g.ch)
            .collect::<String>()
    };
    assert_eq!(styled(|g| g.modifiers.bold), "bold");
    assert_eq!(styled(|g| g.modifiers.italic), "slant");
}

// traceability: F-003-STA-01
#[test]
fn underscore_forms_behave_like_the_asterisk_forms() {
    let p = MarkdownProjection::scan("__wide__ and _thin_\n");
    let glyphs = p.project_line(0, "__wide__ and _thin_", None);
    assert_eq!(glyph_text(&glyphs), "wide and thin");
    let bold: String = glyphs
        .iter()
        .filter(|g| g.modifiers.bold)
        .map(|g| g.ch)
        .collect();
    let ital: String = glyphs
        .iter()
        .filter(|g| g.modifiers.italic)
        .map(|g| g.ch)
        .collect();
    assert_eq!(bold, "wide");
    assert_eq!(ital, "thin");
}

// traceability: F-003-STA-01
#[test]
fn a_double_marker_is_strong_and_not_two_empty_emphases() {
    // `**` must be scanned before `*`, or `**bold**` becomes emphasis around
    // an empty span and the text comes out bold-less with stray asterisks.
    let p = MarkdownProjection::scan("**bold**\n");
    let glyphs = p.project_line(0, "**bold**", None);
    assert_eq!(glyph_text(&glyphs), "bold");
    assert!(
        glyphs.iter().all(|g| g.modifiers.bold),
        "all of it is strong"
    );
    assert!(
        glyphs.iter().all(|g| !g.modifiers.italic),
        "and none of it is emphasis"
    );
}

// traceability: untraced - control: an unmatched emphasis marker must survive
#[test]
fn an_unmatched_emphasis_marker_is_left_alone() {
    for line in ["half *open here", "a ** b", "_lonely", "2 * 3 = 6"] {
        let p = MarkdownProjection::scan(&format!("{line}\n"));
        let glyphs = p.project_line(0, line, None);
        assert_eq!(
            glyph_text(&glyphs),
            line,
            "{line:?} has no matched span, so every byte must reach the screen"
        );
    }
}

// traceability: F-003-EVT-01
#[test]
fn a_revealed_line_shows_its_emphasis_markers_again() {
    let p = MarkdownProjection::scan("has **bold** here\n");
    let glyphs = p.project_line(0, "has **bold** here", Some(0));
    assert_eq!(glyph_text(&glyphs), "has **bold** here");
}

// traceability: F-003-STA-01
#[test]
fn a_bullet_replaces_the_marker_without_shifting_anything() {
    let p = MarkdownProjection::scan("- item one\n");
    assert_eq!(
        p.kind(0),
        LineKind::ListItem {
            indent: 0,
            marker_len: 2,
            ordered: false
        }
    );
    let glyphs = p.project_line(0, "- item one", None);
    assert_eq!(glyph_text(&glyphs), "\u{2022} item one");
    // The bullet occupies the marker's OWN column, so every later glyph still
    // names the source column it came from.
    assert_eq!(glyphs[0].source_col, 0, "the bullet sits on the marker");
    assert_eq!(glyphs[1].source_col, 1, "the kept space keeps its column");
    assert_eq!(
        glyphs[2].source_col, 2,
        "and the text keeps its own columns"
    );
}

fn drawn(source: &str, line: usize) -> String {
    let p = MarkdownProjection::scan(source);
    let text = source.lines().nth(line).unwrap_or("");
    glyph_text(&p.project_line(line, text, None))
}

// traceability: untraced - #537 thematic break projection; spec/traceability/features.yaml is protected
#[test]
fn a_thematic_break_draws_one_rule_glyph_per_source_char_and_reveals_on_the_caret() {
    for (src, shown) in [
        ("a\n\n---", "\u{2500}\u{2500}\u{2500}"),
        ("***", "\u{2500}\u{2500}\u{2500}"),
        ("___", "\u{2500}\u{2500}\u{2500}"),
        ("- - -", "\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}"),
        ("  ----", "  \u{2500}\u{2500}\u{2500}\u{2500}"),
    ] {
        let line = src.lines().count() - 1;
        assert_eq!(drawn(src, line), shown.trim_end(), "{src:?}");
    }
    let p = MarkdownProjection::scan("- - -");
    assert_eq!(p.kind(0), LineKind::ThematicBreak);
    assert_eq!(glyph_text(&p.project_line(0, "- - -", Some(0))), "- - -");
    let glyphs = p.project_line(0, "- - -", None);
    assert_eq!(
        glyphs.iter().map(|g| g.source_col).collect::<Vec<_>>(),
        [0, 1, 2, 3, 4]
    );
}

// traceability: untraced - #537 thematic break context rules; spec/traceability/features.yaml is protected
#[test]
fn a_dash_run_under_a_paragraph_or_in_front_matter_is_not_a_rule() {
    // A setext underline (#542) is hidden, not drawn as a rule; front matter
    // delimiters stay literal.
    assert_eq!(drawn("Title\n-----", 1), "");
    assert_eq!(
        MarkdownProjection::scan("Title\n-----").kind(1),
        LineKind::SetextUnderline(2)
    );
    assert_eq!(drawn("---\ntitle: x\n---\nbody", 0), "---");
    assert_eq!(drawn("---\ntitle: x\n---\nbody", 2), "---");
    // A star run under a paragraph is a rule, and an unclosed `---` on line one is too.
    assert_eq!(drawn("Title\n***", 1), "\u{2500}\u{2500}\u{2500}");
    assert_eq!(drawn("---\nno close", 0), "\u{2500}\u{2500}\u{2500}");
    // An unclosed `---` leaves later rules alone, and a rule after a fence is a rule.
    assert_eq!(drawn("---\nintro\n\n***", 3), "\u{2500}\u{2500}\u{2500}");
    assert_eq!(
        drawn("---\nintro\n\n- - -", 3),
        "\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}"
    );
    assert_eq!(
        drawn("para\n```\nx\n```\n---", 4),
        "\u{2500}\u{2500}\u{2500}"
    );
    assert_eq!(
        drawn("```\nx\n```\n---\nfoo", 3),
        "\u{2500}\u{2500}\u{2500}"
    );
    // The closing fence is the next `---` or `...` anywhere, as `parse_front_matter`
    // reads it (a blank line or a setext underline does not stop it), so both
    // fences stay literal; the line after a fence is not under a paragraph.
    assert_eq!(drawn("---\n\ntext\n\n---", 0), "---");
    assert_eq!(drawn("---\n\ntext\n\n---", 4), "---");
    assert_eq!(drawn("---\nintro\n\nTitle\n---", 4), "---");
    assert_eq!(
        drawn("---\na: b\n---\n-----", 3),
        "\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}"
    );
    // A stale line that is not the scanned one cannot panic the quote path.
    let p = MarkdownProjection::scan("> a");
    assert_eq!(
        glyph_text(&p.project_line(0, "x\u{e9}\u{e9}", None)),
        "x\u{e9}\u{e9}"
    );
    // Not breaks: two marks, mixed marks, trailing text, four-space indent.
    for src in ["--", "-*-", "--- x", "    ---", "-- -x", "\t---"] {
        assert_ne!(
            MarkdownProjection::scan(src).kind(0),
            LineKind::ThematicBreak,
            "{src:?}"
        );
    }
}

// traceability: untraced - #536 block quote projection; spec/traceability/features.yaml is protected
#[test]
fn a_block_quote_draws_a_bar_for_each_marker_and_projects_its_content() {
    assert_eq!(drawn("> quote", 0), "\u{2502} quote");
    assert_eq!(drawn("> > inner", 0), "\u{2502} \u{2502} inner");
    assert_eq!(drawn(">no space", 0), "\u{2502}no space");
    assert_eq!(drawn("> **bold** in", 0), "\u{2502} bold in");
    assert_eq!(drawn("> - item", 0), "\u{2502} \u{2022} item");
    assert_eq!(drawn("> - [x] done", 0), "\u{2502} \u{2022} \u{2611} done");
    assert_eq!(drawn("   > three", 0), "   \u{2502} three");
    assert_eq!(
        MarkdownProjection::scan("    > code").kind(0),
        LineKind::Plain
    );
    let line = "> **b** x";
    let p = MarkdownProjection::scan(line);
    assert_eq!(glyph_text(&p.project_line(0, line, Some(2))), line);
    let glyphs = p.project_line(0, line, None);
    // `b` is drawn on screen column 2 and maps back to source byte 4.
    assert_eq!(glyphs[2].ch, 'b');
    assert_eq!(source_col_at(&glyphs, 2), 4);
    assert_eq!(caret_screen_col(&glyphs, 4), 2);
    assert!(glyphs[2].modifiers.bold);
}

// traceability: untraced - #536 lazy block quote continuation; manifest is protected
#[test]
fn a_lazy_quote_continuation_draws_a_bar_without_changing_source_bytes() {
    let source = "> opening\nlazy **bold**\nmore\n\noutside\n";
    let projection = MarkdownProjection::scan(source);
    assert_eq!(
        glyph_text(&projection.project_line(1, "lazy **bold**", None)),
        "│lazy bold"
    );
    assert_eq!(
        glyph_text(&projection.project_line(2, "more", None)),
        "│more"
    );
    assert_eq!(
        glyph_text(&projection.project_line(1, "lazy **bold**", Some(0))),
        "lazy **bold**"
    );
    assert_eq!(
        glyph_text(&projection.project_raw_line(1, "lazy **bold**")),
        "lazy **bold**"
    );
    assert_eq!(
        glyph_text(&projection.project_line(4, "outside", None)),
        "outside"
    );
    assert_eq!(
        source_col_at(&projection.project_line(1, "lazy **bold**", None), 1),
        0
    );
}

// traceability: untraced - #536 quote continuation must stop at interrupting blocks
#[test]
fn lazy_quote_continuation_stops_at_a_new_block_or_blank() {
    assert_eq!(drawn("> q\nlazy", 1), "│lazy");
    for source in [
        "> q\n\noutside",
        "> q\n# heading\noutside",
        "> q\n---\noutside",
        "> q\n- item\noutside",
    ] {
        let last = source.lines().count() - 1;
        assert_eq!(drawn(source, last), "outside", "{source:?}");
    }
    assert_eq!(
        drawn("- list\nlazy", 1),
        "lazy",
        "list continuation is not a quote"
    );
}

// traceability: untraced - #536 lazy quote requires an open inner paragraph
#[test]
fn a_quote_without_an_open_paragraph_does_not_take_a_lazy_line() {
    for source in [
        "> # heading\nfoo",
        "> ---\nfoo",
        ">\nfoo",
        ">     code\nfoo",
        "> [a]: u\nfoo",
        "> ```\n> x\n> ```\nfoo",
    ] {
        let last = source.lines().count() - 1;
        assert_eq!(drawn(source, last), "foo", "{source:?}");
    }
}

// traceability: untraced - #536 lazy quote inherits all nesting levels
#[test]
fn a_lazy_line_keeps_the_previous_quote_depth_and_paragraph_rules() {
    assert_eq!(drawn("> > deep\nlazy", 1), "││lazy");
    assert_eq!(drawn("> - item\nlazy", 1), "│lazy");
    assert_eq!(drawn("> q\n[a]: u", 1), "│[a]: u");
    assert_eq!(kinds_of("> q\nlazy\n---")[2], LineKind::ThematicBreak);
    assert_eq!(drawn("> a\nb\\\nc", 1), "│b");
}

// traceability: untraced - #536 a lazy line takes the open paragraph's quote depth, not the last explicit line's; manifest is protected
#[test]
fn a_lazy_line_takes_the_open_paragraph_depth_not_the_last_explicit_depth() {
    // The paragraph opened at depth 2; `> b` continues it at one marker.
    assert_eq!(drawn("> > a\n> b\nlazy", 2), "\u{2502}\u{2502}lazy");
    // Control: a one-deep paragraph stays one-deep.
    assert_eq!(drawn("> a\nlazy", 1), "\u{2502}lazy");
    // A deeper later marker opens a nested quote, so the deeper depth wins.
    assert_eq!(drawn("> a\n> > b\nlazy", 2), "\u{2502}\u{2502}lazy");
    // A blank quote line ends the paragraph; the next one starts at its own depth.
    assert_eq!(drawn("> > a\n>\n> b\nlazy", 3), "\u{2502}lazy");
    // A blank line outside any quote ends it too.
    assert_eq!(drawn("> > a\n> b\n\n> c\nlazy", 4), "\u{2502}lazy");
    // A non-quote block also clears the previous nested paragraph depth.
    assert_eq!(drawn("> > a\n# h\n> b\nlazy", 3), "\u{2502}lazy");
}

// traceability: untraced - #536 a block starter does not inherit the open paragraph's deeper depth; manifest is protected
#[test]
fn a_block_starter_in_a_quote_ends_the_inner_paragraph_depth() {
    // A list item opens a block in the outer quote; its lazy line is one deep.
    assert_eq!(drawn("> > a\n> - b\nlazy", 2), "\u{2502}lazy");
    assert_eq!(drawn("> > a\n> 1. b\nlazy", 2), "\u{2502}lazy");
    assert_eq!(drawn("> > a\n> 1.  b\nlazy", 2), "\u{2502}lazy");
    assert_eq!(drawn("> > a\n> 1.\tb\nlazy", 2), "\u{2502}lazy");
    assert_eq!(drawn("> > a\n> 01. b\nlazy", 2), "\u{2502}lazy");
    assert_eq!(drawn("> > a\n> 1) b\nlazy", 2), "\u{2502}lazy");
    // Known divergence from cmark/commonmark.js: when an explicit quote line
    // drops below the paragraph's open depth, this projection keeps empty and
    // non-1 ordered list-like lines at the paragraph depth.
    // Ordered items after 1 and empty markers therefore continue here.
    assert_eq!(drawn("> > a\n> 2. b\nlazy", 2), "\u{2502}\u{2502}lazy");
    assert_eq!(drawn("> > a\n> 0. b\nlazy", 2), "\u{2502}\u{2502}lazy");
    assert_eq!(drawn("> > a\n> 2) b\nlazy", 2), "\u{2502}\u{2502}lazy");
    assert_eq!(drawn("> > a\n> 10. b\nlazy", 2), "\u{2502}\u{2502}lazy");
    assert_eq!(
        drawn("> > a\n> 999999999. b\nlazy", 2),
        "\u{2502}\u{2502}lazy"
    );
    assert_eq!(
        drawn("> > a\n> 1000000000. b\nlazy", 2),
        "\u{2502}\u{2502}lazy"
    );
    assert_eq!(drawn("> > a\n> 000000001. b\nlazy", 2), "\u{2502}lazy");
    assert_eq!(
        drawn("> > a\n> 0000000001. b\nlazy", 2),
        "\u{2502}\u{2502}lazy"
    );
    assert_eq!(drawn("> > a\n> -\nlazy", 2), "\u{2502}\u{2502}lazy");
    assert_eq!(drawn("> > a\n> - \nlazy", 2), "\u{2502}\u{2502}lazy");
    assert_eq!(drawn("> > a\n> 1. \nlazy", 2), "\u{2502}\u{2502}lazy");
    assert_eq!(drawn("> > a\n> -\tx\nlazy", 2), "\u{2502}lazy");
    assert_eq!(drawn("> > a\n>    - b\nlazy", 2), "\u{2502}lazy");
    assert_eq!(drawn("> > a\n> - \u{00a0}\nlazy", 2), "\u{2502}lazy");
    // A four-space list-looking line remains paragraph content, like any
    // other four-space-indented line.
    assert_eq!(drawn("> > a\n>     - b\nlazy", 2), "\u{2502}\u{2502}lazy");
    assert_eq!(drawn("> > a\n>     1. b\nlazy", 2), "\u{2502}\u{2502}lazy");
    // A tab expands to the next source-column tab stop; after quote prefixes
    // these tabs leave fewer than four columns and interrupt the paragraph.
    assert!(!list_item_can_interrupt_paragraph("\t- b", 0, None));
    assert_eq!(drawn("> > a\n> \t- b\nlazy", 2), "\u{2502}lazy");
    assert_eq!(drawn("> > a\n>\t- b\nlazy", 2), "\u{2502}lazy");
    assert_eq!(drawn("> > a\n>\t - b\nlazy", 2), "\u{2502}lazy");
    assert_eq!(drawn("> > a\n>\t  - b\nlazy", 2), "\u{2502}\u{2502}lazy");
    assert_eq!(
        drawn("> > > a\n>\t> \t- b\nlazy", 2),
        "\u{2502}\u{2502}lazy"
    );
    let nested_quote = ">	> x";
    let projection = MarkdownProjection::scan(&format!("{nested_quote}\n"));
    assert_eq!(projection.kind(0), LineKind::BlockQuote { prefix_len: 4 });
    let glyphs = projection.project_line(0, nested_quote, None);
    assert_eq!(glyph_text(&glyphs), "\u{2502}\t\u{2502} x");
    assert_eq!(
        glyphs
            .iter()
            .map(|glyph| glyph.source_col)
            .collect::<Vec<_>>(),
        [0, 1, 2, 3, 4],
        "quote bars and kept tab preserve each prefix byte's source offset"
    );
    // A heading, a thematic break or a fence cannot continue lazily.
    assert_eq!(drawn("> > a\n> # h\nlazy", 2), "lazy");
    assert_eq!(drawn("> > a\n> ---\nlazy", 2), "lazy");
    assert_eq!(drawn("> > a\n> ```\nx", 2), "x");
    // Indented text cannot interrupt a paragraph: it continues at depth 2.
    assert_eq!(drawn("> > a\n>     b\nlazy", 2), "\u{2502}\u{2502}lazy");
    // An HTML block ends the paragraph.
    assert_eq!(drawn("> > a\n> <div>\nlazy", 2), "lazy");
    // A lone type-7 tag cannot interrupt an open paragraph.
    assert_eq!(drawn("> > a\n> <span>\nlazy", 2), "\u{2502}\u{2502}lazy");
    // Setext-looking quote content is not recognized as a setext heading inside the quote container.
    assert_eq!(drawn("> > a\n> ===\nlazy", 2), "\u{2502}\u{2502}lazy");
    // Known divergence: this scanner does not treat quote-prefixed GFM table
    // rows as paragraph interrupters; they continue the paragraph's depth.
    assert_eq!(
        drawn("> > a\n> | x |\n> | - |\nlazy", 3),
        "\u{2502}\u{2502}lazy"
    );
}

// traceability: untraced - #536b cmark optional quote-space consumes one tab column; manifest is protected
#[test]
fn cmark_tab_after_nested_quote_marker_leaves_only_its_residual_width() {
    // cmark 0.31.2: the tab starts at column 3 and reaches column 4, so the
    // quote-space consumes its full width and the list starts at indent zero.
    assert_eq!(drawn("> > > a\n> >\t- x\nlazy", 2), "\u{2502}\u{2502}lazy");
}

// traceability: untraced - #536b cmark recognizes nested quote after whitespace columns; manifest is protected
#[test]
fn cmark_tabbed_indentation_before_nested_quote_is_recognized() {
    // cmark 0.31.2: after the consumed quote-space, this tab reaches column 4
    // and opens a nested quote; its lazy continuation has two bars.
    assert_eq!(drawn("> a\n> \t> x\nlazy", 2), "\u{2502}\u{2502}lazy");
}

// traceability: untraced - #536b pins cmark tab-stop behavior after quote markers; manifest mapping is outside this slice
#[test]
fn cmark_quote_tab_stop_list_interruptions_keep_their_container_depth() {
    // Grouped tab-stop boundary comparison: the first two controls intentionally
    // repeat the standalone tab tests above; the third crosses to four residual columns.
    // cmark 0.31.2 confirms these tab placements: the col-3 tab is wholly
    // consumed as quote-space, the middle tab opens a nested quote, and the
    // second successive tab adds four columns so the list cannot interrupt.
    assert_eq!(drawn("> > > a\n> >\t- x\nlazy", 2), "\u{2502}\u{2502}lazy");
    assert_eq!(drawn("> a\n> \t> x\nlazy", 2), "\u{2502}\u{2502}lazy");
    assert_eq!(
        drawn("> > > a\n> >\t\t- x\nlazy", 2),
        "\u{2502}\u{2502}\u{2502}lazy"
    );
}

// traceability: untraced - #536b accepts up to three residual quote-indent columns; manifest mapping is outside this slice
#[test]
fn cmark_nested_quote_accepts_three_residual_indent_columns() {
    // cmark 0.31.2 nests both forms: the quote consumes one optional column,
    // leaving three columns of indentation before the nested marker.
    assert_eq!(drawn("> a\n>    > x\nlazy", 2), "\u{2502}\u{2502}lazy");
    assert_eq!(drawn("> a\n> \t > x\nlazy", 2), "\u{2502}\u{2502}lazy");
}

// traceability: untraced - #536b rejects a nested marker at four residual columns; manifest mapping is outside this slice
#[test]
fn cmark_nested_quote_rejects_four_residual_indent_columns() {
    // cmark 0.31.2 leaves this marker in the paragraph because indentation is
    // four columns after the quote's consumed optional space.
    assert_eq!(drawn("> a\n>     > x\nlazy", 2), "\u{2502}lazy");
}

// traceability: untraced - #536b tab branch accepts three residual quote-indent columns; manifest mapping is outside this slice
#[test]
fn cmark_tab_branch_nested_quote_accepts_three_residual_indent_columns() {
    // cmark 0.31.2: after the quote consumes one tab column, the tab and space
    // leave three columns before the nested marker.
    assert_eq!(drawn("> a\n>\t > x\nlazy", 2), "\u{2502}\u{2502}lazy");
}

// traceability: untraced - #536b tab branch rejects four residual quote-indent columns; manifest mapping is outside this slice
#[test]
fn cmark_tab_branch_nested_quote_rejects_four_residual_indent_columns() {
    // cmark 0.31.2: two spaces after the tab leave four residual columns, so
    // the marker stays in the paragraph at depth one.
    assert_eq!(drawn("> a\n>\t  > x\nlazy", 2), "\u{2502}lazy");
}

// traceability: untraced - #536b cmark expands consecutive tabs from successive tab stops; manifest is protected
#[test]
fn cmark_consecutive_quote_tabs_expand_from_successive_tab_stops() {
    // cmark 0.31.2: the second tab starts at column 4, leaving four columns
    // before the list marker, so it stays paragraph content at depth three.
    assert_eq!(
        drawn("> > > a\n> >\t\t- x\nlazy", 2),
        "\u{2502}\u{2502}\u{2502}lazy"
    );
}

// traceability: untraced - #536b pins CommonMark type-7 paragraph continuation; manifest mapping is outside this slice
#[test]
fn a_type_seven_tag_inside_a_quote_keeps_the_open_paragraph_depth() {
    // CommonMark §4.6 type 7 cannot interrupt an open paragraph; cmark 0.31.2
    // reports this exact tag as html_inline in the nested paragraph. Pin the
    // resulting lazy quote depth in the source-oriented projection.
    assert_eq!(drawn("> > a\n> <span>\nlazy", 2), "\u{2502}\u{2502}lazy");
}

// traceability: untraced - #536 a quote fence cannot leak its depth to a later shallower paragraph; manifest is protected
#[test]
fn a_quote_fence_depth_does_not_leak_into_a_later_paragraph() {
    assert_eq!(drawn("> > ```\n> > x\n> b\nlazy", 3), "│lazy");
    assert_eq!(drawn("> > a\n> > ```\n> > x\n> b\nlazy", 4), "│lazy");
    assert_eq!(
        drawn("> > a\n> > ```\n> > x\n> > ```\n> b\nlazy", 5),
        "│lazy"
    );
}

// traceability: untraced - #538 task checkbox projection; spec/traceability/features.yaml is protected
#[test]
fn a_task_marker_draws_a_box_and_only_a_whole_marker_does() {
    assert_eq!(drawn("- [ ] todo", 0), "\u{2022} \u{2610} todo");
    assert_eq!(drawn("- [x] done", 0), "\u{2022} \u{2611} done");
    assert_eq!(drawn("* [X] Done", 0), "\u{2022} \u{2611} Done");
    assert_eq!(drawn("1. [ ] ordered", 0), "1. \u{2610} ordered");
    assert_eq!(drawn("- [ ]", 0), "\u{2022} \u{2610}");
    // Not tasks: another letter, no space after, a link, a marker outside a list.
    assert_eq!(drawn("- [y] no", 0), "\u{2022} [y] no");
    assert_eq!(drawn("- [ ]x", 0), "\u{2022} [ ]x");
    assert_eq!(drawn("- [x](u) link", 0), "\u{2022} x link");
    assert_eq!(drawn("[ ] loose", 0), "[ ] loose");
    // The caret line shows the bytes, and the box sits on the `[` column.
    let line = "- [x] done";
    let p = MarkdownProjection::scan(line);
    assert_eq!(glyph_text(&p.project_line(0, line, Some(0))), line);
    let glyphs = p.project_line(0, line, None);
    assert_eq!(glyphs[2].source_col, 2);
    assert_eq!(
        source_col_at(&glyphs, 3),
        5,
        "after the box comes the space after `]`"
    );
}

// traceability: F-003-STA-01
#[test]
fn every_bullet_marker_is_accepted_and_indent_is_kept() {
    for (line, indent) in [
        ("- a", 0),
        ("* a", 0),
        ("+ a", 0),
        ("-\titem", 0),
        ("    - a", 4),
    ] {
        let p = MarkdownProjection::scan(&format!("{line}\n"));
        assert_eq!(
            p.kind(0),
            LineKind::ListItem {
                indent,
                marker_len: 2,
                ordered: false
            },
            "{line:?}"
        );
        let glyphs = p.project_line(0, line, None);
        let text = glyph_text(&glyphs);
        assert!(
            text.starts_with(&" ".repeat(indent)),
            "indent kept in {text:?}"
        );
        assert!(text.contains('\u{2022}'), "bullet drawn in {text:?}");
        if line == "-\titem" {
            assert_eq!(text, "\u{2022}\titem", "tab separator is preserved");
        }
    }
}

// traceability: F-003-STA-01
#[test]
fn an_ordered_marker_keeps_its_digits_and_takes_the_heading_colour() {
    for line in ["1. first", "1.\tfirst"] {
        let p = MarkdownProjection::scan(&format!("{line}\n"));
        assert_eq!(
            p.kind(0),
            LineKind::ListItem {
                indent: 0,
                marker_len: 3,
                ordered: true
            }
        );
        let glyphs = p.project_line(0, line, None);
        assert_eq!(
            glyph_text(&glyphs),
            line,
            "the number is content the author chose; it is not hidden"
        );
        assert_eq!(glyphs[0].fg, Color::Indexed(4), "but it reads as structure");
    }
}

// traceability: untraced - control: a dash that is not a list marker must survive
#[test]
fn a_dash_without_a_space_is_not_a_list() {
    for line in [
        "-word",
        "--",
        "a - b",
        "1.no-space",
        "1234567890. x",
        "1.\u{00a0}b",
        "1.\u{3000}b",
        "-\u{00a0}b",
        "-\u{3000}b",
    ] {
        let p = MarkdownProjection::scan(&format!("{line}\n"));
        assert_eq!(p.kind(0), LineKind::Plain, "{line:?} is not a list item");
        assert_eq!(glyph_text(&p.project_line(0, line, None)), line);
    }
    let line = "123456789. x";
    let p = MarkdownProjection::scan(&format!("{line}\n"));
    assert_eq!(
        p.kind(0),
        LineKind::ListItem {
            indent: 0,
            marker_len: 11,
            ordered: true
        },
        "nine digits remain within the supported ordered-marker boundary"
    );
}

// traceability: F-003-UBI-01
#[test]
fn normalising_moves_a_caret_out_of_hidden_syntax_and_nothing_else() {
    let line = "# Rendered Heading";
    let p = MarkdownProjection::scan("# Rendered Heading\n");
    let glyphs = p.project_line(0, line, None);

    // Inside the hidden marker: the reader is looking at the 'R', which is
    // source column 2, so that is where their keystroke belongs.
    assert_eq!(normalise_source_col(&glyphs, 0, line.len()), 2);
    assert_eq!(normalise_source_col(&glyphs, 1, line.len()), 2);

    // Anywhere visible: untouched.
    assert_eq!(normalise_source_col(&glyphs, 2, line.len()), 2);
    assert_eq!(normalise_source_col(&glyphs, 9, line.len()), 9);

    // At or past the end: the end of the line. End-of-line editing was
    // already correct before this function existed -- a hidden marker BEHIND
    // the caret costs nothing -- and a caret beyond the end is clamped to a
    // column that exists rather than left pointing into space.
    assert_eq!(normalise_source_col(&glyphs, 18, line.len()), 18);
    assert_eq!(normalise_source_col(&glyphs, 99, line.len()), 18);
}

// traceability: F-003-UBI-01
#[test]
fn normalising_is_a_no_op_when_nothing_is_hidden() {
    // The property that makes it safe to apply unconditionally on the edit
    // path: a line with no hidden syntax must come back unchanged at EVERY
    // column, or the fix would move carets it has no business moving.
    let line = "just plain words";
    let p = MarkdownProjection::scan("just plain words\n");
    let glyphs = p.project_line(0, line, None);
    for col in 0..=line.len() {
        assert_eq!(
            normalise_source_col(&glyphs, col, line.len()),
            col,
            "column {col}"
        );
    }
    // Beyond the line it clamps to a column that exists, rather than leaving
    // the caret pointing past the end.
    assert_eq!(
        normalise_source_col(&glyphs, line.len() + 4, line.len()),
        line.len()
    );
}

// traceability: F-003-UBI-01
#[test]
fn the_two_mappings_are_inverses_wherever_a_glyph_was_drawn() {
    for line in [
        "# Rendered Heading",
        "has **bold** and *slant*",
        "- item one",
        "1. first",
        "plain text",
    ] {
        let p = MarkdownProjection::scan(&format!("{line}\n"));
        let glyphs = p.project_line(0, line, None);
        for (screen_col, glyph) in glyphs.iter().enumerate() {
            assert_eq!(
                source_col_at(&glyphs, screen_col),
                glyph.source_col,
                "{line:?}: screen {screen_col} -> source"
            );
            assert_eq!(
                caret_screen_col(&glyphs, glyph.source_col),
                screen_col,
                "{line:?}: source {} -> screen",
                glyph.source_col
            );
        }
    }
}

// traceability: F-003-UBI-01
#[test]
fn normalising_always_lands_on_a_column_that_was_drawn() {
    // The guarantee the edit path depends on: whatever column the caret holds,
    // the normalised column is one the reader can actually see (or the end of
    // the line). A normalisation that landed on hidden syntax would put the
    // keystroke back where it could not be seen.
    for line in ["# Heading", "- item", "1. first", "has **bold** here"] {
        let p = MarkdownProjection::scan(&format!("{line}\n"));
        let glyphs = p.project_line(0, line, None);
        let visible: Vec<usize> = glyphs.iter().map(|g| g.source_col).collect();
        for col in 0..line.chars().count() {
            let landed = normalise_source_col(&glyphs, col, line.len());
            assert!(
                visible.contains(&landed) || landed >= line.chars().count(),
                "{line:?}: caret {col} normalised to {landed}, which is not drawn"
            );
        }
    }
}

// traceability: F-011-UBI-01
#[test]
fn a_fence_is_closed_only_by_its_own_delimiter() {
    // Finding 6: "~~~ / # in / ``` / # after" -- #150 let the backticks close
    // the tilde fence, so "# after", which is still code, drew as a heading
    // with its '#' hidden. A closing fence must use the same character and be
    // at least as long.
    let p = MarkdownProjection::scan("~~~\n# in\n```\n# after\n");
    assert_eq!(p.kind(0), LineKind::FenceDelimiter, "the ~~~ opens");
    assert_eq!(p.kind(1), LineKind::CodeBody);
    assert_eq!(
        p.kind(2),
        LineKind::CodeBody,
        "``` does not close a ~~~ fence"
    );
    assert_eq!(
        p.kind(3),
        LineKind::CodeBody,
        "so '# after' is still code, not a heading"
    );
    assert_eq!(
        glyph_text(&p.project_line(3, "# after", None)),
        "# after",
        "and its '#' is never hidden"
    );
}

// traceability: F-011-UBI-01
#[test]
fn a_shorter_run_does_not_close_a_longer_fence() {
    let p = MarkdownProjection::scan("````\ncode\n```\nstill code\n````\nout\n");
    assert_eq!(p.kind(2), LineKind::CodeBody, "three cannot close four");
    assert_eq!(p.kind(3), LineKind::CodeBody);
    assert_eq!(p.kind(4), LineKind::FenceDelimiter, "four closes four");
    assert_eq!(p.kind(5), LineKind::Plain);
}

// traceability: F-011-UBI-01
#[test]
fn a_double_backtick_span_keeps_the_backtick_inside_it() {
    // Finding 6: pairing single backticks turned "a ``b`c`` d" into
    // "a bc` d" -- one backtick the author typed was hidden and one that was
    // a delimiter was shown.
    let p = MarkdownProjection::scan("a ``b`c`` d\n");
    let glyphs = p.project_line(0, "a ``b`c`` d", None);
    assert_eq!(glyph_text(&glyphs), "a b`c d");
    let tinted: String = glyphs
        .iter()
        .filter(|g| g.bg == Color::Indexed(236))
        .map(|g| g.ch)
        .collect();
    assert_eq!(tinted, "b`c", "the content, backtick and all");
}

// traceability: F-003-STA-01
#[test]
fn a_backslash_escaped_star_is_literal_text() {
    // Finding 5. An author writes `\*not em\*` precisely so the asterisks
    // survive. #150 matched the delimiters anyway, hid both, and italicised
    // the middle -- the editor eating the one character the backslash was
    // written to protect.
    let src = r"\*not em\*";
    let p = MarkdownProjection::scan("\\*not em\\*\n");
    let glyphs = p.project_line(0, src, None);
    assert_eq!(
        glyph_text(&glyphs),
        "*not em*",
        "an escaped delimiter is ordinary text: the backslashes are hidden (#547), the stars stay"
    );
    assert_eq!(
        glyph_text(&p.project_line(0, src, Some(0))),
        src,
        "the caret line shows the escapes"
    );
    assert!(
        glyphs.iter().all(|g| !g.modifiers.italic),
        "and nothing between the escaped markers is emphasised"
    );
}

// traceability: untraced - control: the escape must be ODD backslashes only
#[test]
fn an_escaped_backslash_does_not_escape_the_star_after_it() {
    // The control for the test above. `\\*em*` is an escaped BACKSLASH
    // followed by a real emphasis span: two backslashes cancel, so the `*`
    // is live. An implementation that gave up on any preceding backslash
    // would pass the test above and fail this one.
    let src = r"\\*em*";
    let p = MarkdownProjection::scan("\\\\*em*\n");
    let glyphs = p.project_line(0, src, None);
    assert_eq!(
        glyph_text(&glyphs),
        r"\em",
        "the emphasis delimiters are hidden, and one of the two backslashes (the escape) is"
    );
    assert!(
        glyphs
            .iter()
            .filter(|g| g.ch == 'e' || g.ch == 'm')
            .all(|g| g.modifiers.italic),
        "and the span between them is emphasised"
    );
}

// traceability: F-011-UBI-01
#[test]
fn a_fence_run_closed_on_its_own_line_does_not_open_a_block() {
    // Finding 5. "```js```" on one line is inline code in CommonMark; #150
    // read the leading run as a fence opener, so the block never closed and
    // EVERY line below it -- headings included -- drew as code body. One
    // stray line stopped the rest of the document rendering.
    let p = MarkdownProjection::scan("```js```\n# after\ntext\n");
    assert_ne!(
        p.kind(0),
        LineKind::FenceDelimiter,
        "a run closed on its own line is not a fence opener"
    );
    assert_eq!(
        p.kind(1),
        LineKind::Heading(1),
        "so the line below it is still a heading"
    );
    assert_eq!(p.kind(2), LineKind::Plain);
}

// traceability: untraced - control: a real opener still opens
#[test]
fn a_fence_opener_that_ends_its_line_still_opens_a_block() {
    // The control. `too_clever` would be a fence_delimiter that never fires;
    // an info string after the run is normal and must still open the block.
    let p = MarkdownProjection::scan("```js\n# in\n```\n# after\n");
    assert_eq!(p.kind(0), LineKind::FenceDelimiter, "```js opens");
    assert_eq!(p.kind(1), LineKind::CodeBody, "and '# in' is code");
    assert_eq!(p.kind(2), LineKind::FenceDelimiter, "``` closes");
    assert_eq!(p.kind(3), LineKind::Heading(1), "'# after' is a heading");
}

// traceability: F-057-STA-01 - EX-VIEW-TOGGLE (#236 / A-VT5): delimiter syntax highlighting in core
#[test]
fn raw_view_reveals_delimiters_with_distinct_delimiter_fg() {
    let p = MarkdownProjection::scan("# Title\n- item\n**bold**\n```rust\n");

    // Heading: delimiter "# " gets DELIMITER_FG, content "Title" gets heading_fg(1)
    let heading_glyphs = p.project_raw_line(0, "# Title");
    assert_eq!(glyph_text(&heading_glyphs), "# Title");
    assert_eq!(heading_glyphs[0].fg, Color::Indexed(DELIMITER_FG));
    assert_eq!(heading_glyphs[1].fg, Color::Indexed(DELIMITER_FG));
    assert_eq!(heading_glyphs[2].fg, Color::Indexed(heading_fg(1)));
    assert_ne!(heading_glyphs[0].fg, heading_glyphs[2].fg);

    // List item: delimiter "- " gets DELIMITER_FG, content "item" gets plain style
    let list_glyphs = p.project_raw_line(1, "- item");
    assert_eq!(glyph_text(&list_glyphs), "- item");
    assert_eq!(list_glyphs[0].fg, Color::Indexed(DELIMITER_FG));
    assert_eq!(list_glyphs[1].fg, Color::Indexed(DELIMITER_FG));
    assert_eq!(list_glyphs[2].fg, Color::Default);
    assert_ne!(list_glyphs[0].fg, list_glyphs[2].fg);

    // Inline strong: delimiters "**" get DELIMITER_FG, content "bold" gets Default fg + bold modifier
    let strong_glyphs = p.project_raw_line(2, "**bold**");
    assert_eq!(glyph_text(&strong_glyphs), "**bold**");
    assert_eq!(strong_glyphs[0].fg, Color::Indexed(DELIMITER_FG));
    assert_eq!(strong_glyphs[1].fg, Color::Indexed(DELIMITER_FG));
    assert_eq!(strong_glyphs[2].fg, Color::Default);
    assert!(strong_glyphs[2].modifiers.bold);
    assert_ne!(strong_glyphs[0].fg, strong_glyphs[2].fg);

    // Fence delimiter: "```rust" gets DELIMITER_FG
    let fence_glyphs = p.project_raw_line(3, "```rust");
    assert_eq!(glyph_text(&fence_glyphs), "```rust");
    assert_eq!(fence_glyphs[0].fg, Color::Indexed(DELIMITER_FG));
}

// traceability: F-057-STA-01 - the rendered view, engaged lines and fence lines included, never carries the delimiter style
#[test]
fn rendered_view_never_carries_the_delimiter_style() {
    // Enumeration source: one line of every construct the raw view styles
    // (heading, list item, strong, emphasis, inline code, fence open and
    // close), projected through `project_line` both unengaged (`None`) and
    // engaged (`Some(0)`). No glyph of any of them may use DELIMITER_FG.
    let src = "# Title\n- item\n**bold** *em* `code`\n```rust\nlet x = 1;\n```\n";
    let p = MarkdownProjection::scan(src);
    let lines = [
        "# Title",
        "- item",
        "**bold** *em* `code`",
        "```rust",
        "let x = 1;",
        "```",
    ];
    for (index, line) in lines.iter().enumerate() {
        for caret in [None, Some(0)] {
            for glyph in p.project_line(index, line, caret) {
                assert_ne!(
                    glyph.fg,
                    Color::Indexed(DELIMITER_FG),
                    "line {index} {line:?} caret {caret:?}: rendered view must not use the raw delimiter style"
                );
            }
        }
    }
}

// traceability: F-011-UBI-01
#[test]
fn a_fence_line_with_an_info_string_does_not_close_a_fence() {
    // editxr #257. CommonMark section 4.5: a closing fence may not carry an
    // info string. "```js" inside an open "```" fence is content, so the
    // fence stays open until the bare "```" on line 4.
    let p = MarkdownProjection::scan("```\ncode\n```js\n# still code\n```\n# after\n");
    assert_eq!(p.kind(0), LineKind::FenceDelimiter, "``` opens");
    assert_eq!(p.kind(1), LineKind::CodeBody);
    assert_eq!(
        p.kind(2),
        LineKind::CodeBody,
        "```js carries an info string, so it is content and not a close"
    );
    assert_eq!(
        p.kind(3),
        LineKind::CodeBody,
        "so '# still code' is still inside the fence"
    );
    assert_eq!(p.kind(4), LineKind::FenceDelimiter, "the bare ``` closes");
    assert_eq!(
        p.kind(5),
        LineKind::Heading(1),
        "and '# after' is a heading"
    );

    // The tilde form follows the same rule.
    let p = MarkdownProjection::scan("~~~\ncode\n~~~ rust\n# still code\n~~~\n");
    assert_eq!(p.kind(2), LineKind::CodeBody, "~~~ rust is not a close");
    assert_eq!(p.kind(3), LineKind::CodeBody);
    assert_eq!(p.kind(4), LineKind::FenceDelimiter);
}

// traceability: F-011-UBI-01
#[test]
fn a_no_break_space_after_a_closing_fence_keeps_the_fence_open() {
    // editxr #257 follow-up. CommonMark section 4.5 lets a closing fence be
    // followed only by spaces or tabs. U+00A0 is Unicode White_Space but is
    // neither, so "```\u{a0}" is content and the fence stays open until the
    // bare "```" on line 4. `str::trim` would have closed it on line 2.
    let p = MarkdownProjection::scan("```\ncode\n```\u{a0}\n# still code\n```\n# after\n");
    assert_eq!(p.kind(0), LineKind::FenceDelimiter, "``` opens");
    assert_eq!(
        p.kind(2),
        LineKind::CodeBody,
        "a no-break space is not a space or tab, so this is content"
    );
    assert_eq!(p.kind(3), LineKind::CodeBody, "still inside the fence");
    assert_eq!(p.kind(4), LineKind::FenceDelimiter, "the bare ``` closes");
    assert_eq!(p.kind(5), LineKind::Heading(1));
}

// traceability: untraced - control: a closer may carry trailing whitespace
#[test]
fn a_closing_fence_with_only_trailing_whitespace_still_closes() {
    // The control for the test above. `closes` that rejected every line with
    // anything after the run would pass the info-string test and leave every
    // fence with a trailing space open to the end of the document.
    let p = MarkdownProjection::scan("```\ncode\n```  \t\n# after\n");
    assert_eq!(p.kind(2), LineKind::FenceDelimiter, "trailing blanks close");
    assert_eq!(p.kind(3), LineKind::Heading(1));
}

// traceability: F-011-UBI-01
#[test]
fn a_fence_indented_four_spaces_does_not_open_a_block() {
    // editxr #257. CommonMark allows at most three spaces before a fence.
    // Four is an indented code block; it must not open a fenced block that
    // swallows the rest of the document.
    let p = MarkdownProjection::scan("    ```\n# after\ntext\n");
    assert_ne!(
        p.kind(0),
        LineKind::FenceDelimiter,
        "four spaces of indent is not a fence opener"
    );
    assert_eq!(
        p.kind(1),
        LineKind::Heading(1),
        "so the line below it is still a heading"
    );
    assert_eq!(p.kind(2), LineKind::Plain);

    // A leading tab reaches column four, so it does not open one either.
    let p = MarkdownProjection::scan("\t```\n# after\n");
    assert_ne!(p.kind(0), LineKind::FenceDelimiter, "a tab is four columns");
    assert_eq!(p.kind(1), LineKind::Heading(1));

    // Inside an open fence, a four-space line is content, not a close.
    let p = MarkdownProjection::scan("```\n    ```\n# in\n```\n# after\n");
    assert_eq!(p.kind(1), LineKind::CodeBody, "indented four: not a close");
    assert_eq!(p.kind(2), LineKind::CodeBody);
    assert_eq!(p.kind(3), LineKind::FenceDelimiter);
    assert_eq!(p.kind(4), LineKind::Heading(1));
}

// traceability: untraced - control: up to three spaces of indent still fence
#[test]
fn a_fence_indented_three_spaces_still_opens_and_closes() {
    // The control for the test above. A scan that rejected every indented
    // fence would pass it and break the common case of a fence inside a list.
    let p = MarkdownProjection::scan("   ```\n# in\n   ```\n# after\n");
    assert_eq!(p.kind(0), LineKind::FenceDelimiter, "three spaces open");
    assert_eq!(p.kind(1), LineKind::CodeBody);
    assert_eq!(p.kind(2), LineKind::FenceDelimiter, "three spaces close");
    assert_eq!(p.kind(3), LineKind::Heading(1));
}

// traceability: untraced - #442 / #260 parity between core fence_delimiter and editxr_projection::code_fence::CodeFenceBlock::parse; spec/traceability/features.yaml is protected
#[test]
fn code_fence_parse_agrees_with_core_fence_delimiter() {
    use editxr_projection::code_fence::CodeFenceBlock;

    // (source, expected_opens, expected_closed)
    let cases = [
        ("```rust\nfn main() {}\n```\n", true, true),
        ("   ```rust\nfn main() {}\n   ```\n", true, true),
        ("    ```rust\n    fn indented() {}\n    ```\n", false, false),
        ("\t```rust\n\tfn indented() {}\n\t```\n", false, false),
        ("~~~rust\nfn main() {}\n~~~\n", true, true),
        ("~~~foo~~\nbody\n~~~\n", true, true),
        ("~~~~foo~~~\nbody\n~~~~\n", true, true),
        ("~~~rust~~~\nnot code\n~~~\n", false, false),
        ("~~~foo~~~~\nnot code\n~~~\n", false, false),
        ("~~~ a ~~~ b\nnot code\n~~~\n", false, false),
        ("~~~~foo~~~~\nnot code\n~~~~\n", false, false),
        ("```rust```\nnot code\n```\n", false, false),
        ("```rust\nfn main() {}\n    ```\n", true, false),
        ("```rust\nfn main() {}\n```js\n", true, false),
        ("```rust\nfn main() {}\n```   \t  \n", true, true),
    ];

    for (source, expected_opens, expected_closed) in cases {
        let first_line = source.lines().next().unwrap();
        let core_opener = fence_delimiter(first_line).is_some();
        let scan = MarkdownProjection::scan(source);
        let core_line0_is_fence = scan.kind(0) == LineKind::FenceDelimiter;
        let parsed = CodeFenceBlock::parse(source, false);

        assert_eq!(
            core_opener, expected_opens,
            "core fence_delimiter({first_line:?}) disagrees with expected_opens"
        );
        assert_eq!(
            core_line0_is_fence, expected_opens,
            "MarkdownProjection::scan({source:?}).kind(0) disagrees with expected_opens"
        );
        assert_eq!(
            parsed.is_some(),
            core_opener,
            "CodeFenceBlock::parse({source:?}) opener parity with core fence_delimiter failed"
        );

        if let Some(block) = parsed {
            let last_line_idx = source.lines().count() - 1;
            let core_closed = scan.kind(last_line_idx) == LineKind::FenceDelimiter;
            assert_eq!(
                core_closed, expected_closed,
                "MarkdownProjection::scan({source:?}) closing line disagrees with expected_closed"
            );
            assert_eq!(
                block.is_closed, core_closed,
                "CodeFenceBlock::parse({source:?}).is_closed parity with MarkdownProjection::scan failed"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Pipe tables (F-009, issue #246). Every test below was written and run RED
// against a scan that never produces `LineKind::Table`, before the scan and
// `project_table_row` existed.
// ---------------------------------------------------------------------------

use crate::frame::AmbiguousWidth;
use crate::terminal_harness::grapheme_width;
use editxr_projection::UnicodeSegmentation;

const BORDERS: [char; 4] = ['│', '├', '┼', '┤'];

/// What a row draws: every glyph that owns a column, cluster tails included.
fn screen_text(glyphs: &[ProjectedGlyph]) -> String {
    glyphs.iter().map(ProjectedGlyph::text).collect()
}

/// The width of a row in screen columns, read from the glyph run itself.
fn row_columns(glyphs: &[ProjectedGlyph]) -> usize {
    glyphs.iter().map(|g| usize::from(g.columns)).sum()
}

/// The screen column of every border glyph of a row.
fn border_columns(glyphs: &[ProjectedGlyph]) -> Vec<usize> {
    let mut at = 0;
    let mut out = Vec::new();
    for glyph in glyphs {
        if BORDERS.contains(&glyph.ch) {
            out.push(at);
        }
        at += usize::from(glyph.columns);
    }
    out
}

/// Projects every line of `src` (split on `\n`, no trailing empty line).
fn project_rows(p: &MarkdownProjection, src: &str) -> Vec<Vec<ProjectedGlyph>> {
    src.lines()
        .enumerate()
        .map(|(i, line)| p.project_line(i, line, None))
        .collect()
}

/// The oracle for "aligned": width of a string in screen columns by grapheme
/// cluster, computed here and not by the projection.
fn visual_width(text: &str) -> usize {
    text.graphemes(true)
        .map(|g| usize::from(grapheme_width(g, AmbiguousWidth::Narrow)))
        .sum()
}

const SAMPLE: &str =
    "| Name | Qty | Note |\n|---|:-:|--:|\n| apple pie | 3 | ok |\n|kiwi|12|  fine  |\n";

// traceability: F-009-STA-02
#[test]
fn a_pipe_table_projects_padded_cells_and_aligned_borders() {
    let p = MarkdownProjection::scan(SAMPLE);
    let id = match p.kind(0) {
        LineKind::Table {
            id,
            row: TableRow::Header,
        } => id,
        other => panic!("line 0 should be a table header, got {other:?}"),
    };
    assert_eq!(
        p.kind(1),
        LineKind::Table {
            id,
            row: TableRow::Delimiter
        }
    );
    for i in [2, 3] {
        assert_eq!(
            p.kind(i),
            LineKind::Table {
                id,
                row: TableRow::Body
            }
        );
    }
    for i in 0..4 {
        assert_eq!(p.screen_rows(i), 1, "a table draws one screen row per line");
    }

    let rows = project_rows(&p, SAMPLE);
    // Column widths 9, 3, 4; centre and right alignment from the delimiter row.
    let rule = |n: usize| "─".repeat(n);
    let expected = [
        "│ Name      │ Qty │ Note │".to_string(),
        format!("├{}┼{}┼{}┤", rule(11), rule(5), rule(6)),
        "│ apple pie │  3  │   ok │".to_string(),
        "│ kiwi      │ 12  │ fine │".to_string(),
    ];
    for (row, want) in rows.iter().zip(&expected) {
        assert_eq!(&screen_text(row), want);
    }

    // Borders sit at the same screen columns on every row.
    let columns: Vec<Vec<usize>> = rows.iter().map(|r| border_columns(r)).collect();
    assert_eq!(columns[0], vec![0, 12, 18, 25]);
    assert!(
        columns.iter().all(|c| c == &columns[0]),
        "borders must align across rows: {columns:?}"
    );
    assert!(rows.iter().all(|r| row_columns(r) == 26));

    // The header is bold; no body glyph and no rule glyph is.
    assert!(rows[0]
        .iter()
        .filter(|g| g.ch.is_alphabetic())
        .all(|g| g.modifiers.bold));
    assert!(rows[1].iter().all(|g| !g.modifiers.bold));
    assert!(rows[2].iter().chain(&rows[3]).all(|g| !g.modifiers.bold));
    // The rendered view never uses the raw-view delimiter style.
    assert!(rows
        .iter()
        .flatten()
        .all(|g| g.fg != Color::Indexed(DELIMITER_FG)));
}

// traceability: F-009-UBI-04
#[test]
fn every_screen_column_of_a_cell_maps_to_a_byte_inside_that_cells_text() {
    // Enumeration source: every screen column strictly between two adjacent
    // border glyphs of every row, read from the projected row itself; the byte
    // range of each cell comes from `split_row`, not from the projection.
    let p = MarkdownProjection::scan(SAMPLE);
    let lines: Vec<&str> = SAMPLE.lines().collect();
    let mut checked = 0;
    for (i, line) in lines.iter().enumerate() {
        let glyphs = p.project_line(i, line, None);
        let borders = border_columns(&glyphs);
        let cells = crate::tables::split_row(line).expect("a row");
        assert_eq!(borders.len(), cells.cells.len() + 1, "line {i}");
        for k in 0..cells.cells.len() {
            let range = cells.trimmed(line, k);
            for col in borders[k] + 1..borders[k + 1] {
                let byte = source_col_at(&glyphs, col);
                assert!(
                    (range.start..=range.end).contains(&byte),
                    "line {i} cell {k} screen column {col} maps to byte {byte}, outside {range:?}"
                );
                assert!(line.is_char_boundary(byte));
                checked += 1;
            }
        }
    }
    assert!(checked > 40, "the walk must visit the cells: {checked}");

    // A cell glyph keeps the byte it was drawn from.
    let glyphs = p.project_line(0, lines[0], None);
    let n = glyphs.iter().find(|g| g.ch == 'N').expect("an N");
    assert_eq!((n.source_col, n.source_len), (2, 1));
    let kiwi_row = p.project_line(3, lines[3], None);
    for ch in ['k', 'f'] {
        let g = kiwi_row.iter().find(|g| g.ch == ch).expect("a glyph");
        assert_eq!(&lines[3][g.source_col..=g.source_col], ch.to_string());
    }
    // The border is drawn over the pipe byte it stands for.
    let first = &glyphs[0];
    assert_eq!((first.ch, first.source_col, first.source_len), ('│', 0, 1));

    // INV-008: source columns never run backwards and never leave the line.
    for (i, line) in lines.iter().enumerate() {
        let glyphs = p.project_line(i, line, None);
        let cols: Vec<usize> = glyphs.iter().map(|g| g.source_col).collect();
        assert!(cols.windows(2).all(|w| w[0] <= w[1]), "line {i}: {cols:?}");
        assert!(cols
            .iter()
            .all(|&c| c <= line.len() && line.is_char_boundary(c)));
    }
}

// traceability: F-009-EVT-04
#[test]
fn growing_a_cell_widens_its_column_on_every_row_and_touches_no_other_line() {
    let before = "intro\n\n| a | b |\n|---|---|\n| 1 | 2 |\n| 3 | 4 |\n\noutro | pipe\n";
    let after = before.replace("| 1 | 2 |", "| 1111111 | 2 |");
    let (pb, pa) = (
        MarkdownProjection::scan(before),
        MarkdownProjection::scan(&after),
    );
    let (rb, ra) = (project_rows(&pb, before), project_rows(&pa, &after));
    // Enumeration source: every line of the document, table or not.
    for i in 0..before.lines().count() {
        if (2..=5).contains(&i) {
            assert_ne!(rb[i], ra[i], "table row {i} must be redrawn");
            assert_eq!(
                row_columns(&ra[i]),
                row_columns(&rb[i]) + 6,
                "table row {i} grows by the width the cell grew"
            );
        } else {
            assert_eq!(
                rb[i], ra[i],
                "line {i} is outside the table and must not change"
            );
        }
    }
    let borders = border_columns(&ra[2]);
    assert!((3..=5).all(|i| border_columns(&ra[i]) == borders));
}

// traceability: F-009-STA-03
#[test]
fn an_engaged_table_row_shows_its_source_and_the_other_rows_stay_rendered() {
    let p = MarkdownProjection::scan(SAMPLE);
    let lines: Vec<&str> = SAMPLE.lines().collect();
    let rendered: Vec<Vec<ProjectedGlyph>> = project_rows(&p, SAMPLE);
    for engaged in 0..lines.len() {
        let raw = p.project_line(engaged, lines[engaged], Some(2));
        assert_eq!(
            glyph_text(&raw),
            lines[engaged],
            "the engaged row {engaged} shows its bytes"
        );
        assert!(
            !glyph_text(&raw).contains(BORDERS),
            "no border on the engaged row"
        );
        for other in (0..lines.len()).filter(|&o| o != engaged) {
            assert_eq!(
                p.project_line(other, lines[other], None),
                rendered[other],
                "row {other} stays rendered while row {engaged} is engaged"
            );
        }
        // Moving off restores the rendered row cell for cell.
        assert_eq!(
            p.project_line(engaged, lines[engaged], None),
            rendered[engaged]
        );
    }
}

// traceability: F-009-STA-04
#[test]
fn table_cells_are_padded_by_grapheme_width_not_by_bytes_or_scalar_values() {
    let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
    let rows = [
        "你好".to_string(),
        "🦀".to_string(),
        "e\u{301}".to_string(),
        family.to_string(),
        "ab".to_string(),
    ];
    let mut src = String::from("| Glyph | Text |\n|:--|--|\n");
    for text in &rows {
        src.push_str("| ");
        src.push_str(text);
        src.push_str(" | x |\n");
    }
    let p = MarkdownProjection::scan(&src);
    let projected = project_rows(&p, &src);
    assert_eq!(projected.len(), 7);

    // Every row is exactly as wide as the rule, and the borders line up.
    let width = row_columns(&projected[1]);
    let borders = border_columns(&projected[0]);
    for (i, row) in projected.iter().enumerate() {
        assert_eq!(row_columns(row), width, "row {i} width");
        assert_eq!(border_columns(row), borders, "row {i} borders");
    }
    // The same fact, read from the text and not from the glyph columns: the
    // oracle measures each drawn row independently of the projection.
    for (i, row) in projected.iter().enumerate() {
        assert_eq!(
            visual_width(&screen_text(row)),
            width,
            "row {i} oracle width"
        );
    }

    // The glyph shapes: a wide cluster covers two columns, the second a
    // continuation; a combining mark joins its base in one cell.
    let cjk = &projected[2];
    let at = cjk.iter().position(|g| g.ch == '你').expect("你");
    assert_eq!((cjk[at].columns, cjk[at + 1].columns), (2, 0));
    assert_eq!(cjk[at + 1].source_col, cjk[at].source_col);
    let crab = projected[3].iter().find(|g| g.ch == '🦀').expect("🦀");
    assert_eq!(crab.columns, 2);
    let combining = projected[4].iter().find(|g| g.ch == 'e').expect("e");
    assert_eq!(combining.tail.as_deref(), Some("\u{301}"));
    assert_eq!(combining.columns, 1);
    assert_eq!(
        combining.source_len, 3,
        "the glyph stands for both scalar values"
    );
    let fam = projected[5]
        .iter()
        .find(|g| g.ch == '\u{1F468}')
        .expect("man");
    assert_eq!((fam.columns, fam.source_len), (2, family.len()));

    // Negative control: padding by byte length, the mistake this test exists
    // to catch, produces rows the same oracle calls misaligned.
    let widest = rows.iter().map(String::len).max().expect("rows");
    let naive: Vec<String> = rows
        .iter()
        .map(|t| format!("│ {t}{} │", " ".repeat(widest - t.len())))
        .collect();
    let widths: Vec<usize> = naive.iter().map(|r| visual_width(r)).collect();
    assert!(
        widths.windows(2).any(|w| w[0] != w[1]),
        "padding by byte length must fail the alignment oracle: {widths:?}"
    );
}

// traceability: F-009-UNW-02
#[test]
fn a_block_that_is_not_a_table_stays_plain_and_never_draws_a_border() {
    // Enumeration source: one block per clause of F-009-UNW-02 (no delimiter
    // row, bad delimiter cell, delimiter cell count, ragged body narrower and
    // wider, fenced), plus the degenerate lines that hold a pipe and nothing
    // else. Each is paired with `TableModel::parse` on the same text.
    let blocks: [(&str, &str); 11] = [
        ("no delimiter row", "| a | b |\n| 1 | 2 |\n"),
        (
            "delimiter cell of words",
            "| a | b |\n| x | y |\n| 1 | 2 |\n",
        ),
        ("empty delimiter cells", "| a | b |\n|  |  |\n| 1 | 2 |\n"),
        (
            "delimiter cell count differs",
            "| a | b |\n|---|\n| 1 | 2 |\n",
        ),
        (
            "body row too narrow",
            "| a | b |\n|---|---|\n| 1 | 2 |\n| 3 |\n| 5 | 6 |\n",
        ),
        ("body row too wide", "| a | b |\n|---|---|\n| 1 | 2 | 3 |\n"),
        ("delimiter row first", "|---|---|\n| a | b |\n"),
        ("header without a pipe", "a b\n---|---\n"),
        ("lone bars", "|\n|\n"),
        ("header only", "| a | b |\n"),
        ("hyphen run broken", "| a | b |\n| -x- | --- |\n| 1 | 2 |\n"),
    ];
    for (name, src) in blocks {
        let p = MarkdownProjection::scan(src);
        for (i, line) in src.lines().enumerate() {
            assert_eq!(p.kind(i), LineKind::Plain, "{name}: line {i} {line:?}");
            for caret in [None, Some(0)] {
                let text = glyph_text(&p.project_line(i, line, caret));
                assert_eq!(text, line, "{name}: line {i} is drawn as written");
            }
        }
        assert!(
            crate::tables::TableModel::parse(src).is_none(),
            "{name}: TableModel::parse must agree"
        );
    }

    // Fence state wins: a valid table inside a fence is code.
    let fenced = "```\n| a | b |\n|---|---|\n| 1 | 2 |\n```\n";
    let p = MarkdownProjection::scan(fenced);
    let kinds: Vec<LineKind> = (0..5).map(|i| p.kind(i)).collect();
    assert_eq!(
        kinds,
        vec![
            LineKind::FenceDelimiter,
            LineKind::CodeBody,
            LineKind::CodeBody,
            LineKind::CodeBody,
            LineKind::FenceDelimiter
        ]
    );
    for (i, line) in fenced.lines().enumerate() {
        assert!(!glyph_text(&p.project_line(i, line, None)).contains(BORDERS));
    }

    // The controls: the shapes that ARE tables, so a scan that rejected
    // everything would not pass.
    let valid = [
        "| a | b |\n|---|---|\n| 1 | 2 |\n",
        "a | b\n--|--\n1 | 2\n",
        "| a |\n|:-:|\n| 1 |\n",
        "| a | b |\n|---|---|\n",
        "| `x|y` | a\\|b |\n|---|---|\n| 1 | 2 |\n",
    ];
    for src in valid {
        let p = MarkdownProjection::scan(src);
        assert!(
            matches!(
                p.kind(0),
                LineKind::Table {
                    row: TableRow::Header,
                    ..
                }
            ),
            "{src:?} starts a table"
        );
        assert!(crate::tables::TableModel::parse(src).is_some(), "{src:?}");
    }
}

// traceability: F-009-UNW-02
#[test]
fn a_ragged_row_turns_the_whole_block_plain_and_a_later_table_still_renders() {
    let src = "| a | b |\n|---|---|\n| 1 | 2 |\n| 3 |\n\n| c |\n|---|\n| 4 |\n";
    let p = MarkdownProjection::scan(src);
    for i in 0..4 {
        assert_eq!(
            p.kind(i),
            LineKind::Plain,
            "line {i} belongs to the ragged block"
        );
    }
    assert_eq!(p.kind(4), LineKind::Plain, "the blank line");
    let second = project_rows(&p, src);
    assert_eq!(screen_text(&second[5]), "│ c │");
    assert_eq!(screen_text(&second[7]), "│ 4 │");
}

// traceability: F-009-STA-02
#[test]
fn a_table_ends_at_a_blank_line_a_block_start_or_a_line_without_a_pipe() {
    let src = "para\n| a |\n|---|\n| 1 |\n\n| b | c |\n|---|---|\n| 2 | 3 |\n# heading\n| not | table |\ntext\n";
    let p = MarkdownProjection::scan(src);
    let k = |i| p.kind(i);
    assert_eq!(k(0), LineKind::Plain, "a table may interrupt a paragraph");
    let (first, second) = match (k(1), k(5)) {
        (
            LineKind::Table {
                id: a,
                row: TableRow::Header,
            },
            LineKind::Table {
                id: b,
                row: TableRow::Header,
            },
        ) => (a, b),
        other => panic!("both headers expected, got {other:?}"),
    };
    assert_ne!(first, second, "two tables have two ids");
    assert_eq!(
        k(3),
        LineKind::Table {
            id: first,
            row: TableRow::Body
        }
    );
    assert_eq!(k(4), LineKind::Plain, "a blank line ends the table");
    assert_eq!(
        k(7),
        LineKind::Table {
            id: second,
            row: TableRow::Body
        }
    );
    assert_eq!(k(8), LineKind::Heading(1), "a heading ends the table");
    assert_eq!(
        k(9),
        LineKind::Plain,
        "a pipe line without a delimiter row is prose"
    );
    assert_eq!(k(10), LineKind::Plain);

    // Each table has its own widths.
    let rows = project_rows(&p, src);
    assert_eq!(row_columns(&rows[1]), 5);
    assert_eq!(row_columns(&rows[5]), 9);

    // A line without a pipe ends a table directly under it; a fence opener too.
    let p = MarkdownProjection::scan("| a |\n|---|\n| 1 |\nplain text\n```\n");
    assert_eq!(p.kind(3), LineKind::Plain);
    assert_eq!(p.kind(4), LineKind::FenceDelimiter);
}

// traceability: F-009-STA-05
#[test]
fn raw_view_draws_every_table_row_as_written() {
    let p = MarkdownProjection::scan(SAMPLE);
    for (i, line) in SAMPLE.lines().enumerate() {
        let glyphs = p.project_raw_line(i, line);
        assert_eq!(glyph_text(&glyphs), line, "raw row {i}");
        let cols: Vec<usize> = glyphs.iter().map(|g| g.source_col).collect();
        let want: Vec<usize> = line.char_indices().map(|(b, _)| b).collect();
        assert_eq!(
            cols, want,
            "raw row {i} maps one glyph per source character"
        );
        assert!(glyphs.iter().all(|g| g.columns == 1 && g.tail.is_none()));
    }
}

// traceability: F-009-STA-02
#[test]
fn a_cell_draws_its_source_text_and_a_tab_takes_one_column() {
    // A cell's width is the width of what it draws: inline markup is hidden
    // (#550), so `**b**` takes one column. A tab is one blank column, never a
    // control character the terminal would expand.
    let src = "| **b** | `c` |\n|---|---|\n| a\tb | é |\n";
    let p = MarkdownProjection::scan(src);
    let rows = project_rows(&p, src);
    assert_eq!(screen_text(&rows[0]), "│ b   │ c │");
    assert_eq!(screen_text(&rows[2]), "│ a b │ é │");
    assert!(rows.iter().flatten().all(|g| !g.ch.is_control()));
    assert!(rows.iter().all(|r| row_columns(r) == row_columns(&rows[0])));
}

// A tiny deterministic generator: no `rand` dependency, one seed, same run
// everywhere.
struct Lcg(u64);
impl Lcg {
    fn next(&mut self, bound: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(self.0 >> 33).expect("fits") % bound
    }
}

// traceability: F-009-STA-02
#[test]
fn generated_tables_align_map_back_to_source_and_agree_with_the_model() {
    // Enumeration source: the alphabet below, drawn by a fixed-seed generator
    // for 1..=5 columns and 0..=6 body rows, over every alignment marker.
    // Each table is checked on the same four invariants.
    let alphabet = [
        "a",
        "word",
        "你好",
        "🦀",
        "e\u{301}",
        "x y",
        "`p|q`",
        "r\\|s",
        "é",
        "",
        "**b**",
        "\u{1F468}\u{200D}\u{1F469}",
        "ハロー",
    ];
    let aligns = ["---", ":--", ":-:", "--:", "-"];
    let mut rng = Lcg(0x246);
    let mut tables = 0;
    for _ in 0..200 {
        let cols = 1 + rng.next(5);
        let body = rng.next(7);
        let mut src = String::new();
        let row = |rng: &mut Lcg, src: &mut String, dash: bool| {
            src.push('|');
            for _ in 0..cols {
                let pad = " ".repeat(rng.next(3));
                let cell = if dash {
                    aligns[rng.next(aligns.len())].to_string()
                } else {
                    alphabet[rng.next(alphabet.len())].to_string()
                };
                src.push_str(&pad);
                src.push_str(&cell);
                src.push_str(&pad);
                src.push('|');
            }
            src.push('\n');
        };
        row(&mut rng, &mut src, false);
        row(&mut rng, &mut src, true);
        for _ in 0..body {
            row(&mut rng, &mut src, false);
        }
        let p = MarkdownProjection::scan(&src);
        let model = crate::tables::TableModel::parse(&src);
        let is_table = matches!(p.kind(0), LineKind::Table { .. });
        assert_eq!(
            is_table,
            model.is_some(),
            "scan and parse disagree on {src:?}"
        );
        if !is_table {
            continue;
        }
        tables += 1;
        let rows = project_rows(&p, &src);
        let lines: Vec<&str> = src.lines().collect();
        let borders = border_columns(&rows[0]);
        for (i, glyphs) in rows.iter().enumerate() {
            assert_eq!(border_columns(glyphs), borders, "{src:?} row {i}");
            assert_eq!(visual_width(&screen_text(glyphs)), row_columns(glyphs));
            let cols: Vec<usize> = glyphs.iter().map(|g| g.source_col).collect();
            assert!(cols.windows(2).all(|w| w[0] <= w[1]), "{src:?} row {i}");
            assert!(cols
                .iter()
                .all(|&c| c <= lines[i].len() && lines[i].is_char_boundary(c)));
            // Rendering never loses a cell: the text of the cell glyphs is the
            // trimmed source text of the cell, tab-free in this alphabet.
            if i != 1 {
                let row = crate::tables::split_row(lines[i]).expect("a row");
                let drawn: String = glyphs
                    .iter()
                    .filter(|g| g.source_len > 0 && !BORDERS.contains(&g.ch))
                    .map(ProjectedGlyph::text)
                    .collect();
                let want: String = (0..row.cells.len())
                    .map(|k| {
                        // Inline markup in a cell is hidden (#550): the cells
                        // of this alphabet that hold any draw as below.
                        lines[i][row.trimmed(lines[i], k)]
                            .replace("**b**", "b")
                            .replace("`p|q`", "p|q")
                            .replace("r\\|s", "r|s")
                    })
                    .collect();
                assert_eq!(drawn, want, "{src:?} row {i}");
            }
        }
        // The raw view of the same table is the source.
        for (i, line) in lines.iter().enumerate() {
            assert_eq!(glyph_text(&p.project_raw_line(i, line)), *line);
        }
    }
    assert!(tables > 150, "the generator must produce tables: {tables}");
}

// ---------------------------------------------------------------------------
// EX-253 finding 9d: body text is drawn by grapheme cluster (F-003-STA-02)
// ---------------------------------------------------------------------------

/// Every kind of line that draws source text, with what each draws once its
/// hidden syntax is gone. Enumeration source: the `LineKind` arms of
/// `project_line_styled` that call `cluster_glyphs` (heading, code body, fence
/// delimiter in raw view, list item, plain).
fn body_cases() -> Vec<(&'static str, &'static str, usize, &'static str)> {
    vec![
        (
            "paragraph",
            "e\u{301}e\u{301} abc",
            0,
            "e\u{301}e\u{301} abc",
        ),
        ("heading", "# e\u{301}x", 0, "e\u{301}x"),
        // The bullet takes the marker's column and its space is kept.
        ("list item", "- e\u{301}x", 0, "\u{2022} e\u{301}x"),
        ("code body", "```\ne\u{301}x\n```", 1, "e\u{301}x"),
    ]
}

// traceability: F-003-STA-02
#[test]
fn a_combining_mark_shares_its_bases_glyph_in_every_kind_of_body_line() {
    for (what, src, index, want) in body_cases() {
        let p = MarkdownProjection::scan(src);
        let line = src.lines().nth(index).unwrap_or(src);
        let glyphs = p.project_line(index, line, None);
        assert_eq!(screen_text(&glyphs), want, "{what}");
        assert!(
            glyphs.iter().all(|g| g.ch != '\u{301}'),
            "{what}: no glyph is a bare mark"
        );
        assert!(
            glyphs.iter().any(|g| g.tail.is_some()),
            "{what}: the mark rides as a tail"
        );
        assert!(
            glyphs.iter().all(|g| g.columns == 1),
            "{what}: a base with its marks is one column"
        );
    }
}

// traceability: F-003-STA-02
#[test]
fn a_tail_glyph_keeps_the_bytes_of_the_whole_cluster() {
    let src = "e\u{301}x";
    let p = MarkdownProjection::scan(src);
    let glyphs = p.project_line(0, src, None);
    assert_eq!(glyphs.len(), 2);
    assert_eq!((glyphs[0].source_col, glyphs[0].source_len), (0, 3));
    assert_eq!((glyphs[1].source_col, glyphs[1].source_len), (3, 1));
    // A caret after the whole cluster is the next glyph's column.
    assert_eq!(caret_screen_col(&glyphs, 3), 1);
    assert_eq!(source_col_at(&glyphs, 1), 3);
}

// traceability: F-003-STA-02
#[test]
fn a_wide_cluster_is_two_columns_with_a_continuation_glyph() {
    let src = "漢a\u{1F980}";
    let p = MarkdownProjection::scan(src);
    let glyphs = p.project_line(0, src, None);
    let columns: Vec<u8> = glyphs.iter().map(|g| g.columns).collect();
    assert_eq!(columns, vec![2, 0, 1, 2, 0]);
    assert_eq!(row_columns(&glyphs), text_columns(src));
    // The continuation stands for no byte of its own and draws nothing.
    assert_eq!((glyphs[1].source_col, glyphs[1].source_len), (0, 0));
    assert_eq!(glyphs[1].text(), "");
    assert_eq!(screen_text(&glyphs), src);
}

// traceability: F-003-STA-02
#[test]
fn hidden_syntax_in_front_of_a_mark_leaves_it_one_column_not_a_lost_byte() {
    // `**` is hidden; the mark that follows the second `*` has no drawn base,
    // so it is a glyph of its own and its bytes are still in the run.
    let src = "**\u{301}b**";
    let p = MarkdownProjection::scan(src);
    let glyphs = p.project_line(0, src, None);
    assert!(glyphs.iter().all(|g| g.columns <= 2));
    assert!(glyphs.iter().any(|g| g.text().contains('b')));
}

// traceability: F-003-STA-02
#[test]
fn the_glyph_run_of_a_plain_line_measures_as_the_text_does() {
    // Enumeration source: the clusters the table generator uses plus controls.
    let alphabet = [
        "a",
        "é",
        "e\u{301}",
        "e\u{301}\u{302}",
        "漢",
        "ハ",
        "🦀",
        "\u{1F468}\u{200D}\u{1F469}",
        "\u{1112}\u{1161}\u{11ab}",
        " ",
        "x",
    ];
    let mut rng = Lcg(0x253);
    for _ in 0..300 {
        let src: String = (0..=rng.next(14))
            .map(|_| alphabet[rng.next(alphabet.len())])
            .collect();
        if src.trim().is_empty() || src.starts_with(' ') {
            continue;
        }
        let p = MarkdownProjection::scan(&src);
        for glyphs in [p.project_line(0, &src, None), p.project_raw_line(0, &src)] {
            assert_eq!(row_columns(&glyphs), text_columns(&src), "{src:?}");
            assert_eq!(screen_text(&glyphs), src, "{src:?}");
            let cols: Vec<usize> = glyphs.iter().map(|g| g.source_col).collect();
            assert!(cols.windows(2).all(|w| w[0] <= w[1]), "{src:?}");
            assert!(
                cols.iter().all(|&c| src.is_char_boundary(c)),
                "{src:?}: a glyph stands for a character boundary"
            );
            // A wide glyph is always followed by its continuation.
            for (i, g) in glyphs.iter().enumerate() {
                if g.columns == 2 {
                    assert_eq!(glyphs.get(i + 1).map(|n| n.columns), Some(0), "{src:?}");
                }
            }
        }
    }
}

// traceability: F-003-STA-02
#[test]
fn ascii_lines_project_exactly_as_before() {
    let src = "plain *em* and `code` text";
    let p = MarkdownProjection::scan(src);
    let glyphs = p.project_line(0, src, None);
    assert!(glyphs.iter().all(|g| g.columns == 1 && g.tail.is_none()));
    assert_eq!(screen_text(&glyphs), "plain em and code text");
}

// traceability: F-031-STA-02
#[test]
fn fit_columns_cuts_between_clusters_and_pads_to_the_width() {
    assert_eq!(fit_columns("ab", 5), "ab   ");
    assert_eq!(fit_columns("abcdef", 3), "abc");
    // A wide cluster that does not fit is left out whole: one column short.
    assert_eq!(fit_columns("a漢", 2), "a ");
    assert_eq!(fit_columns("漢漢", 4), "漢漢");
    // A mark stays with its base.
    assert_eq!(fit_columns("e\u{301}e\u{301}", 1), "e\u{301}");
    assert_eq!(prefix_within_columns("e\u{301}e\u{301}", 1), "e\u{301}");
    assert_eq!(text_columns("e\u{301}漢\t"), 4);
}

// ---- #493: virtual rows reserved after a line (diagram preview) ----

fn reserved_projection() -> MarkdownProjection {
    // line 0 text, 1 open fence, 2 body, 3 close fence, 4 text, 5 text
    let mut p = MarkdownProjection::scan("a\n```mermaid\ngraph TD\n```\nb\nc");
    p.set_reserved_rows(3, 8);
    p
}

// traceability: F-012 - reserved rows count in the screen height of the closing fence line
#[test]
fn reserved_rows_extend_the_line_they_follow() {
    let p = reserved_projection();
    assert_eq!(p.screen_rows(2), 1);
    assert_eq!(
        p.screen_rows(3),
        9,
        "the closing fence plus eight virtual rows"
    );
    assert_eq!(p.screen_rows(4), 1);
    assert_eq!(p.screen_rows_between(0, 6), 6 + 8);
    assert_eq!(p.reserved_rows(), Some((3, 8)));
}

// traceability: F-012 - first and last visible row with reserved rows
#[test]
fn screen_rows_walk_through_reserved_rows() {
    let p = reserved_projection();
    // from line 0: rows 0..=3 are lines 0..=3, rows 4..=11 virtual, row 12 is line 4.
    assert_eq!(p.line_at_screen_row(0, 3, 6), Some((3, 0)));
    assert_eq!(p.line_at_screen_row(0, 4, 6), Some((3, 1)));
    assert_eq!(p.line_at_screen_row(0, 11, 6), Some((3, 8)));
    assert_eq!(p.line_at_screen_row(0, 12, 6), Some((4, 0)));
    assert_eq!(p.line_at_screen_row(0, 13, 6), Some((5, 0)));
    assert_eq!(p.line_at_screen_row(0, 14, 6), None, "past the document");
}

// traceability: F-012 - scrolling past the fence leaves no virtual rows on screen
#[test]
fn scrolling_past_the_reserved_rows_starts_at_the_next_line() {
    let p = reserved_projection();
    assert_eq!(p.line_at_screen_row(3, 0, 6), Some((3, 0)));
    assert_eq!(p.line_at_screen_row(3, 8, 6), Some((3, 8)));
    assert_eq!(p.line_at_screen_row(3, 9, 6), Some((4, 0)));
    assert_eq!(p.line_at_screen_row(4, 0, 6), Some((4, 0)));
    assert_eq!(p.screen_rows_between(4, 6), 2);
}

// traceability: F-012 - clearing the reservation restores one row per line
#[test]
fn clearing_reserved_rows_restores_plain_geometry() {
    let mut p = reserved_projection();
    p.set_reserved_rows(3, 0);
    assert_eq!(p.reserved_rows(), None);
    assert_eq!(p.screen_rows(3), 1);
    assert_eq!(p.line_at_screen_row(0, 4, 6), Some((4, 0)));
    // a reservation past the end of the document is ignored
    p.set_reserved_rows(99, 5);
    assert_eq!(p.reserved_rows(), None);
}

// traceability: F-053-UBI-02 - conservative byte estimation is >= actual retained bytes, and LineKind has no heap data.
#[test]
fn estimate_retained_bytes_is_conservative_and_line_kind_has_no_heap() {
    assert!(!std::mem::needs_drop::<LineKind>());

    // 300-column wide table fixture (F-053 wide table heap bound)
    let mut wide_table = String::from("|");
    let mut wide_delim = String::from("|");
    for i in 0..300 {
        use std::fmt::Write as _;
        let _ = write!(wide_table, " c{i} |");
        let _ = write!(wide_delim, "---|");
    }
    wide_table.push('\n');
    wide_delim.push('\n');
    let wide_doc = format!("{wide_table}{wide_delim}");

    let docs = [
        "",
        "# Heading 1\n## Heading 2\n",
        "```rust\nfn main() {}\n```\n",
        "- Item 1\n- Item 2\n  1. Nested\n",
        "| Col 1 | Col 2 |\n|---|---|\n| Val 1 | Val 2 |\n",
        &wide_doc,
    ];

    for doc in docs {
        let rope = editxr_document::DocumentRope::from_bytes(doc.as_bytes()).unwrap();
        let scanned = MarkdownProjection::scan(doc);
        let lines = rope.len_lines();
        let doc_bytes = rope.len_bytes();
        let estimated =
            MarkdownProjection::estimate_retained_bytes(lines, MarkdownProjection::pipe_bytes(doc));
        let actual = scanned.retained_bytes();

        assert!(
            estimated >= actual,
            "estimate {estimated} must be >= actual {actual} for doc with {lines} lines and {doc_bytes} bytes"
        );
    }
}

// traceability: F-053-UBI-02 - the unallocated fallback keeps diagram row reservations
#[test]
fn unallocated_plain_fallback_accepts_reserved_rows() {
    let mut p = MarkdownProjection::unallocated_plain(6);
    p.set_reserved_rows(3, 8);
    assert_eq!(p.reserved_rows(), Some((3, 8)));
    assert_eq!(p.screen_rows(3), 9);
    assert_eq!(p.screen_rows(4), 1);
    p.set_reserved_rows(6, 2);
    assert_eq!(p.reserved_rows(), None, "a line past the end clears it");
}

// traceability: F-053-UBI-02 - minimal-width columns are the worst case for the estimate
#[test]
fn estimate_retained_bytes_covers_minimal_width_columns() {
    // `a|a|...` over `-|-|...`: two bytes per column per row, the densest
    // legal table, so retained bytes per document byte are at their highest.
    let cols = 4000;
    let header = "a|".repeat(cols);
    let delim = "-|".repeat(cols);
    let doc = format!("{header}\n{delim}\n");
    let scanned = MarkdownProjection::scan(&doc);
    let rope = editxr_document::DocumentRope::from_bytes(doc.as_bytes()).unwrap();
    let estimated = MarkdownProjection::estimate_retained_bytes(
        rope.len_lines(),
        MarkdownProjection::pipe_bytes(&doc),
    );
    let actual = scanned.retained_bytes();
    assert!(
        actual > cols * 8,
        "the fixture must really build a wide table: {actual}"
    );
    assert!(
        estimated >= actual,
        "estimate {estimated} < actual {actual}"
    );
}

// traceability: F-053-UBI-02 - per-table fixed costs and vector slack stay inside the estimate
#[test]
fn estimate_retained_bytes_covers_many_tiny_tables_and_post_power_of_two_columns() {
    let many_tables = "a|\n-|\n\n".repeat(500);
    let slack_cols = 4097;
    let slack_table = format!("{}\n{}\n", "a|".repeat(slack_cols), "-|".repeat(slack_cols));
    for doc in [many_tables, slack_table] {
        let scanned = MarkdownProjection::scan(&doc);
        let rope = editxr_document::DocumentRope::from_bytes(doc.as_bytes()).unwrap();
        let estimated = MarkdownProjection::estimate_retained_bytes(
            rope.len_lines(),
            MarkdownProjection::pipe_bytes(&doc),
        );
        let actual = scanned.retained_bytes();
        assert!(
            estimated >= actual,
            "estimate {estimated} < actual {actual} for {} bytes",
            doc.len()
        );
    }
}

/// The source bytes of every glyph that carries the delimiter style, as the
/// characters they draw, so a test names the styled characters instead of
/// indexing columns.
fn delimiter_chars(glyphs: &[ProjectedGlyph]) -> String {
    glyphs
        .iter()
        .filter(|g| g.fg == Color::Indexed(DELIMITER_FG))
        .map(|g| g.ch)
        .collect()
}

// traceability: F-057-STA-01 - EX-388 (#236 follow-on): link punctuation takes the delimiter style in raw source
#[test]
fn raw_view_styles_link_brackets_and_parentheses_but_not_label_or_target() {
    let line = "see [lab](http://x.y) end";
    let p = MarkdownProjection::scan(line);
    let glyphs = p.project_raw_line(0, line);
    assert_eq!(glyph_text(&glyphs), line, "raw source stays verbatim");
    assert_eq!(delimiter_chars(&glyphs), "[]()");
    for (at, g) in glyphs.iter().enumerate() {
        let punctuation = matches!(&line[at..=at], "[" | "]" | "(" | ")");
        let in_link = (4..21).contains(&at);
        assert_eq!(
            g.fg == Color::Indexed(DELIMITER_FG),
            punctuation && in_link,
            "column {at} {:?}",
            g.ch
        );
    }
}

// traceability: F-057-STA-01 - an image reference is a link with a leading `!`
#[test]
fn raw_view_styles_the_bang_and_brackets_of_an_image_reference() {
    let line = "![a cat](cat.png)";
    let p = MarkdownProjection::scan(line);
    let glyphs = p.project_raw_line(0, line);
    assert_eq!(glyph_text(&glyphs), line);
    assert_eq!(delimiter_chars(&glyphs), "![]()");
    let inline = "x ![a](b.png) y";
    let glyphs = MarkdownProjection::scan(inline).project_raw_line(0, inline);
    assert_eq!(delimiter_chars(&glyphs), "![]()");
    let escaped = "\\![a](b.png)";
    let glyphs = MarkdownProjection::scan(escaped).project_raw_line(0, escaped);
    assert_eq!(
        delimiter_chars(&glyphs),
        "[]()",
        "an escaped bang is literal text, not image syntax"
    );
}

// traceability: F-057-STA-01 - link punctuation inside a code span or after a list marker
#[test]
fn raw_view_link_styling_respects_code_spans_and_list_items() {
    let code = "`[a](b)` and [c](d)";
    let glyphs = MarkdownProjection::scan(code).project_raw_line(0, code);
    // the two backticks are code delimiters; only the real link adds brackets
    assert_eq!(delimiter_chars(&glyphs), "``[]()");
    let item = "- [a](b)";
    let glyphs = MarkdownProjection::scan(item).project_raw_line(0, item);
    assert_eq!(delimiter_chars(&glyphs), "- []()");
    assert_eq!(glyph_text(&glyphs), item);
}

// traceability: F-057-STA-01 - byte offsets, not character counts, locate the punctuation
#[test]
fn raw_view_link_styling_is_correct_after_multibyte_text() {
    let line = "é [é](é) é";
    let glyphs = MarkdownProjection::scan(line).project_raw_line(0, line);
    assert_eq!(glyph_text(&glyphs), line);
    assert_eq!(delimiter_chars(&glyphs), "[]()");
    for g in &glyphs {
        if g.fg == Color::Indexed(DELIMITER_FG) {
            assert_eq!(
                &line[g.source_col..g.source_col + g.source_len],
                g.ch.to_string()
            );
        }
    }
}

// traceability: F-057-STA-01 - unclosed or malformed links stay unstyled text
#[test]
fn raw_view_leaves_unmatched_brackets_unstyled() {
    for line in ["[a] (b)", "[a](b", "a ] ( ) [", "[a]"] {
        let glyphs = MarkdownProjection::scan(line).project_raw_line(0, line);
        assert_eq!(delimiter_chars(&glyphs), "", "{line:?}");
    }
}

// traceability: F-057-STA-01 - the rendered view, engaged lines included, never carries the delimiter style on links
#[test]
fn rendered_view_never_styles_link_punctuation_as_a_delimiter() {
    // Lines with an inline span too: the span path and the no-span path of
    // the projection are separate returns.
    let lines = [
        "see [lab](http://x.y) end",
        "![a cat](cat.png)",
        "- [a](b)",
        "**s** [a](b)",
        "- *e* ![a](b.png)",
    ];
    let p = MarkdownProjection::scan(&lines.join("\n"));
    for (index, line) in lines.iter().enumerate() {
        for caret in [None, Some(0)] {
            for glyph in p.project_line(index, line, caret) {
                assert_ne!(glyph.fg, Color::Indexed(DELIMITER_FG), "{line:?} {caret:?}");
            }
        }
    }
}

// traceability: F-057-STA-01 - lines that do not run inline styling, and parser edge shapes
#[test]
fn raw_view_link_styling_edge_lines_are_pinned() {
    // A fenced code body is code: no link styling inside it.
    let src = "```\n[a](b)\n```\n";
    let p = MarkdownProjection::scan(src);
    let body = p.project_raw_line(1, "[a](b)");
    assert_eq!(glyph_text(&body), "[a](b)");
    assert_eq!(delimiter_chars(&body), "");
    // A table row is not styled as a link either (it is drawn as written).
    let table = "| a | b |\n|---|---|\n| [x](y) | z |\n";
    let p = MarkdownProjection::scan(table);
    let row = p.project_raw_line(2, "| [x](y) | z |");
    assert_eq!(glyph_text(&row), "| [x](y) | z |");
    assert_eq!(delimiter_chars(&row), "", "table row links are not styled");
    // An even run of backslashes escapes itself, so the `!` is real syntax.
    let even = "\\\\![a](b.png)";
    let glyphs = MarkdownProjection::scan(even).project_raw_line(0, even);
    assert_eq!(delimiter_chars(&glyphs), "![]()");
    // A titled target: the text stays verbatim and the style lands on
    // exact delimiter columns: [ at 0, ] at 2, ( at 3, ) at 9.
    let titled = "[a](b \"t\")";
    let glyphs = MarkdownProjection::scan(titled).project_raw_line(0, titled);
    assert_eq!(glyph_text(&glyphs), titled);
    let mut delim_cols: Vec<usize> = glyphs
        .iter()
        .filter(|g| g.fg == Color::Indexed(DELIMITER_FG))
        .map(|g| g.source_col)
        .collect();
    delim_cols.sort_unstable();
    assert_eq!(
        delim_cols,
        vec![0, 2, 3, 9],
        "titled target exact delimiter columns"
    );
    // An escaped bracket in the label: the parser does NOT recognize this as a link,
    // so nothing is styled. The text stays verbatim.
    let escaped_label = "[a\\]b](x)";
    let glyphs = MarkdownProjection::scan(escaped_label).project_raw_line(0, escaped_label);
    assert_eq!(glyph_text(&glyphs), escaped_label);
    assert_eq!(
        delimiter_chars(&glyphs),
        "",
        "escaped bracket in label is not a link"
    );
}

// traceability: F-057-STA-01 - a link in a heading takes the delimiter style on its punctuation (issue #388)
#[test]
fn raw_view_headings_style_link_punctuation() {
    let heading = "# Heading with [link](url)";
    let p = MarkdownProjection::scan(heading);
    let glyphs = p.project_raw_line(0, heading);
    assert_eq!(glyph_text(&glyphs), heading, "raw source stays verbatim");
    let mut cols: Vec<usize> = glyphs
        .iter()
        .filter(|g| g.fg == Color::Indexed(DELIMITER_FG))
        .map(|g| g.source_col)
        .collect();
    cols.sort_unstable();
    // `# ` marker, then `[` 15, `]` 20, `(` 21, `)` 25.
    assert_eq!(cols, vec![0, 1, 15, 20, 21, 25]);
    // A link inside a code span of a heading is code, not a link.
    let code = "## `[a](b)` and [c](d)";
    let glyphs = MarkdownProjection::scan(code).project_raw_line(0, code);
    assert_eq!(glyph_text(&glyphs), code);
    let styled: String = glyphs
        .iter()
        .filter(|g| g.fg == Color::Indexed(DELIMITER_FG) && g.source_col >= 3)
        .map(|g| g.ch)
        .collect();
    assert_eq!(styled, "[]()");
}

// traceability: F-057-STA-01 - task markers: the list marker and the marker's
// brackets are styled as delimiters, and so are links after the task marker.
#[test]
fn raw_view_task_marker_line_delimiters() {
    let task = "- [ ] [a](b)";
    let p = MarkdownProjection::scan(task);
    let glyphs = p.project_raw_line(0, task);
    assert_eq!(glyph_text(&glyphs), task);
    // List marker `- ` at bytes 0,1 styled as delimiter.
    // Task marker brackets at bytes 2 and 4; link delimiters at bytes 6, 8, 9, 11.
    let mut delim_cols: Vec<usize> = glyphs
        .iter()
        .filter(|g| g.fg == Color::Indexed(DELIMITER_FG))
        .map(|g| g.source_col)
        .collect();
    delim_cols.sort_unstable();
    assert_eq!(
        delim_cols,
        vec![0, 1, 2, 4, 6, 8, 9, 11],
        "task marker line delimiters"
    );
}

// traceability: F-057-STA-01 - blockquote prefix `> ` shifts columns; link delimiters styled at correct absolute columns
#[test]
fn raw_view_blockquote_links_styled_at_correct_columns() {
    let line = "> [a](b)";
    let p = MarkdownProjection::scan(line);
    let glyphs = p.project_raw_line(0, line);
    assert_eq!(glyph_text(&glyphs), line);
    // Link delimiters at absolute source columns: [ at 2, ] at 4, ( at 5, ) at 7
    let mut delim_cols: Vec<usize> = glyphs
        .iter()
        .filter(|g| g.fg == Color::Indexed(DELIMITER_FG))
        .map(|g| g.source_col)
        .collect();
    delim_cols.sort_unstable();
    assert_eq!(
        delim_cols,
        vec![2, 4, 5, 7],
        "blockquote link exact delimiter columns"
    );
}

// traceability: F-057-STA-01 - indented list prefix `  - ` shifts columns; link delimiters styled at correct absolute columns.
// The list marker `- ` at bytes 2,3 is also styled as a delimiter in raw view.
#[test]
fn raw_view_indented_list_links_styled_at_correct_columns() {
    let line = "  - [a](b)";
    let p = MarkdownProjection::scan(line);
    let glyphs = p.project_raw_line(0, line);
    assert_eq!(glyph_text(&glyphs), line);
    // List marker at bytes 2,3 + link delimiters at bytes 4,6,7,9
    let mut delim_cols: Vec<usize> = glyphs
        .iter()
        .filter(|g| g.fg == Color::Indexed(DELIMITER_FG))
        .map(|g| g.source_col)
        .collect();
    delim_cols.sort_unstable();
    assert_eq!(
        delim_cols,
        vec![2, 3, 4, 6, 7, 9],
        "indented list exact delimiter columns"
    );
}

// ---------------------------------------------------------------------------
// #535: the rendered view hides link punctuation and target.
// ---------------------------------------------------------------------------

fn rendered(line: &str) -> Vec<ProjectedGlyph> {
    MarkdownProjection::scan(line).project_line(0, line, None)
}

#[test]
fn rendered_link_projects_to_its_label_and_reveals_on_the_caret_line() {
    let line = "See [label](https://example.com/x) end";
    let p = MarkdownProjection::scan(line);
    assert_eq!(glyph_text(&p.project_line(0, line, None)), "See label end");
    assert_eq!(
        glyph_text(&p.project_line(0, line, Some(0))),
        line,
        "the caret line shows the full syntax"
    );
    assert_eq!(
        glyph_text(&p.project_raw_line(0, line)),
        line,
        "raw view is unchanged"
    );
}

#[test]
fn rendered_link_keeps_source_columns_so_the_hidden_url_costs_no_byte() {
    let line = "See [label](https://example.com/x) end";
    let glyphs = rendered(line);
    // Screen columns 0..3 "See ", 4..8 "label", then " end".
    assert_eq!(source_col_at(&glyphs, 4), 5, "label starts after the `[`");
    assert_eq!(source_col_at(&glyphs, 8), 9, "label ends on its last byte");
    assert_eq!(
        source_col_at(&glyphs, 9),
        34,
        "the space after the link is the byte after the `)`, not inside the URL"
    );
    assert_eq!(source_col_at(&glyphs, 13), line.len(), "end of line");
    // A caret placed on the first label byte, or on the byte after the tail,
    // maps to the screen column the reader is looking at.
    assert_eq!(caret_screen_col(&glyphs, 5), 4);
    assert_eq!(caret_screen_col(&glyphs, 34), 9);
    // A caret inside the hidden URL is moved to the next visible byte.
    assert_eq!(normalise_source_col(&glyphs, 20, line.len()), 34);
}

#[test]
fn rendered_link_label_keeps_the_label_glyphs_unstyled_for_the_theme_to_colour() {
    // The theme paints a link by the label's source columns; the projection
    // must leave exactly those glyphs in place.
    let line = "[ab](u)";
    let glyphs = rendered(line);
    assert_eq!(glyph_text(&glyphs), "ab");
    let cols: Vec<usize> = glyphs.iter().map(|g| g.source_col).collect();
    assert_eq!(cols, vec![1, 2]);
}

#[test]
fn rendered_link_with_a_title_hides_the_title_too() {
    assert_eq!(
        glyph_text(&rendered("go [here](https://e.com \"The Title\") now")),
        "go here now"
    );
}

#[test]
fn rendered_line_with_several_links_hides_each_one() {
    let line = "[a](u1) and [bb](u2) and [ccc](u3)";
    let glyphs = rendered(line);
    assert_eq!(glyph_text(&glyphs), "a and bb and ccc");
    assert_eq!(source_col_at(&glyphs, 6), 13, "`b` of the second label");
    assert_eq!(source_col_at(&glyphs, 13), 26, "`c` of the third label");
}

#[test]
fn rendered_link_label_keeps_nested_emphasis_styling_and_hides_its_markers() {
    let glyphs = rendered("[**b** and *i*](u) x");
    assert_eq!(glyph_text(&glyphs), "b and i x");
    let bold: String = glyphs
        .iter()
        .filter(|g| g.modifiers.bold)
        .map(|g| g.ch)
        .collect();
    let italic: String = glyphs
        .iter()
        .filter(|g| g.modifiers.italic)
        .map(|g| g.ch)
        .collect();
    assert_eq!(bold, "b");
    assert_eq!(italic, "i");
}

#[test]
fn rendered_link_inside_emphasis_and_beside_a_code_span() {
    assert_eq!(
        glyph_text(&rendered("**[a](u)** and `code` [b](v)")),
        "a and code b"
    );
}

#[test]
fn rendered_link_with_multibyte_label_and_text_maps_byte_columns() {
    let line = "é [日本](u) ü";
    let glyphs = rendered(line);
    assert_eq!(glyph_text(&glyphs), "é 日本 ü");
    let cols: Vec<usize> = glyphs.iter().map(|g| g.source_col).collect();
    // é(0..2) space(2) [(3) 日(4..7) 本(7..10) ](10) ((11) u(12) )(13) space(14) ü(15);
    // each wide cluster owns a continuation glyph at its own byte column.
    assert_eq!(cols, vec![0, 2, 4, 4, 7, 7, 14, 15]);
}

#[test]
fn rendered_link_in_a_list_item_is_hidden_and_the_marker_survives() {
    let line = "- see [a](https://e.com)";
    let p = MarkdownProjection::scan(line);
    assert_eq!(glyph_text(&p.project_line(0, line, None)), "\u{2022} see a");
    assert_eq!(glyph_text(&p.project_line(0, line, Some(0))), line);
}

#[test]
fn rendered_link_syntax_that_is_not_a_link_stays_visible() {
    for line in [
        "[](u) empty label",       // nothing would be left to draw
        "[unclosed](http://x y",   // no closing paren
        "[just brackets] (later)", // not adjacent
    ] {
        assert_eq!(glyph_text(&rendered(line)), line, "{line:?} is unchanged");
    }
    // An escaped `!` does not make an image: the link is a link, and the
    // backslash and `!` stay as typed.
    assert_eq!(glyph_text(&rendered("\\[a](b) escaped")), "[a](b) escaped");
    assert_eq!(glyph_text(&rendered("\\![a](b)")), "!a");
    // Inside a code span it is code (the backticks are the span's markers).
    assert_eq!(glyph_text(&rendered("`[a](b)` in code")), "[a](b) in code");
    // The code span does not shield a real link beside it.
    assert_eq!(glyph_text(&rendered("`[a](b)` [c](d)")), "[a](b) c");
    assert_eq!(glyph_text(&rendered("\\[a](b) [c](d)")), "[a](b) c");
}

#[test]
fn rendered_headings_and_table_rows_keep_link_syntax_as_before() {
    // The name is kept for the manifest row that maps it. Headings (#541) and
    // table cells (#550) now run the same inline projection as a paragraph, so
    // a link in either draws its label.
    let heading = "# Title [a](u)";
    assert_eq!(glyph_text(&rendered(heading)), "Title a");

    let table = "| h1 | h2 |\n|----|----|\n| [x](u) | y |\n";
    let p = MarkdownProjection::scan(table);
    let row = p.project_line(2, "| [x](u) | y |", None);
    assert_eq!(glyph_text(&row), "│ x  │ y  │");
    assert_eq!(
        glyph_text(&p.project_line(0, "| h1 | h2 |", None)),
        "│ h1 │ h2 │",
        "the column is as wide as the label, not the link source"
    );
}

#[test]
fn a_revealed_line_with_emphasis_and_a_link_shows_both_in_full() {
    // The line has an inline span, so it takes the second path through
    // `apply_inline`; the caret line must reveal the link there too.
    let line = "**b** [a](u)";
    let p = MarkdownProjection::scan(line);
    assert_eq!(glyph_text(&p.project_line(0, line, None)), "b a");
    assert_eq!(glyph_text(&p.project_line(0, line, Some(0))), line);
    assert_eq!(glyph_text(&p.project_raw_line(0, line)), line);
}

#[test]
fn rendered_link_label_spacing_brackets_and_line_prefixes() {
    // The label is the verbatim source between the brackets, spaces included.
    assert_eq!(glyph_text(&rendered("x [ a b ](u) y")), "x  a b  y");
    // Brackets that do not form `[label](target)` stay as typed.
    assert_eq!(glyph_text(&rendered("[a [b]](u)")), "[a [b]](u)");
    assert_eq!(glyph_text(&rendered("[a\\]b](u)")), "[a]b](u)");
    // A code span that the link's label or tail runs into keeps the link
    // whole rather than eating half of the span.
    assert_eq!(glyph_text(&rendered("[a `b](u)` c")), "[a b](u) c");
    // A whole code span inside the label is fine: the link still hides.
    assert_eq!(glyph_text(&rendered("[`k`](u) c")), "k c");
    // Source columns stay line-relative behind list prefixes.
    for (line, shown) in [
        ("  - see [a](u)", "  \u{2022} see a"),
        ("12. see [a](u)", "12. see a"),
    ] {
        let p = MarkdownProjection::scan(line);
        let glyphs = p.project_line(0, line, None);
        assert_eq!(glyph_text(&glyphs), shown, "{line:?}");
        let label = glyphs.iter().rfind(|g| g.ch == 'a').map(|g| g.source_col);
        assert_eq!(label, line.find("[a](").map(|at| at + 1), "{line:?}");
    }
}

// traceability: untraced - rendered-view conformance (Refs #541 #543 #550); spec/traceability/features.yaml is protected, so no manifest row is added here
#[test]
fn an_atx_heading_closing_run_and_indent_are_not_drawn() {
    let draw = |line: &str| glyph_text(&rendered(line));
    assert_eq!(draw("## Closed ##"), "Closed");
    assert_eq!(draw("## Closed ##   "), "Closed");
    assert_eq!(
        draw("# a #b"),
        "a #b",
        "a run not preceded by a blank is text"
    );
    assert_eq!(draw("# a#"), "a#");
    assert_eq!(draw("### Three-space"), "Three-space");
    assert_eq!(draw("   ### Three-space"), "Three-space");
    assert_eq!(
        draw("    ### four spaces"),
        "    ### four spaces",
        "four spaces of indent is code, not a heading"
    );
    let line = "   ## Closed ##";
    let p = MarkdownProjection::scan(line);
    assert_eq!(p.kind(0), LineKind::Heading(2));
    let cols: Vec<usize> = rendered(line).iter().map(|g| g.source_col).collect();
    assert_eq!(
        cols,
        vec![6, 7, 8, 9, 10, 11],
        "hidden bytes keep their columns"
    );
    assert_eq!(glyph_text(&p.project_line(0, line, Some(0))), line);
    assert_eq!(glyph_text(&p.project_raw_line(0, line)), line);
}

// traceability: untraced - rendered-view conformance (Refs #541 #543 #550); spec/traceability/features.yaml is protected, so no manifest row is added here
#[test]
fn heading_text_runs_the_inline_pass() {
    let line = "# **bold** and *it* `c`";
    let glyphs = rendered(line);
    assert_eq!(glyph_text(&glyphs), "bold and it c");
    let at = |ch: char| glyphs.iter().find(|g| g.ch == ch).expect("glyph");
    assert!(at('b').modifiers.bold && !at('b').modifiers.italic);
    assert!(
        at('i').modifiers.italic && at('i').modifiers.bold,
        "heading bold stays"
    );
    assert_eq!(at('c').bg, Color::Indexed(CODE_BG));
    // The raw view keeps drawing every byte, undecorated by the inline pass.
    let p = MarkdownProjection::scan(line);
    assert_eq!(glyph_text(&p.project_raw_line(0, line)), line);
    assert_eq!(glyph_text(&p.project_line(0, line, Some(0))), line);
}

// traceability: untraced - rendered-view conformance (Refs #541 #543 #550); spec/traceability/features.yaml is protected, so no manifest row is added here
#[test]
fn nested_and_adjacent_emphasis_runs_are_projected() {
    let draw = |line: &str| glyph_text(&rendered(line));
    assert_eq!(draw("***bold italic***"), "bold italic");
    assert_eq!(draw("**bold *and italic***"), "bold and italic");
    assert_eq!(draw("*a **b***"), "a b");
    assert_eq!(draw("**a *b* c**"), "a b c");
    assert_eq!(draw("*a **b** c*"), "a b c");
    assert_eq!(draw("___x___"), "x");
    // CommonMark's "multiple of 3" rule: this `**` does not pair with the
    // closing `*` (the sum of the run lengths is 3), so it stays literal.
    assert_eq!(draw("*foo**bar*"), "foo**bar");
    // A pair discards the runs inside it: the `_` opener cannot close later.
    assert_eq!(draw("*a _b* c_"), "a _b c_");
    // Still literal: unclosed, intraword underscore, spaced stars, escapes.
    assert_eq!(draw("***open"), "***open");
    assert_eq!(draw("snake_case_name"), "snake_case_name");
    assert_eq!(draw("2 * 3 * 4"), "2 * 3 * 4");
    assert_eq!(draw("\\*not em\\*"), "*not em*");
    assert_eq!(draw("`*x*` *y*"), "*x* y", "a code span shields its stars");

    let glyphs = rendered("***bold italic***");
    assert!(glyphs
        .iter()
        .all(|g| g.modifiers.bold && g.modifiers.italic));
    let glyphs = rendered("**bold *and italic***");
    let at = |ch: char| glyphs.iter().find(|g| g.ch == ch).expect("glyph");
    assert!(at('b').modifiers.bold && !at('b').modifiers.italic);
    assert!(at('a').modifiers.bold && at('a').modifiers.italic);
    // Every hidden marker keeps its place in the source.
    let cols: Vec<usize> = rendered("***x***").iter().map(|g| g.source_col).collect();
    assert_eq!(cols, vec![3]);
}

// traceability: untraced - rendered-view conformance (Refs #541 #543 #550); spec/traceability/features.yaml is protected, so no manifest row is added here
#[test]
fn table_cells_project_inline_markup_and_escaped_pipes() {
    let src = "| H1 | H2 |\n|----|----|\n| a | **b** |\n| `c` | *d* |\n| e \\| f | x |\n";
    let p = MarkdownProjection::scan(src);
    let rows = project_rows(&p, src);
    let text: Vec<String> = rows.iter().map(|r| screen_text(r)).collect();
    assert_eq!(
        text,
        [
            "│ H1    │ H2 │",
            "├───────┼────┤",
            "│ a     │ b  │",
            "│ c     │ d  │",
            "│ e | f │ x  │",
        ]
    );
    assert!(rows.iter().all(|r| row_columns(r) == row_columns(&rows[0])));
    let find = |row: usize, ch: char| rows[row].iter().find(|g| g.ch == ch).expect("glyph");
    assert!(find(2, 'b').modifiers.bold);
    assert!(find(3, 'd').modifiers.italic);
    assert_eq!(find(3, 'c').bg, Color::Indexed(CODE_BG));
    // The glyph for `b` stands for the byte of `b`, past the hidden `**`.
    assert_eq!(find(2, 'b').source_col, "| a | **".len());
    // The escaped pipe's glyph is the pipe byte, past the hidden backslash.
    assert_eq!(find(4, '|').source_col, "| e \\".len());
    // The caret row still shows its bytes.
    let line = src.lines().nth(2).expect("line");
    assert_eq!(glyph_text(&p.project_line(2, line, Some(0))), line);
}

fn kinds_of(source: &str) -> Vec<LineKind> {
    let p = MarkdownProjection::scan(source);
    (0..source.lines().count()).map(|i| p.kind(i)).collect()
}

fn revealed_text(source: &str, line: usize) -> String {
    let p = MarkdownProjection::scan(source);
    let text = source.lines().nth(line).unwrap_or("");
    glyph_text(&p.project_line(line, text, Some(0)))
}

fn raw_text(source: &str, line: usize) -> String {
    let p = MarkdownProjection::scan(source);
    let text = source.lines().nth(line).unwrap_or("");
    glyph_text(&p.project_raw_line(line, text))
}

// traceability: untraced - #545 fence delimiter projection; spec/traceability/features.yaml is protected
#[test]
fn a_fence_line_hides_its_markers_keeps_a_label_and_reveals_on_the_caret() {
    let src = "p\n```rust\nfn x() {}\n```\n~~~\nt\n~~~\n";
    assert_eq!(drawn(src, 1), "rust", "the info string stays as a label");
    assert_eq!(drawn(src, 3), "", "a closing fence draws nothing");
    assert_eq!(drawn(src, 4), "", "a tilde fence draws nothing");
    assert_eq!(drawn(src, 2), "fn x() {}", "the body is untouched");
    let p = MarkdownProjection::scan(src);
    let label = p.project_line(1, "```rust", None);
    assert!(label.iter().all(|g| g.bg == Color::Indexed(CODE_BG)));
    assert_eq!(
        label[0].source_col, 3,
        "the label glyph stands for its own byte"
    );
    // The caret line and the raw view show the fence as written.
    assert_eq!(revealed_text(src, 1), "```rust");
    assert_eq!(revealed_text(src, 3), "```");
    assert_eq!(raw_text(src, 1), "```rust");
    assert_eq!(raw_text(src, 4), "~~~");
    // A hidden fence line still has a caret column and a click column (both 0).
    let hidden = p.project_line(3, "```", None);
    assert_eq!(source_col_at(&hidden, 0), 0);
    assert_eq!(caret_screen_col(&hidden, 0), 0);
    // Hiding the fence does not change how the block is classified, which is
    // what the highlighter reads.
    assert_eq!(p.kind(1), LineKind::FenceDelimiter);
    assert_eq!(p.kind(2), LineKind::CodeBody);
}

// traceability: untraced - #545 fence label with indent and spaces
#[test]
fn a_fence_label_skips_indent_and_blanks_and_a_longer_run() {
    assert_eq!(drawn("  ````  md  \nx\n````\n", 0), "md");
    assert_eq!(drawn("```\nx\n```\n", 0), "");
}

// traceability: untraced - #546 indented code classification
#[test]
fn an_indented_line_after_a_blank_is_code_and_a_paragraph_continuation_is_not() {
    use LineKind::{IndentedCode, Plain};
    assert_eq!(
        kinds_of("para\n\n    code\n\n    more\n"),
        vec![Plain, Plain, IndentedCode, Plain, IndentedCode]
    );
    // CommonMark 4.4: it cannot interrupt a paragraph.
    assert_eq!(kinds_of("para\n    cont\n"), vec![Plain, Plain]);
    // A tab is four columns.
    assert_eq!(kinds_of("\n\tcode\n")[1], IndentedCode);
    // Three spaces is not enough.
    assert_eq!(kinds_of("\n   no\n")[1], Plain);
    // The first line of a document is left as it was (not code).
    assert_eq!(kinds_of("    first\n")[0], Plain);
    assert_eq!(kinds_of("\n    first\n")[1], IndentedCode);
}

// traceability: untraced - #546 indented code must not swallow list content
#[test]
fn an_indented_line_inside_a_list_is_list_content_not_code() {
    let kinds = kinds_of("- item\n\n    continued\n- next\n\n    again\n");
    assert!(
        kinds.iter().all(|k| *k != LineKind::IndentedCode),
        "{kinds:?}"
    );
    // After the list ends, an indented block is code again.
    let kinds = kinds_of("- item\n\nplain\n\n    code\n");
    assert_eq!(kinds[4], LineKind::IndentedCode);
    // A quote's lazy line is not code.
    assert_eq!(
        kinds_of("> q\n    lazy\n")[1],
        LineKind::LazyBlockQuote {
            depth: 1,
            hard_break: false,
        }
    );
}

// traceability: untraced - #546 indented code projection
#[test]
fn indented_code_is_literal_with_a_background_on_the_content() {
    let src = "p\n\n    a *b* `c`\n";
    assert_eq!(drawn(src, 2), "    a *b* `c`", "no markup is read in code");
    let p = MarkdownProjection::scan(src);
    let glyphs = p.project_line(2, "    a *b* `c`", None);
    assert!(glyphs[..4].iter().all(|g| g.bg == Color::Default));
    assert!(glyphs[4..].iter().all(|g| g.bg == Color::Indexed(CODE_BG)));
    assert!(glyphs.iter().all(|g| !g.modifiers.italic));
    assert_eq!(revealed_text(src, 2), "    a *b* `c`");
    assert_eq!(raw_text(src, 2), "    a *b* `c`");
}

// traceability: untraced - #540 ordered list paren delimiter
#[test]
fn an_ordered_marker_may_end_in_a_paren_and_needs_its_space() {
    let p = MarkdownProjection::scan("3) paren\n10) ten\n1)nope\n");
    assert_eq!(
        p.kind(0),
        LineKind::ListItem {
            indent: 0,
            marker_len: 3,
            ordered: true
        }
    );
    assert_eq!(
        p.kind(1),
        LineKind::ListItem {
            indent: 0,
            marker_len: 4,
            ordered: true
        }
    );
    assert_eq!(p.kind(2), LineKind::Plain);
    let glyphs = p.project_line(0, "3) paren", None);
    assert_eq!(glyph_text(&glyphs), "3) paren");
    assert_eq!(glyphs[0].fg, Color::Indexed(4));
    assert_eq!(glyphs[1].fg, Color::Indexed(4), "the paren is marker too");
    assert_eq!(glyphs[3].fg, Color::Default);
}

// traceability: untraced - #544 code span padding
#[test]
fn one_space_is_stripped_from_each_side_of_a_padded_code_span() {
    assert_eq!(drawn("` padded `\n", 0), "padded");
    assert_eq!(
        drawn("`  two  `\n", 0),
        " two ",
        "only one space per side goes"
    );
    assert_eq!(drawn("`  `\n", 0), "  ", "all spaces: nothing is stripped");
    assert_eq!(drawn("` a`\n", 0), " a", "one-sided padding stays");
    assert_eq!(drawn("`a `\n", 0), "a ");
    assert_eq!(drawn("`` ` ``\n", 0), "`");
    assert_eq!(revealed_text("` padded `\n", 0), "` padded `");
    assert_eq!(raw_text("` padded `\n", 0), "` padded `");
    let p = MarkdownProjection::scan("x ` p ` y\n");
    let glyphs = p.project_line(0, "x ` p ` y", None);
    assert_eq!(glyph_text(&glyphs), "x p y");
    let pg = glyphs.iter().find(|g| g.ch == 'p').unwrap();
    assert_eq!(pg.source_col, 4, "p stands for its own byte");
    assert_eq!(pg.bg, Color::Indexed(CODE_BG));
}

// traceability: untraced - #552 HTML block classification
#[test]
fn html_blocks_open_and_end_by_the_commonmark_conditions() {
    use LineKind::{HtmlBlock, Plain};
    // Type 6 ends at the blank line.
    assert_eq!(
        kinds_of("<div>\nb *x*\n</div>\n\nafter *y*\n"),
        vec![HtmlBlock, HtmlBlock, HtmlBlock, Plain, Plain]
    );
    // Type 2: a comment runs to `-->`, blank lines included.
    assert_eq!(
        kinds_of("<!-- a\n\n*b*\n-->\nafter\n"),
        vec![HtmlBlock, HtmlBlock, HtmlBlock, HtmlBlock, Plain]
    );
    assert_eq!(kinds_of("<!-- one -->\nafter\n"), vec![HtmlBlock, Plain]);
    // Type 1: script runs to its end tag, case-insensitively.
    assert_eq!(
        kinds_of("<script>\n\nx *y*\n</SCRIPT>\nafter\n"),
        vec![HtmlBlock, HtmlBlock, HtmlBlock, HtmlBlock, Plain]
    );
    // Type 7: a lone tag, but it cannot interrupt a paragraph.
    assert_eq!(
        kinds_of("<span class=\"a\">\nx *y*\n"),
        vec![HtmlBlock, HtmlBlock]
    );
    assert_eq!(kinds_of("para\n<span>\nx\n"), vec![Plain, Plain, Plain]);
    // Nor a lazy continuation of a quote or list paragraph.
    assert_eq!(
        kinds_of("> q\n<span>\n")[1],
        LineKind::LazyBlockQuote {
            depth: 1,
            hard_break: false,
        }
    );
    assert_eq!(kinds_of("- a\n<span>\n")[1], Plain);
    // A lone closing raw-text tag is not a type 7 block.
    assert_eq!(kinds_of("</pre>\n"), vec![Plain]);
    // A block-level tag does interrupt a paragraph.
    assert_eq!(
        kinds_of("para\n<div>\nx\n"),
        vec![Plain, HtmlBlock, HtmlBlock]
    );
}

// traceability: untraced - #552 things that are not HTML blocks
#[test]
fn inline_html_autolinks_and_fenced_html_are_not_html_blocks() {
    // Text before the tag: inline HTML in a paragraph.
    assert_eq!(kinds_of("a <b>x</b> *y*\n"), vec![LineKind::Plain]);
    assert_eq!(drawn("a <b>x</b> *y*\n", 0), "a <b>x</b> y");
    // A tag with trailing text is not a lone tag (type 7).
    assert_eq!(kinds_of("<b>x</b> *y*\n"), vec![LineKind::Plain]);
    // An autolink is not a tag.
    assert_eq!(kinds_of("<https://x.org>\n"), vec![LineKind::Plain]);
    // HTML inside a code fence is code.
    assert_eq!(
        kinds_of("```\n<div>\n```\n"),
        vec![
            LineKind::FenceDelimiter,
            LineKind::CodeBody,
            LineKind::FenceDelimiter
        ]
    );
    // A fence inside an open HTML block is content of that block.
    assert_eq!(
        kinds_of("<div>\n```\nx\n</div>\n\nz\n")[..4],
        [LineKind::HtmlBlock; 4]
    );
    // A closing tag alone is a block; an unknown inline tag name with
    // attributes that never close is not.
    assert_eq!(kinds_of("</div>\n"), vec![LineKind::HtmlBlock]);
    assert_eq!(kinds_of("<span class=\"a\n"), vec![LineKind::Plain]);
}

// traceability: untraced - #552 HTML block rendering and reveal
#[test]
fn an_html_block_line_is_drawn_exactly_as_written() {
    let src = "<div>\nblock *x* `y` [l](u)\n</div>\n";
    assert_eq!(drawn(src, 1), "block *x* `y` [l](u)");
    assert_eq!(revealed_text(src, 1), "block *x* `y` [l](u)");
    assert_eq!(raw_text(src, 1), "block *x* `y` [l](u)");
    let p = MarkdownProjection::scan(src);
    let glyphs = p.project_line(1, "block *x* `y` [l](u)", None);
    assert!(glyphs
        .iter()
        .all(|g| !g.modifiers.italic && g.bg == Color::Default));
}

// traceability: untraced - front matter lines are never code or html
#[test]
fn front_matter_interior_is_never_indented_code_or_html() {
    let kinds = kinds_of("---\n\n    k: v\n<div>\n---\n");
    assert!(
        kinds
            .iter()
            .all(|k| !matches!(k, LineKind::IndentedCode | LineKind::HtmlBlock)),
        "{kinds:?}"
    );
}

// traceability: untraced - #552 a lone tag after a heading starts an HTML block
#[test]
fn a_lone_tag_after_a_heading_starts_an_html_block() {
    let kinds = kinds_of("# H\n<span>\nx *y*\n");
    assert_eq!(kinds[1], LineKind::HtmlBlock);
    assert_eq!(kinds[2], LineKind::HtmlBlock);
}

// traceability: untraced - #552 a lone tag after a closed fence starts an HTML block
#[test]
fn a_lone_tag_after_a_closed_fence_starts_an_html_block() {
    let kinds = kinds_of("```\ncode\n```\n<span>\nx *y*\n");
    assert_eq!(kinds[3], LineKind::HtmlBlock);
    assert_eq!(kinds[4], LineKind::HtmlBlock);
}

// traceability: untraced - #552 a lone tag after a thematic break starts an HTML block
#[test]
fn a_lone_tag_after_a_thematic_break_starts_an_html_block() {
    let kinds = kinds_of("***\n<span>\nx *y*\n");
    assert_eq!(kinds[1], LineKind::HtmlBlock);
    assert_eq!(kinds[2], LineKind::HtmlBlock);
}

// traceability: untraced - #546 indented code after a non-paragraph block
#[test]
fn an_indented_line_after_a_heading_fence_rule_or_table_is_code() {
    assert_eq!(kinds_of("# H\n    code\n")[1], LineKind::IndentedCode);
    assert_eq!(
        kinds_of("```\nx\n```\n    code\n")[3],
        LineKind::IndentedCode
    );
    assert_eq!(kinds_of("***\n    code\n")[1], LineKind::IndentedCode);
    assert_eq!(
        kinds_of("| a | b |\n|---|---|\n| 1 | 2 |\n    code\n")[3],
        LineKind::IndentedCode
    );
    // A paragraph is still not interrupted.
    assert_eq!(kinds_of("para\n    cont\n")[1], LineKind::Plain);
}

// traceability: untraced - an image-only line is a paragraph: neither code nor a lone tag may interrupt it
#[test]
fn an_image_line_is_a_paragraph_that_code_and_lone_tags_do_not_interrupt() {
    assert_eq!(kinds_of("![a](b.png)\n    cont\n")[1], LineKind::Plain);
    assert_eq!(kinds_of("![a](b.png)\n<span>\n")[1], LineKind::Plain);
}

// ---------------------------------------------------------------------------
// #542 setext headings, #547 escapes / hard breaks / entities, #548 reference
// links and bare URLs, #549 inline images.
// ---------------------------------------------------------------------------

fn doc_glyphs(source: &str, line: usize) -> Vec<ProjectedGlyph> {
    let p = MarkdownProjection::scan(source);
    p.project_line(line, source.lines().nth(line).unwrap_or(""), None)
}

// traceability: untraced - #542 setext heading projection; spec/traceability/features.yaml is protected
#[test]
fn a_setext_title_draws_as_a_heading_and_its_underline_is_hidden() {
    let src = "Title\n=====\n\nSub\n---\nafter";
    assert_eq!(
        kinds_of(src),
        [
            LineKind::SetextHeading(1),
            LineKind::SetextUnderline(1),
            LineKind::Plain,
            LineKind::SetextHeading(2),
            LineKind::SetextUnderline(2),
            LineKind::Plain,
        ]
    );
    let title = doc_glyphs(src, 0);
    assert_eq!(glyph_text(&title), "Title");
    assert!(title
        .iter()
        .all(|g| g.modifiers.bold && g.fg != Color::Default));
    assert_ne!(
        doc_glyphs(src, 0)[0].fg,
        doc_glyphs(src, 3)[0].fg,
        "level 1 and level 2 use different colours"
    );
    assert_eq!(drawn(src, 1), "");
    assert_eq!(drawn(src, 4), "");
    assert_eq!(drawn(src, 5), "after");
    // The caret line and the raw view show the source; nothing is lost.
    let p = MarkdownProjection::scan(src);
    assert_eq!(glyph_text(&p.project_line(1, "=====", Some(0))), "=====");
    assert_eq!(glyph_text(&p.project_raw_line(1, "=====")), "=====");
    assert_eq!(glyph_text(&p.project_line(0, "Title", Some(0))), "Title");
    // The title runs the inline pass; its glyphs keep their source columns.
    let src = "a **b** c\n---";
    assert_eq!(drawn(src, 0), "a b c");
    assert_eq!(source_col_at(&doc_glyphs(src, 0), 2), 4);
    // A caret on a hidden underline lands at the end of the line.
    let hidden = doc_glyphs("T\n--", 1);
    assert!(hidden.is_empty());
    assert_eq!(normalise_source_col(&hidden, 0, 2), 2);
}

// traceability: untraced - #542 what is and is not a setext underline
#[test]
fn only_a_plain_paragraph_line_outside_a_container_takes_a_setext_underline() {
    // Up to three spaces of indent and trailing blanks; any run length.
    assert_eq!(kinds_of("T\n  ===  ")[1], LineKind::SetextUnderline(1));
    assert_eq!(kinds_of("T\n-")[1], LineKind::SetextUnderline(2));
    // Four spaces is paragraph text, a mixed run is not an underline.
    assert_eq!(kinds_of("T\n    ===")[1], LineKind::Plain);
    assert_eq!(kinds_of("T\n=-=")[1], LineKind::Plain);
    // After a blank line `---` is a rule and `===` is text.
    assert_eq!(kinds_of("T\n\n---")[2], LineKind::ThematicBreak);
    assert_eq!(kinds_of("T\n\n===")[2], LineKind::Plain);
    // Only the line directly above is the title of a longer paragraph.
    assert_eq!(
        kinds_of("one\ntwo\n===")[..2],
        [LineKind::Plain, LineKind::SetextHeading(1)]
    );
    // A list item, a quote and their lazy continuations are not titles: the
    // dashes are a rule (CommonMark 4.3), not a heading and not literal.
    for src in [
        "- item\n---",
        "- item\nlazy\n---",
        "> quote\n---",
        "> quote\nlazy\n---",
        "- item\n\n  para\n---",
    ] {
        let last = src.lines().count() - 1;
        assert_eq!(kinds_of(src)[last], LineKind::ThematicBreak, "{src:?}");
        assert!(
            !matches!(kinds_of(src)[last - 1], LineKind::SetextHeading(_)),
            "{src:?}"
        );
    }
    // Not under headings, rules, code or tables.
    assert_eq!(kinds_of("# H\n===")[1], LineKind::Plain);
    assert_eq!(kinds_of("***\n---")[1], LineKind::ThematicBreak);
    assert_eq!(
        kinds_of("| a | b |\n|---|---|\n---")[2],
        LineKind::ThematicBreak
    );
    // Front matter keeps its delimiters literal and never makes a title.
    assert_eq!(
        kinds_of("---\ntitle: x\n---\nbody")[..3]
            .iter()
            .filter(|k| matches!(k, LineKind::SetextHeading(_) | LineKind::SetextUnderline(_)))
            .count(),
        0
    );
}

// traceability: untraced - #547 backslash escapes
#[test]
fn a_backslash_before_punctuation_is_hidden_and_other_backslashes_stay() {
    assert_eq!(drawn(r"a \* b \# c \_ d \` e", 0), "a * b # c _ d ` e");
    assert_eq!(drawn(r"double \\ x", 0), r"double \ x");
    assert_eq!(
        drawn(r"\\\* star", 0),
        r"\* star",
        "an escaped backslash then an escaped star"
    );
    assert_eq!(drawn(r"not \a \x \1 \é", 0), r"not \a \x \1 \é");
    // Code spans, the caret line and the raw view keep the backslash.
    assert_eq!(drawn(r"`a\*b` \*", 0), r"a\*b *");
    let src = r"esc \* here";
    let p = MarkdownProjection::scan(src);
    assert_eq!(glyph_text(&p.project_line(0, src, Some(0))), src);
    assert_eq!(glyph_text(&p.project_raw_line(0, src)), src);
    // The star keeps its own source byte; the hidden backslash costs no byte.
    let glyphs = p.project_line(0, src, None);
    assert_eq!(source_col_at(&glyphs, 4), 5);
    assert_eq!(caret_screen_col(&glyphs, 5), 4);
    assert_eq!(normalise_source_col(&glyphs, 4, src.len()), 5);
    // Headings, list items, quotes and table cells project escapes too.
    assert_eq!(drawn(r"# a \# b", 0), r"a # b");
    assert_eq!(drawn(r"- a \* b", 0), "\u{2022} a * b");
    assert_eq!(drawn(r"> a \* b", 0), "\u{2502} a * b");
}

// traceability: untraced - #547 trailing backslash hard break
#[test]
fn a_trailing_backslash_is_hidden_only_where_it_is_a_hard_break() {
    let src = "one\\\ntwo\\\nthree\n\nend\\\n\nx";
    assert_eq!(
        kinds_of(src),
        [
            LineKind::PlainHardBreak,
            LineKind::PlainHardBreak,
            LineKind::Plain,
            LineKind::Plain,
            LineKind::Plain,
            LineKind::Plain,
            LineKind::Plain,
        ]
    );
    assert_eq!(drawn(src, 0), "one");
    assert_eq!(drawn(src, 1), "two");
    assert_eq!(
        drawn(src, 4),
        "end\\",
        "a backslash that ends its paragraph is literal"
    );
    // An even run is an escaped backslash, not a break.
    assert_eq!(kinds_of("a\\\\\nb")[0], LineKind::Plain);
    // The caret line and raw view show it.
    let p = MarkdownProjection::scan(src);
    assert_eq!(glyph_text(&p.project_line(0, "one\\", Some(0))), "one\\");
    assert_eq!(glyph_text(&p.project_raw_line(0, "one\\")), "one\\");
    // A break line is still a paragraph line: a pipe table header is not hidden by it.
    assert_eq!(
        kinds_of("a | b\\\n--- | ---\nc | d")[..2],
        [
            LineKind::Table {
                id: 0,
                row: TableRow::Header
            },
            LineKind::Table {
                id: 0,
                row: TableRow::Delimiter
            }
        ]
    );
}

// traceability: untraced - #547 entity references
#[test]
fn entity_references_draw_the_character_they_stand_for() {
    assert_eq!(
        drawn("a &amp; b &lt; c &gt; &quot;d&quot; &copy;", 0),
        "a & b < c > \"d\" \u{a9}"
    );
    // East Asian ambiguous characters (`&reg;`, `&#174;`, `&#xB0;`) are not
    // decoded: their width depends on the terminal setting.
    for line in ["&reg; x", "&#174; x", "&#xB0; x"] {
        assert_eq!(drawn(line, 0), line, "{line:?}");
    }
    assert_eq!(
        drawn("hash &#35; and &#x23; and &#X41;", 0),
        "hash # and # and A"
    );
    // Unknown, malformed and out-of-range references stay as typed.
    for line in [
        "&bogus; x",
        "&amp x",
        "&#; x",
        "&#xZZ; x",
        "&#0; x",
        "&#1114112; x",
        "&#10; x",
        "&#x4E2D; wide",
        "&; x",
        "& amp;",
    ] {
        assert_eq!(drawn(line, 0), line, "{line:?}");
    }
    // Escaped and code-span entities are literal; the caret line and raw view show source.
    assert_eq!(drawn(r"\&amp; `&amp;`", 0), "&amp; &amp;");
    let src = "x &copy; y";
    let p = MarkdownProjection::scan(src);
    assert_eq!(glyph_text(&p.project_line(0, src, Some(0))), src);
    assert_eq!(glyph_text(&p.project_raw_line(0, src)), src);
    // The glyph stands for all six bytes: the next glyph is the space after `;`.
    let glyphs = p.project_line(0, src, None);
    assert_eq!(
        (glyphs[2].ch, glyphs[2].source_col, glyphs[2].source_len),
        ('\u{a9}', 2, 6)
    );
    assert_eq!(source_col_at(&glyphs, 3), 8);
    assert_eq!(caret_screen_col(&glyphs, 5), 3);
    // Entities that are not decoded do not change the line's width in a table.
    assert_eq!(
        drawn("| a &amp; b |\n|---|\n| c |", 0).trim(),
        "\u{2502} a & b \u{2502}"
    );
}

// traceability: untraced - #548 link reference definitions and reference links
#[test]
fn reference_links_with_a_definition_draw_their_text_and_definitions_draw_nothing() {
    let src = "[full][One] [Collapsed][] [short]\n\n[one]: https://x.example \"T\"\n[collapsed]:  <https://y.example>\n[SHORT]: /z";
    let kinds = kinds_of(src);
    assert_eq!(kinds[2..], [LineKind::LinkDefinition; 3]);
    assert_eq!(drawn(src, 0), "full Collapsed short");
    for line in 2..5 {
        assert_eq!(drawn(src, line), "");
    }
    // Labels match case-insensitively with whitespace collapsed; the text is link coloured.
    let glyphs = doc_glyphs(src, 0);
    assert!(glyphs
        .iter()
        .filter(|g| g.ch != ' ')
        .all(|g| g.fg == Color::Indexed(LINK_FG)));
    assert_eq!(
        glyphs[0].source_col, 1,
        "the label starts after the hidden bracket"
    );
    // The caret line and raw view show the source.
    let p = MarkdownProjection::scan(src);
    assert_eq!(
        glyph_text(&p.project_line(2, "[one]: https://x.example \"T\"", Some(0))),
        "[one]: https://x.example \"T\""
    );
    assert_eq!(
        glyph_text(&p.project_raw_line(0, "[full][One] [Collapsed][] [short]")),
        "[full][One] [Collapsed][] [short]"
    );
}

// traceability: untraced - #548 undefined references and non-definitions stay literal
#[test]
fn reference_syntax_without_a_definition_stays_as_typed() {
    // No definitions at all, or the label is not one of them.
    for src in ["a[1][2] and [x] and [y][]", "[a][b]\n\n[c]: /z"] {
        assert_eq!(drawn(src, 0), src.lines().next().unwrap());
    }
    // A definition is not a footnote, cannot interrupt a paragraph, and needs a destination.
    let src = "para\n[a]: /z\n\n[^1]: note\n[b]:\n[c]: has space\n\n    [d]: /indented\n[a] use";
    assert_eq!(
        kinds_of(src),
        [
            LineKind::Plain,
            LineKind::Plain,
            LineKind::Plain,
            LineKind::Plain,
            LineKind::Plain,
            LineKind::Plain,
            LineKind::Plain,
            LineKind::IndentedCode,
            LineKind::Plain,
        ]
    );
    assert_eq!(
        drawn(src, 8),
        "[a] use",
        "an interrupted paragraph defines nothing"
    );
    // A task box and an inline link next to a definition keep their own handling.
    let src = "[x]: /z\n- [x] done [x]\n[y](u) [x]";
    assert_eq!(drawn(src, 1), "\u{2022} \u{2611} done [x]");
    assert_eq!(drawn(src, 2), "y [x]");
    // Escaped and image brackets are not reference links.
    let src = "[a]: /z\n\\[a] ![a] [a]\n[a]";
    assert_eq!(drawn(src, 1), "[a] ![a] a");
    // Tables keep the width they were laid out with: no reference projection in cells.
    assert_eq!(drawn("[a]: /z\n| [a] |\n|---|", 1), "\u{2502} [a] \u{2502}");
}

// traceability: untraced - #548 the scan keeps a bounded number of definitions
#[test]
fn only_the_first_definitions_are_kept_and_hidden() {
    let mut src = String::new();
    for i in 0..60 {
        use std::fmt::Write as _;
        let _ = writeln!(src, "[l{i}]: /z");
    }
    src.push_str("\n[l0] [l47] [l48] [l59]");
    let p = MarkdownProjection::scan(&src);
    assert_eq!(p.kind(47), LineKind::LinkDefinition);
    assert_eq!(
        p.kind(48),
        LineKind::Plain,
        "past the cap the definition is plain text"
    );
    let line = src.lines().last().unwrap();
    assert_eq!(
        glyph_text(&p.project_line(61, line, None)),
        "l0 l47 [l48] [l59]"
    );
    assert!(p.retained_bytes() <= MarkdownProjection::estimate_retained_bytes(62, 0));
    // A repeated label costs nothing and is hidden too.
    assert_eq!(kinds_of("[a]: /z\n[A]: /y")[1], LineKind::LinkDefinition);
}

// traceability: untraced - #548 bare URLs
#[test]
fn bare_http_urls_are_link_coloured_and_keep_their_text() {
    let coloured = |line: &str| -> String {
        doc_glyphs(line, 0)
            .iter()
            .filter(|g| g.fg == Color::Indexed(LINK_FG))
            .map(|g| g.ch)
            .collect()
    };
    assert_eq!(
        coloured("see https://a.example/p?q=1 now"),
        "https://a.example/p?q=1"
    );
    assert_eq!(
        coloured("(http://a.example/x), and https://b.example."),
        "http://a.example/xhttps://b.example"
    );
    assert_eq!(
        coloured("https://a.example/f_(x))"),
        "https://a.example/f_(x)"
    );
    assert_eq!(coloured("*https://a.example*"), "https://a.example");
    // Not a URL: no host, glued to a word, an angle autolink, inside code or an inline link.
    for line in [
        "https:// x",
        "xhttps://a.example",
        "`https://a.example`",
        "[t](https://a.example)",
        "ftp://a.example",
    ] {
        assert_eq!(coloured(line), "", "{line:?}");
    }
    // The text is not rewritten, on the caret line or off it.
    assert_eq!(
        drawn("see https://a.example/p now", 0),
        "see https://a.example/p now"
    );
    let p = MarkdownProjection::scan("https://a.example");
    assert!(p
        .project_line(0, "https://a.example", Some(0))
        .iter()
        .all(|g| g.fg == Color::Default));
}

// traceability: untraced - #549 inline images
#[test]
fn an_inline_image_draws_its_alt_text_as_a_link_label() {
    let src = "inline ![alt text](p.png) mid";
    let glyphs = doc_glyphs(src, 0);
    assert_eq!(glyph_text(&glyphs), "inline alt text mid");
    let label: String = glyphs
        .iter()
        .filter(|g| g.fg == Color::Indexed(LINK_FG))
        .map(|g| g.ch)
        .collect();
    assert_eq!(label, "alt text");
    assert_eq!(
        source_col_at(&glyphs, 7),
        9,
        "the alt text starts after `![`"
    );
    assert_eq!(
        source_col_at(&glyphs, 15),
        25,
        "the space after the image is the byte after `)`"
    );
    // The attribute block goes with it; a half-understood one stays visible.
    let sized = "inline ![sized](p.png){width=4c height=2c} tail";
    assert_eq!(drawn(sized, 0), "inline sized tail");
    assert_eq!(source_col_at(&doc_glyphs(sized, 0), 12), 42);
    assert_eq!(
        drawn("x ![a](p.png){width=4 height=2c} y", 0),
        "x a{width=4 height=2c} y"
    );
    // Several, beside a link, in a list, and with an empty alt left as typed.
    assert_eq!(drawn("![a](1.png) and ![b](2.png) [c](u)", 0), "a and b c");
    assert_eq!(drawn("- see ![a](1.png)", 0), "\u{2022} see a");
    assert_eq!(drawn("x ![](p.png) y", 0), "x ![](p.png) y");
    // Code spans shield, an escaped `!` makes a link, the caret line and raw view show source.
    assert_eq!(drawn("`![a](p.png)` x", 0), "![a](p.png) x");
    let p = MarkdownProjection::scan(src);
    assert_eq!(glyph_text(&p.project_line(0, src, Some(0))), src);
    assert_eq!(glyph_text(&p.project_raw_line(0, src)), src);
    // An image alone on its line is still an image block, not projected here.
    let alone = "![a](p.png){width=4c height=2c}";
    let p = MarkdownProjection::scan(alone);
    assert!(matches!(p.kind(0), LineKind::Image { .. }));
    assert_eq!(glyph_text(&p.project_line(0, alone, None)), alone);
}

// traceability: untraced - review of #547: a stale line must not panic or lose a glyph in the hard-break arm
#[test]
fn a_hard_break_line_projected_with_stale_text_does_not_panic_or_drop_a_glyph() {
    let p = MarkdownProjection::scan("a\\\nb");
    assert_eq!(p.kind(0), LineKind::PlainHardBreak);
    assert!(p.project_line(0, "", None).is_empty());
    assert_eq!(glyph_text(&p.project_line(0, "xyz", None)), "xyz");
}

// traceability: untraced - review of #549: a list, quote or heading holding only an image is not an image block, so it projects
#[test]
fn an_image_alone_inside_a_list_item_quote_or_heading_is_projected() {
    assert_eq!(drawn("- ![a](p.png)", 0), "\u{2022} a");
    assert_eq!(drawn("> ![a](p.png)", 0), "\u{2502} a");
    assert_eq!(drawn("# ![a](p.png)", 0), "a");
}

// traceability: untraced - review of #547: escapes in table cells keep the column widths and borders aligned
#[test]
fn escapes_in_table_cells_keep_every_row_the_same_width() {
    let src = "| a \\| b | \\*x\\* |\n|---|---|\n| 1 | \\\\ |\n| &amp; | z |";
    let widths: Vec<usize> = (0..4)
        .map(|i| {
            let line = src.lines().nth(i).unwrap();
            let p = MarkdownProjection::scan(src);
            p.project_line(i, line, None)
                .iter()
                .map(|g| usize::from(g.columns))
                .sum()
        })
        .collect();
    assert!(widths.iter().all(|w| *w == widths[0]), "{widths:?}");
    let rows: Vec<String> = (0..4).map(|i| drawn(src, i)).collect();
    assert_eq!(
        rows,
        [
            "\u{2502} a | b \u{2502} *x* \u{2502}",
            "\u{251c}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{253c}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2524}",
            "\u{2502} 1     \u{2502} \\   \u{2502}",
            "\u{2502} &     \u{2502} z   \u{2502}",
        ]
    );
}

// traceability: untraced - review of #547 #548: one very long line stays linear (a scaling check, not a wall-clock cap)
#[test]
fn a_long_line_of_escapes_entities_and_urls_projects_in_linear_time() {
    fn project_work_with_delay(line: &str, delay: std::time::Duration) -> usize {
        super::reset_projection_work_count();
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
        let glyphs = MarkdownProjection::scan(line).project_line(0, line, None);
        assert!(!glyphs.is_empty());
        super::projection_work_count()
    }
    fn project_work(line: &str) -> usize {
        project_work_with_delay(line, std::time::Duration::ZERO)
    }
    fn within_linear_work_ratio(small: usize, large: usize) -> bool {
        small > 0 && large <= small.saturating_mul(5)
    }
    type Shape = fn(usize) -> String;
    let shapes: [(&str, Shape); 5] = [
        ("escapes", |n| "\\*".repeat(n)),
        ("entities", |n| "&amp;".repeat(n)),
        ("bare ampersands", |n| "&".repeat(n)),
        ("unbalanced parens", |n| {
            format!("http://x{}", ")".repeat(n))
        }),
        ("angle autolinks", |n| "<http://a>".repeat(n)),
    ];
    for (name, shape) in shapes {
        let small_line = shape(50_000);
        let large_line = shape(200_000);
        let small = project_work(&small_line);
        let large = project_work(&large_line);
        // Four times the input: linear work is about 4x, quadratic about 16x.
        assert!(
            within_linear_work_ratio(small, large),
            "{name}: 50k work {small}, 200k work {large} exceeds 5x linear ratio"
        );
        if name == "bare ampersands" {
            let delayed_large =
                project_work_with_delay(&large_line, std::time::Duration::from_millis(50));
            assert_eq!(
                delayed_large, large,
                "injected host delay must not change deterministic work count"
            );
            assert!(within_linear_work_ratio(small, delayed_large));
        }
    }

    // Quadratic-mutant control (FLAKEMDLIN1-03): when the unbalanced-paren
    // URL scan recounts parentheses across the prefix on each trailing `)`,
    // the work at 200k is ~16x the work at 50k and fails the 5x linear check.
    let (quad_small, quad_large) = super::with_quadratic_url_recount(|| {
        let shape = shapes[3].1;
        (project_work(&shape(50_000)), project_work(&shape(200_000)))
    });
    assert!(
        !within_linear_work_ratio(quad_small, quad_large),
        "quadratic mutant control must fail the 5x linear ratio check: 50k work {quad_small}, 200k work {quad_large}"
    );
}

/// Deterministic work in scan + projection, for rendered, revealed and raw views.
fn project_work(line: &str, view: u8) -> usize {
    super::reset_projection_work_count();
    // A linear step budget also stops a quadratic mutant before it can monopolize the gate.
    super::with_projection_work_limit(line.len().saturating_mul(100), || {
        let p = MarkdownProjection::scan(line);
        let glyphs = match view {
            0 => p.project_line(0, line, None),
            1 => p.project_line(0, line, Some(0)),
            _ => p.project_raw_line(0, line),
        };
        assert!(!glyphs.is_empty());
        super::projection_work_count()
    })
}

/// Four times the input permits at most five times the observed scan work.
fn assert_scales_linearly(name: &str, unit: &str, views: &[u8]) {
    for &view in views {
        let small = project_work(&unit.repeat(50_000), view);
        let large = project_work(&unit.repeat(200_000), view);
        assert!(
            small > 0 && large <= small.saturating_mul(5),
            "{name} view {view}: 50k work {small}, 200k work {large} exceeds 5x linear ratio"
        );
    }
}

// traceability: untraced - R5-LIN-01: one line of emphasis spans projects in linear time
#[test]
fn a_long_line_of_emphasis_spans_projects_in_linear_time() {
    assert_scales_linearly("emphasis", "*a* ", &[0, 1, 2]);
}

// traceability: untraced - R5-LIN-02: one line of inline links projects in linear time, rendered and raw
#[test]
fn a_long_line_of_inline_links_projects_in_linear_time_rendered_and_raw() {
    assert_scales_linearly("links", "[a](b) ", &[0, 2]);
}

// traceability: untraced - R5-LIN-03: one line of code spans projects in linear time
#[test]
fn a_long_line_of_code_spans_projects_in_linear_time() {
    assert_scales_linearly("code spans", "`a` ", &[0, 1, 2]);
}

// traceability: untraced - R5-LIN-01: nested emphasis, strong and code on one line stays linear
#[test]
fn a_long_line_of_nested_emphasis_and_code_projects_in_linear_time() {
    assert_scales_linearly("nested", "*a **b `c` d** e* [l](t) ", &[0, 1, 2]);
}

// traceability: untraced - R5-LIN-05: no per-span clone of the glyph vector: span-dense output stays linear and tight
#[test]
fn inline_projection_does_not_clone_the_glyph_vector_per_span() {
    assert_scales_linearly("dense spans", "*a**b*`c`[d](e)", &[0, 2]);
    let line = "*a* ".repeat(100_000);
    let glyphs = MarkdownProjection::scan(&line).project_line(0, &line, None);
    assert_eq!(
        glyphs.len(),
        200_000,
        "markers hidden, content and spaces kept"
    );
    assert!(glyphs.capacity() <= glyphs.len() * 4);
}

/// The inline-projection equivalence table input: 30 mixed lines.
const TABLE_LINES: [&str; 30] = [
    r"plain text",
    r"*em* and **strong** and ***both***",
    r"_under_ and __dunder__ my_var_name",
    r"a `code` b ``co`de`` c",
    r"`` padded `` x ` sp ` y",
    r#"[link](http://x.com) and [two](b "t")"#,
    r"![alt](img.png){width=4c height=2c} text",
    r"[ref text][ref] and [ref][] and [ref] and [undef]",
    r"\*not em\* and \\*em\\* \[x\]",
    r"&amp; &lt;&gt; &#35; &#x23; & &copy; &bogus;",
    r"see https://example.com/a_(b)). and http://x.y?",
    r"**bold *nested em* bold** and *em **strong** em*",
    r"*em with `code *star` inside*",
    r"[`code` link](t) and `[not](link)`",
    r"[*em* label](t) and [**s**](u)",
    r"**unclosed and *unclosed2 and `unclosed",
    r"2 * 3 * 4 and a*b*c",
    r"[](empty) and ![](img)",
    r"![alt](a) [l](b) ![alt2](c){width=1c}",
    r"- *item* with [link](x)",
    r"* list *em* item and `c`",
    r"# heading *em* [l](x)",
    r"> quote **strong** `c` [r][ref]",
    r"1. numbered [r][ref] &amp; ***x***",
    r"***a** b* and *a **b***",
    r"héllo *wörld* `日本` [リンク](t)",
    r"\\\*x\\\* \\*y\\* \`z\`",
    r"<http://auto.link> and https://a.b/c, and (https://d.e)",
    r"*a*`b`*c*[d](e)![f](g)&amp;\&",
    r"[a](b)[c](d)[e](f) **x****y** *__z__*",
];

/// Every glyph field of `line` in one view (0 rendered, 1 revealed, 2 raw),
/// one `ch,col,len,fg,bg,mods,columns[,tail]` group per glyph. The document
/// carries a `[ref]` definition so reference links resolve.
fn dump_glyphs(line: &str, view: usize) -> String {
    fn colour(c: Color) -> String {
        match c {
            Color::Default => "d".to_string(),
            Color::Indexed(n) => format!("i{n}"),
            Color::Rgb(r, g, b) => format!("r{r}.{g}.{b}"),
        }
    }
    let p = MarkdownProjection::scan(&format!("{line}\n[ref]: http://r\n"));
    let glyphs = match view {
        0 => p.project_line(0, line, None),
        1 => p.project_line(0, line, Some(0)),
        _ => p.project_raw_line(0, line),
    };
    glyphs
        .iter()
        .map(|g| {
            format!(
                "{:?},{},{},{},{},{},{}{}",
                g.ch,
                g.source_col,
                g.source_len,
                colour(g.fg),
                colour(g.bg),
                g.modifiers.to_slots(),
                g.columns,
                g.tail.as_ref().map_or(String::new(), |t| format!(",{t:?}")),
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Expected glyph dumps for [`TABLE_LINES`] in the rendered, revealed and raw
/// views, produced by [`dump_glyphs`] on unmodified main 82b8d9e0 before the
/// R5 linear-time change.
#[rustfmt::skip]
const TABLE_EXPECTED: [[&str; 3]; 30] = [
    [
        "'p',0,1,d,d,--------,1 'l',1,1,d,d,--------,1 'a',2,1,d,d,--------,1 'i',3,1,d,d,--------,1 'n',4,1,d,d,--------,1 ' ',5,1,d,d,--------,1 't',6,1,d,d,--------,1 'e',7,1,d,d,--------,1 'x',8,1,d,d,--------,1 't',9,1,d,d,--------,1",
        "'p',0,1,d,d,--------,1 'l',1,1,d,d,--------,1 'a',2,1,d,d,--------,1 'i',3,1,d,d,--------,1 'n',4,1,d,d,--------,1 ' ',5,1,d,d,--------,1 't',6,1,d,d,--------,1 'e',7,1,d,d,--------,1 'x',8,1,d,d,--------,1 't',9,1,d,d,--------,1",
        "'p',0,1,d,d,--------,1 'l',1,1,d,d,--------,1 'a',2,1,d,d,--------,1 'i',3,1,d,d,--------,1 'n',4,1,d,d,--------,1 ' ',5,1,d,d,--------,1 't',6,1,d,d,--------,1 'e',7,1,d,d,--------,1 'x',8,1,d,d,--------,1 't',9,1,d,d,--------,1",
    ],
    [
        "'e',1,1,d,d,--i-----,1 'm',2,1,d,d,--i-----,1 ' ',4,1,d,d,--------,1 'a',5,1,d,d,--------,1 'n',6,1,d,d,--------,1 'd',7,1,d,d,--------,1 ' ',8,1,d,d,--------,1 's',11,1,d,d,b-------,1 't',12,1,d,d,b-------,1 'r',13,1,d,d,b-------,1 'o',14,1,d,d,b-------,1 'n',15,1,d,d,b-------,1 'g',16,1,d,d,b-------,1 ' ',19,1,d,d,--------,1 'a',20,1,d,d,--------,1 'n',21,1,d,d,--------,1 'd',22,1,d,d,--------,1 ' ',23,1,d,d,--------,1 'b',27,1,d,d,b-i-----,1 'o',28,1,d,d,b-i-----,1 't',29,1,d,d,b-i-----,1 'h',30,1,d,d,b-i-----,1",
        "'*',0,1,d,d,--i-----,1 'e',1,1,d,d,--i-----,1 'm',2,1,d,d,--i-----,1 '*',3,1,d,d,--i-----,1 ' ',4,1,d,d,--------,1 'a',5,1,d,d,--------,1 'n',6,1,d,d,--------,1 'd',7,1,d,d,--------,1 ' ',8,1,d,d,--------,1 '*',9,1,d,d,b-------,1 '*',10,1,d,d,b-------,1 's',11,1,d,d,b-------,1 't',12,1,d,d,b-------,1 'r',13,1,d,d,b-------,1 'o',14,1,d,d,b-------,1 'n',15,1,d,d,b-------,1 'g',16,1,d,d,b-------,1 '*',17,1,d,d,b-------,1 '*',18,1,d,d,b-------,1 ' ',19,1,d,d,--------,1 'a',20,1,d,d,--------,1 'n',21,1,d,d,--------,1 'd',22,1,d,d,--------,1 ' ',23,1,d,d,--------,1 '*',24,1,d,d,--i-----,1 '*',25,1,d,d,b-i-----,1 '*',26,1,d,d,b-i-----,1 'b',27,1,d,d,b-i-----,1 'o',28,1,d,d,b-i-----,1 't',29,1,d,d,b-i-----,1 'h',30,1,d,d,b-i-----,1 '*',31,1,d,d,b-i-----,1 '*',32,1,d,d,b-i-----,1 '*',33,1,d,d,--i-----,1",
        "'*',0,1,i8,d,--i-----,1 'e',1,1,d,d,--i-----,1 'm',2,1,d,d,--i-----,1 '*',3,1,i8,d,--i-----,1 ' ',4,1,d,d,--------,1 'a',5,1,d,d,--------,1 'n',6,1,d,d,--------,1 'd',7,1,d,d,--------,1 ' ',8,1,d,d,--------,1 '*',9,1,i8,d,b-------,1 '*',10,1,i8,d,b-------,1 's',11,1,d,d,b-------,1 't',12,1,d,d,b-------,1 'r',13,1,d,d,b-------,1 'o',14,1,d,d,b-------,1 'n',15,1,d,d,b-------,1 'g',16,1,d,d,b-------,1 '*',17,1,i8,d,b-------,1 '*',18,1,i8,d,b-------,1 ' ',19,1,d,d,--------,1 'a',20,1,d,d,--------,1 'n',21,1,d,d,--------,1 'd',22,1,d,d,--------,1 ' ',23,1,d,d,--------,1 '*',24,1,i8,d,--i-----,1 '*',25,1,i8,d,b-i-----,1 '*',26,1,i8,d,b-i-----,1 'b',27,1,d,d,b-i-----,1 'o',28,1,d,d,b-i-----,1 't',29,1,d,d,b-i-----,1 'h',30,1,d,d,b-i-----,1 '*',31,1,i8,d,b-i-----,1 '*',32,1,i8,d,b-i-----,1 '*',33,1,i8,d,--i-----,1",
    ],
    [
        "'u',1,1,d,d,--i-----,1 'n',2,1,d,d,--i-----,1 'd',3,1,d,d,--i-----,1 'e',4,1,d,d,--i-----,1 'r',5,1,d,d,--i-----,1 ' ',7,1,d,d,--------,1 'a',8,1,d,d,--------,1 'n',9,1,d,d,--------,1 'd',10,1,d,d,--------,1 ' ',11,1,d,d,--------,1 'd',14,1,d,d,b-------,1 'u',15,1,d,d,b-------,1 'n',16,1,d,d,b-------,1 'd',17,1,d,d,b-------,1 'e',18,1,d,d,b-------,1 'r',19,1,d,d,b-------,1 ' ',22,1,d,d,--------,1 'm',23,1,d,d,--------,1 'y',24,1,d,d,--------,1 '_',25,1,d,d,--------,1 'v',26,1,d,d,--------,1 'a',27,1,d,d,--------,1 'r',28,1,d,d,--------,1 '_',29,1,d,d,--------,1 'n',30,1,d,d,--------,1 'a',31,1,d,d,--------,1 'm',32,1,d,d,--------,1 'e',33,1,d,d,--------,1",
        "'_',0,1,d,d,--i-----,1 'u',1,1,d,d,--i-----,1 'n',2,1,d,d,--i-----,1 'd',3,1,d,d,--i-----,1 'e',4,1,d,d,--i-----,1 'r',5,1,d,d,--i-----,1 '_',6,1,d,d,--i-----,1 ' ',7,1,d,d,--------,1 'a',8,1,d,d,--------,1 'n',9,1,d,d,--------,1 'd',10,1,d,d,--------,1 ' ',11,1,d,d,--------,1 '_',12,1,d,d,b-------,1 '_',13,1,d,d,b-------,1 'd',14,1,d,d,b-------,1 'u',15,1,d,d,b-------,1 'n',16,1,d,d,b-------,1 'd',17,1,d,d,b-------,1 'e',18,1,d,d,b-------,1 'r',19,1,d,d,b-------,1 '_',20,1,d,d,b-------,1 '_',21,1,d,d,b-------,1 ' ',22,1,d,d,--------,1 'm',23,1,d,d,--------,1 'y',24,1,d,d,--------,1 '_',25,1,d,d,--------,1 'v',26,1,d,d,--------,1 'a',27,1,d,d,--------,1 'r',28,1,d,d,--------,1 '_',29,1,d,d,--------,1 'n',30,1,d,d,--------,1 'a',31,1,d,d,--------,1 'm',32,1,d,d,--------,1 'e',33,1,d,d,--------,1",
        "'_',0,1,i8,d,--i-----,1 'u',1,1,d,d,--i-----,1 'n',2,1,d,d,--i-----,1 'd',3,1,d,d,--i-----,1 'e',4,1,d,d,--i-----,1 'r',5,1,d,d,--i-----,1 '_',6,1,i8,d,--i-----,1 ' ',7,1,d,d,--------,1 'a',8,1,d,d,--------,1 'n',9,1,d,d,--------,1 'd',10,1,d,d,--------,1 ' ',11,1,d,d,--------,1 '_',12,1,i8,d,b-------,1 '_',13,1,i8,d,b-------,1 'd',14,1,d,d,b-------,1 'u',15,1,d,d,b-------,1 'n',16,1,d,d,b-------,1 'd',17,1,d,d,b-------,1 'e',18,1,d,d,b-------,1 'r',19,1,d,d,b-------,1 '_',20,1,i8,d,b-------,1 '_',21,1,i8,d,b-------,1 ' ',22,1,d,d,--------,1 'm',23,1,d,d,--------,1 'y',24,1,d,d,--------,1 '_',25,1,d,d,--------,1 'v',26,1,d,d,--------,1 'a',27,1,d,d,--------,1 'r',28,1,d,d,--------,1 '_',29,1,d,d,--------,1 'n',30,1,d,d,--------,1 'a',31,1,d,d,--------,1 'm',32,1,d,d,--------,1 'e',33,1,d,d,--------,1",
    ],
    [
        "'a',0,1,d,d,--------,1 ' ',1,1,d,d,--------,1 'c',3,1,d,i236,--------,1 'o',4,1,d,i236,--------,1 'd',5,1,d,i236,--------,1 'e',6,1,d,i236,--------,1 ' ',8,1,d,d,--------,1 'b',9,1,d,d,--------,1 ' ',10,1,d,d,--------,1 'c',13,1,d,i236,--------,1 'o',14,1,d,i236,--------,1 '`',15,1,d,i236,--------,1 'd',16,1,d,i236,--------,1 'e',17,1,d,i236,--------,1 ' ',20,1,d,d,--------,1 'c',21,1,d,d,--------,1",
        "'a',0,1,d,d,--------,1 ' ',1,1,d,d,--------,1 '`',2,1,d,i236,--------,1 'c',3,1,d,i236,--------,1 'o',4,1,d,i236,--------,1 'd',5,1,d,i236,--------,1 'e',6,1,d,i236,--------,1 '`',7,1,d,i236,--------,1 ' ',8,1,d,d,--------,1 'b',9,1,d,d,--------,1 ' ',10,1,d,d,--------,1 '`',11,1,d,i236,--------,1 '`',12,1,d,i236,--------,1 'c',13,1,d,i236,--------,1 'o',14,1,d,i236,--------,1 '`',15,1,d,i236,--------,1 'd',16,1,d,i236,--------,1 'e',17,1,d,i236,--------,1 '`',18,1,d,i236,--------,1 '`',19,1,d,i236,--------,1 ' ',20,1,d,d,--------,1 'c',21,1,d,d,--------,1",
        "'a',0,1,d,d,--------,1 ' ',1,1,d,d,--------,1 '`',2,1,i8,d,--------,1 'c',3,1,d,i236,--------,1 'o',4,1,d,i236,--------,1 'd',5,1,d,i236,--------,1 'e',6,1,d,i236,--------,1 '`',7,1,i8,d,--------,1 ' ',8,1,d,d,--------,1 'b',9,1,d,d,--------,1 ' ',10,1,d,d,--------,1 '`',11,1,i8,d,--------,1 '`',12,1,i8,d,--------,1 'c',13,1,d,i236,--------,1 'o',14,1,d,i236,--------,1 '`',15,1,d,i236,--------,1 'd',16,1,d,i236,--------,1 'e',17,1,d,i236,--------,1 '`',18,1,i8,d,--------,1 '`',19,1,i8,d,--------,1 ' ',20,1,d,d,--------,1 'c',21,1,d,d,--------,1",
    ],
    [
        "'p',3,1,d,i236,--------,1 'a',4,1,d,i236,--------,1 'd',5,1,d,i236,--------,1 'd',6,1,d,i236,--------,1 'e',7,1,d,i236,--------,1 'd',8,1,d,i236,--------,1 ' ',12,1,d,d,--------,1 'x',13,1,d,d,--------,1 ' ',14,1,d,d,--------,1 's',17,1,d,i236,--------,1 'p',18,1,d,i236,--------,1 ' ',21,1,d,d,--------,1 'y',22,1,d,d,--------,1",
        "'`',0,1,d,i236,--------,1 '`',1,1,d,i236,--------,1 ' ',2,1,d,i236,--------,1 'p',3,1,d,i236,--------,1 'a',4,1,d,i236,--------,1 'd',5,1,d,i236,--------,1 'd',6,1,d,i236,--------,1 'e',7,1,d,i236,--------,1 'd',8,1,d,i236,--------,1 ' ',9,1,d,i236,--------,1 '`',10,1,d,i236,--------,1 '`',11,1,d,i236,--------,1 ' ',12,1,d,d,--------,1 'x',13,1,d,d,--------,1 ' ',14,1,d,d,--------,1 '`',15,1,d,i236,--------,1 ' ',16,1,d,i236,--------,1 's',17,1,d,i236,--------,1 'p',18,1,d,i236,--------,1 ' ',19,1,d,i236,--------,1 '`',20,1,d,i236,--------,1 ' ',21,1,d,d,--------,1 'y',22,1,d,d,--------,1",
        "'`',0,1,i8,d,--------,1 '`',1,1,i8,d,--------,1 ' ',2,1,i8,d,--------,1 'p',3,1,d,i236,--------,1 'a',4,1,d,i236,--------,1 'd',5,1,d,i236,--------,1 'd',6,1,d,i236,--------,1 'e',7,1,d,i236,--------,1 'd',8,1,d,i236,--------,1 ' ',9,1,i8,d,--------,1 '`',10,1,i8,d,--------,1 '`',11,1,i8,d,--------,1 ' ',12,1,d,d,--------,1 'x',13,1,d,d,--------,1 ' ',14,1,d,d,--------,1 '`',15,1,i8,d,--------,1 ' ',16,1,i8,d,--------,1 's',17,1,d,i236,--------,1 'p',18,1,d,i236,--------,1 ' ',19,1,i8,d,--------,1 '`',20,1,i8,d,--------,1 ' ',21,1,d,d,--------,1 'y',22,1,d,d,--------,1",
    ],
    [
        "'l',1,1,d,d,--------,1 'i',2,1,d,d,--------,1 'n',3,1,d,d,--------,1 'k',4,1,d,d,--------,1 ' ',20,1,d,d,--------,1 'a',21,1,d,d,--------,1 'n',22,1,d,d,--------,1 'd',23,1,d,d,--------,1 ' ',24,1,d,d,--------,1 't',26,1,d,d,--------,1 'w',27,1,d,d,--------,1 'o',28,1,d,d,--------,1",
        "'[',0,1,d,d,--------,1 'l',1,1,d,d,--------,1 'i',2,1,d,d,--------,1 'n',3,1,d,d,--------,1 'k',4,1,d,d,--------,1 ']',5,1,d,d,--------,1 '(',6,1,d,d,--------,1 'h',7,1,d,d,--------,1 't',8,1,d,d,--------,1 't',9,1,d,d,--------,1 'p',10,1,d,d,--------,1 ':',11,1,d,d,--------,1 '/',12,1,d,d,--------,1 '/',13,1,d,d,--------,1 'x',14,1,d,d,--------,1 '.',15,1,d,d,--------,1 'c',16,1,d,d,--------,1 'o',17,1,d,d,--------,1 'm',18,1,d,d,--------,1 ')',19,1,d,d,--------,1 ' ',20,1,d,d,--------,1 'a',21,1,d,d,--------,1 'n',22,1,d,d,--------,1 'd',23,1,d,d,--------,1 ' ',24,1,d,d,--------,1 '[',25,1,d,d,--------,1 't',26,1,d,d,--------,1 'w',27,1,d,d,--------,1 'o',28,1,d,d,--------,1 ']',29,1,d,d,--------,1 '(',30,1,d,d,--------,1 'b',31,1,d,d,--------,1 ' ',32,1,d,d,--------,1 '\"',33,1,d,d,--------,1 't',34,1,d,d,--------,1 '\"',35,1,d,d,--------,1 ')',36,1,d,d,--------,1",
        "'[',0,1,i8,d,--------,1 'l',1,1,d,d,--------,1 'i',2,1,d,d,--------,1 'n',3,1,d,d,--------,1 'k',4,1,d,d,--------,1 ']',5,1,i8,d,--------,1 '(',6,1,i8,d,--------,1 'h',7,1,d,d,--------,1 't',8,1,d,d,--------,1 't',9,1,d,d,--------,1 'p',10,1,d,d,--------,1 ':',11,1,d,d,--------,1 '/',12,1,d,d,--------,1 '/',13,1,d,d,--------,1 'x',14,1,d,d,--------,1 '.',15,1,d,d,--------,1 'c',16,1,d,d,--------,1 'o',17,1,d,d,--------,1 'm',18,1,d,d,--------,1 ')',19,1,i8,d,--------,1 ' ',20,1,d,d,--------,1 'a',21,1,d,d,--------,1 'n',22,1,d,d,--------,1 'd',23,1,d,d,--------,1 ' ',24,1,d,d,--------,1 '[',25,1,i8,d,--------,1 't',26,1,d,d,--------,1 'w',27,1,d,d,--------,1 'o',28,1,d,d,--------,1 ']',29,1,i8,d,--------,1 '(',30,1,i8,d,--------,1 'b',31,1,d,d,--------,1 ' ',32,1,d,d,--------,1 '\"',33,1,d,d,--------,1 't',34,1,d,d,--------,1 '\"',35,1,d,d,--------,1 ')',36,1,i8,d,--------,1",
    ],
    [
        "'a',2,1,i74,d,--------,1 'l',3,1,i74,d,--------,1 't',4,1,i74,d,--------,1 ' ',35,1,d,d,--------,1 't',36,1,d,d,--------,1 'e',37,1,d,d,--------,1 'x',38,1,d,d,--------,1 't',39,1,d,d,--------,1",
        "'!',0,1,d,d,--------,1 '[',1,1,d,d,--------,1 'a',2,1,d,d,--------,1 'l',3,1,d,d,--------,1 't',4,1,d,d,--------,1 ']',5,1,d,d,--------,1 '(',6,1,d,d,--------,1 'i',7,1,d,d,--------,1 'm',8,1,d,d,--------,1 'g',9,1,d,d,--------,1 '.',10,1,d,d,--------,1 'p',11,1,d,d,--------,1 'n',12,1,d,d,--------,1 'g',13,1,d,d,--------,1 ')',14,1,d,d,--------,1 '{',15,1,d,d,--------,1 'w',16,1,d,d,--------,1 'i',17,1,d,d,--------,1 'd',18,1,d,d,--------,1 't',19,1,d,d,--------,1 'h',20,1,d,d,--------,1 '=',21,1,d,d,--------,1 '4',22,1,d,d,--------,1 'c',23,1,d,d,--------,1 ' ',24,1,d,d,--------,1 'h',25,1,d,d,--------,1 'e',26,1,d,d,--------,1 'i',27,1,d,d,--------,1 'g',28,1,d,d,--------,1 'h',29,1,d,d,--------,1 't',30,1,d,d,--------,1 '=',31,1,d,d,--------,1 '2',32,1,d,d,--------,1 'c',33,1,d,d,--------,1 '}',34,1,d,d,--------,1 ' ',35,1,d,d,--------,1 't',36,1,d,d,--------,1 'e',37,1,d,d,--------,1 'x',38,1,d,d,--------,1 't',39,1,d,d,--------,1",
        "'!',0,1,i8,d,--------,1 '[',1,1,i8,d,--------,1 'a',2,1,d,d,--------,1 'l',3,1,d,d,--------,1 't',4,1,d,d,--------,1 ']',5,1,i8,d,--------,1 '(',6,1,i8,d,--------,1 'i',7,1,d,d,--------,1 'm',8,1,d,d,--------,1 'g',9,1,d,d,--------,1 '.',10,1,d,d,--------,1 'p',11,1,d,d,--------,1 'n',12,1,d,d,--------,1 'g',13,1,d,d,--------,1 ')',14,1,i8,d,--------,1 '{',15,1,d,d,--------,1 'w',16,1,d,d,--------,1 'i',17,1,d,d,--------,1 'd',18,1,d,d,--------,1 't',19,1,d,d,--------,1 'h',20,1,d,d,--------,1 '=',21,1,d,d,--------,1 '4',22,1,d,d,--------,1 'c',23,1,d,d,--------,1 ' ',24,1,d,d,--------,1 'h',25,1,d,d,--------,1 'e',26,1,d,d,--------,1 'i',27,1,d,d,--------,1 'g',28,1,d,d,--------,1 'h',29,1,d,d,--------,1 't',30,1,d,d,--------,1 '=',31,1,d,d,--------,1 '2',32,1,d,d,--------,1 'c',33,1,d,d,--------,1 '}',34,1,d,d,--------,1 ' ',35,1,d,d,--------,1 't',36,1,d,d,--------,1 'e',37,1,d,d,--------,1 'x',38,1,d,d,--------,1 't',39,1,d,d,--------,1",
    ],
    [
        "'[',0,1,d,d,--------,1 'r',1,1,d,d,--------,1 'e',2,1,d,d,--------,1 'f',3,1,d,d,--------,1 ' ',4,1,d,d,--------,1 't',5,1,d,d,--------,1 'e',6,1,d,d,--------,1 'x',7,1,d,d,--------,1 't',8,1,d,d,--------,1 ']',9,1,d,d,--------,1 '[',10,1,d,d,--------,1 'r',11,1,d,d,--------,1 'e',12,1,d,d,--------,1 'f',13,1,d,d,--------,1 ']',14,1,d,d,--------,1 ' ',15,1,d,d,--------,1 'a',16,1,d,d,--------,1 'n',17,1,d,d,--------,1 'd',18,1,d,d,--------,1 ' ',19,1,d,d,--------,1 '[',20,1,d,d,--------,1 'r',21,1,d,d,--------,1 'e',22,1,d,d,--------,1 'f',23,1,d,d,--------,1 ']',24,1,d,d,--------,1 '[',25,1,d,d,--------,1 ']',26,1,d,d,--------,1 ' ',27,1,d,d,--------,1 'a',28,1,d,d,--------,1 'n',29,1,d,d,--------,1 'd',30,1,d,d,--------,1 ' ',31,1,d,d,--------,1 '[',32,1,d,d,--------,1 'r',33,1,d,d,--------,1 'e',34,1,d,d,--------,1 'f',35,1,d,d,--------,1 ']',36,1,d,d,--------,1 ' ',37,1,d,d,--------,1 'a',38,1,d,d,--------,1 'n',39,1,d,d,--------,1 'd',40,1,d,d,--------,1 ' ',41,1,d,d,--------,1 '[',42,1,d,d,--------,1 'u',43,1,d,d,--------,1 'n',44,1,d,d,--------,1 'd',45,1,d,d,--------,1 'e',46,1,d,d,--------,1 'f',47,1,d,d,--------,1 ']',48,1,d,d,--------,1",
        "'[',0,1,d,d,--------,1 'r',1,1,d,d,--------,1 'e',2,1,d,d,--------,1 'f',3,1,d,d,--------,1 ' ',4,1,d,d,--------,1 't',5,1,d,d,--------,1 'e',6,1,d,d,--------,1 'x',7,1,d,d,--------,1 't',8,1,d,d,--------,1 ']',9,1,d,d,--------,1 '[',10,1,d,d,--------,1 'r',11,1,d,d,--------,1 'e',12,1,d,d,--------,1 'f',13,1,d,d,--------,1 ']',14,1,d,d,--------,1 ' ',15,1,d,d,--------,1 'a',16,1,d,d,--------,1 'n',17,1,d,d,--------,1 'd',18,1,d,d,--------,1 ' ',19,1,d,d,--------,1 '[',20,1,d,d,--------,1 'r',21,1,d,d,--------,1 'e',22,1,d,d,--------,1 'f',23,1,d,d,--------,1 ']',24,1,d,d,--------,1 '[',25,1,d,d,--------,1 ']',26,1,d,d,--------,1 ' ',27,1,d,d,--------,1 'a',28,1,d,d,--------,1 'n',29,1,d,d,--------,1 'd',30,1,d,d,--------,1 ' ',31,1,d,d,--------,1 '[',32,1,d,d,--------,1 'r',33,1,d,d,--------,1 'e',34,1,d,d,--------,1 'f',35,1,d,d,--------,1 ']',36,1,d,d,--------,1 ' ',37,1,d,d,--------,1 'a',38,1,d,d,--------,1 'n',39,1,d,d,--------,1 'd',40,1,d,d,--------,1 ' ',41,1,d,d,--------,1 '[',42,1,d,d,--------,1 'u',43,1,d,d,--------,1 'n',44,1,d,d,--------,1 'd',45,1,d,d,--------,1 'e',46,1,d,d,--------,1 'f',47,1,d,d,--------,1 ']',48,1,d,d,--------,1",
        "'[',0,1,d,d,--------,1 'r',1,1,d,d,--------,1 'e',2,1,d,d,--------,1 'f',3,1,d,d,--------,1 ' ',4,1,d,d,--------,1 't',5,1,d,d,--------,1 'e',6,1,d,d,--------,1 'x',7,1,d,d,--------,1 't',8,1,d,d,--------,1 ']',9,1,d,d,--------,1 '[',10,1,d,d,--------,1 'r',11,1,d,d,--------,1 'e',12,1,d,d,--------,1 'f',13,1,d,d,--------,1 ']',14,1,d,d,--------,1 ' ',15,1,d,d,--------,1 'a',16,1,d,d,--------,1 'n',17,1,d,d,--------,1 'd',18,1,d,d,--------,1 ' ',19,1,d,d,--------,1 '[',20,1,d,d,--------,1 'r',21,1,d,d,--------,1 'e',22,1,d,d,--------,1 'f',23,1,d,d,--------,1 ']',24,1,d,d,--------,1 '[',25,1,d,d,--------,1 ']',26,1,d,d,--------,1 ' ',27,1,d,d,--------,1 'a',28,1,d,d,--------,1 'n',29,1,d,d,--------,1 'd',30,1,d,d,--------,1 ' ',31,1,d,d,--------,1 '[',32,1,d,d,--------,1 'r',33,1,d,d,--------,1 'e',34,1,d,d,--------,1 'f',35,1,d,d,--------,1 ']',36,1,d,d,--------,1 ' ',37,1,d,d,--------,1 'a',38,1,d,d,--------,1 'n',39,1,d,d,--------,1 'd',40,1,d,d,--------,1 ' ',41,1,d,d,--------,1 '[',42,1,d,d,--------,1 'u',43,1,d,d,--------,1 'n',44,1,d,d,--------,1 'd',45,1,d,d,--------,1 'e',46,1,d,d,--------,1 'f',47,1,d,d,--------,1 ']',48,1,d,d,--------,1",
    ],
    [
        "'*',1,1,d,d,--------,1 'n',2,1,d,d,--------,1 'o',3,1,d,d,--------,1 't',4,1,d,d,--------,1 ' ',5,1,d,d,--------,1 'e',6,1,d,d,--------,1 'm',7,1,d,d,--------,1 '*',9,1,d,d,--------,1 ' ',10,1,d,d,--------,1 'a',11,1,d,d,--------,1 'n',12,1,d,d,--------,1 'd',13,1,d,d,--------,1 ' ',14,1,d,d,--------,1 '\\\\',16,1,d,d,--------,1 'e',18,1,d,d,--i-----,1 'm',19,1,d,d,--i-----,1 '\\\\',21,1,d,d,--i-----,1 ' ',23,1,d,d,--------,1 '[',25,1,d,d,--------,1 'x',26,1,d,d,--------,1 ']',28,1,d,d,--------,1",
        "'\\\\',0,1,d,d,--------,1 '*',1,1,d,d,--------,1 'n',2,1,d,d,--------,1 'o',3,1,d,d,--------,1 't',4,1,d,d,--------,1 ' ',5,1,d,d,--------,1 'e',6,1,d,d,--------,1 'm',7,1,d,d,--------,1 '\\\\',8,1,d,d,--------,1 '*',9,1,d,d,--------,1 ' ',10,1,d,d,--------,1 'a',11,1,d,d,--------,1 'n',12,1,d,d,--------,1 'd',13,1,d,d,--------,1 ' ',14,1,d,d,--------,1 '\\\\',15,1,d,d,--------,1 '\\\\',16,1,d,d,--------,1 '*',17,1,d,d,--i-----,1 'e',18,1,d,d,--i-----,1 'm',19,1,d,d,--i-----,1 '\\\\',20,1,d,d,--i-----,1 '\\\\',21,1,d,d,--i-----,1 '*',22,1,d,d,--i-----,1 ' ',23,1,d,d,--------,1 '\\\\',24,1,d,d,--------,1 '[',25,1,d,d,--------,1 'x',26,1,d,d,--------,1 '\\\\',27,1,d,d,--------,1 ']',28,1,d,d,--------,1",
        "'\\\\',0,1,d,d,--------,1 '*',1,1,d,d,--------,1 'n',2,1,d,d,--------,1 'o',3,1,d,d,--------,1 't',4,1,d,d,--------,1 ' ',5,1,d,d,--------,1 'e',6,1,d,d,--------,1 'm',7,1,d,d,--------,1 '\\\\',8,1,d,d,--------,1 '*',9,1,d,d,--------,1 ' ',10,1,d,d,--------,1 'a',11,1,d,d,--------,1 'n',12,1,d,d,--------,1 'd',13,1,d,d,--------,1 ' ',14,1,d,d,--------,1 '\\\\',15,1,d,d,--------,1 '\\\\',16,1,d,d,--------,1 '*',17,1,i8,d,--i-----,1 'e',18,1,d,d,--i-----,1 'm',19,1,d,d,--i-----,1 '\\\\',20,1,d,d,--i-----,1 '\\\\',21,1,d,d,--i-----,1 '*',22,1,i8,d,--i-----,1 ' ',23,1,d,d,--------,1 '\\\\',24,1,d,d,--------,1 '[',25,1,d,d,--------,1 'x',26,1,d,d,--------,1 '\\\\',27,1,d,d,--------,1 ']',28,1,d,d,--------,1",
    ],
    [
        "'&',0,5,d,d,--------,1 ' ',5,1,d,d,--------,1 '<',6,4,d,d,--------,1 '>',10,4,d,d,--------,1 ' ',14,1,d,d,--------,1 '#',15,5,d,d,--------,1 ' ',20,1,d,d,--------,1 '#',21,6,d,d,--------,1 ' ',27,1,d,d,--------,1 '&',28,1,d,d,--------,1 ' ',29,1,d,d,--------,1 '©',30,6,d,d,--------,1 ' ',36,1,d,d,--------,1 '&',37,1,d,d,--------,1 'b',38,1,d,d,--------,1 'o',39,1,d,d,--------,1 'g',40,1,d,d,--------,1 'u',41,1,d,d,--------,1 's',42,1,d,d,--------,1 ';',43,1,d,d,--------,1",
        "'&',0,1,d,d,--------,1 'a',1,1,d,d,--------,1 'm',2,1,d,d,--------,1 'p',3,1,d,d,--------,1 ';',4,1,d,d,--------,1 ' ',5,1,d,d,--------,1 '&',6,1,d,d,--------,1 'l',7,1,d,d,--------,1 't',8,1,d,d,--------,1 ';',9,1,d,d,--------,1 '&',10,1,d,d,--------,1 'g',11,1,d,d,--------,1 't',12,1,d,d,--------,1 ';',13,1,d,d,--------,1 ' ',14,1,d,d,--------,1 '&',15,1,d,d,--------,1 '#',16,1,d,d,--------,1 '3',17,1,d,d,--------,1 '5',18,1,d,d,--------,1 ';',19,1,d,d,--------,1 ' ',20,1,d,d,--------,1 '&',21,1,d,d,--------,1 '#',22,1,d,d,--------,1 'x',23,1,d,d,--------,1 '2',24,1,d,d,--------,1 '3',25,1,d,d,--------,1 ';',26,1,d,d,--------,1 ' ',27,1,d,d,--------,1 '&',28,1,d,d,--------,1 ' ',29,1,d,d,--------,1 '&',30,1,d,d,--------,1 'c',31,1,d,d,--------,1 'o',32,1,d,d,--------,1 'p',33,1,d,d,--------,1 'y',34,1,d,d,--------,1 ';',35,1,d,d,--------,1 ' ',36,1,d,d,--------,1 '&',37,1,d,d,--------,1 'b',38,1,d,d,--------,1 'o',39,1,d,d,--------,1 'g',40,1,d,d,--------,1 'u',41,1,d,d,--------,1 's',42,1,d,d,--------,1 ';',43,1,d,d,--------,1",
        "'&',0,1,d,d,--------,1 'a',1,1,d,d,--------,1 'm',2,1,d,d,--------,1 'p',3,1,d,d,--------,1 ';',4,1,d,d,--------,1 ' ',5,1,d,d,--------,1 '&',6,1,d,d,--------,1 'l',7,1,d,d,--------,1 't',8,1,d,d,--------,1 ';',9,1,d,d,--------,1 '&',10,1,d,d,--------,1 'g',11,1,d,d,--------,1 't',12,1,d,d,--------,1 ';',13,1,d,d,--------,1 ' ',14,1,d,d,--------,1 '&',15,1,d,d,--------,1 '#',16,1,d,d,--------,1 '3',17,1,d,d,--------,1 '5',18,1,d,d,--------,1 ';',19,1,d,d,--------,1 ' ',20,1,d,d,--------,1 '&',21,1,d,d,--------,1 '#',22,1,d,d,--------,1 'x',23,1,d,d,--------,1 '2',24,1,d,d,--------,1 '3',25,1,d,d,--------,1 ';',26,1,d,d,--------,1 ' ',27,1,d,d,--------,1 '&',28,1,d,d,--------,1 ' ',29,1,d,d,--------,1 '&',30,1,d,d,--------,1 'c',31,1,d,d,--------,1 'o',32,1,d,d,--------,1 'p',33,1,d,d,--------,1 'y',34,1,d,d,--------,1 ';',35,1,d,d,--------,1 ' ',36,1,d,d,--------,1 '&',37,1,d,d,--------,1 'b',38,1,d,d,--------,1 'o',39,1,d,d,--------,1 'g',40,1,d,d,--------,1 'u',41,1,d,d,--------,1 's',42,1,d,d,--------,1 ';',43,1,d,d,--------,1",
    ],
    [
        "'s',0,1,d,d,--------,1 'e',1,1,d,d,--------,1 'e',2,1,d,d,--------,1 ' ',3,1,d,d,--------,1 'h',4,1,i74,d,--------,1 't',5,1,i74,d,--------,1 't',6,1,i74,d,--------,1 'p',7,1,i74,d,--------,1 's',8,1,i74,d,--------,1 ':',9,1,i74,d,--------,1 '/',10,1,i74,d,--------,1 '/',11,1,i74,d,--------,1 'e',12,1,i74,d,--------,1 'x',13,1,i74,d,--------,1 'a',14,1,i74,d,--------,1 'm',15,1,i74,d,--------,1 'p',16,1,i74,d,--------,1 'l',17,1,i74,d,--------,1 'e',18,1,i74,d,--------,1 '.',19,1,i74,d,--------,1 'c',20,1,i74,d,--------,1 'o',21,1,i74,d,--------,1 'm',22,1,i74,d,--------,1 '/',23,1,i74,d,--------,1 'a',24,1,i74,d,--------,1 '_',25,1,i74,d,--------,1 '(',26,1,i74,d,--------,1 'b',27,1,i74,d,--------,1 ')',28,1,i74,d,--------,1 ')',29,1,d,d,--------,1 '.',30,1,d,d,--------,1 ' ',31,1,d,d,--------,1 'a',32,1,d,d,--------,1 'n',33,1,d,d,--------,1 'd',34,1,d,d,--------,1 ' ',35,1,d,d,--------,1 'h',36,1,i74,d,--------,1 't',37,1,i74,d,--------,1 't',38,1,i74,d,--------,1 'p',39,1,i74,d,--------,1 ':',40,1,i74,d,--------,1 '/',41,1,i74,d,--------,1 '/',42,1,i74,d,--------,1 'x',43,1,i74,d,--------,1 '.',44,1,i74,d,--------,1 'y',45,1,i74,d,--------,1 '?',46,1,d,d,--------,1",
        "'s',0,1,d,d,--------,1 'e',1,1,d,d,--------,1 'e',2,1,d,d,--------,1 ' ',3,1,d,d,--------,1 'h',4,1,d,d,--------,1 't',5,1,d,d,--------,1 't',6,1,d,d,--------,1 'p',7,1,d,d,--------,1 's',8,1,d,d,--------,1 ':',9,1,d,d,--------,1 '/',10,1,d,d,--------,1 '/',11,1,d,d,--------,1 'e',12,1,d,d,--------,1 'x',13,1,d,d,--------,1 'a',14,1,d,d,--------,1 'm',15,1,d,d,--------,1 'p',16,1,d,d,--------,1 'l',17,1,d,d,--------,1 'e',18,1,d,d,--------,1 '.',19,1,d,d,--------,1 'c',20,1,d,d,--------,1 'o',21,1,d,d,--------,1 'm',22,1,d,d,--------,1 '/',23,1,d,d,--------,1 'a',24,1,d,d,--------,1 '_',25,1,d,d,--------,1 '(',26,1,d,d,--------,1 'b',27,1,d,d,--------,1 ')',28,1,d,d,--------,1 ')',29,1,d,d,--------,1 '.',30,1,d,d,--------,1 ' ',31,1,d,d,--------,1 'a',32,1,d,d,--------,1 'n',33,1,d,d,--------,1 'd',34,1,d,d,--------,1 ' ',35,1,d,d,--------,1 'h',36,1,d,d,--------,1 't',37,1,d,d,--------,1 't',38,1,d,d,--------,1 'p',39,1,d,d,--------,1 ':',40,1,d,d,--------,1 '/',41,1,d,d,--------,1 '/',42,1,d,d,--------,1 'x',43,1,d,d,--------,1 '.',44,1,d,d,--------,1 'y',45,1,d,d,--------,1 '?',46,1,d,d,--------,1",
        "'s',0,1,d,d,--------,1 'e',1,1,d,d,--------,1 'e',2,1,d,d,--------,1 ' ',3,1,d,d,--------,1 'h',4,1,d,d,--------,1 't',5,1,d,d,--------,1 't',6,1,d,d,--------,1 'p',7,1,d,d,--------,1 's',8,1,d,d,--------,1 ':',9,1,d,d,--------,1 '/',10,1,d,d,--------,1 '/',11,1,d,d,--------,1 'e',12,1,d,d,--------,1 'x',13,1,d,d,--------,1 'a',14,1,d,d,--------,1 'm',15,1,d,d,--------,1 'p',16,1,d,d,--------,1 'l',17,1,d,d,--------,1 'e',18,1,d,d,--------,1 '.',19,1,d,d,--------,1 'c',20,1,d,d,--------,1 'o',21,1,d,d,--------,1 'm',22,1,d,d,--------,1 '/',23,1,d,d,--------,1 'a',24,1,d,d,--------,1 '_',25,1,d,d,--------,1 '(',26,1,d,d,--------,1 'b',27,1,d,d,--------,1 ')',28,1,d,d,--------,1 ')',29,1,d,d,--------,1 '.',30,1,d,d,--------,1 ' ',31,1,d,d,--------,1 'a',32,1,d,d,--------,1 'n',33,1,d,d,--------,1 'd',34,1,d,d,--------,1 ' ',35,1,d,d,--------,1 'h',36,1,d,d,--------,1 't',37,1,d,d,--------,1 't',38,1,d,d,--------,1 'p',39,1,d,d,--------,1 ':',40,1,d,d,--------,1 '/',41,1,d,d,--------,1 '/',42,1,d,d,--------,1 'x',43,1,d,d,--------,1 '.',44,1,d,d,--------,1 'y',45,1,d,d,--------,1 '?',46,1,d,d,--------,1",
    ],
    [
        "'b',2,1,d,d,b-------,1 'o',3,1,d,d,b-------,1 'l',4,1,d,d,b-------,1 'd',5,1,d,d,b-------,1 ' ',6,1,d,d,b-------,1 'n',8,1,d,d,b-i-----,1 'e',9,1,d,d,b-i-----,1 's',10,1,d,d,b-i-----,1 't',11,1,d,d,b-i-----,1 'e',12,1,d,d,b-i-----,1 'd',13,1,d,d,b-i-----,1 ' ',14,1,d,d,b-i-----,1 'e',15,1,d,d,b-i-----,1 'm',16,1,d,d,b-i-----,1 ' ',18,1,d,d,b-------,1 'b',19,1,d,d,b-------,1 'o',20,1,d,d,b-------,1 'l',21,1,d,d,b-------,1 'd',22,1,d,d,b-------,1 ' ',25,1,d,d,--------,1 'a',26,1,d,d,--------,1 'n',27,1,d,d,--------,1 'd',28,1,d,d,--------,1 ' ',29,1,d,d,--------,1 'e',31,1,d,d,--i-----,1 'm',32,1,d,d,--i-----,1 ' ',33,1,d,d,--i-----,1 's',36,1,d,d,b-i-----,1 't',37,1,d,d,b-i-----,1 'r',38,1,d,d,b-i-----,1 'o',39,1,d,d,b-i-----,1 'n',40,1,d,d,b-i-----,1 'g',41,1,d,d,b-i-----,1 ' ',44,1,d,d,--i-----,1 'e',45,1,d,d,--i-----,1 'm',46,1,d,d,--i-----,1",
        "'*',0,1,d,d,b-------,1 '*',1,1,d,d,b-------,1 'b',2,1,d,d,b-------,1 'o',3,1,d,d,b-------,1 'l',4,1,d,d,b-------,1 'd',5,1,d,d,b-------,1 ' ',6,1,d,d,b-------,1 '*',7,1,d,d,b-i-----,1 'n',8,1,d,d,b-i-----,1 'e',9,1,d,d,b-i-----,1 's',10,1,d,d,b-i-----,1 't',11,1,d,d,b-i-----,1 'e',12,1,d,d,b-i-----,1 'd',13,1,d,d,b-i-----,1 ' ',14,1,d,d,b-i-----,1 'e',15,1,d,d,b-i-----,1 'm',16,1,d,d,b-i-----,1 '*',17,1,d,d,b-i-----,1 ' ',18,1,d,d,b-------,1 'b',19,1,d,d,b-------,1 'o',20,1,d,d,b-------,1 'l',21,1,d,d,b-------,1 'd',22,1,d,d,b-------,1 '*',23,1,d,d,b-------,1 '*',24,1,d,d,b-------,1 ' ',25,1,d,d,--------,1 'a',26,1,d,d,--------,1 'n',27,1,d,d,--------,1 'd',28,1,d,d,--------,1 ' ',29,1,d,d,--------,1 '*',30,1,d,d,--i-----,1 'e',31,1,d,d,--i-----,1 'm',32,1,d,d,--i-----,1 ' ',33,1,d,d,--i-----,1 '*',34,1,d,d,b-i-----,1 '*',35,1,d,d,b-i-----,1 's',36,1,d,d,b-i-----,1 't',37,1,d,d,b-i-----,1 'r',38,1,d,d,b-i-----,1 'o',39,1,d,d,b-i-----,1 'n',40,1,d,d,b-i-----,1 'g',41,1,d,d,b-i-----,1 '*',42,1,d,d,b-i-----,1 '*',43,1,d,d,b-i-----,1 ' ',44,1,d,d,--i-----,1 'e',45,1,d,d,--i-----,1 'm',46,1,d,d,--i-----,1 '*',47,1,d,d,--i-----,1",
        "'*',0,1,i8,d,b-------,1 '*',1,1,i8,d,b-------,1 'b',2,1,d,d,b-------,1 'o',3,1,d,d,b-------,1 'l',4,1,d,d,b-------,1 'd',5,1,d,d,b-------,1 ' ',6,1,d,d,b-------,1 '*',7,1,i8,d,b-i-----,1 'n',8,1,d,d,b-i-----,1 'e',9,1,d,d,b-i-----,1 's',10,1,d,d,b-i-----,1 't',11,1,d,d,b-i-----,1 'e',12,1,d,d,b-i-----,1 'd',13,1,d,d,b-i-----,1 ' ',14,1,d,d,b-i-----,1 'e',15,1,d,d,b-i-----,1 'm',16,1,d,d,b-i-----,1 '*',17,1,i8,d,b-i-----,1 ' ',18,1,d,d,b-------,1 'b',19,1,d,d,b-------,1 'o',20,1,d,d,b-------,1 'l',21,1,d,d,b-------,1 'd',22,1,d,d,b-------,1 '*',23,1,i8,d,b-------,1 '*',24,1,i8,d,b-------,1 ' ',25,1,d,d,--------,1 'a',26,1,d,d,--------,1 'n',27,1,d,d,--------,1 'd',28,1,d,d,--------,1 ' ',29,1,d,d,--------,1 '*',30,1,i8,d,--i-----,1 'e',31,1,d,d,--i-----,1 'm',32,1,d,d,--i-----,1 ' ',33,1,d,d,--i-----,1 '*',34,1,i8,d,b-i-----,1 '*',35,1,i8,d,b-i-----,1 's',36,1,d,d,b-i-----,1 't',37,1,d,d,b-i-----,1 'r',38,1,d,d,b-i-----,1 'o',39,1,d,d,b-i-----,1 'n',40,1,d,d,b-i-----,1 'g',41,1,d,d,b-i-----,1 '*',42,1,i8,d,b-i-----,1 '*',43,1,i8,d,b-i-----,1 ' ',44,1,d,d,--i-----,1 'e',45,1,d,d,--i-----,1 'm',46,1,d,d,--i-----,1 '*',47,1,i8,d,--i-----,1",
    ],
    [
        "'e',1,1,d,d,--i-----,1 'm',2,1,d,d,--i-----,1 ' ',3,1,d,d,--i-----,1 'w',4,1,d,d,--i-----,1 'i',5,1,d,d,--i-----,1 't',6,1,d,d,--i-----,1 'h',7,1,d,d,--i-----,1 ' ',8,1,d,d,--i-----,1 'c',10,1,d,i236,--i-----,1 'o',11,1,d,i236,--i-----,1 'd',12,1,d,i236,--i-----,1 'e',13,1,d,i236,--i-----,1 ' ',14,1,d,i236,--i-----,1 '*',15,1,d,i236,--i-----,1 's',16,1,d,i236,--i-----,1 't',17,1,d,i236,--i-----,1 'a',18,1,d,i236,--i-----,1 'r',19,1,d,i236,--i-----,1 ' ',21,1,d,d,--i-----,1 'i',22,1,d,d,--i-----,1 'n',23,1,d,d,--i-----,1 's',24,1,d,d,--i-----,1 'i',25,1,d,d,--i-----,1 'd',26,1,d,d,--i-----,1 'e',27,1,d,d,--i-----,1",
        "'*',0,1,d,d,--i-----,1 'e',1,1,d,d,--i-----,1 'm',2,1,d,d,--i-----,1 ' ',3,1,d,d,--i-----,1 'w',4,1,d,d,--i-----,1 'i',5,1,d,d,--i-----,1 't',6,1,d,d,--i-----,1 'h',7,1,d,d,--i-----,1 ' ',8,1,d,d,--i-----,1 '`',9,1,d,i236,--i-----,1 'c',10,1,d,i236,--i-----,1 'o',11,1,d,i236,--i-----,1 'd',12,1,d,i236,--i-----,1 'e',13,1,d,i236,--i-----,1 ' ',14,1,d,i236,--i-----,1 '*',15,1,d,i236,--i-----,1 's',16,1,d,i236,--i-----,1 't',17,1,d,i236,--i-----,1 'a',18,1,d,i236,--i-----,1 'r',19,1,d,i236,--i-----,1 '`',20,1,d,i236,--i-----,1 ' ',21,1,d,d,--i-----,1 'i',22,1,d,d,--i-----,1 'n',23,1,d,d,--i-----,1 's',24,1,d,d,--i-----,1 'i',25,1,d,d,--i-----,1 'd',26,1,d,d,--i-----,1 'e',27,1,d,d,--i-----,1 '*',28,1,d,d,--i-----,1",
        "'*',0,1,i8,d,--i-----,1 'e',1,1,d,d,--i-----,1 'm',2,1,d,d,--i-----,1 ' ',3,1,d,d,--i-----,1 'w',4,1,d,d,--i-----,1 'i',5,1,d,d,--i-----,1 't',6,1,d,d,--i-----,1 'h',7,1,d,d,--i-----,1 ' ',8,1,d,d,--i-----,1 '`',9,1,i8,d,--i-----,1 'c',10,1,d,i236,--i-----,1 'o',11,1,d,i236,--i-----,1 'd',12,1,d,i236,--i-----,1 'e',13,1,d,i236,--i-----,1 ' ',14,1,d,i236,--i-----,1 '*',15,1,d,i236,--i-----,1 's',16,1,d,i236,--i-----,1 't',17,1,d,i236,--i-----,1 'a',18,1,d,i236,--i-----,1 'r',19,1,d,i236,--i-----,1 '`',20,1,i8,d,--i-----,1 ' ',21,1,d,d,--i-----,1 'i',22,1,d,d,--i-----,1 'n',23,1,d,d,--i-----,1 's',24,1,d,d,--i-----,1 'i',25,1,d,d,--i-----,1 'd',26,1,d,d,--i-----,1 'e',27,1,d,d,--i-----,1 '*',28,1,i8,d,--i-----,1",
    ],
    [
        "'c',2,1,d,i236,--------,1 'o',3,1,d,i236,--------,1 'd',4,1,d,i236,--------,1 'e',5,1,d,i236,--------,1 ' ',7,1,d,d,--------,1 'l',8,1,d,d,--------,1 'i',9,1,d,d,--------,1 'n',10,1,d,d,--------,1 'k',11,1,d,d,--------,1 ' ',16,1,d,d,--------,1 'a',17,1,d,d,--------,1 'n',18,1,d,d,--------,1 'd',19,1,d,d,--------,1 ' ',20,1,d,d,--------,1 '[',22,1,d,i236,--------,1 'n',23,1,d,i236,--------,1 'o',24,1,d,i236,--------,1 't',25,1,d,i236,--------,1 ']',26,1,d,i236,--------,1 '(',27,1,d,i236,--------,1 'l',28,1,d,i236,--------,1 'i',29,1,d,i236,--------,1 'n',30,1,d,i236,--------,1 'k',31,1,d,i236,--------,1 ')',32,1,d,i236,--------,1",
        "'[',0,1,d,d,--------,1 '`',1,1,d,i236,--------,1 'c',2,1,d,i236,--------,1 'o',3,1,d,i236,--------,1 'd',4,1,d,i236,--------,1 'e',5,1,d,i236,--------,1 '`',6,1,d,i236,--------,1 ' ',7,1,d,d,--------,1 'l',8,1,d,d,--------,1 'i',9,1,d,d,--------,1 'n',10,1,d,d,--------,1 'k',11,1,d,d,--------,1 ']',12,1,d,d,--------,1 '(',13,1,d,d,--------,1 't',14,1,d,d,--------,1 ')',15,1,d,d,--------,1 ' ',16,1,d,d,--------,1 'a',17,1,d,d,--------,1 'n',18,1,d,d,--------,1 'd',19,1,d,d,--------,1 ' ',20,1,d,d,--------,1 '`',21,1,d,i236,--------,1 '[',22,1,d,i236,--------,1 'n',23,1,d,i236,--------,1 'o',24,1,d,i236,--------,1 't',25,1,d,i236,--------,1 ']',26,1,d,i236,--------,1 '(',27,1,d,i236,--------,1 'l',28,1,d,i236,--------,1 'i',29,1,d,i236,--------,1 'n',30,1,d,i236,--------,1 'k',31,1,d,i236,--------,1 ')',32,1,d,i236,--------,1 '`',33,1,d,i236,--------,1",
        "'[',0,1,i8,d,--------,1 '`',1,1,i8,d,--------,1 'c',2,1,d,i236,--------,1 'o',3,1,d,i236,--------,1 'd',4,1,d,i236,--------,1 'e',5,1,d,i236,--------,1 '`',6,1,i8,d,--------,1 ' ',7,1,d,d,--------,1 'l',8,1,d,d,--------,1 'i',9,1,d,d,--------,1 'n',10,1,d,d,--------,1 'k',11,1,d,d,--------,1 ']',12,1,i8,d,--------,1 '(',13,1,i8,d,--------,1 't',14,1,d,d,--------,1 ')',15,1,i8,d,--------,1 ' ',16,1,d,d,--------,1 'a',17,1,d,d,--------,1 'n',18,1,d,d,--------,1 'd',19,1,d,d,--------,1 ' ',20,1,d,d,--------,1 '`',21,1,i8,d,--------,1 '[',22,1,d,i236,--------,1 'n',23,1,d,i236,--------,1 'o',24,1,d,i236,--------,1 't',25,1,d,i236,--------,1 ']',26,1,d,i236,--------,1 '(',27,1,d,i236,--------,1 'l',28,1,d,i236,--------,1 'i',29,1,d,i236,--------,1 'n',30,1,d,i236,--------,1 'k',31,1,d,i236,--------,1 ')',32,1,d,i236,--------,1 '`',33,1,i8,d,--------,1",
    ],
    [
        "'e',2,1,d,d,--i-----,1 'm',3,1,d,d,--i-----,1 ' ',5,1,d,d,--------,1 'l',6,1,d,d,--------,1 'a',7,1,d,d,--------,1 'b',8,1,d,d,--------,1 'e',9,1,d,d,--------,1 'l',10,1,d,d,--------,1 ' ',15,1,d,d,--------,1 'a',16,1,d,d,--------,1 'n',17,1,d,d,--------,1 'd',18,1,d,d,--------,1 ' ',19,1,d,d,--------,1 's',23,1,d,d,b-------,1",
        "'[',0,1,d,d,--------,1 '*',1,1,d,d,--i-----,1 'e',2,1,d,d,--i-----,1 'm',3,1,d,d,--i-----,1 '*',4,1,d,d,--i-----,1 ' ',5,1,d,d,--------,1 'l',6,1,d,d,--------,1 'a',7,1,d,d,--------,1 'b',8,1,d,d,--------,1 'e',9,1,d,d,--------,1 'l',10,1,d,d,--------,1 ']',11,1,d,d,--------,1 '(',12,1,d,d,--------,1 't',13,1,d,d,--------,1 ')',14,1,d,d,--------,1 ' ',15,1,d,d,--------,1 'a',16,1,d,d,--------,1 'n',17,1,d,d,--------,1 'd',18,1,d,d,--------,1 ' ',19,1,d,d,--------,1 '[',20,1,d,d,--------,1 '*',21,1,d,d,b-------,1 '*',22,1,d,d,b-------,1 's',23,1,d,d,b-------,1 '*',24,1,d,d,b-------,1 '*',25,1,d,d,b-------,1 ']',26,1,d,d,--------,1 '(',27,1,d,d,--------,1 'u',28,1,d,d,--------,1 ')',29,1,d,d,--------,1",
        "'[',0,1,i8,d,--------,1 '*',1,1,i8,d,--i-----,1 'e',2,1,d,d,--i-----,1 'm',3,1,d,d,--i-----,1 '*',4,1,i8,d,--i-----,1 ' ',5,1,d,d,--------,1 'l',6,1,d,d,--------,1 'a',7,1,d,d,--------,1 'b',8,1,d,d,--------,1 'e',9,1,d,d,--------,1 'l',10,1,d,d,--------,1 ']',11,1,i8,d,--------,1 '(',12,1,i8,d,--------,1 't',13,1,d,d,--------,1 ')',14,1,i8,d,--------,1 ' ',15,1,d,d,--------,1 'a',16,1,d,d,--------,1 'n',17,1,d,d,--------,1 'd',18,1,d,d,--------,1 ' ',19,1,d,d,--------,1 '[',20,1,i8,d,--------,1 '*',21,1,i8,d,b-------,1 '*',22,1,i8,d,b-------,1 's',23,1,d,d,b-------,1 '*',24,1,i8,d,b-------,1 '*',25,1,i8,d,b-------,1 ']',26,1,i8,d,--------,1 '(',27,1,i8,d,--------,1 'u',28,1,d,d,--------,1 ')',29,1,i8,d,--------,1",
    ],
    [
        "'*',0,1,d,d,--------,1 '*',1,1,d,d,--------,1 'u',2,1,d,d,--------,1 'n',3,1,d,d,--------,1 'c',4,1,d,d,--------,1 'l',5,1,d,d,--------,1 'o',6,1,d,d,--------,1 's',7,1,d,d,--------,1 'e',8,1,d,d,--------,1 'd',9,1,d,d,--------,1 ' ',10,1,d,d,--------,1 'a',11,1,d,d,--------,1 'n',12,1,d,d,--------,1 'd',13,1,d,d,--------,1 ' ',14,1,d,d,--------,1 '*',15,1,d,d,--------,1 'u',16,1,d,d,--------,1 'n',17,1,d,d,--------,1 'c',18,1,d,d,--------,1 'l',19,1,d,d,--------,1 'o',20,1,d,d,--------,1 's',21,1,d,d,--------,1 'e',22,1,d,d,--------,1 'd',23,1,d,d,--------,1 '2',24,1,d,d,--------,1 ' ',25,1,d,d,--------,1 'a',26,1,d,d,--------,1 'n',27,1,d,d,--------,1 'd',28,1,d,d,--------,1 ' ',29,1,d,d,--------,1 '`',30,1,d,d,--------,1 'u',31,1,d,d,--------,1 'n',32,1,d,d,--------,1 'c',33,1,d,d,--------,1 'l',34,1,d,d,--------,1 'o',35,1,d,d,--------,1 's',36,1,d,d,--------,1 'e',37,1,d,d,--------,1 'd',38,1,d,d,--------,1",
        "'*',0,1,d,d,--------,1 '*',1,1,d,d,--------,1 'u',2,1,d,d,--------,1 'n',3,1,d,d,--------,1 'c',4,1,d,d,--------,1 'l',5,1,d,d,--------,1 'o',6,1,d,d,--------,1 's',7,1,d,d,--------,1 'e',8,1,d,d,--------,1 'd',9,1,d,d,--------,1 ' ',10,1,d,d,--------,1 'a',11,1,d,d,--------,1 'n',12,1,d,d,--------,1 'd',13,1,d,d,--------,1 ' ',14,1,d,d,--------,1 '*',15,1,d,d,--------,1 'u',16,1,d,d,--------,1 'n',17,1,d,d,--------,1 'c',18,1,d,d,--------,1 'l',19,1,d,d,--------,1 'o',20,1,d,d,--------,1 's',21,1,d,d,--------,1 'e',22,1,d,d,--------,1 'd',23,1,d,d,--------,1 '2',24,1,d,d,--------,1 ' ',25,1,d,d,--------,1 'a',26,1,d,d,--------,1 'n',27,1,d,d,--------,1 'd',28,1,d,d,--------,1 ' ',29,1,d,d,--------,1 '`',30,1,d,d,--------,1 'u',31,1,d,d,--------,1 'n',32,1,d,d,--------,1 'c',33,1,d,d,--------,1 'l',34,1,d,d,--------,1 'o',35,1,d,d,--------,1 's',36,1,d,d,--------,1 'e',37,1,d,d,--------,1 'd',38,1,d,d,--------,1",
        "'*',0,1,d,d,--------,1 '*',1,1,d,d,--------,1 'u',2,1,d,d,--------,1 'n',3,1,d,d,--------,1 'c',4,1,d,d,--------,1 'l',5,1,d,d,--------,1 'o',6,1,d,d,--------,1 's',7,1,d,d,--------,1 'e',8,1,d,d,--------,1 'd',9,1,d,d,--------,1 ' ',10,1,d,d,--------,1 'a',11,1,d,d,--------,1 'n',12,1,d,d,--------,1 'd',13,1,d,d,--------,1 ' ',14,1,d,d,--------,1 '*',15,1,d,d,--------,1 'u',16,1,d,d,--------,1 'n',17,1,d,d,--------,1 'c',18,1,d,d,--------,1 'l',19,1,d,d,--------,1 'o',20,1,d,d,--------,1 's',21,1,d,d,--------,1 'e',22,1,d,d,--------,1 'd',23,1,d,d,--------,1 '2',24,1,d,d,--------,1 ' ',25,1,d,d,--------,1 'a',26,1,d,d,--------,1 'n',27,1,d,d,--------,1 'd',28,1,d,d,--------,1 ' ',29,1,d,d,--------,1 '`',30,1,d,d,--------,1 'u',31,1,d,d,--------,1 'n',32,1,d,d,--------,1 'c',33,1,d,d,--------,1 'l',34,1,d,d,--------,1 'o',35,1,d,d,--------,1 's',36,1,d,d,--------,1 'e',37,1,d,d,--------,1 'd',38,1,d,d,--------,1",
    ],
    [
        "'2',0,1,d,d,--------,1 ' ',1,1,d,d,--------,1 '*',2,1,d,d,--------,1 ' ',3,1,d,d,--------,1 '3',4,1,d,d,--------,1 ' ',5,1,d,d,--------,1 '*',6,1,d,d,--------,1 ' ',7,1,d,d,--------,1 '4',8,1,d,d,--------,1 ' ',9,1,d,d,--------,1 'a',10,1,d,d,--------,1 'n',11,1,d,d,--------,1 'd',12,1,d,d,--------,1 ' ',13,1,d,d,--------,1 'a',14,1,d,d,--------,1 'b',16,1,d,d,--i-----,1 'c',18,1,d,d,--------,1",
        "'2',0,1,d,d,--------,1 ' ',1,1,d,d,--------,1 '*',2,1,d,d,--------,1 ' ',3,1,d,d,--------,1 '3',4,1,d,d,--------,1 ' ',5,1,d,d,--------,1 '*',6,1,d,d,--------,1 ' ',7,1,d,d,--------,1 '4',8,1,d,d,--------,1 ' ',9,1,d,d,--------,1 'a',10,1,d,d,--------,1 'n',11,1,d,d,--------,1 'd',12,1,d,d,--------,1 ' ',13,1,d,d,--------,1 'a',14,1,d,d,--------,1 '*',15,1,d,d,--i-----,1 'b',16,1,d,d,--i-----,1 '*',17,1,d,d,--i-----,1 'c',18,1,d,d,--------,1",
        "'2',0,1,d,d,--------,1 ' ',1,1,d,d,--------,1 '*',2,1,d,d,--------,1 ' ',3,1,d,d,--------,1 '3',4,1,d,d,--------,1 ' ',5,1,d,d,--------,1 '*',6,1,d,d,--------,1 ' ',7,1,d,d,--------,1 '4',8,1,d,d,--------,1 ' ',9,1,d,d,--------,1 'a',10,1,d,d,--------,1 'n',11,1,d,d,--------,1 'd',12,1,d,d,--------,1 ' ',13,1,d,d,--------,1 'a',14,1,d,d,--------,1 '*',15,1,i8,d,--i-----,1 'b',16,1,d,d,--i-----,1 '*',17,1,i8,d,--i-----,1 'c',18,1,d,d,--------,1",
    ],
    [
        "'[',0,1,d,d,--------,1 ']',1,1,d,d,--------,1 '(',2,1,d,d,--------,1 'e',3,1,d,d,--------,1 'm',4,1,d,d,--------,1 'p',5,1,d,d,--------,1 't',6,1,d,d,--------,1 'y',7,1,d,d,--------,1 ')',8,1,d,d,--------,1 ' ',9,1,d,d,--------,1 'a',10,1,d,d,--------,1 'n',11,1,d,d,--------,1 'd',12,1,d,d,--------,1 ' ',13,1,d,d,--------,1 '!',14,1,d,d,--------,1 '[',15,1,d,d,--------,1 ']',16,1,d,d,--------,1 '(',17,1,d,d,--------,1 'i',18,1,d,d,--------,1 'm',19,1,d,d,--------,1 'g',20,1,d,d,--------,1 ')',21,1,d,d,--------,1",
        "'[',0,1,d,d,--------,1 ']',1,1,d,d,--------,1 '(',2,1,d,d,--------,1 'e',3,1,d,d,--------,1 'm',4,1,d,d,--------,1 'p',5,1,d,d,--------,1 't',6,1,d,d,--------,1 'y',7,1,d,d,--------,1 ')',8,1,d,d,--------,1 ' ',9,1,d,d,--------,1 'a',10,1,d,d,--------,1 'n',11,1,d,d,--------,1 'd',12,1,d,d,--------,1 ' ',13,1,d,d,--------,1 '!',14,1,d,d,--------,1 '[',15,1,d,d,--------,1 ']',16,1,d,d,--------,1 '(',17,1,d,d,--------,1 'i',18,1,d,d,--------,1 'm',19,1,d,d,--------,1 'g',20,1,d,d,--------,1 ')',21,1,d,d,--------,1",
        "'[',0,1,i8,d,--------,1 ']',1,1,i8,d,--------,1 '(',2,1,i8,d,--------,1 'e',3,1,d,d,--------,1 'm',4,1,d,d,--------,1 'p',5,1,d,d,--------,1 't',6,1,d,d,--------,1 'y',7,1,d,d,--------,1 ')',8,1,i8,d,--------,1 ' ',9,1,d,d,--------,1 'a',10,1,d,d,--------,1 'n',11,1,d,d,--------,1 'd',12,1,d,d,--------,1 ' ',13,1,d,d,--------,1 '!',14,1,i8,d,--------,1 '[',15,1,i8,d,--------,1 ']',16,1,i8,d,--------,1 '(',17,1,i8,d,--------,1 'i',18,1,d,d,--------,1 'm',19,1,d,d,--------,1 'g',20,1,d,d,--------,1 ')',21,1,i8,d,--------,1",
    ],
    [
        "'a',2,1,i74,d,--------,1 'l',3,1,i74,d,--------,1 't',4,1,i74,d,--------,1 ' ',9,1,d,d,--------,1 'l',11,1,d,d,--------,1 ' ',16,1,d,d,--------,1 'a',19,1,i74,d,--------,1 'l',20,1,i74,d,--------,1 't',21,1,i74,d,--------,1 '2',22,1,i74,d,--------,1 '{',27,1,d,d,--------,1 'w',28,1,d,d,--------,1 'i',29,1,d,d,--------,1 'd',30,1,d,d,--------,1 't',31,1,d,d,--------,1 'h',32,1,d,d,--------,1 '=',33,1,d,d,--------,1 '1',34,1,d,d,--------,1 'c',35,1,d,d,--------,1 '}',36,1,d,d,--------,1",
        "'!',0,1,d,d,--------,1 '[',1,1,d,d,--------,1 'a',2,1,d,d,--------,1 'l',3,1,d,d,--------,1 't',4,1,d,d,--------,1 ']',5,1,d,d,--------,1 '(',6,1,d,d,--------,1 'a',7,1,d,d,--------,1 ')',8,1,d,d,--------,1 ' ',9,1,d,d,--------,1 '[',10,1,d,d,--------,1 'l',11,1,d,d,--------,1 ']',12,1,d,d,--------,1 '(',13,1,d,d,--------,1 'b',14,1,d,d,--------,1 ')',15,1,d,d,--------,1 ' ',16,1,d,d,--------,1 '!',17,1,d,d,--------,1 '[',18,1,d,d,--------,1 'a',19,1,d,d,--------,1 'l',20,1,d,d,--------,1 't',21,1,d,d,--------,1 '2',22,1,d,d,--------,1 ']',23,1,d,d,--------,1 '(',24,1,d,d,--------,1 'c',25,1,d,d,--------,1 ')',26,1,d,d,--------,1 '{',27,1,d,d,--------,1 'w',28,1,d,d,--------,1 'i',29,1,d,d,--------,1 'd',30,1,d,d,--------,1 't',31,1,d,d,--------,1 'h',32,1,d,d,--------,1 '=',33,1,d,d,--------,1 '1',34,1,d,d,--------,1 'c',35,1,d,d,--------,1 '}',36,1,d,d,--------,1",
        "'!',0,1,i8,d,--------,1 '[',1,1,i8,d,--------,1 'a',2,1,d,d,--------,1 'l',3,1,d,d,--------,1 't',4,1,d,d,--------,1 ']',5,1,i8,d,--------,1 '(',6,1,i8,d,--------,1 'a',7,1,d,d,--------,1 ')',8,1,i8,d,--------,1 ' ',9,1,d,d,--------,1 '[',10,1,i8,d,--------,1 'l',11,1,d,d,--------,1 ']',12,1,i8,d,--------,1 '(',13,1,i8,d,--------,1 'b',14,1,d,d,--------,1 ')',15,1,i8,d,--------,1 ' ',16,1,d,d,--------,1 '!',17,1,i8,d,--------,1 '[',18,1,i8,d,--------,1 'a',19,1,d,d,--------,1 'l',20,1,d,d,--------,1 't',21,1,d,d,--------,1 '2',22,1,d,d,--------,1 ']',23,1,i8,d,--------,1 '(',24,1,i8,d,--------,1 'c',25,1,d,d,--------,1 ')',26,1,i8,d,--------,1 '{',27,1,d,d,--------,1 'w',28,1,d,d,--------,1 'i',29,1,d,d,--------,1 'd',30,1,d,d,--------,1 't',31,1,d,d,--------,1 'h',32,1,d,d,--------,1 '=',33,1,d,d,--------,1 '1',34,1,d,d,--------,1 'c',35,1,d,d,--------,1 '}',36,1,d,d,--------,1",
    ],
    [
        "'•',0,1,i4,d,--------,1 ' ',1,1,d,d,--------,1 'i',3,1,d,d,--i-----,1 't',4,1,d,d,--i-----,1 'e',5,1,d,d,--i-----,1 'm',6,1,d,d,--i-----,1 ' ',8,1,d,d,--------,1 'w',9,1,d,d,--------,1 'i',10,1,d,d,--------,1 't',11,1,d,d,--------,1 'h',12,1,d,d,--------,1 ' ',13,1,d,d,--------,1 'l',15,1,d,d,--------,1 'i',16,1,d,d,--------,1 'n',17,1,d,d,--------,1 'k',18,1,d,d,--------,1",
        "'-',0,1,d,d,--------,1 ' ',1,1,d,d,--------,1 '*',2,1,d,d,--i-----,1 'i',3,1,d,d,--i-----,1 't',4,1,d,d,--i-----,1 'e',5,1,d,d,--i-----,1 'm',6,1,d,d,--i-----,1 '*',7,1,d,d,--i-----,1 ' ',8,1,d,d,--------,1 'w',9,1,d,d,--------,1 'i',10,1,d,d,--------,1 't',11,1,d,d,--------,1 'h',12,1,d,d,--------,1 ' ',13,1,d,d,--------,1 '[',14,1,d,d,--------,1 'l',15,1,d,d,--------,1 'i',16,1,d,d,--------,1 'n',17,1,d,d,--------,1 'k',18,1,d,d,--------,1 ']',19,1,d,d,--------,1 '(',20,1,d,d,--------,1 'x',21,1,d,d,--------,1 ')',22,1,d,d,--------,1",
        "'-',0,1,i8,d,--------,1 ' ',1,1,i8,d,--------,1 '*',2,1,i8,d,--i-----,1 'i',3,1,d,d,--i-----,1 't',4,1,d,d,--i-----,1 'e',5,1,d,d,--i-----,1 'm',6,1,d,d,--i-----,1 '*',7,1,i8,d,--i-----,1 ' ',8,1,d,d,--------,1 'w',9,1,d,d,--------,1 'i',10,1,d,d,--------,1 't',11,1,d,d,--------,1 'h',12,1,d,d,--------,1 ' ',13,1,d,d,--------,1 '[',14,1,i8,d,--------,1 'l',15,1,d,d,--------,1 'i',16,1,d,d,--------,1 'n',17,1,d,d,--------,1 'k',18,1,d,d,--------,1 ']',19,1,i8,d,--------,1 '(',20,1,i8,d,--------,1 'x',21,1,d,d,--------,1 ')',22,1,i8,d,--------,1",
    ],
    [
        "'•',0,1,i4,d,--------,1 ' ',1,1,d,d,--------,1 'l',2,1,d,d,--------,1 'i',3,1,d,d,--------,1 's',4,1,d,d,--------,1 't',5,1,d,d,--------,1 ' ',6,1,d,d,--------,1 'e',8,1,d,d,--i-----,1 'm',9,1,d,d,--i-----,1 ' ',11,1,d,d,--------,1 'i',12,1,d,d,--------,1 't',13,1,d,d,--------,1 'e',14,1,d,d,--------,1 'm',15,1,d,d,--------,1 ' ',16,1,d,d,--------,1 'a',17,1,d,d,--------,1 'n',18,1,d,d,--------,1 'd',19,1,d,d,--------,1 ' ',20,1,d,d,--------,1 'c',22,1,d,i236,--------,1",
        "'*',0,1,d,d,--------,1 ' ',1,1,d,d,--------,1 'l',2,1,d,d,--------,1 'i',3,1,d,d,--------,1 's',4,1,d,d,--------,1 't',5,1,d,d,--------,1 ' ',6,1,d,d,--------,1 '*',7,1,d,d,--i-----,1 'e',8,1,d,d,--i-----,1 'm',9,1,d,d,--i-----,1 '*',10,1,d,d,--i-----,1 ' ',11,1,d,d,--------,1 'i',12,1,d,d,--------,1 't',13,1,d,d,--------,1 'e',14,1,d,d,--------,1 'm',15,1,d,d,--------,1 ' ',16,1,d,d,--------,1 'a',17,1,d,d,--------,1 'n',18,1,d,d,--------,1 'd',19,1,d,d,--------,1 ' ',20,1,d,d,--------,1 '`',21,1,d,i236,--------,1 'c',22,1,d,i236,--------,1 '`',23,1,d,i236,--------,1",
        "'*',0,1,i8,d,--------,1 ' ',1,1,i8,d,--------,1 'l',2,1,d,d,--------,1 'i',3,1,d,d,--------,1 's',4,1,d,d,--------,1 't',5,1,d,d,--------,1 ' ',6,1,d,d,--------,1 '*',7,1,i8,d,--i-----,1 'e',8,1,d,d,--i-----,1 'm',9,1,d,d,--i-----,1 '*',10,1,i8,d,--i-----,1 ' ',11,1,d,d,--------,1 'i',12,1,d,d,--------,1 't',13,1,d,d,--------,1 'e',14,1,d,d,--------,1 'm',15,1,d,d,--------,1 ' ',16,1,d,d,--------,1 'a',17,1,d,d,--------,1 'n',18,1,d,d,--------,1 'd',19,1,d,d,--------,1 ' ',20,1,d,d,--------,1 '`',21,1,i8,d,--------,1 'c',22,1,d,i236,--------,1 '`',23,1,i8,d,--------,1",
    ],
    [
        "'h',2,1,i4,d,b-------,1 'e',3,1,i4,d,b-------,1 'a',4,1,i4,d,b-------,1 'd',5,1,i4,d,b-------,1 'i',6,1,i4,d,b-------,1 'n',7,1,i4,d,b-------,1 'g',8,1,i4,d,b-------,1 ' ',9,1,i4,d,b-------,1 'e',11,1,i4,d,b-i-----,1 'm',12,1,i4,d,b-i-----,1 ' ',14,1,i4,d,b-------,1 'l',16,1,i4,d,b-------,1",
        "'#',0,1,i4,d,b-------,1 ' ',1,1,i4,d,b-------,1 'h',2,1,i4,d,b-------,1 'e',3,1,i4,d,b-------,1 'a',4,1,i4,d,b-------,1 'd',5,1,i4,d,b-------,1 'i',6,1,i4,d,b-------,1 'n',7,1,i4,d,b-------,1 'g',8,1,i4,d,b-------,1 ' ',9,1,i4,d,b-------,1 '*',10,1,i4,d,b-i-----,1 'e',11,1,i4,d,b-i-----,1 'm',12,1,i4,d,b-i-----,1 '*',13,1,i4,d,b-i-----,1 ' ',14,1,i4,d,b-------,1 '[',15,1,i4,d,b-------,1 'l',16,1,i4,d,b-------,1 ']',17,1,i4,d,b-------,1 '(',18,1,i4,d,b-------,1 'x',19,1,i4,d,b-------,1 ')',20,1,i4,d,b-------,1",
        "'#',0,1,i8,d,b-------,1 ' ',1,1,i8,d,b-------,1 'h',2,1,i4,d,b-------,1 'e',3,1,i4,d,b-------,1 'a',4,1,i4,d,b-------,1 'd',5,1,i4,d,b-------,1 'i',6,1,i4,d,b-------,1 'n',7,1,i4,d,b-------,1 'g',8,1,i4,d,b-------,1 ' ',9,1,i4,d,b-------,1 '*',10,1,i4,d,b-------,1 'e',11,1,i4,d,b-------,1 'm',12,1,i4,d,b-------,1 '*',13,1,i4,d,b-------,1 ' ',14,1,i4,d,b-------,1 '[',15,1,i8,d,b-------,1 'l',16,1,i4,d,b-------,1 ']',17,1,i8,d,b-------,1 '(',18,1,i8,d,b-------,1 'x',19,1,i4,d,b-------,1 ')',20,1,i8,d,b-------,1",
    ],
    [
        "'│',0,1,i244,d,--------,1 ' ',1,1,d,d,--------,1 'q',2,1,d,d,--------,1 'u',3,1,d,d,--------,1 'o',4,1,d,d,--------,1 't',5,1,d,d,--------,1 'e',6,1,d,d,--------,1 ' ',7,1,d,d,--------,1 's',10,1,d,d,b-------,1 't',11,1,d,d,b-------,1 'r',12,1,d,d,b-------,1 'o',13,1,d,d,b-------,1 'n',14,1,d,d,b-------,1 'g',15,1,d,d,b-------,1 ' ',18,1,d,d,--------,1 'c',20,1,d,i236,--------,1 ' ',22,1,d,d,--------,1 '[',23,1,d,d,--------,1 'r',24,1,d,d,--------,1 ']',25,1,d,d,--------,1 '[',26,1,d,d,--------,1 'r',27,1,d,d,--------,1 'e',28,1,d,d,--------,1 'f',29,1,d,d,--------,1 ']',30,1,d,d,--------,1",
        "'>',0,1,d,d,--------,1 ' ',1,1,d,d,--------,1 'q',2,1,d,d,--------,1 'u',3,1,d,d,--------,1 'o',4,1,d,d,--------,1 't',5,1,d,d,--------,1 'e',6,1,d,d,--------,1 ' ',7,1,d,d,--------,1 '*',8,1,d,d,b-------,1 '*',9,1,d,d,b-------,1 's',10,1,d,d,b-------,1 't',11,1,d,d,b-------,1 'r',12,1,d,d,b-------,1 'o',13,1,d,d,b-------,1 'n',14,1,d,d,b-------,1 'g',15,1,d,d,b-------,1 '*',16,1,d,d,b-------,1 '*',17,1,d,d,b-------,1 ' ',18,1,d,d,--------,1 '`',19,1,d,i236,--------,1 'c',20,1,d,i236,--------,1 '`',21,1,d,i236,--------,1 ' ',22,1,d,d,--------,1 '[',23,1,d,d,--------,1 'r',24,1,d,d,--------,1 ']',25,1,d,d,--------,1 '[',26,1,d,d,--------,1 'r',27,1,d,d,--------,1 'e',28,1,d,d,--------,1 'f',29,1,d,d,--------,1 ']',30,1,d,d,--------,1",
        "'>',0,1,d,d,--------,1 ' ',1,1,d,d,--------,1 'q',2,1,d,d,--------,1 'u',3,1,d,d,--------,1 'o',4,1,d,d,--------,1 't',5,1,d,d,--------,1 'e',6,1,d,d,--------,1 ' ',7,1,d,d,--------,1 '*',8,1,i8,d,b-------,1 '*',9,1,i8,d,b-------,1 's',10,1,d,d,b-------,1 't',11,1,d,d,b-------,1 'r',12,1,d,d,b-------,1 'o',13,1,d,d,b-------,1 'n',14,1,d,d,b-------,1 'g',15,1,d,d,b-------,1 '*',16,1,i8,d,b-------,1 '*',17,1,i8,d,b-------,1 ' ',18,1,d,d,--------,1 '`',19,1,i8,d,--------,1 'c',20,1,d,i236,--------,1 '`',21,1,i8,d,--------,1 ' ',22,1,d,d,--------,1 '[',23,1,d,d,--------,1 'r',24,1,d,d,--------,1 ']',25,1,d,d,--------,1 '[',26,1,d,d,--------,1 'r',27,1,d,d,--------,1 'e',28,1,d,d,--------,1 'f',29,1,d,d,--------,1 ']',30,1,d,d,--------,1",
    ],
    [
        "'1',0,1,i4,d,--------,1 '.',1,1,i4,d,--------,1 ' ',2,1,d,d,--------,1 'n',3,1,d,d,--------,1 'u',4,1,d,d,--------,1 'm',5,1,d,d,--------,1 'b',6,1,d,d,--------,1 'e',7,1,d,d,--------,1 'r',8,1,d,d,--------,1 'e',9,1,d,d,--------,1 'd',10,1,d,d,--------,1 ' ',11,1,d,d,--------,1 '[',12,1,d,d,--------,1 'r',13,1,d,d,--------,1 ']',14,1,d,d,--------,1 '[',15,1,d,d,--------,1 'r',16,1,d,d,--------,1 'e',17,1,d,d,--------,1 'f',18,1,d,d,--------,1 ']',19,1,d,d,--------,1 ' ',20,1,d,d,--------,1 '&',21,5,d,d,--------,1 ' ',26,1,d,d,--------,1 'x',30,1,d,d,b-i-----,1",
        "'1',0,1,d,d,--------,1 '.',1,1,d,d,--------,1 ' ',2,1,d,d,--------,1 'n',3,1,d,d,--------,1 'u',4,1,d,d,--------,1 'm',5,1,d,d,--------,1 'b',6,1,d,d,--------,1 'e',7,1,d,d,--------,1 'r',8,1,d,d,--------,1 'e',9,1,d,d,--------,1 'd',10,1,d,d,--------,1 ' ',11,1,d,d,--------,1 '[',12,1,d,d,--------,1 'r',13,1,d,d,--------,1 ']',14,1,d,d,--------,1 '[',15,1,d,d,--------,1 'r',16,1,d,d,--------,1 'e',17,1,d,d,--------,1 'f',18,1,d,d,--------,1 ']',19,1,d,d,--------,1 ' ',20,1,d,d,--------,1 '&',21,1,d,d,--------,1 'a',22,1,d,d,--------,1 'm',23,1,d,d,--------,1 'p',24,1,d,d,--------,1 ';',25,1,d,d,--------,1 ' ',26,1,d,d,--------,1 '*',27,1,d,d,--i-----,1 '*',28,1,d,d,b-i-----,1 '*',29,1,d,d,b-i-----,1 'x',30,1,d,d,b-i-----,1 '*',31,1,d,d,b-i-----,1 '*',32,1,d,d,b-i-----,1 '*',33,1,d,d,--i-----,1",
        "'1',0,1,i8,d,--------,1 '.',1,1,i8,d,--------,1 ' ',2,1,i8,d,--------,1 'n',3,1,d,d,--------,1 'u',4,1,d,d,--------,1 'm',5,1,d,d,--------,1 'b',6,1,d,d,--------,1 'e',7,1,d,d,--------,1 'r',8,1,d,d,--------,1 'e',9,1,d,d,--------,1 'd',10,1,d,d,--------,1 ' ',11,1,d,d,--------,1 '[',12,1,d,d,--------,1 'r',13,1,d,d,--------,1 ']',14,1,d,d,--------,1 '[',15,1,d,d,--------,1 'r',16,1,d,d,--------,1 'e',17,1,d,d,--------,1 'f',18,1,d,d,--------,1 ']',19,1,d,d,--------,1 ' ',20,1,d,d,--------,1 '&',21,1,d,d,--------,1 'a',22,1,d,d,--------,1 'm',23,1,d,d,--------,1 'p',24,1,d,d,--------,1 ';',25,1,d,d,--------,1 ' ',26,1,d,d,--------,1 '*',27,1,i8,d,--i-----,1 '*',28,1,i8,d,b-i-----,1 '*',29,1,i8,d,b-i-----,1 'x',30,1,d,d,b-i-----,1 '*',31,1,i8,d,b-i-----,1 '*',32,1,i8,d,b-i-----,1 '*',33,1,i8,d,--i-----,1",
    ],
    [
        "'a',3,1,d,d,b-i-----,1 ' ',6,1,d,d,--i-----,1 'b',7,1,d,d,--i-----,1 ' ',9,1,d,d,--------,1 'a',10,1,d,d,--------,1 'n',11,1,d,d,--------,1 'd',12,1,d,d,--------,1 ' ',13,1,d,d,--------,1 'a',15,1,d,d,--i-----,1 ' ',16,1,d,d,--i-----,1 'b',19,1,d,d,b-i-----,1",
        "'*',0,1,d,d,--i-----,1 '*',1,1,d,d,b-i-----,1 '*',2,1,d,d,b-i-----,1 'a',3,1,d,d,b-i-----,1 '*',4,1,d,d,b-i-----,1 '*',5,1,d,d,b-i-----,1 ' ',6,1,d,d,--i-----,1 'b',7,1,d,d,--i-----,1 '*',8,1,d,d,--i-----,1 ' ',9,1,d,d,--------,1 'a',10,1,d,d,--------,1 'n',11,1,d,d,--------,1 'd',12,1,d,d,--------,1 ' ',13,1,d,d,--------,1 '*',14,1,d,d,--i-----,1 'a',15,1,d,d,--i-----,1 ' ',16,1,d,d,--i-----,1 '*',17,1,d,d,b-i-----,1 '*',18,1,d,d,b-i-----,1 'b',19,1,d,d,b-i-----,1 '*',20,1,d,d,b-i-----,1 '*',21,1,d,d,b-i-----,1 '*',22,1,d,d,--i-----,1",
        "'*',0,1,i8,d,--i-----,1 '*',1,1,i8,d,b-i-----,1 '*',2,1,i8,d,b-i-----,1 'a',3,1,d,d,b-i-----,1 '*',4,1,i8,d,b-i-----,1 '*',5,1,i8,d,b-i-----,1 ' ',6,1,d,d,--i-----,1 'b',7,1,d,d,--i-----,1 '*',8,1,i8,d,--i-----,1 ' ',9,1,d,d,--------,1 'a',10,1,d,d,--------,1 'n',11,1,d,d,--------,1 'd',12,1,d,d,--------,1 ' ',13,1,d,d,--------,1 '*',14,1,i8,d,--i-----,1 'a',15,1,d,d,--i-----,1 ' ',16,1,d,d,--i-----,1 '*',17,1,i8,d,b-i-----,1 '*',18,1,i8,d,b-i-----,1 'b',19,1,d,d,b-i-----,1 '*',20,1,i8,d,b-i-----,1 '*',21,1,i8,d,b-i-----,1 '*',22,1,i8,d,--i-----,1",
    ],
    [
        "'h',0,1,d,d,--------,1 'é',1,2,d,d,--------,1 'l',3,1,d,d,--------,1 'l',4,1,d,d,--------,1 'o',5,1,d,d,--------,1 ' ',6,1,d,d,--------,1 'w',8,1,d,d,--i-----,1 'ö',9,2,d,d,--i-----,1 'r',11,1,d,d,--i-----,1 'l',12,1,d,d,--i-----,1 'd',13,1,d,d,--i-----,1 ' ',15,1,d,d,--------,1 '日',17,3,d,i236,--------,2 ' ',17,0,d,i236,--------,0 '本',20,3,d,i236,--------,2 ' ',20,0,d,i236,--------,0 ' ',24,1,d,d,--------,1 'リ',26,3,d,d,--------,2 ' ',26,0,d,d,--------,0 'ン',29,3,d,d,--------,2 ' ',29,0,d,d,--------,0 'ク',32,3,d,d,--------,2 ' ',32,0,d,d,--------,0",
        "'h',0,1,d,d,--------,1 'é',1,2,d,d,--------,1 'l',3,1,d,d,--------,1 'l',4,1,d,d,--------,1 'o',5,1,d,d,--------,1 ' ',6,1,d,d,--------,1 '*',7,1,d,d,--i-----,1 'w',8,1,d,d,--i-----,1 'ö',9,2,d,d,--i-----,1 'r',11,1,d,d,--i-----,1 'l',12,1,d,d,--i-----,1 'd',13,1,d,d,--i-----,1 '*',14,1,d,d,--i-----,1 ' ',15,1,d,d,--------,1 '`',16,1,d,i236,--------,1 '日',17,3,d,i236,--------,2 ' ',17,0,d,i236,--------,0 '本',20,3,d,i236,--------,2 ' ',20,0,d,i236,--------,0 '`',23,1,d,i236,--------,1 ' ',24,1,d,d,--------,1 '[',25,1,d,d,--------,1 'リ',26,3,d,d,--------,2 ' ',26,0,d,d,--------,0 'ン',29,3,d,d,--------,2 ' ',29,0,d,d,--------,0 'ク',32,3,d,d,--------,2 ' ',32,0,d,d,--------,0 ']',35,1,d,d,--------,1 '(',36,1,d,d,--------,1 't',37,1,d,d,--------,1 ')',38,1,d,d,--------,1",
        "'h',0,1,d,d,--------,1 'é',1,2,d,d,--------,1 'l',3,1,d,d,--------,1 'l',4,1,d,d,--------,1 'o',5,1,d,d,--------,1 ' ',6,1,d,d,--------,1 '*',7,1,i8,d,--i-----,1 'w',8,1,d,d,--i-----,1 'ö',9,2,d,d,--i-----,1 'r',11,1,d,d,--i-----,1 'l',12,1,d,d,--i-----,1 'd',13,1,d,d,--i-----,1 '*',14,1,i8,d,--i-----,1 ' ',15,1,d,d,--------,1 '`',16,1,i8,d,--------,1 '日',17,3,d,i236,--------,2 ' ',17,0,d,i236,--------,0 '本',20,3,d,i236,--------,2 ' ',20,0,d,i236,--------,0 '`',23,1,i8,d,--------,1 ' ',24,1,d,d,--------,1 '[',25,1,i8,d,--------,1 'リ',26,3,d,d,--------,2 ' ',26,0,d,d,--------,0 'ン',29,3,d,d,--------,2 ' ',29,0,d,d,--------,0 'ク',32,3,d,d,--------,2 ' ',32,0,d,d,--------,0 ']',35,1,i8,d,--------,1 '(',36,1,i8,d,--------,1 't',37,1,d,d,--------,1 ')',38,1,i8,d,--------,1",
    ],
    [
        "'\\\\',1,1,d,d,--------,1 '*',3,1,d,d,--------,1 'x',4,1,d,d,--------,1 '\\\\',6,1,d,d,--------,1 '*',8,1,d,d,--------,1 ' ',9,1,d,d,--------,1 '\\\\',11,1,d,d,--------,1 'y',13,1,d,d,--i-----,1 '\\\\',15,1,d,d,--i-----,1 ' ',17,1,d,d,--------,1 '`',19,1,d,d,--------,1 'z',20,1,d,d,--------,1 '`',22,1,d,d,--------,1",
        "'\\\\',0,1,d,d,--------,1 '\\\\',1,1,d,d,--------,1 '\\\\',2,1,d,d,--------,1 '*',3,1,d,d,--------,1 'x',4,1,d,d,--------,1 '\\\\',5,1,d,d,--------,1 '\\\\',6,1,d,d,--------,1 '\\\\',7,1,d,d,--------,1 '*',8,1,d,d,--------,1 ' ',9,1,d,d,--------,1 '\\\\',10,1,d,d,--------,1 '\\\\',11,1,d,d,--------,1 '*',12,1,d,d,--i-----,1 'y',13,1,d,d,--i-----,1 '\\\\',14,1,d,d,--i-----,1 '\\\\',15,1,d,d,--i-----,1 '*',16,1,d,d,--i-----,1 ' ',17,1,d,d,--------,1 '\\\\',18,1,d,d,--------,1 '`',19,1,d,d,--------,1 'z',20,1,d,d,--------,1 '\\\\',21,1,d,d,--------,1 '`',22,1,d,d,--------,1",
        "'\\\\',0,1,d,d,--------,1 '\\\\',1,1,d,d,--------,1 '\\\\',2,1,d,d,--------,1 '*',3,1,d,d,--------,1 'x',4,1,d,d,--------,1 '\\\\',5,1,d,d,--------,1 '\\\\',6,1,d,d,--------,1 '\\\\',7,1,d,d,--------,1 '*',8,1,d,d,--------,1 ' ',9,1,d,d,--------,1 '\\\\',10,1,d,d,--------,1 '\\\\',11,1,d,d,--------,1 '*',12,1,i8,d,--i-----,1 'y',13,1,d,d,--i-----,1 '\\\\',14,1,d,d,--i-----,1 '\\\\',15,1,d,d,--i-----,1 '*',16,1,i8,d,--i-----,1 ' ',17,1,d,d,--------,1 '\\\\',18,1,d,d,--------,1 '`',19,1,d,d,--------,1 'z',20,1,d,d,--------,1 '\\\\',21,1,d,d,--------,1 '`',22,1,d,d,--------,1",
    ],
    [
        "'h',1,1,i74,d,--------,1 't',2,1,i74,d,--------,1 't',3,1,i74,d,--------,1 'p',4,1,i74,d,--------,1 ':',5,1,i74,d,--------,1 '/',6,1,i74,d,--------,1 '/',7,1,i74,d,--------,1 'a',8,1,i74,d,--------,1 'u',9,1,i74,d,--------,1 't',10,1,i74,d,--------,1 'o',11,1,i74,d,--------,1 '.',12,1,i74,d,--------,1 'l',13,1,i74,d,--------,1 'i',14,1,i74,d,--------,1 'n',15,1,i74,d,--------,1 'k',16,1,i74,d,--------,1 ' ',18,1,d,d,--------,1 'a',19,1,d,d,--------,1 'n',20,1,d,d,--------,1 'd',21,1,d,d,--------,1 ' ',22,1,d,d,--------,1 'h',23,1,i74,d,--------,1 't',24,1,i74,d,--------,1 't',25,1,i74,d,--------,1 'p',26,1,i74,d,--------,1 's',27,1,i74,d,--------,1 ':',28,1,i74,d,--------,1 '/',29,1,i74,d,--------,1 '/',30,1,i74,d,--------,1 'a',31,1,i74,d,--------,1 '.',32,1,i74,d,--------,1 'b',33,1,i74,d,--------,1 '/',34,1,i74,d,--------,1 'c',35,1,i74,d,--------,1 ',',36,1,d,d,--------,1 ' ',37,1,d,d,--------,1 'a',38,1,d,d,--------,1 'n',39,1,d,d,--------,1 'd',40,1,d,d,--------,1 ' ',41,1,d,d,--------,1 '(',42,1,d,d,--------,1 'h',43,1,i74,d,--------,1 't',44,1,i74,d,--------,1 't',45,1,i74,d,--------,1 'p',46,1,i74,d,--------,1 's',47,1,i74,d,--------,1 ':',48,1,i74,d,--------,1 '/',49,1,i74,d,--------,1 '/',50,1,i74,d,--------,1 'd',51,1,i74,d,--------,1 '.',52,1,i74,d,--------,1 'e',53,1,i74,d,--------,1 ')',54,1,d,d,--------,1",
        "'<',0,1,d,d,--------,1 'h',1,1,d,d,--------,1 't',2,1,d,d,--------,1 't',3,1,d,d,--------,1 'p',4,1,d,d,--------,1 ':',5,1,d,d,--------,1 '/',6,1,d,d,--------,1 '/',7,1,d,d,--------,1 'a',8,1,d,d,--------,1 'u',9,1,d,d,--------,1 't',10,1,d,d,--------,1 'o',11,1,d,d,--------,1 '.',12,1,d,d,--------,1 'l',13,1,d,d,--------,1 'i',14,1,d,d,--------,1 'n',15,1,d,d,--------,1 'k',16,1,d,d,--------,1 '>',17,1,d,d,--------,1 ' ',18,1,d,d,--------,1 'a',19,1,d,d,--------,1 'n',20,1,d,d,--------,1 'd',21,1,d,d,--------,1 ' ',22,1,d,d,--------,1 'h',23,1,d,d,--------,1 't',24,1,d,d,--------,1 't',25,1,d,d,--------,1 'p',26,1,d,d,--------,1 's',27,1,d,d,--------,1 ':',28,1,d,d,--------,1 '/',29,1,d,d,--------,1 '/',30,1,d,d,--------,1 'a',31,1,d,d,--------,1 '.',32,1,d,d,--------,1 'b',33,1,d,d,--------,1 '/',34,1,d,d,--------,1 'c',35,1,d,d,--------,1 ',',36,1,d,d,--------,1 ' ',37,1,d,d,--------,1 'a',38,1,d,d,--------,1 'n',39,1,d,d,--------,1 'd',40,1,d,d,--------,1 ' ',41,1,d,d,--------,1 '(',42,1,d,d,--------,1 'h',43,1,d,d,--------,1 't',44,1,d,d,--------,1 't',45,1,d,d,--------,1 'p',46,1,d,d,--------,1 's',47,1,d,d,--------,1 ':',48,1,d,d,--------,1 '/',49,1,d,d,--------,1 '/',50,1,d,d,--------,1 'd',51,1,d,d,--------,1 '.',52,1,d,d,--------,1 'e',53,1,d,d,--------,1 ')',54,1,d,d,--------,1",
        "'<',0,1,d,d,--------,1 'h',1,1,d,d,--------,1 't',2,1,d,d,--------,1 't',3,1,d,d,--------,1 'p',4,1,d,d,--------,1 ':',5,1,d,d,--------,1 '/',6,1,d,d,--------,1 '/',7,1,d,d,--------,1 'a',8,1,d,d,--------,1 'u',9,1,d,d,--------,1 't',10,1,d,d,--------,1 'o',11,1,d,d,--------,1 '.',12,1,d,d,--------,1 'l',13,1,d,d,--------,1 'i',14,1,d,d,--------,1 'n',15,1,d,d,--------,1 'k',16,1,d,d,--------,1 '>',17,1,d,d,--------,1 ' ',18,1,d,d,--------,1 'a',19,1,d,d,--------,1 'n',20,1,d,d,--------,1 'd',21,1,d,d,--------,1 ' ',22,1,d,d,--------,1 'h',23,1,d,d,--------,1 't',24,1,d,d,--------,1 't',25,1,d,d,--------,1 'p',26,1,d,d,--------,1 's',27,1,d,d,--------,1 ':',28,1,d,d,--------,1 '/',29,1,d,d,--------,1 '/',30,1,d,d,--------,1 'a',31,1,d,d,--------,1 '.',32,1,d,d,--------,1 'b',33,1,d,d,--------,1 '/',34,1,d,d,--------,1 'c',35,1,d,d,--------,1 ',',36,1,d,d,--------,1 ' ',37,1,d,d,--------,1 'a',38,1,d,d,--------,1 'n',39,1,d,d,--------,1 'd',40,1,d,d,--------,1 ' ',41,1,d,d,--------,1 '(',42,1,d,d,--------,1 'h',43,1,d,d,--------,1 't',44,1,d,d,--------,1 't',45,1,d,d,--------,1 'p',46,1,d,d,--------,1 's',47,1,d,d,--------,1 ':',48,1,d,d,--------,1 '/',49,1,d,d,--------,1 '/',50,1,d,d,--------,1 'd',51,1,d,d,--------,1 '.',52,1,d,d,--------,1 'e',53,1,d,d,--------,1 ')',54,1,d,d,--------,1",
    ],
    [
        "'a',1,1,d,d,--i-----,1 'b',4,1,d,i236,--------,1 'c',7,1,d,d,--i-----,1 'd',10,1,d,d,--------,1 'f',17,1,i74,d,--------,1 '&',22,5,d,d,--------,1 '&',28,1,d,d,--------,1",
        "'*',0,1,d,d,--i-----,1 'a',1,1,d,d,--i-----,1 '*',2,1,d,d,--i-----,1 '`',3,1,d,i236,--------,1 'b',4,1,d,i236,--------,1 '`',5,1,d,i236,--------,1 '*',6,1,d,d,--i-----,1 'c',7,1,d,d,--i-----,1 '*',8,1,d,d,--i-----,1 '[',9,1,d,d,--------,1 'd',10,1,d,d,--------,1 ']',11,1,d,d,--------,1 '(',12,1,d,d,--------,1 'e',13,1,d,d,--------,1 ')',14,1,d,d,--------,1 '!',15,1,d,d,--------,1 '[',16,1,d,d,--------,1 'f',17,1,d,d,--------,1 ']',18,1,d,d,--------,1 '(',19,1,d,d,--------,1 'g',20,1,d,d,--------,1 ')',21,1,d,d,--------,1 '&',22,1,d,d,--------,1 'a',23,1,d,d,--------,1 'm',24,1,d,d,--------,1 'p',25,1,d,d,--------,1 ';',26,1,d,d,--------,1 '\\\\',27,1,d,d,--------,1 '&',28,1,d,d,--------,1",
        "'*',0,1,i8,d,--i-----,1 'a',1,1,d,d,--i-----,1 '*',2,1,i8,d,--i-----,1 '`',3,1,i8,d,--------,1 'b',4,1,d,i236,--------,1 '`',5,1,i8,d,--------,1 '*',6,1,i8,d,--i-----,1 'c',7,1,d,d,--i-----,1 '*',8,1,i8,d,--i-----,1 '[',9,1,i8,d,--------,1 'd',10,1,d,d,--------,1 ']',11,1,i8,d,--------,1 '(',12,1,i8,d,--------,1 'e',13,1,d,d,--------,1 ')',14,1,i8,d,--------,1 '!',15,1,i8,d,--------,1 '[',16,1,i8,d,--------,1 'f',17,1,d,d,--------,1 ']',18,1,i8,d,--------,1 '(',19,1,i8,d,--------,1 'g',20,1,d,d,--------,1 ')',21,1,i8,d,--------,1 '&',22,1,d,d,--------,1 'a',23,1,d,d,--------,1 'm',24,1,d,d,--------,1 'p',25,1,d,d,--------,1 ';',26,1,d,d,--------,1 '\\\\',27,1,d,d,--------,1 '&',28,1,d,d,--------,1",
    ],
    [
        "'a',1,1,d,d,--------,1 'c',7,1,d,d,--------,1 'e',13,1,d,d,--------,1 ' ',18,1,d,d,--------,1 'x',21,1,d,d,b-------,1 '*',22,1,d,d,b-------,1 '*',23,1,d,d,b-------,1 '*',24,1,d,d,b-------,1 '*',25,1,d,d,b-------,1 'y',26,1,d,d,b-------,1 ' ',29,1,d,d,--------,1 'z',33,1,d,d,b-i-----,1",
        "'[',0,1,d,d,--------,1 'a',1,1,d,d,--------,1 ']',2,1,d,d,--------,1 '(',3,1,d,d,--------,1 'b',4,1,d,d,--------,1 ')',5,1,d,d,--------,1 '[',6,1,d,d,--------,1 'c',7,1,d,d,--------,1 ']',8,1,d,d,--------,1 '(',9,1,d,d,--------,1 'd',10,1,d,d,--------,1 ')',11,1,d,d,--------,1 '[',12,1,d,d,--------,1 'e',13,1,d,d,--------,1 ']',14,1,d,d,--------,1 '(',15,1,d,d,--------,1 'f',16,1,d,d,--------,1 ')',17,1,d,d,--------,1 ' ',18,1,d,d,--------,1 '*',19,1,d,d,b-------,1 '*',20,1,d,d,b-------,1 'x',21,1,d,d,b-------,1 '*',22,1,d,d,b-------,1 '*',23,1,d,d,b-------,1 '*',24,1,d,d,b-------,1 '*',25,1,d,d,b-------,1 'y',26,1,d,d,b-------,1 '*',27,1,d,d,b-------,1 '*',28,1,d,d,b-------,1 ' ',29,1,d,d,--------,1 '*',30,1,d,d,--i-----,1 '_',31,1,d,d,b-i-----,1 '_',32,1,d,d,b-i-----,1 'z',33,1,d,d,b-i-----,1 '_',34,1,d,d,b-i-----,1 '_',35,1,d,d,b-i-----,1 '*',36,1,d,d,--i-----,1",
        "'[',0,1,i8,d,--------,1 'a',1,1,d,d,--------,1 ']',2,1,i8,d,--------,1 '(',3,1,i8,d,--------,1 'b',4,1,d,d,--------,1 ')',5,1,i8,d,--------,1 '[',6,1,i8,d,--------,1 'c',7,1,d,d,--------,1 ']',8,1,i8,d,--------,1 '(',9,1,i8,d,--------,1 'd',10,1,d,d,--------,1 ')',11,1,i8,d,--------,1 '[',12,1,i8,d,--------,1 'e',13,1,d,d,--------,1 ']',14,1,i8,d,--------,1 '(',15,1,i8,d,--------,1 'f',16,1,d,d,--------,1 ')',17,1,i8,d,--------,1 ' ',18,1,d,d,--------,1 '*',19,1,i8,d,b-------,1 '*',20,1,i8,d,b-------,1 'x',21,1,d,d,b-------,1 '*',22,1,d,d,b-------,1 '*',23,1,d,d,b-------,1 '*',24,1,d,d,b-------,1 '*',25,1,d,d,b-------,1 'y',26,1,d,d,b-------,1 '*',27,1,i8,d,b-------,1 '*',28,1,i8,d,b-------,1 ' ',29,1,d,d,--------,1 '*',30,1,i8,d,--i-----,1 '_',31,1,i8,d,b-i-----,1 '_',32,1,i8,d,b-i-----,1 'z',33,1,d,d,b-i-----,1 '_',34,1,i8,d,b-i-----,1 '_',35,1,i8,d,b-i-----,1 '*',36,1,i8,d,--i-----,1",
    ],
];

// traceability: untraced - R5-LIN-04: every glyph field of 30 mixed lines is unchanged in three views
#[test]
fn inline_projection_output_matches_the_committed_table_in_three_views() {
    for (index, (line, expected)) in TABLE_LINES.iter().zip(TABLE_EXPECTED).enumerate() {
        for (view, want) in expected.iter().enumerate() {
            assert_eq!(
                &dump_glyphs(line, view),
                want,
                "line {index} {line:?} view {view}"
            );
        }
    }
}

fn delimiter_cols(line: &str) -> Vec<usize> {
    let glyphs = MarkdownProjection::scan(line).project_raw_line(0, line);
    assert_eq!(glyph_text(&glyphs), line, "raw source stays verbatim");
    let mut cols: Vec<usize> = glyphs
        .iter()
        .filter(|g| g.fg == Color::Indexed(DELIMITER_FG))
        .map(|g| g.source_col)
        .collect();
    cols.sort_unstable();
    cols
}

// traceability: F-057-STA-01 - task marker brackets take the delimiter style in raw source (issue #388)
#[test]
fn raw_view_styles_task_marker_brackets_only_for_a_real_marker() {
    assert_eq!(delimiter_cols("- [ ] todo"), vec![0, 1, 2, 4]);
    assert_eq!(delimiter_cols("- [x] done"), vec![0, 1, 2, 4]);
    assert_eq!(delimiter_cols("1. [X] done"), vec![0, 1, 2, 3, 5]);
    assert_eq!(delimiter_cols("  - [ ] nested"), vec![2, 3, 4, 6]);
    assert_eq!(
        delimiter_cols("- [ ]"),
        vec![0, 1, 2, 4],
        "marker at end of line"
    );
    // Not task markers: no space after, a stray letter, or not at the item start.
    assert_eq!(delimiter_cols("- [ ]x"), vec![0, 1]);
    assert_eq!(delimiter_cols("- [y] no"), vec![0, 1]);
    assert_eq!(delimiter_cols("- text [ ] later"), vec![0, 1]);
    assert_eq!(delimiter_cols("[ ] not an item"), Vec::<usize>::new());
}

// traceability: F-057-STA-01 - the rendered view never styles task marker brackets as delimiters
#[test]
fn rendered_view_never_styles_task_marker_brackets_as_a_delimiter() {
    let lines = ["- [ ] todo", "- [x] done", "1. [ ] ordered"];
    let p = MarkdownProjection::scan(&lines.join("\n"));
    for (index, line) in lines.iter().enumerate() {
        for caret in [None, Some(0)] {
            for glyph in p.project_line(index, line, caret) {
                assert_ne!(glyph.fg, Color::Indexed(DELIMITER_FG), "{line:?} {caret:?}");
            }
        }
    }
}

// traceability: F-057-STA-01 - reference link brackets take the delimiter style in raw source (issue #388)
#[test]
fn raw_view_styles_reference_link_brackets_when_the_label_is_defined() {
    let src = "[ref]: http://x.y\nsee [text][ref] and [ref] and [ref][] done\n[nope][zzz] and [zzz]\n`[ref]` end\n";
    let p = MarkdownProjection::scan(src);
    let cols = |index: usize, line: &str| {
        let glyphs = p.project_raw_line(index, line);
        assert_eq!(glyph_text(&glyphs), line, "raw source stays verbatim");
        let mut cols: Vec<usize> = glyphs
            .iter()
            .filter(|g| g.fg == Color::Indexed(DELIMITER_FG))
            .map(|g| g.source_col)
            .collect();
        cols.sort_unstable();
        cols
    };
    // `[text][ref]` at 4: [ 4, ] 9, [ 10, ] 14. `[ref]` at 20: [ 20, ] 24.
    // `[ref][]` at 30: [ 30, ] 34, [ 35, ] 36.
    assert_eq!(
        cols(0, "[ref]: http://x.y"),
        (0..17).collect::<Vec<_>>(),
        "a definition line is drawn whole in the delimiter style"
    );
    assert_eq!(
        cols(1, "see [text][ref] and [ref] and [ref][] done"),
        vec![4, 9, 10, 14, 20, 24, 30, 34, 35, 36]
    );
    assert_eq!(
        cols(2, "[nope][zzz] and [zzz]"),
        Vec::<usize>::new(),
        "undefined labels"
    );
    assert_eq!(
        cols(3, "`[ref]` end"),
        vec![0, 6],
        "only the code span backticks"
    );
}

// traceability: F-057-STA-01 - reference link brackets in headings and the rendered view
#[test]
fn raw_view_styles_reference_brackets_in_headings_and_never_in_rendered_view() {
    let src = "[ref]: http://x.y\n# a [ref] b\nplain [ref]\n";
    let p = MarkdownProjection::scan(src);
    let heading = p.project_raw_line(1, "# a [ref] b");
    let styled: String = heading
        .iter()
        .filter(|g| g.fg == Color::Indexed(DELIMITER_FG) && g.source_col >= 2)
        .map(|g| g.ch)
        .collect();
    assert_eq!(styled, "[]");
    for (index, line) in ["[ref]: http://x.y", "# a [ref] b", "plain [ref]"]
        .iter()
        .enumerate()
    {
        for caret in [None, Some(0)] {
            for glyph in p.project_line(index, line, caret) {
                assert_ne!(glyph.fg, Color::Indexed(DELIMITER_FG), "{line:?} {caret:?}");
            }
        }
    }
}

// traceability: untraced - #536 quoted heading interrupts a lazy paragraph, making its trailing backslash literal (like the adjacent #547 regressions).
#[test]
fn lazy_quote_backslash_before_explicit_heading_stays_literal() {
    let projection = MarkdownProjection::scan("> a\nb\\\n> # h");
    assert!(glyph_text(&projection.project_line(1, "b\\", None)).ends_with("b\\"));
}

// traceability: untraced - #536 review boundary: nested quoted ATX heading interrupts the lazy paragraph; protected manifest mapping is outside this test-only slice.
#[test]
fn lazy_quote_backslash_before_nested_heading_stays_literal() {
    let projection = MarkdownProjection::scan("> > a\nb\\\n> > # h\nnext");
    assert_eq!(
        projection.kind(1),
        LineKind::LazyBlockQuote {
            depth: 2,
            hard_break: false,
        }
    );
    assert_eq!(
        glyph_text(&projection.project_line(1, "b\\", None)),
        "\u{2502}\u{2502}b\\"
    );
    assert_eq!(projection.kind(3), LineKind::Plain);
    assert_eq!(
        glyph_text(&projection.project_line(3, "next", None)),
        "next"
    );
}

// traceability: untraced - #536 review boundary: hash text without an ATX separator continues the quoted paragraph; protected manifest mapping is outside this test-only slice.
#[test]
fn lazy_quote_backslash_before_hash_text_stays_a_hard_break() {
    let projection = MarkdownProjection::scan("> a\nb\\\n> #h\nnext");
    assert_eq!(
        projection.kind(1),
        LineKind::LazyBlockQuote {
            depth: 1,
            hard_break: true,
        }
    );
    assert_eq!(
        glyph_text(&projection.project_line(1, "b\\", None)),
        "\u{2502}b"
    );
    assert_eq!(
        projection.kind(3),
        LineKind::LazyBlockQuote {
            depth: 1,
            hard_break: false,
        }
    );
    assert_eq!(
        glyph_text(&projection.project_line(3, "next", None)),
        "\u{2502}next"
    );
}

// traceability: untraced - #536 review boundary: four residual spaces before hash text do not interrupt the quoted paragraph; protected manifest mapping is outside this test-only slice.
#[test]
fn lazy_quote_backslash_before_code_indented_hash_stays_a_hard_break() {
    let projection = MarkdownProjection::scan("> a\nb\\\n>     # h\nnext");
    assert_eq!(
        projection.kind(1),
        LineKind::LazyBlockQuote {
            depth: 1,
            hard_break: true,
        }
    );
    assert_eq!(
        glyph_text(&projection.project_line(1, "b\\", None)),
        "\u{2502}b"
    );
    assert_eq!(
        projection.kind(3),
        LineKind::LazyBlockQuote {
            depth: 1,
            hard_break: false,
        }
    );
    assert_eq!(
        glyph_text(&projection.project_line(3, "next", None)),
        "\u{2502}next"
    );
}

// traceability: untraced - #536 control: explicit quoted paragraph continuation preserves the existing lazy hard-break projection.
#[test]
fn lazy_quote_backslash_before_explicit_paragraph_stays_a_hard_break() {
    let projection = MarkdownProjection::scan("> a\nb\\\n> c");
    assert_eq!(
        glyph_text(&projection.project_line(1, "b\\", None)),
        "\u{2502}b"
    );
}

// ---------------------------------------------------------------------------
// R5 (#253): angle-bracket autolinks `<http://...>` and `<https://...>`.
// ---------------------------------------------------------------------------

fn link_coloured(line: &str) -> String {
    doc_glyphs(line, 0)
        .iter()
        .filter(|g| g.fg == Color::Indexed(LINK_FG))
        .map(|g| g.ch)
        .collect()
}

// traceability: untraced - R5-AUTO-01 angle autolinks; spec/traceability/features.yaml is protected
#[test]
fn angle_autolink_hides_brackets_and_colours_the_url() {
    let src = "see <https://example.com/a> now";
    assert_eq!(drawn(src, 0), "see https://example.com/a now");
    assert_eq!(link_coloured(src), "https://example.com/a");
    assert_eq!(link_coloured("<http://a>"), "http://a");
    assert_eq!(
        drawn("x <http://a> <https://b/c?d=1&e=2> y", 0),
        "x http://a https://b/c?d=1&e=2 y"
    );
    assert_eq!(link_coloured("<http://a> <https://b>"), "http://ahttps://b");
    // The bytes after the construct are not coloured.
    assert!(doc_glyphs(src, 0)
        .iter()
        .filter(|g| g.source_col < 4 || g.source_col >= 27)
        .all(|g| g.fg == Color::Default));
}

// traceability: untraced - R5-AUTO-01 scheme case
#[test]
fn angle_autolink_scheme_is_case_insensitive_http_and_https_only() {
    assert_eq!(drawn("<HTTP://X.IO>", 0), "HTTP://X.IO");
    assert_eq!(link_coloured("<HTTP://X.IO>"), "HTTP://X.IO");
    assert_eq!(drawn("<hTtPs://x.io>", 0), "hTtPs://x.io");
    assert_eq!(link_coloured("<hTtPs://x.io>"), "hTtPs://x.io");
    // `http:` without the slashes is not a URL here.
    assert_eq!(drawn("<http:x>", 0), "<http:x>");
    assert_eq!(link_coloured("<http:x>"), "");
}

// traceability: untraced - R5-AUTO-02 malformed
#[test]
fn escaped_unclosed_blank_or_nested_angle_stays_literal() {
    for line in [
        "<https://x y>",
        "<https://x",
        "<https://x\tail",
        "<https://>",
        "<http://>",
        "<https://a<b>",
        "<https://a\t>x",
        "<https://x <https://y",
        "<https://x\u{a0}y>",
    ] {
        assert_eq!(link_coloured(line), "", "{line:?}");
    }
    assert_eq!(drawn("<https://x y>", 0), "<https://x y>");
    assert_eq!(drawn("<https://x", 0), "<https://x");
    assert_eq!(drawn("<https://>", 0), "<https://>");
    assert_eq!(drawn("a <https://b<c> d", 0), "a <https://b<c> d");
    // A tab or a no-break space inside the body also keeps it literal.
    assert_eq!(link_coloured("<https://x\ty>"), "");
    assert_eq!(link_coloured("<https://x\u{a0}y>"), "");
    // An escaped `<` is literal: the backslash is the escape pass's to hide.
    assert_eq!(link_coloured("\\<https://x>"), "");
    assert_eq!(drawn("\\<https://x>", 0), "<https://x>");
    // An escaped `<` earlier does not stop a later real autolink.
    assert_eq!(drawn("\\<a <https://x>", 0), "<a https://x");
    assert_eq!(link_coloured("\\<a <https://x>"), "https://x");
    // An escaped backslash before `<` leaves the `<` live.
    assert_eq!(link_coloured("\\\\<https://x>"), "https://x");
}

// traceability: untraced - R5-AUTO-02 other schemes
#[test]
fn non_http_schemes_and_email_forms_are_untouched() {
    for line in [
        "<ftp://x>",
        "<mailto:a@b.c>",
        "<a@b.c>",
        "<file:///x>",
        "<httpx://y>",
        "<xhttp://y>",
    ] {
        assert_eq!(drawn(line, 0), line, "{line:?}");
        assert_eq!(link_coloured(line), "", "{line:?}");
    }
}

// traceability: untraced - R5-AUTO-03 code and links win
#[test]
fn angle_autolink_inside_code_span_or_link_is_untouched() {
    assert_eq!(drawn("`<https://x>`", 0), "<https://x>");
    assert_eq!(link_coloured("`<https://x>`"), "");
    // The `>` alone inside a code span.
    assert_eq!(link_coloured("<https://x`>`"), "");
    assert_eq!(drawn("<https://x`>`", 0), "<https://x>");
    // Inside an inline link destination and an inline link label.
    assert_eq!(link_coloured("[t](<https://x>)"), "");
    assert_eq!(drawn("[t](<https://x>)", 0), "t");
    assert_eq!(drawn("[<https://x>](u)", 0), "<https://x>");
    // Inside a reference link whose label is defined.
    let src = "[a <https://x> b][r]\n\n[r]: /z";
    assert_eq!(drawn(src, 0), "a <https://x> b");
    // A real autolink beside a code span still works.
    assert_eq!(drawn("`c` <https://x>", 0), "c https://x");
    assert_eq!(link_coloured("`c` <https://x>"), "https://x");
}

// traceability: untraced - R5-AUTO-04 caret and raw view
#[test]
fn revealed_and_raw_views_keep_the_angle_brackets() {
    let src = "<https://x.io>";
    let p = MarkdownProjection::scan(src);
    let caret = p.project_line(0, src, Some(0));
    assert_eq!(glyph_text(&caret), src);
    assert!(caret.iter().all(|g| g.fg != Color::Indexed(LINK_FG)));
    let raw = p.project_raw_line(0, src);
    assert_eq!(glyph_text(&raw), src);
    assert!(raw.iter().all(|g| g.fg != Color::Indexed(LINK_FG)));
    // With no caret engaged the same line hides the brackets (the control).
    assert_eq!(glyph_text(&p.project_line(0, src, None)), "https://x.io");
    // A blank after `<` is not an autolink; the bare-URL step still colours the URL part.
    assert_eq!(drawn("< https://x>", 0), "< https://x>");
}

// traceability: untraced - R5-AUTO-05 columns
#[test]
fn angle_autolink_keeps_source_columns_and_caret_mapping() {
    let src = "a <https://x.io> b";
    let glyphs = doc_glyphs(src, 0);
    assert_eq!(glyph_text(&glyphs), "a https://x.io b");
    let cols: Vec<usize> = glyphs.iter().map(|g| g.source_col).collect();
    let want: Vec<usize> = [0, 1].into_iter().chain(3..15).chain([16, 17]).collect();
    assert_eq!(cols, want);
    assert!(glyphs.iter().all(|g| g.source_len == 1));
    // The caret on the `h` (byte 3) is screen column 2; on the hidden `<` (2) too.
    assert_eq!(caret_screen_col(&glyphs, 3), 2);
    assert_eq!(caret_screen_col(&glyphs, 2), 2);
    // On the hidden `>` (byte 15) the caret goes to the following space.
    assert_eq!(caret_screen_col(&glyphs, 15), 14);
    assert_eq!(source_col_at(&glyphs, 2), 3);
    assert_eq!(source_col_at(&glyphs, 14), 16);
    // A non-ASCII prefix keeps byte columns.
    let glyphs = doc_glyphs("\u{e9} <http://a>", 0);
    assert_eq!(glyph_text(&glyphs), "\u{e9} http://a");
    assert_eq!(glyphs[2].source_col, 4);
}

// traceability: untraced - R5-AUTO-05 bare URL step unchanged
#[test]
fn bare_url_results_are_unchanged_by_the_angle_step() {
    assert_eq!(
        link_coloured("see https://a.example/p?q=1 now"),
        "https://a.example/p?q=1"
    );
    assert_eq!(
        link_coloured("(http://a.example/x), and https://b.example."),
        "http://a.example/xhttps://b.example"
    );
    assert_eq!(link_coloured("*https://a.example*"), "https://a.example");
    // A bare URL beside an angle autolink: each coloured once, brackets hidden.
    let src = "https://a.example <https://b.example> https://c.example";
    assert_eq!(
        drawn(src, 0),
        "https://a.example https://b.example https://c.example"
    );
    assert_eq!(
        link_coloured(src),
        "https://a.examplehttps://b.examplehttps://c.example"
    );
    // A bare URL followed by `<` then a malformed angle still behaves as before.
    assert_eq!(link_coloured("https://a.example<b"), "https://a.example");
    assert_eq!(drawn("https://a.example<b", 0), "https://a.example<b");
}

// traceability: untraced - R5-AUTO-06 export refusal pinned
#[test]
fn export_still_refuses_angle_autolinks() {
    for src in [
        "Autolink <https://example.com> here\n",
        "<http://a.example>\n",
    ] {
        let err = crate::export::build_export_plan(src.as_bytes())
            .expect_err("an autolink must be refused");
        let rendered = err.to_string();
        assert!(rendered.contains("link"), "{rendered:?}");
        assert!(rendered.contains("line 1"), "{rendered:?}");
    }
}

// Row-owned adapter exercises the public revealed-fragment entry point.
fn r1251_engaged_adapter(
    rope: &editxr_document::DocumentRope,
    request: &FragmentRequest,
    context: &MarkdownFragmentContext,
    line: usize,
    caret: usize,
) -> Result<ProjectionFragment<MarkdownFragmentLine>, FragmentError> {
    MarkdownProjection::project_fragment_revealed(
        rope,
        request,
        Some(context),
        Some(RevealedFragmentCaret {
            identity: request.identity,
            source_line: line,
            byte_column: caret,
        }),
    )
}

// traceability: untraced - SCP-09/SCP-11 cold engaged and unengaged parity (EX-386).
// mutant: discard the revealed source line and caret.
#[test]
fn r1251_revealed_heading_matches_cold_at_nonzero_anchor() {
    let text = "intro\n\n# Héllo 中 e\u{301} 👩‍💻\n\n";
    let rope = editxr_document::DocumentRope::from_bytes(text.as_bytes()).unwrap();
    let (request, mut context) = r1250_request(rope.byte_of_row(2)..rope.len_bytes(), 0..2, 2);
    context.start = MarkdownFragmentStart::BlockBoundary;
    let cold = MarkdownProjection::scan(text);
    let result = r1251_engaged_adapter(&rope, &request, &context, 2, 5).unwrap();
    assert_eq!(result.items[0].source_line, 2);
    assert_eq!(
        result.items[0].glyphs,
        cold.project_line(2, text.lines().nth(2).unwrap(), Some(5))
    );
    let plain = MarkdownProjection::project_fragment(&rope, &request, Some(&context)).unwrap();
    assert_eq!(
        plain.items[0].glyphs,
        cold.project_line(2, text.lines().nth(2).unwrap(), None)
    );
    assert_eq!(result.items[1].glyphs, plain.items[1].glyphs);
}

// traceability: untraced - SCP-02/SCP-06 a supplied earlier checkpoint establishes a mid-table request (EX-386).
// mutant: omit the provider's earlier supported context.
#[test]
fn r1251_provider_context_projects_middle_table_like_cold() {
    let text = "intro\n\n| a | b |\n|---|---|\n| 中 | e\u{301} |\n\n";
    let rope = editxr_document::DocumentRope::from_bytes(text.as_bytes()).unwrap();
    let (request, _) = r1251_provided(
        &rope,
        2,
        4..5,
        MarkdownCheckpointStart::BlockBoundary,
        &[],
        true,
    );
    let (request, context) = MarkdownFragmentContext::from_provided(request).unwrap();
    let result = MarkdownProjection::project_fragment(&rope, &request, Some(&context)).unwrap();
    let cold = MarkdownProjection::scan(text);
    assert_eq!(result.items[0].source_line, 4);
    assert_eq!(
        result.items[0].glyphs,
        cold.project_line(4, text.lines().nth(4).unwrap(), None)
    );
}

fn r1251_provided(
    rope: &editxr_document::DocumentRope,
    first: usize,
    rows: Range<usize>,
    start: MarkdownCheckpointStart,
    hashes: &[u64],
    complete: bool,
) -> (
    ProvidedMarkdownContext,
    editxr_projection::fragment::MarkdownCheckpointProvider,
) {
    use editxr_projection::fragment::*;
    let identity = FragmentIdentity {
        document: 19,
        revision: editxr_document::BufferRevision::INITIAL,
    };
    let mut provider = MarkdownCheckpointProvider::new(
        identity,
        MarkdownProviderLimits {
            input_bytes: 65536,
            output_bytes: 65536,
            retained_bytes: 65536,
        },
    )
    .unwrap();
    provider
        .replace_evidence(
            &[MarkdownCheckpoint {
                source: FragmentContext {
                    identity,
                    source: rope.byte_of_row(first)..rope.len_bytes(),
                    first_source_line: first,
                },
                end_source_line: rope.len_lines(),
                start,
            }],
            Some(MarkdownReferenceUpdate {
                identity,
                hashes,
                complete,
            }),
        )
        .unwrap();
    let resolved = provider
        .resolve(
            rope,
            &MarkdownContextRequest {
                identity,
                allowed_source: rope.byte_of_row(first)..rope.len_bytes(),
                source_rows: rows,
                columns: 0..128,
                requires_references: !hashes.is_empty(),
                limits: FragmentLimits::default(),
            },
        )
        .unwrap();
    (resolved, provider)
}

// traceability: untraced - SCP-09/SCP-10 stale and UTF-8-invalid revealed inputs refuse atomically (EX-386).
// mutant: skip revealed identity and character-boundary validation.
#[test]
fn r1251_revealed_caret_refuses_stale_outside_and_utf8_interior() {
    let text = "intro\n\n# Héllo 中\n\n";
    let rope = editxr_document::DocumentRope::from_bytes(text.as_bytes()).unwrap();
    let (provided, _) = r1251_provided(
        &rope,
        2,
        2..3,
        MarkdownCheckpointStart::BlockBoundary,
        &[],
        true,
    );
    let (request, context) = MarkdownFragmentContext::from_provided(provided).unwrap();
    for (line, col) in [(1, 0), (99, 0), (2, 4), (2, 100)] {
        assert!(matches!(
            r1251_engaged_adapter(&rope, &request, &context, line, col),
            Err(FragmentError::InvalidWindow)
        ));
    }
    for document_change in [true, false] {
        let mut identity = request.identity;
        if document_change {
            identity.document += 1;
        } else {
            identity.revision = identity.revision.next();
        }
        assert!(matches!(
            MarkdownProjection::project_fragment_revealed(
                &rope,
                &request,
                Some(&context),
                Some(RevealedFragmentCaret {
                    identity,
                    source_line: 2,
                    byte_column: 0
                })
            ),
            Err(FragmentError::StaleContext)
        ));
    }
    let line = text.lines().nth(2).unwrap();
    let cold = MarkdownProjection::scan(text);
    for col in 0..=line.len() {
        if line.is_char_boundary(col) {
            let result = r1251_engaged_adapter(&rope, &request, &context, 2, col).unwrap();
            assert_eq!(
                result.items[0].glyphs,
                cold.project_line(2, line, Some(col))
            );
        }
    }
    let empty =
        MarkdownProjection::project_fragment_revealed(&rope, &request, Some(&context), None)
            .unwrap();
    assert_eq!(empty.items[0].glyphs, cold.project_line(2, line, None));
}

// traceability: untraced - SCP-06/SCP-07 provider conversion preserves front matter and off-window references (EX-386).
// mutant: discard complete upstream reference hashes during core conversion.
#[test]
fn r1251_front_matter_and_external_reference_context_match_cold() {
    let reference = MarkdownProjection::fragment_reference_hash("[ref]: /outside").unwrap();
    for (text, first, row, start, hashes) in [
        (
            "---\ntitle: Héllo\n---\n\n# H\n\n",
            0,
            1,
            MarkdownCheckpointStart::DocumentStart,
            vec![],
        ),
        (
            "[ref]: /outside\n\n[x][ref]\n\n",
            2,
            2,
            MarkdownCheckpointStart::BlockBoundary,
            vec![reference],
        ),
        (
            "```rust\n# literal\nx\n```\n\n",
            1,
            1,
            MarkdownCheckpointStart::FencedCode {
                marker: '`',
                length: 3,
            },
            vec![],
        ),
    ] {
        let rope = editxr_document::DocumentRope::from_bytes(text.as_bytes()).unwrap();
        let before = rope.to_bytes();
        let (provided, _) = r1251_provided(&rope, first, row..row + 1, start, &hashes, true);
        let (request, context) = MarkdownFragmentContext::from_provided(provided).unwrap();
        let result = MarkdownProjection::project_fragment(&rope, &request, Some(&context)).unwrap();
        let cold = MarkdownProjection::scan(text);
        assert_eq!(result.items[0].source_line, row);
        assert_eq!(result.items[0].source_byte_start, rope.byte_of_row(row));
        assert_eq!(
            result.items[0].glyphs,
            cold.project_line(row, text.lines().nth(row).unwrap(), None)
        );
        assert_eq!(rope.to_bytes(), before);
    }
}

fn r1252_produced_context(
    rope: &editxr_document::DocumentRope,
    row: usize,
) -> Result<(FragmentRequest, MarkdownFragmentContext), FragmentError> {
    r1252_produced_context_in_turns(rope, row, 8)
}

fn r1252_produced_context_in_turns(
    rope: &editxr_document::DocumentRope,
    row: usize,
    rows_per_turn: usize,
) -> Result<(FragmentRequest, MarkdownFragmentContext), FragmentError> {
    use editxr_projection::fragment::*;
    let identity = FragmentIdentity {
        document: 19,
        revision: editxr_document::BufferRevision::INITIAL,
    };
    let mut provider = MarkdownCheckpointProvider::new(
        identity,
        MarkdownProviderLimits {
            input_bytes: 65536,
            output_bytes: 65536,
            retained_bytes: 65536,
        },
    )?;
    let mut exporter = MarkdownCheckpointProducer::new(
        identity,
        row..row + 1,
        MarkdownProviderLimits {
            input_bytes: 65536,
            output_bytes: 65536,
            retained_bytes: 65536,
        },
    )?;
    while !exporter.progress().complete {
        let progress = exporter.progress();
        let end_row = (progress.next_source_line + rows_per_turn).min(rope.len_lines());
        let end = if end_row == rope.len_lines() {
            rope.len_bytes()
        } else {
            rope.byte_of_row(end_row)
        };
        let next = exporter.advance(rope, identity, progress.next_byte..end, rows_per_turn)?;
        assert!(next.work.visited_rows <= rows_per_turn);
        assert!(next.work.input_bytes <= end - progress.next_byte);
        assert!(next.work.retained_bytes <= 65536);
    }
    exporter.publish(&mut provider)?;
    let resolved = provider.resolve(
        rope,
        &MarkdownContextRequest {
            identity,
            allowed_source: 0..rope.len_bytes(),
            source_rows: row..row + 1,
            columns: 0..128,
            requires_references: true,
            limits: FragmentLimits::default(),
        },
    )?;
    MarkdownFragmentContext::from_provided(resolved)
}

// traceability: untraced - producer must establish deep context without caller guesses (EX-386).
// mutant: omit incremental evidence production and resolve an empty store.
#[test]
fn r1252_incremental_producer_establishes_table_fence_and_far_reference_context() {
    for block in [
        "| a | b |\n|---|---|\n| 中 | e\u{301} |\n\n",
        "```rust\n# literal\n```\n\n",
        "[x][far]\n\n",
    ] {
        let text = format!(
            "{}{}{}",
            "prefix\n\n".repeat(1024),
            block,
            "[far]: /outside\n\n"
        );
        let rope = editxr_document::DocumentRope::from_bytes(text.as_bytes()).unwrap();
        let row = 2048
            + if block.starts_with('|') {
                2
            } else {
                usize::from(block.starts_with('`'))
            };
        let (request, context) = r1252_produced_context(&rope, row).unwrap();
        let result = MarkdownProjection::project_fragment(&rope, &request, Some(&context)).unwrap();
        let cold = MarkdownProjection::scan(&text);
        assert_eq!(result.items[0].source_line, row);
        assert_eq!(result.items[0].source_byte_start, rope.byte_of_row(row));
        assert_eq!(
            result.items[0].source_byte_end,
            rope.byte_of_row(row) + text.lines().nth(row).unwrap().len()
        );
        assert_eq!(
            result.items[0].glyphs,
            cold.project_line(row, text.lines().nth(row).unwrap(), None)
        );
    }
}

// traceability: untraced - producer establishes front-matter-aware context at document origin (EX-386).
// mutant: treat the first document line as an ordinary block boundary.
#[test]
fn r1252_incremental_producer_preserves_document_start_front_matter_state() {
    let text = format!(
        "---\n# literal\n---\n\n{}# Ready\n\n",
        "prefix\n\n".repeat(80)
    );
    let rope = editxr_document::DocumentRope::from_bytes(text.as_bytes()).unwrap();
    let target = 1;
    let (request, context) = r1252_produced_context(&rope, target).unwrap();
    let actual = MarkdownProjection::project_fragment(&rope, &request, Some(&context)).unwrap();
    let cold = MarkdownProjection::scan(&text);
    assert_eq!(actual.items[0].source_line, target);
    assert_eq!(
        actual.items[0].glyphs,
        cold.project_line(target, text.lines().nth(target).unwrap(), None)
    );
}

// traceability: untraced - producer carries fenced-code and front-matter state across 1/2/3/8/128-row turns (EX-386).
// mutant: reset the fenced-code carry at the start of every advance call.
// mutant: reset the front-matter carry at the start of every advance call.
#[test]
fn r1252_producer_carries_fence_and_front_matter_state_across_row_turns() {
    let fenced = format!(
        "intro\n\n```rust\n{}# literal heading\n- literal item\n| a | b |\n```\n\n# Ready\n",
        "let x = 1;\n".repeat(200)
    );
    let front = format!(
        "---\ntitle: x\n# literal\n---\n\n{}# Ready\n\n",
        "prefix\n\n".repeat(40)
    );
    for (text, targets) in [
        (fenced, vec![3_usize, 120, 202, 203, 204, 206, 208]),
        (front, vec![1_usize, 2, 3, 4, 6, 84, 85]),
    ] {
        let rope = editxr_document::DocumentRope::from_bytes(text.as_bytes()).unwrap();
        let cold = MarkdownProjection::scan(&text);
        for rows_per_turn in [1_usize, 2, 3, 8, 128] {
            for &target in &targets {
                let (request, context) =
                    r1252_produced_context_in_turns(&rope, target, rows_per_turn).unwrap();
                let actual =
                    MarkdownProjection::project_fragment(&rope, &request, Some(&context)).unwrap();
                assert_eq!(actual.items[0].source_line, target);
                assert_eq!(
                    actual.items[0].glyphs,
                    cold.project_line(target, text.lines().nth(target).unwrap(), None),
                    "row {target} at {rows_per_turn} rows per turn must match cold projection"
                );
            }
        }
    }
}

// traceability: untraced - producer validates bounded scheduling and honest completeness (EX-386).
// mutant: read outside the admitted window or publish references complete before EOF.
#[test]
fn r1252_incremental_producer_bounds_reads_and_refuses_stale_or_incomplete_evidence() {
    use editxr_projection::fragment::*;
    use std::cell::RefCell;
    struct Recorded<'a> {
        rope: &'a editxr_document::DocumentRope,
        allowed: RefCell<std::ops::Range<usize>>,
        reads: RefCell<Vec<std::ops::Range<usize>>>,
    }
    impl FragmentSource for Recorded<'_> {
        fn len_bytes(&self) -> usize {
            self.rope.len_bytes()
        }
        fn len_lines(&self) -> usize {
            self.rope.len_lines()
        }
        fn byte_of_row(&self, row: usize) -> usize {
            self.rope.byte_of_row(row)
        }
        fn copy_window(&self, range: std::ops::Range<usize>) -> Result<String, FragmentError> {
            let allowed = self.allowed.borrow();
            assert!(range.start >= allowed.start && range.end <= allowed.end);
            self.reads.borrow_mut().push(range.clone());
            self.rope
                .slice_to_string(range)
                .map_err(|_| FragmentError::InvalidWindow)
        }
    }
    let rope =
        editxr_document::DocumentRope::from_bytes(b"[x][far]\n\n[far]: /outside\n\n").unwrap();
    let source = Recorded {
        rope: &rope,
        allowed: RefCell::new(0..0),
        reads: RefCell::new(Vec::new()),
    };
    let identity = FragmentIdentity {
        document: 19,
        revision: editxr_document::BufferRevision::INITIAL,
    };
    let limits = MarkdownProviderLimits {
        input_bytes: 65536,
        output_bytes: 65536,
        retained_bytes: 65536,
    };
    let mut producer = MarkdownCheckpointProducer::new(identity, 0..1, limits).unwrap();
    let stale = FragmentIdentity {
        document: 20,
        ..identity
    };
    assert!(matches!(
        producer.advance(&source, stale, 0..rope.byte_of_row(2), 2),
        Err(FragmentError::StaleContext)
    ));
    assert!(source.reads.borrow().is_empty());
    let unchanged = producer.progress();
    assert!(matches!(
        producer.advance(&source, identity, 1..rope.byte_of_row(2), 2),
        Err(FragmentError::InvalidWindow)
    ));
    assert!(matches!(
        producer.advance(&source, identity, 0..rope.len_bytes(), 0),
        Err(FragmentError::InvalidWindow)
    ));
    assert!(matches!(
        producer.advance(&source, identity, 0..rope.len_bytes(), 129),
        Err(FragmentError::InvalidWindow)
    ));
    assert_eq!(producer.progress().next_byte, unchanged.next_byte);
    assert!(source.reads.borrow().is_empty());
    *source.allowed.borrow_mut() = 0..rope.byte_of_row(2);
    producer
        .advance(&source, identity, source.allowed.borrow().clone(), 2)
        .unwrap();
    let mut store = MarkdownCheckpointProvider::new(identity, limits).unwrap();
    producer.publish(&mut store).unwrap();
    let request = MarkdownContextRequest {
        identity,
        allowed_source: 0..rope.len_bytes(),
        source_rows: 0..1,
        columns: 0..128,
        requires_references: true,
        limits: FragmentLimits::default(),
    };
    assert!(matches!(
        store.resolve(&rope, &request),
        Err(FragmentError::ContextRequired)
    ));
    let start = producer.progress().next_byte;
    *source.allowed.borrow_mut() = start..rope.len_bytes();
    let progress = producer
        .advance(&source, identity, source.allowed.borrow().clone(), 8)
        .unwrap();
    assert!(progress.complete);
    assert!(progress.work.visited_rows <= 8);
    producer.publish(&mut store).unwrap();
    assert!(store.resolve(&rope, &request).is_ok());
    assert!(!source.reads.borrow().is_empty());
}

// traceability: untraced - producer refuses over-capacity lines before reading them (EX-386).
// mutant: copy a complete line before checking its admitted byte bound.
#[test]
fn r1252_incremental_producer_rejects_oversized_line_without_copying_it() {
    use editxr_projection::fragment::*;
    use std::cell::Cell;
    struct CountingSource<'a> {
        rope: &'a editxr_document::DocumentRope,
        reads: Cell<usize>,
    }
    impl FragmentSource for CountingSource<'_> {
        fn len_bytes(&self) -> usize {
            self.rope.len_bytes()
        }
        fn len_lines(&self) -> usize {
            self.rope.len_lines()
        }
        fn byte_of_row(&self, row: usize) -> usize {
            self.rope.byte_of_row(row)
        }
        fn copy_window(&self, range: std::ops::Range<usize>) -> Result<String, FragmentError> {
            self.reads.set(self.reads.get() + 1);
            self.rope
                .slice_to_string(range)
                .map_err(|_| FragmentError::InvalidWindow)
        }
    }
    let text = format!("{}\n", "x".repeat(400));
    let rope = editxr_document::DocumentRope::from_bytes(text.as_bytes()).unwrap();
    let source = CountingSource {
        rope: &rope,
        reads: Cell::new(0),
    };
    let identity = FragmentIdentity {
        document: 19,
        revision: editxr_document::BufferRevision::INITIAL,
    };
    let limits = MarkdownProviderLimits {
        input_bytes: 512,
        output_bytes: 4096,
        retained_bytes: 8192,
    };
    let mut producer = MarkdownCheckpointProducer::new(identity, 0..1, limits).unwrap();
    assert!(matches!(
        producer.advance(&source, identity, 0..rope.len_bytes(), 1),
        Err(FragmentError::InputLimit)
    ));
    assert_eq!(source.reads.get(), 0);
}

// traceability: untraced - producer bounds the reference catalogue at the seam's exact maximum (EX-386).
// mutant: allow an additional distinct reference hash beyond the shared limit.
#[test]
fn r1252_incremental_producer_accepts_limit_and_refuses_limit_plus_one_references() {
    use editxr_projection::fragment::*;
    use std::fmt::Write as _;
    let identity = FragmentIdentity {
        document: 19,
        revision: editxr_document::BufferRevision::INITIAL,
    };
    let limits = MarkdownProviderLimits {
        input_bytes: 65536,
        output_bytes: 65536,
        retained_bytes: 65536,
    };
    for count in [48, 49] {
        let mut definitions = String::new();
        for index in 0..count {
            writeln!(&mut definitions, "[label{index}]: /target{index}").unwrap();
        }
        let text = format!("{definitions}\n[use][label0]\n\n");
        let rope = editxr_document::DocumentRope::from_bytes(text.as_bytes()).unwrap();
        let target = count + 1;
        let mut producer =
            MarkdownCheckpointProducer::new(identity, target..target + 1, limits).unwrap();
        let mut provider = MarkdownCheckpointProvider::new(identity, limits).unwrap();
        let progress = producer.advance(&rope, identity, 0..rope.len_bytes(), 128);
        if count == 48 {
            assert!(progress.unwrap().complete);
            producer.publish(&mut provider).unwrap();
            let resolved = provider
                .resolve(
                    &rope,
                    &MarkdownContextRequest {
                        identity,
                        allowed_source: 0..rope.len_bytes(),
                        source_rows: target..target + 1,
                        columns: 0..128,
                        requires_references: true,
                        limits: FragmentLimits::default(),
                    },
                )
                .unwrap();
            let (request, context) = MarkdownFragmentContext::from_provided(resolved).unwrap();
            let actual =
                MarkdownProjection::project_fragment(&rope, &request, Some(&context)).unwrap();
            let cold = MarkdownProjection::scan(&text);
            assert_eq!(
                actual.items[0].glyphs,
                cold.project_line(target, text.lines().nth(target).unwrap(), None)
            );
        } else {
            assert!(matches!(progress, Err(FragmentError::InputLimit)));
            assert!(matches!(
                producer.publish(&mut provider),
                Err(FragmentError::InputLimit)
            ));
        }
    }
}

// traceability: untraced - MCP-02/MCP-03 preserve table parser carry across caller turns (EX-386).
// mutant: reset the producer's MarkdownScan at the start of every advance call.
#[test]
fn r1252_producer_carries_table_state_between_single_row_turns() {
    use editxr_projection::fragment::*;

    let text = "prefix\n\n| name | value |\n|---|---|\n| 中 | e\u{301} |\n\n";
    let rope = editxr_document::DocumentRope::from_bytes(text.as_bytes()).unwrap();
    let target = 4;
    let identity = FragmentIdentity {
        document: 25,
        revision: editxr_document::BufferRevision::INITIAL,
    };
    let limits = MarkdownProviderLimits {
        input_bytes: 65536,
        output_bytes: 65536,
        retained_bytes: 65536,
    };
    let mut producer =
        MarkdownCheckpointProducer::new(identity, target..target + 1, limits).unwrap();
    for row in 0..rope.len_lines() {
        let start = rope.byte_of_row(row);
        let end = if row + 1 == rope.len_lines() {
            rope.len_bytes()
        } else {
            rope.byte_of_row(row + 1)
        };
        let progress = producer.advance(&rope, identity, start..end, 1).unwrap();
        assert_eq!(progress.next_source_line, row + 1);
        assert_eq!(progress.work.visited_rows, 1);
    }
    let mut provider = MarkdownCheckpointProvider::new(identity, limits).unwrap();
    producer.publish(&mut provider).unwrap();
    let resolved = provider
        .resolve(
            &rope,
            &MarkdownContextRequest {
                identity,
                allowed_source: 0..rope.len_bytes(),
                source_rows: target..target + 1,
                columns: 0..128,
                requires_references: false,
                limits: FragmentLimits::default(),
            },
        )
        .unwrap();
    let (request, context) = MarkdownFragmentContext::from_provided(resolved).unwrap();
    let actual = MarkdownProjection::project_fragment(&rope, &request, Some(&context)).unwrap();
    let cold = MarkdownProjection::scan(text);
    assert_eq!(
        actual.items[0].glyphs,
        cold.project_line(target, text.lines().nth(target).unwrap(), None)
    );
}

// traceability: untraced - MCP-03/MCP-04 preserve reference-catalogue carry across calls (EX-386).
// mutant: discard the parser's accumulated reference hashes between turns.
#[test]
fn r1252_producer_carries_reference_definitions_between_single_row_turns() {
    use editxr_projection::fragment::*;

    let text = "[far]: /outside\n\nA [link][far] here.\n\n";
    let rope = editxr_document::DocumentRope::from_bytes(text.as_bytes()).unwrap();
    let target = 2;
    let identity = FragmentIdentity {
        document: 29,
        revision: editxr_document::BufferRevision::INITIAL,
    };
    let limits = MarkdownProviderLimits {
        input_bytes: 65536,
        output_bytes: 65536,
        retained_bytes: 65536,
    };
    let mut producer =
        MarkdownCheckpointProducer::new(identity, target..target + 1, limits).unwrap();
    for row in 0..rope.len_lines() {
        let start = rope.byte_of_row(row);
        let end = if row + 1 == rope.len_lines() {
            rope.len_bytes()
        } else {
            rope.byte_of_row(row + 1)
        };
        producer.advance(&rope, identity, start..end, 1).unwrap();
    }
    let mut provider = MarkdownCheckpointProvider::new(identity, limits).unwrap();
    producer.publish(&mut provider).unwrap();
    let resolved = provider
        .resolve(
            &rope,
            &MarkdownContextRequest {
                identity,
                allowed_source: 0..rope.len_bytes(),
                source_rows: target..target + 1,
                columns: 0..128,
                requires_references: true,
                limits: FragmentLimits::default(),
            },
        )
        .unwrap();
    let (request, context) = MarkdownFragmentContext::from_provided(resolved).unwrap();
    let actual = MarkdownProjection::project_fragment(&rope, &request, Some(&context)).unwrap();
    let cold = MarkdownProjection::scan(text);
    assert_eq!(
        actual.items[0].glyphs,
        cold.project_line(target, text.lines().nth(target).unwrap(), None)
    );
}

// traceability: untraced - MCP-02 limits each call to its explicit row allowance (EX-386).
// mutant: ignore max_rows while advancing through an otherwise available window.
#[test]
fn r1252_producer_honors_row_allowance_inside_a_larger_window() {
    use editxr_projection::fragment::*;

    let text = "one\ntwo\nthree\nfour\n";
    let rope = editxr_document::DocumentRope::from_bytes(text.as_bytes()).unwrap();
    let identity = FragmentIdentity {
        document: 26,
        revision: editxr_document::BufferRevision::INITIAL,
    };
    let mut producer = MarkdownCheckpointProducer::new(
        identity,
        3..4,
        MarkdownProviderLimits {
            input_bytes: 65536,
            output_bytes: 65536,
            retained_bytes: 65536,
        },
    )
    .unwrap();
    let progress = producer
        .advance(&rope, identity, 0..rope.len_bytes(), 1)
        .unwrap();
    assert_eq!(progress.work.visited_rows, 1);
    assert_eq!(progress.next_source_line, 1);
    assert_eq!(progress.next_byte, rope.byte_of_row(1));
    assert!(!progress.complete);
}

// traceability: untraced - MCP-07 revealed caret and MCP-08 source/revision immutability (EX-386).
// mutant: discard revealed-line/caret information or mutate the source identity while publishing.
#[test]
fn r1252_producer_heading_context_matches_cold_revealed_projection_without_source_changes() {
    use editxr_document::{
        Affinity, AnchorId, AnchorRef, AnchorTable, DocumentState, EditOp, MutationOrigin,
        Transaction, TransactionId, TransactionMetadata,
    };
    use editxr_projection::fragment::*;

    let text = format!("{}# Héllo 中 e\u{301} 👩‍💻\n\n", "prefix\n\n".repeat(300));
    let rope = editxr_document::DocumentRope::from_bytes(text.as_bytes()).unwrap();
    let mut state = DocumentState::new(rope);
    let mut anchors = AnchorTable::new();
    anchors.insert_byte_offset("tail", state.rope().len_bytes());
    state
        .commit(
            &Transaction {
                id: TransactionId("r1252-seed-undo-history".into()),
                origin: MutationOrigin::HumanInput,
                base_revision: state.revision(),
                ops: vec![EditOp::InsertText {
                    at: AnchorRef {
                        anchor_id: AnchorId("tail".into()),
                        affinity: Affinity::After,
                    },
                    text: "x".into(),
                }],
                metadata: TransactionMetadata::default(),
            },
            &mut anchors,
        )
        .unwrap();
    let state_before = state.clone();
    let source_before = state.rope().to_bytes();
    let history_before = state.history().clone();
    let identity = FragmentIdentity {
        document: 27,
        revision: state.revision(),
    };
    let row = 600;
    let limits = MarkdownProviderLimits {
        input_bytes: 65536,
        output_bytes: 65536,
        retained_bytes: 65536,
    };
    let source = state.rope();
    let mut producer = MarkdownCheckpointProducer::new(identity, row..row + 1, limits).unwrap();
    while !producer.progress().complete {
        let progress = producer.progress();
        let end_row = (progress.next_source_line + 8).min(source.len_lines());
        let end = if end_row == source.len_lines() {
            source.len_bytes()
        } else {
            source.byte_of_row(end_row)
        };
        producer
            .advance(source, identity, progress.next_byte..end, 8)
            .unwrap();
    }
    let mut provider = MarkdownCheckpointProvider::new(identity, limits).unwrap();
    producer.publish(&mut provider).unwrap();
    let evidence = provider
        .resolve(
            source,
            &MarkdownContextRequest {
                identity,
                allowed_source: 0..source.len_bytes(),
                source_rows: row..row + 1,
                columns: 0..128,
                requires_references: true,
                limits: FragmentLimits::default(),
            },
        )
        .unwrap();
    let (request, context) = MarkdownFragmentContext::from_provided(evidence).unwrap();
    let actual = r1251_engaged_adapter(source, &request, &context, row, 5).unwrap();
    let cold = MarkdownProjection::scan(&text);
    assert_eq!(actual.items[0].source_line, row);
    assert_eq!(
        actual.items[0].glyphs,
        cold.project_line(row, text.lines().nth(row).unwrap(), Some(5))
    );
    assert_eq!(source.to_bytes(), source_before);
    assert_eq!(request.identity.revision, identity.revision);
    assert_eq!(state.history(), &history_before);
    assert_eq!(state, state_before);
}

// traceability: untraced - MCP-03/MCP-06 capacity refusal is typed and does not publish evidence (EX-386).
// mutant: ignore producer capacity limits and accept an oversized target line.
#[test]
fn r1252_producer_refuses_target_context_that_exceeds_retained_capacity() {
    use editxr_projection::fragment::*;

    let text = format!("{}\n", "|".repeat(128));
    let rope = editxr_document::DocumentRope::from_bytes(text.as_bytes()).unwrap();
    let identity = FragmentIdentity {
        document: 28,
        revision: editxr_document::BufferRevision::INITIAL,
    };
    let limits = MarkdownProviderLimits {
        input_bytes: 512,
        output_bytes: 4096,
        retained_bytes: 8192,
    };
    let mut producer = MarkdownCheckpointProducer::new(identity, 0..1, limits).unwrap();
    assert!(matches!(
        producer.advance(&rope, identity, 0..rope.len_bytes(), 1),
        Err(FragmentError::OutputLimit)
    ));
    let mut provider = MarkdownCheckpointProvider::new(identity, limits).unwrap();
    assert!(matches!(
        producer.publish(&mut provider),
        Err(FragmentError::OutputLimit)
    ));
    let resolved = provider.resolve(
        &rope,
        &MarkdownContextRequest {
            identity,
            allowed_source: 0..rope.len_bytes(),
            source_rows: 0..1,
            columns: 0..128,
            requires_references: false,
            limits: FragmentLimits::default(),
        },
    );
    assert!(matches!(resolved, Err(FragmentError::ContextRequired)));
}
