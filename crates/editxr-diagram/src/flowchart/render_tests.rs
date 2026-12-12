use std::fmt::Write as _;

use super::*;

/// Compare against `golden/<name>.txt`; `UPDATE_GOLDEN=1` rewrites the snapshot.
fn golden(name: &str, source: &str) {
    let got = render(source).unwrap().to_plain_text();
    let path = format!(
        "{}/src/flowchart/golden/{name}.txt",
        env!("CARGO_MANIFEST_DIR")
    );
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, &got).unwrap();
    }
    let want = std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("missing golden {path}"));
    assert_eq!(
        got, want,
        "golden {name} differs; rerun with UPDATE_GOLDEN=1 to review"
    );
}

#[test]
fn golden_linear_chain() {
    golden(
        "linear_chain",
        "graph TD\nA[Start] --> B[Middle] --> C[End]\n",
    );
}

#[test]
fn golden_branch_and_merge() {
    golden(
        "branch_merge",
        "graph TD\nA[Plan] --> B[Build] & C[Docs]\nB --> D[Ship]\nC --> D\n",
    );
}

#[test]
fn golden_decision_with_labels() {
    golden(
        "decision_labels",
        "graph TD\nA([Start]) --> B{Is it ready?}\nB -->|yes| C[Ship it]\nB -->|no| D[Keep working]\n",
    );
}

#[test]
fn golden_cycle() {
    golden(
        "cycle",
        "graph TD\nA[Fetch] --> B[Parse] --> C[Check]\nC -->|retry| A\nC --> D([Done])\n",
    );
}

#[test]
fn golden_left_to_right() {
    golden(
        "lr",
        "flowchart LR\nA[rope] --> B[parser] --> C[projection] --> D[terminal]\n",
    );
}

#[test]
fn golden_left_to_right_branches() {
    golden("lr_branches", "graph LR\nA --> B & C\nB --> D\nC --> D\n");
}

#[test]
fn golden_bottom_up_and_right_to_left() {
    golden("bt", "graph BT\nA[Base] --> B[Mid] --> C[Top]\n");
    golden("rl", "graph RL\nA -->|go| B --> C\nB -.-> D\nC ==> D\n");
}

#[test]
fn golden_subgraph() {
    golden(
        "subgraph",
        "flowchart TD\nStart([Start]) --> Work\nsubgraph Worker[Save worker]\n  Work[Write file] --> Verify[Verify]\nend\nVerify --> Done([Done])\n",
    );
}

#[test]
fn golden_nested_subgraphs() {
    golden(
        "nested_subgraphs",
        "graph TD\nsubgraph Outer\n  subgraph Inner\n    A --> B\n  end\n  B --> C\nend\nC --> D\n",
    );
}

#[test]
fn golden_wide_characters() {
    golden(
        "wide",
        "graph TD\n用户[用户登录] --> 服务[服务器 ✓]\n服务 --> DB((数据库))\n",
    );
}

#[test]
fn golden_shapes() {
    golden(
        "shapes",
        "graph LR\nA[Box] --> B(Round) --> C([Stadium]) --> D{Diamond} --> E((Circle))\n",
    );
}

#[test]
fn golden_long_label_is_truncated_with_an_ellipsis() {
    golden(
        "long_label",
        "graph TD\nA[A very long node label that should be truncated with an ellipsis because it is long] --> B\n",
    );
}

#[test]
fn golden_long_edge_routes_around_nodes() {
    golden(
        "long_edge",
        "graph TD\nA --> B & C & D\nB --> E\nC --> E\nD --> E\nA --> E\n",
    );
}

#[test]
fn golden_editxr_save_flow() {
    golden(
        "save_flow",
        include_str!("../../../../docs/assets/readme/mermaid-save-flow.mmd"),
    );
}

#[test]
fn rendering_is_deterministic() {
    let src = include_str!("../../../../docs/assets/readme/mermaid-save-flow.mmd");
    assert_eq!(render(src).unwrap(), render(src).unwrap());
    let cyc = "graph LR\nA --> B --> C --> A\nC --> D\nD --> B\n";
    assert_eq!(render(cyc).unwrap(), render(cyc).unwrap());
}

#[test]
fn cells_carry_roles_for_theming() {
    let r = render("graph TD\nsubgraph S[Group]\nA[One] -->|go| B[Two]\nend\n").unwrap();
    let roles: std::collections::HashSet<_> = r
        .canvas
        .role_rows()
        .into_iter()
        .flatten()
        .flatten()
        .collect();
    for want in [
        CellRole::NodeBorder,
        CellRole::NodeText,
        CellRole::Edge,
        CellRole::Arrowhead,
        CellRole::SubgraphBorder,
        CellRole::SubgraphTitle,
        CellRole::EdgeLabel,
    ] {
        assert!(
            roles.contains(&want),
            "missing {want:?} in\n{}",
            r.to_plain_text()
        );
    }
}

#[test]
fn every_row_is_within_the_canvas_limits() {
    let r = render("graph TD\nA --> B --> C\n").unwrap();
    assert!(r.canvas.width() <= MAX_COLS as usize && r.canvas.height() <= MAX_ROWS as usize);
}

#[test]
fn oversize_drawing_is_refused_by_render_fit() {
    let src = "graph LR\nA[rope] --> B[parser] --> C[projection] --> D[terminal]\n";
    assert!(render_fit(src, 80).is_ok());
    let err = render_fit(src, 20).unwrap_err();
    assert!(
        matches!(&err, FlowError::TooLarge(m) if m.contains("columns wide")),
        "{err}"
    );
    let mut tall = String::from("graph TD\n");
    for i in 0..40 {
        let _ = writeln!(tall, "n{i} --> n{}", i + 1);
    }
    assert!(matches!(render(&tall), Err(FlowError::TooLarge(_))));
}

#[test]
fn hostile_inputs_terminate_without_panicking() {
    let mut big = String::from("graph TD\n");
    for i in 0..10_000 {
        let _ = writeln!(big, "n{i} --> n{}", i + 1);
    }
    assert!(render(&big).is_err());
    let mut dense = String::from("graph LR\n");
    for i in 0..200 {
        let _ = writeln!(
            dense,
            "n{i} --> n{} & n{}",
            (i + 1) % 200,
            (i * 13 + 5) % 200
        );
    }
    let _ = render(&dense);
    for src in [
        "graph TD\nsubgraph S\nA --> B",
        "graph TD",
        "",
        "graph TD\nA --> ",
        "flowchart LR\nA --> B\nB --> A\nA --> A",
    ] {
        let _ = render(src);
    }
}
