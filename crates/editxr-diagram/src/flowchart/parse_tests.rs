use super::*;
use std::fmt::Write as _;

fn ids(g: &Graph) -> Vec<&str> {
    g.nodes.iter().map(|n| n.id.as_str()).collect()
}

#[test]
fn parses_header_directions() {
    for (head, dir) in [
        ("graph TD", Direction::TopDown),
        ("graph TB", Direction::TopDown),
        ("flowchart LR", Direction::LeftRight),
        ("flowchart RL", Direction::RightLeft),
        ("graph BT", Direction::BottomUp),
        ("graph", Direction::TopDown),
    ] {
        let g = parse(&format!("{head}\nA --> B")).unwrap();
        assert_eq!(g.direction, dir, "{head}");
    }
}

#[test]
fn parses_chain_and_shapes() {
    let g = parse("graph TD\nA[Box] --> B(Round) --> C([Pill]) --> D{Pick} --> E((Dot)) --> F")
        .unwrap();
    assert_eq!(ids(&g), ["A", "B", "C", "D", "E", "F"]);
    let shapes: Vec<_> = g.nodes.iter().map(|n| n.shape).collect();
    assert_eq!(
        shapes,
        [
            Shape::Box,
            Shape::Round,
            Shape::Stadium,
            Shape::Diamond,
            Shape::Circle,
            Shape::Box
        ]
    );
    assert_eq!(g.nodes[0].label, "Box");
    assert_eq!(g.nodes[5].label, "F");
    assert_eq!(g.edges.len(), 5);
}

#[test]
fn parses_edge_styles_and_labels() {
    let g = parse(
        "flowchart LR\nA -->|yes| B\nA --- C\nA -.-> D\nA ==> E\nA -- why not --> F\nA -.- G\nA === H",
    )
    .unwrap();
    let e = &g.edges;
    assert_eq!(e[0].label.as_deref(), Some("yes"));
    assert!(e[0].arrow);
    assert!(!e[1].arrow);
    assert_eq!(e[2].style, EdgeStyle::Dotted);
    assert_eq!(e[3].style, EdgeStyle::Thick);
    assert_eq!(e[4].label.as_deref(), Some("why not"));
    assert!(e[4].arrow);
    assert!(!e[5].arrow && e[5].style == EdgeStyle::Dotted);
    assert!(!e[6].arrow && e[6].style == EdgeStyle::Thick);
}

#[test]
fn parses_ampersand_groups() {
    let g = parse("graph TD\nA & B --> C & D").unwrap();
    assert_eq!(g.edges.len(), 4);
}

#[test]
fn parses_nested_subgraphs_and_comments() {
    let g = parse(
        "graph TD\n%% a comment\nsubgraph Outer[Outer box]\n A --> B\n subgraph Inner\n  C\n end\nend\nB --> D",
    )
    .unwrap();
    assert_eq!(g.subgraphs.len(), 2);
    assert_eq!(g.subgraphs[0].title, "Outer box");
    assert_eq!(g.subgraphs[1].parent, Some(0));
    assert_eq!(g.nodes[0].subgraph, Some(0));
    assert_eq!(g.nodes[2].subgraph, Some(1));
    assert_eq!(g.nodes[3].subgraph, None);
}

#[test]
fn later_subgraph_mention_claims_an_earlier_node() {
    let g = parse("graph TD\nA --> B\nsubgraph S\n B\nend").unwrap();
    assert_eq!(g.nodes[1].subgraph, Some(0));
    assert_eq!(g.nodes[0].subgraph, None);
}

#[test]
fn semicolons_and_quotes() {
    let g = parse("graph TD; A[\"x; y\"] --> B; B --> C").unwrap();
    assert_eq!(g.nodes[0].label, "x; y");
    assert_eq!(g.edges.len(), 2);
}

#[test]
fn unsupported_syntax_is_a_clear_error() {
    for src in [
        "sequenceDiagram\nA->>B: hi",
        "graph TD\nA <--> B",
        "graph TD\nA --> B[(db)]",
        "graph TD\nA --> !!",
        "graph XX\nA --> B",
        "graph TD\nend",
        "graph TD\nA -- text",
    ] {
        assert!(
            matches!(parse(src), Err(FlowError::Unsupported(_))),
            "{src}"
        );
    }
}

#[test]
fn unclosed_subgraph_is_unsupported() {
    let err = parse("graph TD\nsubgraph S\nA --> B").unwrap_err();
    assert!(matches!(&err, FlowError::Unsupported(m) if m.contains("unclosed subgraph")));
}

#[test]
fn empty_graph_is_empty_error() {
    assert_eq!(parse("graph TD\n"), Err(FlowError::Empty));
    assert_eq!(parse(""), Err(FlowError::Empty));
    assert_eq!(parse("graph TD\n%% only a comment"), Err(FlowError::Empty));
}

#[test]
fn ten_thousand_nodes_terminate_with_too_large() {
    let mut src = String::from("graph TD\n");
    for i in 0..10_000 {
        let _ = writeln!(src, "n{i} --> n{}", i + 1);
    }
    assert!(matches!(parse(&src), Err(FlowError::TooLarge(_))));
    let one_line = format!(
        "graph TD\n{}",
        (0..10_000)
            .map(|i| format!("n{i}"))
            .collect::<Vec<_>>()
            .join(" --> ")
    );
    assert!(matches!(parse(&one_line), Err(FlowError::TooLarge(_))));
}

#[test]
fn hostile_fragments_never_panic() {
    for src in [
        "graph TD\nA[",
        "graph TD\nA((",
        "graph TD\nA -->|",
        "graph TD\n-->",
        "graph TD\n&",
        "graph TD\nA &",
        "graph TD\nA[\"",
        "graph TD\nsubgraph",
        "graph TD\nA -- ",
        "graph TD\nA ==",
        "graph TD\nA -.",
        "graph TD\n\u{0}\u{1}",
        "graph TD\nA --> B -->",
        "graph TD\nA(([x]",
        "graph TD\nA:::",
    ] {
        let _ = parse(src);
    }
}
