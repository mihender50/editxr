//! Kitty OSC 66 text sizing protocol (KTSP).
//!
//! Formats text sizing commands and capability probes for terminal emulators
//! supporting the Kitty text sizing protocol (e.g. Kitty >= 0.40).
//!
//! Protocol format:
//! ```text
//! ESC ] 66 ; s=<scale> ; <text> ESC \
//! ```
//! where `<scale>` is an integer scale multiplier (e.g. `2` for double-sized text).

/// String terminator (`ESC \`).
const ST: &str = "\x1b\\";

/// Maximum total size in bytes for the entire OSC 66 escape sequence (including prefix and terminator).
pub const MAX_OSC66_SEQUENCE_BYTES: usize = 4096;

/// Backward-compatible alias for the maximum payload budget.
pub const MAX_TEXT_PAYLOAD_BYTES: usize = MAX_OSC66_SEQUENCE_BYTES;

/// Returns true for characters that must not be emitted in an OSC 66 payload:
/// all control characters (`char::is_control`) and all Unicode format/separator
/// characters from categories Cf, Zl, and Zp.
#[must_use]
pub fn is_forbidden_osc66_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{0600}'..='\u{0605}'
                | '\u{061C}'
                | '\u{06DD}'
                | '\u{070F}'
                | '\u{0890}'..='\u{0891}'
                | '\u{08E2}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{110BD}'
                | '\u{110CD}'
                | '\u{13430}'..='\u{1343F}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0001}'
                | '\u{E0020}'..='\u{E007F}'
        )
}

/// Sanitizes text for Kitty OSC 66 emission subject to a maximum text byte limit.
///
/// Strips control characters and Unicode format/separator characters (Cf, Zl, Zp),
/// truncating at `max_text_bytes` on a valid UTF-8 character boundary.
#[must_use]
pub fn sanitize_osc66_text_bounded(text: &str, max_text_bytes: usize) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if is_forbidden_osc66_char(c) {
            continue;
        }
        if out.len() + c.len_utf8() > max_text_bytes {
            break;
        }
        out.push(c);
    }
    out
}

/// Sanitizes text for Kitty OSC 66 emission with default standalone capacity.
#[must_use]
pub fn sanitize_osc66_text(text: &str) -> String {
    sanitize_osc66_text_bounded(text, MAX_OSC66_SEQUENCE_BYTES)
}

/// Formats text with Kitty OSC 66 text sizing escape sequence.
///
/// Output: `\x1b]66;s=<scale>;<text>\x1b\`
///
/// Strips forbidden control/format/separator characters and enforces the Kitty 4096-byte
/// sequence limit by capping the text payload at `4096 - overhead`, ensuring the entire
/// encoded sequence (prefix + scale + text + terminator) never exceeds 4096 bytes.
#[must_use]
pub fn format_osc66(scale: u8, text: &str) -> String {
    let prefix = format!("\x1b]66;s={scale};");
    let overhead = prefix.len() + ST.len();
    let max_text_bytes = MAX_OSC66_SEQUENCE_BYTES.saturating_sub(overhead);
    let sanitized = sanitize_osc66_text_bounded(text, max_text_bytes);
    format!("{prefix}{sanitized}{ST}")
}

/// Formats heading line text according to its Markdown ATX level under OSC 66.
///
/// H1 has scale 2 (double font size); H2..H6 keep scale 1 (normal font size)
/// with the modifier hierarchy (bold/italic/underline) established in #473.
#[must_use]
pub fn format_heading_osc66(level: u8, text: &str) -> String {
    let scale = match level {
        1 => 2,
        _ => 1,
    };
    format_osc66(scale, text)
}

/// Builds a probe query for terminal OSC 66 text sizing capability.
///
/// Emits an inert scaled sequence followed by Device Status Report (`\x1b[6n`)
/// to verify terminal responsiveness without corrupting display output.
#[must_use]
pub fn probe_query() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"\x1b]66;s=1;\x1b\\\x1b[6n");
    out
}

/// One Kitty OSC 66 text-sizing placement anchored at `(row, col)` (#1271).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScaledLine {
    /// Zero-based top terminal row.
    pub row: u16,
    /// Zero-based starting terminal column (after any gutter).
    pub col: u16,
    /// Integer scale multiplier (`1` for H2..H6, `2` for H1).
    pub scale: u8,
    /// Sanitized heading text clipped to the horizontal cell budget.
    pub text: String,
    /// Terminal columns occupied by `text` at `scale` (`display_cols * scale`).
    pub occupied_cols: u16,
}

impl ScaledLine {
    /// Construct a bounded OSC 66 placement for a Markdown heading of `level`.
    #[must_use]
    pub fn for_heading(
        row: u16,
        col: u16,
        level: u8,
        raw_text: &str,
        viewport_cols: u16,
        max_rows: u16,
    ) -> Option<Self> {
        let scale = if level == 1 { 2 } else { 1 };
        Self::new(row, col, scale, raw_text, viewport_cols, max_rows)
    }

    /// Construct a bounded OSC 66 placement at explicit `scale`.
    ///
    /// Clamps `scale` when `row + scale > max_rows` so a `2x` heading on the
    /// bottom document row never spills onto the status bar. When the entire
    /// sanitized title does not fit within `viewport_cols - col` at a scale
    /// `> 1`, steps down to a smaller scale (`1x`) so characters are never
    /// dropped merely to keep `2x` sizing (#391 K2). Truncates at whole
    /// grapheme-cluster boundaries only when even `1x` exceeds the horizontal
    /// cell budget or the 4096-byte OSC 66 sequence limit.
    #[must_use]
    pub fn new(
        row: u16,
        col: u16,
        scale: u8,
        raw_text: &str,
        viewport_cols: u16,
        max_rows: u16,
    ) -> Option<Self> {
        if row >= max_rows || col >= viewport_cols {
            return None;
        }
        let room_rows = max_rows.saturating_sub(row);
        let max_scale = u8::try_from(room_rows).unwrap_or(u8::MAX);
        let max_scale = scale.max(1).min(max_scale);
        if max_scale == 0 {
            return None;
        }
        let avail_cols = usize::from(viewport_cols.saturating_sub(col));
        if avail_cols == 0 {
            return None;
        }
        for candidate_scale in (1..=max_scale).rev() {
            let prefix = format!("\x1b]66;s={candidate_scale};");
            let max_text_bytes = MAX_OSC66_SEQUENCE_BYTES.saturating_sub(prefix.len() + ST.len());
            let clean = sanitize_osc66_text_bounded(raw_text, max_text_bytes);
            if clean.is_empty() {
                return None;
            }
            let mut end_byte = 0usize;
            let mut used_cols = 0usize;
            let mut clipped = false;
            for (offset, cluster, cols) in
                editxr_core::markdown_projection::display_clusters(&clean)
            {
                let scaled_cols = usize::from(cols).saturating_mul(usize::from(candidate_scale));
                if offset + cluster.len() > max_text_bytes || used_cols + scaled_cols > avail_cols {
                    clipped = true;
                    break;
                }
                used_cols += scaled_cols;
                end_byte = offset + cluster.len();
            }
            if candidate_scale > 1 && clipped {
                continue;
            }
            if end_byte == 0 || used_cols == 0 {
                return None;
            }
            return Some(Self {
                row,
                col,
                scale: candidate_scale,
                text: clean[..end_byte].to_owned(),
                occupied_cols: u16::try_from(used_cols).unwrap_or(u16::MAX),
            });
        }
        None
    }

    /// Terminal row range `[start, end)` covered by this placement.
    #[must_use]
    pub fn row_span(&self, max_rows: u16) -> std::ops::Range<u16> {
        let start = self.row.min(max_rows);
        let end = self
            .row
            .saturating_add(u16::from(self.scale.max(1)))
            .min(max_rows);
        start..end
    }

    /// Terminal column range `[start, end)` covered by this placement.
    #[must_use]
    pub fn col_span(&self, max_cols: u16) -> std::ops::Range<u16> {
        let start = self.col.min(max_cols);
        let end = self.col.saturating_add(self.occupied_cols).min(max_cols);
        start..end
    }

    /// Encoded OSC 66 escape sequence (`\x1b]66;s=<scale>;<text>\x1b\\`).
    #[must_use]
    pub fn encode(&self) -> String {
        format_osc66(self.scale, &self.text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // traceability: untraced - format Kitty OSC 66 with scale 2 for headings
    #[test]
    fn test_format_osc66_scale_2() {
        let seq = format_osc66(2, "Headline");
        assert_eq!(seq, "\x1b]66;s=2;Headline\x1b\\");
    }

    // traceability: untraced - format Kitty OSC 66 with scale 1 for standard text
    #[test]
    fn test_format_osc66_scale_1() {
        let seq = format_osc66(1, "Regular");
        assert_eq!(seq, "\x1b]66;s=1;Regular\x1b\\");
    }

    // traceability: untraced - heading H1 scales to 2 under OSC 66
    #[test]
    fn test_format_heading_osc66_h1_scales_2() {
        let seq = format_heading_osc66(1, "Main Title");
        assert_eq!(seq, "\x1b]66;s=2;Main Title\x1b\\");
    }

    // traceability: untraced - heading H2 through H6 scale to 1 under OSC 66
    #[test]
    fn test_format_heading_osc66_h2_to_h6_scale_1() {
        for level in 2..=6 {
            let seq = format_heading_osc66(level, "Section");
            assert_eq!(seq, "\x1b]66;s=1;Section\x1b\\");
        }
    }

    // traceability: untraced - OSC 66 capability probe query format verification
    #[test]
    fn test_probe_query_bytes() {
        let query = probe_query();
        assert!(query.starts_with(b"\x1b]66;s=1;\x1b\\"));
        assert!(query.ends_with(b"\x1b[6n"));
    }

    // traceability: untraced - P1: format_osc66 strips C0/C1 control characters (ESC, BEL, CSI, ST) from heading text
    #[test]
    fn test_format_osc66_strips_control_characters_injection() {
        // Heading with 7-bit ST (\x1b\), BEL (\x07), 7-bit CSI (\x1b[2J), 8-bit CSI (\u{009b}), 8-bit ST (\u{009c})
        let malicious = "Heading\x1b\\Evil\x07Alert\x1b[2JClear\u{009b}1mBold\u{009c}End";
        let seq = format_osc66(1, malicious);

        assert!(seq.starts_with("\x1b]66;s=1;"));
        assert!(seq.ends_with("\x1b\\"));

        let payload = &seq["\x1b]66;s=1;".len()..seq.len() - "\x1b\\".len()];
        assert!(
            !payload.chars().any(char::is_control),
            "payload contains control characters: {payload:?}"
        );
        assert!(!payload.contains('\x1b'), "payload must not contain ESC");
        assert!(!payload.contains('\x07'), "payload must not contain BEL");
        assert!(
            !payload.contains('\u{009b}'),
            "payload must not contain 8-bit CSI"
        );
        assert!(
            !payload.contains('\u{009c}'),
            "payload must not contain 8-bit ST"
        );
        assert_eq!(payload, "Heading\\EvilAlert[2JClear1mBoldEnd");
    }

    // traceability: untraced - P2: format_osc66 enforces 4096-byte payload limit truncated at char boundary
    #[test]
    fn test_format_osc66_payload_limit_truncation() {
        let long_ascii = "A".repeat(5000);
        let seq_ascii = format_osc66(2, &long_ascii);
        assert!(
            seq_ascii.len() <= 4096,
            "total sequence length {} exceeds 4096 bytes",
            seq_ascii.len()
        );
        let payload_ascii = &seq_ascii["\x1b]66;s=2;".len()..seq_ascii.len() - "\x1b\\".len()];
        assert!(payload_ascii.len() <= 4096 - 11);

        // Multibyte truncation at valid UTF-8 boundary
        let mut multibyte_input = "B".repeat(4084);
        multibyte_input.push('🦀');
        let seq_mb = format_osc66(1, &multibyte_input);
        assert!(seq_mb.len() <= 4096);
        let payload_mb = &seq_mb["\x1b]66;s=1;".len()..seq_mb.len() - "\x1b\\".len()];
        assert!(std::str::from_utf8(payload_mb.as_bytes()).is_ok());
    }

    // traceability: untraced - P2: format_osc66 strips Unicode line/paragraph separators and bidi controls
    #[test]
    fn test_format_osc66_strips_separators_and_bidi_controls() {
        let text_with_controls = "Title\u{2028}With\u{2029}Separators\u{200E}And\u{200F}Bidi\u{202A}Dir\u{202E}Over\u{2066}Iso\u{2069}Late";
        let seq = format_osc66(1, text_with_controls);

        let payload = &seq["\x1b]66;s=1;".len()..seq.len() - "\x1b\\".len()];
        assert_eq!(payload, "TitleWithSeparatorsAndBidiDirOverIsoLate");
        assert!(!payload.contains('\u{2028}'));
        assert!(!payload.contains('\u{2029}'));
        assert!(!payload.contains('\u{200E}'));
        assert!(!payload.contains('\u{200F}'));
        assert!(!payload.contains('\u{202A}'));
        assert!(!payload.contains('\u{202E}'));
        assert!(!payload.contains('\u{2066}'));
        assert!(!payload.contains('\u{2069}'));
    }

    // traceability: untraced - P2: total encoded sequence length (including prefix, scale, ST) never exceeds 4096 bytes
    #[test]
    fn test_format_osc66_total_encoded_sequence_within_4096_bytes() {
        let long_text = "X".repeat(5000);
        let seq_scale_1 = format_osc66(1, &long_text);
        assert!(
            seq_scale_1.len() <= 4096,
            "total encoded sequence length {} exceeds 4096 for scale 1",
            seq_scale_1.len()
        );
        assert_eq!(seq_scale_1.len(), 4096);

        let seq_scale_2 = format_osc66(2, &long_text);
        assert!(
            seq_scale_2.len() <= 4096,
            "total encoded sequence length {} exceeds 4096 for scale 2",
            seq_scale_2.len()
        );
        assert_eq!(seq_scale_2.len(), 4096);

        let mut mb_text = "Y".repeat(4080);
        mb_text.push('🦀');
        mb_text.push_str(&"Z".repeat(100));
        let seq_mb = format_osc66(1, &mb_text);
        assert!(seq_mb.len() <= 4096);
        assert!(std::str::from_utf8(seq_mb.as_bytes()).is_ok());
    }

    // traceability: untraced - P1 heading wrapper also strips control characters
    #[test]
    fn test_format_heading_osc66_sanitizes_heading() {
        let heading_text = "H1 Title\x1b\\Injected\x07";
        let seq = format_heading_osc66(1, heading_text);
        assert_eq!(seq, "\x1b]66;s=2;H1 Title\\Injected\x1b\\");
    }

    // traceability: untraced - table-driven verification that every Cf/Zl/Zp and control range edge is stripped from OSC 66
    #[test]
    fn test_format_osc66_strips_all_cf_zl_zp_and_control_range_edges() {
        let range_edges: &[char] = &[
            // C0 controls
            '\0',
            '\x1f',
            // DEL and C1 controls
            '\x7f',
            '\u{0080}',
            '\u{009f}',
            // Cf singletons
            '\u{00AD}',
            '\u{061C}',
            '\u{06DD}',
            '\u{070F}',
            '\u{08E2}',
            '\u{180E}',
            '\u{FEFF}',
            '\u{110BD}',
            '\u{110CD}',
            '\u{E0001}',
            // Range edges: U+0600-0605
            '\u{0600}',
            '\u{0605}',
            // Range edges: U+0890-0891
            '\u{0890}',
            '\u{0891}',
            // Range edges: U+200B-200F
            '\u{200B}',
            '\u{200F}',
            // Range edges: U+2028-202E (Zl, Zp, bidi embedding)
            '\u{2028}',
            '\u{202E}',
            // Range edges: U+2060-2064
            '\u{2060}',
            '\u{2064}',
            // Range edges: U+2066-206F
            '\u{2066}',
            '\u{206F}',
            // Range edges: U+FFF9-FFFB
            '\u{FFF9}',
            '\u{FFFB}',
            // Range edges: U+13430-1343F
            '\u{13430}',
            '\u{1343F}',
            // Range edges: U+1BCA0-1BCA3
            '\u{1BCA0}',
            '\u{1BCA3}',
            // Range edges: U+1D173-1D17A
            '\u{1D173}',
            '\u{1D17A}',
            // Range edges: U+E0020-E007F
            '\u{E0020}',
            '\u{E007F}',
        ];

        for &c in range_edges {
            assert!(
                is_forbidden_osc66_char(c),
                "expected char U+{:04X} to be forbidden",
                c as u32
            );
            let input = format!("A{c}B");
            let seq = format_osc66(1, &input);
            let payload = &seq["\x1b]66;s=1;".len()..seq.len() - "\x1b\\".len()];
            assert_eq!(
                payload, "AB",
                "character U+{:04X} was not stripped from OSC 66 payload: got {payload:?}",
                c as u32
            );
        }

        // Verify valid printable characters around edges are not forbidden
        let valid_chars: &[char] = &[
            ' ', 'A', '~', '\u{00AC}', '\u{00AE}', '\u{061B}', '\u{061D}',
        ];
        for &c in valid_chars {
            assert!(
                !is_forbidden_osc66_char(c),
                "expected char U+{:04X} to be allowed",
                c as u32
            );
            let input = format!("A{c}B");
            let seq = format_osc66(1, &input);
            let payload = &seq["\x1b]66;s=1;".len()..seq.len() - "\x1b\\".len()];
            assert_eq!(payload, input);
        }
    }

    fn assert_scaled_tuple(actual: Option<ScaledLine>, expected: Option<(u8, &str, u16)>) {
        let actual_owned = actual.map(|s| (s.scale, s.text, s.occupied_cols));
        let expected_owned = expected.map(|(scale, text, cols)| (scale, text.to_owned(), cols));
        assert_eq!(actual_owned, expected_owned);
    }

    // traceability: untraced - #1271 K1 + #391 K2: ScaledLine falls back to s=1 when the whole title does not fit at s=2, clips at cluster boundaries only when s=1 also overflows, and clamps bottom-row height
    // mutant: truncate at s=2 instead of falling back to s=1, omit viewport_cols cluster clipping at s=1, or allow row + 2 > max_rows to keep scale=2
    #[test]
    fn scaled_line_clips_to_viewport_columns_at_cluster_boundaries_without_wrapping() {
        // 40x12 regression (#391 K2): "Visual Render Heading" is 21 chars = 42 cols at s=2.
        for narrow_cols in [40u16, 41] {
            assert_scaled_tuple(
                ScaledLine::for_heading(0, 0, 1, "Visual Render Heading", narrow_cols, 11),
                Some((1, "Visual Render Heading", 21)),
            );
        }
        for wide_cols in [42u16, 80, 120] {
            assert_scaled_tuple(
                ScaledLine::for_heading(0, 0, 1, "Visual Render Heading", wide_cols, 11),
                Some((2, "Visual Render Heading", 42)),
            );
        }
        assert_scaled_tuple(
            ScaledLine::for_heading(0, 0, 1, "Visual Render Heading", 20, 11),
            Some((1, "Visual Render Headin", 20)),
        );
        assert_scaled_tuple(
            ScaledLine::for_heading(0, 4, 1, "Visual Render Heading", 44, 11),
            Some((1, "Visual Render Heading", 21)),
        );
        assert_scaled_tuple(
            ScaledLine::for_heading(0, 4, 1, "Visual Render Heading", 46, 11),
            Some((2, "Visual Render Heading", 42)),
        );

        // Width 1..=6 edge cases with ASCII, combining mark, wide CJK, and ZWJ emoji.
        for (text, cols, expected) in [
            ("AB", 1u16, Some((1u8, "A", 1u16))),
            ("AB", 2, Some((1, "AB", 2))),
            ("AB", 4, Some((2, "AB", 4))),
            ("界", 1, None),
            ("界", 2, Some((1, "界", 2))),
            ("界", 3, Some((1, "界", 2))),
            ("界", 4, Some((2, "界", 4))),
            ("A界", 2, Some((1, "A", 1))),
            ("A界", 3, Some((1, "A界", 3))),
            ("e\u{0301}x", 1, Some((1, "e\u{0301}", 1))),
            ("🦀Z", 2, Some((1, "🦀", 2))),
            ("🦀Z", 3, Some((1, "🦀Z", 3))),
            ("🦀Z", 6, Some((2, "🦀Z", 6))),
            ("👨\u{200d}👩Z", 2, Some((1, "👨", 2))),
        ] {
            assert_scaled_tuple(ScaledLine::for_heading(0, 0, 1, text, cols, 10), expected);
        }

        // Bottom-row height boundary: row 21 of 23 fits s=2; row 22 clamps to s=1.
        assert_scaled_tuple(
            ScaledLine::for_heading(21, 0, 1, "Hi", 80, 23),
            Some((2, "Hi", 4)),
        );
        assert_scaled_tuple(
            ScaledLine::for_heading(22, 0, 1, "Hi", 80, 23),
            Some((1, "Hi", 2)),
        );
        assert_eq!(ScaledLine::for_heading(23, 0, 1, "Hi", 80, 23), None);
    }
}
