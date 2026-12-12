//! Opening a file into the canonical rope (F-001).
//!
//! **This module decodes nothing.** `editxr-document` owns the encoding
//! vocabulary — [`DocumentRope::from_bytes`] does BOM detection, the UTF-16/32
//! rejection, the UTF-8 validation and the line-ending detection, and returns a
//! [`SourceRejection`] describing exactly why it refused. Re-deriving any of
//! that here would create a second answer to the same question, and the two
//! would drift.
//!
//! What this module owns is the *filesystem* half: what the path is, whether it
//! is a file at all, reading the bytes once, and recording the identity a later
//! save compares against.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use editxr_document::DocumentRope;

use crate::error::{FsError, NotAFileKind};
use crate::identity::{open_for_fingerprint, FileIdentity};

/// A file that was opened successfully.
///
/// Holding one of these is the evidence that the open *fully* succeeded:
/// F-001-UNW-01 says a partially failed read must not activate a partially
/// initialised document, and the only way to obtain this struct is a complete
/// read followed by a complete decode.
#[derive(Debug)]
pub struct LoadedFile {
    path: PathBuf,
    resolved: PathBuf,
    rope: DocumentRope,
    identity: FileIdentity,
}

impl LoadedFile {
    /// The path that was opened, exactly as the caller gave it.
    ///
    /// This is what a message shows the user. It is **not** what a save writes
    /// to - see [`LoadedFile::resolved_path`].
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The path with every symlink resolved: the file whose bytes were read.
    ///
    /// When `path` is a symlink these differ, and the difference is the whole
    /// of F-65-01: a save that replaces `path` destroys the link and leaves the
    /// document untouched. Recorded here so a caller can show which file it is
    /// really editing.
    #[must_use]
    pub fn resolved_path(&self) -> &Path {
        &self.resolved
    }

    /// The canonical rope (INV-001).
    #[must_use]
    pub const fn rope(&self) -> &DocumentRope {
        &self.rope
    }

    /// The file's identity at the moment it was read.
    ///
    /// Hand this back to [`crate::save::save`] so the save can refuse a target
    /// that has changed underneath the editor.
    #[must_use]
    pub const fn identity(&self) -> FileIdentity {
        self.identity
    }

    /// Consumes the handle and yields the rope.
    #[must_use]
    pub fn into_rope(self) -> DocumentRope {
        self.rope
    }
}

/// Opens `path` and decodes it into the canonical rope.
///
/// # Ordering, which is load-bearing
///
/// A preliminary pathname check preserves the existing directory/special-file
/// diagnostics. It supplies no returned identity: metadata and bytes come from
/// one opened regular-file handle. Changes observable in `FileIdentity` during
/// reading, or a mismatched resolved-path binding, refuse before decode.
/// The final path check is observational, not a guarantee against a later swap
/// or arbitrary same-length/same-timestamp in-place writes.
///
/// # Errors
///
/// - [`FsError::NotFound`], [`FsError::PermissionDenied`] — from the metadata
///   or read call.
/// - [`FsError::NotAFile`] — the path is a directory or a special file.
/// - [`FsError::Rejected`] — the bytes are not an editable v1 document. **The
///   file is not modified** (F-001-EVT-02).
/// - [`FsError::Io`] — anything else, naming the operation.
pub fn load(path: impl AsRef<Path>) -> Result<LoadedFile, FsError> {
    let path = path.as_ref();

    // Reject known special files without opening them (notably FIFOs). This
    // pathname observation is only eligibility, never the returned identity.
    let metadata = fs::metadata(path).map_err(|e| FsError::from_io(path, "opening", e))?;
    require_regular_file(path, &metadata)?;

    #[cfg(test)]
    load_open_handle_identity_tests::run_hook(
        load_open_handle_identity_tests::Stage::BeforeOpen,
        path,
    );

    let mut file = open_for_fingerprint(path).map_err(|e| FsError::from_io(path, "opening", e))?;
    let opened_metadata = file
        .metadata()
        .map_err(|e| FsError::from_io(path, "checking opened file", e))?;
    require_regular_file(path, &opened_metadata)?;
    let identity = FileIdentity::from_metadata(&opened_metadata);

    // Report the resolved name only after validating that it still names
    // this opened file; canonicalization alone does not bind a pathname.
    let resolved = fs::canonicalize(path).map_err(|e| FsError::from_io(path, "resolving", e))?;

    #[cfg(test)]
    load_open_handle_identity_tests::run_hook(
        load_open_handle_identity_tests::Stage::BeforeRead,
        path,
    );

    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|e| FsError::from_io(path, "reading", e))?;

    #[cfg(test)]
    load_open_handle_identity_tests::run_hook(
        load_open_handle_identity_tests::Stage::AfterRead,
        path,
    );

    let after_metadata = file
        .metadata()
        .map_err(|e| FsError::from_io(path, "checking read file", e))?;
    let after_identity = FileIdentity::from_metadata(&after_metadata);
    if identity != after_identity {
        return Err(changed_while_reading(path, "file changed while reading"));
    }
    let current_resolved =
        fs::canonicalize(path).map_err(|e| FsError::from_io(path, "checking resolved path", e))?;
    let current_metadata = fs::metadata(&current_resolved)
        .map_err(|e| FsError::from_io(path, "checking resolved file", e))?;
    if current_resolved != resolved
        || !current_metadata.is_file()
        || FileIdentity::from_metadata(&current_metadata) != after_identity
    {
        return Err(changed_while_reading(
            path,
            "resolved path changed while reading",
        ));
    }
    let identity = identity.with_content_sha256(Some(crate::identity::content_fingerprint(&bytes)));

    // The decode is `editxr-document`'s call, not ours. A rejection here has
    // touched nothing: no file handle was opened for writing and no rope was
    // constructed, which is F-043's "failure atomicity" and the reason
    // `SourceRejection` exists as a value rather than a panic.
    let rope = DocumentRope::from_bytes(&bytes).map_err(|rejection| FsError::Rejected {
        path: path.to_path_buf(),
        rejection,
    })?;

    Ok(LoadedFile {
        path: path.to_path_buf(),
        resolved,
        rope,
        identity,
    })
}

fn require_regular_file(path: &Path, metadata: &fs::Metadata) -> Result<(), FsError> {
    if !metadata.is_file() {
        return Err(FsError::NotAFile {
            path: path.to_path_buf(),
            kind: if metadata.is_dir() {
                NotAFileKind::Directory
            } else {
                NotAFileKind::Other
            },
        });
    }
    Ok(())
}

fn changed_while_reading(path: &Path, reason: &'static str) -> FsError {
    FsError::from_io(
        path,
        "checking loaded file identity",
        io::Error::other(reason),
    )
}

#[cfg(test)]
#[path = "load_open_handle_identity_tests.rs"]
mod load_open_handle_identity_tests;
