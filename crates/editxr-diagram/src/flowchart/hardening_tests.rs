use std::fmt::Write as _;
use std::time::{Duration, Instant};

use super::*;

fn is_unsafe(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

#[test]
fn errors_and_drawings_never_carry_terminal_control_characters() {
    let sources = [
        "graph TD\nA --> \x1b]0;pwned\x07",
        "\x1b]52;c;AAAA\x07graph",
        "graph \x1b[31mTD",
        "graph TD\nsubgraph \x1b]0;x\x07[T\nA --> B",
        "graph TD\nsubgraph \x1b]0;x\x07[T]\nA --> B",
        "graph TD\nA --> B[\x1b]0;x\x07\u{202e}label]; \u{202e}\u{9b}!!",
        "graph TD\nA -->|\x1b[2J\u{2066}x| B",
        "graph TD\n\u{9d}0;x\u{9c} --> B",
    ];
    for src in sources {
        match render(src) {
            Ok(r) => {
                let text = r.to_plain_text();
                assert!(
                    !text.chars().any(|c| c != '\n' && is_unsafe(c)),
                    "drawing: {src:?}"
                );
            }
            Err(e) => {
                for s in [e.to_string(), e.detail()] {
                    assert!(!s.chars().any(is_unsafe), "error {s:?} for {src:?}");
                }
            }
        }
    }
}

#[test]
fn labels_are_capped_at_parse_time() {
    let big = "x".repeat(100_000);
    let g = parse(&format!("graph TD\nA[{big}] -->|{big}| B")).unwrap();
    assert!(g.nodes[0].label.chars().count() <= 65);
    assert!(g.edges[0].label.as_ref().unwrap().chars().count() <= 65);
}

#[test]
fn huge_edge_label_fan_finishes_quickly() {
    let label = "L".repeat(240_000);
    let lhs: Vec<String> = (0..20).map(|i| format!("a{i}")).collect();
    let rhs: Vec<String> = (0..20).map(|i| format!("c{i}")).collect();
    let src = format!(
        "graph TD\n{} -->|{label}| {}\n",
        lhs.join(" & "),
        rhs.join(" & ")
    );
    let t = Instant::now();
    let r = render(&src);
    // Load-safe stall ceiling: the guarded defect (super-linear layout of the capped label fan)
    // runs for minutes, not for a sub-second budget a loaded host can exceed.
    assert!(
        t.elapsed() < Duration::from_secs(120),
        "took {:?}",
        t.elapsed()
    );
    assert!(
        r.is_ok() || matches!(r, Err(FlowError::TooLarge(_))),
        "{:?}",
        r.as_ref().err()
    );
}

#[test]
fn long_chain_with_many_long_labelled_edges_finishes_quickly() {
    let mut src = String::from("graph TD\n");
    for i in 0..149 {
        let _ = writeln!(src, "n{i} --> n{}", i + 1);
    }
    let label = "M".repeat(400);
    for i in 0..250 {
        let _ = writeln!(src, "n{} -->|{label}| n{}", i % 40, 60 + i % 90);
    }
    let t = Instant::now();
    let r = render(&src);
    // Load-safe stall ceiling: the guarded defect (super-linear layout of the capped label fan)
    // runs for minutes, not for a sub-second budget a loaded host can exceed.
    assert!(
        t.elapsed() < Duration::from_secs(120),
        "took {:?}",
        t.elapsed()
    );
    assert!(r.is_ok() || matches!(r, Err(FlowError::TooLarge(_))));
}

#[test]
fn canvas_never_exceeds_max_cols_even_with_edge_labels() {
    for kids in 4..=16 {
        let mut src = String::from("graph TD\nR[Root]\n");
        for k in 0..kids {
            let _ = writeln!(src, "R -->|{}| K{k}[kid number {k}]", "l".repeat(24));
            let _ = writeln!(src, "K{k} --> Z");
        }
        if let Ok(r) = render(&src) {
            assert!(
                r.canvas.width() <= MAX_COLS as usize,
                "{kids} kids: {}",
                r.canvas.width()
            );
        }
    }
}

#[test]
fn cosmetic_keywords_used_as_node_ids_are_not_silently_dropped() {
    let g = parse("graph TD\nclass --> B\nstyle --> C").unwrap();
    assert_eq!(g.edges.len(), 2);
    assert!(parse("graph TD\nstyle A fill:#f9f,stroke:#333\nA --> B").is_ok());
}

#[test]
fn drawing_taller_than_the_fence_falls_back_to_the_compact_chain() {
    use crate::preview::{render_mermaid_view, DiagramConfig};
    let src = "graph TD\nA --> B --> C --> D\n";
    let cfg = DiagramConfig::default();
    let tall = render_mermaid_view(src, 100, 40, &cfg).unwrap();
    assert!(tall.roles.is_some());
    let short = render_mermaid_view(src, 100, 6, &cfg).unwrap();
    assert!(short.roles.is_none());
    assert!(
        short.text.lines().next().unwrap().contains("compact chain"),
        "{}",
        short.text
    );
}
