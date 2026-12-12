//! Bounded extended-grapheme boundary searches over borrowed document bytes.
//!
//! The caller keeps one immutable document snapshot alive across `Pending`
//! steps. This module owns only a cursor and at most two 64 KiB text windows.

use editxr_document::{DocumentRope, SourceRangeError};
use unicode_segmentation::{GraphemeCursor, GraphemeIncomplete};

/// Maximum source bytes loaded or inspected by one search step.
pub const MAX_WINDOW_BYTES: usize = 64 * 1024;

/// The boundary question to answer at a BOM-free canonical byte offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Query {
    /// First extended-grapheme boundary strictly after the offset.
    Next,
    /// Last extended-grapheme boundary strictly before the offset.
    Previous,
    /// Whether the offset itself is an extended-grapheme boundary.
    IsBoundary,
}

/// A completed boundary question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// `None` at the end of the source.
    Next(Option<usize>),
    /// `None` at the start of the source.
    Previous(Option<usize>),
    /// Whether the requested scalar boundary is also an EGC boundary.
    IsBoundary(bool),
}

/// One bounded step's result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// More source context is needed; call `step` again on this search.
    Pending,
    /// The answer is complete.
    Ready(Answer),
}

/// Invalid input or an inconsistency between immutable source and cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KernelError {
    /// Byte offset exceeds canonical source length.
    OutOfBounds {
        /// Rejected canonical byte offset.
        offset: usize,
        /// Canonical source length in bytes.
        len_bytes: usize,
    },
    /// Byte offset is inside a UTF-8 scalar.
    NotScalarBoundary {
        /// Rejected canonical byte offset.
        offset: usize,
    },
    /// Window budget must fit one scalar and cannot exceed the UI source cap.
    InvalidWindowBudget {
        /// Requested source bytes per window.
        requested: usize,
    },
    /// The document read API rejected an internally validated range.
    SourceRange(SourceRangeError),
    /// Scalar-aligned document bytes did not form valid UTF-8.
    InvalidUtf8,
    /// The cursor requested context inconsistent with the immutable source.
    CursorInvariant(&'static str),
}

#[derive(Debug, Clone, Copy)]
enum Action {
    LoadForward(usize),
    LoadBackward(usize),
    SupplyPreContext(usize),
    Evaluate,
    Finished(Answer),
}

struct Window {
    start: usize,
    end: usize,
    text: String,
}

/// Resumable search tied by a Rust borrow to one immutable document snapshot.
///
/// Keep this value inside the projection worker while it owns its one
/// ADR-013 snapshot lease. A `Pending` value cannot outlive that lease;
/// neither Ropey storage nor a whole-line string enters this crate.
pub struct GraphemeSearch<'a> {
    source: &'a DocumentRope,
    cursor: GraphemeCursor,
    query: Query,
    action: Action,
    window: Option<Window>,
    window_bytes: usize,
}

impl<'a> GraphemeSearch<'a> {
    /// Start a search with the ADR-006 64 KiB source-context slice.
    ///
    /// # Errors
    ///
    /// Rejects out-of-range and non-scalar byte offsets.
    pub fn new(source: &'a DocumentRope, offset: usize, query: Query) -> Result<Self, KernelError> {
        Self::with_window_bytes(source, offset, query, MAX_WINDOW_BYTES)
    }

    /// Start with a smaller bounded window, useful for scheduling and seam tests.
    ///
    /// `window_bytes` is in `4..=64 KiB`; four bytes fit any UTF-8 scalar.
    ///
    /// # Errors
    ///
    /// Rejects invalid budgets, out-of-range offsets and non-scalar offsets.
    pub fn with_window_bytes(
        source: &'a DocumentRope,
        offset: usize,
        query: Query,
        window_bytes: usize,
    ) -> Result<Self, KernelError> {
        if !(4..=MAX_WINDOW_BYTES).contains(&window_bytes) {
            return Err(KernelError::InvalidWindowBudget {
                requested: window_bytes,
            });
        }
        let len = source.len_bytes();
        if offset > len {
            return Err(KernelError::OutOfBounds {
                offset,
                len_bytes: len,
            });
        }
        if !source.is_char_boundary(offset) {
            return Err(KernelError::NotScalarBoundary { offset });
        }
        let action = match query {
            Query::Next if offset == len => Action::Finished(Answer::Next(None)),
            Query::Previous if offset == 0 => Action::Finished(Answer::Previous(None)),
            Query::IsBoundary if offset == 0 || offset == len => {
                Action::Finished(Answer::IsBoundary(true))
            }
            Query::Previous => Action::LoadBackward(offset),
            Query::Next | Query::IsBoundary => Action::LoadForward(offset),
        };
        Ok(Self {
            source,
            cursor: GraphemeCursor::new(offset, len, true),
            query,
            action,
            window: None,
            window_bytes,
        })
    }

    /// Perform at most one bounded window load, context supply or cursor scan.
    ///
    /// A long EGC yields `Pending` as often as needed; there is no total-byte
    /// refusal. The caller controls turn timing and cancellation outside this
    /// pure kernel. Each loaded/inspected window is at most `window_bytes`.
    ///
    /// # Errors
    ///
    /// Reports an unexpected source or cursor invariant instead of guessing a
    /// boundary.
    pub fn step(&mut self) -> Result<Step, KernelError> {
        let action = std::mem::replace(&mut self.action, Action::Evaluate);
        match action {
            Action::Finished(answer) => {
                self.action = Action::Finished(answer);
                Ok(Step::Ready(answer))
            }
            Action::LoadForward(start) => {
                self.window = Some(self.load_forward(start)?);
                self.action = Action::Evaluate;
                Ok(Step::Pending)
            }
            Action::LoadBackward(end) => {
                self.window = Some(self.load_backward(end)?);
                self.action = Action::Evaluate;
                Ok(Step::Pending)
            }
            Action::SupplyPreContext(end) => {
                // The window must END at the exact PreContext endpoint. The
                // requested endpoint is not a cursor position to restart at.
                let context = self.load_backward(end)?;
                self.cursor.provide_context(&context.text, context.start);
                self.action = Action::Evaluate;
                Ok(Step::Pending)
            }
            Action::Evaluate => self.evaluate(),
        }
    }

    fn evaluate(&mut self) -> Result<Step, KernelError> {
        let window = self
            .window
            .as_ref()
            .ok_or(KernelError::CursorInvariant("missing cursor window"))?;
        let result = match self.query {
            Query::Next => self
                .cursor
                .next_boundary(&window.text, window.start)
                .map(Answer::Next),
            Query::Previous => self
                .cursor
                .prev_boundary(&window.text, window.start)
                .map(Answer::Previous),
            Query::IsBoundary => self
                .cursor
                .is_boundary(&window.text, window.start)
                .map(Answer::IsBoundary),
        };
        match result {
            Ok(answer) => {
                self.action = Action::Finished(answer);
                Ok(Step::Ready(answer))
            }
            Err(GraphemeIncomplete::PreContext(end)) => {
                if end == 0 || end > self.source.len_bytes() {
                    return Err(KernelError::CursorInvariant("invalid pre-context endpoint"));
                }
                self.action = Action::SupplyPreContext(end);
                Ok(Step::Pending)
            }
            Err(GraphemeIncomplete::NextChunk) if self.query == Query::Next => {
                if window.end == self.source.len_bytes() {
                    return Err(KernelError::CursorInvariant("next chunk beyond EOF"));
                }
                self.action = Action::LoadForward(window.end);
                Ok(Step::Pending)
            }
            Err(GraphemeIncomplete::PrevChunk) if self.query == Query::Previous => {
                if window.start == 0 {
                    return Err(KernelError::CursorInvariant("previous chunk before start"));
                }
                self.action = Action::LoadBackward(window.start);
                Ok(Step::Pending)
            }
            Err(_) => Err(KernelError::CursorInvariant(
                "unexpected cursor context request",
            )),
        }
    }

    fn load_forward(&self, start: usize) -> Result<Window, KernelError> {
        let len = self.source.len_bytes();
        if start >= len || !self.source.is_char_boundary(start) {
            return Err(KernelError::CursorInvariant(
                "forward window starts outside scalar",
            ));
        }
        let mut end = start.saturating_add(self.window_bytes).min(len);
        while end > start && !self.source.is_char_boundary(end) {
            end -= 1;
        }
        if end == start {
            return Err(KernelError::CursorInvariant(
                "forward window made no progress",
            ));
        }
        self.load_range(start, end)
    }

    fn load_backward(&self, end: usize) -> Result<Window, KernelError> {
        if end == 0 || end > self.source.len_bytes() || !self.source.is_char_boundary(end) {
            return Err(KernelError::CursorInvariant(
                "backward window ends outside scalar",
            ));
        }
        let mut start = end.saturating_sub(self.window_bytes);
        while start < end && !self.source.is_char_boundary(start) {
            start += 1;
        }
        if start == end {
            return Err(KernelError::CursorInvariant(
                "backward window made no progress",
            ));
        }
        self.load_range(start, end)
    }

    fn load_range(&self, start: usize, end: usize) -> Result<Window, KernelError> {
        let mut bytes = Vec::with_capacity(end - start);
        let chunks = self
            .source
            .byte_chunks(start..end)
            .map_err(KernelError::SourceRange)?;
        for chunk in chunks {
            bytes.extend_from_slice(chunk);
        }
        if bytes.len() != end - start {
            return Err(KernelError::CursorInvariant(
                "document byte range has a gap",
            ));
        }
        let text = String::from_utf8(bytes).map_err(|_| KernelError::InvalidUtf8)?;
        #[cfg(test)]
        native_controls::record_window(start, end, text.len());
        Ok(Window { start, end, text })
    }
}

#[cfg(test)]
#[path = "grapheme_native_controls.rs"]
mod native_controls;
