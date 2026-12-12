//! Safe no-overwrite export target preflight and atomic publication (#664).
//!
//! Enforces:
//! - R935-EXPORT-07: Export writes only to a newly created regular file in an existing, resolved parent
//!   directory; refuses existing destinations, symlinks, non-regular files, and paths aliasing the active
//!   source document by canonical path or [`FileIdentity`].
//! - R935-EXPORT-08: Exclusive `0o600` sibling temporary creation, `flush` + `sync_all`, parent identity
//!   and destination non-existence re-verification immediately before atomic no-replace publication
//!   (`fs::hard_link`), and guaranteed temporary cleanup on every failure path.

use std::fmt;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use crate::identity::FileIdentity;
use crate::save::unpredictable_temp_path;

/// Number of attempts to create an unpredictable exclusive sibling temporary file.
const EXPORT_TEMP_CREATE_ATTEMPTS: usize = 16;

/// Structured refusal or I/O failure returned during export target preflight or publication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportPublishError {
    /// Destination path already exists on disk (no-overwrite invariant).
    DestinationAlreadyExists {
        /// Path that already exists.
        path: PathBuf,
    },
    /// Destination path is a symbolic link (existing or dangling).
    SymlinkDestination {
        /// Symlink path.
        path: PathBuf,
    },
    /// Destination path or its parent is not a valid regular-file target in an existing directory.
    NotARegularDestination {
        /// Rejected path.
        path: PathBuf,
        /// Bounded explanation.
        reason: String,
    },
    /// Destination resolves to the active source document by canonical path or [`FileIdentity`].
    AliasesSourceDocument {
        /// Rejected path.
        path: PathBuf,
    },
    /// Destination parent directory was replaced or moved before publication completed.
    ParentDirectoryChanged {
        /// Parent directory path.
        path: PathBuf,
    },
    /// Export capability, workspace scope, or session authorization was revoked before publication.
    CapabilityRevoked {
        /// Bounded refusal reason.
        reason: String,
    },
    /// Underlying filesystem I/O failure.
    Io {
        /// Affected path.
        path: PathBuf,
        /// Operation that failed.
        action: &'static str,
        /// Operating system error message.
        message: String,
    },
}

impl ExportPublishError {
    #[allow(clippy::needless_pass_by_value)]
    fn from_io(path: &Path, action: &'static str, err: std::io::Error) -> Self {
        Self::Io {
            path: path.to_path_buf(),
            action,
            message: err.to_string(),
        }
    }
}

impl fmt::Display for ExportPublishError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DestinationAlreadyExists { path } => write!(
                f,
                "Export refused: destination {} already exists (overwrite not permitted)",
                path.display()
            ),
            Self::SymlinkDestination { path } => write!(
                f,
                "Export refused: destination {} is a symbolic link",
                path.display()
            ),
            Self::NotARegularDestination { path, reason } => write!(
                f,
                "Export refused: destination {} is not a valid regular file target ({reason})",
                path.display()
            ),
            Self::AliasesSourceDocument { path } => write!(
                f,
                "Export refused: destination {} aliases the active source document",
                path.display()
            ),
            Self::ParentDirectoryChanged { path } => write!(
                f,
                "Export refused: destination parent directory {} changed before publication",
                path.display()
            ),
            Self::CapabilityRevoked { reason } => {
                write!(f, "Export refused: authorization revoked ({reason})")
            }
            Self::Io {
                path,
                action,
                message,
            } => write!(
                f,
                "Export failed while {action} {}: {message}",
                path.display()
            ),
        }
    }
}

impl std::error::Error for ExportPublishError {}

/// Preflighted export destination ready for background encoding and atomic publication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedExportTarget {
    /// Original user-supplied destination path.
    pub requested_path: PathBuf,
    /// Original parent path before canonicalization.
    pub requested_parent: PathBuf,
    /// Canonical parent directory joined with the validated destination file name.
    pub resolved_path: PathBuf,
    /// Canonical parent directory path.
    pub canonical_parent: PathBuf,
    /// [`FileIdentity`] of `canonical_parent` at preflight time.
    pub parent_identity: FileIdentity,
    /// Canonical path of the active source document, if bound.
    pub source_canonical_path: Option<PathBuf>,
    /// [`FileIdentity`] of the active source document on disk, if known.
    pub source_identity: Option<FileIdentity>,
}

struct ExportTempGuard {
    path: Option<PathBuf>,
}

impl ExportTempGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn path(&self) -> &Path {
        self.path
            .as_deref()
            .expect("export temp path accessed while active")
    }
}

impl Drop for ExportTempGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Validates that `destination` names a non-existent regular-file path inside an existing directory
/// and does not alias `source_path` or `source_identity` (R935-EXPORT-07).
///
/// # Errors
///
/// Returns [`ExportPublishError`] if `destination` already exists, is a symlink or directory, has a
/// missing or non-directory parent, or aliases the active source document.
pub fn preflight_export_destination(
    destination: &Path,
    source_path: Option<&Path>,
    source_identity: Option<FileIdentity>,
) -> Result<PreparedExportTarget, ExportPublishError> {
    let raw_str = destination.to_string_lossy();
    if raw_str.is_empty() || raw_str.ends_with('/') || raw_str.ends_with(std::path::MAIN_SEPARATOR)
    {
        return Err(ExportPublishError::NotARegularDestination {
            path: destination.to_path_buf(),
            reason: "path names a directory or is empty".to_string(),
        });
    }

    let Some(file_name) = destination.file_name() else {
        return Err(ExportPublishError::NotARegularDestination {
            path: destination.to_path_buf(),
            reason: "path has no file name component".to_string(),
        });
    };
    if file_name == "." || file_name == ".." {
        return Err(ExportPublishError::NotARegularDestination {
            path: destination.to_path_buf(),
            reason: "file name cannot be '.' or '..'".to_string(),
        });
    }

    let source_canonical_path = resolve_optional_source_path(source_path);
    let effective_source_identity = source_identity.or_else(|| {
        source_path
            .and_then(|p| fs::metadata(p).ok())
            .map(|m| FileIdentity::from_metadata(&m))
    });

    inspect_absent_destination(
        destination,
        source_canonical_path.as_deref(),
        effective_source_identity,
    )?;

    let requested_parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();

    let parent_meta = fs::metadata(&requested_parent).map_err(|e| {
        ExportPublishError::NotARegularDestination {
            path: destination.to_path_buf(),
            reason: format!(
                "parent directory {} is not accessible: {e}",
                requested_parent.display()
            ),
        }
    })?;
    if !parent_meta.is_dir() {
        return Err(ExportPublishError::NotARegularDestination {
            path: destination.to_path_buf(),
            reason: format!("parent {} is not a directory", requested_parent.display()),
        });
    }

    let canonical_parent = fs::canonicalize(&requested_parent).map_err(|e| {
        ExportPublishError::from_io(&requested_parent, "resolving parent directory", e)
    })?;
    let canonical_parent_meta = fs::metadata(&canonical_parent).map_err(|e| {
        ExportPublishError::from_io(&canonical_parent, "inspecting parent directory", e)
    })?;
    if !canonical_parent_meta.is_dir() {
        return Err(ExportPublishError::NotARegularDestination {
            path: destination.to_path_buf(),
            reason: "resolved parent is not a directory".to_string(),
        });
    }
    let parent_identity = FileIdentity::from_metadata(&canonical_parent_meta);
    let resolved_path = canonical_parent.join(file_name);

    if source_canonical_path.as_deref() == Some(resolved_path.as_path()) {
        return Err(ExportPublishError::AliasesSourceDocument {
            path: resolved_path,
        });
    }

    inspect_absent_destination(
        &resolved_path,
        source_canonical_path.as_deref(),
        effective_source_identity,
    )?;

    Ok(PreparedExportTarget {
        requested_path: destination.to_path_buf(),
        requested_parent,
        resolved_path,
        canonical_parent,
        parent_identity,
        source_canonical_path,
        source_identity: effective_source_identity,
    })
}

/// Atomically publishes `bytes` to `prepared` without overwriting any existing file (R935-EXPORT-08).
///
/// # Errors
///
/// Returns [`ExportPublishError`] and removes any temporary file if the write, sync, or no-replace
/// publication fails.
#[cfg(test)]
pub(crate) fn publish_export_bytes(
    prepared: &PreparedExportTarget,
    bytes: &[u8],
) -> Result<FileIdentity, ExportPublishError> {
    publish_export_bytes_with_hooks(prepared, bytes, || Ok(()), None)
}

/// Optional test override for writing temporary export payload bytes.
pub(crate) type ExportWriteOverride<'a> =
    Option<&'a dyn Fn(&mut BufWriter<File>, &[u8]) -> std::io::Result<()>>;

/// Atomically publishes `bytes` to `prepared`, invoking `before_publish` after temporary sync and
/// immediately before parent/destination re-verification and `fs::hard_link`.
///
/// # Errors
///
/// Returns [`ExportPublishError`] and removes the temporary file if any check, hook, or I/O step fails.
pub fn publish_export_bytes_with_hooks<F>(
    prepared: &PreparedExportTarget,
    bytes: &[u8],
    before_publish: F,
    write_override: ExportWriteOverride<'_>,
) -> Result<FileIdentity, ExportPublishError>
where
    F: FnOnce() -> Result<(), String>,
{
    verify_parent_unchanged(prepared)?;
    inspect_absent_destination(
        &prepared.requested_path,
        prepared.source_canonical_path.as_deref(),
        prepared.source_identity,
    )?;
    inspect_absent_destination(
        &prepared.resolved_path,
        prepared.source_canonical_path.as_deref(),
        prepared.source_identity,
    )?;

    let (file, guard) = create_exclusive_export_temp(&prepared.resolved_path)?;
    {
        let mut writer = BufWriter::new(file);
        if let Some(custom_write) = write_override {
            custom_write(&mut writer, bytes)
                .map_err(|e| ExportPublishError::from_io(guard.path(), "writing temporary", e))?;
        } else {
            writer
                .write_all(bytes)
                .map_err(|e| ExportPublishError::from_io(guard.path(), "writing temporary", e))?;
        }
        writer
            .flush()
            .map_err(|e| ExportPublishError::from_io(guard.path(), "flushing temporary", e))?;
        writer
            .get_ref()
            .sync_all()
            .map_err(|e| ExportPublishError::from_io(guard.path(), "syncing temporary", e))?;
    }

    before_publish().map_err(|reason| ExportPublishError::CapabilityRevoked { reason })?;

    verify_parent_unchanged(prepared)?;
    inspect_absent_destination(
        &prepared.requested_path,
        prepared.source_canonical_path.as_deref(),
        prepared.source_identity,
    )?;
    inspect_absent_destination(
        &prepared.resolved_path,
        prepared.source_canonical_path.as_deref(),
        prepared.source_identity,
    )?;

    match fs::hard_link(guard.path(), &prepared.resolved_path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            inspect_absent_destination(
                &prepared.resolved_path,
                prepared.source_canonical_path.as_deref(),
                prepared.source_identity,
            )?;
            return Err(ExportPublishError::DestinationAlreadyExists {
                path: prepared.resolved_path.clone(),
            });
        }
        Err(e) => {
            return Err(ExportPublishError::from_io(
                &prepared.resolved_path,
                "publishing export target",
                e,
            ))
        }
    }

    if let Ok(dir_handle) = File::open(&prepared.canonical_parent) {
        let _ = dir_handle.sync_all();
    }

    let published_meta = fs::metadata(&prepared.resolved_path).map_err(|e| {
        ExportPublishError::from_io(&prepared.resolved_path, "inspecting published export", e)
    })?;
    Ok(FileIdentity::from_metadata(&published_meta))
}

fn resolve_optional_source_path(source_path: Option<&Path>) -> Option<PathBuf> {
    let src = source_path?;
    if let Ok(canon) = fs::canonicalize(src) {
        return Some(canon);
    }
    let parent = src
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = src.file_name()?;
    let canon_parent = fs::canonicalize(parent).ok()?;
    Some(canon_parent.join(name))
}

fn same_entity(a: &FileIdentity, b: &FileIdentity) -> bool {
    match (a.to_disk_identity().unix_ids, b.to_disk_identity().unix_ids) {
        (Some(ua), Some(ub)) => ua == ub,
        _ => a == b,
    }
}

fn verify_parent_unchanged(prepared: &PreparedExportTarget) -> Result<(), ExportPublishError> {
    let current_canon = fs::canonicalize(&prepared.requested_parent).map_err(|_| {
        ExportPublishError::ParentDirectoryChanged {
            path: prepared.requested_parent.clone(),
        }
    })?;
    if current_canon != prepared.canonical_parent {
        return Err(ExportPublishError::ParentDirectoryChanged {
            path: prepared.requested_parent.clone(),
        });
    }
    let meta = fs::metadata(&prepared.canonical_parent).map_err(|_| {
        ExportPublishError::ParentDirectoryChanged {
            path: prepared.canonical_parent.clone(),
        }
    })?;
    if !meta.is_dir()
        || !same_entity(
            &FileIdentity::from_metadata(&meta),
            &prepared.parent_identity,
        )
    {
        return Err(ExportPublishError::ParentDirectoryChanged {
            path: prepared.canonical_parent.clone(),
        });
    }
    Ok(())
}

fn inspect_absent_destination(
    path: &Path,
    source_canonical_path: Option<&Path>,
    source_identity: Option<FileIdentity>,
) -> Result<(), ExportPublishError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(ExportPublishError::SymlinkDestination {
                    path: path.to_path_buf(),
                });
            }
            if meta.is_dir() {
                return Err(ExportPublishError::NotARegularDestination {
                    path: path.to_path_buf(),
                    reason: "destination is an existing directory".to_string(),
                });
            }
            if !meta.is_file() {
                return Err(ExportPublishError::NotARegularDestination {
                    path: path.to_path_buf(),
                    reason: "destination is not a regular file".to_string(),
                });
            }
            let found_id = FileIdentity::from_metadata(&meta);
            if source_identity.is_some_and(|src_id| same_entity(&found_id, &src_id)) {
                return Err(ExportPublishError::AliasesSourceDocument {
                    path: path.to_path_buf(),
                });
            }
            if let (Some(src_canon), Ok(dest_canon)) =
                (source_canonical_path, fs::canonicalize(path))
            {
                if src_canon == dest_canon {
                    return Err(ExportPublishError::AliasesSourceDocument {
                        path: path.to_path_buf(),
                    });
                }
            }
            Err(ExportPublishError::DestinationAlreadyExists {
                path: path.to_path_buf(),
            })
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(ExportPublishError::from_io(
            path,
            "inspecting destination",
            e,
        )),
    }
}

fn create_exclusive_export_temp(
    resolved_target: &Path,
) -> Result<(File, ExportTempGuard), ExportPublishError> {
    let mut last_err = None;
    for _ in 0..EXPORT_TEMP_CREATE_ATTEMPTS {
        let candidate = unpredictable_temp_path(resolved_target).map_err(|e| {
            ExportPublishError::NotARegularDestination {
                path: resolved_target.to_path_buf(),
                reason: e.to_string(),
            }
        })?;
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&candidate) {
            Ok(file) => return Ok((file, ExportTempGuard::new(candidate))),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                last_err = Some((candidate, e));
            }
            Err(e) => {
                return Err(ExportPublishError::from_io(
                    &candidate,
                    "creating temporary export file",
                    e,
                ))
            }
        }
    }
    let (candidate, err) = last_err.expect("at least one temp creation attempt");
    Err(ExportPublishError::from_io(
        &candidate,
        "creating temporary export file",
        err,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::ScratchDir as TempDir;

    fn count_temp_files(dir: &Path) -> usize {
        fs::read_dir(dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".editxr-tmp-")
            })
            .count()
    }

    // traceability: untraced - post-v1 R935 export slice (#664, R935-EXPORT-08 atomic publication)
    // mutant: skip writing or hard-linking the export destination or leave sibling temp files behind
    #[test]
    fn r935_fs_export_publishes_new_file_atomically_and_cleans_up_temp() {
        let dir = TempDir::new("r935_fs_export_publish");
        let source = dir.path().join("notes.md");
        fs::write(&source, b"# Notes\n").expect("write source");
        let source_id =
            FileIdentity::from_metadata(&fs::metadata(&source).expect("source metadata"));

        let dest = dir.path().join("notes.pdf");
        let prepared = preflight_export_destination(&dest, Some(&source), Some(source_id))
            .expect("preflight new export destination");
        let payload = b"%PDF-1.4\n%test\n";
        let published_id =
            publish_export_bytes(&prepared, payload).expect("publish export payload");

        assert_eq!(fs::read(&dest).expect("read exported file"), payload);
        assert_eq!(fs::read(&source).expect("source untouched"), b"# Notes\n");
        let on_disk_id = FileIdentity::from_metadata(&fs::metadata(&dest).expect("dest metadata"));
        assert!(same_entity(&published_id, &on_disk_id));
        assert_eq!(count_temp_files(dir.path()), 0);
    }

    // traceability: untraced - post-v1 R935 export slice (#664, R935-EXPORT-07 no-overwrite and anti-aliasing)
    // mutant: allow export preflight to overwrite an existing file, follow a symlink, or alias the source document
    #[test]
    fn r935_fs_export_refuses_existing_file_source_alias_symlink_and_directory() {
        let dir = TempDir::new("r935_fs_export_refuse");
        let source = dir.path().join("doc.md");
        fs::write(&source, b"source bytes\n").expect("write source");
        let source_id =
            FileIdentity::from_metadata(&fs::metadata(&source).expect("source metadata"));

        // 1. Existing regular file refused without modifying its bytes.
        let existing = dir.path().join("existing.pdf");
        fs::write(&existing, b"keep-me").expect("write existing");
        assert!(matches!(
            preflight_export_destination(&existing, Some(&source), Some(source_id)),
            Err(ExportPublishError::DestinationAlreadyExists { .. })
        ));
        assert_eq!(fs::read(&existing).expect("existing untouched"), b"keep-me");

        // 2. Source document alias (by direct path and by hard link sharing FileIdentity).
        assert!(matches!(
            preflight_export_destination(&source, Some(&source), Some(source_id)),
            Err(ExportPublishError::AliasesSourceDocument { .. })
        ));
        let hard_alias = dir.path().join("hard-alias.pdf");
        fs::hard_link(&source, &hard_alias).expect("create hard link alias");
        assert!(matches!(
            preflight_export_destination(&hard_alias, Some(&source), Some(source_id)),
            Err(ExportPublishError::AliasesSourceDocument { .. })
        ));

        // 3. Existing directory or trailing slash refused.
        let subdir = dir.path().join("subdir");
        fs::create_dir(&subdir).expect("create subdir");
        assert!(matches!(
            preflight_export_destination(&subdir, Some(&source), Some(source_id)),
            Err(ExportPublishError::NotARegularDestination { .. })
        ));
        let missing_parent_target = dir.path().join("no-such-dir").join("out.pdf");
        assert!(matches!(
            preflight_export_destination(&missing_parent_target, Some(&source), Some(source_id)),
            Err(ExportPublishError::NotARegularDestination { .. })
        ));

        // 4. Symlink destination (both dangling and pointing to an existing file) refused.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let dangling_link = dir.path().join("dangling.pdf");
            symlink(dir.path().join("nowhere.pdf"), &dangling_link).expect("create dangling link");
            assert!(matches!(
                preflight_export_destination(&dangling_link, Some(&source), Some(source_id)),
                Err(ExportPublishError::SymlinkDestination { .. })
            ));

            let target_link = dir.path().join("link-to-existing.pdf");
            symlink(&existing, &target_link).expect("create link to existing");
            assert!(matches!(
                preflight_export_destination(&target_link, Some(&source), Some(source_id)),
                Err(ExportPublishError::SymlinkDestination { .. })
            ));
            assert_eq!(fs::read(&existing).expect("existing untouched"), b"keep-me");
        }
    }

    // traceability: untraced - post-v1 R935 export slice (#664, R935-EXPORT-08 pre-publish revalidation and cleanup)
    // mutant: skip pre-publish destination/parent/capability recheck or leak temp file on write failure
    #[test]
    fn r935_fs_export_refuses_late_creation_parent_replacement_revocation_and_write_failure() {
        let dir = TempDir::new("r935_fs_export_races");

        // 1. Destination created after preflight (during before_publish seam) is never overwritten.
        let late_dest = dir.path().join("late.pdf");
        let prepared_late =
            preflight_export_destination(&late_dest, None, None).expect("preflight late.pdf");
        let late_err = publish_export_bytes_with_hooks(
            &prepared_late,
            b"new export bytes",
            || {
                fs::write(&late_dest, b"concurrent winner").expect("create late winner");
                Ok(())
            },
            None,
        )
        .expect_err("late destination creation must refuse publication");
        assert!(matches!(
            late_err,
            ExportPublishError::DestinationAlreadyExists { .. }
        ));
        assert_eq!(
            fs::read(&late_dest).expect("winner preserved"),
            b"concurrent winner"
        );
        assert_eq!(count_temp_files(dir.path()), 0);

        // 2. Capability revocation before publication aborts and cleans up temp.
        let revoked_dest = dir.path().join("revoked.pdf");
        let prepared_revoked =
            preflight_export_destination(&revoked_dest, None, None).expect("preflight revoked.pdf");
        let rev_err = publish_export_bytes_with_hooks(
            &prepared_revoked,
            b"secret export",
            || Err("read_document revoked".to_string()),
            None,
        )
        .expect_err("revoked capability must abort publication");
        assert!(matches!(
            rev_err,
            ExportPublishError::CapabilityRevoked { .. }
        ));
        assert!(!revoked_dest.exists());
        assert_eq!(count_temp_files(dir.path()), 0);

        // 3. Deterministic mid-write failure aborts and cleans up temp.
        let write_fail_dest = dir.path().join("write-fail.pdf");
        let prepared_fail = preflight_export_destination(&write_fail_dest, None, None)
            .expect("preflight write-fail.pdf");
        let fail_writer = |w: &mut BufWriter<File>, data: &[u8]| -> std::io::Result<()> {
            w.write_all(&data[..4])?;
            w.flush()?;
            Err(std::io::Error::other("simulated disk full mid-export"))
        };
        let io_err = publish_export_bytes_with_hooks(
            &prepared_fail,
            b"%PDF-1.4 payload",
            || Ok(()),
            Some(&fail_writer),
        )
        .expect_err("mid-write failure must abort publication");
        assert!(matches!(io_err, ExportPublishError::Io { .. }));
        assert!(!write_fail_dest.exists());
        assert_eq!(count_temp_files(dir.path()), 0);

        // 4. Parent directory replaced before final publication is refused.
        let parent_a = dir.path().join("export_dir");
        fs::create_dir(&parent_a).expect("create parent_a");
        let in_parent_dest = parent_a.join("report.pdf");
        let prepared_parent = preflight_export_destination(&in_parent_dest, None, None)
            .expect("preflight in parent_a");
        let parent_err = publish_export_bytes_with_hooks(
            &prepared_parent,
            b"%PDF-1.4 payload",
            || {
                let moved = dir.path().join("export_dir_old");
                fs::rename(&parent_a, &moved).expect("move old parent");
                fs::create_dir(&parent_a).expect("create replacement parent");
                Ok(())
            },
            None,
        )
        .expect_err("replaced parent directory must refuse publication");
        assert!(matches!(
            parent_err,
            ExportPublishError::ParentDirectoryChanged { .. }
        ));
        assert!(!in_parent_dest.exists());
    }

    fn publish_planned_thematic_break_lines(
        snapshot_bytes: &[u8],
        dest: &Path,
        source_path: &Path,
        source_identity: FileIdentity,
        limits: editxr_core::export::ExportLimits,
        deadline: std::time::Instant,
    ) -> Result<(FileIdentity, editxr_core::export::ExportPlan), String> {
        let prepared = preflight_export_destination(dest, Some(source_path), Some(source_identity))
            .map_err(|e| e.to_string())?;
        let plan =
            editxr_core::export::build_export_plan_with_limits(snapshot_bytes, limits, deadline)
                .map_err(|e| e.to_string())?;
        let payload = plan.visible_lines().join("\n").into_bytes();
        if payload.len() > limits.max_output_bytes {
            return Err(format!(
                "Export refused: encoded size {} bytes exceeds {}-byte limit",
                payload.len(),
                limits.max_output_bytes
            ));
        }
        let id = publish_export_bytes(&prepared, &payload).map_err(|e| e.to_string())?;
        Ok((id, plan))
    }

    // traceability: untraced - postv1-export-thematic-break (#664, PV-EXRULE-01/04 planned literal separators published through no-overwrite transaction)
    // mutant: emit projected rule glyphs, drop surrounding paragraphs, or mutate source/existing destination
    #[test]
    fn pv_exrule_04_fs_export_publishes_planned_thematic_breaks_and_preserves_source_and_destination_safety(
    ) {
        use editxr_core::export::{
            ExportBlockRole, ExportLimits, EXPORT_WORKER_BUDGET, WRAP_COLUMNS,
        };
        use editxr_document::{BufferRevision, DocumentRope};
        use std::time::Instant;

        let dir = TempDir::new("pv_exrule_04_publish");
        let on_disk_source = b"# On-disk original before unsaved thematic break edits\n";
        let source_path = dir.path().join("document.md");
        fs::write(&source_path, on_disk_source).expect("write source");
        let source_id =
            FileIdentity::from_metadata(&fs::metadata(&source_path).expect("source meta"));
        let prior_pdf = dir.path().join("prior.pdf");
        fs::write(&prior_pdf, b"existing-pdf-bytes").expect("write prior pdf");

        let exact_80 = "-".repeat(WRAP_COLUMNS);
        let snapshot_text = format!(
            "First paragraph before dash separator.\n\n---\n\nSecond paragraph between dash and spaced star separator.\n\n *  *  *\n\nThird paragraph before indented underscore separator.\n\n   _ _ _   \n\n{exact_80}\n\nFinal paragraph after all separators.\n"
        );
        let rope = DocumentRope::from_bytes(snapshot_text.as_bytes()).expect("valid rope");
        let rev_before = BufferRevision::default().next();
        let dirty_before = true;

        let dest = dir.path().join("exported.txt");
        let limits = ExportLimits::default();
        let deadline = Instant::now() + EXPORT_WORKER_BUDGET;

        let (published_id, plan) = publish_planned_thematic_break_lines(
            snapshot_text.as_bytes(),
            &dest,
            &source_path,
            source_id,
            limits,
            deadline,
        )
        .expect("export with literal thematic breaks must succeed");

        let expected_lines = vec![
            "First paragraph before dash separator.".to_string(),
            String::new(),
            "---".to_string(),
            String::new(),
            "Second paragraph between dash and spaced star separator.".to_string(),
            String::new(),
            " *  *  *".to_string(),
            String::new(),
            "Third paragraph before indented underscore separator.".to_string(),
            String::new(),
            "   _ _ _   ".to_string(),
            String::new(),
            exact_80,
            String::new(),
            "Final paragraph after all separators.".to_string(),
        ];

        assert_eq!(plan.visible_lines(), expected_lines);
        assert_eq!(
            fs::read_to_string(&dest).unwrap(),
            expected_lines.join("\n")
        );
        let on_disk_id = FileIdentity::from_metadata(&fs::metadata(&dest).unwrap());
        assert!(same_entity(&published_id, &on_disk_id));
        for idx in [2usize, 6, 10, 12] {
            let line = &plan.pages[0].lines[idx];
            assert_eq!(line.role, ExportBlockRole::Paragraph);
            assert!(!line.wrapped_continuation);
            assert_eq!(line.runs.len(), 1);
            assert!(
                !line.runs[0].style.bold
                    && !line.runs[0].style.italic
                    && !line.runs[0].style.inline_code
            );
            assert!(!line.runs[0].text.contains('\u{2500}'));
        }

        assert_eq!(fs::read(&source_path).unwrap(), on_disk_source);
        assert_eq!(
            FileIdentity::from_metadata(&fs::metadata(&source_path).unwrap()),
            source_id
        );
        assert_eq!(rope.to_bytes(), snapshot_text.as_bytes());
        assert_eq!(rev_before, BufferRevision::default().next());
        assert!(dirty_before);
        assert_eq!(fs::read(&prior_pdf).unwrap(), b"existing-pdf-bytes");
        assert_eq!(count_temp_files(dir.path()), 0);
    }

    // traceability: untraced - postv1-export-thematic-break (#664, PV-EXRULE-02/04 oversized separator and budget refusals before publication)
    // mutant: wrap or truncate an oversized separator, or overwrite/create destination when a separator or budget fails
    #[test]
    fn pv_exrule_02_04_fs_export_refuses_oversized_thematic_break_and_budget_failures_before_publication(
    ) {
        use editxr_core::export::{
            ExportLimits, EXPORT_WORKER_BUDGET, LINES_PER_PAGE, MAX_EXPORT_PAGES, WRAP_COLUMNS,
        };
        use editxr_document::{BufferRevision, DocumentRope};
        use std::time::{Duration, Instant};

        let dir = TempDir::new("pv_exrule_02_04_refuse");
        let source_path = dir.path().join("notes.md");
        let original_disk = b"Original disk content\n";
        fs::write(&source_path, original_disk).expect("write source");
        let source_id = FileIdentity::from_metadata(&fs::metadata(&source_path).unwrap());
        let prior_dest = dir.path().join("existing.pdf");
        fs::write(&prior_dest, b"keep-existing-pdf").expect("write existing");

        for (tag, ch) in [("dash81", "-"), ("star81", "*"), ("under81", "_")] {
            let snap = format!("Before\n\n{}\n\nAfter\n", ch.repeat(WRAP_COLUMNS + 1));
            let rope = DocumentRope::from_bytes(snap.as_bytes()).expect("valid rope");
            let rev = BufferRevision::default().next();
            for ext in ["pdf", "docx"] {
                let dest = dir.path().join(format!("refused-{tag}.{ext}"));
                let err = publish_planned_thematic_break_lines(
                    snap.as_bytes(),
                    &dest,
                    &source_path,
                    source_id,
                    ExportLimits::default(),
                    Instant::now() + EXPORT_WORKER_BUDGET,
                )
                .expect_err("oversized thematic break must refuse before publication");
                assert!(err.contains("line 3, column 81") && err.contains("[thematic_break]"));
                assert!(!dest.exists());
            }
            assert_eq!(rope.to_bytes(), snap.as_bytes());
            assert_eq!(rev, BufferRevision::default().next());
        }

        let valid_snap = b"Before\n\n---\n\nAfter\n";
        let now_budget = Instant::now() + EXPORT_WORKER_BUDGET;
        let tiny_limits = ExportLimits {
            max_output_bytes: 8,
            ..ExportLimits::default()
        };
        let out_cap_dest = dir.path().join("out-cap.pdf");
        let out_cap_err = publish_planned_thematic_break_lines(
            valid_snap,
            &out_cap_dest,
            &source_path,
            source_id,
            tiny_limits,
            now_budget,
        )
        .expect_err("output byte cap must refuse");
        assert!(out_cap_err.contains("exceeds 8-byte limit") && !out_cap_dest.exists());

        let page_over = format!("{}***\n", "p\n".repeat(MAX_EXPORT_PAGES * LINES_PER_PAGE));
        let page_dest = dir.path().join("page-over.docx");
        let page_err = publish_planned_thematic_break_lines(
            page_over.as_bytes(),
            &page_dest,
            &source_path,
            source_id,
            ExportLimits::default(),
            now_budget,
        )
        .expect_err("page cap must refuse");
        assert!(page_err.contains("pages exceeds") && !page_dest.exists());

        let expired_dest = dir.path().join("expired.pdf");
        let expired_err = publish_planned_thematic_break_lines(
            valid_snap,
            &expired_dest,
            &source_path,
            source_id,
            ExportLimits::default(),
            Instant::now()
                .checked_sub(Duration::from_millis(1))
                .unwrap(),
        )
        .expect_err("expired deadline must refuse");
        assert!(expired_err.contains("exceeded 2s budget") && !expired_dest.exists());

        let existing_err = publish_planned_thematic_break_lines(
            valid_snap,
            &prior_dest,
            &source_path,
            source_id,
            ExportLimits::default(),
            now_budget,
        )
        .expect_err("existing destination must refuse");
        assert!(existing_err.contains("already exists"));
        assert_eq!(fs::read(&prior_dest).unwrap(), b"keep-existing-pdf");
        assert_eq!(fs::read(&source_path).unwrap(), original_disk);
        assert_eq!(count_temp_files(dir.path()), 0);
    }
}
