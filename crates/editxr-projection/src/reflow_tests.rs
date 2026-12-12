//! Tests for F-031 Terminal Resize and Viewport Reflow.

use editxr_document::{BufferRevision, DocumentRope};

use crate::reflow::{ChromePolicy, ReflowLayout, ResizeCoalescer, UiChromeLevel};

// traceability: untraced - BPF-01/BPF-02 bounded fragment seam migration probe (EX-386).
// mutant: compute a whole-document layout before slicing the requested fragment.
#[test]
fn r1250_requested_fragment_does_not_materialize_the_document_suffix() {
    let source = format!("# Héllo 中\n{}", "unrequested suffix\n".repeat(2048));
    let rope = DocumentRope::from_bytes(source.as_bytes()).unwrap();
    let before = rope.to_bytes();
    let (request, context) = crate::fragment_tests::request(0.."# Héllo 中\n".len());
    let actual = ReflowLayout::compute_fragment(
        &rope,
        &request,
        Some(&context),
        32,
        &ChromePolicy::default(),
        &[],
    )
    .unwrap();
    assert_eq!(
        actual.items.len(),
        1,
        "return only the requested heading row"
    );
    assert_eq!(actual.items[0].text, "# Héllo 中");
    assert_eq!(actual.items[0].source_byte_start, 0);
    assert_eq!(actual.work.visited_rows, 1);
    assert_eq!(actual.work.input_bytes, request.source.len());
    assert_eq!(rope.to_bytes(), before);
}

#[test]
fn reflow_preserves_canonical_source_and_revision() {
    // F-031-UBI-01: Terminal resize and viewport reflow MUST NOT mutate canonical rope or revision.
    let text =
        "# Title\n\nThis is a long paragraph that will be reflowed across multiple widths.\n";
    let rope = DocumentRope::from_bytes(text.as_bytes()).expect("rope");
    let initial_rev = BufferRevision::INITIAL;
    let initial_bytes = rope.to_bytes();
    let policy = ChromePolicy::default();

    // Perform multiple reflow passes at different widths
    for width in [120, 80, 50, 30, 15] {
        let layout = ReflowLayout::compute(&rope, initial_rev, width, 24, &policy);
        assert_eq!(layout.revision, initial_rev);
        // Assert canonical source has not mutated
        assert_eq!(rope.to_bytes(), initial_bytes);
    }
}

#[test]
fn reflow_user_visible_state_consistent_with_revision() {
    // F-031-UBI-02: Visible layout must reflect the current revision and source.
    let text = "Line 1\nLine 2";
    let rope = DocumentRope::from_bytes(text.as_bytes()).expect("rope");
    let rev = BufferRevision::INITIAL;
    let policy = ChromePolicy::default();

    let layout = ReflowLayout::compute(&rope, rev, 80, 24, &policy);
    assert_eq!(layout.revision, rev);
    assert_eq!(layout.visual_lines.len(), 2);
    assert_eq!(layout.visual_lines[0].text, "Line 1");
    assert_eq!(layout.visual_lines[1].text, "Line 2");
}

#[test]
fn reflow_recalculates_viewport_on_terminal_resize() {
    // F-031-EVT-01: Recalculates viewport layout when terminal resizes.
    let text = "The quick brown fox jumps over the lazy dog and runs away.";
    let rope = DocumentRope::from_bytes(text.as_bytes()).expect("rope");
    let rev = BufferRevision::INITIAL;
    let policy = ChromePolicy::default();

    // Large terminal: 1 line
    let large = ReflowLayout::compute(&rope, rev, 100, 30, &policy);
    assert_eq!(large.visual_lines.len(), 1);

    // Narrow terminal: wrapped into multiple lines
    let narrow = ReflowLayout::compute(&rope, rev, 35, 30, &policy);
    assert!(narrow.visual_lines.len() > 1);
    assert_eq!(narrow.terminal_width, 35);
}

#[test]
fn reflow_degrades_ui_chrome_when_width_is_small() {
    // F-031-STA-01: Degrades UI chrome before sacrificing editable content.
    let policy = ChromePolicy::default();

    // Width 100: Full chrome (gutter >= 4 cols)
    assert_eq!(policy.level_for_width(100), UiChromeLevel::Full);
    assert!(policy.gutter_width(100, 10) >= 4);

    // Width 60: Compact chrome (gutter 2 cols, no border padding)
    assert_eq!(policy.level_for_width(60), UiChromeLevel::Compact);
    assert_eq!(policy.gutter_width(60, 10), 2);

    // Width 30: Minimal chrome (gutter 0 cols, 100% editable width)
    assert_eq!(policy.level_for_width(30), UiChromeLevel::Minimal);
    assert_eq!(policy.gutter_width(30, 10), 0);
    assert_eq!(policy.content_width(30, 10), 30);
}

#[test]
fn reflow_coalesces_resize_storm_events() {
    // F-031-UNW-01: Coalesces rapid resize storms to preserve input responsiveness.
    let mut coalescer = ResizeCoalescer::new();

    // Simulate 50 rapid resize events during window dragging
    for i in 1..=50 {
        coalescer.push_resize(80 + (i % 20), 24 + (i % 10));
    }
    assert_eq!(coalescer.coalesced_count(), 50);

    // Single flush returns only the final dimensions
    let final_resize = coalescer.flush_resize();
    assert_eq!(final_resize, Some((80 + (50 % 20), 24)));
    assert_eq!(coalescer.coalesced_count(), 0);
    assert_eq!(coalescer.flush_resize(), None);
}

#[test]
fn scenario_reflow_shrink_paragraph() {
    // Scenario: Shrink paragraph
    let para = "Alpha bravo charlie delta echo foxtrot golf hotel india juliet.";
    let rope = DocumentRope::from_bytes(para.as_bytes()).expect("rope");
    let rev = BufferRevision::INITIAL;
    let policy = ChromePolicy::default();

    let wide = ReflowLayout::compute(&rope, rev, 90, 24, &policy);
    assert_eq!(wide.visual_lines.len(), 1);

    // Shrink to 35 cols
    let narrow = ReflowLayout::compute(&rope, rev, 35, 24, &policy);
    assert!(narrow.visual_lines.len() >= 2);
    // Combined text matches original text without loss
    let joined = narrow
        .visual_lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("");
    assert_eq!(joined, para);
}

#[test]
fn scenario_reflow_grow_terminal() {
    // Scenario: Grow terminal
    let para = "Word1 Word2 Word3 Word4 Word5 Word6 Word7 Word8 Word9 Word10.";
    let rope = DocumentRope::from_bytes(para.as_bytes()).expect("rope");
    let rev = BufferRevision::INITIAL;
    let policy = ChromePolicy::default();

    // Start narrow (25 cols)
    let narrow = ReflowLayout::compute(&rope, rev, 25, 24, &policy);
    let narrow_lines = narrow.visual_lines.len();
    assert!(narrow_lines > 1);

    // Grow terminal to 120 cols
    let wide = ReflowLayout::compute(&rope, rev, 120, 24, &policy);
    assert_eq!(wide.visual_lines.len(), 1);
    assert!(wide.visual_lines.len() < narrow_lines);
}

#[test]
fn scenario_reflow_resize_storm() {
    // Scenario: Resize storm
    let mut coalescer = ResizeCoalescer::new();

    // Send 100 resize events
    for w in 80..180 {
        coalescer.push_resize(w, 40);
    }
    assert_eq!(coalescer.coalesced_count(), 100);

    // Flush delivers exactly the last resize (179, 40)
    let flushed = coalescer.flush_resize();
    assert_eq!(flushed, Some((179, 40)));
}

#[test]
fn scenario_reflow_cursor_preservation() {
    // Scenario: Cursor preservation
    let text = "First line here.\nSecond paragraph with multiple words that wrap nicely.\n";
    let rope = DocumentRope::from_bytes(text.as_bytes()).expect("rope");
    let rev = BufferRevision::INITIAL;
    let policy = ChromePolicy::default();

    // Cursor at source offset 25 (inside second paragraph)
    let target_offset = 25;

    let layout_80 = ReflowLayout::compute(&rope, rev, 80, 24, &policy);
    let pos_80 = layout_80.source_to_visual(target_offset).expect("pos_80");

    let layout_40 = ReflowLayout::compute(&rope, rev, 40, 24, &policy);
    let pos_40 = layout_40.source_to_visual(target_offset).expect("pos_40");

    // Cursor coordinates adapt to reflowed geometry without error
    assert!(pos_80.0 <= pos_40.0); // row might be higher or equal in narrow mode
    assert_eq!(rope.to_bytes(), text.as_bytes(), "source unchanged");
}

#[test]
fn scenario_reflow_input_remains_responsive() {
    // Scenario: Input remains responsive under concurrent resizes
    let mut coalescer = ResizeCoalescer::new();

    // Interleave resizes and keystrokes
    coalescer.push_resize(80, 24);
    coalescer.push_input("a");
    coalescer.push_resize(81, 24);
    coalescer.push_input("b");
    coalescer.push_resize(82, 24);
    coalescer.push_input("c");

    // Inputs can be drained immediately before resize is even flushed
    assert_eq!(coalescer.pop_input(), Some("a".to_string()));
    assert_eq!(coalescer.pop_input(), Some("b".to_string()));
    assert_eq!(coalescer.pop_input(), Some("c".to_string()));
    assert_eq!(coalescer.pop_input(), None);

    // Resize coalescing is preserved
    assert_eq!(coalescer.coalesced_count(), 3);
    assert_eq!(coalescer.flush_resize(), Some((82, 24)));
}

// traceability: F-031-EVT-01 - bi-directional mapping between visual reflow coordinates and source offsets.
#[test]
fn reflow_visual_to_source_bi_directional_mapping() {
    let text = "Line one\nThis is a long second line that will wrap when reflowed into a narrow content width.\nLine three\n";
    let rope = DocumentRope::from_bytes(text.as_bytes()).expect("rope");
    let rev = BufferRevision::INITIAL;
    let policy = ChromePolicy::default();
    let layout = ReflowLayout::compute(&rope, rev, 40, 24, &policy);

    // Must have wrapped lines
    assert!(layout.visual_line_count() > 3);

    // Test bi-directional roundtrip for every character in text
    for (offset, _) in text.char_indices() {
        if let Some((vrow, vcol)) = layout.source_to_visual(offset) {
            let mapped_offset = layout.visual_to_source(vrow, vcol);
            assert_eq!(
                mapped_offset,
                Some(offset),
                "failed roundtrip at offset {offset}"
            );
        }
    }

    // Visual column before content (in gutter) clamps to start of line
    let first_row_start = layout.visual_to_source(0, 0);
    assert_eq!(first_row_start, Some(0));

    // Visual column past line end clamps to line end
    let first_line_end = layout.visual_to_source(0, 100);
    assert_eq!(first_line_end, Some(8)); // "Line one" length is 8
}

// traceability: F-031-EVT-01 - query visual lines count and source-line ranges for wrapped lines.
#[test]
fn reflow_layout_query_helpers() {
    let text = "Short 1\nAlpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike november oscar.\nShort 3\n";
    let rope = DocumentRope::from_bytes(text.as_bytes()).expect("rope");
    let rev = BufferRevision::INITIAL;
    let policy = ChromePolicy::default();
    let layout = ReflowLayout::compute(&rope, rev, 35, 24, &policy);

    assert_eq!(layout.source_line_for_visual_row(0), Some(0));
    let row_range_line1 = layout.visual_rows_for_source_line(1);
    assert!(
        row_range_line1.len() > 1,
        "source line 1 should wrap into multiple visual rows"
    );
    for r in row_range_line1.clone() {
        assert_eq!(layout.source_line_for_visual_row(r), Some(1));
    }
    assert_eq!(layout.visual_line_count(), layout.visual_lines.len());
}

// traceability: F-031-STA-01 - chrome policy toggling gutter dynamically adjusts content width.
#[test]
fn reflow_chrome_policy_gutter_toggle() {
    let mut policy = ChromePolicy::default();
    assert!(policy.gutter_width(80, 10) > 0);
    let content_with_gutter = policy.content_width(80, 10);

    policy.show_gutter = false;
    assert_eq!(policy.gutter_width(80, 10), 0);
    let content_without_gutter = policy.content_width(80, 10);
    assert!(content_without_gutter > content_with_gutter);
}

// traceability: F-031-UBI-01 - ReflowLayout source_to_visual and visual_to_source round-trip with multibyte (é, CJK, emoji).
#[test]
fn reflow_multibyte_source_visual_round_trip() {
    let text = "café 中文 🦀!\n";
    let rope = DocumentRope::from_bytes(text.as_bytes()).expect("rope");
    let rev = BufferRevision::INITIAL;
    let policy = ChromePolicy {
        show_gutter: false,
        ..Default::default()
    };
    let layout = ReflowLayout::compute(&rope, rev, 40, 10, &policy);

    let test_offsets = [
        0,  // 'c' (1 byte, 1 column)
        1,  // 'a' (1 byte, 1 column)
        2,  // 'f' (1 byte, 1 column)
        3,  // 'é' (2 bytes, 1 column)
        5,  // ' ' (1 byte, 1 column)
        6,  // '中' (3 bytes, 2 columns)
        9,  // '文' (3 bytes, 2 columns)
        12, // ' ' (1 byte, 1 column)
        13, // '🦀' (4 bytes, 2 columns)
        17, // '!' (1 byte, 1 column)
        18, // '\n' (1 byte, 1 column)
    ];

    for &offset in &test_offsets {
        let (vrow, vcol) = layout
            .source_to_visual(offset)
            .unwrap_or_else(|| panic!("source_to_visual failed for offset {offset}"));
        let back = layout
            .visual_to_source(vrow, vcol)
            .unwrap_or_else(|| panic!("visual_to_source failed for ({vrow}, {vcol})"));
        assert_eq!(
            back, offset,
            "round-trip mismatch for offset {offset}: got visual ({vrow}, {vcol}) which mapped back to {back}"
        );
    }

    // Verify all char indices round-trip
    for (offset, _) in text.char_indices() {
        let (vrow, vcol) = layout
            .source_to_visual(offset)
            .unwrap_or_else(|| panic!("source_to_visual failed for offset {offset}"));
        let back = layout
            .visual_to_source(vrow, vcol)
            .unwrap_or_else(|| panic!("visual_to_source failed for ({vrow}, {vcol})"));
        assert_eq!(back, offset, "round-trip mismatch for char index {offset}");

        let (sp_row, sp_col) = layout
            .source_point_to_visual(0, offset)
            .unwrap_or_else(|| panic!("source_point_to_visual failed for offset {offset}"));
        assert_eq!((sp_row, sp_col), (vrow, vcol));
        let (back_line, back_col) = layout
            .visual_to_source_point(sp_row, sp_col)
            .unwrap_or_else(|| panic!("visual_to_source_point failed for ({sp_row}, {sp_col})"));
        assert_eq!(back_line, 0);
        assert_eq!(back_col, offset);
    }
}

// traceability: F-031-STA-01 - the default chrome thresholds are pinned at their boundaries.
#[test]
fn reflow_chrome_policy_default_boundaries_are_pinned() {
    let policy = ChromePolicy::default();
    assert_eq!(policy.level_for_width(39), UiChromeLevel::Minimal);
    assert_eq!(policy.level_for_width(40), UiChromeLevel::Compact);
    assert_eq!(policy.level_for_width(79), UiChromeLevel::Compact);
    assert_eq!(policy.level_for_width(80), UiChromeLevel::Full);
}

/// Source <-> visual mapping on the degenerate documents: empty and newline-only.
#[test]
fn edge_cases() {
    let policy = ChromePolicy {
        show_gutter: false,
        ..ChromePolicy::default()
    };
    let empty = DocumentRope::from_bytes(b"").unwrap();
    let layout = ReflowLayout::compute(&empty, BufferRevision::INITIAL, 80, 24, &policy);
    assert_eq!(layout.source_to_visual(0), Some((0, 0)));
    assert_eq!(layout.visual_to_source(0, 0), Some(0));

    let newlines = DocumentRope::from_bytes(b"\n\n").unwrap();
    let layout = ReflowLayout::compute(&newlines, BufferRevision::INITIAL, 80, 24, &policy);
    assert_eq!(layout.source_to_visual(0), Some((0, 0)));
    assert_eq!(layout.source_to_visual(1), Some((1, 0)));
    assert_eq!(layout.source_to_visual(2), Some((2, 0)));
}

/// F-003-UBI-02: a layout carries the revision it was computed for, so a newer
/// document revision is detectable as stale and forces a recompute.
#[test]
fn f003_ubi_02_revision_invalidation() {
    let policy = ChromePolicy::default();
    let v1 = DocumentRope::from_bytes(b"# Hello\n").unwrap();
    let layout_v1 = ReflowLayout::compute(&v1, BufferRevision::INITIAL, 80, 24, &policy);
    assert_eq!(layout_v1.revision, BufferRevision::INITIAL);

    let next = BufferRevision::INITIAL.next();
    assert_ne!(
        layout_v1.revision, next,
        "the old layout is stale at the new revision"
    );

    let v2 = DocumentRope::from_bytes(b"# Hello World\n").unwrap();
    let layout_v2 = ReflowLayout::compute(&v2, next, 80, 24, &policy);
    assert_eq!(layout_v2.revision, next);
    assert_ne!(
        layout_v1.visual_lines[0].text,
        layout_v2.visual_lines[0].text
    );
}

// traceability: F-031-FAIL-01 - a degenerate terminal (zero or one column or row) never panics and never loses source text.
// mutant: content_width drops the `.min(terminal_width)` clamp; the wrap limit floor is raised from 1 to 2.
#[test]
fn f031_degenerate_terminal_sizes_keep_every_source_byte() {
    let text = "alpha beta gamma\n\ndelta";
    let rope = DocumentRope::from_bytes(text.as_bytes()).expect("rope");
    let rev = BufferRevision::INITIAL;
    let policy = ChromePolicy::default();
    for (w, h) in [(0u16, 0u16), (0, 24), (1, 1), (1, 24), (2, 0)] {
        let layout = ReflowLayout::compute(&rope, rev, w, h, &policy);
        assert_eq!(layout.revision, rev);
        let joined: String = layout
            .visual_lines
            .iter()
            .map(|l| l.text.replace(' ', ""))
            .collect();
        for word in ["alpha", "beta", "gamma", "delta"] {
            for ch in word.chars() {
                assert!(joined.contains(ch), "{w}x{h}: lost {ch:?} of {word}");
            }
        }
        assert!(layout.visual_line_count() >= 3, "{w}x{h}");
        // ASCII text: no visual line is wider than the terminal (a zero-column terminal is
        // treated as one column).
        let bound = usize::from(w).max(1);
        for line in &layout.visual_lines {
            assert!(
                line.text.trim_end_matches('\n').chars().count() <= bound,
                "{w}x{h}: {:?} wider than {bound}",
                line.text
            );
        }
    }
}
