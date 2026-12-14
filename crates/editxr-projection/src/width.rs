//! Single workspace display-width table for tables, reflow, and terminal projection.
//!
//! All codepoint ranges for zero-width, wide (CJK / fullwidth / emoji), and
//! East Asian Ambiguous classification live here (width-one1, #1322). Callers in
//! `editxr-projection` and `editxr-core` delegate to these functions instead of
//! maintaining separate hand-written tables.

/// Returns `true` when `c` is a zero-width control, format, combining, or selector scalar.
fn is_zero_width(c: char) -> bool {
    matches!(
        c,
        '\u{0000}'..='\u{001F}'
            | '\u{007F}'..='\u{009F}'
            | '\u{0300}'..='\u{036F}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FE20}'..='\u{FE2F}'
            | '\u{FEFF}'
            | '\u{E0100}'..='\u{E01EF}'
    )
}

/// Returns `true` when `c` belongs to CJK, Hangul, angle brackets, or East Asian Fullwidth blocks.
/// Every range of the old reflow classification is included (no narrowing, width-one1 R5); the old table-cell width also counted the
/// unassigned U+FF00 as wide, and that one scalar stays at 1 column, as the boundary test pins.
fn is_cjk(c: char) -> bool {
    matches!(
        c,
        '\u{1100}'..='\u{115F}'
            | '\u{2329}'
            | '\u{232A}'
            | '\u{2E80}'..='\u{A4CF}'
            | '\u{AC00}'..='\u{D7A3}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FE10}'..='\u{FE19}'
            | '\u{FE30}'..='\u{FE6F}'
            | '\u{FF01}'..='\u{FF60}'
            | '\u{FFE0}'..='\u{FFE6}'
            | '\u{20000}'..='\u{2FFFD}'
            | '\u{30000}'..='\u{3FFFD}'
    )
}

/// Returns `true` when `c` is an emoji, regional indicator, or wide symbol.
fn is_emoji_or_wide(c: char) -> bool {
    matches!(
        c,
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

/// Inclusive `(start, end)` scalar ranges with East Asian Ambiguous width.
const EAST_ASIAN_AMBIGUOUS_RANGES: &[(char, char)] = &[
    ('\u{00A1}', '\u{00A1}'),
    ('\u{00A4}', '\u{00A4}'),
    ('\u{00A7}', '\u{00A8}'),
    ('\u{00AA}', '\u{00AA}'),
    ('\u{00AD}', '\u{00AE}'),
    ('\u{00B0}', '\u{00B4}'),
    ('\u{00B6}', '\u{00BA}'),
    ('\u{00BC}', '\u{00BF}'),
    ('\u{00C6}', '\u{00C6}'),
    ('\u{00D0}', '\u{00D0}'),
    ('\u{00D7}', '\u{00D8}'),
    ('\u{00DE}', '\u{00E1}'),
    ('\u{00E6}', '\u{00E6}'),
    ('\u{00E8}', '\u{00EA}'),
    ('\u{00EC}', '\u{00EC}'),
    ('\u{00F0}', '\u{00F0}'),
    ('\u{00F2}', '\u{00F3}'),
    ('\u{00F7}', '\u{00FA}'),
    ('\u{00FC}', '\u{00FC}'),
    ('\u{00FE}', '\u{00FE}'),
    ('\u{0101}', '\u{0101}'),
    ('\u{0111}', '\u{0111}'),
    ('\u{0113}', '\u{0113}'),
    ('\u{011B}', '\u{011B}'),
    ('\u{0126}', '\u{0127}'),
    ('\u{012B}', '\u{012B}'),
    ('\u{0131}', '\u{0133}'),
    ('\u{0138}', '\u{0138}'),
    ('\u{013F}', '\u{0142}'),
    ('\u{0144}', '\u{0144}'),
    ('\u{0148}', '\u{014B}'),
    ('\u{014D}', '\u{014D}'),
    ('\u{0152}', '\u{0153}'),
    ('\u{0166}', '\u{0167}'),
    ('\u{016B}', '\u{016B}'),
    ('\u{01CE}', '\u{01CE}'),
    ('\u{01D0}', '\u{01D0}'),
    ('\u{01D2}', '\u{01D2}'),
    ('\u{01D4}', '\u{01D4}'),
    ('\u{01D6}', '\u{01D6}'),
    ('\u{01D8}', '\u{01D8}'),
    ('\u{01DA}', '\u{01DA}'),
    ('\u{01DC}', '\u{01DC}'),
    ('\u{0251}', '\u{0251}'),
    ('\u{0261}', '\u{0261}'),
    ('\u{02C4}', '\u{02C4}'),
    ('\u{02C7}', '\u{02C7}'),
    ('\u{02C9}', '\u{02CB}'),
    ('\u{02CD}', '\u{02CD}'),
    ('\u{02D0}', '\u{02D0}'),
    ('\u{02D8}', '\u{02DB}'),
    ('\u{02DD}', '\u{02DD}'),
    ('\u{02DF}', '\u{02DF}'),
    ('\u{0391}', '\u{03A9}'),
    ('\u{03B1}', '\u{03C9}'),
    ('\u{0400}', '\u{04FF}'),
    ('\u{2010}', '\u{2010}'),
    ('\u{2013}', '\u{2016}'),
    ('\u{2018}', '\u{2019}'),
    ('\u{201C}', '\u{201D}'),
    ('\u{2020}', '\u{2022}'),
    ('\u{2024}', '\u{2027}'),
    ('\u{2030}', '\u{2030}'),
    ('\u{2032}', '\u{2033}'),
    ('\u{2035}', '\u{2035}'),
    ('\u{203B}', '\u{203B}'),
    ('\u{203E}', '\u{203E}'),
    ('\u{2074}', '\u{2074}'),
    ('\u{207F}', '\u{207F}'),
    ('\u{2081}', '\u{2084}'),
    ('\u{2103}', '\u{2103}'),
    ('\u{2105}', '\u{2105}'),
    ('\u{2109}', '\u{2109}'),
    ('\u{2113}', '\u{2113}'),
    ('\u{2116}', '\u{2116}'),
    ('\u{2121}', '\u{2122}'),
    ('\u{2126}', '\u{2126}'),
    ('\u{212B}', '\u{212B}'),
    ('\u{2153}', '\u{2154}'),
    ('\u{215B}', '\u{215E}'),
    ('\u{2160}', '\u{216B}'),
    ('\u{2170}', '\u{2179}'),
    ('\u{2189}', '\u{2189}'),
    ('\u{2190}', '\u{2199}'),
    ('\u{21B8}', '\u{21B9}'),
    ('\u{21D2}', '\u{21D2}'),
    ('\u{21D4}', '\u{21D4}'),
    ('\u{21E7}', '\u{21E7}'),
    ('\u{2200}', '\u{2200}'),
    ('\u{2202}', '\u{2203}'),
    ('\u{2207}', '\u{2208}'),
    ('\u{220B}', '\u{220B}'),
    ('\u{220F}', '\u{220F}'),
    ('\u{2211}', '\u{2211}'),
    ('\u{2215}', '\u{2215}'),
    ('\u{221A}', '\u{221A}'),
    ('\u{221D}', '\u{2220}'),
    ('\u{2223}', '\u{2223}'),
    ('\u{2225}', '\u{2225}'),
    ('\u{2227}', '\u{222C}'),
    ('\u{222E}', '\u{222E}'),
    ('\u{2234}', '\u{2237}'),
    ('\u{223C}', '\u{223D}'),
    ('\u{2248}', '\u{2248}'),
    ('\u{224C}', '\u{224C}'),
    ('\u{2252}', '\u{2252}'),
    ('\u{2260}', '\u{2261}'),
    ('\u{2264}', '\u{2267}'),
    ('\u{226A}', '\u{226B}'),
    ('\u{226E}', '\u{226F}'),
    ('\u{2282}', '\u{2283}'),
    ('\u{2286}', '\u{2287}'),
    ('\u{2295}', '\u{2295}'),
    ('\u{2299}', '\u{2299}'),
    ('\u{22A5}', '\u{22A5}'),
    ('\u{22BF}', '\u{22BF}'),
    ('\u{2312}', '\u{2312}'),
    ('\u{2460}', '\u{24E9}'),
    ('\u{24EB}', '\u{24FF}'),
    ('\u{2500}', '\u{257F}'),
    ('\u{2580}', '\u{259F}'),
    ('\u{25A0}', '\u{25FF}'),
];

/// Returns `true` when `c` has East Asian Ambiguous width.
///
/// Terminal renderers that support an East Asian Ambiguous policy (narrow = 1,
/// wide = 2) consult this predicate only when [`grapheme_width`] returns `1`.
#[must_use]
pub fn is_east_asian_ambiguous(c: char) -> bool {
    EAST_ASIAN_AMBIGUOUS_RANGES
        .binary_search_by(|&(lo, hi)| {
            if c < lo {
                std::cmp::Ordering::Greater
            } else if c > hi {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// Returns the terminal display column width (`0`, `1`, or `2`) of a Unicode scalar.
///
/// Returns `0` for controls, combining marks, and format characters (such as
/// `U+200B`, `U+200D`, and `U+FE0F`); `2` for CJK ideographs, Hangul, fullwidth
/// forms, emojis, regional indicators, and wide symbols; and `1` for all other
/// scalars (including East Asian Ambiguous characters).
#[must_use]
pub fn char_width(c: char) -> usize {
    if is_zero_width(c) {
        0
    } else if is_cjk(c) || is_emoji_or_wide(c) {
        2
    } else {
        1
    }
}

/// Returns the terminal display column width (`0`, `1`, or `2`) of an extended
/// grapheme cluster under the narrow East Asian Ambiguous default.
///
/// Returns `0` for an empty string or a cluster composed solely of zero-width
/// scalars; `2` when any scalar in the cluster is wide or when a non-zero-width
/// base is combined with emoji presentation (`U+FE0F`) or enclosing keycap
/// (`U+20E3`); and `1` otherwise.
#[must_use]
pub fn grapheme_width(g: &str) -> usize {
    if g.is_empty() {
        return 0;
    }
    let mut max_width = 0;
    let mut has_wide_combiner = false;
    for c in g.chars() {
        if c == '\u{FE0F}' || c == '\u{20E3}' {
            has_wide_combiner = true;
        }
        let w = char_width(c);
        if w > max_width {
            max_width = w;
        }
    }
    if max_width == 0 {
        return 0;
    }
    if max_width == 2 || has_wide_combiner {
        return 2;
    }
    1
}
