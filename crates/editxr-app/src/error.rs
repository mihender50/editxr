//! What a session operation refused to do.
//!
//! Every variant carries the same promise `editxr-fs` makes and extends it one
//! level up: **on `Err`, nothing moved** — not the file, and not the buffer's
//! revision bookkeeping. That second half is this crate's to keep. `editxr-fs`
//! deliberately did not file F-002-UNW-01 ("if the write fails, the system
//! shall not advance `saved_revision`") because it has no revision to advance;
//! it returns an error and writes nothing, and whether the *caller* then holds
//! `saved_revision` still is the caller's property to prove. This crate is that
//! caller, and [`crate::session::Session`] is where the clause is proven.

use std::fmt;

use editxr_document::MarkSavedError;
use editxr_fs::FsError;

/// A session operation that did not complete.
#[derive(Debug)]
#[non_exhaustive]
pub enum AppError {
    /// The file could not be opened. No session exists.
    Open(FsError),
    /// The file could not be written. **The buffer is untouched**: the same
    /// revision, the same `saved_revision`, the same recorded identity.
    Save(FsError),
    /// The save wrote successfully but reported a revision the document
    /// refused.
    ///
    /// Kept as its own variant rather than folded into [`AppError::Save`]
    /// because the two say opposite things about the disk: a `Save` means the
    /// file is unchanged, and this means the file **was** written while the
    /// bookkeeping did not follow. A reader who cannot tell those apart cannot
    /// decide whether to retry.
    SavedRevision(MarkSavedError),
    /// A raw `Effect::ReadFile` could not be read.
    ///
    /// Kept distinct from [`AppError::Open`] rather than reused: `Open`'s doc
    /// comment says "No session exists", which is a [`crate::session::Session`]
    /// concept, and a bare `ReadFile` effect involves no `Session` at all.
    /// Reusing `Open` here would misdescribe the failure.
    Read(FsError),
    /// The `effect_executor` does not implement the named `Effect` variant.
    ///
    /// Carries the variant's name so a caller can log or report it, rather
    /// than the effect silently vanishing — see the `effect_executor` module
    /// docs for why that distinction matters (editxr #108).
    Unsupported(&'static str),
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open(e) => write!(f, "could not open: {e}"),
            Self::Save(e) => write!(f, "could not save: {e}"),
            Self::SavedRevision(e) => write!(
                f,
                "the file was written but the saved revision was refused: {e}"
            ),
            Self::Read(e) => write!(f, "could not read: {e}"),
            Self::Unsupported(name) => write!(f, "unsupported effect: {name}"),
        }
    }
}

impl std::error::Error for AppError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Open(e) | Self::Save(e) | Self::Read(e) => Some(e),
            Self::SavedRevision(e) => Some(e),
            Self::Unsupported(_) => None,
        }
    }
}
