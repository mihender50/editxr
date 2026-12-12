//! One open document: the file, the buffer, and the bookkeeping between them.
//!
//! This is the whole of the non-terminal half of the app — `editxr-fs` knows
//! about bytes and `editxr-document` knows about revisions, and neither knows
//! the other exists. A [`Session`] is the only thing that holds both, which is
//! why it is also the only thing that can get their agreement wrong.
//!
//! # Why saving is two calls and not one
//!
//! `DocumentState`'s own documentation says `saved_revision` is *"advanced only
//! by a verified save … the rule is not `saved_revision = revision`: the
//! annex's save concurrency block overrides §16.2 step 7 and sets it to the
//! revision the **snapshot** was taken at, which can be several commits behind
//! by the time the write verifies."*
//!
//! A single `save()` that read `revision` after the write would therefore be
//! wrong the moment editing continues during a save — and, worse, it would be
//! **indistinguishable from correct** in every synchronous test, because with
//! no concurrency the two numbers are equal. So the operation is split:
//! [`SaveSnapshot::new`] captures the bytes and the revision together, and the
//! caller marks *that* revision saved once [`Session::complete_save`] reports
//! the write verified. A test can commit between the two and watch the
//! difference; a future asynchronous writer can hold the snapshot across a
//! thread boundary for the same reason.
//!
//! # Why the snapshot comes from the caller
//!
//! It used to be built here, from this session's own buffer. Since editxr
//! #108's app half that buffer no longer advanced — `EditorState.document` is
//! the document of record — so a snapshot taken here would have carried the
//! bytes the file was *opened* with and a save would quietly have overwritten
//! the user's work with them.
//!
//! B6 removed the buffer instead of guarding it. [`Session::open`] hands the
//! opened document to its caller and this type keeps none, so ADR-003's
//! "`Session` must cease owning another document" holds literally and the
//! stale read is not merely discouraged, it is unutterable: there is nothing
//! here to read.

use std::path::{Path, PathBuf};

use editxr_core::state::DiskIdentity;
use editxr_document::{BufferRevision, DocumentRope, DocumentState};
use editxr_fs::{load, save, Expected, FileIdentity};

use crate::error::AppError;

/// The bytes and the revision they were taken at, captured together.
///
/// Holding one of these is what makes "the revision actually serialized"
/// (F-002-STA-01) a value rather than a hope.
#[derive(Debug, Clone)]
pub struct SaveSnapshot {
    rope: DocumentRope,
    revision: BufferRevision,
}

impl SaveSnapshot {
    /// Captures bytes and the revision they were taken at, together.
    ///
    /// Public because the document of record is no longer `Session`'s: since
    /// editxr #108's app half, `EditorState.document` is the only buffer that
    /// advances, so the caller holding that state is the only one that can
    /// say what is about to be written and at which revision. Taking both in
    /// one constructor is what keeps them from being read at two different
    /// moments — see this module's header on why saving is two calls.
    #[must_use]
    pub const fn new(rope: DocumentRope, revision: BufferRevision) -> Self {
        Self { rope, revision }
    }

    /// The revision these bytes were taken at.
    #[must_use]
    pub const fn revision(&self) -> BufferRevision {
        self.revision
    }

    /// The bytes that will be written.
    #[must_use]
    pub const fn rope(&self) -> &DocumentRope {
        &self.rope
    }
}

/// One open document.
#[derive(Debug)]
pub struct Session {
    path: Option<PathBuf>,
    /// Every symlink resolved, made absolute. Captured once, at open, from
    /// `editxr_fs::load`'s own resolution — see [`Session::resolved_path`]
    /// for why a second, independent copy of it lives here.
    resolved_path: Option<PathBuf>,
    identity: Option<FileIdentity>,
}

impl Session {
    /// Opens `path` into a buffer.
    ///
    /// # Errors
    ///
    /// [`AppError::Open`] when the file cannot be read or is not an editable
    /// document. **No session is constructed**, which is F-001-UNW-01's "shall
    /// not activate a partially initialized document" at this layer: the only
    /// way to hold a `Session` is a complete open.
    pub fn open(path: impl AsRef<Path>) -> Result<(Self, DocumentState), AppError> {
        let loaded = load(path.as_ref()).map_err(AppError::Open)?;
        let identity = loaded.identity();
        let path = loaded.path().to_path_buf();
        // Captured before `into_rope()` below consumes `loaded` — the
        // resolved path is not recoverable from the rope or from anything
        // else this function still holds after that call.
        let resolved_path = loaded.resolved_path().to_path_buf();
        let document = DocumentState::new(loaded.into_rope());
        Ok((
            Self {
                path: Some(path),
                resolved_path: Some(resolved_path),
                identity: Some(identity),
            },
            document,
        ))
    }

    /// A new buffer has no disk path or identity until its first Save As.
    #[must_use]
    pub fn untitled() -> Self {
        Self {
            path: None,
            resolved_path: None,
            identity: None,
        }
    }

    /// The disk path, absent for an untitled buffer.
    #[must_use]
    pub fn path_opt(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Binds an untitled session only after the reducer verified its first save.
    pub fn bind_first_save(&mut self, path: &Path, identity: &DiskIdentity) {
        if self.identity.is_none() {
            self.path = Some(path.to_path_buf());
            self.resolved_path = Some(path.to_path_buf());
            self.identity = Some(FileIdentity::from_disk_identity(identity));
        }
    }

    /// Retargets a named session only after a verified Save As.
    pub fn retarget_save_as(&mut self, path: &Path, identity: &DiskIdentity) {
        self.path = Some(path.to_path_buf());
        self.resolved_path = Some(path.to_path_buf());
        self.identity = Some(FileIdentity::from_disk_identity(identity));
    }

    /// Refreshes the opened file's baseline only after a verified save.
    pub fn refresh_saved_identity(&mut self, identity: &DiskIdentity) {
        if self.path.is_some() {
            self.identity = Some(FileIdentity::from_disk_identity(identity));
        }
    }

    /// The path as it was opened.
    ///
    /// # Panics
    ///
    /// Panics for an untitled document before its first Save As; use
    /// [`Self::path_opt`] when no path is a valid state.
    #[must_use]
    pub fn path(&self) -> &Path {
        self.path
            .as_deref()
            .expect("untitled sessions have no path")
    }

    /// The canonical path this file was opened at: every symlink resolved,
    /// made absolute (`editxr_fs::load`'s `LoadedFile::resolved_path`,
    /// captured in [`Session::open`] before the loaded file is consumed).
    ///
    /// # Why this exists, and not just [`Session::path`]
    ///
    /// The reducer's `PathKey.canonical_path` is documented canonical, and
    /// `reduce` compares it against an incoming filesystem-watcher path by
    /// **exact equality**, twice (`editxr-core/src/reducer.rs:1122` and
    /// again at `:1136`), returning with no effect on a mismatch. Handing
    /// the reducer `path()` — the path as given, not resolved — would
    /// satisfy the type checker and then silently disable external-modify
    /// detection: every watcher event for the real, resolved file would
    /// compare unequal to that as-given `PathKey`, both guards would discard
    /// it, and nothing would ever report the mismatch. This accessor is what
    /// a caller building a `PathKey` must use instead.
    ///
    /// # Panics
    ///
    /// Panics for an untitled document before its first Save As.
    #[must_use]
    pub fn resolved_path(&self) -> &Path {
        self.resolved_path
            .as_deref()
            .expect("untitled sessions have no resolved path")
    }

    /// The canonical disk path, absent until an untitled buffer is saved.
    #[must_use]
    pub fn resolved_path_opt(&self) -> Option<&Path> {
        self.resolved_path.as_deref()
    }

    /// Whether a canonical open target already belongs to this session.
    /// No document bytes are read or stored here; a tab keeps its own reducer.
    #[must_use]
    pub(crate) fn matches_canonical_path(&self, canonical: &Path) -> bool {
        self.resolved_path_opt().is_some_and(|path| {
            path == canonical || std::fs::canonicalize(path).is_ok_and(|p| p == canonical)
        })
    }

    /// Whether this session's file is the file with Unix `(device, inode)`
    /// `ids`. A hard link has another canonical path but the same ids. The
    /// live file is measured first; the recorded identity is the fallback.
    /// Always false where the platform reports no ids.
    #[must_use]
    pub(crate) fn matches_file_ids(&self, ids: Option<(u64, u64)>) -> bool {
        let Some(ids) = ids else {
            return false;
        };
        let live = self
            .resolved_path_opt()
            .and_then(|path| std::fs::metadata(path).ok())
            .and_then(|meta| {
                editxr_fs::FileIdentity::from_metadata(&meta)
                    .to_disk_identity()
                    .unix_ids
            });
        let known = live.or_else(|| {
            self.identity_opt()
                .and_then(|id| id.to_disk_identity().unix_ids)
        });
        known == Some(ids)
    }

    /// The identity the document was read at, or last written to.
    ///
    /// # Panics
    ///
    /// Panics for an untitled document before its first Save As; only opened
    /// sessions have an on-disk identity.
    #[must_use]
    pub fn identity(&self) -> FileIdentity {
        self.identity.expect("opened sessions have a disk identity")
    }

    /// The measured disk identity, absent until an untitled buffer is saved.
    #[must_use]
    pub fn identity_opt(&self) -> Option<FileIdentity> {
        self.identity
    }

    /// Writes a snapshot to this session's path.
    ///
    /// # Errors
    ///
    /// - [`AppError::Save`] — the write did not happen. **Nothing here moves**:
    ///   not `saved_revision`, not the recorded identity, not the buffer. That
    ///   is F-002-UNW-01, and it is this crate's clause because `editxr-fs` has
    ///   no revision to hold still.
    /// # Who marks the revision saved
    ///
    /// **Not this method, any more.** `saved_revision` belongs to whichever
    /// `DocumentState` is the document of record, and since editxr #108's app
    /// half that is `EditorState.document`, which `Session` cannot reach.
    /// Marking the buffer here would advance a revision on the stale opened
    /// copy and leave the live one permanently dirty. The caller marks its
    /// own document on `Ok`, with the revision it took the snapshot at — the
    /// revision is carried on the snapshot precisely so it cannot drift from
    /// the bytes.
    pub fn complete_save(&mut self, snapshot: &SaveSnapshot) -> Result<(), AppError> {
        // The order is the contract. `save` returns the new identity only on
        // success, so there is no path on which the bookkeeping advances over a
        // write that did not happen.
        let identity = self
            .identity
            .ok_or(AppError::Unsupported("untitled buffers must use Save As"))?;
        let path = self
            .path
            .as_ref()
            .ok_or(AppError::Unsupported("untitled buffers must use Save As"))?;
        let written =
            save(path, &snapshot.rope, Expected::Existing(identity)).map_err(AppError::Save)?;

        self.identity = Some(written);
        Ok(())
    }

    /// Writes the buffer to a path the session was NOT opened from, then rebinds
    /// to it.
    ///
    /// # How the new file's identity is established
    ///
    /// The write is made with [`Expected::New`], whose contract is that the path
    /// "must still not exist" and that the save "refuses if something is there, so
    /// a `save as` cannot clobber a file the user never opened". On success the
    /// write returns the identity of the file it just created, and that identity
    /// -- not the old one -- becomes the session's, together with the new path. So
    /// a later ordinary save compares against what is actually on disk at the new
    /// location, which is F-002's whole point.
    ///
    /// # Errors
    ///
    /// - [`AppError::Save`] -- the write did not happen. **Nothing moves**: not the
    ///   path, not the identity, not `saved_revision`, not the buffer. That
    ///   includes the case where something already exists at `destination`, which
    ///   `Expected::New` refuses rather than overwrites.
    /// # The snapshot is the caller's, for the same reason as
    /// [`Session::complete_save`]
    ///
    /// It used to build its own from this session's buffer, which stopped
    /// advancing once `EditorState.document` became the document of record —
    /// a `save as` built from it would have written the file exactly as it
    /// was opened and thrown away everything typed since, the quietest
    /// possible data loss. Since B6 this type holds no buffer at all, so the
    /// bytes can only come from the caller, which is where the live document
    /// is. The caller marks its own document saved on `Ok`.
    pub fn save_as(
        &mut self,
        destination: impl AsRef<Path>,
        snapshot: &SaveSnapshot,
    ) -> Result<(), AppError> {
        let destination = destination.as_ref();
        let written = save(destination, snapshot.rope(), Expected::New).map_err(AppError::Save)?;
        self.path = Some(destination.to_path_buf());
        self.resolved_path = Some(destination.to_path_buf());
        self.identity = Some(written);
        Ok(())
    }
}
