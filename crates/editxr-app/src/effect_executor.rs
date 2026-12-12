//! Applies `Effect` values emitted by the reducer (editxr #108, part (ii)).
//!
//! Before this module, `grep 'Effect::'` across `crates/editxr-app/` returned
//! nothing: the reducer already emitted [`Effect`] values describing IO, and
//! nothing in the binary performed them. That gap is half of issue #108.
//! [`WriteExpectation`]'s own doc comment in `crates/editxr-core/src/effect.rs`
//! says core "states its own vocabulary here, and mapping this to
//! `editxr_fs::Expected` is the job of a future executor, not the reducer."
//! **This module is that executor.**
//!
//! # What this PR executes, and what it refuses
//!
//! This PR executes exactly two effect kinds — [`Effect::ReadFile`] and
//! [`Effect::WriteFile`] — and explicitly refuses every other [`Effect`]
//! variant with [`AppError::Unsupported`]. [`AppError::Unsupported`] is a
//! *value the caller can see and log*, not an absence: a silent no-op is
//! exactly how effects disappear into the void issue #108 is about. The
//! `match` in [`apply`] is deliberately exhaustive with no wildcard arm, so a
//! future [`Effect`] variant added to core fails this crate's build instead
//! of silently falling through to `Unsupported` (or worse, being dropped).

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::clipboard::{
    ClipboardBackend, ClipboardConfig, ClipboardError, ClipboardManager, CopyOutcome,
};
use editxr_core::effect::{Effect, WriteExpectation};
use editxr_core::runtime_budget::{BudgetPool, ByteBudget, Charged, Reservation};
use editxr_core::state::DiskIdentity;
use editxr_document::DocumentRope;
use editxr_fs::{load, save, save_new_noclobber, Expected, FileIdentity, FsError, NotAFileKind};

use crate::diagram_scheduler;
use crate::error::AppError;
use editxr_diagram::preview::DiagramError;

/// Applies effects emitted by the reducer.
///
/// A unit struct rather than a namespace for free functions: [`apply`] is the
/// whole of today's API, but a future PR that needs executor-local state (a
/// worker handle, a socket) has somewhere to put it without breaking callers.
#[derive(Debug, Clone, Copy)]
pub struct EffectExecutor;

/// What applying an [`Effect`] produced.
#[derive(Debug)]
pub enum EffectOutcome {
    /// An [`Effect::ReadFile`] succeeded.
    Read {
        /// The path that was read, exactly as the effect named it.
        path: PathBuf,
        /// The file's bytes, byte-identical to what is on disk
        /// ([`DocumentRope::to_bytes`]'s INV-007 guarantee).
        bytes: Vec<u8>,
    },
    /// An [`Effect::ReadFile`] succeeded with effect/completion bytes charged (F-053).
    ReadWithCredit {
        /// The path that was read, exactly as the effect named it.
        path: PathBuf,
        /// Retained payload; credit releases when the last handle drops.
        payload: Charged<Vec<u8>>,
    },
    /// An [`Effect::WriteFile`] succeeded.
    Wrote {
        /// The path that was written, exactly as the effect named it.
        path: PathBuf,
        /// The identity of the file **as this save produced it**: the value
        /// `editxr_fs::save` returned from the write it just performed, not a
        /// second, later `stat` of the path. This is exactly what
        /// `WriteOutcome::VerifiedWritten` means
        /// (`crates/editxr-core/src/reducer.rs`) - a re-stat here would be a
        /// second, independent observation of a file that may have changed
        /// again since the write, and could not honestly stand in for it.
        disk_identity: DiskIdentity,
    },
    /// An [`Effect::WriteCopy`] succeeded. Carries no identity: a copy is not
    /// the document, so nothing here may rebind the document to it.
    WroteCopy {
        /// The path the copy was written to, exactly as the effect named it.
        path: PathBuf,
    },
    /// An [`Effect::CopyClipboard`] succeeded.
    Copied {
        /// The terminal escape sequence to write to the terminal, if the chain
        /// ended on a backend that works through one (OSC 52, tmux). Never
        /// document content (spec 21.2).
        terminal_sequence: Option<String>,
    },
    /// An [`Effect::RenderDiagram`] produced terminal preview text.
    DiagramRendered {
        /// ASCII/box-drawing preview suitable for projection.
        text: String,
    },
    /// An [`Effect::RenderDiagram`] was handled but rendering failed safely (F-012-UNW-01).
    DiagramFailed {
        /// Bounded, user-visible failure reason (timeout, rejection, unsupported language).
        reason: String,
    },
}

/// Applies one [`Effect`] and reports what happened.
///
/// # Errors
///
/// - [`AppError::Read`] — an [`Effect::ReadFile`] could not be read.
/// - [`AppError::Save`] — an [`Effect::WriteFile`] could not be written; the
///   destination is untouched, matching the guarantee `editxr_fs::save`
///   already makes.
/// - [`AppError::Unsupported`] — this executor does not implement the given
///   `Effect` variant. Carries the variant's name so the caller can log it
///   instead of the effect silently vanishing.
pub fn apply(effect: &Effect) -> Result<EffectOutcome, AppError> {
    match effect {
        Effect::ReadFile(path) => apply_read(path),
        Effect::WriteFile {
            path_key,
            expected,
            snapshot,
            ..
        } => write_snapshot(&path_key.canonical_path, *expected, snapshot),
        Effect::RepairSelection { .. } => Err(AppError::Unsupported("RepairSelection")),
        Effect::ReadDiskIdentity { .. } => Err(AppError::Unsupported("ReadDiskIdentity")),
        // Only the interactive executor has session trust and confirmation.
        Effect::OpenUrl(_) => Err(AppError::Unsupported(
            "OpenUrl: interactive consent required",
        )),
        Effect::QueryGit(_) => Err(AppError::Unsupported("QueryGit")),
        Effect::SendRpc { .. } => Err(AppError::Unsupported("SendRpc")),
        Effect::CopyClipboard(text) => apply_copy(text),
        Effect::RenderDiagram { language, source } => Ok(apply_render_diagram(language, source)),
        Effect::RemoveSocket(_) => Err(AppError::Unsupported("RemoveSocket")),
        Effect::WriteCopy {
            copy_path,
            snapshot,
        } => write_copy(copy_path, snapshot),
        Effect::PersistRecovery => Err(AppError::Unsupported("PersistRecovery")),
        Effect::DeleteRecoveryRecord(_) => Err(AppError::Unsupported("DeleteRecoveryRecord")),
    }
}

/// Applies one [`Effect`] against a shared runtime byte budget (F-053 cross-module).
///
/// Today only [`Effect::ReadFile`] reserves effect/completion credit; other variants
/// delegate to [`apply`].
///
/// # Errors
///
/// Same as [`apply`], plus [`AppError::Unsupported`] when effect/completion admission
/// is refused for [`Effect::ReadFile`].
pub fn apply_with_runtime_budget(
    effect: &Effect,
    budget: &ByteBudget,
) -> Result<EffectOutcome, AppError> {
    match effect {
        Effect::ReadFile(path) => apply_read_with_budget(path, budget),
        _ => apply(effect),
    }
}

/// Reserves effect/completion credit before a retained payload is allocated (F-053-UBI-02).
///
/// Callers must keep the returned [`Reservation`] alive for as long as the payload
/// is retained; dropping it releases the charge exactly once.
///
/// # Errors
///
/// Returns [`AppError::Unsupported`] when admission is refused or contended.
pub fn admit_effect_completion_payload(
    budget: &ByteBudget,
    byte_len: usize,
) -> Result<Reservation, AppError> {
    budget
        .try_reserve_payload(BudgetPool::EffectCompletion, byte_len)
        .map_err(|_| AppError::Unsupported("EffectCompletion: runtime byte credits refused"))
}

/// Copies `text` through the clipboard fallback chain (F-007-EVT-01) and keeps
/// the chain's internal buffer in `manager`, which is what a paste reads back
/// (F-007-STA-01).
///
/// OSC 52 is offered, and tmux's wrapper when `TMUX` is set; the platform
/// clipboard is not, because no adapter for it exists, so the chain ends on
/// the internal buffer when the terminal route is off.
///
/// # Errors
///
/// [`ClipboardError`] when the text is over the transfer limit or no backend
/// took it. The manager's buffer is then unchanged, so a refused copy cannot
/// replace what a later paste would have inserted.
pub fn copy_to_clipboard(
    manager: &mut ClipboardManager,
    text: &str,
) -> Result<CopyOutcome, ClipboardError> {
    let in_tmux = std::env::var_os("TMUX").is_some();
    let config = ClipboardConfig {
        in_tmux,
        ..ClipboardConfig::default()
    };
    let mut available = vec![ClipboardBackend::Osc52, ClipboardBackend::Internal];
    if in_tmux {
        available.insert(0, ClipboardBackend::Tmux);
    }
    manager.copy(text, &config, &available)
}

/// Runs an [`Effect::CopyClipboard`] against a fresh manager. The interactive
/// editor keeps its own manager and calls [`copy_to_clipboard`] directly, so
/// that Ctrl+V can read the buffer back.
fn apply_render_diagram(language: &str, source: &str) -> EffectOutcome {
    match diagram_scheduler::render_diagram_bounded(language, source) {
        Ok(text) => EffectOutcome::DiagramRendered { text },
        Err(err) => EffectOutcome::DiagramFailed {
            reason: diagram_failure_reason(&err),
        },
    }
}

fn diagram_failure_reason(err: &DiagramError) -> String {
    match err {
        DiagramError::Timeout(d) => format!("diagram render timed out after {d:?}"),
        DiagramError::Unavailable => {
            "diagram renderer unavailable or language unsupported".to_string()
        }
        DiagramError::Oversized { reason } => {
            format!(
                "diagram source rejected: {}",
                editxr_diagram::flowchart::scrub(reason)
            )
        }
        DiagramError::Rejected(msg) => {
            format!(
                "diagram source rejected: {}",
                editxr_diagram::flowchart::scrub(msg)
            )
        }
    }
}

fn apply_copy(text: &str) -> Result<EffectOutcome, AppError> {
    let mut manager = ClipboardManager::new();
    copy_to_clipboard(&mut manager, text)
        .map(|outcome| EffectOutcome::Copied {
            terminal_sequence: outcome.terminal_sequence,
        })
        .map_err(|_| AppError::Unsupported("CopyClipboard: no clipboard backend took the text"))
}

/// Reads `path` off disk and reports its bytes.
///
/// Goes through `editxr_fs::load` rather than a bare `std::fs::read` so a
/// failure is a real [`editxr_fs::FsError`] the caller can match on (`FsError`
/// is `#[non_exhaustive]` and its constructors are private to `editxr-fs`;
/// this crate can only obtain one by calling into that crate). The decode
/// through [`DocumentRope`] is discarded in favor of
/// [`DocumentRope::to_bytes`], which is documented as byte-identical to the
/// source when unedited (INV-007) — exactly the raw bytes a `ReadFile` effect
/// promises.
fn apply_read(path: &Path) -> Result<EffectOutcome, AppError> {
    let loaded = load(path).map_err(AppError::Read)?;
    let bytes = loaded.into_rope().to_bytes();
    Ok(EffectOutcome::Read {
        path: path.to_path_buf(),
        bytes,
    })
}

/// On-disk payload length before read/allocate (F-053-UBI-02 reserve-first).
fn payload_len_before_read(path: &Path) -> Result<usize, AppError> {
    let metadata = fs::metadata(path).map_err(|source| {
        AppError::Read(match source.kind() {
            io::ErrorKind::NotFound => FsError::NotFound {
                path: path.to_path_buf(),
            },
            io::ErrorKind::PermissionDenied => FsError::PermissionDenied {
                path: path.to_path_buf(),
            },
            _ => FsError::Io {
                path: path.to_path_buf(),
                doing: "opening",
                source,
            },
        })
    })?;
    if !metadata.is_file() {
        return Err(AppError::Read(FsError::NotAFile {
            path: path.to_path_buf(),
            kind: if metadata.is_dir() {
                NotAFileKind::Directory
            } else {
                NotAFileKind::Other
            },
        }));
    }
    usize::try_from(metadata.len()).map_err(|_| {
        AppError::Read(FsError::Io {
            path: path.to_path_buf(),
            doing: "measuring",
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "file length exceeds addressable payload size",
            ),
        })
    })
}

fn fs_io_error(path: &Path, doing: &'static str, source: io::Error) -> FsError {
    match source.kind() {
        io::ErrorKind::NotFound => FsError::NotFound {
            path: path.to_path_buf(),
        },
        io::ErrorKind::PermissionDenied => FsError::PermissionDenied {
            path: path.to_path_buf(),
        },
        _ => FsError::Io {
            path: path.to_path_buf(),
            doing,
            source,
        },
    }
}

const READ_GROWTH_REFUSAL: &str =
    "ReadFile: payload grew during read; runtime byte credits refused";

/// Reads at most `max_len` bytes from `path`, refusing if more bytes are present.
///
/// Used after stat-based reservation so a concurrent writer cannot force an
/// unbounded `load` allocation (F-053-UBI-02, PR #458).
///
/// # Errors
///
/// - [`AppError::Read`] — open/read failures from the filesystem.
/// - [`AppError::Unsupported`] — more than `max_len` bytes were readable.
pub fn read_file_bytes_up_to_reserved(path: &Path, max_len: usize) -> Result<Vec<u8>, AppError> {
    let file = fs::File::open(path)
        .map_err(|source| AppError::Read(fs_io_error(path, "opening", source)))?;
    let mut reader = file.take(max_len.saturating_add(1) as u64);
    let mut bytes = Vec::new();
    reader
        .read_to_end(&mut bytes)
        .map_err(|source| AppError::Read(fs_io_error(path, "reading", source)))?;
    if bytes.len() > max_len {
        return Err(AppError::Unsupported(READ_GROWTH_REFUSAL));
    }
    Ok(bytes)
}

fn apply_read_with_budget(path: &Path, budget: &ByteBudget) -> Result<EffectOutcome, AppError> {
    let reserved_len = payload_len_before_read(path)?;
    let reservation = admit_effect_completion_payload(budget, reserved_len)?;
    let bytes = read_file_bytes_up_to_reserved(path, reserved_len)?;
    DocumentRope::from_bytes(&bytes).map_err(|rejection| {
        AppError::Read(FsError::Rejected {
            path: path.to_path_buf(),
            rejection,
        })
    })?;
    let payload = reservation.attach(bytes);
    Ok(EffectOutcome::ReadWithCredit {
        path: path.to_path_buf(),
        payload,
    })
}

/// Writes `snapshot` to `path`, honoring `expected`.
///
/// # `WriteExpectation::Existing` now goes through, per ADR-003
///
/// `WriteExpectation::New` maps directly onto `editxr_fs::save::Expected::New`.
/// `WriteExpectation::Existing(DiskIdentity)` maps onto
/// `editxr_fs::save::Expected::Existing(FileIdentity)` through
/// [`editxr_fs::FileIdentity::from_disk_identity`], the "reviewed accessor or
/// equivalent explicit conversion" ADR-003 prescribes: it lives in
/// `editxr-fs` (`docs/architecture/dependency-direction.toml` allows
/// `editxr-fs -> editxr-core`), and that conversion's own doc comment records
/// exactly what it drops — `content_sha256` — and on whose authority ADR-003
/// says that drop is not a new weakening. This crate does no dropping or
/// reinterpreting of its own; it only calls the conversion and passes the
/// result on to `editxr_fs::save`, which is what actually enforces the
/// conflict gate (F-002-EVT-02).
///
/// # The returned identity travels the other direction too
///
/// `editxr_fs::save` returns the [`FileIdentity`] of the file it just wrote.
/// That value is converted back to a [`DiskIdentity`] with
/// [`FileIdentity::to_disk_identity`] and carried out on
/// [`EffectOutcome::Wrote`], because the reducer marks a document saved only
/// on `WriteOutcome::VerifiedWritten(DiskIdentity)`
/// (`crates/editxr-core/src/reducer.rs`) and nothing else in this crate can
/// build one.
/// Writes one immutable snapshot through `editxr_fs::save`. The interactive
/// editor calls this only from the save worker thread (`save_worker`, ADR-013),
/// never from the event loop (editxr #254).
pub(crate) fn write_snapshot(
    path: &Path,
    expected: WriteExpectation,
    snapshot: &DocumentRope,
) -> Result<EffectOutcome, AppError> {
    let fs_expected = match expected {
        WriteExpectation::New => Expected::New,
        WriteExpectation::Existing(disk_identity) => {
            Expected::Existing(FileIdentity::from_disk_identity(&disk_identity))
        }
    };
    let written = save(path, snapshot, fs_expected).map_err(AppError::Save)?;
    Ok(EffectOutcome::Wrote {
        path: path.to_path_buf(),
        disk_identity: written.to_disk_identity(),
    })
}

/// Writes `snapshot` to `path` as a copy (F-014 Save as copy): a temp file in
/// the destination's directory published with an atomic no-replace
/// `hard_link` (`editxr_fs::save_new_noclobber`), so an existing or
/// concurrently created destination is never overwritten.
pub(crate) fn write_copy(path: &Path, snapshot: &DocumentRope) -> Result<EffectOutcome, AppError> {
    save_new_noclobber(path, snapshot).map_err(AppError::Save)?;
    Ok(EffectOutcome::WroteCopy {
        path: path.to_path_buf(),
    })
}
