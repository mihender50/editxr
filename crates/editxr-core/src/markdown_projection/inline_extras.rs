//! Inline constructs the rendered view projects beyond emphasis, code spans
//! and inline links (issues #547, #548, #549). Display only: every function
//! here drops glyphs or recolours them, and every surviving glyph keeps the
//! source byte it stands for (INV-008). Only the rendered view, caret
//! elsewhere, runs any of it; the caret line and the raw view show source.
//!
//! What it does:
//! * backslash escapes: `\*` draws `*` (the backslash has no glyph),
//! * entity references: `&amp; &lt; &gt; &quot; &apos; &copy;` and
//!   numeric `&#35;` / `&#x23;` draw the character they stand for,
//! * inline images: `![alt](src){width=4c height=2c}` draws `alt` as a
//!   link-like label and hides the syntax,
//! * reference links `[text][ref]`, `[text][]`, `[ref]` whose label has a
//!   definition in the document draw their text as a link label,
//! * bare `http://` and `https://` URLs are drawn as a link label,
//! * angle autolinks `<http://...>` and `<https://...>` hide the angle
//!   brackets and draw the URL as a link label (R5, issue #253),
//! * link reference definitions (see [`definition_label_hash`]).

use super::{preceded_by_image_bang, Color, ProjectedGlyph};
use crate::frame::AmbiguousWidth;
use crate::image_ref::attribute_block_len;
use crate::link_editing::parse_links_in_line;
use crate::terminal_harness::grapheme_width;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ops::Range;

/// Palette index marking a glyph the projection decided is a link label. The
/// theme turns it into the link colour (`theme::apply_markdown_accent_theme`),
/// the way it already turns the legacy code background into the code colours.
pub const LINK_FG: u8 = 74;

/// How many distinct link reference definitions a scan keeps. Eight bytes
/// each, so the retained cost stays inside the slack of
/// `MarkdownProjection::estimate_retained_bytes` (F-053). A definition past
/// the cap is left as plain text and so are its uses.
pub(super) const MAX_DEFINITIONS: usize = 48;

fn key_hash(label: &str) -> u64 {
    let folded = label.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut hasher = DefaultHasher::new();
    folded.to_lowercase().hash(&mut hasher);
    hasher.finish()
}

/// The end (exclusive) of the bracket group whose `[` is at `open`: no
/// unescaped `[` inside, the first unescaped `]` closes it.
fn group_end(bytes: &[u8], open: usize) -> Option<usize> {
    let mut j = open + 1;
    while j < bytes.len() {
        #[cfg(test)]
        super::record_projection_work(1);
        match bytes[j] {
            b'\\' => j += 2,
            b'[' => return None,
            b']' => return Some(j),
            _ => j += 1,
        }
    }
    None
}

/// If `line` is a link reference definition (`[label]: dest "title"`, up to
/// three spaces of indent, one line, a non-footnote label), the hash of its
/// case-folded, whitespace-collapsed label.
pub(super) fn definition_label_hash(line: &str) -> Option<u64> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let bytes = rest.as_bytes();
    if bytes.first() != Some(&b'[') || bytes.get(1) == Some(&b'^') {
        return None;
    }
    let close = group_end(bytes, 0)?;
    let label = &rest[1..close];
    if label.trim().is_empty() || bytes.get(close + 1) != Some(&b':') {
        return None;
    }
    let after = rest[close + 2..].trim_start_matches([' ', '\t']);
    let dest_len = if let Some(inner) = after.strip_prefix('<') {
        inner.find('>')? + 2
    } else {
        after
            .find(|c: char| c.is_whitespace() || c.is_control())
            .unwrap_or(after.len())
    };
    if dest_len == 0 {
        return None;
    }
    let tail = &after[dest_len..];
    let title = tail.trim_matches([' ', '\t']);
    if !title.is_empty() {
        let closer = match title.as_bytes()[0] {
            b'"' => b'"',
            b'\'' => b'\'',
            b'(' => b')',
            _ => return None,
        };
        let spaced = tail.starts_with([' ', '\t']);
        if !spaced || title.len() < 2 || title.as_bytes()[title.len() - 1] != closer {
            return None;
        }
    }
    Some(key_hash(label))
}

/// Byte flags over one text run: a range test in constant time, so a long line
/// of escapes, entities or brackets costs a pass over the line, not a pass per
/// glyph.
pub(super) struct Mask(Vec<bool>);

impl Mask {
    pub(super) fn new(len: usize) -> Self {
        Self(vec![false; len])
    }

    /// A mask with every range in `ranges` set.
    pub(super) fn from_ranges(len: usize, ranges: &[Range<usize>]) -> Self {
        let mut mask = Self::new(len);
        for range in ranges {
            mask.set(range.clone());
        }
        mask
    }

    pub(super) fn set(&mut self, range: Range<usize>) {
        let end = range.end.min(self.0.len());
        if range.start < end {
            self.0[range.start..end].fill(true);
        }
    }

    pub(super) fn has(&self, at: usize) -> bool {
        self.0.get(at).copied().unwrap_or(false)
    }
}

fn is_punct(b: u8) -> bool {
    b.is_ascii_punctuation()
}

/// Rendered-view pass over the glyphs of one text run (`text` is what the
/// glyphs' `source_col` index into). `code` are the byte ranges of its code
/// spans, `refs` the label hashes of the document's definitions, and `images`
/// is false for a line that is an image block of its own (the app draws it).
pub(super) fn project(
    out: &mut Vec<ProjectedGlyph>,
    text: &str,
    code: &[Range<usize>],
    refs: &[u64],
    images: bool,
) {
    if !text.contains(['\\', '&', '[', ':']) {
        return;
    }
    let bytes = text.as_bytes();
    let mut code_mask = Mask::new(bytes.len());
    for range in code {
        code_mask.set(range.clone());
    }
    let mut hidden = Mask::new(bytes.len());
    let mut coloured = Mask::new(bytes.len());
    // Byte ranges other constructs own: code, links, images, references.
    let mut taken = Mask::new(bytes.len());
    taken.0.clone_from(&code_mask.0);

    for link in parse_links_in_line(text) {
        #[cfg(test)]
        super::record_projection_work(1);
        if code_mask.has(link.span.start) {
            continue;
        }
        taken.set(link.span.clone());
        let label_start = link.span.start + 1;
        let label_end = label_start + link.text.len();
        if link.text.is_empty()
            || !images
            || code_mask.has(label_end)
            || code_mask.has(link.span.end - 1)
            || !preceded_by_image_bang(bytes, link.span.start)
        {
            continue;
        }
        // An inline image: `!`, `[`, then the tail and an attribute block go.
        let mut end = link.span.end;
        if let Some(n) = attribute_block_len(&text[end..]) {
            end += n;
        }
        hidden.set(link.span.start - 1..label_start);
        hidden.set(label_end..end);
        coloured.set(label_start..label_end);
    }

    if !refs.is_empty() {
        reference_links(bytes, text, refs, &mut taken, &mut hidden, &mut coloured);
    }
    angle_autolinks(text, &mut taken, &mut hidden, &mut coloured);
    bare_urls(text, &taken, &mut coloured);

    // Escapes: a backslash before ASCII punctuation is hidden, the punctuation
    // stays literal. Pairs of backslashes consume each other.
    let mut escaped = Mask::new(bytes.len());
    if text.contains('\\') {
        let mut i = 0;
        while i + 1 < bytes.len() {
            #[cfg(test)]
            super::record_projection_work(1);
            if bytes[i] == b'\\' && !code_mask.has(i) && is_punct(bytes[i + 1]) {
                hidden.set(i..i + 1);
                escaped.set(i + 1..i + 2);
                i += 2;
            } else {
                i += 1;
            }
        }
    }

    // Decoded references: (start, byte length, character), by start.
    let mut decoded: Vec<(usize, usize, char)> = Vec::new();
    let mut decoded_tail = Mask::new(bytes.len());
    if text.contains('&') {
        let mut at = 0;
        while let Some(found) = text[at..].find('&') {
            #[cfg(test)]
            super::record_projection_work(found + 1);
            let start = at + found;
            at = start + 1;
            if code_mask.has(start) || escaped.has(start) || hidden.has(start) {
                continue;
            }
            if let Some((len, ch)) = entity(&text[start..]) {
                decoded.push((start, len, ch));
                decoded_tail.set(start + 1..start + len);
                at = start + len;
            }
        }
    }

    for glyph in out.iter_mut() {
        #[cfg(test)]
        super::record_projection_work(1);
        if coloured.has(glyph.source_col) {
            glyph.fg = Color::Indexed(LINK_FG);
        }
        if let Ok(k) = decoded.binary_search_by_key(&glyph.source_col, |d| {
            #[cfg(test)]
            super::record_projection_work(1);
            d.0
        }) {
            glyph.ch = decoded[k].2;
            glyph.source_len = decoded[k].1;
        }
    }
    #[cfg(test)]
    super::record_projection_work(out.len());
    out.retain(|g| !hidden.has(g.source_col) && !decoded_tail.has(g.source_col));
}

/// Raw view: the byte columns of the `[` and `]` brackets of every reference
/// link (`[text][ref]`, `[text][]`, `[ref]`) whose label is defined in `refs`
/// (F-057, issue #388). The label text and the reference key stay ordinary
/// text. A construct inside a code span in `code`, an inline link or an image
/// is not a reference link here.
pub(super) fn raw_reference_brackets(
    text: &str,
    code: &[Range<usize>],
    refs: &[u64],
) -> Vec<usize> {
    if refs.is_empty() || !text.contains('[') {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    let mut taken = Mask::new(bytes.len());
    for range in code {
        taken.set(range.clone());
    }
    for link in parse_links_in_line(text) {
        taken.set(link.span.clone());
    }
    let mut hidden = Mask::new(bytes.len());
    let mut coloured = Mask::new(bytes.len());
    reference_links(bytes, text, refs, &mut taken, &mut hidden, &mut coloured);
    (0..bytes.len())
        .filter(|&at| hidden.has(at) && matches!(bytes[at], b'[' | b']'))
        .collect()
}

/// `[text][ref]`, `[text][]` and `[ref]` whose label is defined.
fn reference_links(
    bytes: &[u8],
    text: &str,
    refs: &[u64],
    taken: &mut Mask,
    hidden: &mut Mask,
    coloured: &mut Mask,
) {
    let defined = |label: &str| !label.trim().is_empty() && refs.contains(&key_hash(label));
    let mut i = 0;
    while i < bytes.len() {
        #[cfg(test)]
        super::record_projection_work(1);
        let skip_here = bytes[i] != b'['
            || taken.has(i)
            || (i > 0 && is_escaped_byte(bytes, i))
            || (i > 0 && bytes[i - 1] == b'!' && !is_escaped_byte(bytes, i - 1));
        if skip_here {
            i += 1;
            continue;
        }
        let Some(close) = group_end(bytes, i) else {
            i += 1;
            continue;
        };
        let label = &text[i + 1..close];
        let next = bytes.get(close + 1).copied();
        let (end, key) = match next {
            Some(b'(') => {
                i = close + 1;
                continue;
            }
            Some(b'[') => match group_end(bytes, close + 1) {
                Some(k) if k == close + 2 => (k + 1, label),
                Some(k) => (k + 1, &text[close + 2..k]),
                None => {
                    i = close + 1;
                    continue;
                }
            },
            // `[x]` is a task box in a list item; a `[x]:` is a definition.
            _ if matches!(label, "x" | "X") || next == Some(b':') => {
                i = close + 1;
                continue;
            }
            _ => (close + 1, label),
        };
        if label.trim().is_empty() || !defined(key) {
            i = close + 1;
            continue;
        }
        hidden.set(i..i + 1);
        hidden.set(close..end);
        coloured.set(i + 1..close);
        taken.set(i..end);
        i = end;
    }
}

/// Whether an odd run of backslashes sits right before `index`.
fn is_escaped_byte(bytes: &[u8], index: usize) -> bool {
    let backslashes = bytes[..index]
        .iter()
        .rev()
        .take_while(|b| **b == b'\\')
        .count();
    #[cfg(test)]
    super::record_projection_work(backslashes + 1);
    backslashes % 2 == 1
}

/// Angle autolinks, `<http://...>` and `<https://...>` only (scheme ASCII
/// case-insensitive): the body is non-empty and holds no whitespace, `<` or
/// `>`. The two angle glyphs are hidden and the body takes the link colour.
/// An escaped `<`, a byte another construct owns (`taken`: code, links,
/// references) or a missing `>` leaves the text alone. One forward scan:
/// every scan stops at the next `<` or `>`, so a line costs a pass.
fn angle_autolinks(text: &str, taken: &mut Mask, hidden: &mut Mask, coloured: &mut Mask) {
    if !text.contains('<') {
        return;
    }
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        #[cfg(test)]
        super::record_projection_work(1);
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let rest = &bytes[i + 1..];
        let scheme = if rest.len() >= 8 && rest[..8].eq_ignore_ascii_case(b"https://") {
            8
        } else if rest.len() >= 7 && rest[..7].eq_ignore_ascii_case(b"http://") {
            7
        } else {
            i += 1;
            continue;
        };
        if taken.has(i) || is_escaped_byte(bytes, i) {
            i += 1;
            continue;
        }
        let body = i + 1 + scheme;
        let mut j = body;
        let mut closed = false;
        for (off, c) in text[body..].char_indices() {
            #[cfg(test)]
            super::record_projection_work(1);
            if c == '>' {
                closed = true;
                break;
            }
            if c == '<' || c.is_whitespace() || taken.has(body + off) {
                break;
            }
            j = body + off + c.len_utf8();
        }
        if closed && j > body && !taken.has(j) {
            hidden.set(i..i + 1);
            hidden.set(j..j + 1);
            coloured.set(i + 1..j);
            taken.set(i..j + 1);
            i = j + 1;
        } else {
            i += 1;
        }
    }
}

/// GFM extended autolinks, `http://` and `https://` only: from the scheme to
/// the next blank or `<`, minus trailing punctuation and an unbalanced `)`.
fn bare_urls(text: &str, taken: &Mask, coloured: &mut Mask) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        #[cfg(test)]
        super::record_projection_work(1);
        let scheme = if bytes[i..].len() >= 8 && bytes[i..i + 8].eq_ignore_ascii_case(b"https://") {
            8
        } else if bytes[i..].len() >= 7 && bytes[i..i + 7].eq_ignore_ascii_case(b"http://") {
            7
        } else {
            i += 1;
            continue;
        };
        let boundary = i == 0 || matches!(bytes[i - 1], b' ' | b'\t' | b'*' | b'_' | b'~' | b'(');
        if !boundary || taken.has(i) {
            i += scheme;
            continue;
        }
        let mut end = text[i..]
            .find(|c: char| c.is_whitespace() || c == '<')
            .map_or(text.len(), |n| i + n);
        let url = &text[i..end];
        #[cfg(test)]
        super::record_projection_work(url.len());
        let mut opens = url.matches('(').count();
        let mut closes = url.matches(')').count();
        while end > i + scheme {
            #[cfg(test)]
            super::record_projection_work(if super::quadratic_url_recount_enabled() {
                end - i
            } else {
                1
            });
            let last = bytes[end - 1];
            let unbalanced = last == b')' && closes > opens;
            if !(matches!(
                last,
                b'?' | b'!' | b'.' | b',' | b':' | b'*' | b'_' | b'~' | b'\'' | b'"'
            ) || unbalanced)
            {
                break;
            }
            closes -= usize::from(last == b')');
            opens -= usize::from(last == b'(');
            end -= 1;
        }
        if end > i + scheme && !taken.has(end - 1) {
            coloured.set(i..end);
        }
        i = end.max(i + scheme);
    }
}

/// The character an entity reference at the start of `text` stands for, and
/// its length in bytes. Named: `amp lt gt quot apos copy`. Numeric
/// `&#35;` / `&#x23;` decode a printable character. A character that is not
/// one column wide under both ambiguous-width policies is never decoded.
fn entity(text: &str) -> Option<(usize, char)> {
    // Bounded: a `;` further away is not an entity, and a long line of `&`
    // must not rescan the line for each one.
    let mut scanned = 0usize;
    let semi = text.as_bytes().iter().take(14).position(|b| {
        scanned += 1;
        *b == b';'
    });
    #[cfg(test)]
    super::record_projection_work(scanned);
    let semi = semi?;
    let body = &text[1..semi];
    let ch = match body {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "copy" => '\u{a9}',
        _ => {
            let digits = body.strip_prefix('#')?;
            let value = match digits.strip_prefix(['x', 'X']) {
                Some(hex)
                    if (1..=6).contains(&hex.len())
                        && hex.bytes().all(|b| b.is_ascii_hexdigit()) =>
                {
                    u32::from_str_radix(hex, 16).ok()?
                }
                None if (1..=7).contains(&digits.len())
                    && digits.bytes().all(|b| b.is_ascii_digit()) =>
                {
                    digits.parse().ok()?
                }
                _ => return None,
            };
            char::from_u32(value)?
        }
    };
    // Only a glyph that is one column under both ambiguous-width policies is
    // decoded: the projection lays text out as Narrow, so `&reg;` (East Asian
    // ambiguous) stays as typed rather than risk a misaligned row.
    let one_column = |policy| grapheme_width(&ch.to_string(), policy) == 1;
    if ch.is_control() || !one_column(AmbiguousWidth::Narrow) || !one_column(AmbiguousWidth::Wide) {
        return None;
    }
    Some((semi + 1, ch))
}
