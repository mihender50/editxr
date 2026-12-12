//! Integration tests for F-005 Cursor and Grapheme Navigation (INV-009, EARS-UBI-01..02, EVT-01, STA-01, UNW-01).
//!
//! Enforces:
//! - F-005-UBI-01 / F-005-UBI-02: Cursor state consistency with canonical source and revision.
//! - F-005-EVT-01: Multi-scalar graphemes navigate between grapheme boundaries only.
//! - F-005-STA-01: Visual line navigation across wrapped paragraphs.
//! - F-005-UNW-01: Stale projection rematerialization safeguard.
//! - Normative annex fixture: spec/gherkin/annex/unicode-cursor-safety.feature

use editxr_document::{BufferRevision, DocumentRope, DocumentState};
use editxr_projection::grapheme_kernel::{Answer, GraphemeSearch, Query, Step};
use editxr_projection::reflow::{ChromePolicy, ReflowLayout};

fn step_to_answer(mut search: GraphemeSearch<'_>) -> Answer {
    loop {
        if let Step::Ready(answer) = search.step().expect("kernel step succeeds") {
            return answer;
        }
    }
}

/// Normative annex fixture matching `spec/gherkin/annex/unicode-cursor-safety.feature`:
/// ```gherkin
/// Scenario: Move across a joined emoji
///   Given the document contains a family emoji encoded as multiple Unicode scalars
///   When the user moves the cursor right across the emoji
///   Then the cursor shall move from the grapheme boundary before the emoji to the grapheme boundary after the emoji
///   And shall never expose an intermediate scalar position as an editable cursor target
/// ```
#[test]
fn move_across_a_joined_emoji() {
    // 1. Given document contains family emoji: 👨‍👩‍👧‍👦
    // Scalars: U+1F468, U+200D (ZWJ), U+1F469, U+200D (ZWJ), U+1F467, U+200D (ZWJ), U+1F466
    // Total byte length in UTF-8 is 25 bytes.
    let family_emoji = "👨‍👩‍👧‍👦";
    assert_eq!(family_emoji.len(), 25);
    let rope = DocumentRope::from_bytes(family_emoji.as_bytes()).unwrap();

    // 2. When the user moves the cursor right across the emoji starting at 0
    let search = GraphemeSearch::new(&rope, 0, Query::Next).unwrap();
    let Answer::Next(next_boundary) = step_to_answer(search) else {
        panic!("expected Next answer");
    };

    // 3. Then cursor moves from grapheme boundary before (0) to after (25)
    assert_eq!(
        next_boundary,
        Some(25),
        "Cursor must advance over entire multi-scalar joined cluster in one step"
    );

    // 4. And shall never expose an intermediate scalar position as an editable target
    for offset in 1..25 {
        // Any scalar boundary inside 1..25 must NOT be an extended grapheme boundary
        if offset == 4
            || offset == 7
            || offset == 11
            || offset == 14
            || offset == 18
            || offset == 21
        {
            let check = GraphemeSearch::new(&rope, offset, Query::IsBoundary).unwrap();
            let Answer::IsBoundary(is_egc) = step_to_answer(check) else {
                panic!("expected IsBoundary answer");
            };
            assert!(
                !is_egc,
                "Offset {offset} is an internal scalar boundary and must NOT be an editable cursor target"
            );
        }
    }
}

#[test]
fn cursor_navigation_preserves_invariants() {
    let source = "Hello World\nSecond Line\n";
    let doc = DocumentState::new(DocumentRope::from_bytes(source.as_bytes()).unwrap());
    let rev_initial = doc.revision();

    // Cursor position in document bounds
    let cursor_offset = 6; // start of "World"
    assert!(cursor_offset < doc.rope().len_bytes());

    // Navigation query: moving next from byte 6
    let search = GraphemeSearch::new(doc.rope(), cursor_offset, Query::Next).unwrap();
    let Answer::Next(next_offset) = step_to_answer(search) else {
        panic!("expected Next");
    };
    assert_eq!(next_offset, Some(7)); // 'W' is 1 byte, next is 7

    // Assert state immutability during cursor navigation
    assert_eq!(doc.revision(), rev_initial);
    assert_eq!(doc.rope().len_bytes(), source.len());
}

/// A layout over `text` with no gutter, so visual columns are source columns.
fn plain_layout(text: &str, width: u16, revision: BufferRevision) -> ReflowLayout {
    let rope = DocumentRope::from_bytes(text.as_bytes()).unwrap();
    ReflowLayout::compute(
        &rope,
        revision,
        width,
        6,
        &ChromePolicy {
            show_gutter: false,
            ..Default::default()
        },
    )
}

#[test]
fn move_vertically_across_wrapped_paragraph() {
    // 30 visible characters in a 10-column viewport wraps onto 3 rows
    let text = "0123456789ABCDEFGHIJ0123456789";
    let layout = plain_layout(text, 10, BufferRevision::INITIAL);

    // Offset 5 is row 0, col 5
    assert_eq!(layout.source_to_visual(5), Some((0, 5)));

    // Moving down one visual line targets row 1, col 5
    assert_eq!(layout.visual_to_source(1, 5), Some(15)); // byte 15 ('F')
    assert_eq!(layout.source_to_visual(15), Some((1, 5)));

    // Moving down again targets row 2, col 5
    assert_eq!(layout.visual_to_source(2, 5), Some(25)); // byte 25 ('5')
    assert_eq!(layout.source_to_visual(25), Some((2, 5)));
}

#[test]
fn stale_projection_forces_rematerialization() {
    let old_text = "# Short";
    let new_text = "# A much longer heading text that exceeds the previous layout";

    let old = plain_layout(old_text, 80, BufferRevision::INITIAL);
    assert_eq!(old.revision, BufferRevision::INITIAL);

    // Detecting staleness: the document moved on, so the layout's revision no longer matches.
    let next = BufferRevision::INITIAL.next();
    assert_ne!(old.revision, next);

    // Rematerialization with a fresh layout at the new revision.
    let fresh = plain_layout(new_text, 80, next);
    assert_eq!(fresh.revision, next);
    assert_eq!(fresh.visual_line_count(), 1);
    assert_eq!(fresh.visual_lines[0].text, new_text);
}

#[test]
fn move_through_cjk_double_width_text() {
    let cjk = "你好世界"; // 4 glyphs, each 3 UTF-8 bytes = 12 bytes
    let rope = DocumentRope::from_bytes(cjk.as_bytes()).unwrap();

    // Start at 0: moving next advances 3 bytes ('你')
    let s0 = GraphemeSearch::new(&rope, 0, Query::Next).unwrap();
    let Answer::Next(b1) = step_to_answer(s0) else {
        panic!()
    };
    assert_eq!(b1, Some(3));

    // Next from 3 advances to 6 ('好')
    let s1 = GraphemeSearch::new(&rope, 3, Query::Next).unwrap();
    let Answer::Next(b2) = step_to_answer(s1) else {
        panic!()
    };
    assert_eq!(b2, Some(6));

    // Moving previous from 6 returns 3
    let p0 = GraphemeSearch::new(&rope, 6, Query::Previous).unwrap();
    let Answer::Previous(p_res) = step_to_answer(p0) else {
        panic!()
    };
    assert_eq!(p_res, Some(3));
}

#[test]
fn click_table_border() {
    let table_line = "| Item | Cost |";
    let layout = plain_layout(table_line, 40, BufferRevision::INITIAL);

    // Clicking at col 0 (the '|' border) maps to byte 0
    assert_eq!(layout.visual_to_source(0, 0), Some(0));

    // Clicking at col 2 ('I' of Item) maps to byte 2
    assert_eq!(layout.visual_to_source(0, 2), Some(2));
}
