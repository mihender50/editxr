//! Why a filesystem operation did not happen.
//!
//! Every variant here names a failure that leaves the target file **exactly as
//! it was**. That is not a coincidence of the current implementation, it is the
//! contract F-001-UNW-01 and F-002-UNW-01 state: a read that partially fails
//! must not activate a partially initialised document, and a write that fails
//! must not advance `saved_revision`. A caller can therefore treat any `Err`
//! from this crate as "nothing moved".

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use editxr_document::SourceRejection;

use crate::identity::FileIdentity;

/// What kind of thing was found where a regular file was required.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum NotAFileKind {
    /// A directory.
    Directory,
    /// Something that is neither a regular file nor a directory: a socket, a
    /// fifo, a device node.
    Other,
}

impl fmt::Display for NotAFileKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Directory => f.write_str("a directory"),
            Self::Other => f.write_str("not a regular file"),
        }
    }
}

/// Bytes in one MiB, for the sizes a message shows.
const BYTES_PER_MIB: u64 = 1024 * 1024;

/// A filesystem operation that did not complete.
#[derive(Debug)]
#[non_exhaustive]
pub enum FsError {
    /// The path does not exist.
    NotFound {
        /// The path as given.
        path: PathBuf,
    },
    /// The process may not read or write the path.
    PermissionDenied {
        /// The path as given.
        path: PathBuf,
    },
    /// The path exists but is not a regular file.
    NotAFile {
        /// The path as given.
        path: PathBuf,
        /// What was found instead.
        kind: NotAFileKind,
    },
    /// The bytes are not an editable v1 document.
    ///
    /// The file is **not modified** and no document is constructed, which is
    /// F-001-EVT-02 ("reject editable open and show encoding diagnostics
    /// without modifying the file") and F-043's failure atomicity. The
    /// [`SourceRejection`] carries the diagnostic — which encoding, or the
    /// offset of the first invalid UTF-8 byte.
    Rejected {
        /// The path as given.
        path: PathBuf,
        /// Why `editxr-document` refused the bytes.
        rejection: SourceRejection,
    },
    /// The file is larger than [`crate::load::MAX_OPEN_BYTES`] and was not
    /// opened.
    ///
    /// Raised before any content is read, and also when a file that passed the
    /// size check grows past the cap during the read. The file is **not
    /// modified** and no document is constructed.
    TooLarge {
        /// The path as given.
        path: PathBuf,
        /// The size that was seen: the opened file's length, or, for a file
        /// that grew during the read, `limit + 1` (the read stops there, so
        /// it is a lower bound on the real size).
        bytes: u64,
        /// The cap that was in force.
        limit: u64,
    },
    /// The target changed on disk between load and save.
    ///
    /// **Nothing was written.** F-002-EVT-02 requires conflict handling rather
    /// than a silent overwrite, and F-002-UNW-02 requires a save to fail closed
    /// when the target has been swapped or invalidated.
    ///
    /// # Why `expected` and `found` are boxed
    ///
    /// With two unboxed [`FileIdentity`] fields this variant measured **at
    /// least 128 bytes** on the `x86_64-pc-windows-msvc` target — `clippy`'s
    /// `result_large_err` threshold is exactly 128 bytes, so `FsError` tripped
    /// it. `cargo clippy --workspace --all-targets -- -D warnings` failed on
    /// this variant on the Windows leg of PR #131 (CI run `36426209609`)
    /// while the Linux and macOS legs of the same run passed: the layout of
    /// `Option<SystemTime>` differs enough by target that this is a
    /// platform-layout difference, not a code defect that Linux/macOS happen
    /// to hide. Boxing both identity fields moves them off the enum's inline
    /// payload; `Option<Box<FileIdentity>>` still costs only one pointer
    /// (8 bytes) because it uses `Box`'s null-pointer niche. Boxing only
    /// `found` and leaving `expected` inline was considered and rejected: it
    /// is asymmetric between the two identity fields for no semantic reason,
    /// and it would silently re-trip this same lint the moment
    /// [`FileIdentity`] gains one more field. Do not "simplify" these back to
    /// unboxed fields without re-measuring on the Windows target.
    Conflict {
        /// The path as given.
        path: PathBuf,
        /// The identity recorded when the document was loaded.
        expected: Box<FileIdentity>,
        /// The identity found immediately before the replace, or `None` when
        /// the target had been deleted.
        found: Option<Box<FileIdentity>>,
    },
    /// A "save as" named a path that already exists.
    ///
    /// Kept distinct from [`FsError::Conflict`] deliberately. Conflict means
    /// "the file you opened changed"; this means "you never opened this file
    /// and something is already there". Folding them together would force a
    /// message that names an `expected` identity the caller never asserted.
    AlreadyExists {
        /// The path as given.
        path: PathBuf,
        /// What is already there.
        found: FileIdentity,
    },
    /// Any other I/O failure, with the operation that produced it.
    Io {
        /// The path as given.
        path: PathBuf,
        /// What was being attempted, for a message a user can act on.
        doing: &'static str,
        /// The underlying error.
        source: io::Error,
    },
}

impl FsError {
    /// Classifies an [`io::Error`] into the variants callers branch on.
    ///
    /// `NotFound` and `PermissionDenied` are lifted out of the generic
    /// [`FsError::Io`] because a user-facing layer says something different for
    /// each, and matching on an `io::ErrorKind` buried inside a variant is a
    /// thing every call site would otherwise have to remember to do.
    pub(crate) fn from_io(path: &Path, doing: &'static str, source: io::Error) -> Self {
        match source.kind() {
            io::ErrorKind::NotFound => Self::NotFound {
                path: path.to_path_buf(),
            },
            io::ErrorKind::PermissionDenied => Self::PermissionDenied {
                path: path.to_path_buf(),
            },
            _ => Self::Io {
                path: path.to_path_buf(),
                doing,
                source,
            },
        }
    }

    /// The path the failure concerns.
    #[must_use]
    pub fn path(&self) -> &Path {
        match self {
            Self::NotFound { path }
            | Self::PermissionDenied { path }
            | Self::NotAFile { path, .. }
            | Self::Rejected { path, .. }
            | Self::TooLarge { path, .. }
            | Self::Conflict { path, .. }
            | Self::AlreadyExists { path, .. }
            | Self::Io { path, .. } => path,
        }
    }
}

impl fmt::Display for FsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { path } => write!(f, "{} does not exist", path.display()),
            Self::PermissionDenied { path } => {
                write!(f, "permission denied for {}", path.display())
            }
            Self::NotAFile { path, kind } => {
                write!(f, "{} is {kind}, not a regular file", path.display())
            }
            Self::Rejected { path, rejection } => {
                write!(f, "{} was not opened: {rejection}", path.display())
            }
            Self::TooLarge { path, bytes, limit } => write!(
                f,
                "{} is {} MiB, over the {} MiB open limit; nothing was opened or changed",
                path.display(),
                bytes.div_ceil(BYTES_PER_MIB),
                limit.div_ceil(BYTES_PER_MIB)
            ),
            Self::Conflict {
                path,
                expected,
                found,
            } => match found {
                Some(found) => write!(
                    f,
                    "{} changed on disk since it was opened (expected {expected}, found {found}); \
                     nothing was written",
                    path.display()
                ),
                None => write!(
                    f,
                    "{} was deleted since it was opened (expected {expected}); nothing was written",
                    path.display()
                ),
            },
            Self::AlreadyExists { path, found } => write!(
                f,
                "{} already exists ({found}); nothing was written",
                path.display()
            ),
            Self::Io {
                path,
                doing,
                source,
            } => write!(f, "{} while {doing} {}", source, path.display()),
        }
    }
}

impl std::error::Error for FsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Rejected { rejection, .. } => Some(rejection),
            _ => None,
        }
    }
}
