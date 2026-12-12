//! The golden-frame harness (EX-002-g1): store a [`Frame`] as text, compare a
//! new frame against a stored one, and report the difference.
//!
//! The frame **type** lives in `editxr-core`; the comparison and the golden
//! machinery live here (founder ruling OQ-g1-2, 2026-09-14). That needs no
//! change to `docs/architecture/dependency-direction.toml` — this crate already
//! sees `editxr-core` — and this crate stays dev-only, so no production crate
//! gains a dependency.
//!
//! # The cell is the unit of truth; the picture is derived and never parsed
//!
//! The stored form is one line per non-blank cell, keyed by `(row, col)`, plus a
//! flat header, plus a human-readable picture and a legend. Only the header and
//! the cell lines are parsed; the picture is regenerated on every write and read
//! back by nobody.
//!
//! That split exists because a fixed-width character grid **cannot** represent
//! the grapheme-to-cell mapping. It is many-to-one and one-to-many at the same
//! time — `漢` is one grapheme in two cells, `e`+U+0301 is two scalars in one —
//! so a glyph plane and a style plane drift out of step in both directions, and
//! not monotonically. §11.4 mandates a corpus of exactly those constructs, so a
//! golden of a CJK or emoji scene would have been a well-formed file that diffed
//! cleanly and described the wrong cells. Cells *are* lines here, so a one-cell
//! change is a one-line diff by construction, at every point in that corpus.
//!
//! # Vacuity is an outcome, not a pass
//!
//! Following this crate's own checkers: a comparison over a zero-area frame, and
//! a golden that does not exist or is empty, are **distinct outcomes** and never
//! a match. A harness that reports "match" over zero cells manufactures
//! confidence, which is the defect a golden suite is most exposed to.
//!
//! # A missing golden is never silently created
//!
//! A mismatch *and* a missing golden both write `<name>.actual` beside the
//! golden and fail; a human copies it over in a reviewed commit (founder ruling
//! OQ-g1-4). There is no environment variable, no feature flag and nothing CI
//! can flip, because the failure that matters is a golden updated by accident.

use std::fmt;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use editxr_core::frame::{
    AmbiguousWidth, CapabilitySet, Cell, CellPosition, CellTarget, Color, Frame, Modifiers,
};

/// The format version written into every golden's first line.
pub const FORMAT_VERSION: &str = "editxr-golden-frame v1";

const CELLS_HEADING: &str = "## cells";
const PICTURE_HEADING: &str = "## picture (derived from the cells above; never parsed)";
const LEGEND_HEADING: &str = "## legend";
/// The character the derived picture uses for the continuation column of a wide
/// glyph, so one file character stands for one cell.
pub const CONTINUATION: char = '>';

// --- outcomes --------------------------------------------------------------

/// Why a comparison examined nothing worth comparing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Vacuity {
    /// One or both frames have zero area, so there was no cell to compare.
    ZeroArea {
        /// The expected frame's area — **`None` when it was never measured**.
        ///
        /// `Option` rather than a number because
        /// [`compare_against_golden`]'s zero-area check runs *before* the
        /// golden is read: reporting `0` there would be a literal dressed as a
        /// measurement, and it would point the reader at the golden when the
        /// only thing with zero area is the frame their code just produced
        /// (editxr #53). A type that cannot represent the unmeasured case as a
        /// measured zero cannot tell that lie.
        ///
        /// **`Some` is reached only from a direct [`compare_frames`] call**,
        /// where the expected side is a frame the caller supplied and **not a
        /// golden** — `compare_against_golden` returns on its own zero-area and
        /// empty-golden guards before [`compare_frames`]'s guard can fire. So
        /// the two cases are described in different words on purpose: the
        /// `None` message names the golden because a golden is what went
        /// unread, and the `Some` message does not, because there is none.
        expected_area: Option<usize>,
        /// The rendered frame's area. Always measured: it is the frame in hand.
        actual_area: usize,
    },
    /// The golden file exists but holds no cells.
    GoldenEmpty {
        /// The golden's path.
        path: PathBuf,
    },
}

impl fmt::Display for Vacuity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroArea {
                expected_area,
                actual_area,
            } => match expected_area {
                Some(expected) => write!(
                    f,
                    "vacuous: nothing was compared (expected frame area {expected}, rendered frame area {actual_area})"
                ),
                None => write!(
                    f,
                    "vacuous: the rendered frame has zero area ({actual_area} cells), so nothing was compared; the golden was not opened and its size is unknown"
                ),
            },
            Self::GoldenEmpty { path } => {
                write!(f, "vacuous: the golden at {} holds no cells", path.display())
            }
        }
    }
}

/// A frame-level difference: the things that are not cells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderDifference {
    /// The frames are different sizes.
    Dimensions {
        /// Expected `(width, height)`.
        expected: (u16, u16),
        /// Actual `(width, height)`.
        actual: (u16, u16),
    },
    /// The cursor is in a different place, or present in one frame only.
    Cursor {
        /// Expected cursor.
        expected: Option<CellPosition>,
        /// Actual cursor.
        actual: Option<CellPosition>,
    },
    /// The ambiguous-width policy differs, so cell occupancy is not comparable.
    WidthPolicy {
        /// Expected policy.
        expected: AmbiguousWidth,
        /// Actual policy.
        actual: AmbiguousWidth,
    },
    /// The declared capability sets differ.
    Capabilities {
        /// Expected set.
        expected: String,
        /// Actual set.
        actual: String,
    },
}

impl fmt::Display for HeaderDifference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dimensions { expected, actual } => write!(
                f,
                "dimensions: expected {}x{}, actual {}x{}",
                expected.0, expected.1, actual.0, actual.1
            ),
            Self::Cursor { expected, actual } => {
                let show = |c: &Option<CellPosition>| {
                    c.map_or_else(|| "none".to_owned(), |p| format!("{p}"))
                };
                write!(
                    f,
                    "cursor: expected {}, actual {}",
                    show(expected),
                    show(actual)
                )
            }
            Self::WidthPolicy { expected, actual } => write!(
                f,
                "width_policy: expected {}, actual {}",
                expected.as_str(),
                actual.as_str()
            ),
            Self::Capabilities { expected, actual } => {
                write!(f, "capabilities: expected {expected}, actual {actual}")
            }
        }
    }
}

/// One differing cell, with both values.
///
/// Both sides are carried because a mismatch a reviewer cannot localise is a
/// mismatch they will re-record as the new golden.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellDifference {
    /// Where.
    pub position: CellPosition,
    /// The stored cell.
    pub expected: Cell,
    /// The cell just rendered.
    pub actual: Cell,
}

impl fmt::Display for CellDifference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: expected {}, actual {}",
            self.position,
            cell_field(&self.expected),
            cell_field(&self.actual)
        )
    }
}

/// What a comparison found when the frames were not equal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameMismatch {
    /// Frame-level differences, if any.
    pub header: Vec<HeaderDifference>,
    /// How many cells were **walked**.
    ///
    /// Zero when [`FrameMismatch::grids_compared`] is `false`: different-sized
    /// grids are not position-comparable, so no cell is examined. It previously
    /// reported the expected frame's *area* there — a true number about the
    /// wrong thing, and one a Wave 3 test reading the field directly would take
    /// for a count of work done (editxr #54).
    pub cells_examined: usize,
    /// How many of them differ.
    pub cells_differing: usize,
    /// The first differing cell in row-major order, when the frames are the
    /// same size. `None` when the dimensions differ, because the grids are then
    /// not position-comparable.
    pub first_difference: Option<CellDifference>,
    /// Whether the cell grids were walked at all.
    ///
    /// `false` when the frames are different sizes: the grids are not
    /// position-comparable, so no cell was examined and no cell was found to
    /// differ. Carried as its own field because the *numbers* cannot express it
    /// — `cells_differing: 0` is literally true in that case and reads as "no
    /// cells differ", which is the opposite of what happened (editxr #50).
    pub grids_compared: bool,
}

impl fmt::Display for FrameMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for difference in &self.header {
            writeln!(f, "{difference}")?;
        }
        if self.grids_compared {
            write!(
                f,
                "{} of {} cells differ",
                self.cells_differing, self.cells_examined
            )?;
        } else {
            f.write_str("cells not compared: the grids are different sizes")?;
        }
        if let Some(first) = &self.first_difference {
            write!(f, "; first at {first}")?;
        }
        Ok(())
    }
}

/// The result of comparing two frame values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameComparison {
    /// Equal, over a non-zero number of cells.
    Match {
        /// How many cells were walked to reach that conclusion. Carried so a
        /// caller can tell a real match from one over nothing.
        cells_examined: usize,
    },
    /// Not equal.
    Mismatch(FrameMismatch),
    /// Nothing was compared.
    Vacuous(Vacuity),
}

/// The result of comparing a frame against a stored golden.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoldenOutcome {
    /// The frame matches the golden.
    Match {
        /// How many cells were walked.
        cells_examined: usize,
    },
    /// The frame differs. `<name>.actual` has been written beside the golden.
    Mismatch {
        /// The golden that was read.
        golden_path: PathBuf,
        /// The file just written for the human to inspect and copy over.
        actual_path: PathBuf,
        /// What differs.
        mismatch: FrameMismatch,
    },
    /// The golden does not exist. `<name>.actual` has been written; **the golden
    /// has not been created**.
    GoldenMissing {
        /// The path that does not exist.
        golden_path: PathBuf,
        /// The file just written.
        actual_path: PathBuf,
    },
    /// Nothing was compared. `<name>.actual` has been written when there was a
    /// frame to write.
    ///
    /// **This is the one `.actual` that must not be copied over the golden.**
    /// A vacuous result means the comparison had nothing to walk — a zero-area
    /// frame, or an empty golden — so copying it produces a golden that can
    /// never fail, which is exactly the rot the missing-golden rule exists to
    /// prevent. The fix belongs in the test (editxr #49).
    Vacuous {
        /// Why.
        reason: Vacuity,
        /// The file just written.
        actual_path: PathBuf,
    },
    /// The golden exists but could not be parsed.
    GoldenUnreadable {
        /// The path.
        golden_path: PathBuf,
        /// What went wrong.
        detail: String,
    },
}

impl GoldenOutcome {
    /// Whether this outcome is a pass. **Only [`GoldenOutcome::Match`] is.**
    #[must_use]
    pub const fn is_match(&self) -> bool {
        matches!(self, Self::Match { .. })
    }
}

impl fmt::Display for GoldenOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Match { cells_examined } => {
                write!(f, "golden matches over {cells_examined} cells")
            }
            Self::Mismatch {
                golden_path,
                actual_path,
                mismatch,
            } => write!(
                f,
                "golden {} does not match: {}\nwrote {} — inspect the diff and copy it over in a reviewed commit if it is correct",
                golden_path.display(),
                mismatch,
                actual_path.display()
            ),
            Self::GoldenMissing {
                golden_path,
                actual_path,
            } => write!(
                f,
                "no golden at {}; wrote {} and created nothing — copy it over in a reviewed commit if it is correct",
                golden_path.display(),
                actual_path.display()
            ),
            Self::Vacuous {
                reason,
                actual_path,
            } => write!(
                f,
                "{}; wrote {} — do NOT copy this over: a vacuous result means the test had nothing to compare, so the change is to the test, not to the golden",
                reason,
                actual_path.display()
            ),
            Self::GoldenUnreadable {
                golden_path,
                detail,
            } => write!(f, "golden {} is unreadable: {detail}", golden_path.display()),
        }
    }
}

// --- comparison ------------------------------------------------------------

/// Compares two frame values.
///
/// Header facts — dimensions, cursor, width policy, capabilities — are part of
/// the comparison, not decoration around it: a frame that matches cell for cell
/// with the cursor somewhere else is not the same frame.
#[must_use]
pub fn compare_frames(expected: &Frame, actual: &Frame) -> FrameComparison {
    if expected.area() == 0 || actual.area() == 0 {
        return FrameComparison::Vacuous(Vacuity::ZeroArea {
            // Both frames are in hand here, so both areas are measurements.
            expected_area: Some(expected.area()),
            actual_area: actual.area(),
        });
    }

    let mut header = Vec::new();
    if (expected.width(), expected.height()) != (actual.width(), actual.height()) {
        header.push(HeaderDifference::Dimensions {
            expected: (expected.width(), expected.height()),
            actual: (actual.width(), actual.height()),
        });
    }
    if expected.cursor() != actual.cursor() {
        header.push(HeaderDifference::Cursor {
            expected: expected.cursor(),
            actual: actual.cursor(),
        });
    }
    if expected.width_policy() != actual.width_policy() {
        header.push(HeaderDifference::WidthPolicy {
            expected: expected.width_policy(),
            actual: actual.width_policy(),
        });
    }
    if expected.capabilities() != actual.capabilities() {
        header.push(HeaderDifference::Capabilities {
            expected: expected.capabilities().to_field(),
            actual: actual.capabilities().to_field(),
        });
    }

    let same_size = (expected.width(), expected.height()) == (actual.width(), actual.height());
    let mut cells_examined = 0usize;
    let mut cells_differing = 0usize;
    let mut first_difference = None;

    if same_size {
        for position in expected.positions() {
            let (a, b) = (expected.cell(position), actual.cell(position));
            cells_examined += 1;
            if a != b {
                cells_differing += 1;
                if first_difference.is_none() {
                    first_difference = Some(CellDifference {
                        position,
                        expected: a.cloned().unwrap_or_else(Cell::blank),
                        actual: b.cloned().unwrap_or_else(Cell::blank),
                    });
                }
            }
        }
    } else {
        // Not `expected.area()`. The grids are different sizes, so nothing was
        // walked, and the count of cells walked is zero. `grids_compared` is
        // what distinguishes this zero from a zero that cannot otherwise occur
        // on this path — naming the fact rather than leaving it to be inferred
        // from a number is the same reasoning as editxr #50 (editxr #54).
        cells_examined = 0;
    }

    if header.is_empty() && cells_differing == 0 {
        FrameComparison::Match { cells_examined }
    } else {
        FrameComparison::Mismatch(FrameMismatch {
            header,
            cells_examined,
            cells_differing,
            first_difference,
            grids_compared: same_size,
        })
    }
}

/// Compares `actual` against the golden stored at `golden_path`.
///
/// Writes `<golden_path>.actual` on anything that is not a match, and **never
/// writes `golden_path` itself**.
///
/// # Errors
///
/// [`io::Error`] when the golden cannot be read for a reason other than its
/// absence, or when `.actual` cannot be written. A failure to write the evidence
/// is reported rather than swallowed: an outcome that says "I wrote the file"
/// when it did not is the defect this harness exists to avoid.
pub fn compare_against_golden(actual: &Frame, golden_path: &Path) -> io::Result<GoldenOutcome> {
    let actual_path = actual_path_for(golden_path);

    if actual.area() == 0 {
        write_actual(&actual_path, actual)?;
        return Ok(GoldenOutcome::Vacuous {
            reason: Vacuity::ZeroArea {
                // The golden has NOT been read at this point — this branch
                // returns before `fs::read_to_string` — so its area is unknown
                // and is reported as unknown (editxr #53).
                expected_area: None,
                actual_area: actual.area(),
            },
            actual_path,
        });
    }

    let stored = match fs::read_to_string(golden_path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            write_actual(&actual_path, actual)?;
            return Ok(GoldenOutcome::GoldenMissing {
                golden_path: golden_path.to_path_buf(),
                actual_path,
            });
        }
        Err(error) => return Err(error),
    };

    let expected = match parse_frame(&stored) {
        Ok(frame) => frame,
        Err(error) => {
            return Ok(GoldenOutcome::GoldenUnreadable {
                golden_path: golden_path.to_path_buf(),
                detail: error.to_string(),
            })
        }
    };

    if expected.area() == 0 {
        write_actual(&actual_path, actual)?;
        return Ok(GoldenOutcome::Vacuous {
            reason: Vacuity::GoldenEmpty {
                path: golden_path.to_path_buf(),
            },
            actual_path,
        });
    }

    match compare_frames(&expected, actual) {
        FrameComparison::Match { cells_examined } => Ok(GoldenOutcome::Match { cells_examined }),
        FrameComparison::Vacuous(reason) => {
            write_actual(&actual_path, actual)?;
            Ok(GoldenOutcome::Vacuous {
                reason,
                actual_path,
            })
        }
        FrameComparison::Mismatch(mismatch) => {
            write_actual(&actual_path, actual)?;
            Ok(GoldenOutcome::Mismatch {
                golden_path: golden_path.to_path_buf(),
                actual_path,
                mismatch,
            })
        }
    }
}

/// The `.actual` path beside a golden.
#[must_use]
pub fn actual_path_for(golden_path: &Path) -> PathBuf {
    let mut name = golden_path.file_name().unwrap_or_default().to_os_string();
    name.push(".actual");
    golden_path.with_file_name(name)
}

fn write_actual(path: &Path, frame: &Frame) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    fs::write(path, render_frame(frame))
}

// --- the stored form -------------------------------------------------------

/// Why a stored golden could not be read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    /// One-based line number in the golden.
    pub line: usize,
    /// What was wrong with it.
    pub detail: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.detail)
    }
}

impl std::error::Error for ParseError {}

/// The stored form of one cell's attributes, without its position.
fn cell_field(cell: &Cell) -> String {
    format!(
        "g={} w={} fg={} bg={} mods={} target={}",
        escape_glyph(&cell.glyph),
        cell.width,
        cell.fg,
        cell.bg,
        cell.modifiers.to_slots(),
        cell.target.as_str()
    )
}

/// Renders a frame in the stored form: header, cells, derived picture, legend.
///
/// Only cells differing from [`Cell::blank`] are written — a mostly-blank frame
/// stays small — and the picture is regenerated here on every write. Nothing
/// reads the picture back.
#[must_use]
pub fn render_frame(frame: &Frame) -> String {
    let mut out = String::new();
    out.push_str(FORMAT_VERSION);
    out.push('\n');
    let ok = "writing into a String cannot fail";
    writeln!(out, "width={}", frame.width()).expect(ok);
    writeln!(out, "height={}", frame.height()).expect(ok);
    match frame.cursor() {
        Some(p) => writeln!(out, "cursor={},{}", p.row, p.col).expect(ok),
        None => out.push_str("cursor=none\n"),
    }
    writeln!(out, "width_policy={}", frame.width_policy().as_str()).expect(ok);
    writeln!(out, "capabilities={}", frame.capabilities().to_field()).expect(ok);

    out.push('\n');
    out.push_str(CELLS_HEADING);
    out.push('\n');
    let blank = Cell::blank();
    for position in frame.positions() {
        if let Some(cell) = frame.cell(position) {
            if *cell != blank {
                writeln!(out, "{} {}", position, cell_field(cell)).expect(ok);
            }
        }
    }

    out.push('\n');
    out.push_str(PICTURE_HEADING);
    out.push('\n');
    for row in 0..frame.height() {
        out.push('|');
        for col in 0..frame.width() {
            out.push_str(&picture_char(frame.cell(CellPosition { row, col })));
        }
        out.push_str("|\n");
    }

    out.push('\n');
    out.push_str(LEGEND_HEADING);
    out.push('\n');
    out.push_str(
        "mods slots, in order: b bold, d dim, i italic, u underline, l blink, r reverse,\n\
         h hidden, s strikethrough; '-' means unset. Fixed width and fixed order, so a\n\
         one-modifier change is a one-character change in one line.\n\
         target: source (source text), synthetic (added by the projection), padding\n\
         (blank, or the continuation column of a wide glyph) — spec §11.3, the\n\
         discriminant only.\n\
         fg/bg: default (no colour set — NOT black), indexed(N), rgb(R,G,B).\n\
         width: columns occupied; 0 marks the continuation column of a wide glyph.\n\
         width_policy: how the terminal treats East Asian Ambiguous width (§11.4\n\
         l. 788). Cell occupancy is not a function of the text alone, so a golden\n\
         without this is not reproducible.\n\
         capabilities: an ordered, opaque token set. The harness compares it byte for\n\
         byte and never interprets it; what a capability means is Wave 3's.\n\
         The picture is DERIVED from the cell lines and is never parsed. One file\n\
         character stands for one cell, with '>' for a wide glyph's continuation\n\
         column. A multi-scalar grapheme is drawn as its grapheme and may therefore\n\
         occupy more than one file character: the picture is allowed to be\n\
         approximate, which is the only way a picture of a grapheme-to-cell mapping\n\
         can be both readable and honest. Cells, not the picture, are the truth.\n",
    );
    out
}

fn picture_char(cell: Option<&Cell>) -> String {
    let Some(cell) = cell else {
        return " ".to_owned();
    };
    if cell.width == 0 {
        return CONTINUATION.to_string();
    }
    if cell.glyph.is_empty() {
        return " ".to_owned();
    }
    if cell.glyph.chars().any(char::is_control) {
        return "?".to_owned();
    }
    cell.glyph.clone()
}

fn escape_glyph(glyph: &str) -> String {
    let mut out = String::with_capacity(glyph.len() + 2);
    out.push('"');
    for c in glyph.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c if ('\u{20}'..='\u{7e}').contains(&c) => out.push(c),
            c => write!(out, "\\u{{{:x}}}", c as u32).expect("writing into a String cannot fail"),
        }
    }
    out.push('"');
    out
}

/// Reads a frame back from the stored form.
///
/// Only the header and the cell lines are read. The picture and the legend are
/// skipped by construction: parsing them would make the derived part
/// load-bearing, which is the whole thing this format is built to avoid.
///
/// # Errors
///
/// [`ParseError`] naming the line and what was wrong with it.
pub fn parse_frame(text: &str) -> Result<Frame, ParseError> {
    let mut width: Option<u16> = None;
    let mut height: Option<u16> = None;
    let mut cursor: Option<Option<CellPosition>> = None;
    let mut policy: Option<AmbiguousWidth> = None;
    let mut capabilities: Option<CapabilitySet> = None;
    let mut in_cells = false;
    let mut cells: Vec<(CellPosition, Cell)> = Vec::new();

    for (index, raw) in text.lines().enumerate() {
        let number = index + 1;
        let line = raw.trim_end();
        if line.is_empty() || line == FORMAT_VERSION {
            continue;
        }
        if line == CELLS_HEADING {
            in_cells = true;
            continue;
        }
        if line.starts_with("## ") {
            if in_cells {
                break; // the picture and the legend are never parsed
            }
            continue;
        }
        if in_cells {
            cells.push(parse_cell_line(line, number)?);
            continue;
        }
        let (key, value) = line.split_once('=').ok_or_else(|| ParseError {
            line: number,
            detail: format!("header line is not key=value: {line:?}"),
        })?;
        match key {
            "width" => width = Some(parse_u16(value, number)?),
            "height" => height = Some(parse_u16(value, number)?),
            "cursor" => cursor = Some(parse_cursor(value, number)?),
            "width_policy" => {
                policy = Some(match value {
                    "narrow" => AmbiguousWidth::Narrow,
                    "wide" => AmbiguousWidth::Wide,
                    other => {
                        return Err(ParseError {
                            line: number,
                            detail: format!("unknown width_policy {other:?}"),
                        })
                    }
                });
            }
            "capabilities" => {
                capabilities = Some(if value == "none" {
                    CapabilitySet::none()
                } else {
                    CapabilitySet::from_tokens(value.split(',').map(str::trim))
                });
            }
            other => {
                return Err(ParseError {
                    line: number,
                    detail: format!("unknown header key {other:?}"),
                })
            }
        }
    }

    let required = |name: &str| ParseError {
        line: 0,
        detail: format!("header is missing {name}"),
    };
    let width = width.ok_or_else(|| required("width"))?;
    let height = height.ok_or_else(|| required("height"))?;
    let policy = policy.ok_or_else(|| required("width_policy"))?;
    let capabilities = capabilities.ok_or_else(|| required("capabilities"))?;

    let mut frame = Frame::blank(width, height, policy);
    frame.set_cursor(cursor.ok_or_else(|| required("cursor"))?);
    frame.set_capabilities(capabilities);
    for (position, cell) in cells {
        frame.set_cell(position, cell).map_err(|e| ParseError {
            line: 0,
            detail: e.to_string(),
        })?;
    }
    Ok(frame)
}

fn parse_u16(value: &str, line: usize) -> Result<u16, ParseError> {
    value.parse().map_err(|_| ParseError {
        line,
        detail: format!("expected a number, got {value:?}"),
    })
}

fn parse_cursor(value: &str, line: usize) -> Result<Option<CellPosition>, ParseError> {
    if value == "none" {
        return Ok(None);
    }
    let (row, col) = value.split_once(',').ok_or_else(|| ParseError {
        line,
        detail: format!("cursor must be row,col or none; got {value:?}"),
    })?;
    Ok(Some(CellPosition {
        row: parse_u16(row, line)?,
        col: parse_u16(col, line)?,
    }))
}

fn parse_cell_line(line: &str, number: usize) -> Result<(CellPosition, Cell), ParseError> {
    let fields = split_fields(line, number)?;
    let get = |key: &str| -> Result<String, ParseError> {
        fields
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
            .ok_or_else(|| ParseError {
                line: number,
                detail: format!("cell line is missing {key}="),
            })
    };
    let position = CellPosition {
        row: parse_u16(&get("r")?, number)?,
        col: parse_u16(&get("c")?, number)?,
    };
    let cell = Cell {
        glyph: unescape_glyph(&get("g")?, number)?,
        width: get("w")?.parse().map_err(|_| ParseError {
            line: number,
            detail: "w= must be a small number".to_owned(),
        })?,
        fg: parse_color(&get("fg")?, number)?,
        bg: parse_color(&get("bg")?, number)?,
        modifiers: parse_modifiers(&get("mods")?, number)?,
        target: match get("target")?.as_str() {
            "source" => CellTarget::Source,
            "synthetic" => CellTarget::Synthetic,
            "padding" => CellTarget::Padding,
            other => {
                return Err(ParseError {
                    line: number,
                    detail: format!("unknown target {other:?}"),
                })
            }
        },
    };
    Ok((position, cell))
}

/// Splits `k=v k=v` pairs, keeping a quoted value whole.
fn split_fields(line: &str, number: usize) -> Result<Vec<(String, String)>, ParseError> {
    let mut fields = Vec::new();
    let mut rest = line.trim();
    while !rest.is_empty() {
        let (key, after) = rest.split_once('=').ok_or_else(|| ParseError {
            line: number,
            detail: format!("expected key=value in {rest:?}"),
        })?;
        let key = key.trim().to_owned();
        if after.starts_with('"') {
            let mut end = None;
            let mut escaped = false;
            for (i, c) in after.char_indices().skip(1) {
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    end = Some(i);
                    break;
                }
            }
            let end = end.ok_or_else(|| ParseError {
                line: number,
                detail: "unterminated quoted value".to_owned(),
            })?;
            fields.push((key, after[..=end].to_owned()));
            rest = after[end + 1..].trim_start();
        } else {
            let (value, remainder) = after.split_once(' ').unwrap_or((after, ""));
            fields.push((key, value.to_owned()));
            rest = remainder.trim_start();
        }
    }
    Ok(fields)
}

fn unescape_glyph(value: &str, line: usize) -> Result<String, ParseError> {
    let inner = value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .ok_or_else(|| ParseError {
            line,
            detail: format!("g= must be a quoted string, got {value:?}"),
        })?;
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('"') => out.push('"'),
            Some('u') => {
                if chars.next() != Some('{') {
                    return Err(ParseError {
                        line,
                        detail: "expected \\u{...}".to_owned(),
                    });
                }
                let mut hex = String::new();
                for c in chars.by_ref() {
                    if c == '}' {
                        break;
                    }
                    hex.push(c);
                }
                let code = u32::from_str_radix(&hex, 16).map_err(|_| ParseError {
                    line,
                    detail: format!("bad escape \\u{{{hex}}}"),
                })?;
                out.push(char::from_u32(code).ok_or_else(|| ParseError {
                    line,
                    detail: format!("\\u{{{hex}}} is not a scalar value"),
                })?);
            }
            other => {
                return Err(ParseError {
                    line,
                    detail: format!("unknown escape {other:?}"),
                })
            }
        }
    }
    Ok(out)
}

fn parse_color(value: &str, line: usize) -> Result<Color, ParseError> {
    if value == "default" {
        return Ok(Color::Default);
    }
    if let Some(inner) = value
        .strip_prefix("indexed(")
        .and_then(|v| v.strip_suffix(')'))
    {
        return inner.parse().map(Color::Indexed).map_err(|_| ParseError {
            line,
            detail: format!("bad indexed colour {value:?}"),
        });
    }
    if let Some(inner) = value.strip_prefix("rgb(").and_then(|v| v.strip_suffix(')')) {
        let parts: Vec<&str> = inner.split(',').collect();
        if parts.len() == 3 {
            let mut channels = [0u8; 3];
            for (slot, part) in channels.iter_mut().zip(parts) {
                *slot = part.trim().parse().map_err(|_| ParseError {
                    line,
                    detail: format!("bad rgb colour {value:?}"),
                })?;
            }
            return Ok(Color::Rgb(channels[0], channels[1], channels[2]));
        }
    }
    Err(ParseError {
        line,
        detail: format!("unknown colour {value:?}"),
    })
}

fn parse_modifiers(value: &str, line: usize) -> Result<Modifiers, ParseError> {
    let slots: Vec<char> = value.chars().collect();
    if slots.len() != 8 {
        return Err(ParseError {
            line,
            detail: format!("mods must be exactly 8 slots, got {value:?}"),
        });
    }
    let on = |i: usize, letter: char| -> Result<bool, ParseError> {
        match slots[i] {
            '-' => Ok(false),
            c if c == letter => Ok(true),
            other => Err(ParseError {
                line,
                detail: format!("mods slot {i} must be '-' or {letter:?}, got {other:?}"),
            }),
        }
    };
    Ok(Modifiers {
        bold: on(0, 'b')?,
        dim: on(1, 'd')?,
        italic: on(2, 'i')?,
        underline: on(3, 'u')?,
        blink: on(4, 'l')?,
        reverse: on(5, 'r')?,
        hidden: on(6, 'h')?,
        strikethrough: on(7, 's')?,
    })
}
