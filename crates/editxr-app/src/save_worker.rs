//! ADR-013's fixed-lifetime file worker (editxr #254 and #296).
//!
//! The reducer already speaks the ADR-003 effect protocol for a save: it emits
//! one [`editxr_core::effect::Effect::WriteFile`] carrying an immutable rope
//! snapshot, records the flight, and takes the result back as
//! `WorkerResult::FileWritten`. Until this module, the editor executed that
//! effect inline, so `editxr_fs::save` ran on the event-loop thread and a slow
//! disk or network mount froze input and repaint for the whole write.
//!
//! Saves and optional image payload reads run on ONE fixed-lifetime thread (ADR-013 "Workers": no
//! per-effect `thread::spawn`), fed by a bounded job channel that the UI only
//! ever `try_send`s to (24 file descriptors, ADR-013 "Pending effect
//! descriptors"), and answering on a bounded completion channel (1,024,
//! "Worker completions") that the worker blocks on, so a committed result is
//! never dropped. The snapshot moves into the job by ownership: the rope clone
//! shares nodes and no serialized copy of the source is made on the UI thread
//! ("Snapshot leases"). A job that panics becomes a typed failure completion and
//! the worker keeps serving ("Backpressure, failure, and shutdown").
//!
//! Not in this slice (recorded in the PR): the terminal-reader thread and the
//! 8 ms wake channel (the editor still polls at `ACTIVE_POLL` while work is in
//! flight), the recovery and projection workers.

use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use editxr_core::command::{DiskIoFailure, DiskIoStage, WriteOutcome};
use editxr_core::effect::WriteExpectation;
use editxr_core::state::{DiskIdentity, DocumentKey, EffectId, PathKey};
use editxr_document::{BufferRevision, DocumentRope};

use crate::effect_executor::{write_copy, write_snapshot, EffectOutcome};
use crate::error::AppError;

/// ADR-013 "Pending effect descriptors": 24 file slots.
pub(crate) const FILE_EFFECT_CAPACITY: usize = 24;
/// The maximum image payload accepted by the graphics transmission path.
pub(crate) const IMAGE_TRANSMIT_CAP: u64 = 8 * 1024 * 1024;
/// ADR-013 "Worker completions": 1,024.
pub(crate) const COMPLETION_CAPACITY: usize = 1024;
/// ADR-013 "Interactive close/open and clean-exit barriers drain identified
/// file/recovery work for up to 2 seconds".
pub(crate) const CLOSE_DRAIN: Duration = Duration::from_secs(2);

/// The write a job performs. Production uses [`write_snapshot`]
/// (`editxr_fs::save`); tests inject a gated or panicking writer.
pub(crate) type WriteFn =
    dyn Fn(&Path, WriteExpectation, &DocumentRope) -> Result<EffectOutcome, AppError> + Send + Sync;
/// The Save-as-copy write a job performs; tests inject a gated one.
pub(crate) type CopyFn =
    dyn Fn(&Path, &DocumentRope) -> Result<EffectOutcome, AppError> + Send + Sync;
/// Bounded image payload reader used by the same fixed-lifetime file worker.
pub(crate) type ImageReadFn =
    dyn Fn(&Path, (u64, std::time::SystemTime)) -> std::io::Result<Vec<u8>> + Send + Sync;

/// One identified save, built from an `Effect::WriteFile`.
#[derive(Debug)]
pub(crate) struct SaveJob {
    pub(crate) document_key: DocumentKey,
    pub(crate) path_key: PathKey,
    pub(crate) effect_id: EffectId,
    pub(crate) snapshot_revision: BufferRevision,
    pub(crate) expected: WriteExpectation,
    pub(crate) snapshot: Box<DocumentRope>,
    /// Effect/completion credit for the retained snapshot (F-053-UBI-02).
    /// Moved into the [`SaveCompletion`] so it is held until the editor has
    /// reduced the result, and released when either value is dropped.
    pub(crate) credit: Option<editxr_core::runtime_budget::Reservation>,
}

/// What the worker reports for one job; reduced back as `FileWritten`.
#[derive(Debug)]
pub(crate) struct SaveCompletion {
    pub(crate) document_key: DocumentKey,
    pub(crate) path_key: PathKey,
    pub(crate) effect_id: EffectId,
    pub(crate) snapshot_revision: BufferRevision,
    pub(crate) outcome: WriteOutcome,
    /// Measured conflict identity, separate from the bounded human diagnostic.
    pub(crate) conflict_identity: Option<Box<DiskIdentity>>,
    pub(crate) snapshot_checksum: Option<u64>,
    pub(crate) snapshot_sha256: Option<[u8; 32]>,
    /// The save's credit, held until the completion is reduced (F-053-UBI-02).
    pub(crate) credit: Option<editxr_core::runtime_budget::Reservation>,
}

/// One Save-as-copy, built from an `Effect::WriteCopy`.
#[derive(Debug)]
pub(crate) struct CopyJob {
    /// Retained snapshot credit, transferred to the completion (F-053).
    pub(crate) credit: Option<editxr_core::runtime_budget::Reservation>,
    pub(crate) copy_path: std::path::PathBuf,
    pub(crate) snapshot: Box<DocumentRope>,
}

/// What the worker reports for a copy: the destination and `Err` text.
#[derive(Debug)]
pub(crate) struct CopyCompletion {
    /// Held until the editor applies the result, or the completion is dropped.
    pub(crate) credit: Option<editxr_core::runtime_budget::Reservation>,
    pub(crate) copy_path: std::path::PathBuf,
    pub(crate) result: Result<(), String>,
}

/// One optional graphics read admitted alongside file saves.
#[derive(Debug)]
pub(crate) struct ImageReadJob {
    pub(crate) request_id: u64,
    pub(crate) document_key: DocumentKey,
    pub(crate) image_id: u32,
    pub(crate) path: std::path::PathBuf,
    pub(crate) identity: (u64, std::time::SystemTime),
}

/// The bounded image bytes or a typed read failure. At most one such payload
/// is outstanding in the editor, keeping the aggregate image lease at 8 MiB.
#[derive(Debug)]
pub(crate) struct ImageReadCompletion {
    pub(crate) request_id: u64,
    pub(crate) document_key: DocumentKey,
    pub(crate) image_id: u32,
    pub(crate) path: std::path::PathBuf,
    pub(crate) identity: (u64, std::time::SystemTime),
    pub(crate) result: Result<std::sync::Arc<[u8]>, String>,
}

#[derive(Debug)]
pub(crate) enum FileCompletion {
    Saved(SaveCompletion),
    ImageRead(ImageReadCompletion),
    Copied(CopyCompletion),
}

enum FileJob {
    Save(SaveJob),
    ImageRead(ImageReadJob),
    Copy(CopyJob),
}

/// Why a job was not accepted. The job comes back so nothing is lost.
#[derive(Debug)]
pub(crate) enum SubmitError {
    /// Every descriptor slot is taken; keep the job and retry next turn.
    Full(Box<SaveJob>),
    /// The worker is gone (it could not be started or its thread ended).
    Dead(Box<SaveJob>),
}

pub(crate) struct SaveWorker {
    jobs: Option<SyncSender<FileJob>>,
    completions: Receiver<FileCompletion>,
    handle: Option<JoinHandle<()>>,
    in_flight: usize,
}

impl SaveWorker {
    /// The production worker: `editxr_fs::save` through [`write_snapshot`].
    pub(crate) fn spawn() -> Self {
        Self::spawn_with(FILE_EFFECT_CAPACITY, Box::new(write_snapshot))
    }

    /// A worker with an injected write and job capacity (tests).
    pub(crate) fn spawn_with(capacity: usize, write: Box<WriteFn>) -> Self {
        Self::spawn_with_read(capacity, write, Box::new(read_image_bounded))
    }

    /// A worker with injected save and image readers (tests use the latter to
    /// hold a real loop turn behind an acknowledgement gate).
    pub(crate) fn spawn_with_read(
        capacity: usize,
        write: Box<WriteFn>,
        read_image: Box<ImageReadFn>,
    ) -> Self {
        Self::spawn_with_all(capacity, write, read_image, Box::new(write_copy))
    }

    /// A worker with every file operation injected (tests).
    pub(crate) fn spawn_with_all(
        capacity: usize,
        write: Box<WriteFn>,
        read_image: Box<ImageReadFn>,
        copy: Box<CopyFn>,
    ) -> Self {
        Self::spawn_observing_digest(capacity, write, read_image, copy, |_| {})
    }

    /// Observe the sizes actually handed to the digest sink. The production
    /// observer is a zero-sized no-op; tests use it to pin
    /// the worker's streaming handoff without retaining source bytes.
    fn spawn_observing_digest<F: FnMut(usize) + Send + 'static>(
        capacity: usize,
        write: Box<WriteFn>,
        read_image: Box<ImageReadFn>,
        copy: Box<CopyFn>,
        observe: F,
    ) -> Self {
        Self::spawn_observing_digest_and_send(capacity, write, read_image, copy, observe, || {})
    }

    fn spawn_observing_digest_and_send<
        F: FnMut(usize) + Send + 'static,
        N: FnMut() + Send + 'static,
    >(
        capacity: usize,
        write: Box<WriteFn>,
        read_image: Box<ImageReadFn>,
        copy: Box<CopyFn>,
        mut observe: F,
        mut on_sent: N,
    ) -> Self {
        let (job_tx, job_rx) = mpsc::sync_channel::<FileJob>(capacity);
        let (done_tx, done_rx) = mpsc::sync_channel::<FileCompletion>(COMPLETION_CAPACITY);
        let spawned = thread::Builder::new()
            .name("editxr-file".to_owned())
            .spawn(move || {
                for job in job_rx {
                    let completion = match job {
                        FileJob::Save(job) => {
                            let (outcome, conflict_identity) = run_job(&*write, &job);
                            let (snapshot_checksum, snapshot_sha256) =
                                if matches!(outcome, WriteOutcome::VerifiedWritten(_)) {
                                    let (checksum, sha256) =
                                        snapshot_digests(&job.snapshot, &mut observe);
                                    (Some(checksum), Some(sha256))
                                } else {
                                    (None, None)
                                };
                            FileCompletion::Saved(SaveCompletion {
                                document_key: job.document_key,
                                path_key: job.path_key.clone(),
                                effect_id: job.effect_id,
                                snapshot_revision: job.snapshot_revision,
                                outcome,
                                conflict_identity,
                                snapshot_checksum,
                                snapshot_sha256,
                                credit: job.credit,
                            })
                        }
                        FileJob::Copy(job) => {
                            let result = panic::catch_unwind(AssertUnwindSafe(|| {
                                copy(&job.copy_path, &job.snapshot)
                            }))
                            .unwrap_or_else(|_| {
                                Err(AppError::Unsupported("the copy worker panicked"))
                            })
                            .map(|_| ())
                            .map_err(|error| error.to_string());
                            FileCompletion::Copied(CopyCompletion {
                                credit: job.credit,
                                copy_path: job.copy_path,
                                result,
                            })
                        }
                        FileJob::ImageRead(job) => {
                            let result = panic::catch_unwind(AssertUnwindSafe(|| {
                                read_image(&job.path, job.identity)
                            }))
                            .unwrap_or_else(|_| {
                                Err(std::io::Error::other("image read worker panicked"))
                            })
                            .map(std::sync::Arc::<[u8]>::from)
                            .map_err(|error| error.to_string());
                            FileCompletion::ImageRead(ImageReadCompletion {
                                request_id: job.request_id,
                                document_key: job.document_key,
                                image_id: job.image_id,
                                path: job.path,
                                identity: job.identity,
                                result,
                            })
                        }
                    };
                    // Blocking send: a committed result is never dropped. It
                    // fails only when the editor side is gone, and then there
                    // is no one left to tell.
                    if done_tx.send(completion).is_err() {
                        break;
                    }
                    on_sent();
                }
            });
        match spawned {
            Ok(handle) => Self {
                jobs: Some(job_tx),
                completions: done_rx,
                handle: Some(handle),
                in_flight: 0,
            },
            // No thread: every submit reports `Dead`, which the editor turns
            // into a persistent save failure; editing stays possible.
            Err(_) => Self {
                jobs: None,
                completions: done_rx,
                handle: None,
                in_flight: 0,
            },
        }
    }

    /// A worker that notifies `sent_tx` immediately after each completion is
    /// queued onto `completions` (deterministic tests without sleeps).
    #[cfg(test)]
    pub(crate) fn spawn_notifying_sent(
        capacity: usize,
        write: Box<WriteFn>,
        sent_tx: mpsc::Sender<()>,
    ) -> Self {
        Self::spawn_observing_digest_and_send(
            capacity,
            write,
            Box::new(read_image_bounded),
            Box::new(write_copy),
            |_| {},
            move || {
                let _ = sent_tx.send(());
            },
        )
    }

    /// A worker with no thread, as when the spawn fails (tests).
    #[cfg(test)]
    pub(crate) fn dead() -> Self {
        let (_done_tx, done_rx) = mpsc::sync_channel::<FileCompletion>(1);
        Self {
            jobs: None,
            completions: done_rx,
            handle: None,
            in_flight: 0,
        }
    }

    /// Hands a job to the worker without ever blocking the caller.
    pub(crate) fn try_submit(&mut self, job: SaveJob) -> Result<(), SubmitError> {
        let Some(jobs) = self.jobs.as_ref() else {
            return Err(SubmitError::Dead(Box::new(job)));
        };
        match jobs.try_send(FileJob::Save(job)) {
            Ok(()) => {
                self.in_flight += 1;
                Ok(())
            }
            Err(TrySendError::Full(FileJob::Save(job))) => Err(SubmitError::Full(Box::new(job))),
            Err(TrySendError::Disconnected(FileJob::Save(job))) => {
                Err(SubmitError::Dead(Box::new(job)))
            }
            Err(
                TrySendError::Full(FileJob::ImageRead(_) | FileJob::Copy(_))
                | TrySendError::Disconnected(FileJob::ImageRead(_) | FileJob::Copy(_)),
            ) => unreachable!("save submission returned another job kind"),
        }
    }

    /// Admit an optional image payload read without blocking. It cannot
    /// displace accepted jobs; all accepted jobs remain FIFO.
    pub(crate) fn try_submit_image(&mut self, job: ImageReadJob) -> Result<(), ImageSubmitError> {
        let Some(jobs) = self.jobs.as_ref() else {
            return Err(ImageSubmitError::Dead(job));
        };
        match jobs.try_send(FileJob::ImageRead(job)) {
            Ok(()) => {
                self.in_flight += 1;
                Ok(())
            }
            Err(TrySendError::Full(FileJob::ImageRead(job))) => Err(ImageSubmitError::Full(job)),
            Err(TrySendError::Disconnected(FileJob::ImageRead(job))) => {
                Err(ImageSubmitError::Dead(job))
            }
            Err(
                TrySendError::Full(FileJob::Save(_) | FileJob::Copy(_))
                | TrySendError::Disconnected(FileJob::Save(_) | FileJob::Copy(_)),
            ) => unreachable!("image submission returned another job kind"),
        }
    }

    /// Admit a Save-as-copy without blocking. `Err` returns the job.
    pub(crate) fn try_submit_copy(&mut self, job: CopyJob) -> Result<(), CopyJob> {
        let Some(jobs) = self.jobs.as_ref() else {
            return Err(job);
        };
        match jobs.try_send(FileJob::Copy(job)) {
            Ok(()) => {
                self.in_flight += 1;
                Ok(())
            }
            Err(
                TrySendError::Full(FileJob::Copy(job))
                | TrySendError::Disconnected(FileJob::Copy(job)),
            ) => Err(job),
            Err(_) => unreachable!("copy submission returned another job kind"),
        }
    }

    /// One finished job, if any, without blocking.
    pub(crate) fn try_completion(&mut self) -> Option<FileCompletion> {
        match self.completions.try_recv() {
            Ok(done) => {
                self.in_flight = self.in_flight.saturating_sub(1);
                Some(done)
            }
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => None,
        }
    }

    /// One finished job, waiting at most `timeout` (the close barrier).
    pub(crate) fn wait_completion(&mut self, timeout: Duration) -> Option<FileCompletion> {
        match self.completions.recv_timeout(timeout) {
            Ok(done) => {
                self.in_flight = self.in_flight.saturating_sub(1);
                Some(done)
            }
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => None,
        }
    }

    /// Jobs accepted and not yet reported back.
    pub(crate) fn in_flight(&self) -> usize {
        self.in_flight
    }
}

#[derive(Debug)]
pub(crate) enum ImageSubmitError {
    Full(ImageReadJob),
    Dead(ImageReadJob),
}

fn read_image_bounded(
    path: &Path,
    identity: (u64, std::time::SystemTime),
) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    const CAP: u64 = IMAGE_TRANSMIT_CAP;
    let mut file = std::fs::File::open(path)?;
    let before = file.metadata()?;
    if !before.is_file() || (before.len(), before.modified()?) != identity {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "image identity changed before read",
        ));
    }
    let mut bytes = Vec::new();
    file.by_ref().take(CAP + 1).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > CAP {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "image exceeds transmission cap",
        ));
    }
    let after = file.metadata()?;
    if (after.len(), after.modified()?) != identity {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "image identity changed during read",
        ));
    }
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || !matches!(
            editxr_core::image_ref::pixel_size_from_bytes(&bytes),
            editxr_core::image_ref::PixelSize::Known(_, _)
        )
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "image has no readable PNG header",
        ));
    }
    Ok(bytes)
}

impl Drop for SaveWorker {
    /// Closes the job channel and joins the worker once it has finished; a
    /// worker still inside a write after [`CLOSE_DRAIN`] is left to the
    /// process exit rather than blocking shutdown forever (ADR-013: a thread in
    /// an uninterruptible syscall cannot be waited out).
    fn drop(&mut self) {
        self.jobs = None;
        let Some(handle) = self.handle.take() else {
            return;
        };
        let deadline = Instant::now() + CLOSE_DRAIN;
        while !handle.is_finished() && Instant::now() < deadline {
            // Keep draining so a worker blocked on the completion send can
            // finish; the completions themselves are no longer anyone's.
            let _ = self.completions.recv_timeout(Duration::from_millis(10));
        }
        if handle.is_finished() {
            let _ = handle.join();
        }
    }
}

/// Fixed-size digest sink. The rope lends its existing chunks, including its
/// BOM, so hashing creates no whole-document buffer or retained payload.
struct SnapshotDigestWriter<F> {
    sha256: editxr_fs::sha256::Sha256State,
    checksum: u64,
    observe: F,
}

impl<F: FnMut(usize)> std::io::Write for SnapshotDigestWriter<F> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        (self.observe)(bytes.len());
        self.sha256.update(bytes);
        for byte in bytes {
            self.checksum ^= u64::from(*byte);
            self.checksum = self.checksum.wrapping_mul(0x0000_0100_0000_01b3);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn snapshot_digests<F: FnMut(usize)>(snapshot: &DocumentRope, observe: F) -> (u64, [u8; 32]) {
    let mut digest = SnapshotDigestWriter {
        sha256: editxr_fs::sha256::Sha256State::default(),
        checksum: 0xcbf2_9ce4_8422_2325,
        observe,
    };
    // DocumentRope::write_to and ropey::Rope::write_to only forward writer
    // errors; this sink's write/flush both return Ok and perform no IO.
    snapshot
        .write_to(&mut digest)
        .expect("digest writer is infallible");
    (digest.checksum, digest.sha256.finish())
}

/// Runs one job and maps its result exactly as the inline executor did. A
/// panic becomes a typed failure, so the reducer is answered and the worker
/// keeps serving.
fn run_job(write: &WriteFn, job: &SaveJob) -> (WriteOutcome, Option<Box<DiskIdentity>>) {
    let result = panic::catch_unwind(AssertUnwindSafe(|| {
        write(&job.path_key.canonical_path, job.expected, &job.snapshot)
    }));
    // Extract structured data before DiskIoFailure bounds the diagnostic. A long
    // path can truncate both the conflict marker and the displayed SHA-256.
    let conflict_identity = match &result {
        Ok(Err(AppError::Save(editxr_fs::FsError::Conflict {
            found: Some(found), ..
        }))) => Some(Box::new(found.to_disk_identity())),
        _ => None,
    };
    let outcome = match result {
        Ok(Ok(EffectOutcome::Wrote { disk_identity, .. })) => {
            WriteOutcome::VerifiedWritten(disk_identity)
        }
        // `write_snapshot` answers `Wrote` or an error; any other outcome must
        // not be read as a successful write.
        Ok(Ok(other)) => WriteOutcome::NotWritten(DiskIoFailure::new(
            DiskIoStage::SaveUnknown,
            format!("write reported an unexpected outcome: {other:?}"),
        )),
        // `editxr_fs::save`'s contract: an `Err` writes nothing.
        Ok(Err(error)) => WriteOutcome::NotWritten(DiskIoFailure::new(
            DiskIoStage::SaveUnknown,
            format!("{error}"),
        )),
        Err(panic) => {
            let message = panic
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".to_owned());
            WriteOutcome::NotWritten(DiskIoFailure::new(
                DiskIoStage::SaveUnknown,
                format!("the save worker's write panicked: {message}"),
            ))
        }
    };
    (outcome, conflict_identity)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    // traceability: F-055-UNW-03 - the worker validates the actual PNG payload before returning a lease.
    #[test]
    fn bounded_image_read_rejects_an_invalid_png_with_a_matching_identity() {
        let path = crate::test_tmp::temp_dir().join(format!(
            "editxr-invalid-image-{}-{}.png",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&path, b"not a PNG payload").unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        let identity = (metadata.len(), metadata.modified().unwrap());
        let result = read_image_bounded(&path, identity);
        std::fs::remove_file(&path).unwrap();
        assert!(result.is_err(), "invalid payloads must not become leases");
    }

    // traceability: F-055-UNW-03 - payload reads stop at cap plus one byte.
    #[test]
    fn bounded_image_read_refuses_a_payload_over_the_transmission_cap() {
        const CAP: u64 = 8 * 1024 * 1024;
        let path = crate::test_tmp::temp_dir().join(format!(
            "editxr-oversized-image-{}-{}.png",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(CAP + 1).unwrap();
        drop(file);
        let metadata = std::fs::metadata(&path).unwrap();
        let identity = (metadata.len(), metadata.modified().unwrap());
        let result = read_image_bounded(&path, identity);
        std::fs::remove_file(&path).unwrap();
        let error = result.expect_err("cap plus one must be refused");
        assert!(error.to_string().contains("exceeds transmission cap"));
    }

    // traceability: F-053-UBI-02 - the worker hashes borrowed rope chunks instead of one whole-document allocation.
    #[test]
    fn save_worker_streams_digest_input_in_bounded_chunks() {
        use std::sync::Arc;
        let input = format!("\u{feff}{}", "中é👩‍💻\r\n".repeat(10_000)).into_bytes();
        let stats = Arc::new(Mutex::new((0usize, 0usize, 0usize)));
        let observed = Arc::clone(&stats);
        let mut worker = SaveWorker::spawn_observing_digest(
            1,
            Box::new(|path, _, rope| {
                Ok(EffectOutcome::Wrote {
                    path: path.to_path_buf(),
                    disk_identity: editxr_core::state::DiskIdentity {
                        len: u64::try_from(rope.len_bytes()).unwrap(),
                        modified: None,
                        unix_ids: None,
                        content_sha256: None,
                    },
                })
            }),
            Box::new(|_, _| Err(std::io::Error::other("unused"))),
            Box::new(write_copy),
            move |len| {
                let mut stats = observed.lock().unwrap();
                stats.0 += 1;
                stats.1 += len;
                stats.2 = stats.2.max(len);
            },
        );
        let mut request = job(42);
        request.snapshot = Box::new(DocumentRope::from_bytes(&input).unwrap());
        worker.try_submit(request).unwrap();
        let FileCompletion::Saved(done) = worker.wait_completion(Duration::from_secs(30)).unwrap()
        else {
            panic!("expected save completion");
        };
        assert!(matches!(done.outcome, WriteOutcome::VerifiedWritten(_)));
        assert_eq!(
            done.snapshot_checksum,
            Some(editxr_fs::recovery::checksum(&input))
        );
        assert_eq!(
            done.snapshot_sha256,
            Some(editxr_fs::recovery::sha256(&input))
        );
        let (writes, bytes, largest) = *stats.lock().unwrap();
        assert_eq!(
            bytes,
            input.len(),
            "the digest sink sees the BOM and source exactly once"
        );
        assert!(
            writes > 2,
            "worker must feed borrowed chunks; observed {writes} write(s)"
        );
        assert!(
            largest <= 4096,
            "worker fed a whole buffer of {largest} bytes"
        );
    }

    // traceability: F-053-UBI-02 - streamed snapshot digests preserve BOM, CRLF and multibyte rope chunks.
    #[test]
    fn streamed_snapshot_digests_match_legacy_bytes_including_bom() {
        assert!(std::mem::size_of::<SnapshotDigestWriter<fn(usize)>>() <= 136);
        let large = "é中👩‍💻e\u{301}\r\n".repeat(4000);
        let fixtures = [
            Vec::new(),
            b"x".to_vec(),
            vec![b'x'; 63],
            vec![b'x'; 64],
            vec![b'x'; 65],
            b"\xef\xbb\xbf".to_vec(),
            b"\xef\xbb\xbfhello\r\n".to_vec(),
            large.into_bytes(),
        ];
        for input in fixtures {
            let rope = DocumentRope::from_bytes(&input).unwrap();
            let bytes = rope.to_bytes();
            let mut writes = 0usize;
            let mut largest = 0usize;
            let streamed = snapshot_digests(&rope, |len| {
                writes += 1;
                largest = largest.max(len);
            });
            if input.len() > 8192 {
                assert!(writes > 2);
                assert!(largest <= 4096);
            }
            assert_eq!(
                streamed,
                (
                    editxr_fs::recovery::checksum(&bytes),
                    editxr_fs::recovery::sha256(&bytes)
                )
            );
        }
    }

    fn effect_id(n: u64) -> EffectId {
        EffectId {
            editor_instance_id: 254,
            open_generation: 1,
            effect_sequence: n,
        }
    }

    fn job(n: u64) -> SaveJob {
        SaveJob {
            document_key: DocumentKey {
                editor_instance_id: 254,
                open_generation: 1,
            },
            path_key: PathKey {
                canonical_path: format!("/nonexistent/editxr-254-{n}.md").into(),
                path_generation: 1,
            },
            effect_id: effect_id(n),
            snapshot_revision: BufferRevision::from_u64(1),
            expected: WriteExpectation::New,
            snapshot: Box::new(DocumentRope::from_bytes(b"x\n").expect("rope")),
            credit: None,
        }
    }

    fn gated(capacity: usize) -> (SaveWorker, mpsc::Sender<()>) {
        let (tx, rx) = mpsc::channel::<()>();
        let rx = Mutex::new(rx);
        let worker = SaveWorker::spawn_with(
            capacity,
            Box::new(move |_, _, _| {
                let _ = rx.lock().expect("gate").recv();
                Err(AppError::Unsupported("test: gated write"))
            }),
        );
        (worker, tx)
    }

    // traceability: untraced - ADR-013 "Pending effect descriptors": try_send only, a full queue returns the job
    #[test]
    fn a_full_descriptor_queue_returns_the_job_instead_of_blocking() {
        let (mut worker, release) = gated(1);
        worker
            .try_submit(job(1))
            .expect("the worker takes the first job");
        // Give the worker time to pick job 1 up and block on the gate, so the
        // queue's one slot is free again.
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut queued = false;
        while Instant::now() < deadline {
            if worker.try_submit(job(2)).is_ok() {
                queued = true;
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(queued, "job 2 fills the one descriptor slot");
        let (submitted_tx, submitted_rx) = mpsc::channel();
        thread::spawn(move || {
            let result = worker.try_submit(job(3));
            let _ = submitted_tx.send((worker, result));
        });
        let (mut worker, result) = submitted_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("try_submit on a full queue did not return within 30 s");
        match result {
            Err(SubmitError::Full(back)) => assert_eq!(back.effect_id, effect_id(3)),
            other => panic!("a full queue must hand the job back, got {other:?}"),
        }
        assert_eq!(worker.in_flight(), 2);
        release.send(()).ok();
        release.send(()).ok();
        for _ in 0..2 {
            assert!(worker.wait_completion(Duration::from_secs(30)).is_some());
        }
        assert_eq!(worker.in_flight(), 0);
    }

    // traceability: untraced - R253C-01 typed conflict identity survives the unchanged 512-character diagnostic bound (#253)
    // mutant: discard conflict_identity in run_job and the typed result assertion fails.
    #[test]
    fn r253c_01_worker_keeps_conflict_identity_outside_bounded_diagnostic() {
        let disk = DiskIdentity {
            len: 2 * 1024 * 1024,
            modified: None,
            unix_ids: None,
            content_sha256: Some([0xAB; 32]),
        };
        let mut worker = SaveWorker::spawn_with(
            1,
            Box::new(move |_, _, _| {
                Err(AppError::Save(editxr_fs::FsError::Conflict {
                    path: std::path::PathBuf::from("x".repeat(600)),
                    expected: Box::new(editxr_fs::FileIdentity::from_disk_identity(&disk)),
                    found: Some(Box::new(editxr_fs::FileIdentity::from_disk_identity(&disk))),
                }))
            }),
        );
        worker.try_submit(job(1)).unwrap();
        let FileCompletion::Saved(done) = worker
            .wait_completion(Duration::from_secs(30))
            .expect("conflict completion")
        else {
            panic!("expected save completion")
        };
        assert_eq!(done.conflict_identity.as_deref(), Some(&disk));
        let WriteOutcome::NotWritten(failure) = done.outcome else {
            panic!("conflict must not report a write")
        };
        assert_eq!(failure.message.chars().count(), 512);
        assert!(!failure.message.contains("changed on disk"));
        assert!(!failure.message.contains("sha256="));
    }

    // traceability: untraced - ADR-013 failure policy: a panicking job is a typed failure completion
    #[test]
    fn a_panicking_job_is_reported_as_a_typed_failure() {
        let mut worker = SaveWorker::spawn_with(1, Box::new(|_, _, _| panic!("boom")));
        worker.try_submit(job(7)).expect("submitted");
        let done = worker
            .wait_completion(Duration::from_secs(30))
            .expect("a completion");
        let FileCompletion::Saved(done) = done else {
            panic!("save returned an image completion")
        };
        assert_eq!(done.effect_id, effect_id(7));
        assert!(done.snapshot_checksum.is_none());
        assert!(done.snapshot_sha256.is_none());
        match done.outcome {
            WriteOutcome::NotWritten(failure) => {
                assert!(
                    format!("{failure:?}").contains("panicked: boom"),
                    "{failure:?}"
                );
            }
            other => panic!("a panic must be NotWritten, got {other:?}"),
        }
    }

    // traceability: untraced - ADR-013 close barrier: dropping the worker never blocks past the two-second drain
    #[test]
    fn dropping_a_worker_stuck_in_a_write_returns_after_the_close_drain() {
        let (mut worker, release) = gated(1);
        worker.try_submit(job(9)).expect("submitted");
        let started = Instant::now();
        let (dropped_tx, dropped_rx) = mpsc::channel();
        thread::spawn(move || {
            drop(worker);
            let _ = dropped_tx.send(());
        });
        let dropped = dropped_rx.recv_timeout(Duration::from_secs(120));
        // Release even on timeout, so a joining mutant cannot leak its gated worker.
        release.send(()).ok();
        dropped.expect("stuck save worker drop did not return within 120 s");
        let waited = started.elapsed();
        assert!(
            waited >= CLOSE_DRAIN,
            "the drain waited for the write: {waited:?}"
        );
        assert!(
            waited < Duration::from_secs(120),
            "stalled drop: {waited:?}"
        );
    }
}
