//! Mermaid flowchart parser (a useful, bounded subset). Pure: no IO, never panics.

use std::collections::HashMap;
use std::fmt;

use super::canvas::scrub;

/// Maximum nodes accepted from one diagram.
pub const MAX_NODES: usize = 200;
/// Maximum edges accepted from one diagram.
pub const MAX_EDGES: usize = 400;
/// Maximum subgraphs accepted from one diagram.
pub const MAX_SUBGRAPHS: usize = 50;
/// Maximum subgraph nesting depth.
pub const MAX_SUBGRAPH_DEPTH: usize = 6;
/// Maximum source lines examined.
pub const MAX_LINES: usize = 2_000;
/// Longest label kept at parse time, in characters (longer ones end in an ellipsis).
pub const MAX_LABEL_CHARS: usize = 64;
/// Maximum source bytes examined.
pub const MAX_SOURCE_BYTES: usize = 262_144;

/// Why a flowchart could not be parsed or drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlowError {
    /// Syntax or diagram type outside the supported subset.
    Unsupported(String),
    /// The diagram has a header but no nodes.
    Empty,
    /// A hard limit (nodes, edges, lines, canvas) was exceeded.
    TooLarge(String),
}

impl fmt::Display for FlowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(what) => {
                write!(f, "unsupported mermaid syntax: {}", scrub(what))
            }
            Self::Empty => write!(f, "flowchart has no nodes"),
            Self::TooLarge(what) => write!(f, "flowchart too large: {}", scrub(what)),
        }
    }
}

impl FlowError {
    /// Short reason without the `flowchart ...:` prefix, for one-line hints.
    #[must_use]
    pub fn detail(&self) -> String {
        match self {
            Self::Unsupported(what) => format!("unsupported syntax: {}", scrub(what)),
            Self::Empty => "no nodes".to_string(),
            Self::TooLarge(what) => scrub(what),
        }
    }
}

impl std::error::Error for FlowError {}

/// Flow direction of the layers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Direction {
    /// Top to bottom (`TD` / `TB`).
    #[default]
    TopDown,
    /// Bottom to top (`BT`).
    BottomUp,
    /// Left to right (`LR`).
    LeftRight,
    /// Right to left (`RL`).
    RightLeft,
}

/// Node outline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// `[text]` or a bare id.
    Box,
    /// `(text)`.
    Round,
    /// `([text])`.
    Stadium,
    /// `{text}`.
    Diamond,
    /// `((text))`.
    Circle,
}

/// Edge line style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EdgeStyle {
    /// `-->` / `---`.
    Solid,
    /// `-.->` / `-.-`.
    Dotted,
    /// `==>` / `===`.
    Thick,
}

/// A flowchart node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    /// Identifier used in edges.
    pub id: String,
    /// Display text.
    pub label: String,
    /// Outline.
    pub shape: Shape,
    /// Innermost enclosing subgraph, if any.
    pub subgraph: Option<usize>,
}

/// A directed (or plain) connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edge {
    /// Source node index.
    pub from: usize,
    /// Target node index.
    pub to: usize,
    /// Optional label.
    pub label: Option<String>,
    /// Line style.
    pub style: EdgeStyle,
    /// Whether an arrowhead is drawn at `to`.
    pub arrow: bool,
}

/// A `subgraph ... end` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subgraph {
    /// Identifier.
    pub id: String,
    /// Title drawn on the border.
    pub title: String,
    /// Enclosing subgraph, if nested.
    pub parent: Option<usize>,
}

/// Parsed flowchart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Graph {
    /// Layer direction.
    pub direction: Direction,
    /// Nodes in first-mention order.
    pub nodes: Vec<Node>,
    /// Edges in source order.
    pub edges: Vec<Edge>,
    /// Subgraphs in declaration order.
    pub subgraphs: Vec<Subgraph>,
}

fn unsupported<T>(what: impl Into<String>) -> Result<T, FlowError> {
    Err(FlowError::Unsupported(what.into()))
}

fn snippet(chars: &[char], pos: usize) -> String {
    let s: String = chars.iter().skip(pos).take(16).collect();
    format!("`{}`", scrub(&s))
}

/// Parse a mermaid `graph` / `flowchart` source.
///
/// # Errors
///
/// [`FlowError`] for unsupported syntax, an empty diagram, or exceeded limits.
pub fn parse(source: &str) -> Result<Graph, FlowError> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(FlowError::TooLarge(format!(
            "source is {} bytes (limit {MAX_SOURCE_BYTES})",
            source.len()
        )));
    }
    let mut b = Builder::default();
    let mut header_seen = false;
    for (idx, raw) in source.lines().enumerate() {
        if idx >= MAX_LINES {
            return Err(FlowError::TooLarge(format!("more than {MAX_LINES} lines")));
        }
        let line = raw.trim();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        if !header_seen {
            let mut parts = split_statements(line).into_iter();
            b.direction = parse_header(parts.next().unwrap_or(""))?;
            header_seen = true;
            for stmt in parts {
                b.statement(stmt.trim())?;
            }
            continue;
        }
        for stmt in split_statements(line) {
            b.statement(stmt.trim())?;
        }
    }
    if !header_seen {
        return Err(FlowError::Empty);
    }
    if let Some(&open) = b.stack.last() {
        return unsupported(format!("unclosed subgraph `{}`", b.subgraphs[open].id));
    }
    if b.nodes.is_empty() {
        return Err(FlowError::Empty);
    }
    Ok(Graph {
        direction: b.direction,
        nodes: b.nodes,
        edges: b.edges,
        subgraphs: b.subgraphs,
    })
}

fn parse_header(line: &str) -> Result<Direction, FlowError> {
    let line = line.trim_end_matches(';').trim();
    let mut words = line.split_whitespace();
    let kind = words.next().unwrap_or("");
    if kind != "graph" && kind != "flowchart" && kind != "flowchart-elk" {
        return unsupported(format!(
            "diagram type `{}`",
            kind.chars().take(24).collect::<String>()
        ));
    }
    let direction = match words.next() {
        None | Some("TD" | "TB") => Direction::TopDown,
        Some("BT") => Direction::BottomUp,
        Some("LR") => Direction::LeftRight,
        Some("RL") => Direction::RightLeft,
        Some(other) => {
            return unsupported(format!(
                "direction `{}`",
                other.chars().take(12).collect::<String>()
            ))
        }
    };
    if words.next().is_some() {
        return unsupported("text after the diagram direction");
    }
    Ok(direction)
}

/// Split on `;` outside quotes and brackets.
fn split_statements(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut quoted, mut start) = (0_i32, false, 0);
    for (i, c) in line.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '[' | '(' | '{' if !quoted => depth += 1,
            ']' | ')' | '}' if !quoted => depth = (depth - 1).max(0),
            ';' if !quoted && depth == 0 => {
                out.push(&line[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&line[start..]);
    out.retain(|s| !s.trim().is_empty());
    out
}

#[derive(Default)]
struct Builder {
    direction: Direction,
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    subgraphs: Vec<Subgraph>,
    stack: Vec<usize>,
    index: HashMap<String, usize>,
}

impl Builder {
    fn statement(&mut self, stmt: &str) -> Result<(), FlowError> {
        if stmt.is_empty() {
            return Ok(());
        }
        if stmt == "end" {
            return if self.stack.pop().is_some() {
                Ok(())
            } else {
                unsupported("`end` without a matching subgraph")
            };
        }
        let keyword = stmt.split_whitespace().next().unwrap_or("");
        if keyword == "subgraph" {
            return self.open_subgraph(stmt["subgraph".len()..].trim());
        }
        // Purely cosmetic statements are accepted and ignored.
        if matches!(
            keyword,
            "style" | "classDef" | "class" | "linkStyle" | "click" | "direction"
        ) && !stmt.contains("--")
            && !stmt.contains("==")
        {
            return Ok(());
        }
        let chars: Vec<char> = stmt.chars().collect();
        let mut sc = Scanner {
            chars: &chars,
            pos: 0,
        };
        let mut prev = self.group(&mut sc)?;
        loop {
            sc.skip_ws();
            if sc.eof() {
                return Ok(());
            }
            let (style, arrow, label) = sc.edge_op()?;
            sc.skip_ws();
            let next = self.group(&mut sc)?;
            for &from in &prev {
                for &to in &next {
                    if self.edges.len() >= MAX_EDGES {
                        return Err(FlowError::TooLarge(format!("more than {MAX_EDGES} edges")));
                    }
                    self.edges.push(Edge {
                        from,
                        to,
                        label: label.clone(),
                        style,
                        arrow,
                    });
                }
            }
            prev = next;
        }
    }

    fn open_subgraph(&mut self, rest: &str) -> Result<(), FlowError> {
        if rest.is_empty() {
            return unsupported("`subgraph` without a name");
        }
        if self.subgraphs.len() >= MAX_SUBGRAPHS {
            return Err(FlowError::TooLarge(format!(
                "more than {MAX_SUBGRAPHS} subgraphs"
            )));
        }
        if self.stack.len() >= MAX_SUBGRAPH_DEPTH {
            return Err(FlowError::TooLarge(format!(
                "subgraphs nested deeper than {MAX_SUBGRAPH_DEPTH}"
            )));
        }
        let unquote = |s: &str| clean_label(s.trim().trim_matches('"'));
        let (id, title) = match (rest.find('['), rest.ends_with(']')) {
            (Some(open), true) => (
                clean_label(rest[..open].trim()),
                unquote(&rest[open + 1..rest.len() - 1]),
            ),
            _ => (unquote(rest), unquote(rest)),
        };
        let id = if id.is_empty() { title.clone() } else { id };
        self.subgraphs.push(Subgraph {
            id,
            title,
            parent: self.stack.last().copied(),
        });
        self.stack.push(self.subgraphs.len() - 1);
        Ok(())
    }

    fn group(&mut self, sc: &mut Scanner<'_>) -> Result<Vec<usize>, FlowError> {
        let mut out = vec![self.node(sc)?];
        loop {
            sc.skip_ws();
            if sc.peek() == Some('&') {
                sc.pos += 1;
                sc.skip_ws();
                out.push(self.node(sc)?);
            } else {
                return Ok(out);
            }
        }
    }

    fn node(&mut self, sc: &mut Scanner<'_>) -> Result<usize, FlowError> {
        let start = sc.pos;
        while sc.peek().is_some_and(|c| c.is_alphanumeric() || c == '_') {
            sc.pos += 1;
        }
        if sc.pos == start {
            return unsupported(format!("unexpected {}", snippet(sc.chars, sc.pos)));
        }
        let id: String = sc.chars[start..sc.pos].iter().collect();
        let shaped = sc.shape()?;
        if sc.chars[sc.pos..].starts_with(&[':', ':', ':']) {
            sc.pos += 3;
            while sc.peek().is_some_and(|c| c.is_alphanumeric() || c == '_') {
                sc.pos += 1;
            }
        }
        self.touch(&id, shaped)
    }

    fn touch(&mut self, id: &str, shaped: Option<(Shape, String)>) -> Result<usize, FlowError> {
        if self.subgraphs.iter().any(|s| s.id == id) {
            return unsupported(format!("edge to subgraph `{id}`"));
        }
        let current = self.stack.last().copied();
        let idx = if let Some(&i) = self.index.get(id) {
            i
        } else {
            if self.nodes.len() >= MAX_NODES {
                return Err(FlowError::TooLarge(format!("more than {MAX_NODES} nodes")));
            }
            self.nodes.push(Node {
                id: id.to_string(),
                label: id.to_string(),
                shape: Shape::Box,
                subgraph: None,
            });
            self.index.insert(id.to_string(), self.nodes.len() - 1);
            self.nodes.len() - 1
        };
        if let Some((shape, label)) = shaped {
            self.nodes[idx].shape = shape;
            if !label.is_empty() {
                self.nodes[idx].label = label;
            }
        }
        if current.is_some() {
            self.nodes[idx].subgraph = current;
        }
        Ok(idx)
    }
}

/// Collapse whitespace, turn `<br>` into a space, drop control characters.
pub(crate) fn clean_label(raw: &str) -> String {
    // Bound the work first: only the head of an oversized label can ever be shown.
    let head: String = raw.chars().take(MAX_LABEL_CHARS * 4).collect();
    let mut s = head;
    for br in ["<br/>", "<br />", "<br>"] {
        s = s.replace(br, " ");
    }
    let cleaned = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .filter(|c| !super::canvas::is_unsafe_char(*c))
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if cleaned.chars().count() > MAX_LABEL_CHARS {
        let mut cut: String = cleaned.chars().take(MAX_LABEL_CHARS).collect();
        cut.push('…');
        cut
    } else {
        cleaned
    }
}

struct Scanner<'a> {
    chars: &'a [char],
    pos: usize,
}

impl Scanner<'_> {
    fn eof(&self) -> bool {
        self.pos >= self.chars.len()
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_at(&self, off: usize) -> Option<char> {
        self.chars.get(self.pos + off).copied()
    }

    fn skip_ws(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.pos += 1;
        }
    }

    fn find(&self, needle: &str, from: usize) -> Option<usize> {
        let n: Vec<char> = needle.chars().collect();
        (from..self.chars.len().saturating_sub(n.len() - 1))
            .find(|&i| self.chars[i..].starts_with(&n))
    }

    /// Optional bracketed shape after a node id.
    fn shape(&mut self) -> Result<Option<(Shape, String)>, FlowError> {
        let (shape, open, close): (Shape, usize, &str) =
            match (self.peek(), self.peek_at(1), self.peek_at(2)) {
                (Some('['), Some('(' | '[' | '/' | '\\'), _) => {
                    return unsupported("cylinder, subroutine or parallelogram node shape")
                }
                (Some('['), _, _) => (Shape::Box, 1, "]"),
                (Some('('), Some('('), Some('(')) => {
                    return unsupported("double-circle node shape")
                }
                (Some('('), Some('('), _) => (Shape::Circle, 2, "))"),
                (Some('('), Some('['), _) => (Shape::Stadium, 2, "])"),
                (Some('('), _, _) => (Shape::Round, 1, ")"),
                (Some('{'), Some('{'), _) => return unsupported("hexagon node shape"),
                (Some('{'), _, _) => (Shape::Diamond, 1, "}"),
                _ => return Ok(None),
            };
        self.pos += open;
        self.skip_ws();
        let label = if self.peek() == Some('"') {
            let Some(end) = self.find("\"", self.pos + 1) else {
                return unsupported("unterminated quoted node label");
            };
            let text: String = self.chars[self.pos + 1..end].iter().collect();
            self.pos = end + 1;
            self.skip_ws();
            if !self.chars[self.pos.min(self.chars.len())..]
                .starts_with(&close.chars().collect::<Vec<_>>())
            {
                return unsupported("text after a quoted node label");
            }
            self.pos += close.chars().count();
            text
        } else {
            let Some(end) = self.find(close, self.pos) else {
                return unsupported("unterminated node label");
            };
            let text: String = self.chars[self.pos..end].iter().collect();
            self.pos = end + close.chars().count();
            text
        };
        Ok(Some((shape, clean_label(&label))))
    }

    fn pipe_label(&mut self) -> Result<Option<String>, FlowError> {
        self.skip_ws();
        if self.peek() != Some('|') {
            return Ok(None);
        }
        let Some(end) = self.find("|", self.pos + 1) else {
            return unsupported("unterminated edge label");
        };
        let text: String = self.chars[self.pos + 1..end].iter().collect();
        self.pos = end + 1;
        let text = clean_label(text.trim().trim_matches('"'));
        Ok(if text.is_empty() { None } else { Some(text) })
    }

    /// `-->`, `---`, `-.->`, `-.-`, `==>`, `===`, `-- text -->` with optional `|label|`.
    fn edge_op(&mut self) -> Result<(EdgeStyle, bool, Option<String>), FlowError> {
        let bad = |sc: &Self| unsupported(format!("unexpected {}", snippet(sc.chars, sc.pos)));
        let first = self.peek();
        let (style, arrow, text_label) = match first {
            Some('-') if self.peek_at(1) == Some('.') => {
                self.pos += 2;
                while self.peek() == Some('.') {
                    self.pos += 1;
                }
                if self.peek() != Some('-') {
                    return unsupported("dotted edge with inline text");
                }
                self.pos += 1;
                let arrow = self.peek() == Some('>');
                if arrow {
                    self.pos += 1;
                }
                (EdgeStyle::Dotted, arrow, None)
            }
            Some(c @ ('-' | '=')) if self.peek_at(1) == Some(c) => {
                let style = if c == '-' {
                    EdgeStyle::Solid
                } else {
                    EdgeStyle::Thick
                };
                let mut n = 0;
                while self.peek() == Some(c) {
                    n += 1;
                    self.pos += 1;
                }
                if self.peek() == Some('>') {
                    self.pos += 1;
                    (style, true, None)
                } else if n >= 3 {
                    (style, false, None)
                } else {
                    // `-- text -->` form.
                    let from = self.pos;
                    let arrow_end = self.find(&format!("{c}{c}>"), from);
                    let line_end = self.find(&format!("{c}{c}{c}"), from);
                    let (end, arrow, len) = match (arrow_end, line_end) {
                        (Some(a), Some(l)) if l < a => (l, false, 3),
                        (Some(a), _) => (a, true, 3),
                        (None, Some(l)) => (l, false, 3),
                        (None, None) => return unsupported("edge text without a closing arrow"),
                    };
                    let text: String = self.chars[from..end].iter().collect();
                    self.pos = end + len;
                    let text = clean_label(&text);
                    (style, arrow, Some(text).filter(|t| !t.is_empty()))
                }
            }
            _ => return bad(self),
        };
        let pipe = self.pipe_label()?;
        Ok((style, arrow, pipe.or(text_label)))
    }
}
