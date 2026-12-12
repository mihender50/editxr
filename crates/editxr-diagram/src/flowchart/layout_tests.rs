use super::layout::{layout, Layout, Rect};
use super::parse::{parse, FlowError};
use std::fmt::Write as _;

fn lay(src: &str) -> Layout {
    layout(&parse(src).unwrap()).unwrap()
}

fn overlap(a: &Rect, b: &Rect) -> bool {
    a.row < b.row + b.h && b.row < a.row + a.h && a.col < b.col + b.w && b.col < a.col + a.w
}

fn assert_sane(l: &Layout) {
    for (i, a) in l.nodes.iter().enumerate() {
        assert!(a.row >= 0 && a.col >= 0);
        for b in &l.nodes[i + 1..] {
            assert!(!overlap(a, b), "nodes overlap: {a:?} {b:?}");
        }
    }
    for rt in &l.routes {
        for w in rt.points.windows(2) {
            assert!(w[0].0 == w[1].0 || w[0].1 == w[1].1, "diagonal segment");
        }
        // routes never run through a node box
        for w in rt.points.windows(2) {
            let (r0, r1) = (w[0].0.min(w[1].0), w[0].0.max(w[1].0));
            let (c0, c1) = (w[0].1.min(w[1].1), w[0].1.max(w[1].1));
            let seg = Rect {
                row: r0,
                col: c0,
                h: r1 - r0 + 1,
                w: c1 - c0 + 1,
            };
            for n in &l.nodes {
                assert!(!overlap(&seg, n), "route crosses a node: {seg:?} {n:?}");
            }
        }
    }
}

#[test]
fn chain_gets_increasing_layers() {
    let l = lay("graph TD\nA --> B --> C");
    assert_eq!(l.layers, [0, 1, 2]);
    assert!(l.nodes[0].row < l.nodes[1].row && l.nodes[1].row < l.nodes[2].row);
    assert_sane(&l);
}

#[test]
fn longest_path_layering_and_long_edges_route_around_nodes() {
    let l = lay("graph TD\nA --> B --> C\nA --> C");
    assert_eq!(l.layers, [0, 1, 2]);
    assert_sane(&l);
}

#[test]
fn branch_and_merge_share_layers() {
    let l = lay("graph TD\nA --> B & C\nB --> D\nC --> D");
    assert_eq!(l.layers, [0, 1, 1, 2]);
    assert_eq!(l.nodes[1].row, l.nodes[2].row);
    assert_ne!(l.nodes[1].col, l.nodes[2].col);
    assert_sane(&l);
}

#[test]
fn cycles_are_broken_deterministically_with_a_back_edge() {
    let l = lay("graph TD\nA --> B --> C --> A");
    assert_eq!(l.layers, [0, 1, 2]);
    let back: Vec<usize> = l.routes.iter().filter(|r| r.back).map(|r| r.edge).collect();
    assert_eq!(back, [2]);
    assert_sane(&l);
    let again = lay("graph TD\nA --> B --> C --> A");
    assert_eq!(l, again);
}

#[test]
fn self_loops_and_duplicate_edges_are_ignored() {
    let l = lay("graph TD\nA --> A\nA --> B\nA --> B");
    assert_eq!(l.routes.len(), 1);
}

#[test]
fn lr_lays_layers_out_as_columns_and_td_as_rows() {
    let td = lay("graph TD\nA --> B");
    let lr = lay("graph LR\nA --> B");
    assert!(td.nodes[1].row > td.nodes[0].row);
    assert!(lr.nodes[1].col > lr.nodes[0].col);
    assert_eq!(lr.nodes[1].row, lr.nodes[0].row);
    let bt = lay("graph BT\nA --> B");
    assert!(bt.nodes[1].row < bt.nodes[0].row);
    let rl = lay("graph RL\nA --> B");
    assert!(rl.nodes[1].col < rl.nodes[0].col);
}

#[test]
fn subgraph_box_surrounds_members_and_excludes_others() {
    let l = lay("graph TD\nA --> B --> C\nsubgraph S[Box]\nB\nend");
    let s = l.subgraphs[0].expect("boxed");
    assert!(s.row < l.nodes[1].row && s.row + s.h > l.nodes[1].row + l.nodes[1].h);
    assert!(!overlap(&s, &l.nodes[0]) && !overlap(&s, &l.nodes[2]));
}

#[test]
fn oversize_drawings_are_refused_not_allocated() {
    let mut src = String::from("graph TD\n");
    for i in 0..40 {
        let _ = writeln!(src, "n{i} --> n{}", i + 1);
    }
    let err = layout(&parse(&src).unwrap()).unwrap_err();
    assert!(matches!(err, FlowError::TooLarge(_)));
    let wide = format!(
        "graph LR\nA --> {}",
        (0..40)
            .map(|i| format!("n{i}"))
            .collect::<Vec<_>>()
            .join(" & ")
    );
    assert!(matches!(
        layout(&parse(&wide).unwrap()),
        Err(FlowError::TooLarge(_))
    ));
}

#[test]
fn maximum_size_graphs_terminate() {
    let mut src = String::from("graph TD\n");
    for i in 0..199 {
        let _ = write!(
            src,
            "n{i} --> n{}
n{i} --> n{}
",
            i + 1,
            (i * 7 + 3) % 200
        );
    }
    let _ = layout(&parse(&src).unwrap());
}
