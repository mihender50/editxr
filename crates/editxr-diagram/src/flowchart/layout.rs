//! Layered layout: cycle breaking, longest-path layering, barycenter ordering,
//! cross-axis placement and orthogonal edge routing. Pure and bounded.

// Index loops here address several parallel per-vertex tables at once; iterator forms
// would obscure the algorithm.
#![allow(clippy::needless_range_loop)]

use std::collections::HashSet;

use super::canvas::{display_width, fit_label};
use super::parse::{Direction, EdgeStyle, FlowError, Graph, Shape};

/// Maximum drawing width in columns.
pub const MAX_COLS: i32 = 120;
/// Maximum drawing height in rows.
pub const MAX_ROWS: i32 = 60;
/// Maximum widths of labels shown inside nodes and on edges.
pub const MAX_NODE_LABEL_COLS: usize = 28;
/// Maximum width of an edge label.
pub const MAX_EDGE_LABEL_COLS: usize = 24;
const MAX_DUMMIES: usize = 2_000;
const SWEEPS: usize = 8;

/// Inclusive-origin rectangle in canvas cells (row, col, height, width).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    /// Top row.
    pub row: i32,
    /// Left column.
    pub col: i32,
    /// Height.
    pub h: i32,
    /// Width.
    pub w: i32,
}

impl Rect {
    fn intersects(&self, o: &Rect) -> bool {
        self.row < o.row + o.h
            && o.row < self.row + self.h
            && self.col < o.col + o.w
            && o.col < self.col + self.w
    }

    fn union(&self, o: &Rect) -> Rect {
        let r0 = self.row.min(o.row);
        let c0 = self.col.min(o.col);
        let r1 = (self.row + self.h).max(o.row + o.h);
        let c1 = (self.col + self.w).max(o.col + o.w);
        Rect {
            row: r0,
            col: c0,
            h: r1 - r0,
            w: c1 - c0,
        }
    }

    fn grow(&self, by: i32) -> Rect {
        Rect {
            row: self.row - by,
            col: self.col - by,
            h: self.h + 2 * by,
            w: self.w + 2 * by,
        }
    }
}

/// A routed edge, in canvas coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    /// Index into `Graph::edges`.
    pub edge: usize,
    /// Corner points `(row, col)`; consecutive points share a row or a column.
    pub points: Vec<(i32, i32)>,
    /// Edge points against the layer flow (a cycle-closing edge).
    pub back: bool,
    /// Cell and arrow glyph of the arrowhead, if the edge has one.
    pub arrow: Option<((i32, i32), char)>,
    /// Label (already shortened), if any.
    pub label: Option<String>,
    /// Line style.
    pub style: EdgeStyle,
}

/// Geometry for the whole diagram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// Rectangle of every node, indexed like `Graph::nodes`.
    pub nodes: Vec<Rect>,
    /// Shortened node labels.
    pub labels: Vec<String>,
    /// Layer of every node.
    pub layers: Vec<usize>,
    /// Routed edges.
    pub routes: Vec<Route>,
    /// Subgraph rectangles (`None` when empty or dropped).
    pub subgraphs: Vec<Option<Rect>>,
    /// Human readable notes (for example a subgraph that could not be boxed).
    pub notes: Vec<String>,
    /// Geometry width.
    pub width: i32,
    /// Geometry height.
    pub height: i32,
}

struct Hop {
    chain: usize,
    idx: usize,
    lane: usize,
}

struct Chain {
    edge: usize,
    verts: Vec<usize>,
    back: bool,
}

fn node_size(shape: Shape, label: &str) -> (i32, i32) {
    let tw = i32::try_from(display_width(label)).unwrap_or(0);
    let w = match shape {
        Shape::Circle => tw + 6,
        _ => tw + 4,
    };
    (w.max(5), 3)
}

fn count_i32(n: usize) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX)
}

/// Lay out `graph`.
///
/// # Errors
///
/// [`FlowError::TooLarge`] when the drawing would exceed the canvas limits.
#[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
pub fn layout(graph: &Graph) -> Result<Layout, FlowError> {
    let n = graph.nodes.len();
    let vertical = matches!(graph.direction, Direction::TopDown | Direction::BottomUp);
    let labels: Vec<String> = graph
        .nodes
        .iter()
        .map(|nd| fit_label(&nd.label, MAX_NODE_LABEL_COLS))
        .collect();
    let sizes: Vec<(i32, i32)> = graph
        .nodes
        .iter()
        .zip(&labels)
        .map(|(nd, l)| node_size(nd.shape, l))
        .collect();

    // Fit every edge label once; hops and routes reuse the result.
    let edge_labels: Vec<Option<String>> = graph
        .edges
        .iter()
        .map(|e| {
            e.label
                .as_deref()
                .map(|l| fit_label(l, MAX_EDGE_LABEL_COLS))
                .filter(|l| !l.is_empty())
        })
        .collect();
    let edge_lw: Vec<i32> = edge_labels
        .iter()
        .map(|l| l.as_deref().map_or(0, |l| count_i32(display_width(l))))
        .collect();

    // Usable edges: no self loops, no exact duplicates.
    let mut seen = HashSet::new();
    let edges: Vec<usize> = (0..graph.edges.len())
        .filter(|&i| {
            let e = &graph.edges[i];
            e.from != e.to && seen.insert((e.from, e.to, e.label.as_deref(), e.style, e.arrow))
        })
        .collect();

    // --- cycle breaking: iterative DFS in node/edge order marks back edges.
    let mut out: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &i in &edges {
        out[graph.edges[i].from].push(i);
    }
    let mut state = vec![0_u8; n];
    let mut reversed = vec![false; graph.edges.len()];
    for root in 0..n {
        if state[root] != 0 {
            continue;
        }
        let mut stack: Vec<(usize, usize)> = vec![(root, 0)];
        state[root] = 1;
        while let Some(&mut (u, ref mut k)) = stack.last_mut() {
            if let Some(&ei) = out[u].get(*k) {
                *k += 1;
                let v = graph.edges[ei].to;
                match state[v] {
                    0 => {
                        state[v] = 1;
                        stack.push((v, 0));
                    }
                    1 => reversed[ei] = true,
                    _ => {}
                }
            } else {
                state[u] = 2;
                stack.pop();
            }
        }
    }

    // --- longest-path layering on the acyclic edge set (Kahn, FIFO).
    let dag: Vec<(usize, usize, usize)> = edges
        .iter()
        .map(|&i| {
            let e = &graph.edges[i];
            if reversed[i] {
                (e.to, e.from, i)
            } else {
                (e.from, e.to, i)
            }
        })
        .collect();
    let mut indeg = vec![0_usize; n];
    let mut succ: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &(a, b, _) in &dag {
        indeg[b] += 1;
        succ[a].push(b);
    }
    let mut layer = vec![0_usize; n];
    let mut queue: Vec<usize> = (0..n).filter(|&v| indeg[v] == 0).collect();
    let mut head = 0;
    while head < queue.len() {
        let u = queue[head];
        head += 1;
        for &v in &succ[u] {
            layer[v] = layer[v].max(layer[u] + 1);
            indeg[v] -= 1;
            if indeg[v] == 0 {
                queue.push(v);
            }
        }
    }
    let node_layers = layer.clone();

    // --- vertices: real nodes then dummies for long edges.
    let ancestors = |sg: Option<usize>| -> Vec<usize> {
        let mut chain = Vec::new();
        let mut cur = sg;
        while let Some(s) = cur {
            chain.push(s);
            cur = graph.subgraphs[s].parent;
        }
        chain.reverse();
        chain
    };
    let mut sgp: Vec<Vec<usize>> = graph
        .nodes
        .iter()
        .map(|nd| ancestors(nd.subgraph))
        .collect();
    // Work budget before any per-hop allocation: dummies are the sum of layer spans.
    let span_total: usize = dag
        .iter()
        .map(|&(a, b, _)| layer[b].saturating_sub(layer[a] + 1))
        .sum();
    if span_total > MAX_DUMMIES {
        return Err(FlowError::TooLarge("edges span too many layers".into()));
    }
    let mut vlayer = layer;
    let mut chains: Vec<Chain> = Vec::new();
    let mut dummies = 0_usize;
    for &(a, b, ei) in &dag {
        let mut verts = vec![a];
        let common: Vec<usize> = sgp[a]
            .iter()
            .zip(&sgp[b])
            .take_while(|(x, y)| x == y)
            .map(|(x, _)| *x)
            .collect();
        for l in vlayer[a] + 1..vlayer[b] {
            dummies += 1;
            if dummies > MAX_DUMMIES {
                return Err(FlowError::TooLarge("edges span too many layers".into()));
            }
            vlayer.push(l);
            sgp.push(common.clone());
            verts.push(vlayer.len() - 1);
        }
        verts.push(b);
        chains.push(Chain {
            edge: ei,
            verts,
            back: reversed[ei],
        });
    }
    let vcount = vlayer.len();
    let layer_count = vlayer.iter().copied().max().map_or(1, |m| m + 1);
    let mut up: Vec<Vec<usize>> = vec![Vec::new(); vcount];
    let mut down: Vec<Vec<usize>> = vec![Vec::new(); vcount];
    for c in &chains {
        for w in c.verts.windows(2) {
            down[w[0]].push(w[1]);
            up[w[1]].push(w[0]);
        }
    }

    // --- ordering: barycenter sweeps, keeping subgraph members contiguous.
    let mut order: Vec<Vec<usize>> = vec![Vec::new(); layer_count];
    for v in 0..vcount {
        order[vlayer[v]].push(v);
    }
    let mut posi = vec![0_usize; vcount];
    let refresh = |order: &Vec<Vec<usize>>, posi: &mut Vec<usize>, l: usize| {
        for (i, &v) in order[l].iter().enumerate() {
            posi[v] = i;
        }
    };
    for l in 0..layer_count {
        refresh(&order, &mut posi, l);
    }
    let mut bary = vec![0.0_f64; vcount];
    for _ in 0..SWEEPS {
        for step in 0..2 * layer_count.saturating_sub(1) {
            let (l, nb) = if step < layer_count - 1 {
                (step + 1, &up)
            } else {
                (2 * (layer_count - 1) - step - 1, &down)
            };
            for &v in &order[l] {
                bary[v] = if nb[v].is_empty() {
                    posi[v] as f64
                } else {
                    nb[v].iter().map(|&u| posi[u] as f64).sum::<f64>() / nb[v].len() as f64
                };
            }
            let cur = std::mem::take(&mut order[l]);
            order[l] = order_group(cur, 0, &bary, &sgp);
            refresh(&order, &mut posi, l);
        }
    }

    // --- cross-axis placement.
    let cross_sz: Vec<i32> = (0..vcount)
        .map(|v| {
            if v < n {
                if vertical {
                    sizes[v].0
                } else {
                    sizes[v].1
                }
            } else {
                1
            }
        })
        .collect();
    let main_sz: Vec<i32> = (0..vcount)
        .map(|v| {
            if v < n {
                if vertical {
                    sizes[v].1
                } else {
                    sizes[v].0
                }
            } else {
                1
            }
        })
        .collect();
    let gap = |a: usize, b: usize| -> i32 {
        let common = sgp[a]
            .iter()
            .zip(&sgp[b])
            .take_while(|(x, y)| x == y)
            .count();
        let extra = count_i32(sgp[a].len() - common + sgp[b].len() - common);
        if extra == 0 {
            if a >= n || b >= n {
                2
            } else {
                3
            }
        } else {
            2 * extra + 2
        }
    };
    let mut pos = vec![0_i32; vcount];
    let layer_width =
        |l: usize, pos: &[i32]| -> i32 { order[l].last().map_or(0, |&v| pos[v] + cross_sz[v]) };
    let mut widest = 0;
    for l in 0..layer_count {
        let mut x = 0;
        for (i, &v) in order[l].iter().enumerate() {
            if i > 0 {
                x += gap(order[l][i - 1], v);
            }
            pos[v] = x;
            x += cross_sz[v];
        }
        widest = widest.max(x);
    }
    for l in 0..layer_count {
        let shift = (widest - layer_width(l, &pos)) / 2;
        for &v in &order[l] {
            pos[v] += shift;
        }
    }
    for iter in 0..6 {
        let downward = iter % 2 == 0;
        let layers: Vec<usize> = if downward {
            (1..layer_count).collect()
        } else {
            (0..layer_count.saturating_sub(1)).rev().collect()
        };
        for l in layers {
            let nb = if downward { &up } else { &down };
            let lv = &order[l];
            let mut desired: Vec<i32> = Vec::with_capacity(lv.len());
            for &v in lv {
                // Long edges bend around nodes, so real neighbours decide where a node sits.
                let real: Vec<usize> = nb[v].iter().copied().filter(|&u| u < n).collect();
                let basis: &[usize] = if real.is_empty() { &nb[v] } else { &real };
                if basis.is_empty() {
                    desired.push(pos[v]);
                } else {
                    let sum: i32 = basis.iter().map(|&u| pos[u] + cross_sz[u] / 2).sum();
                    let k = count_i32(basis.len());
                    desired.push((sum + k / 2) / k - cross_sz[v] / 2);
                }
            }
            let len = lv.len();
            let sep = |i: usize| cross_sz[lv[i]] + gap(lv[i], lv[i + 1]);
            let mut fwd = desired.clone();
            for i in 1..len {
                fwd[i] = fwd[i].max(fwd[i - 1] + sep(i - 1));
            }
            let mut bwd = desired.clone();
            for i in (0..len.saturating_sub(1)).rev() {
                bwd[i] = bwd[i].min(bwd[i + 1] - sep(i));
            }
            let mut placed: Vec<i32> = fwd
                .iter()
                .zip(&bwd)
                .map(|(a, b)| (a + b).div_euclid(2))
                .collect();
            for i in 1..len {
                placed[i] = placed[i].max(placed[i - 1] + sep(i - 1));
            }
            for (i, &v) in lv.iter().enumerate() {
                pos[v] = placed[i];
            }
        }
    }
    // --- straighten: move a node toward its neighbours when its row has room.
    for round in 0..4 {
        let downward = round % 2 == 0;
        let layers: Vec<usize> = if downward {
            (1..layer_count).collect()
        } else {
            (0..layer_count.saturating_sub(1)).rev().collect()
        };
        for l in layers {
            let nb = if downward { &up } else { &down };
            for i in 0..order[l].len() {
                let v = order[l][i];
                let real: Vec<usize> = nb[v].iter().copied().filter(|&u| u < n).collect();
                let basis: &[usize] = if real.is_empty() { &nb[v] } else { &real };
                if basis.is_empty() {
                    continue;
                }
                let sum: i32 = basis.iter().map(|&u| pos[u] + cross_sz[u] / 2).sum();
                let k = count_i32(basis.len());
                let target = (sum + k / 2) / k - cross_sz[v] / 2;
                let lo = if i > 0 {
                    let p = order[l][i - 1];
                    pos[p] + cross_sz[p] + gap(p, v)
                } else {
                    i32::MIN
                };
                let hi = if i + 1 < order[l].len() {
                    let q = order[l][i + 1];
                    pos[q] - cross_sz[v] - gap(v, q)
                } else {
                    i32::MAX
                };
                if lo <= hi {
                    pos[v] = target.clamp(lo, hi);
                }
            }
        }
    }

    // --- subgraph repair: push foreign vertices out of each subgraph's cross extent.
    for _ in 0..3 {
        for s in (0..graph.subgraphs.len()).rev() {
            let mut lo = i32::MAX;
            let mut hi = i32::MIN;
            let (mut l0, mut l1) = (usize::MAX, 0);
            for v in 0..vcount {
                if let Some(idx) = sgp[v].iter().position(|&x| x == s) {
                    let pad = 2 * count_i32(sgp[v].len() - idx);
                    lo = lo.min(pos[v] - pad);
                    hi = hi.max(pos[v] + cross_sz[v] - 1 + pad);
                    l0 = l0.min(vlayer[v]);
                    l1 = l1.max(vlayer[v]);
                }
            }
            if lo > hi {
                continue;
            }
            let need = count_i32(display_width(&fit_label(&graph.subgraphs[s].title, 40))) + 6;
            hi = hi.max(lo + need - 1);
            let mid = (lo + hi) / 2;
            for l in l0..=l1 {
                let lv = order[l].clone();
                for (i, &f) in lv.iter().enumerate() {
                    if sgp[f].contains(&s) {
                        continue;
                    }
                    let (fl, fh) = (pos[f], pos[f] + cross_sz[f] - 1);
                    if fh < lo - 1 || fl > hi + 1 {
                        continue;
                    }
                    if fl + fh >= 2 * mid {
                        let delta = hi + 2 - fl;
                        for &w in &lv[i..] {
                            pos[w] += delta;
                        }
                    } else {
                        let delta = fh - (lo - 2);
                        for &w in &lv[..=i] {
                            pos[w] -= delta;
                        }
                    }
                }
            }
        }
    }
    let min_cross = pos.iter().copied().min().unwrap_or(0);
    for p in &mut pos {
        *p -= min_cross;
    }
    let cx = |v: usize| pos[v] + cross_sz[v] / 2;

    // --- subgraph padding rows per layer boundary.
    let mut sg_min = vec![usize::MAX; graph.subgraphs.len()];
    let mut sg_max = vec![0_usize; graph.subgraphs.len()];
    for v in 0..vcount {
        for &s in &sgp[v] {
            sg_min[s] = sg_min[s].min(vlayer[v]);
            sg_max[s] = sg_max[s].max(vlayer[v]);
        }
    }
    let mut end_pad = vec![0_i32; layer_count];
    let mut start_pad = vec![0_i32; layer_count];
    for v in 0..vcount {
        let l = vlayer[v];
        let ends = sgp[v].iter().filter(|&&s| sg_max[s] == l).count();
        let starts = sgp[v].iter().filter(|&&s| sg_min[s] == l).count();
        end_pad[l] = end_pad[l].max(count_i32(ends) * 2);
        start_pad[l] = start_pad[l].max(count_i32(starts) * 2);
    }

    // --- lanes per gap.
    let port = |v: usize, back: bool| -> i32 {
        if back && v < n {
            (cx(v) + 2).min(pos[v] + cross_sz[v] - 2)
        } else {
            cx(v)
        }
    };
    let mut hops_by_gap: Vec<Vec<Hop>> = (0..layer_count).map(|_| Vec::new()).collect();
    for (ci, c) in chains.iter().enumerate() {
        for idx in 0..c.verts.len() - 1 {
            hops_by_gap[vlayer[c.verts[idx]]].push(Hop {
                chain: ci,
                idx,
                lane: 0,
            });
        }
    }
    let mut lanes_per_gap = vec![0_usize; layer_count];
    let mut label_need = vec![0_i32; layer_count];
    let mut labelled = vec![false; layer_count];
    for l in 0..layer_count {
        let mut taken: Vec<Vec<(i32, i32, usize, usize)>> = Vec::new();
        for hop in &mut hops_by_gap[l] {
            let c = &chains[hop.chain];
            let (a, b) = (c.verts[hop.idx], c.verts[hop.idx + 1]);
            let (pa, pb) = (port(a, c.back), port(b, c.back));
            if edge_labels[c.edge].is_some() {
                let lw = edge_lw[c.edge];
                labelled[l] = true;
                label_need[l] = label_need[l].max(if vertical { 0 } else { lw + 3 });
            }
            if pa == pb {
                hop.lane = 0;
                continue;
            }
            let (lo, hi) = (pa.min(pb), pa.max(pb));
            let lane = (0..=taken.len())
                .find(|&k| {
                    taken.get(k).is_none_or(|spans| {
                        spans
                            .iter()
                            .all(|&(l2, h2, s2, d2)| s2 == a || d2 == b || h2 < lo || l2 > hi)
                    })
                })
                .unwrap_or(taken.len());
            if taken.len() <= lane {
                taken.resize_with(lane + 1, Vec::new);
            }
            taken[lane].push((lo, hi, a, b));
            hop.lane = lane;
        }
        lanes_per_gap[l] = taken.len();
    }

    // --- main-axis coordinates.
    let extent: Vec<i32> = (0..layer_count)
        .map(|l| order[l].iter().map(|&v| main_sz[v]).max().unwrap_or(1))
        .collect();
    let mut ms = vec![0_i32; layer_count];
    let mut gap_rows = vec![0_i32; layer_count];
    for l in 0..layer_count.saturating_sub(1) {
        let lanes = count_i32(lanes_per_gap[l]);
        let base = end_pad[l].max(1)
            + lanes
            + start_pad[l + 1].max(1)
            + label_need[l]
            + i32::from(!vertical);
        gap_rows[l] = if labelled[l] && vertical {
            base.max(3)
        } else {
            base
        };
        ms[l + 1] = ms[l] + extent[l] + gap_rows[l];
    }
    let main_total = ms[layer_count - 1] + extent[layer_count - 1];
    let mstart = |v: usize| ms[vlayer[v]] + (extent[vlayer[v]] - main_sz[v]) / 2;
    let (exit_of, entry_of) = {
        let exit = |v: usize| -> i32 {
            if v < n {
                mstart(v) + main_sz[v]
            } else {
                ms[vlayer[v]] + extent[vlayer[v]]
            }
        };
        let entry = |v: usize| -> i32 {
            if v < n {
                mstart(v) - 1
            } else {
                ms[vlayer[v]] - 1
            }
        };
        (exit, entry)
    };

    // screen transform
    let to_screen = |m: i32, c: i32| -> (i32, i32) {
        match graph.direction {
            Direction::TopDown => (m, c),
            Direction::BottomUp => (main_total - 1 - m, c),
            Direction::LeftRight => (c, m),
            Direction::RightLeft => (c, main_total - 1 - m),
        }
    };

    // node rects
    let mut rects: Vec<Rect> = Vec::with_capacity(n);
    for v in 0..n {
        let (m0, m1) = (mstart(v), mstart(v) + main_sz[v] - 1);
        let (c0, c1) = (pos[v], pos[v] + cross_sz[v] - 1);
        let a = to_screen(m0, c0);
        let b = to_screen(m1, c1);
        rects.push(Rect {
            row: a.0.min(b.0),
            col: a.1.min(b.1),
            h: (a.0 - b.0).abs() + 1,
            w: (a.1 - b.1).abs() + 1,
        });
    }
    // dummy rects (only used for subgraph bounds)
    let mut vrects: Vec<Rect> = rects.clone();
    for v in n..vcount {
        let (m0, m1) = (ms[vlayer[v]], ms[vlayer[v]] + extent[vlayer[v]] - 1);
        let a = to_screen(m0, pos[v]);
        let b = to_screen(m1, pos[v]);
        vrects.push(Rect {
            row: a.0.min(b.0),
            col: a.1.min(b.1),
            h: (a.0 - b.0).abs() + 1,
            w: (a.1 - b.1).abs() + 1,
        });
    }

    // routes
    let arrow_fwd = match graph.direction {
        Direction::TopDown => '▼',
        Direction::BottomUp => '▲',
        Direction::LeftRight => '▶',
        Direction::RightLeft => '◀',
    };
    let arrow_back = match graph.direction {
        Direction::TopDown => '▲',
        Direction::BottomUp => '▼',
        Direction::LeftRight => '◀',
        Direction::RightLeft => '▶',
    };
    let mut routes: Vec<Route> = Vec::new();
    let lane_main = |l: usize, k: usize| ms[l] + extent[l] + end_pad[l].max(1) + count_i32(k);
    let mut hop_lookup: Vec<Vec<usize>> = vec![Vec::new(); chains.len()];
    for gap_hops in &hops_by_gap {
        for h in gap_hops {
            let list = &mut hop_lookup[h.chain];
            if list.len() <= h.idx {
                list.resize(h.idx + 1, 0);
            }
            list[h.idx] = h.lane;
        }
    }
    for (ci, c) in chains.iter().enumerate() {
        let e = &graph.edges[c.edge];
        let mut pts_mc: Vec<(i32, i32)> = Vec::new();
        for idx in 0..c.verts.len() - 1 {
            let (a, b) = (c.verts[idx], c.verts[idx + 1]);
            let lane = lane_main(vlayer[a], hop_lookup[ci][idx]);
            let (pa, pb) = (port(a, c.back), port(b, c.back));
            pts_mc.push((exit_of(a), pa));
            if pa != pb {
                pts_mc.push((lane, pa));
                pts_mc.push((lane, pb));
            }
            pts_mc.push((entry_of(b), pb));
        }
        let mut points: Vec<(i32, i32)> = Vec::new();
        for (m, cc) in pts_mc {
            let p = to_screen(m, cc);
            if points.last() != Some(&p) {
                points.push(p);
            }
        }
        let arrow = if e.arrow {
            if c.back {
                points.first().map(|&p| (p, arrow_back))
            } else {
                points.last().map(|&p| (p, arrow_fwd))
            }
        } else {
            None
        };
        routes.push(Route {
            edge: c.edge,
            points,
            back: c.back,
            arrow,
            label: edge_labels[c.edge].clone(),
            style: e.style,
        });
    }
    routes.sort_by_key(|r| r.edge);

    // --- subgraph boxes (children first; ids are declared parent-before-child).
    let mut sg_rect: Vec<Option<Rect>> = vec![None; graph.subgraphs.len()];
    for s in (0..graph.subgraphs.len()).rev() {
        let mut acc: Option<Rect> = None;
        for v in 0..vcount {
            if sgp[v].last() == Some(&s) {
                acc = Some(acc.map_or(vrects[v], |a| a.union(&vrects[v])));
            }
        }
        for t in s + 1..graph.subgraphs.len() {
            if graph.subgraphs[t].parent == Some(s) {
                if let Some(r) = sg_rect[t] {
                    acc = Some(acc.map_or(r, |a| a.union(&r)));
                }
            }
        }
        sg_rect[s] = acc.map(|r| {
            let mut b = r.grow(2);
            let need = count_i32(display_width(&fit_label(&graph.subgraphs[s].title, 40))) + 6;
            if b.w < need {
                b.w = need;
            }
            b
        });
    }
    let mut notes = Vec::new();
    let mut dropped = vec![false; graph.subgraphs.len()];
    for s in 0..graph.subgraphs.len() {
        let Some(r) = sg_rect[s] else { continue };
        let inside = |v: usize| sgp[v].contains(&s);
        let bad_node = (0..n).any(|v| !inside(v) && r.intersects(&rects[v]));
        let bad_sibling = (0..graph.subgraphs.len()).any(|t| {
            let related = |a: usize, b: usize| {
                let mut cur = graph.subgraphs[a].parent;
                while let Some(p) = cur {
                    if p == b {
                        return true;
                    }
                    cur = graph.subgraphs[p].parent;
                }
                false
            };
            t < s
                && !dropped[t]
                && !related(s, t)
                && !related(t, s)
                && sg_rect[t].is_some_and(|o| o.intersects(&r))
        });
        if bad_node || bad_sibling {
            dropped[s] = true;
            notes.push(format!(
                "subgraph \"{}\" is not boxed (its layout overlaps other nodes)",
                fit_label(&graph.subgraphs[s].title, 24)
            ));
        }
    }
    for s in 0..graph.subgraphs.len() {
        if dropped[s] {
            sg_rect[s] = None;
        }
    }

    // --- normalise to the origin and enforce the canvas limit.
    let mut min_r = i32::MAX;
    let mut min_c = i32::MAX;
    let mut max_r = i32::MIN;
    let mut max_c = i32::MIN;
    let mut note = |r: i32, c: i32| {
        min_r = min_r.min(r);
        min_c = min_c.min(c);
        max_r = max_r.max(r);
        max_c = max_c.max(c);
    };
    for r in rects.iter().chain(sg_rect.iter().flatten()) {
        note(r.row, r.col);
        note(r.row + r.h - 1, r.col + r.w - 1);
    }
    for rt in &routes {
        for &(r, c) in &rt.points {
            note(r, c);
        }
    }
    let (width, height) = (max_c - min_c + 1, max_r - min_r + 1);
    if width > MAX_COLS || height > MAX_ROWS {
        return Err(FlowError::TooLarge(format!(
            "drawing needs {width}x{height} cells (limit {MAX_COLS}x{MAX_ROWS})"
        )));
    }
    let shift = |r: &mut Rect| {
        r.row -= min_r;
        r.col -= min_c;
    };
    for r in &mut rects {
        shift(r);
    }
    for r in sg_rect.iter_mut().flatten() {
        shift(r);
    }
    for rt in &mut routes {
        for p in &mut rt.points {
            *p = (p.0 - min_r, p.1 - min_c);
        }
        if let Some((p, _)) = &mut rt.arrow {
            *p = (p.0 - min_r, p.1 - min_c);
        }
    }

    Ok(Layout {
        nodes: rects,
        labels,
        layers: node_layers,
        routes,
        subgraphs: sg_rect,
        notes,
        width,
        height,
    })
}

/// Order `nodes` by barycenter while keeping members of the same subgraph contiguous.
#[allow(clippy::cast_precision_loss)]
fn order_group(nodes: Vec<usize>, depth: usize, bary: &[f64], sgp: &[Vec<usize>]) -> Vec<usize> {
    struct Item {
        key: Option<usize>,
        members: Vec<usize>,
    }
    let mut items: Vec<Item> = Vec::new();
    for v in nodes {
        let key = sgp[v].get(depth).copied();
        match key.and_then(|k| items.iter().position(|it| it.key == Some(k))) {
            Some(i) => items[i].members.push(v),
            None => items.push(Item {
                key,
                members: vec![v],
            }),
        }
    }
    let mean =
        |it: &Item| it.members.iter().map(|&v| bary[v]).sum::<f64>() / it.members.len() as f64;
    let mut keyed: Vec<(f64, Item)> = items.into_iter().map(|it| (mean(&it), it)).collect();
    keyed.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out = Vec::new();
    for (_, it) in keyed {
        if it.key.is_some() {
            out.extend(order_group(it.members, depth + 1, bary, sgp));
        } else {
            out.extend(it.members);
        }
    }
    out
}
