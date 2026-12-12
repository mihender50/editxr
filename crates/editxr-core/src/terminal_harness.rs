//! Terminal harness and frame rendering (spec §11.4, §12, §32.3).
//!
//! Provides headless frame rendering from [`EditorState`] for golden frame comparison,
//! terminal capability degradation, and visual verification.

use crate::frame::{AmbiguousWidth, CapabilitySet, Cell, CellPosition, CellTarget, Frame};
use crate::state::EditorState;
use editxr_projection::UnicodeSegmentation;

/// A terminal capability token (spec §32.3, EARS-DLT-015).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capability {
    /// 24-bit direct color support.
    Truecolor,
    /// Terminal mouse tracking events.
    Mouse,
    /// OSC 52 terminal clipboard integration.
    Osc52,
    /// Unicode box-drawing glyphs (e.g. `│`, `─`).
    UnicodeBoxDrawing,
    /// Kitty OSC 66 text sizing protocol.
    Osc66,
}

impl Capability {
    /// Returns the canonical string representation of the capability.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Truecolor => "truecolor",
            Self::Mouse => "mouse",
            Self::Osc52 => "osc52",
            Self::UnicodeBoxDrawing => "unicode-box-drawing",
            Self::Osc66 => "osc66",
        }
    }
}

/// Determines if a character is a zero-width formatter, combining mark, or control code.
fn char_is_zero_width(c: char) -> bool {
    matches!(c,
        '\u{0000}'..='\u{001F}'
        | '\u{007F}'..='\u{009F}'
        | '\u{0300}'..='\u{036F}'
        | '\u{1DC0}'..='\u{1DFF}'
        | '\u{200B}'..='\u{200F}'
        | '\u{2028}' | '\u{2029}'
        | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{206F}'
        | '\u{FE00}'..='\u{FE0F}'
        | '\u{FEFF}'
        | '\u{E0100}'..='\u{E01EF}'
    )
}

/// Determines if a character belongs to CJK or East Asian Fullwidth blocks.
fn char_is_cjk(c: char) -> bool {
    matches!(c,
        '\u{1100}'..='\u{115F}'
        | '\u{2E80}'..='\u{A4CF}'
        | '\u{AC00}'..='\u{D7A3}'
        | '\u{F900}'..='\u{FAFF}'
        | '\u{FE10}'..='\u{FE19}'
        | '\u{FE30}'..='\u{FE6F}'
        | '\u{FF01}'..='\u{FF60}'
        | '\u{FFE0}'..='\u{FFE6}'
        | '\u{20000}'..='\u{2FA1F}'
        | '\u{30000}'..='\u{3134F}'
    )
}

/// Determines if a character is an emoji, regional indicator, or wide symbol.
fn char_is_emoji_or_wide(c: char) -> bool {
    matches!(c,
        '\u{1F1E6}'..='\u{1F1FF}'
        | '\u{1F300}'..='\u{1F5FF}'
        | '\u{1F600}'..='\u{1F64F}'
        | '\u{1F680}'..='\u{1F6FF}'
        | '\u{1F700}'..='\u{1F77F}'
        | '\u{1F780}'..='\u{1F7FF}'
        | '\u{1F800}'..='\u{1F8FF}'
        | '\u{1F900}'..='\u{1F9FF}'
        | '\u{1FA00}'..='\u{1FA6F}'
        | '\u{1FA70}'..='\u{1FAFF}'
        | '\u{2600}'..='\u{26FF}'
        | '\u{2700}'..='\u{27BF}'
    )
}

/// Determines if a character has East Asian Ambiguous width.
fn char_is_ambiguous(c: char) -> bool {
    matches!(c,
        '\u{00A1}' | '\u{00A4}' | '\u{00A7}' | '\u{00A8}' | '\u{00AA}'
        | '\u{00AD}'..='\u{00AE}'
        | '\u{00B0}'..='\u{00B4}'
        | '\u{00B6}'..='\u{00BA}'
        | '\u{00BC}'..='\u{00BF}'
        | '\u{00C6}' | '\u{00D0}' | '\u{00D7}' | '\u{00D8}'
        | '\u{00DE}'..='\u{00E1}'
        | '\u{00E6}' | '\u{00E8}'..='\u{00EA}' | '\u{00EC}'
        | '\u{00F0}' | '\u{00F2}'..='\u{00F3}' | '\u{00F7}'..='\u{00FA}' | '\u{00FC}' | '\u{00FE}'
        | '\u{0101}' | '\u{0111}' | '\u{0113}' | '\u{011B}' | '\u{0126}'..='\u{0127}'
        | '\u{012B}' | '\u{0131}'..='\u{0133}' | '\u{0138}' | '\u{013F}'..='\u{0142}'
        | '\u{0144}' | '\u{0148}'..='\u{014B}' | '\u{014D}' | '\u{0152}'..='\u{0153}'
        | '\u{0166}'..='\u{0167}' | '\u{016B}' | '\u{01CE}' | '\u{01D0}' | '\u{01D2}'
        | '\u{01D4}' | '\u{01D6}' | '\u{01D8}' | '\u{01DA}' | '\u{01DC}'
        | '\u{0251}' | '\u{0261}' | '\u{02C4}' | '\u{02C7}' | '\u{02C9}'..='\u{02CB}'
        | '\u{02CD}' | '\u{02D0}' | '\u{02D8}'..='\u{02DB}' | '\u{02DD}' | '\u{02DF}'
        | '\u{0391}'..='\u{03A9}'
        | '\u{03B1}'..='\u{03C9}'
        | '\u{0400}'..='\u{04FF}'
        | '\u{2010}' | '\u{2013}'..='\u{2016}' | '\u{2018}'..='\u{2019}' | '\u{201C}'..='\u{201D}'
        | '\u{2020}'..='\u{2022}' | '\u{2024}'..='\u{2027}' | '\u{2030}' | '\u{2032}'..='\u{2033}'
        | '\u{2035}' | '\u{203B}' | '\u{203E}' | '\u{2074}' | '\u{207F}'
        | '\u{2081}'..='\u{2084}' | '\u{2103}' | '\u{2105}' | '\u{2109}' | '\u{2113}'
        | '\u{2116}' | '\u{2121}'..='\u{2122}' | '\u{2126}' | '\u{212B}'
        | '\u{2153}'..='\u{2154}' | '\u{215B}'..='\u{215E}'
        | '\u{2160}'..='\u{216B}' | '\u{2170}'..='\u{2179}' | '\u{2189}'
        | '\u{2190}'..='\u{2199}' | '\u{21B8}'..='\u{21B9}' | '\u{21D2}' | '\u{21D4}' | '\u{21E7}'
        | '\u{2200}' | '\u{2202}'..='\u{2203}' | '\u{2207}'..='\u{2208}' | '\u{220B}'
        | '\u{220F}' | '\u{2211}' | '\u{2215}' | '\u{221A}' | '\u{221D}'..='\u{2220}'
        | '\u{2223}' | '\u{2225}' | '\u{2227}'..='\u{222C}' | '\u{222E}'
        | '\u{2234}'..='\u{2237}' | '\u{223C}'..='\u{223D}' | '\u{2248}' | '\u{224C}'
        | '\u{2252}' | '\u{2260}'..='\u{2261}' | '\u{2264}'..='\u{2267}' | '\u{226A}'..='\u{226B}'
        | '\u{226E}'..='\u{226F}' | '\u{2282}'..='\u{2283}' | '\u{2286}'..='\u{2287}'
        | '\u{2295}' | '\u{2299}' | '\u{22A5}' | '\u{22BF}'
        | '\u{2312}' | '\u{2460}'..='\u{24E9}' | '\u{24EB}'..='\u{24FF}'
        | '\u{2500}'..='\u{257F}'
        | '\u{2580}'..='\u{259F}'
        | '\u{25A0}'..='\u{25FF}'
    )
}

/// Computes the terminal column display width of an extended grapheme cluster.
#[must_use]
pub fn grapheme_width(g: &str, policy: AmbiguousWidth) -> u8 {
    if g.is_empty() {
        return 0;
    }
    let has_vs16 = g.contains('\u{FE0F}');
    let mut has_cjk = false;
    let mut has_emoji = false;
    let mut has_ambiguous = false;
    let mut all_zero_width = true;

    for c in g.chars() {
        if char_is_zero_width(c) {
            continue;
        }
        all_zero_width = false;
        if char_is_cjk(c) {
            has_cjk = true;
        }
        if char_is_emoji_or_wide(c) {
            has_emoji = true;
        }
        if char_is_ambiguous(c) {
            has_ambiguous = true;
        }
    }

    if all_zero_width {
        return 0;
    }
    if has_cjk || has_emoji || (has_vs16 && !g.is_ascii()) {
        return 2;
    }
    if has_ambiguous {
        return match policy {
            AmbiguousWidth::Narrow => 1,
            AmbiguousWidth::Wide => 2,
        };
    }
    1
}

/// Renders the current state into a frame under the default `AmbiguousWidth::Narrow` policy.
#[must_use]
pub fn render_frame(state: &EditorState, capabilities: &[Capability]) -> Frame {
    render_frame_with_policy(state, capabilities, AmbiguousWidth::Narrow)
}

fn render_content_rows(frame: &mut Frame, state: &EditorState, width_policy: AmbiguousWidth) {
    let cols = state.terminal.columns;
    let rows = state.terminal.rows;
    let rope = state.document.rope();
    let doc_lines = rope.len_lines();
    let content_rows = rows.saturating_sub(1);

    for r in 0..content_rows {
        let doc_row = state.terminal.scroll_offset + r as usize;
        if doc_row < doc_lines {
            if let Some(line_str) = rope.line_to_string(doc_row) {
                let clean_line = line_str.trim_end_matches(['\r', '\n']);
                let mut c: u16 = 0;
                for cluster in clean_line.graphemes(true) {
                    if c >= cols {
                        break;
                    }
                    let w = grapheme_width(cluster, width_policy);
                    if w == 0 {
                        continue;
                    }
                    if w == 1 {
                        let _ = frame
                            .set_cell(CellPosition { row: r, col: c }, Cell::source(cluster, 1));
                        c = c.saturating_add(1);
                    } else if c + 1 < cols {
                        let _ = frame
                            .set_cell(CellPosition { row: r, col: c }, Cell::source(cluster, 2));
                        let mut continuation = Cell::blank();
                        continuation.width = 0;
                        let _ = frame.set_cell(CellPosition { row: r, col: c + 1 }, continuation);
                        c = c.saturating_add(2);
                    } else {
                        break;
                    }
                }
            }
        }
    }
}

/// Renders the current state into a frame with an explicit `AmbiguousWidth` policy.
#[must_use]
pub fn render_frame_with_policy(
    state: &EditorState,
    capabilities: &[Capability],
    width_policy: AmbiguousWidth,
) -> Frame {
    let cols = state.terminal.columns;
    let rows = state.terminal.rows;
    let mut frame = Frame::blank(cols, rows, width_policy);
    let cap_set = CapabilitySet::from_tokens(capabilities.iter().map(|c| c.as_str()));
    frame.set_capabilities(cap_set);

    if cols == 0 || rows == 0 {
        return frame;
    }

    // Set cursor on frame
    let cursor_row = u16::try_from(state.terminal.cursor_row)
        .unwrap_or(u16::MAX)
        .min(rows.saturating_sub(1));
    let cursor_col = u16::try_from(state.terminal.cursor_col)
        .unwrap_or(u16::MAX)
        .min(cols.saturating_sub(1));
    frame.set_cursor(Some(CellPosition {
        row: cursor_row,
        col: cursor_col,
    }));

    let has_box = capabilities.contains(&Capability::UnicodeBoxDrawing);
    let border_glyph = if has_box { "│" } else { "|" };

    render_content_rows(&mut frame, state, width_policy);

    // Status / divider line on the bottom row
    let last_r = rows - 1;
    for c in 0..cols {
        let mut cell = Cell::source(border_glyph, 1);
        cell.target = CellTarget::Synthetic;
        let _ = frame.set_cell(
            CellPosition {
                row: last_r,
                col: c,
            },
            cell,
        );
    }

    // Compact git status on bottom status line (F-016)
    let compact_git = state.git.compact_status(state.document.is_clean());
    if !compact_git.is_empty() {
        let start_col = 2;
        let mut buf = [0u8; 4];
        for (i, ch) in compact_git.chars().enumerate() {
            let col = u16::try_from(start_col + i).unwrap_or(u16::MAX);
            if col < cols {
                let mut cell = Cell::source(ch.encode_utf8(&mut buf), 1);
                cell.target = CellTarget::Synthetic;
                let _ = frame.set_cell(CellPosition { row: last_r, col }, cell);
            }
        }
    }

    frame
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn diff_capability_pair(a: &Frame, b: &Frame) {
        assert_eq!(a.width(), b.width());
        assert_eq!(a.height(), b.height());
        for pos in a.positions() {
            let ca = a.cell(pos).unwrap();
            let cb = b.cell(pos).unwrap();
            if matches!(ca.target, CellTarget::Source) {
                assert_eq!(ca.glyph, cb.glyph);
                assert_eq!(ca.target, cb.target);
            }
        }
    }

    pub fn assert_discriminating_classification(frame: &Frame) {
        let mut src = 0;
        let mut syn = 0;
        let mut pad = 0;
        for pos in frame.positions() {
            match frame.cell(pos).unwrap().target {
                CellTarget::Source => src += 1,
                CellTarget::Synthetic => syn += 1,
                CellTarget::Padding => pad += 1,
            }
        }
        assert!(src > 0, "must have source cells");
        assert!(syn > 0, "must have synthetic cells");
        assert!(pad > 0, "must have padding cells");
    }

    #[test]
    fn dlt_015_capabilities_enumeration_is_exhaustive_and_closed() {
        let caps = [
            Capability::Truecolor,
            Capability::Mouse,
            Capability::Osc52,
            Capability::UnicodeBoxDrawing,
            Capability::Osc66,
        ];
        assert_eq!(caps.len(), 5);
        assert_eq!(Capability::Truecolor.as_str(), "truecolor");
        assert_eq!(Capability::Mouse.as_str(), "mouse");
        assert_eq!(Capability::Osc52.as_str(), "osc52");
        assert_eq!(
            Capability::UnicodeBoxDrawing.as_str(),
            "unicode-box-drawing"
        );
        assert_eq!(Capability::Osc66.as_str(), "osc66");

        let cap_set = CapabilitySet::from_tokens(caps.iter().map(|c| c.as_str()));
        assert_eq!(cap_set.tokens().count(), 5);
    }

    // traceability: untraced - capability degradation check for box drawing vs ascii border
    #[test]
    fn dlt_016_diff_capability_pair_validation() {
        let mut state = EditorState::default();
        state.terminal.columns = 20;
        state.terminal.rows = 10;
        let text = "Hello\nWorld\n";
        state.document = editxr_document::DocumentState::new(
            editxr_document::DocumentRope::from_bytes(text.as_bytes()).unwrap(),
        );

        let frame_rich = render_frame(&state, &[Capability::UnicodeBoxDrawing]);
        let frame_poor = render_frame(&state, &[]);

        // Source cells must match between pairs
        diff_capability_pair(&frame_rich, &frame_poor);

        // Synthetic status border cells must degrade from Unicode box to ASCII
        let rich_border = frame_rich.cell(CellPosition { row: 9, col: 0 }).unwrap();
        let poor_border = frame_poor.cell(CellPosition { row: 9, col: 0 }).unwrap();
        assert_eq!(rich_border.glyph, "│");
        assert_eq!(poor_border.glyph, "|");
        assert_eq!(rich_border.target, CellTarget::Synthetic);
        assert_eq!(poor_border.target, CellTarget::Synthetic);
    }

    // traceability: untraced - verification of frame cell target classification (Source, Synthetic, Padding)
    #[test]
    fn assert_discriminating_classification_works() {
        let mut state = EditorState::default();
        state.terminal.columns = 20;
        state.terminal.rows = 10;
        let text = "Hello\nWorld\n";
        state.document = editxr_document::DocumentState::new(
            editxr_document::DocumentRope::from_bytes(text.as_bytes()).unwrap(),
        );

        let frame = render_frame(&state, &[]);
        assert_discriminating_classification(&frame);
    }

    #[test]
    fn dlt_014_critical_state_is_not_color_alone() {
        // EARS-DLT-014: Critical state shall not be communicated by color alone.
        // Status border and structural demarcation use distinct glyphs and target classifications
        // regardless of whether truecolor is enabled or disabled.
        let mut state = EditorState::default();
        state.terminal.columns = 20;
        state.terminal.rows = 5;
        let text = "Content\n";
        state.document = editxr_document::DocumentState::new(
            editxr_document::DocumentRope::from_bytes(text.as_bytes()).unwrap(),
        );

        let frame_color = render_frame(&state, &[Capability::Truecolor]);
        let frame_no_color = render_frame(&state, &[]);

        let border_color = frame_color.cell(CellPosition { row: 4, col: 0 }).unwrap();
        let border_no_color = frame_no_color
            .cell(CellPosition { row: 4, col: 0 })
            .unwrap();

        // Both frames communicate the boundary through structural glyphs and target, not color
        assert_eq!(border_color.target, CellTarget::Synthetic);
        assert_eq!(border_no_color.target, CellTarget::Synthetic);
        assert_eq!(border_color.glyph, "|");
        assert_eq!(border_no_color.glyph, "|");
    }

    #[test]
    fn dlt_016_section_11_4_unicode_corpus_frame_rendering() {
        // Section 11.4: Covers all 7 constructs:
        // 1. combining diacritics
        // 2. ZWJ sequences
        // 3. skin-tone modifiers
        // 4. CJK full-width
        // 5. variation selectors
        // 6. regional flags
        // 7. RTL text
        let text = "a\u{0301}\n\u{1F468}\u{200D}\u{1F4BB}\n\u{1F44B}\u{1F3FD}\n\u{4E2D}\n\u{26A0}\u{FE0F}\n\u{1F1FA}\u{1F1F8}\n\u{200F}RTL";
        let mut state = EditorState::default();
        state.terminal.columns = 20;
        state.terminal.rows = 10;
        state.document = editxr_document::DocumentState::new(
            editxr_document::DocumentRope::from_bytes(text.as_bytes()).unwrap(),
        );

        let frame = render_frame(&state, &[Capability::UnicodeBoxDrawing]);
        assert_eq!(frame.width(), 20);
        assert_eq!(frame.height(), 10);

        // 1. Combining diacritic: "a\u{0301}" occupies 1 column
        let c0_0 = frame.cell(CellPosition { row: 0, col: 0 }).unwrap();
        assert_eq!(c0_0.glyph, "a\u{0301}");
        assert_eq!(c0_0.width, 1);
        assert_eq!(c0_0.target, CellTarget::Source);
        let c0_1 = frame.cell(CellPosition { row: 0, col: 1 }).unwrap();
        assert_eq!(c0_1.target, CellTarget::Padding);

        // 2. Emoji ZWJ sequence: "👨‍💻" occupies 2 columns + padding continuation
        let c1_0 = frame.cell(CellPosition { row: 1, col: 0 }).unwrap();
        assert_eq!(c1_0.glyph, "\u{1F468}\u{200D}\u{1F4BB}");
        assert_eq!(c1_0.width, 2);
        assert_eq!(c1_0.target, CellTarget::Source);
        let c1_1 = frame.cell(CellPosition { row: 1, col: 1 }).unwrap();
        assert_eq!(c1_1.width, 0);
        assert_eq!(c1_1.target, CellTarget::Padding);

        // 3. Skin-tone modifier: "👋🏽" occupies 2 columns + padding continuation
        let c2_0 = frame.cell(CellPosition { row: 2, col: 0 }).unwrap();
        assert_eq!(c2_0.glyph, "\u{1F44B}\u{1F3FD}");
        assert_eq!(c2_0.width, 2);
        assert_eq!(c2_0.target, CellTarget::Source);
        let c2_1 = frame.cell(CellPosition { row: 2, col: 1 }).unwrap();
        assert_eq!(c2_1.width, 0);
        assert_eq!(c2_1.target, CellTarget::Padding);

        // 4. CJK full-width: "中" occupies 2 columns + padding continuation
        let c3_0 = frame.cell(CellPosition { row: 3, col: 0 }).unwrap();
        assert_eq!(c3_0.glyph, "\u{4E2D}");
        assert_eq!(c3_0.width, 2);
        assert_eq!(c3_0.target, CellTarget::Source);
        let c3_1 = frame.cell(CellPosition { row: 3, col: 1 }).unwrap();
        assert_eq!(c3_1.width, 0);
        assert_eq!(c3_1.target, CellTarget::Padding);

        // 5. Variation selector: "⚠️" occupies 2 columns + padding continuation
        let c4_0 = frame.cell(CellPosition { row: 4, col: 0 }).unwrap();
        assert_eq!(c4_0.glyph, "\u{26A0}\u{FE0F}");
        assert_eq!(c4_0.width, 2);
        assert_eq!(c4_0.target, CellTarget::Source);
        let c4_1 = frame.cell(CellPosition { row: 4, col: 1 }).unwrap();
        assert_eq!(c4_1.width, 0);
        assert_eq!(c4_1.target, CellTarget::Padding);

        // 6. Regional flag: "🇺🇸" occupies 2 columns + padding continuation
        let c5_0 = frame.cell(CellPosition { row: 5, col: 0 }).unwrap();
        assert_eq!(c5_0.glyph, "\u{1F1FA}\u{1F1F8}");
        assert_eq!(c5_0.width, 2);
        assert_eq!(c5_0.target, CellTarget::Source);
        let c5_1 = frame.cell(CellPosition { row: 5, col: 1 }).unwrap();
        assert_eq!(c5_1.width, 0);
        assert_eq!(c5_1.target, CellTarget::Padding);

        // 7. RTL text with zero-width mark: "\u{200F}RTL"
        // "\u{200F}" has width 0, "R" is at col 0, "T" is at col 1, "L" is at col 2
        let c6_0 = frame.cell(CellPosition { row: 6, col: 0 }).unwrap();
        assert_eq!(c6_0.glyph, "R");
        assert_eq!(c6_0.width, 1);
        assert_eq!(c6_0.target, CellTarget::Source);
        let c6_1 = frame.cell(CellPosition { row: 6, col: 1 }).unwrap();
        assert_eq!(c6_1.glyph, "T");
        assert_eq!(c6_1.width, 1);
        let c6_2 = frame.cell(CellPosition { row: 6, col: 2 }).unwrap();
        assert_eq!(c6_2.glyph, "L");
        assert_eq!(c6_2.width, 1);
    }

    // traceability: untraced - audit fixture proving frame renders real buffer cells rather than placeholders
    #[test]
    fn negative_delight_render_frame_must_not_stub_cells() {
        // DELIGHT-NEG-01: Proves render_frame does not fill cells with fake "A" stubs
        let mut state = EditorState::default();
        state.terminal.columns = 20;
        state.terminal.rows = 5;
        let text = "Hello World\n";
        state.document = editxr_document::DocumentState::new(
            editxr_document::DocumentRope::from_bytes(text.as_bytes()).unwrap(),
        );

        let frame = render_frame(&state, &[]);
        let c0 = frame
            .cell(CellPosition { row: 0, col: 0 })
            .expect("cell 0,0 present");
        assert_eq!(c0.glyph, "H");
        assert_eq!(c0.target, CellTarget::Source);

        let c1 = frame
            .cell(CellPosition { row: 0, col: 1 })
            .expect("cell 0,1 present");
        assert_eq!(c1.glyph, "e");
        assert_eq!(c1.target, CellTarget::Source);

        let c4 = frame
            .cell(CellPosition { row: 0, col: 4 })
            .expect("cell 0,4 present");
        assert_eq!(c4.glyph, "o");
        assert_eq!(c4.target, CellTarget::Source);
    }

    // traceability: untraced - golden frame cursor preservation check
    #[test]
    fn test_render_frame_cursor_set() {
        // D-004: Frame must carry terminal cursor position
        let mut state = EditorState::default();
        state.terminal.columns = 40;
        state.terminal.rows = 20;
        state.terminal.cursor_row = 3;
        state.terminal.cursor_col = 7;
        let text = "Line 0\nLine 1\nLine 2\nLine 3 with text\n";
        state.document = editxr_document::DocumentState::new(
            editxr_document::DocumentRope::from_bytes(text.as_bytes()).unwrap(),
        );

        let frame = render_frame(&state, &[]);
        assert_eq!(
            frame.cursor(),
            Some(CellPosition { row: 3, col: 7 }),
            "Frame cursor must be set from terminal state"
        );
    }

    // traceability: untraced - terminal ambiguous-width policy verification
    #[test]
    fn test_ambiguous_width_narrow_vs_wide() {
        // DELIGHT-NEG-03: East Asian Ambiguous width must respond to AmbiguousWidth policy
        let mut state = EditorState::default();
        state.terminal.columns = 20;
        state.terminal.rows = 5;
        let text = "\u{03B1}\n"; // Greek alpha
        state.document = editxr_document::DocumentState::new(
            editxr_document::DocumentRope::from_bytes(text.as_bytes()).unwrap(),
        );

        let frame_narrow = render_frame_with_policy(&state, &[], AmbiguousWidth::Narrow);
        assert_eq!(frame_narrow.width_policy(), AmbiguousWidth::Narrow);
        let cell_narrow = frame_narrow.cell(CellPosition { row: 0, col: 0 }).unwrap();
        assert_eq!(cell_narrow.glyph, "\u{03B1}");
        assert_eq!(cell_narrow.width, 1);

        let frame_wide = render_frame_with_policy(&state, &[], AmbiguousWidth::Wide);
        assert_eq!(frame_wide.width_policy(), AmbiguousWidth::Wide);
        let cell_wide = frame_wide.cell(CellPosition { row: 0, col: 0 }).unwrap();
        assert_eq!(cell_wide.glyph, "\u{03B1}");
        assert_eq!(cell_wide.width, 2);

        let cell_wide_pad = frame_wide.cell(CellPosition { row: 0, col: 1 }).unwrap();
        assert_eq!(cell_wide_pad.width, 0);
        assert_eq!(cell_wide_pad.target, CellTarget::Padding);
    }
}
