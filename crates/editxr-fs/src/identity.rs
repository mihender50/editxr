//! What a file was, when we read it, so a save can tell whether it still is.
//!
//! # Cheap metadata identity and SHA-256 collision fingerprinting
//!
//! [`FileIdentity`] compares length, modification time, and on Unix the
//! device and inode numbers. Cheap metadata alone cannot see a modification
//! that keeps the length and lands inside one filesystem timestamp tick
//! ([`IDENTITY_COLLISION_WINDOW`]).
//!
//! To close that collision window without adding content I/O on the normal
//! outside-window path (R253FP-01..05):
//!
//! - [`content_fingerprint`] and [`file_content_fingerprint`] compute a
//!   32-byte SHA-256 digest using `crate::sha256::{sha256, Sha256State}`.
//!   [`file_content_fingerprint`] opens the target non-blocking on Unix,
//!   verifies via `fstat` that it is a regular file within
//!   [`MAX_FINGERPRINT_BYTES`], streams its bytes through a fixed stack buffer,
//!   and re-verifies metadata after reading so a mid-read change or special
//!   file fails closed.
//! - [`observe_disk_identity_with`] consults `read_fingerprint` when cheap
//!   metadata matches `stored`, the file length is at most
//!   [`MAX_FINGERPRINT_BYTES`] (1 MiB), and `modified` lies within
//!   [`IDENTITY_COLLISION_WINDOW`] (sampled at
//!   [`IDENTITY_COLLISION_POLL_INTERVAL`]). Outside that window, an unchanged
//!   cheap identity reuses `stored.content_sha256` without reading file bytes
//!   (R253FP-03), and fails closed if `stored.content_sha256` is absent
//!   (R253FP-04).
//! - [`FileIdentity`] carries the optional `content_sha256` (computed from the
//!   in-memory bytes at load and save, with no extra disk read and no size cap)
//!   across [`FileIdentity::from_disk_identity`],
//!   [`FileIdentity::to_disk_identity`], [`crate::load::load`], and
//!   [`crate::save::save`]. Inside [`IDENTITY_COLLISION_WINDOW`],
//!   `save::Expected::Existing` verifies both cheap metadata and the expected
//!   SHA-256 content fingerprint (using [`file_content_fingerprint`] up to
//!   [`MAX_FINGERPRINT_BYTES`] and [`streamed_file_content_fingerprint`] above
//!   it); outside the window it never re-reads file contents (R253FP-03,
//!   R253B-01..04).
//!
//! # Over-[`MAX_FINGERPRINT_BYTES`] (1 MiB) limitation closed on save (R253B-01..04)
//!
//! The earlier r253 over-1-MiB collision-window limitation (ruling 1099(2)) is
//! closed by `r253b-large-file-identity-fingerprint`: when a save targets a
//! file above [`MAX_FINGERPRINT_BYTES`] (1 MiB) whose identity lies inside
//! [`IDENTITY_COLLISION_WINDOW`], [`crate::save::save`] compares a streamed
//! content fingerprint ([`streamed_file_content_fingerprint`], bounded by a
//! [`STREAM_FINGERPRINT_BUF_BYTES`] stack buffer on the background save worker)
//! and refuses the save as [`crate::error::FsError::Conflict`] if the content
//! changed (R253B-01, R253B-03). While a file above 1 MiB is outside the
//! collision window, no content bytes are read for identity (R253B-02). On the
//! UI-thread watcher/polling path ([`observe_disk_identity_with`]), content
//! re-reads remain capped at [`MAX_FINGERPRINT_BYTES`] so the frame loop never
//! hashes a file above 1 MiB (R253B-03, R253B-04).

use std::fmt;
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use editxr_core::state::{DiskIdentity, SignedUnixTime};

use crate::sha256::{sha256, Sha256State};

/// How old a file's modification time must be before a cheap-identity match
/// (`len`, `modified`, `(dev, ino)`) is trusted without reading content bytes
/// (R253FP-01, R253FP-03).
pub const IDENTITY_COLLISION_WINDOW: Duration = Duration::from_secs(2);

/// Polling cadence used to sample the [`IDENTITY_COLLISION_WINDOW`] before it
/// can expire between observations.
pub const IDENTITY_COLLISION_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Maximum regular-file size re-read from disk on the UI-thread watcher path
/// for collision-window content fingerprinting; larger files use
/// [`streamed_file_content_fingerprint`] on the save path (R253B-01..04).
pub const MAX_FINGERPRINT_BYTES: u64 = 1024 * 1024;

/// Fixed stack-buffer size used when streaming file bytes into [`Sha256State`]
/// for collision-window content fingerprinting (R253B-03).
pub(crate) const STREAM_FINGERPRINT_BUF_BYTES: usize = 8192;

/// Computes the 32-byte SHA-256 content fingerprint of an in-memory byte slice
/// (R253FP-01, R253FP-05).
#[must_use]
pub fn content_fingerprint(bytes: &[u8]) -> [u8; 32] {
    sha256(bytes)
}

#[cfg(unix)]
pub(crate) fn open_for_fingerprint(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;

    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    const O_NONBLOCK_FLAG: i32 = 0x0004;

    #[cfg(any(target_os = "linux", target_os = "android"))]
    const O_NONBLOCK_FLAG: i32 = 0x0800;

    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "linux",
        target_os = "android"
    )))]
    const O_NONBLOCK_FLAG: i32 = 0;

    fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK_FLAG)
        .open(path)
}

#[cfg(not(unix))]
pub(crate) fn open_for_fingerprint(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// Reads a regular file `path` from disk (up to [`MAX_FINGERPRINT_BYTES`]) and
/// returns its 32-byte SHA-256 content fingerprint (R253FP-01, R253FP-04, R253B-04).
///
/// # Errors
///
/// Returns an I/O error if `path` cannot be opened, is not a regular file,
/// exceeds [`MAX_FINGERPRINT_BYTES`], or changes while being read.
pub fn file_content_fingerprint(path: &Path) -> io::Result<[u8; 32]> {
    read_file_fingerprint(path, Some(MAX_FINGERPRINT_BYTES), |_| {})
}

/// Streams a regular file `path` of any size from disk through a fixed
/// [`STREAM_FINGERPRINT_BUF_BYTES`] stack buffer and returns its 32-byte
/// SHA-256 content fingerprint (R253B-01, R253B-03).
///
/// # Errors
///
/// Returns an I/O error if `path` cannot be opened, is not a regular file, or
/// changes while being read.
pub fn streamed_file_content_fingerprint(path: &Path) -> io::Result<[u8; 32]> {
    read_file_fingerprint(path, None, |_| {})
}

/// [`streamed_file_content_fingerprint`] with an observer called with each
/// chunk length read into the bounded stack buffer (R253B-03).
#[cfg(test)]
pub(crate) fn streamed_file_content_fingerprint_observing<F>(
    path: &Path,
    observe_chunk: F,
) -> io::Result<[u8; 32]>
where
    F: FnMut(usize),
{
    read_file_fingerprint(path, None, observe_chunk)
}

fn read_file_fingerprint<F>(
    path: &Path,
    max_bytes: Option<u64>,
    mut observe_chunk: F,
) -> io::Result<[u8; 32]>
where
    F: FnMut(usize),
{
    let mut file = open_for_fingerprint(path)?;
    let before = file.metadata()?;
    if !before.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "fingerprint target is not a regular file",
        ));
    }
    if let Some(cap) = max_bytes {
        if before.len() > cap {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "file exceeds 1 MiB fingerprint limit",
            ));
        }
    }
    let expected_len = before.len();
    let read_cap = max_bytes.unwrap_or(expected_len);
    let before_id = FileIdentity::from_metadata(&before);
    let mut hasher = Sha256State::default();
    let mut reader = file.by_ref().take(read_cap.saturating_add(1));
    let mut buf = [0u8; STREAM_FINGERPRINT_BUF_BYTES];
    let mut total_read = 0u64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        observe_chunk(n);
        total_read = total_read.saturating_add(n as u64);
        if let Some(cap) = max_bytes {
            if total_read > cap {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "file exceeds 1 MiB fingerprint limit",
                ));
            }
        }
        if total_read > expected_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "file changed during fingerprint read",
            ));
        }
        hasher.update(&buf[..n]);
    }
    let after = file.metadata()?;
    let path_after = fs::metadata(path)?;
    if !after.is_file()
        || !path_after.is_file()
        || total_read != expected_len
        || FileIdentity::from_metadata(&after) != before_id
        || FileIdentity::from_metadata(&path_after) != before_id
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file changed during fingerprint read",
        ));
    }
    Ok(hasher.finish())
}

/// Observes the current [`DiskIdentity`] of `path` against `stored` at `now`,
/// consulting `read_fingerprint` when cheap identity matches `stored`, the file
/// is at most [`MAX_FINGERPRINT_BYTES`] (1 MiB), and the file's mtime lies
/// within [`IDENTITY_COLLISION_WINDOW`] (R253FP-01..04).
///
/// For files larger than [`MAX_FINGERPRINT_BYTES`], an on-disk fingerprint is
/// unavailable and identity comparison falls back to cheap metadata (`len`,
/// `modified`, `(dev, ino)`), preserving `stored.content_sha256` without
/// reading content bytes or returning an error.
///
/// # Errors
///
/// Returns any I/O error from `std::fs::metadata`, from `read_fingerprint`, or
/// when a matching cheap identity within [`MAX_FINGERPRINT_BYTES`] has no
/// stored content fingerprint.
pub fn observe_disk_identity_with<F>(
    path: &Path,
    stored: Option<DiskIdentity>,
    now: SystemTime,
    read_fingerprint: F,
) -> io::Result<DiskIdentity>
where
    F: FnOnce(&Path) -> io::Result<[u8; 32]>,
{
    let metadata = fs::metadata(path)?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "observed path is not a regular file",
        ));
    }
    let current_file = FileIdentity::from_metadata(&metadata);
    let mut observed = current_file.to_disk_identity();
    if let Some(stored_id) = stored {
        let stored_file = FileIdentity::from_disk_identity(&stored_id);
        if current_file == stored_file {
            if current_file.len() > MAX_FINGERPRINT_BYTES {
                observed.content_sha256 = stored_id.content_sha256;
            } else {
                let Some(stored_sha) = stored_id.content_sha256 else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "stored disk identity lacks content fingerprint",
                    ));
                };
                if current_file.is_within_collision_window(now) {
                    let sha = read_fingerprint(path)?;
                    let after = fs::metadata(path)?;
                    if !after.is_file() || FileIdentity::from_metadata(&after) != current_file {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "file identity changed during collision-window fingerprint read",
                        ));
                    }
                    observed.content_sha256 = Some(sha);
                } else {
                    observed.content_sha256 = Some(stored_sha);
                }
            }
        } else if current_file.len() <= MAX_FINGERPRINT_BYTES {
            observed.content_sha256 = read_fingerprint(path).ok();
        }
    } else if current_file.len() <= MAX_FINGERPRINT_BYTES {
        observed.content_sha256 = read_fingerprint(path).ok();
    }
    Ok(observed)
}

/// A cheap metadata fingerprint of a file at a moment in time, plus an optional
/// 32-byte SHA-256 content fingerprint when measured.
///
/// [`PartialEq`] compares the cheap metadata fields (`len`, `modified`,
/// `unix_ids`); [`Self::content_sha256`] carries the content digest across
/// [`DiskIdentity`] and `save::Expected::Existing` so atomic saves can verify
/// content equality before rename.
#[derive(Debug, Clone, Copy)]
pub struct FileIdentity {
    len: u64,
    modified: Option<SystemTime>,
    /// `(device, inode)` on Unix; `None` elsewhere. This is what distinguishes
    /// "the same path" from "the same file" when a path is swapped underneath
    /// us, which is exactly F-002-UNW-02's "target has been swapped".
    unix_ids: Option<(u64, u64)>,
    content_sha256: Option<[u8; 32]>,
}

impl PartialEq for FileIdentity {
    fn eq(&self, other: &Self) -> bool {
        self.len == other.len && self.modified == other.modified && self.unix_ids == other.unix_ids
    }
}

impl Eq for FileIdentity {}

impl FileIdentity {
    /// Reads a cheap metadata identity out of already-fetched metadata.
    #[must_use]
    pub fn from_metadata(metadata: &Metadata) -> Self {
        Self {
            len: metadata.len(),
            // A platform that cannot report mtime yields `None`, and two
            // `None`s compare equal - so on such a platform the length and the
            // inode carry the whole comparison. That is weaker, and it is
            // better than inventing a timestamp that would compare unequal on
            // every save and turn every write into a spurious conflict.
            modified: metadata.modified().ok(),
            unix_ids: unix_ids(metadata),
            content_sha256: None,
        }
    }

    /// Builds an identity from `editxr-core`'s copied on-disk snapshot, for
    /// comparing what a save finds on disk against what the reducer recorded
    /// (ADR-003, R253FP-01..05).
    ///
    /// Carries `identity.content_sha256` onto the returned [`FileIdentity`] so
    /// [`crate::save::save`] can verify both cheap metadata and the expected
    /// SHA-256 content fingerprint before replacing the target file.
    #[must_use]
    pub fn from_disk_identity(identity: &DiskIdentity) -> Self {
        Self {
            len: identity.len,
            modified: identity.modified.and_then(system_time_from_signed),
            unix_ids: identity.unix_ids,
            content_sha256: identity.content_sha256,
        }
    }

    /// Builds `editxr-core`'s copied on-disk snapshot from this identity,
    /// preserving any measured `content_sha256` digest (ADR-003, R253FP-05).
    #[must_use]
    pub fn to_disk_identity(&self) -> DiskIdentity {
        DiskIdentity {
            len: self.len,
            modified: self.modified.map(SignedUnixTime::from_system_time),
            unix_ids: self.unix_ids,
            content_sha256: self.content_sha256,
        }
    }

    /// Returns a copy of this identity carrying `content_sha256`.
    #[must_use]
    pub(crate) const fn with_content_sha256(mut self, content_sha256: Option<[u8; 32]>) -> Self {
        self.content_sha256 = content_sha256;
        self
    }

    /// The measured 32-byte SHA-256 content fingerprint, when available.
    #[must_use]
    pub const fn content_sha256(&self) -> Option<[u8; 32]> {
        self.content_sha256
    }

    /// The file's length in bytes at the time of the reading.
    #[must_use]
    pub const fn len(&self) -> u64 {
        self.len
    }

    /// Whether the file was empty at the time of the reading.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The modification time, when the platform reports one.
    #[must_use]
    pub const fn modified(&self) -> Option<SystemTime> {
        self.modified
    }

    /// True when `self.modified` is absent or within [`IDENTITY_COLLISION_WINDOW`]
    /// of `now` (including future-skewed timestamps), meaning a cheap-identity
    /// match must be verified by content fingerprint (R253FP-01, R253FP-03).
    #[must_use]
    pub fn is_within_collision_window(&self, now: SystemTime) -> bool {
        let Some(modified) = self.modified else {
            return true;
        };
        match now.duration_since(modified) {
            Ok(age) => age <= IDENTITY_COLLISION_WINDOW,
            Err(_) => true,
        }
    }
}

// The `Option` is this function's CROSS-PLATFORM shape: the
// `#[cfg(not(unix))]` arm below genuinely returns `None`. Clippy only ever
// sees one cfg at a time, so inside this one the wrapper looks pointless.
// Collapsing it would push a `#[cfg]` into `from_metadata` to re-wrap,
// trading one lint for platform branching at the call site.
#[allow(clippy::unnecessary_wraps)]
#[cfg(unix)]
fn unix_ids(metadata: &Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
fn unix_ids(_metadata: &Metadata) -> Option<(u64, u64)> {
    None
}

/// Reconstructs the [`SystemTime`] a [`SignedUnixTime`] recorded.
///
/// `SignedUnixTime` exposes `from_system_time` (`SystemTime` in) but no
/// inverse method (`SystemTime` out) anywhere in `editxr-core`'s public API.
/// What it does expose is its one field, `pub unix_nanoseconds: i128`
/// (`crates/editxr-core/src/state.rs`) — a public field, not a private
/// internal, and the only public way back to a `SystemTime`. This function
/// reads that field and nothing else.
///
/// Returns `None` only if the nanosecond count cannot be expressed as a
/// `Duration` plus epoch offset at all (an overflow no real file's mtime can
/// produce). On that unreachable-in-practice path, [`Self::from_disk_identity`]
/// drops the modification time exactly as [`Self::from_metadata`] already
/// does on a platform that cannot report one: two `None`s compare equal, so
/// the length and the inode carry the whole comparison rather than a save
/// refusing forever on a value that cannot be reconstructed.
fn system_time_from_signed(value: SignedUnixTime) -> Option<SystemTime> {
    let nanos = value.unix_nanoseconds;
    // Euclidean division keeps `subsec_nanos` non-negative for a negative
    // `nanos`, matching `Duration`'s own always-non-negative subsec field.
    let secs = nanos.div_euclid(1_000_000_000);
    let subsec_nanos = u32::try_from(nanos.rem_euclid(1_000_000_000)).ok()?;
    let secs_magnitude = u64::try_from(secs.unsigned_abs()).ok()?;
    let duration = Duration::new(secs_magnitude, subsec_nanos);
    if secs.is_negative() {
        UNIX_EPOCH.checked_sub(duration)
    } else {
        UNIX_EPOCH.checked_add(duration)
    }
}

impl fmt::Display for FileIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} bytes", self.len)?;
        if let Some((dev, ino)) = self.unix_ids {
            write!(f, ", dev={dev} ino={ino}")?;
        }
        if let Some(modified) = self.modified {
            let signed = SignedUnixTime::from_system_time(modified);
            write!(f, ", mtime_ns={}", signed.unix_nanoseconds)?;
        }
        if let Some(sha) = self.content_sha256 {
            write!(f, ", sha256=")?;
            for byte in sha {
                write!(f, "{byte:02x}")?;
            }
        }
        Ok(())
    }
}
