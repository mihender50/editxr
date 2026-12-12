//! F-003 / F-006 projection fixtures on the core path (ADR-040 stage 2(d), #442).
//!
//! These tests used to run against `editxr-projection::ProjectionMap` and
//! `viewport::materialize_viewport`, a second projection stack the shipped
//! editor never called. They now run against the path the editor does use:
//! `MarkdownProjection::project_line` and the caret mapping functions beside
//! it, so a defect in the retained path fails them. Test names are unchanged
//! so `spec/traceability/features.yaml` keeps pointing at the same behaviour.

use editxr_core::markdown_projection::{
    caret_screen_col, normalise_source_col, source_col_at, MarkdownProjection, ProjectedGlyph,
};
use editxr_document::{
    Affinity, DocumentRope, DocumentState, SelectionDirection, SelectionEndpoint, SelectionSnapshot,
};

/// Projects one source line the way the renderer does when the caret is elsewhere.
fn unfocused(line: &str) -> Vec<ProjectedGlyph> {
    MarkdownProjection::scan(&format!("{line}\n")).project_line(0, line, None)
}

/// Projects one source line with the caret engaged on it (markers revealed).
fn focused(line: &str) -> Vec<ProjectedGlyph> {
    MarkdownProjection::scan(&format!("{line}\n")).project_line(0, line, Some(0))
}

fn text(glyphs: &[ProjectedGlyph]) -> String {
    glyphs.iter().map(|g| g.ch).collect()
}

#[test]
fn render_headings_hide_markers_unfocused() {
    let source = "# Hello World";
    let glyphs = unfocused(source);
    let visible = text(&glyphs);
    assert_eq!(visible, "Hello World");
    assert!(!visible.starts_with("# "));
    assert_eq!(
        glyphs[0].source_col, 2,
        "the first drawn glyph is source byte 2"
    );
    assert_eq!(source, "# Hello World", "projection never edits the source");
}

#[test]
fn focus_heading_reveals_source_delimiters() {
    let glyphs = focused("# Hello World");
    let visible = text(&glyphs);
    assert_eq!(visible, "# Hello World");
    assert!(visible.starts_with("# "));
}

#[test]
fn render_emphasis_and_links_projection() {
    let glyphs = unfocused("**bold** and [EditXR](https://example.com)");
    assert_eq!(text(&glyphs), "bold and EditXR");
}

#[test]
fn source_faithful_fallback_on_unsafe_projection() {
    let glyphs = unfocused("# Broken **unclosed");
    let visible = text(&glyphs);
    assert_eq!(visible, "Broken **unclosed");
    assert!(visible.contains("**unclosed"));
}

#[test]
fn projection_source_round_trip() {
    let glyphs = unfocused("# Title");
    assert!(!glyphs.is_empty());
    for screen_col in 0..glyphs.len() {
        let byte = source_col_at(&glyphs, screen_col);
        assert_eq!(
            caret_screen_col(&glyphs, byte),
            screen_col,
            "screen column {screen_col} -> source byte {byte} must come back to the same column"
        );
    }
}

#[test]
fn forward_mapping_resolves_visible_graphemes() {
    let glyphs = unfocused("ABC DEF");
    assert_eq!(caret_screen_col(&glyphs, 0), 0);
    assert_eq!(caret_screen_col(&glyphs, 4), 4);
    assert_eq!(
        caret_screen_col(&glyphs, 7),
        7,
        "end of line sits one past the last glyph"
    );
}

#[test]
fn forward_mapping_handles_hidden_syntax() {
    let glyphs = unfocused("# Heading");
    assert_eq!(caret_screen_col(&glyphs, 2), 0);
    assert_eq!(caret_screen_col(&glyphs, 3), 1);
}

#[test]
fn reverse_mapping_resolves_to_source_bytes() {
    let glyphs = unfocused("# Heading");
    assert_eq!(source_col_at(&glyphs, 0), 2);
}

#[test]
fn negative_inv008_projection_mutation_isolation() {
    let raw_source = "# Title\n\n**bold** and [Link](https://example.com)\n";
    let state = DocumentState::new(DocumentRope::from_bytes(raw_source.as_bytes()).unwrap());
    let initial_bytes = state.rope().to_bytes();
    let initial_rev = state.revision();

    // Unfocused projection of every line.
    let projection = MarkdownProjection::scan(raw_source);
    let mut drawn = 0usize;
    for (index, line) in raw_source.lines().enumerate() {
        drawn += projection.project_line(index, line, None).len();
    }
    assert!(drawn > 0, "the projection must draw glyphs");

    assert_eq!(
        state.rope().to_bytes(),
        initial_bytes,
        "projection must never mutate canonical rope bytes"
    );
    assert_eq!(
        state.revision(),
        initial_rev,
        "projection must never change the buffer revision"
    );
    assert_eq!(state.rope().len_bytes(), raw_source.len());
    assert_eq!(
        state.rope().to_bytes(),
        raw_source.as_bytes(),
        "save output must match the raw canonical bytes including hidden syntax"
    );
}

#[test]
fn negative_inv008_edit_at_unfocused_delimiter_boundary() {
    let glyphs = unfocused("# Hello");
    // Visual col 0 is the visible 'H' (source byte 2): an edit there lands at 2, never at 0.
    assert_eq!(
        source_col_at(&glyphs, 0),
        2,
        "visual col 0 must resolve to byte 2, never the delimiter byte 0"
    );
    // A caret on a delimiter byte is drawn at the first visible glyph.
    assert_eq!(caret_screen_col(&glyphs, 0), 0);
    assert_eq!(caret_screen_col(&glyphs, 1), 0);
    assert_eq!(caret_screen_col(&glyphs, 2), 0);
    // And a caret that sits inside hidden syntax is normalised out of it, not past it.
    assert_eq!(normalise_source_col(&glyphs, 0, "# Hello".len()), 2);
    assert_eq!(normalise_source_col(&glyphs, 1, "# Hello".len()), 2);
}

#[test]
fn negative_zvc_zero_distinct_visual_columns_heading() {
    let glyphs = unfocused("# Hello World");
    assert_eq!(text(&glyphs), "Hello World");
    let h = glyphs.iter().position(|g| g.ch == 'H').expect("H drawn");
    assert_eq!(
        h, 0,
        "glyph 'H' must be at visual column 0 (no ghost columns for '# ')"
    );
    assert_eq!(glyphs.len(), 11);
}

#[test]
fn negative_zvc_hidden_link_url_no_premature_wrap() {
    // 8 visible columns, 46 raw bytes: the hidden URL must not count towards width.
    let glyphs = unfocused("A [Link](https://very-long-url-address.com) B");
    assert_eq!(text(&glyphs), "A Link B");
    let columns: usize = glyphs.iter().map(|g| usize::from(g.columns)).sum();
    assert_eq!(columns, 8);
    assert!(
        columns <= 15,
        "the line fits a 15-column viewport without wrapping"
    );
}

/// F-006-EVT-01: a selection that crosses hidden emphasis markers keeps a
/// deterministic source mapping, in both copy modes.
#[test]
fn select_across_hidden_emphasis_markers() {
    let raw_source = "prefix **bold text** suffix";
    let glyphs = unfocused(raw_source);
    assert_eq!(text(&glyphs), "prefix bold text suffix");

    let start_byte = source_col_at(&glyphs, 6);
    let end_byte = source_col_at(&glyphs, 17);
    assert_eq!(start_byte, 6);
    assert_eq!(end_byte, 21);

    let snapshot = SelectionSnapshot {
        anchor: SelectionEndpoint {
            byte_offset: start_byte,
            affinity: Affinity::Before,
        },
        active: SelectionEndpoint {
            byte_offset: end_byte,
            affinity: Affinity::After,
        },
        direction: SelectionDirection::Forward,
    };
    editxr_document::validate_snapshot(&snapshot, raw_source.len(), |offset| {
        raw_source.is_char_boundary(offset)
    })
    .expect("valid snapshot");

    // Source copy mode extracts verbatim Markdown including hidden syntax.
    let raw_selection = &raw_source[start_byte..end_byte];
    assert_eq!(raw_selection, " **bold text** ");

    // Projected copy mode keeps only the bytes some drawn glyph stands for.
    let projected: String = raw_selection
        .char_indices()
        .filter(|(index, _)| glyphs.iter().any(|g| g.source_col == start_byte + index))
        .map(|(_, ch)| ch)
        .collect();
    assert_eq!(projected, " bold text ");
}

#[test]
fn navigate_hidden_markdown_delimiters() {
    let glyphs = unfocused("# Title");
    // Visual col 0 resolves to byte 2 ('T'), skipping the hidden "# ".
    assert_eq!(source_col_at(&glyphs, 0), 2);
    // Forward mapping of byte 2 resolves to visual col 0.
    assert_eq!(caret_screen_col(&glyphs, 2), 0);
}
