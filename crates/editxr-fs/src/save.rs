//! Saving the canonical rope back to disk (F-002).
//!
//! # Why write-then-rename, rather than truncate-and-write
//!
//! Truncating the target and writing into it destroys the user's file at the
//! instant the write begins. Anything that goes wrong after that point — a full
//! disk, a killed process, a machine losing power — leaves a truncated document
//! and no way back. Write-then-rename never puts the target in a partial state:
//! until `rename` returns, the original bytes are intact, and `rename` over an
//! existing path is atomic on POSIX. That is what F-002-EVT-01's "safe
//! write/replace" means and it is why F-002-UNW-01 can promise the caller that
//! a failed save leaves `saved_revision` where it was.
//!
//! The temporary lives **in the target's own directory** because `rename` is
//! only atomic within one filesystem. A temp in the system temp directory would
//! silently degrade to copy-then-delete across a mount boundary, which is the
//! very non-atomicity this module exists to avoid.
//!
//! # Symlinks: the link is preserved and its target is replaced
//!
//! Opening `link.md -> target.md` edits `target.md`, so saving must write
//! `target.md` and leave `link.md` a symlink. Renaming onto the link path
//! instead replaces the LINK with a regular file and leaves the document
//! untouched - the save silently goes to the wrong file and the user's link is
//! destroyed. That was F-65-01, found by review at `b308080` with a probe that
//! opened through a link and asserted both halves.
//!
//! So every path here is resolved with `canonicalize` before anything is
//! checked, written or renamed. A link **retargeted between load and save** is
//! therefore a [`FsError::Conflict`] rather than a silent write to a different
//! file: the resolved target is a different file, and its identity does not
//! match the one the caller recorded.
//!
//! # The race that cannot be closed, and is therefore made survivable
//!
//! The identity check happens immediately before the `rename`, which makes the
//! window as small as the two syscalls allow — but it is not zero, and no
//! sequence of POSIX calls makes it zero. A writer that lands between the check
//! and the rename is overwritten. What this module guarantees is the part that
//! *is* achievable: a change made before the check is **always** caught and
//! nothing is written. The residual window is microseconds of syscall, against
//! the seconds or minutes a human takes between opening and saving, which is
//! where real conflicts live.

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::time::{SystemTime, UNIX_EPOCH};

use editxr_document::DocumentRope;

use crate::error::{FsError, NotAFileKind};
use crate::identity::FileIdentity;
use crate::sha256::Sha256State;

pub(crate) struct HashingWriter<W> {
    inner: W,
    hasher: Sha256State,
}

impl<W: Write> HashingWriter<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            hasher: Sha256State::default(),
        }
    }
}

impl HashingWriter<BufWriter<File>> {
    pub(crate) fn get_ref(&self) -> &File {
        self.inner.get_ref()
    }
}

impl<W: Write> Write for HashingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.hasher.update(&buf[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// What the caller believes is at the target path right now.
///
/// Making this an explicit argument rather than an `Option` with a comment
/// means a call site cannot silently mean "create" when it meant "replace":
/// the two are different words at every call.
#[derive(Debug, Clone, Copy)]
pub enum Expected {
    /// The file was loaded and had this identity. The save refuses unless the
    /// target still matches (F-002-EVT-02).
    Existing(FileIdentity),
    /// The path did not exist and must still not exist. The save refuses if
    /// something is there, so a "save as" cannot clobber a file the user never
    /// opened.
    New,
}

/// A temporary file that deletes itself unless the save reaches the rename.
///
/// Without this, every early return between "create the temp" and "rename it"
/// leaves litter beside the user's document. `disarm` is called exactly once,
/// after the rename has succeeded and the path no longer exists to remove.
struct TempGuard {
    path: Option<PathBuf>,
}

impl TempGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn path(&self) -> &Path {
        self.path
            .as_deref()
            .expect("temp path taken while still in use")
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            // Best effort by construction: we are already unwinding a failure
            // and there is nothing useful to do with a second one. The file it
            // would have removed is a temp we created, never the user's.
            let _ = fs::remove_file(path);
        }
    }
}

/// Writes `rope` to `path`, replacing it atomically.
///
/// Returns the identity of the newly written file, which the caller keeps for
/// the next save.
///
/// # Errors
///
/// - [`FsError::Conflict`] — the target no longer matches `expected`. **Nothing
///   was written** (F-002-EVT-02, F-002-UNW-02).
/// - [`FsError::NotAFile`] — the target exists and is not a regular file.
/// - [`FsError::PermissionDenied`], [`FsError::Io`] — the write or the replace
///   failed. **The target is untouched** and the temporary has been removed.
pub fn save(
    path: impl AsRef<Path>,
    rope: &DocumentRope,
    expected: Expected,
) -> Result<FileIdentity, FsError> {
    save_inner(path.as_ref(), rope, expected, || {})
}

/// [`save`] with a seam that fires after the temporary is written and before
/// the pre-rename identity check.
///
/// # Why this exists in the crate rather than in the tests
///
/// The pre-rename recheck narrows a real race, and at `b308080` **nothing could
/// prove it did anything**: every conflict fixture changed the target before
/// `save` was called, so the step-1 check caught them all and deleting the
/// second check left all 33 tests green (F-65-02). The same blind spot made the
/// `TempGuard` control vacuous, because step 1 returns before any temp is
/// created (F-65-03).
///
/// A guard whose failure cannot be reached by any test is not a guard, it is a
/// comment. Reaching it needs a change that lands *between* two syscalls, which
/// no amount of test-side scheduling makes deterministic - so the seam lives
/// here, is `pub(crate)`, and exists for exactly one reason: to let a control
/// red when either safety property is removed.
pub(crate) fn save_inner(
    path: &Path,
    rope: &DocumentRope,
    expected: Expected,
    after_temp: impl FnOnce(),
) -> Result<FileIdentity, FsError> {
    save_inner_with(path, rope, expected, after_temp, unpredictable_temp_path)
}

/// [`save_inner`] with the temp-name source injectable, so a test can force
/// the first name and plant something there.
pub(crate) fn save_inner_with(
    path: &Path,
    rope: &DocumentRope,
    expected: Expected,
    after_temp: impl FnOnce(),
    next_name: impl FnMut(&Path) -> Result<PathBuf, FsError>,
) -> Result<FileIdentity, FsError> {
    save_core(path, |w| rope.write_to(w), expected, after_temp, next_name)
}

/// [`save_inner`] with an injectable content-fingerprint reader for testing
/// collision-window vs outside-window read counts (R253FP-01, R253FP-03).
#[cfg(test)]
pub(crate) fn save_with_fingerprint(
    path: &Path,
    rope: &DocumentRope,
    expected: Expected,
    after_temp: impl FnOnce(),
    read_fingerprint: impl FnMut(&Path) -> std::io::Result<[u8; 32]>,
) -> Result<FileIdentity, FsError> {
    save_core_with(
        path,
        |w| rope.write_to(w),
        expected,
        after_temp,
        unpredictable_temp_path,
        read_fingerprint,
        crate::identity::streamed_file_content_fingerprint,
    )
}

/// [`save_inner`] with an injectable streamed content-fingerprint reader for
/// testing over-1-MiB collision-window vs outside-window reads (R253B-01..03).
#[cfg(test)]
pub(crate) fn save_with_streamed_fingerprint(
    path: &Path,
    rope: &DocumentRope,
    expected: Expected,
    after_temp: impl FnOnce(),
    read_streamed_fingerprint: impl FnMut(&Path) -> std::io::Result<[u8; 32]>,
) -> Result<FileIdentity, FsError> {
    save_core_with(
        path,
        |w| rope.write_to(w),
        expected,
        after_temp,
        unpredictable_temp_path,
        crate::identity::file_content_fingerprint,
        read_streamed_fingerprint,
    )
}

/// The body of [`save`] with the content writer, the pre-rename seam and the
/// temp-name source injectable (a test observes the temp mid-write through
/// `write_content`, and fails the write to model a crash).
pub(crate) fn save_core(
    path: &Path,
    write_content: impl FnOnce(&mut HashingWriter<BufWriter<File>>) -> std::io::Result<()>,
    expected: Expected,
    after_temp: impl FnOnce(),
    next_name: impl FnMut(&Path) -> Result<PathBuf, FsError>,
) -> Result<FileIdentity, FsError> {
    save_core_with(
        path,
        write_content,
        expected,
        after_temp,
        next_name,
        crate::identity::file_content_fingerprint,
        crate::identity::streamed_file_content_fingerprint,
    )
}

pub(crate) fn save_core_with(
    path: &Path,
    write_content: impl FnOnce(&mut HashingWriter<BufWriter<File>>) -> std::io::Result<()>,
    expected: Expected,
    after_temp: impl FnOnce(),
    next_name: impl FnMut(&Path) -> Result<PathBuf, FsError>,
    mut read_fingerprint: impl FnMut(&Path) -> std::io::Result<[u8; 32]>,
    mut read_streamed_fingerprint: impl FnMut(&Path) -> std::io::Result<[u8; 32]>,
) -> Result<FileIdentity, FsError> {
    // 0. Resolve symlinks FIRST. Everything below - the identity checks, the
    //    temp's directory, the rename - must name the file whose bytes we are
    //    replacing, not the link that points at it (F-65-01).
    let path = &resolve_target(path, expected)?;

    // 1. Is the target what the caller thinks it is? This runs first so that a
    //    conflicting save does no work at all - it does not even create a temp.
    let current = current_identity(path)?;
    check_expectation(
        path,
        expected,
        current,
        &mut read_fingerprint,
        &mut read_streamed_fingerprint,
    )?;

    // 2. Write the new bytes beside the target.
    //    The temp is created exclusively under an unpredictable, target-free
    //    name (never through a planted symlink, never over NAME_MAX). An
    //    Existing save gets mode 0600 from creation; `copy_permissions` below
    //    then applies the original's mode. A New save keeps the umask-default
    //    mode a plain create gave before (R5-SAVE-05): still exclusive.
    let private = matches!(expected, Expected::Existing(_));
    let (file, mut guard) = create_unique_temp(path, private, next_name)?;
    let written_sha = {
        let mut writer = HashingWriter::new(BufWriter::new(file));

        // `write_to` re-emits the BOM when the source had one and writes the
        // rope's own bytes. Encoding fidelity is `editxr-document`'s contract,
        // not a thing this crate re-decides.
        write_content(&mut writer).map_err(|e| FsError::from_io(guard.path(), "writing", e))?;
        writer
            .flush()
            .map_err(|e| FsError::from_io(guard.path(), "flushing", e))?;

        // Durability before visibility. Without this fsync the rename can
        // become visible while the data behind it is still in the page cache,
        // so a crash leaves an intact directory entry pointing at a
        // zero-length file - the exact outcome write-then-rename exists to
        // prevent, arrived at the long way round.
        writer
            .get_ref()
            .sync_all()
            .map_err(|e| FsError::from_io(guard.path(), "syncing", e))?;
        writer.hasher.finish()
    };

    // 3. Carry the original file's permissions onto the replacement. Without
    //    this, saving a mode-600 file yields whatever the process umask says,
    //    which for a private document is a downgrade the user never asked for.
    if matches!(expected, Expected::Existing(_)) {
        copy_permissions(path, guard.path())?;
    }

    // The seam. In production this is a no-op closure the optimiser removes;
    // in the control it is where the target changes under us.
    after_temp();

    // 4. Re-check immediately before the replace. See the module docs on the
    //    window this does and does not close. Even when cheap metadata
    //    (len, mtime, ino) matches step 1, a colliding target inside the
    //    window must take a fresh content observation here so a late
    //    same-metadata external write after temp creation is never
    //    overwritten by a stale step-1 digest (R253D-01, R253D-02, R253D-04).
    let just_before = current_identity(path)?;
    check_expectation(
        path,
        expected,
        just_before,
        &mut read_fingerprint,
        &mut read_streamed_fingerprint,
    )?;

    fs::rename(guard.path(), path).map_err(|e| FsError::from_io(path, "replacing", e))?;
    guard.disarm();

    // 5. fsync the directory so the rename itself survives a crash. Best
    //    effort: a platform that will not let us open a directory read-only
    //    still produced a correct, complete file above.
    if let Some(dir) = path.parent() {
        if let Ok(handle) = File::open(dir) {
            let _ = handle.sync_all();
        }
    }

    let metadata = fs::metadata(path).map_err(|e| FsError::from_io(path, "re-reading", e))?;
    Ok(FileIdentity::from_metadata(&metadata).with_content_sha256(Some(written_sha)))
}

/// Writes `rope` to a path that must not exist yet, publishing it with an
/// atomic no-replace operation (`fs::hard_link`, which fails with
/// `AlreadyExists` instead of replacing). Unlike [`save`] with
/// [`Expected::New`], a file created at `path` after the up-front check is
/// never overwritten.
///
/// The bytes go to a temporary file beside `path` first, so a reader never sees
/// a partial destination. The temporary is always removed afterwards. A
/// filesystem without hard links reports an I/O error and writes nothing.
/// The temporary is created exclusively (never through a pre-planted symlink),
/// under an unpredictable name, mode 0o600 on unix.
///
/// # Errors
///
/// - [`FsError::AlreadyExists`] - something is at `path`, before or during the
///   write. That file is untouched.
/// - [`FsError::PermissionDenied`], [`FsError::Io`] - the write or publish failed.
pub fn save_new_noclobber(
    path: impl AsRef<Path>,
    rope: &DocumentRope,
) -> Result<FileIdentity, FsError> {
    save_new_noclobber_inner(path.as_ref(), rope, || {})
}

/// [`save_new_noclobber`] with a seam that fires after the temporary is
/// written and before the publish, where a control creates the destination.
pub(crate) fn save_new_noclobber_inner(
    path: &Path,
    rope: &DocumentRope,
    after_temp: impl FnOnce(),
) -> Result<FileIdentity, FsError> {
    let mut written_sha = None;
    let id = save_new_noclobber_with(
        path,
        |w| {
            let mut hashing = HashingWriter::new(w);
            rope.write_to(&mut hashing)?;
            written_sha = Some(hashing.hasher.finish());
            Ok(())
        },
        after_temp,
        unpredictable_temp_path,
    )?;
    Ok(id.with_content_sha256(written_sha))
}

/// Number of fresh names tried when an exclusive create reports the name taken.
const TEMP_CREATE_ATTEMPTS: usize = 16;

/// Builds an unpredictable hidden temp path beside `target`: process id, a
/// process-wide counter, the nanosecond clock and a `RandomState` hash (std's
/// per-instance random keys), so an attacker cannot pre-plant the name.
pub(crate) fn unpredictable_temp_path(target: &Path) -> Result<PathBuf, FsError> {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let dir = target.parent().unwrap_or_else(|| Path::new("."));
    // Target must name a file; the temp name deliberately omits it so a long
    // destination name cannot push the temp past NAME_MAX.
    if target.file_name().is_none() {
        return Err(FsError::NotAFile {
            path: target.to_path_buf(),
            kind: NotAFileKind::Other,
        });
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u128(nanos);
    hasher.write_u64(n);
    let random = hasher.finish();
    Ok(dir.join(format!(
        ".editxr-tmp-{}-{n}-{nanos}-{random:016x}",
        process::id()
    )))
}

/// Creates a temp file that did not exist: `create_new` is `O_CREAT|O_EXCL`,
/// which fails with `AlreadyExists` when anything is at the path, including a
/// symlink (dangling or not), and never follows it. (`editxr-fs` has no `libc`
/// dependency, so there is no extra `O_NOFOLLOW`; `O_EXCL` already refuses a
/// final-component symlink.) On unix the mode is 0o600 from creation, before
/// any data is written.
fn create_exclusive(path: &Path, private: bool) -> std::io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        if private {
            options.mode(0o600);
        }
    }
    #[cfg(not(unix))]
    let _ = private;
    options.open(path)
}

/// Creates the temp exclusively, retrying a bounded number of times with a new
/// name when the chosen one is taken. The returned guard owns only a file this
/// call created, so a pre-existing path is never removed or written.
fn create_unique_temp(
    target: &Path,
    private: bool,
    mut next_name: impl FnMut(&Path) -> Result<PathBuf, FsError>,
) -> Result<(File, TempGuard), FsError> {
    let mut last = None;
    for _ in 0..TEMP_CREATE_ATTEMPTS {
        let candidate = next_name(target)?;
        match create_exclusive(&candidate, private) {
            Ok(file) => return Ok((file, TempGuard::new(candidate))),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some((candidate, e)),
            Err(e) => {
                return Err(FsError::from_io(
                    &candidate,
                    "creating a temporary file beside",
                    e,
                ))
            }
        }
    }
    let (candidate, e) = last.expect("at least one attempt was made");
    Err(FsError::from_io(
        &candidate,
        "creating a temporary file beside",
        e,
    ))
}

/// The body of [`save_new_noclobber`] with the content writer, the publish
/// seam and the temp-name source injectable for tests.
pub(crate) fn save_new_noclobber_with(
    path: &Path,
    write_content: impl FnOnce(&mut BufWriter<File>) -> std::io::Result<()>,
    after_temp: impl FnOnce(),
    next_name: impl FnMut(&Path) -> Result<PathBuf, FsError>,
) -> Result<FileIdentity, FsError> {
    let path = &resolve_target(path, Expected::New)?;
    check_expectation(
        path,
        Expected::New,
        current_identity(path)?,
        crate::identity::file_content_fingerprint,
        crate::identity::streamed_file_content_fingerprint,
    )?;

    // The guard exists only once the exclusive create succeeded; every later
    // return (error or success) drops it, and `remove_file` unlinks a symlink
    // itself rather than following it.
    let (file, guard) = create_unique_temp(path, true, next_name)?;
    {
        let mut writer = BufWriter::new(file);
        write_content(&mut writer).map_err(|e| FsError::from_io(guard.path(), "writing", e))?;
        writer
            .flush()
            .map_err(|e| FsError::from_io(guard.path(), "flushing", e))?;
        writer
            .get_ref()
            .sync_all()
            .map_err(|e| FsError::from_io(guard.path(), "syncing", e))?;
    }

    after_temp();

    match fs::hard_link(guard.path(), path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let found = match current_identity(path)? {
                Some(found) => found,
                None => FileIdentity::from_metadata(
                    &fs::symlink_metadata(path)
                        .map_err(|e| FsError::from_io(path, "inspecting", e))?,
                ),
            };
            return Err(FsError::AlreadyExists {
                path: path.clone(),
                found,
            });
        }
        Err(e) => return Err(FsError::from_io(path, "publishing", e)),
    }
    // The guard removes the temporary name on drop; the published name keeps
    // the data.
    if let Some(dir) = path.parent() {
        if let Ok(handle) = File::open(dir) {
            let _ = handle.sync_all();
        }
    }
    let metadata = fs::metadata(path).map_err(|e| FsError::from_io(path, "re-reading", e))?;
    Ok(FileIdentity::from_metadata(&metadata))
}

/// Resolves symlinks on the target so a save replaces the document rather
/// than the link that points at it (F-65-01).
///
/// An existing path is canonicalised directly. A path that does not exist yet
/// cannot be - so its **parent** is canonicalised and the file name rejoined,
/// which still resolves a symlinked directory on the way down.
fn resolve_target(path: &Path, expected: Expected) -> Result<PathBuf, FsError> {
    match fs::canonicalize(path) {
        Ok(resolved) => Ok(resolved),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // For an Existing save this is the deleted-target case, and it must
            // reach check_expectation as a Conflict rather than surfacing here
            // as NotFound. Hand back the path unchanged and let step 1 rule.
            if matches!(expected, Expected::Existing(_)) {
                return Ok(path.to_path_buf());
            }
            let parent = path.parent().unwrap_or_else(|| Path::new("."));
            let name = path.file_name().ok_or_else(|| FsError::NotAFile {
                path: path.to_path_buf(),
                kind: NotAFileKind::Other,
            })?;
            let parent = if parent.as_os_str().is_empty() {
                Path::new(".")
            } else {
                parent
            };
            let resolved_parent = fs::canonicalize(parent)
                .map_err(|e| FsError::from_io(parent, "resolving the directory of", e))?;
            Ok(resolved_parent.join(name))
        }
        Err(e) => Err(FsError::from_io(path, "resolving", e)),
    }
}

/// The target's identity now, or `None` when it does not exist.
fn current_identity(path: &Path) -> Result<Option<FileIdentity>, FsError> {
    match fs::metadata(path) {
        Ok(metadata) => {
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
            Ok(Some(FileIdentity::from_metadata(&metadata)))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(FsError::from_io(path, "checking", e)),
    }
}

/// Refuses the save unless what is on disk matches what the caller expects.
fn check_expectation(
    path: &Path,
    expected: Expected,
    found: Option<FileIdentity>,
    mut read_fingerprint: impl FnMut(&Path) -> std::io::Result<[u8; 32]>,
    mut read_streamed_fingerprint: impl FnMut(&Path) -> std::io::Result<[u8; 32]>,
) -> Result<(), FsError> {
    match (expected, found) {
        (Expected::Existing(want), Some(have)) if want == have => {
            if have.is_within_collision_window(SystemTime::now()) {
                let Some(want_sha) = want.content_sha256() else {
                    return Err(FsError::Conflict {
                        path: path.to_path_buf(),
                        expected: Box::new(want),
                        found: Some(Box::new(have)),
                    });
                };
                let fingerprint_result = if have.len() > crate::identity::MAX_FINGERPRINT_BYTES {
                    read_streamed_fingerprint(path)
                } else {
                    read_fingerprint(path)
                };
                let have_sha = match fingerprint_result {
                    Ok(sha) => sha,
                    Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                        return Err(FsError::Conflict {
                            path: path.to_path_buf(),
                            expected: Box::new(want),
                            found: Some(Box::new(have)),
                        });
                    }
                    Err(e) => return Err(FsError::from_io(path, "checking", e)),
                };
                if have_sha != want_sha {
                    return Err(FsError::Conflict {
                        path: path.to_path_buf(),
                        expected: Box::new(want),
                        found: Some(Box::new(have.with_content_sha256(Some(have_sha)))),
                    });
                }
            }
            Ok(())
        }
        (Expected::Existing(want), have) => {
            let found = have.map(|h| {
                if h.content_sha256().is_none()
                    && h.len() > crate::identity::MAX_FINGERPRINT_BYTES
                    && h.is_within_collision_window(SystemTime::now())
                {
                    Box::new(h.with_content_sha256(read_streamed_fingerprint(path).ok()))
                } else {
                    Box::new(h)
                }
            });
            Err(FsError::Conflict {
                path: path.to_path_buf(),
                expected: Box::new(want),
                found,
            })
        }
        (Expected::New, None) => Ok(()),
        // A "new" save onto an existing path is refused too, but it is not a
        // Conflict: the caller asserted no identity, so there is none to report
        // as `expected`.
        (Expected::New, Some(have)) => Err(FsError::AlreadyExists {
            path: path.to_path_buf(),
            found: have,
        }),
    }
}

#[cfg(unix)]
fn copy_permissions(from: &Path, to: &Path) -> Result<(), FsError> {
    let metadata = fs::metadata(from).map_err(|e| FsError::from_io(from, "reading mode of", e))?;
    fs::set_permissions(to, metadata.permissions())
        .map_err(|e| FsError::from_io(to, "setting mode of", e))
}

#[cfg(not(unix))]
fn copy_permissions(from: &Path, to: &Path) -> Result<(), FsError> {
    let metadata = fs::metadata(from).map_err(|e| FsError::from_io(from, "reading mode of", e))?;
    let perms = metadata.permissions();
    if perms.readonly() {
        fs::set_permissions(to, perms).map_err(|e| FsError::from_io(to, "setting mode of", e))?;
    }
    Ok(())
}
