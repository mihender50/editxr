//! Rasterises a [`Layout`] onto a role-tagged [`Canvas`].

#![allow(clippy::many_single_char_names)]

use super::canvas::{display_width, fit_label, Canvas, CellRole};
use super::layout::{Layout, Rect, Route};
use super::parse::{EdgeStyle, Graph, Shape};

/// Extra columns reserved to the right of the geometry for edge labels.
const LABEL_MARGIN: i32 = 32;

const N: u8 = 1;
const E: u8 = 2;
const S: u8 = 4;
const W: u8 = 8;

fn is_node_cell(role: Option<CellRole>) -> bool {
    matches!(
        role,
        Some(CellRole::NodeBorder | CellRole::NodeText | CellRole::SubgraphTitle)
    )
}

/// Direction bits and line style per cell, plus which route drew it.
struct EdgeMask {
    width: usize,
    height: usize,
    mask: Vec<u8>,
    style: Vec<u8>,
    owner: Vec<u16>,
}

impl EdgeMask {
    fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            mask: vec![0; width * height],
            style: vec![0; width * height],
            owner: vec![0; width * height],
        }
    }

    fn add(&mut self, cv: &Canvas, route: &Route, tag: u16) {
        let code = match route.style {
            EdgeStyle::Thick => 3,
            EdgeStyle::Dotted => 2,
            EdgeStyle::Solid => u8::from(route.back),
        };
        for pair in route.points.windows(2) {
            for ((row, col), bits) in segment_cells(pair[0], pair[1]) {
                let (Ok(ru), Ok(cu)) = (usize::try_from(row), usize::try_from(col)) else {
                    continue;
                };
                if ru >= self.height || cu >= self.width || is_node_cell(cv.role_at(row, col)) {
                    continue;
                }
                let idx = ru * self.width + cu;
                self.mask[idx] |= bits;
                self.style[idx] = self.style[idx].max(code);
                self.owner[idx] = if self.owner[idx] == 0 || self.owner[idx] == tag {
                    tag
                } else {
                    u16::MAX
                };
            }
        }
    }

    fn resolve(&self, cv: &mut Canvas) {
        for row in 0..self.height {
            for col in 0..self.width {
                let idx = row * self.width + col;
                let bits = self.mask[idx];
                if bits == 0 {
                    continue;
                }
                let (r, c) = (
                    i32::try_from(row).unwrap_or(0),
                    i32::try_from(col).unwrap_or(0),
                );
                match cv.role_at(r, c) {
                    None => cv.put(r, c, glyph(bits, self.style[idx]), CellRole::Edge),
                    Some(CellRole::SubgraphBorder) => {
                        // An edge crossing a subgraph border reads as a plain crossing.
                        let ch = if bits == N | S || bits == E | W {
                            '┼'
                        } else {
                            glyph(bits, self.style[idx])
                        };
                        cv.put(r, c, ch, CellRole::Edge);
                    }
                    Some(_) => {}
                }
            }
        }
    }
}

/// Cells of one axis-aligned segment with the direction bits each cell needs.
fn segment_cells(p: (i32, i32), q: (i32, i32)) -> Vec<((i32, i32), u8)> {
    if p.0 == q.0 {
        let (a, b) = (p.1.min(q.1), p.1.max(q.1));
        (a..=b)
            .map(|c| {
                (
                    (p.0, c),
                    if c < b { E } else { 0 } | if c > a { W } else { 0 },
                )
            })
            .collect()
    } else if p.1 == q.1 {
        let (a, b) = (p.0.min(q.0), p.0.max(q.0));
        (a..=b)
            .map(|r| {
                (
                    (r, p.1),
                    if r < b { S } else { 0 } | if r > a { N } else { 0 },
                )
            })
            .collect()
    } else {
        Vec::new()
    }
}

/// Draw the diagram. Never panics; out-of-range writes are dropped.
#[must_use]
pub fn draw(graph: &Graph, lay: &Layout) -> Canvas {
    // Labels may use the margin, but the canvas never exceeds the documented drawing width.
    let w = usize::try_from((lay.width + LABEL_MARGIN).min(super::layout::MAX_COLS)).unwrap_or(0);
    let h = usize::try_from(lay.height + 1).unwrap_or(0);
    let mut cv = Canvas::new(w, h);

    for rect in lay.subgraphs.iter().flatten() {
        draw_subgraph(&mut cv, rect);
    }
    for (i, node) in graph.nodes.iter().enumerate() {
        draw_node(&mut cv, &lay.nodes[i], node.shape, &lay.labels[i]);
    }
    let mut edges = EdgeMask::new(w, h);
    for (ri, route) in lay.routes.iter().enumerate() {
        edges.add(&cv, route, u16::try_from(ri + 1).unwrap_or(u16::MAX));
    }
    edges.resolve(&mut cv);
    for (s, rect) in lay.subgraphs.iter().enumerate() {
        if let Some(r) = rect {
            draw_title(&mut cv, r, &graph.subgraphs[s].title);
        }
    }
    for route in &lay.routes {
        if let Some(((r, c), ch)) = route.arrow {
            if !is_node_cell(cv.role_at(r, c)) {
                cv.put(r, c, ch, CellRole::Arrowhead);
            }
        }
    }
    for (ri, route) in lay.routes.iter().enumerate() {
        if let Some(label) = &route.label {
            let tag = u16::try_from(ri + 1).unwrap_or(u16::MAX);
            place_label(&mut cv, route, label, tag, &edges.owner, w);
        }
    }
    cv.cropped()
}

fn glyph(mask: u8, style: u8) -> char {
    let thick = style == 3;
    match mask {
        m if m & (E | W) == 0 => match style {
            0 => '│',
            1 => '╎',
            2 => '┆',
            _ => '┃',
        },
        m if m & (N | S) == 0 => match style {
            0 => '─',
            1 => '╌',
            2 => '┄',
            _ => '━',
        },
        m => {
            let (light, heavy) = match m {
                m if m == E | S => ('┌', '┏'),
                m if m == S | W => ('┐', '┓'),
                m if m == N | E => ('└', '┗'),
                m if m == N | W => ('┘', '┛'),
                m if m == N | E | S => ('├', '┣'),
                m if m == N | S | W => ('┤', '┫'),
                m if m == E | S | W => ('┬', '┳'),
                m if m == N | E | W => ('┴', '┻'),
                _ => ('┼', '╋'),
            };
            if thick {
                heavy
            } else {
                light
            }
        }
    }
}

fn draw_subgraph(cv: &mut Canvas, r: &Rect) {
    let (r0, c0) = (r.row, r.col);
    let (r1, c1) = (r.row + r.h - 1, r.col + r.w - 1);
    for c in c0 + 1..c1 {
        cv.put(r0, c, '─', CellRole::SubgraphBorder);
        cv.put(r1, c, '─', CellRole::SubgraphBorder);
    }
    for row in r0 + 1..r1 {
        cv.put(row, c0, '│', CellRole::SubgraphBorder);
        cv.put(row, c1, '│', CellRole::SubgraphBorder);
    }
    cv.put(r0, c0, '┌', CellRole::SubgraphBorder);
    cv.put(r0, c1, '┐', CellRole::SubgraphBorder);
    cv.put(r1, c0, '└', CellRole::SubgraphBorder);
    cv.put(r1, c1, '┘', CellRole::SubgraphBorder);
}

/// Draw the title on the top border, in a stretch free of edges that cross the border.
fn draw_title(cv: &mut Canvas, r: &Rect, title: &str) {
    let full = fit_label(title, usize::try_from(r.w - 6).unwrap_or(0));
    if full.is_empty() {
        return;
    }
    let tw = i32::try_from(display_width(&full)).unwrap_or(0);
    // Free stretches between crossings: (start, length) over columns c0+2 .. c1-1.
    let (first, end) = (r.col + 2, r.col + r.w - 2);
    let mut stretches: Vec<(i32, i32)> = Vec::new();
    let mut start = first;
    for c in first..=end {
        if c == end || cv.role_at(r.row, c) == Some(CellRole::Edge) {
            if c > start {
                stretches.push((start, c - start));
            }
            start = c + 1;
        }
    }
    // Prefer a stretch where the whole title fits; otherwise the title wins over the crossing.
    let col = stretches
        .iter()
        .find(|&&(_, len)| len >= tw + 2)
        .map_or(first, |&(c, _)| c);
    cv.put(r.row, col, ' ', CellRole::SubgraphBorder);
    cv.put_str(r.row, col + 1, &full, CellRole::SubgraphTitle);
    cv.put(r.row, col + 1 + tw, ' ', CellRole::SubgraphBorder);
}

fn draw_node(cv: &mut Canvas, r: &Rect, shape: Shape, label: &str) {
    let (r0, c0) = (r.row, r.col);
    let (r1, c1) = (r.row + r.h - 1, r.col + r.w - 1);
    let b = CellRole::NodeBorder;
    let (tl, tr, bl, br) = match shape {
        Shape::Box => ('┌', '┐', '└', '┘'),
        Shape::Round | Shape::Stadium | Shape::Circle => ('╭', '╮', '╰', '╯'),
        Shape::Diamond => ('╱', '╲', '╲', '╱'),
    };
    let (left, right) = match shape {
        Shape::Stadium => ('(', ')'),
        Shape::Diamond => ('<', '>'),
        _ => ('│', '│'),
    };
    let (inset, edge_ch) = if shape == Shape::Diamond {
        (1, '─')
    } else {
        (0, '─')
    };
    for c in c0 + inset + 1..c1 - inset {
        cv.put(r0, c, edge_ch, b);
        cv.put(r1, c, edge_ch, b);
    }
    cv.put(r0, c0 + inset, tl, b);
    cv.put(r0, c1 - inset, tr, b);
    cv.put(r1, c0 + inset, bl, b);
    cv.put(r1, c1 - inset, br, b);
    let mid = r0 + 1;
    cv.put(mid, c0, left, b);
    cv.put(mid, c1, right, b);
    let inner = r.w - 2;
    for c in c0 + 1..c1 {
        cv.put(mid, c, ' ', CellRole::NodeText);
    }
    let lw = i32::try_from(display_width(label)).unwrap_or(0);
    let start = c0 + 1 + (inner - lw).max(0) / 2;
    cv.put_str(mid, start, label, CellRole::NodeText);
}

fn blank(cv: &Canvas, r: i32, c: i32) -> bool {
    r >= 0
        && c >= 0
        && usize::try_from(r).is_ok_and(|r| r < cv.height())
        && usize::try_from(c).is_ok_and(|c| c < cv.width())
        && cv.role_at(r, c).is_none()
}

#[allow(clippy::too_many_lines)]
fn place_label(
    cv: &mut Canvas,
    route: &super::layout::Route,
    label: &str,
    tag: u16,
    owner: &[u16],
    uw: usize,
) {
    let lw = i32::try_from(display_width(label)).unwrap_or(0);
    let pts = &route.points;
    // Candidate 1: on a horizontal run of this edge, centred, with a space each side.
    let mut horiz: Vec<(i32, i32, i32)> = pts
        .windows(2)
        .filter(|p| p[0].0 == p[1].0 && p[0].1 != p[1].1)
        .map(|p| (p[0].0, p[0].1.min(p[1].1), p[0].1.max(p[1].1)))
        .collect();
    horiz.sort_by_key(|&(_, a, b)| std::cmp::Reverse(b - a));
    for &(r, a, b) in &horiz {
        let room = b - a - 1;
        if room < lw + 2 {
            continue;
        }
        let start = a + 1 + (room - (lw + 2)) / 2;
        let ok = (start..start + lw + 2).all(|c| {
            let idx = usize::try_from(r)
                .ok()
                .and_then(|ru| usize::try_from(c).ok().map(|cu| ru * uw + cu));
            cv.role_at(r, c).is_none()
                || (cv.role_at(r, c) == Some(CellRole::Edge)
                    && idx.and_then(|i| owner.get(i)).copied() == Some(tag))
        });
        if ok {
            cv.put(r, start, ' ', CellRole::EdgeLabel);
            cv.put_str(r, start + 1, label, CellRole::EdgeLabel);
            cv.put(r, start + 1 + lw, ' ', CellRole::EdgeLabel);
            return;
        }
    }
    // Candidate 2: beside a vertical run (right, then left), preferring the source side.
    let mut verts: Vec<(i32, i32, i32)> = pts
        .windows(2)
        .filter(|p| p[0].1 == p[1].1 && p[0].0 != p[1].0)
        .map(|p| (p[0].1, p[0].0, p[1].0))
        .collect();
    verts.sort_by_key(|&(_, a, b)| std::cmp::Reverse((b - a).abs()));
    for strict in [true, false] {
        for &(c, r1, r2) in &verts {
            let rows: Vec<i32> = if r1 <= r2 {
                (r1..=r2).collect()
            } else {
                (r2..=r1).rev().collect()
            };
            let skip = usize::from(rows.len() >= 3);
            for &r in rows.iter().skip(skip) {
                let right_ok = |cv: &Canvas| (c + 1..=c + 2 + lw).all(|x| blank(cv, r, x));
                let left_ok = |cv: &Canvas| (c - 2 - lw..c).all(|x| blank(cv, r, x));
                let right_loose = |cv: &Canvas| {
                    (c + 2..c + 2 + lw).all(|x| {
                        blank(cv, r, x) || (cv.role_at(r, x) == Some(CellRole::Edge) && !strict)
                    })
                };
                if strict && right_ok(cv) || !strict && right_loose(cv) {
                    cv.put_str(r, c + 2, label, CellRole::EdgeLabel);
                    return;
                }
                if strict && left_ok(cv) {
                    cv.put_str(r, c - 1 - lw, label, CellRole::EdgeLabel);
                    return;
                }
            }
        }
        if strict {
            // Candidate 3 (still strict): above a horizontal run.
            for &(r, a, _) in &horiz {
                if (a + 1..=a + 1 + lw).all(|x| blank(cv, r - 1, x)) {
                    cv.put_str(r - 1, a + 1, label, CellRole::EdgeLabel);
                    return;
                }
            }
        }
    }
}
