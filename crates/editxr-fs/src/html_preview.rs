//! Private temporary-artifact ownership for the static HTML preview (R935, #669).
//!
//! Enforces:
//! - R935-HTML-05: an exclusive private directory and create-new artifact files under the
//!   application temporary root, symlink and pre-existing targets rejected, and a launch target
//!   type ([`PreviewTarget`]) that only this module can mint.
//! - R935-HTML-08: at most eight retained immutable artifacts and eight MiB of wrapper bytes.
//! - R935-HTML-09: only artifacts this store created are removed (never a recursive prune), the
//!   directory is removed with a non-recursive `remove_dir`, and nothing scans for crash
//!   leftovers.
//!
//! A [`PreviewTarget`] cannot be built from a string or path outside this module:
//!
//! ```compile_fail
//! let _ = editxr_fs::html_preview::PreviewTarget {
//!     path: std::path::PathBuf::from("/etc/passwd"),
//!     seq: 0,
//! };
//! ```

use std::fmt;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum retained artifacts per store.
pub const MAX_PREVIEW_ARTIFACTS: usize = 8;
/// Maximum retained wrapper bytes per store (`8 MiB`).
pub(crate) const MAX_PREVIEW_TOTAL_BYTES: usize = 8 * 1024 * 1024;
/// Maximum bytes of one wrapper (`1 MiB`).
pub const MAX_PREVIEW_ARTIFACT_BYTES: usize = 1_048_576;
const DIR_CREATE_ATTEMPTS: usize = 16;

static STORE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Refusal or failure while allocating or publishing a preview artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewStoreError {
    /// Eight artifacts or eight MiB are already retained; nothing was allocated.
    Capacity,
    /// One wrapper exceeds the per-artifact byte limit; nothing was allocated.
    TooLarge {
        /// Offered bytes.
        bytes: usize,
    },
    /// The target is not an artifact this store currently owns.
    NotOwned,
    /// The private directory or artifact failed validation (symlink, wrong kind, replaced).
    Unsafe(&'static str),
    /// Underlying filesystem failure.
    Io {
        /// Operation that failed.
        action: &'static str,
        /// Operating system message.
        message: String,
    },
}

impl fmt::Display for PreviewStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Capacity => write!(
                f,
                "Preview capacity reached: close earlier previews or restart the editor"
            ),
            Self::TooLarge { bytes } => {
                write!(
                    f,
                    "Preview refused: {bytes} bytes exceeds the artifact limit"
                )
            }
            Self::NotOwned => write!(f, "Preview refused: not an owned preview artifact"),
            Self::Unsafe(why) => write!(f, "Preview refused: {why}"),
            Self::Io { action, message } => write!(f, "Preview failed while {action}: {message}"),
        }
    }
}

impl std::error::Error for PreviewStoreError {}

/// Points of [`PreviewStore::read_verified_interposed`] where a test may deterministically change
/// the filesystem. Not part of the supported API.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadStage {
    /// The pathname checks passed; the artifact has not been opened yet.
    AfterPathChecks,
    /// The artifact is open; the descriptor has not been validated yet.
    AfterOpen,
    /// The descriptor passed validation; no byte has been read yet.
    AfterDescriptorCheck,
}

#[cfg(any(test, target_os = "linux", target_os = "android"))]
#[allow(dead_code)] // cross-architecture variants are exercised by the ABI table test
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LinuxFlagArch {
    Arm,
    Aarch64,
    PowerPc,
    PowerPc64,
    M68k,
    AndroidRiscv64,
    Mips,
    Mips64,
    Sparc,
    Sparc64,
    Generic,
}

#[cfg(any(test, target_os = "linux", target_os = "android"))]
const fn linux_nofollow_flag(arch: LinuxFlagArch) -> i32 {
    match arch {
        LinuxFlagArch::Arm
        | LinuxFlagArch::Aarch64
        | LinuxFlagArch::PowerPc
        | LinuxFlagArch::PowerPc64
        | LinuxFlagArch::M68k => 0x8000,
        LinuxFlagArch::AndroidRiscv64 => 0x0040_0000,
        LinuxFlagArch::Mips
        | LinuxFlagArch::Mips64
        | LinuxFlagArch::Sparc
        | LinuxFlagArch::Sparc64
        | LinuxFlagArch::Generic => 0x20000,
    }
}

#[cfg(any(test, target_os = "linux", target_os = "android"))]
const fn linux_nonblock_flag(arch: LinuxFlagArch) -> i32 {
    match arch {
        LinuxFlagArch::Mips | LinuxFlagArch::Mips64 => 0x0080,
        LinuxFlagArch::Sparc | LinuxFlagArch::Sparc64 => 0x4000,
        LinuxFlagArch::Arm
        | LinuxFlagArch::Aarch64
        | LinuxFlagArch::PowerPc
        | LinuxFlagArch::PowerPc64
        | LinuxFlagArch::M68k
        | LinuxFlagArch::AndroidRiscv64
        | LinuxFlagArch::Generic => 0x0800,
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
const fn linux_flag_arch() -> LinuxFlagArch {
    if cfg!(all(target_os = "android", target_arch = "riscv64")) {
        LinuxFlagArch::AndroidRiscv64
    } else if cfg!(target_arch = "arm") {
        LinuxFlagArch::Arm
    } else if cfg!(target_arch = "aarch64") {
        LinuxFlagArch::Aarch64
    } else if cfg!(target_arch = "powerpc") {
        LinuxFlagArch::PowerPc
    } else if cfg!(target_arch = "powerpc64") {
        LinuxFlagArch::PowerPc64
    } else if cfg!(target_arch = "m68k") {
        LinuxFlagArch::M68k
    } else if cfg!(target_arch = "mips") {
        LinuxFlagArch::Mips
    } else if cfg!(target_arch = "mips64") {
        LinuxFlagArch::Mips64
    } else if cfg!(target_arch = "sparc") {
        LinuxFlagArch::Sparc
    } else if cfg!(target_arch = "sparc64") {
        LinuxFlagArch::Sparc64
    } else {
        LinuxFlagArch::Generic
    }
}

#[cfg(all(
    unix,
    any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )
))]
const O_NONBLOCK_FLAG: i32 = 0x0004;
#[cfg(all(
    unix,
    any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )
))]
const O_NOFOLLOW_FLAG: i32 = 0x0100;
#[cfg(all(unix, any(target_os = "linux", target_os = "android")))]
const O_NONBLOCK_FLAG: i32 = linux_nonblock_flag(linux_flag_arch());
#[cfg(all(unix, any(target_os = "linux", target_os = "android")))]
const O_NOFOLLOW_FLAG: i32 = linux_nofollow_flag(linux_flag_arch());

#[cfg(all(
    unix,
    not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "linux",
        target_os = "android"
    ))
))]
compile_error!("preview-store verified reads need reviewed O_NOFOLLOW/O_NONBLOCK constants for this Unix target");

#[cfg(all(
    unix,
    any(target_os = "linux", target_os = "android"),
    not(any(
        target_arch = "arm",
        target_arch = "aarch64",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "m68k",
        target_arch = "mips",
        target_arch = "mips64",
        target_arch = "sparc",
        target_arch = "sparc64",
        target_arch = "x86",
        target_arch = "x86_64",
        target_arch = "csky",
        target_arch = "hexagon",
        target_arch = "loongarch64",
        target_arch = "riscv32",
        target_arch = "riscv64",
        target_arch = "s390x",
        target_arch = "wasm32"
    ))
))]
compile_error!("preview-store verified reads need reviewed Linux O_NOFOLLOW/O_NONBLOCK constants for this target architecture");

#[cfg(any(test, unix))]
#[allow(dead_code)] // non-host target errno variants are exercised by the mapping test
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NoFollowErrno {
    Linux,
    LinuxMips,
    LinuxSparc,
    PosixBsd,
    FreeBsd,
    NetBsd,
}

#[cfg(any(test, unix))]
const fn nofollow_errno(errno: NoFollowErrno) -> i32 {
    match errno {
        NoFollowErrno::Linux => 40,
        NoFollowErrno::LinuxMips => 90,
        NoFollowErrno::LinuxSparc | NoFollowErrno::PosixBsd => 62,
        NoFollowErrno::FreeBsd => 31,
        NoFollowErrno::NetBsd => 79,
    }
}

#[cfg(any(test, unix))]
const fn is_nofollow_errno(platform: NoFollowErrno, raw_errno: i32) -> bool {
    raw_errno == nofollow_errno(platform)
}

#[cfg(all(
    unix,
    target_os = "linux",
    any(target_arch = "mips", target_arch = "mips64")
))]
const TARGET_NOFOLLOW_ERRNO: NoFollowErrno = NoFollowErrno::LinuxMips;
#[cfg(all(
    unix,
    target_os = "linux",
    any(target_arch = "sparc", target_arch = "sparc64")
))]
const TARGET_NOFOLLOW_ERRNO: NoFollowErrno = NoFollowErrno::LinuxSparc;
#[cfg(all(
    unix,
    any(target_os = "linux", target_os = "android"),
    not(any(
        all(target_os = "linux", any(target_arch = "mips", target_arch = "mips64")),
        all(
            target_os = "linux",
            any(target_arch = "sparc", target_arch = "sparc64")
        )
    ))
))]
const TARGET_NOFOLLOW_ERRNO: NoFollowErrno = NoFollowErrno::Linux;
#[cfg(all(unix, target_os = "freebsd"))]
const TARGET_NOFOLLOW_ERRNO: NoFollowErrno = NoFollowErrno::FreeBsd;
#[cfg(all(unix, target_os = "netbsd"))]
const TARGET_NOFOLLOW_ERRNO: NoFollowErrno = NoFollowErrno::NetBsd;
#[cfg(all(
    unix,
    any(
        target_os = "macos",
        target_os = "ios",
        target_os = "openbsd",
        target_os = "dragonfly"
    )
))]
const TARGET_NOFOLLOW_ERRNO: NoFollowErrno = NoFollowErrno::PosixBsd;

#[cfg(unix)]
const ARTIFACT_OPEN_FLAGS: i32 = O_NONBLOCK_FLAG | O_NOFOLLOW_FLAG;

#[cfg(unix)]
fn is_symlink_open_error(error: &std::io::Error) -> bool {
    error
        .raw_os_error()
        .is_some_and(|errno| is_nofollow_errno(TARGET_NOFOLLOW_ERRNO, errno))
}

fn io_err(action: &'static str, err: &std::io::Error) -> PreviewStoreError {
    PreviewStoreError::Io {
        action,
        message: err.to_string(),
    }
}

/// A local launch target minted only by [`PreviewStore::publish`].
///
/// It has no public constructor and private fields, so a caller-supplied string or path can never
/// become one (R935-HTML-05).
#[derive(Debug, PartialEq, Eq)]
pub struct PreviewTarget {
    path: PathBuf,
    seq: u64,
}

impl PreviewTarget {
    /// The artifact path, for the opener to pass as data.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[derive(Debug)]
struct Artifact {
    seq: u64,
    path: PathBuf,
    bytes: usize,
    // A live handle pins the inode until ownership is released, preventing inode reuse.
    #[cfg(unix)]
    handle: fs::File,
}

#[cfg(unix)]
fn same_file(metadata: &fs::Metadata, handle: &fs::File) -> bool {
    use std::os::unix::fs::MetadataExt;
    handle
        .metadata()
        .is_ok_and(|owned| metadata.dev() == owned.dev() && metadata.ino() == owned.ino())
}

#[cfg(unix)]
impl Artifact {
    fn verify_removal(&self) -> Result<(), PreviewStoreError> {
        match fs::symlink_metadata(&self.path) {
            // Preserve the existing link-only discard exception. Unlink never follows it.
            Ok(meta) if meta.file_type().is_symlink() => Ok(()),
            Ok(meta) if meta.is_file() && same_file(&meta, &self.handle) => Ok(()),
            Ok(_) => Err(PreviewStoreError::Unsafe("artifact was replaced")),
            // An already absent entry needs no unlink, but can still release its accounting.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(PreviewStoreError::Unsafe("artifact could not be inspected")),
        }
    }
}

/// Owner of one editor instance's private preview directory and artifacts.
#[derive(Debug)]
pub struct PreviewStore {
    temp_root: PathBuf,
    store_id: u64,
    dir: Option<PathBuf>,
    #[cfg(unix)]
    dir_handle: Option<fs::File>,
    artifacts: Vec<Artifact>,
    total_bytes: usize,
    next_seq: u64,
}

fn unpredictable_suffix(counter: u64) -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u128(nanos);
    hasher.write_u64(counter);
    format!(
        "{}-{counter}-{nanos}-{:016x}",
        std::process::id(),
        hasher.finish()
    )
}

impl PreviewStore {
    /// A store rooted at the system temporary directory.
    #[must_use]
    pub fn new() -> Self {
        Self::with_temp_root(std::env::temp_dir())
    }

    /// A store rooted at `temp_root` (the document can never choose this path).
    #[must_use]
    pub fn with_temp_root(temp_root: PathBuf) -> Self {
        Self {
            temp_root,
            store_id: STORE_COUNTER.fetch_add(1, Ordering::Relaxed) + 1,
            dir: None,
            #[cfg(unix)]
            dir_handle: None,
            artifacts: Vec::new(),
            total_bytes: 0,
            next_seq: 0,
        }
    }

    /// Retained artifact count.
    #[must_use]
    pub fn artifact_count(&self) -> usize {
        self.artifacts.len()
    }

    /// Retained wrapper bytes.
    #[must_use]
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// The private directory, once created.
    #[must_use]
    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// Whether one more artifact of up to `bytes` fits (checked before any allocation).
    ///
    /// # Errors
    ///
    /// Returns [`PreviewStoreError::Capacity`] or [`PreviewStoreError::TooLarge`].
    pub fn check_capacity(&self, bytes: usize) -> Result<(), PreviewStoreError> {
        if bytes > MAX_PREVIEW_ARTIFACT_BYTES {
            return Err(PreviewStoreError::TooLarge { bytes });
        }
        if self.artifacts.len() >= MAX_PREVIEW_ARTIFACTS
            || self.total_bytes.saturating_add(bytes) > MAX_PREVIEW_TOTAL_BYTES
        {
            return Err(PreviewStoreError::Capacity);
        }
        Ok(())
    }

    /// Creates the exclusive private directory (mode `0700`) if it does not exist yet.
    ///
    /// # Errors
    ///
    /// Returns an error if the directory cannot be created exclusively or fails validation.
    pub fn ensure_dir(&mut self) -> Result<&Path, PreviewStoreError> {
        if self.dir.is_none() {
            let created = self.create_private_dir()?;
            #[cfg(unix)]
            {
                let handle = fs::File::open(&created)
                    .map_err(|e| io_err("opening the private directory", &e))?;
                let meta = fs::symlink_metadata(&created)
                    .map_err(|e| io_err("inspecting the private directory", &e))?;
                if !meta.is_dir() || !same_file(&meta, &handle) {
                    return Err(PreviewStoreError::Unsafe("private directory was replaced"));
                }
                self.dir_handle = Some(handle);
            }
            self.dir = Some(created);
        }
        self.dir
            .as_deref()
            .ok_or(PreviewStoreError::Unsafe("private directory missing"))
    }

    fn create_private_dir(&self) -> Result<PathBuf, PreviewStoreError> {
        let mut last = None;
        for attempt in 0..DIR_CREATE_ATTEMPTS {
            let name = format!(
                "editxr-preview-{}",
                unpredictable_suffix(self.store_id + attempt as u64)
            );
            let candidate = self.temp_root.join(name);
            let mut builder = DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&candidate) {
                Ok(()) => {
                    let meta = fs::symlink_metadata(&candidate)
                        .map_err(|e| io_err("inspecting the private directory", &e))?;
                    if meta.file_type().is_symlink() || !meta.is_dir() {
                        return Err(PreviewStoreError::Unsafe(
                            "private directory is not a plain directory",
                        ));
                    }
                    return Ok(candidate);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(e),
                Err(e) => return Err(io_err("creating the private directory", &e)),
            }
        }
        Err(last.map_or(
            PreviewStoreError::Unsafe("private directory could not be created"),
            |e| io_err("creating the private directory", &e),
        ))
    }

    fn verify_dir(&self) -> Result<&Path, PreviewStoreError> {
        let dir = self
            .dir
            .as_deref()
            .ok_or(PreviewStoreError::Unsafe("private directory missing"))?;
        let meta = fs::symlink_metadata(dir)
            .map_err(|_| PreviewStoreError::Unsafe("private directory missing"))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(PreviewStoreError::Unsafe("private directory was replaced"));
        }
        #[cfg(unix)]
        if !self
            .dir_handle
            .as_ref()
            .is_some_and(|handle| same_file(&meta, handle))
        {
            return Err(PreviewStoreError::Unsafe("private directory was replaced"));
        }
        Ok(dir)
    }

    /// Writes `bytes` as a new immutable artifact for `revision` and mints its launch target.
    ///
    /// Capacity is checked before the directory or file is allocated; the file is created with
    /// create-new semantics (refusing any existing path, symlinks included), written, synced and
    /// made read-only. Failure cleanup only attempts to remove this call's file; on Unix it
    /// checks directory and artifact identity first. Checks do not make later path operations atomic.
    ///
    /// # Errors
    ///
    /// Returns [`PreviewStoreError`] on capacity, size, validation or filesystem failure.
    pub fn publish(
        &mut self,
        revision: u64,
        bytes: &[u8],
    ) -> Result<PreviewTarget, PreviewStoreError> {
        self.check_capacity(bytes.len())?;
        self.ensure_dir()?;
        let dir = self.verify_dir()?.to_path_buf();
        let seq = self.next_seq;
        self.next_seq += 1;
        let path = dir.join(format!("preview-{seq}-r{revision}.html"));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        // create_new never follows or replaces: an existing file or symlink is an error and is
        // left alone, because this call did not create it.
        let mut file = options
            .open(&path)
            .map_err(|e| io_err("creating the artifact", &e))?;
        let finish = (|| {
            file.write_all(bytes)?;
            file.flush()?;
            file.sync_all()?;
            let mut perms = file.metadata()?.permissions();
            perms.set_readonly(true);
            #[cfg(unix)]
            {
                file.set_permissions(perms)
            }
            #[cfg(not(unix))]
            {
                fs::set_permissions(&path, perms)
            }
        })();
        #[cfg(not(unix))]
        drop(file);
        let artifact = Artifact {
            seq,
            path: path.clone(),
            bytes: bytes.len(),
            #[cfg(unix)]
            handle: file,
        };
        if let Err(e) = finish {
            #[cfg(unix)]
            if self.verify_dir().is_ok() && artifact.verify_removal().is_ok() {
                remove_owned_file(&path);
            }
            #[cfg(not(unix))]
            remove_owned_file(&path);
            return Err(io_err("writing the artifact", &e));
        }
        self.artifacts.push(artifact);
        self.total_bytes += bytes.len();
        Ok(PreviewTarget { path, seq })
    }

    /// Confirms `target` is a live artifact of this store: owned, in the private directory, and
    /// still a plain regular file (not replaced by a symlink), with matching Unix device/inode identity.
    ///
    /// # Errors
    ///
    /// Returns [`PreviewStoreError::NotOwned`] or [`PreviewStoreError::Unsafe`].
    pub fn verify(&self, target: &PreviewTarget) -> Result<(), PreviewStoreError> {
        // The minted target selects an ownership record; Unix handle identity also checks
        // that the current pathname still names the object that record owns.
        let Some(artifact) = self
            .artifacts
            .iter()
            .find(|a| a.seq == target.seq && a.path == target.path)
        else {
            return Err(PreviewStoreError::NotOwned);
        };
        #[cfg(not(unix))]
        let _ = artifact;
        let dir = self.verify_dir()?;
        if target.path.parent() != Some(dir) {
            return Err(PreviewStoreError::NotOwned);
        }
        let meta = fs::symlink_metadata(&target.path)
            .map_err(|_| PreviewStoreError::Unsafe("artifact missing"))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(PreviewStoreError::Unsafe("artifact is not a regular file"));
        }
        #[cfg(unix)]
        if !same_file(&meta, &artifact.handle) {
            return Err(PreviewStoreError::Unsafe("artifact was replaced"));
        }
        Ok(())
    }

    /// Reads the bytes of an owned artifact through the descriptor whose ownership was checked.
    ///
    /// On Unix this runs the same pathname checks as [`verify`](Self::verify), opens the artifact
    /// read-only and non-blocking, validates that exact open descriptor (a regular file with the same
    /// device and inode as the handle this store retained when it published the artifact), and then
    /// reads from that descriptor only. The path is never reopened after the check, so a replacement
    /// installed after the open cannot supply the returned bytes. The read is bounded by the artifact
    /// size recorded at publication, never by the current length of whatever the path names.
    ///
    /// This secures the bytes this call returns. It does not secure a consumer that opens the
    /// pathname itself (an external browser), does not detect in-place mutation of the same inode,
    /// and adds no mode or uid policy: an owner-readable chmod of the same inode is still accepted.
    /// The open refuses a final symlink as a replaced artifact, while the descriptor identity
    /// check still refuses other replacements before any byte is read.
    /// On non-Unix targets the descriptor identity is unavailable, so this performs
    /// [`verify`](Self::verify) and a bounded path read.
    ///
    /// # Errors
    ///
    /// Returns [`PreviewStoreError::NotOwned`], [`PreviewStoreError::Unsafe`] (the same classes as
    /// [`verify`](Self::verify) plus `"artifact was truncated"`), or [`PreviewStoreError::Io`].
    pub fn read_verified(&self, target: &PreviewTarget) -> Result<Vec<u8>, PreviewStoreError> {
        self.read_verified_with(target, &mut |_| {})
    }

    /// [`read_verified`](Self::read_verified) with a deterministic interposition seam for tests.
    #[doc(hidden)]
    pub fn read_verified_interposed(
        &self,
        target: &PreviewTarget,
        hook: &mut dyn FnMut(ReadStage),
    ) -> Result<Vec<u8>, PreviewStoreError> {
        self.read_verified_with(target, hook)
    }

    fn read_verified_with(
        &self,
        target: &PreviewTarget,
        hook: &mut dyn FnMut(ReadStage),
    ) -> Result<Vec<u8>, PreviewStoreError> {
        self.verify(target)?;
        let Some(artifact) = self
            .artifacts
            .iter()
            .find(|a| a.seq == target.seq && a.path == target.path)
        else {
            return Err(PreviewStoreError::NotOwned);
        };
        hook(ReadStage::AfterPathChecks);
        #[cfg(unix)]
        let mut file = {
            use std::os::unix::fs::OpenOptionsExt;
            OpenOptions::new()
                .read(true)
                .custom_flags(ARTIFACT_OPEN_FLAGS)
                .open(&target.path)
                .map_err(|e| {
                    if is_symlink_open_error(&e) {
                        PreviewStoreError::Unsafe("artifact was replaced")
                    } else {
                        io_err("opening the artifact", &e)
                    }
                })?
        };
        #[cfg(not(unix))]
        let mut file =
            fs::File::open(&target.path).map_err(|e| io_err("opening the artifact", &e))?;
        hook(ReadStage::AfterOpen);
        // Validate the descriptor actually read, not the pathname.
        let meta = file
            .metadata()
            .map_err(|e| io_err("inspecting the artifact", &e))?;
        #[cfg(not(unix))]
        if !meta.is_file() {
            return Err(PreviewStoreError::Unsafe("artifact is not a regular file"));
        }
        #[cfg(unix)]
        if !same_file(&meta, &artifact.handle) {
            return Err(PreviewStoreError::Unsafe("artifact was replaced"));
        }
        hook(ReadStage::AfterDescriptorCheck);
        let mut bytes = Vec::with_capacity(artifact.bytes);
        let wanted = artifact.bytes as u64;
        (&mut file)
            .take(wanted)
            .read_to_end(&mut bytes)
            .map_err(|e| io_err("reading the artifact", &e))?;
        if bytes.len() != artifact.bytes {
            return Err(PreviewStoreError::Unsafe("artifact was truncated"));
        }
        Ok(bytes)
    }

    /// Removes one artifact this store owns (a failed or refused launch). On Unix, completed
    /// directory or regular-file substitutions are refused; a substituted symlink may be removed
    /// as a link entry only, never following its target.
    ///
    /// # Errors
    ///
    /// Returns [`PreviewStoreError::NotOwned`] if the target is not owned, or on Unix
    /// [`PreviewStoreError::Unsafe`] if its directory or non-symlink entry was replaced.
    pub fn discard(&mut self, target: &PreviewTarget) -> Result<(), PreviewStoreError> {
        let Some(index) = self
            .artifacts
            .iter()
            .position(|a| a.seq == target.seq && a.path == target.path)
        else {
            return Err(PreviewStoreError::NotOwned);
        };
        #[cfg(unix)]
        {
            self.verify_dir()?;
            self.artifacts[index].verify_removal()?;
        }
        let artifact = self.artifacts.remove(index);
        self.total_bytes -= artifact.bytes;
        remove_owned_file(&artifact.path);
        Ok(())
    }
}

impl Default for PreviewStore {
    fn default() -> Self {
        Self::new()
    }
}

/// Removes exactly one owned artifact path; `remove_file` never follows a symlink.
fn remove_owned_file(path: &Path) {
    #[cfg(unix)]
    {
        // Read-only mode on the file does not block unlink; the directory is ours (0700).
    }
    let _ = fs::remove_file(path);
}

impl Drop for PreviewStore {
    fn drop(&mut self) {
        #[cfg(unix)]
        if self.verify_dir().is_err() {
            return;
        }
        for artifact in self.artifacts.drain(..) {
            #[cfg(unix)]
            if artifact.verify_removal().is_err() {
                continue;
            }
            remove_owned_file(&artifact.path);
        }
        #[cfg(unix)]
        if self.verify_dir().is_err() {
            return;
        }
        if let Some(dir) = self.dir.take() {
            // Non-recursive: fails harmlessly if anything else is inside.
            let _ = fs::remove_dir(dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::ScratchDir as TempDir;

    // traceability: untraced - Linux open flags must match the target ABI (EX-669)
    #[test]
    fn linux_open_flags_match_each_reviewed_architecture_abi() {
        assert_eq!(linux_nofollow_flag(LinuxFlagArch::Arm), 0x8000);
        assert_eq!(linux_nofollow_flag(LinuxFlagArch::Aarch64), 0x8000);
        assert_eq!(linux_nofollow_flag(LinuxFlagArch::PowerPc), 0x8000);
        assert_eq!(linux_nofollow_flag(LinuxFlagArch::PowerPc64), 0x8000);
        assert_eq!(linux_nofollow_flag(LinuxFlagArch::M68k), 0x8000);
        assert_eq!(
            linux_nofollow_flag(LinuxFlagArch::AndroidRiscv64),
            0x0040_0000
        );
        assert_eq!(linux_nofollow_flag(LinuxFlagArch::Generic), 0x20000);
        assert_eq!(linux_nonblock_flag(LinuxFlagArch::Mips), 0x80);
        assert_eq!(linux_nonblock_flag(LinuxFlagArch::Mips64), 0x80);
        assert_eq!(linux_nonblock_flag(LinuxFlagArch::Sparc), 0x4000);
        assert_eq!(linux_nonblock_flag(LinuxFlagArch::Sparc64), 0x4000);
        assert_eq!(linux_nonblock_flag(LinuxFlagArch::Arm), 0x800);
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    // traceability: untraced - the compiled target selects its reviewed ABI flags (EX-669)
    #[test]
    fn linux_current_target_open_flags_match_architecture_table() {
        assert_eq!(O_NOFOLLOW_FLAG, linux_nofollow_flag(linux_flag_arch()));
        assert_eq!(O_NONBLOCK_FLAG, linux_nonblock_flag(linux_flag_arch()));
    }

    // traceability: untraced - verified artifact opens retain both safety flags (EX-669)
    #[cfg(unix)]
    #[test]
    fn artifact_open_flags_keep_nonblocking_and_nofollow() {
        assert_ne!(O_NONBLOCK_FLAG, 0);
        assert_ne!(O_NOFOLLOW_FLAG, 0);
        assert_eq!(ARTIFACT_OPEN_FLAGS & O_NONBLOCK_FLAG, O_NONBLOCK_FLAG);
        assert_eq!(ARTIFACT_OPEN_FLAGS & O_NOFOLLOW_FLAG, O_NOFOLLOW_FLAG);
    }

    // traceability: untraced - O_NOFOLLOW errno translation is platform-specific (EX-669)
    #[test]
    fn nofollow_errno_mapping_covers_non_posix_bsd_errors_only() {
        for platform in [NoFollowErrno::Linux, NoFollowErrno::PosixBsd] {
            assert!(is_nofollow_errno(platform, nofollow_errno(platform)));
            assert!(!is_nofollow_errno(platform, 2));
        }
        assert!(is_nofollow_errno(NoFollowErrno::LinuxMips, 90));
        assert!(is_nofollow_errno(NoFollowErrno::LinuxSparc, 62));
        assert!(is_nofollow_errno(NoFollowErrno::FreeBsd, 31));
        assert!(is_nofollow_errno(NoFollowErrno::NetBsd, 79));
        assert!(!is_nofollow_errno(NoFollowErrno::FreeBsd, 62));
        assert!(!is_nofollow_errno(NoFollowErrno::NetBsd, 62));
    }

    fn store() -> (PreviewStore, TempDir) {
        let root = TempDir::new("preview-store");
        (
            PreviewStore::with_temp_root(root.path().to_path_buf()),
            root,
        )
    }

    // traceability: untraced - R935-HTML-05 exclusive private directory and create-new artifact
    // mutant: create the artifact in the shared temp root, or with a predictable overwritable name
    #[test]
    fn publish_creates_private_dir_and_immutable_artifact() {
        let (mut store, root) = store();
        let target = store.publish(9, b"<html>wrapper</html>").unwrap();
        let dir = store.dir().unwrap().to_path_buf();
        assert_eq!(dir.parent(), Some(root.path()));
        assert!(dir
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("editxr-preview-"));
        assert_eq!(target.path().parent(), Some(dir.as_path()));
        assert_eq!(fs::read(target.path()).unwrap(), b"<html>wrapper</html>");
        assert!(target.path().to_string_lossy().ends_with("-r9.html"));
        let meta = fs::metadata(target.path()).unwrap();
        assert!(meta.permissions().readonly(), "artifact must be immutable");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(meta.permissions().mode() & 0o777, 0o400);
        }
        store.verify(&target).unwrap();
        // A second publish for the same revision never reuses the path handed out before.
        let second = store.publish(9, b"two").unwrap();
        assert_ne!(second.path(), target.path());
        assert_eq!(fs::read(target.path()).unwrap(), b"<html>wrapper</html>");
    }

    // traceability: untraced - R935-HTML-05 pre-existing and symlink artifact targets
    // mutant: open the artifact with truncate/overwrite instead of create-new
    #[cfg(unix)]
    #[test]
    fn existing_file_or_symlink_target_is_refused_and_sentinels_survive() {
        let (mut store, root) = store();
        let dir = store.ensure_dir().unwrap().to_path_buf();
        let sentinel = root.path().join("sentinel.txt");
        fs::write(&sentinel, b"keep me").unwrap();
        // seq 0 is a symlink to the sentinel, seq 1 is a plain pre-existing file.
        std::os::unix::fs::symlink(&sentinel, dir.join("preview-0-r3.html")).unwrap();
        fs::write(dir.join("preview-1-r3.html"), b"planted").unwrap();
        for _ in 0..2 {
            let err = store.publish(3, b"new bytes").unwrap_err();
            assert!(matches!(err, PreviewStoreError::Io { .. }), "{err:?}");
        }
        assert_eq!(fs::read(&sentinel).unwrap(), b"keep me");
        assert_eq!(fs::read(dir.join("preview-1-r3.html")).unwrap(), b"planted");
        assert_eq!(store.artifact_count(), 0);
        assert_eq!(store.total_bytes(), 0);
        // The store recovers on the next sequence number without any retry loop.
        let ok = store.publish(3, b"fine").unwrap();
        assert_eq!(fs::read(ok.path()).unwrap(), b"fine");
        drop(store);
        // Dropping removed only its own artifact; planted entries and the sentinel remain, and the
        // non-recursive directory removal left the non-empty directory alone.
        assert_eq!(fs::read(&sentinel).unwrap(), b"keep me");
        assert!(dir.join("preview-1-r3.html").exists());
        assert!(dir.exists());
    }

    // traceability: untraced - R935-HTML-05 a swapped symlink is detected before launch
    // mutant: skip the regular-file re-verification at dispatch
    #[cfg(unix)]
    #[test]
    fn verify_refuses_an_artifact_replaced_by_a_symlink() {
        let (mut store, root) = store();
        let target = store.publish(1, b"x").unwrap();
        let outside = root.path().join("outside.html");
        fs::write(&outside, b"outside").unwrap();
        fs::remove_file(target.path()).unwrap();
        std::os::unix::fs::symlink(&outside, target.path()).unwrap();
        assert!(matches!(
            store.verify(&target),
            Err(PreviewStoreError::Unsafe(_))
        ));
        // Discarding removes only the link entry, never what it points to.
        store.discard(&target).unwrap();
        assert_eq!(fs::read(&outside).unwrap(), b"outside");
    }

    // traceability: untraced - R935-HTML-05 targets only exist through ownership
    // mutant: accept a target minted by another store, or one already discarded
    #[test]
    fn foreign_and_discarded_targets_are_not_owned() {
        let (mut a, _ra) = store();
        let (mut b, _rb) = store();
        let ta = a.publish(1, b"a").unwrap();
        let tb = b.publish(1, b"b").unwrap();
        assert_eq!(b.verify(&ta), Err(PreviewStoreError::NotOwned));
        assert_eq!(a.verify(&tb), Err(PreviewStoreError::NotOwned));
        assert_eq!(b.discard(&ta), Err(PreviewStoreError::NotOwned));
        assert!(ta.path().exists(), "a foreign discard must not delete");
        a.discard(&ta).unwrap();
        assert!(!ta.path().exists());
        assert_eq!(a.verify(&ta), Err(PreviewStoreError::NotOwned));
        assert_eq!(a.discard(&ta), Err(PreviewStoreError::NotOwned));
        assert_eq!(a.total_bytes(), 0);
    }

    // traceability: untraced - R935-HTML-08 eight artifacts, eight MiB, one MiB each
    // mutant: raise any of the three bounds by one, or check them after allocation
    #[test]
    fn capacity_bounds_hold_on_both_sides_and_fail_before_allocation() {
        let (mut store, _root) = store();
        let big = vec![b'a'; MAX_PREVIEW_ARTIFACT_BYTES];
        assert_eq!(
            store.publish(1, &vec![b'a'; MAX_PREVIEW_ARTIFACT_BYTES + 1]),
            Err(PreviewStoreError::TooLarge {
                bytes: MAX_PREVIEW_ARTIFACT_BYTES + 1
            })
        );
        assert!(
            store.dir().is_none(),
            "an oversize request allocates nothing"
        );
        for n in 0..MAX_PREVIEW_ARTIFACTS {
            store.publish(n as u64, &big).unwrap();
        }
        assert_eq!(store.artifact_count(), 8);
        assert_eq!(store.total_bytes(), MAX_PREVIEW_TOTAL_BYTES);
        let files_before = fs::read_dir(store.dir().unwrap()).unwrap().count();
        assert_eq!(store.publish(99, b"x"), Err(PreviewStoreError::Capacity));
        assert_eq!(
            fs::read_dir(store.dir().unwrap()).unwrap().count(),
            files_before
        );
        assert_eq!(store.artifact_count(), 8);
        // Byte budget on its own: seven large plus a small one fit, one byte over does not.
        let (mut s2, _r2) = store_pair();
        for n in 0..7 {
            s2.publish(n, &big).unwrap();
        }
        s2.publish(8, &big[..MAX_PREVIEW_ARTIFACT_BYTES - 1])
            .unwrap();
        assert_eq!(s2.total_bytes(), MAX_PREVIEW_TOTAL_BYTES - 1);
        assert_eq!(s2.check_capacity(2), Err(PreviewStoreError::Capacity));
        assert!(
            PreviewStore::with_temp_root(PathBuf::from("/nonexistent-preview-root"))
                .check_capacity(1)
                .is_ok()
        );
    }

    fn store_pair() -> (PreviewStore, TempDir) {
        store()
    }

    // traceability: untraced - R935-HTML-09 forced creation failure leaves nothing behind
    // mutant: leave a half-created artifact or directory after a failed creation
    #[test]
    fn creation_failure_launches_nothing_and_leaves_no_artifact() {
        let mut store =
            PreviewStore::with_temp_root(PathBuf::from("/nonexistent-root-for-preview"));
        let err = store.publish(1, b"x").unwrap_err();
        assert!(matches!(err, PreviewStoreError::Io { .. }), "{err:?}");
        assert_eq!(store.artifact_count(), 0);
        assert!(store.dir().is_none());
    }

    // traceability: untraced - R935-HTML-09 normal exit removes only owned artifacts
    // mutant: remove the whole directory recursively, or leave owned artifacts behind
    #[test]
    fn drop_removes_owned_artifacts_and_empty_dir_only() {
        let (mut store, root) = store();
        let t1 = store.publish(1, b"one").unwrap();
        let t2 = store.publish(2, b"two").unwrap();
        let dir = store.dir().unwrap().to_path_buf();
        let stray = root.path().join("stray.txt");
        fs::write(&stray, b"unrelated").unwrap();
        let p1 = t1.path().to_path_buf();
        let p2 = t2.path().to_path_buf();
        drop(store);
        assert!(!p1.exists() && !p2.exists());
        assert!(!dir.exists(), "empty private directory is removed");
        assert_eq!(fs::read(&stray).unwrap(), b"unrelated");
        // A foreign file inside the directory makes the non-recursive removal leave it intact.
        let (mut s3, _r3) = store_pair();
        s3.publish(1, b"x").unwrap();
        let d3 = s3.dir().unwrap().to_path_buf();
        fs::write(d3.join("foreign.txt"), b"foreign").unwrap();
        drop(s3);
        assert_eq!(fs::read(d3.join("foreign.txt")).unwrap(), b"foreign");
    }

    // traceability: untraced - R935-HTML-09 discard removes only the failed job's artifact
    // mutant: discard removes every artifact, or none
    #[test]
    fn discard_removes_only_that_artifact_and_frees_capacity() {
        let (mut store, _root) = store();
        let keep = store.publish(1, b"keep").unwrap();
        let drop_me = store.publish(2, b"drop").unwrap();
        store.discard(&drop_me).unwrap();
        assert!(keep.path().exists() && !drop_me.path().exists());
        assert_eq!(store.artifact_count(), 1);
        assert_eq!(store.total_bytes(), 4);
    }

    // traceability: untraced - R935-HTML-05 / HTML-08 error text is bounded and one line
    // mutant: include document bytes or paths from untrusted input in the error text
    #[test]
    fn store_errors_render_as_bounded_single_lines() {
        for e in [
            PreviewStoreError::Capacity,
            PreviewStoreError::TooLarge { bytes: 5 },
            PreviewStoreError::NotOwned,
            PreviewStoreError::Unsafe("artifact missing"),
            PreviewStoreError::Io {
                action: "creating the artifact",
                message: "denied".into(),
            },
        ] {
            let text = e.to_string();
            assert!(!text.contains('\n') && text.len() < 120, "{text}");
        }
    }
}
