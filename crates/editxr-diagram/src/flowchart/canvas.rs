//! Cell-grid canvas with a role per cell, plus conservative display-width helpers.

use editxr_core::frame::AmbiguousWidth;
use editxr_core::terminal_harness::grapheme_width;

/// What a drawn cell represents, so the editor can colour it from theme roles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CellRole {
    /// Node outline.
    NodeBorder,
    /// Node label text.
    NodeText,
    /// Edge line segment.
    Edge,
    /// Edge label text.
    EdgeLabel,
    /// Subgraph outline.
    SubgraphBorder,
    /// Subgraph title text.
    SubgraphTitle,
    /// Edge arrowhead.
    Arrowhead,
}

/// One canvas cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CanvasCell {
    /// Glyph (a blank space for empty cells).
    pub ch: char,
    /// Role, `None` for empty cells.
    pub role: Option<CellRole>,
    /// True for the right half of a double-width glyph (draws nothing itself).
    pub continuation: bool,
}

const EMPTY: CanvasCell = CanvasCell {
    ch: ' ',
    role: None,
    continuation: false,
};

/// Terminal columns of one char (0 for zero-width, 2 for wide), using the editor's width table.
#[must_use]
pub fn char_width(c: char) -> usize {
    let mut buf = [0_u8; 4];
    usize::from(grapheme_width(
        c.encode_utf8(&mut buf),
        AmbiguousWidth::Narrow,
    ))
}

/// Terminal columns of a string.
#[must_use]
pub fn display_width(s: &str) -> usize {
    s.chars().map(char_width).sum()
}

/// Characters never shown from diagram text: C0/C1 controls and invisible format characters
/// (soft hyphen, bidi marks and overrides/isolates, zero-width, line/paragraph separators,
/// BOM, interlinear annotations, tags). Copied from the Unicode Cc/Cf/Zl/Zp classes because
/// `editxr-core` exposes no sanitiser.
#[must_use]
pub fn is_unsafe_char(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

/// Remove unsafe characters (see [`is_unsafe_char`]) without cutting or padding.
#[must_use]
pub fn scrub(s: &str) -> String {
    s.chars().filter(|c| !is_unsafe_char(*c)).collect()
}

/// Drop zero-width and control characters, then cut to at most `max_cols` columns, ending in
/// `…` when something was cut.
#[must_use]
pub fn fit_label(s: &str, max_cols: usize) -> String {
    let chars: Vec<char> = s
        .chars()
        .filter(|c| !is_unsafe_char(*c) && char_width(*c) > 0)
        .collect();
    let total: usize = chars.iter().map(|c| char_width(*c)).sum();
    if total <= max_cols {
        return chars.into_iter().collect();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in chars {
        let w = char_width(c);
        if used + w + 1 > max_cols {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
}

/// A fixed-size grid of role-tagged cells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Canvas {
    width: usize,
    height: usize,
    cells: Vec<CanvasCell>,
}

impl Canvas {
    /// Blank canvas.
    #[must_use]
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            cells: vec![EMPTY; width * height],
        }
    }

    /// Columns.
    #[must_use]
    pub fn width(&self) -> usize {
        self.width
    }

    /// Rows.
    #[must_use]
    pub fn height(&self) -> usize {
        self.height
    }

    /// Cell at `(row, col)`.
    #[must_use]
    pub fn get(&self, row: usize, col: usize) -> Option<&CanvasCell> {
        if row < self.height && col < self.width {
            self.cells.get(row * self.width + col)
        } else {
            None
        }
    }

    /// Role at `(row, col)` for signed coordinates (`None` when blank or out of range).
    #[must_use]
    pub fn role_at(&self, row: i32, col: i32) -> Option<CellRole> {
        let (r, c) = (usize::try_from(row).ok()?, usize::try_from(col).ok()?);
        self.get(r, c).and_then(|cell| cell.role)
    }

    /// Put one single-width glyph. Out-of-range writes are ignored.
    pub fn put(&mut self, row: i32, col: i32, ch: char, role: CellRole) {
        let (Ok(r), Ok(c)) = (usize::try_from(row), usize::try_from(col)) else {
            return;
        };
        if r >= self.height || c >= self.width {
            return;
        }
        self.clear_wide_at(r, c);
        self.cells[r * self.width + c] = CanvasCell {
            ch,
            role: Some(role),
            continuation: false,
        };
    }

    /// Put a string, advancing by display width. Returns the columns consumed.
    pub fn put_str(&mut self, row: i32, col: i32, text: &str, role: CellRole) -> usize {
        let mut offset = 0_usize;
        for ch in text.chars() {
            let w = char_width(ch);
            if w == 0 {
                continue;
            }
            let c = col + i32::try_from(offset).unwrap_or(0);
            if w == 1 {
                self.put(row, c, ch, role);
            } else if let (Ok(r), Ok(cu)) = (usize::try_from(row), usize::try_from(c)) {
                if r < self.height && cu + 1 < self.width {
                    self.clear_wide_at(r, cu);
                    self.clear_wide_at(r, cu + 1);
                    self.cells[r * self.width + cu] = CanvasCell {
                        ch,
                        role: Some(role),
                        continuation: false,
                    };
                    self.cells[r * self.width + cu + 1] = CanvasCell {
                        ch: ' ',
                        role: Some(role),
                        continuation: true,
                    };
                }
            }
            offset += w;
        }
        offset
    }

    fn clear_wide_at(&mut self, r: usize, c: usize) {
        let idx = r * self.width + c;
        if self.cells[idx].continuation && c > 0 {
            self.cells[idx - 1] = EMPTY;
        }
        if c + 1 < self.width && self.cells[idx + 1].continuation {
            self.cells[idx + 1] = EMPTY;
        }
    }

    /// Smallest canvas holding every non-blank cell (at least 0x0).
    #[must_use]
    pub fn cropped(&self) -> Self {
        let mut max_r = 0;
        let mut max_c = 0;
        let mut any = false;
        for r in 0..self.height {
            for c in 0..self.width {
                if self.cells[r * self.width + c].role.is_some() {
                    any = true;
                    max_r = max_r.max(r);
                    max_c = max_c.max(c);
                }
            }
        }
        if !any {
            return Self::new(0, 0);
        }
        let mut out = Self::new(max_c + 1, max_r + 1);
        for r in 0..=max_r {
            for c in 0..=max_c {
                out.cells[r * out.width + c] = self.cells[r * self.width + c];
            }
        }
        out
    }

    /// Plain text (one line per row, trailing blanks trimmed, `\n` after every row).
    /// Used for `NO_COLOR` and golden tests.
    #[must_use]
    pub fn to_plain_text(&self) -> String {
        let mut out = String::new();
        for r in 0..self.height {
            let mut line = String::new();
            for c in 0..self.width {
                let cell = &self.cells[r * self.width + c];
                if !cell.continuation {
                    line.push(cell.ch);
                }
            }
            out.push_str(line.trim_end());
            out.push('\n');
        }
        out
    }

    /// Roles for each row as a vector parallel to the plain-text *columns* (continuation
    /// cells carry the role of their wide glyph).
    #[must_use]
    pub fn role_rows(&self) -> Vec<Vec<Option<CellRole>>> {
        (0..self.height)
            .map(|r| {
                (0..self.width)
                    .map(|c| self.cells[r * self.width + c].role)
                    .collect()
            })
            .collect()
    }
}
