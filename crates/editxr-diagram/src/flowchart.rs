//! Pure layered flowchart renderer for Mermaid `graph` / `flowchart` sources (issue #491).
//!
//! No IO and no dependencies beyond `editxr-core`'s width table. All inputs are bounded
//! (see [`MAX_NODES`], [`MAX_EDGES`]) so hostile sources terminate quickly.

pub(crate) mod canvas;
mod draw;
pub(crate) mod layout;
mod parse;

// The only items other crates use are the terminal-safety helpers and `CellRole`
// (ADR-040 stage 2(e)); everything else is crate-internal.
pub(crate) use canvas::Canvas;
pub use canvas::{char_width, is_unsafe_char, scrub, CellRole};
#[cfg(test)]
pub(crate) use layout::{MAX_COLS, MAX_ROWS};
pub(crate) use parse::clean_label;
pub(crate) use parse::{parse, FlowError, MAX_LINES, MAX_NODES, MAX_SOURCE_BYTES};
#[cfg(test)]
pub(crate) use parse::{Direction, EdgeStyle, Graph, Shape};

/// Mermaid diagram kinds other than flowcharts that the built-in renderer does not draw.
const OTHER_KINDS: &[&str] = &[
    "sequenceDiagram",
    "classDiagram",
    "stateDiagram",
    "stateDiagram-v2",
    "erDiagram",
    "gantt",
    "pie",
    "journey",
    "gitGraph",
    "mindmap",
    "timeline",
    "quadrantChart",
    "requirementDiagram",
    "sankey-beta",
    "xychart-beta",
    "block-beta",
];

/// The diagram kind named by the first non-comment line when it is a known non-flowchart
/// kind (sequence, class, gantt, ...); `None` for flowcharts and anything unrecognised.
#[must_use]
pub(crate) fn other_diagram_kind(source: &str) -> Option<&'static str> {
    let first = source
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("%%"))?;
    let word = first.split_whitespace().next()?;
    OTHER_KINDS.iter().copied().find(|k| *k == word)
}

/// A drawn flowchart: the role-tagged canvas plus notes to show below it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    /// The drawing.
    pub canvas: Canvas,
    /// Notes, for example a subgraph that could not be boxed.
    pub notes: Vec<String>,
}

impl Rendered {
    /// Plain text: the canvas followed by one line per note. Used for `NO_COLOR` and tests.
    #[must_use]
    pub(crate) fn to_plain_text(&self) -> String {
        let mut out = self.canvas.to_plain_text();
        for note in &self.notes {
            out.push_str("note: ");
            out.push_str(note);
            out.push('\n');
        }
        out
    }
}

/// Parse, lay out and draw a mermaid flowchart. Pure and bounded.
///
/// # Errors
///
/// [`FlowError`] for unsupported syntax, an empty diagram, or exceeded limits.
pub fn render(source: &str) -> Result<Rendered, FlowError> {
    let graph = parse(source)?;
    let lay = layout::layout(&graph)?;
    let canvas = draw::draw(&graph, &lay);
    Ok(Rendered {
        canvas,
        notes: lay.notes,
    })
}

/// Like [`render`], but refuses drawings wider than `max_width` columns so the caller can
/// fall back to a compact view.
///
/// # Errors
///
/// [`FlowError::TooLarge`] when the drawing does not fit, plus everything [`render`] returns.
pub(crate) fn render_fit(source: &str, max_width: usize) -> Result<Rendered, FlowError> {
    let rendered = render(source)?;
    if rendered.canvas.width() > max_width {
        return Err(FlowError::TooLarge(format!(
            "drawing is {} columns wide, view fits {max_width}",
            rendered.canvas.width()
        )));
    }
    Ok(rendered)
}

#[cfg(test)]
mod canvas_tests;
#[cfg(test)]
mod hardening_tests;
#[cfg(test)]
mod layout_tests;
#[cfg(test)]
mod parse_tests;
#[cfg(test)]
mod render_tests;
