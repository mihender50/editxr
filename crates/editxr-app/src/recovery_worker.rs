//! Fixed-lifetime recovery writer. The event loop only submits immutable rope
//! snapshots; envelope encoding and filesystem work stay off the input path.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, SyncSender, TrySendError};
#[cfg(any(unix, test))]
use std::sync::mpsc::{RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
#[cfg(any(unix, test))]
use std::time::{Duration, Instant};

use editxr_document::DocumentRope;
use editxr_fs::recovery::checksum;
use editxr_fs::{write_recovery_envelope, RecoveryEnvelopeHeader};

pub(crate) enum RecoveryJob {
    Write {
        path: PathBuf,
        header: Box<RecoveryEnvelopeHeader>,
        rope: DocumentRope,
    },
    Delete(PathBuf),
    /// FIFO drain barrier: acknowledged after every earlier queued job finishes.
    #[cfg(any(unix, test))]
    Barrier(SyncSender<()>),
}

/// Outcome of requesting the recovery worker to flush queued work within one deadline.
#[cfg(any(unix, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DrainOutcome {
    /// Every earlier queued job finished before the deadline expired.
    Completed,
    /// No worker channel was available or the worker disconnected before acknowledging.
    Unavailable,
    /// The single shared deadline expired while enqueueing or awaiting acknowledgement.
    TimedOut,
}

/// Cloneable handle allowing non-event-loop code (the Unix dead-terminal watchdog)
/// to enqueue a FIFO drain barrier without touching editor state.
///
/// All clones must be dropped before [`RecoveryWorker`] drops on normal shutdown
/// so the worker observes channel closure and joins promptly.
#[cfg(any(unix, test))]
#[derive(Clone)]
pub(crate) struct RecoveryHandle {
    jobs: Option<SyncSender<RecoveryJob>>,
}

#[cfg(any(unix, test))]
impl RecoveryHandle {
    #[cfg(test)]
    pub(crate) fn from_sender_for_test(jobs: Option<SyncSender<RecoveryJob>>) -> Self {
        Self { jobs }
    }

    /// Enqueues a FIFO barrier using nonblocking `try_send` and waits for its
    /// acknowledgement, sharing one total `deadline` across both phases.
    ///
    /// Never performs a blocking send, thread join, or lock on editor state.
    pub(crate) fn drain_until(&self, deadline: Instant) -> DrainOutcome {
        let Some(jobs) = self.jobs.as_ref() else {
            return DrainOutcome::Unavailable;
        };
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        let mut barrier = RecoveryJob::Barrier(ack_tx);
        loop {
            match jobs.try_send(barrier) {
                Ok(()) => break,
                Err(TrySendError::Disconnected(_)) => return DrainOutcome::Unavailable,
                Err(TrySendError::Full(returned)) => {
                    barrier = returned;
                    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                        return DrainOutcome::TimedOut;
                    };
                    if remaining.is_zero() {
                        return DrainOutcome::TimedOut;
                    }
                    thread::sleep(remaining.min(Duration::from_millis(10)));
                }
            }
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return match ack_rx.try_recv() {
                Ok(()) => DrainOutcome::Completed,
                Err(TryRecvError::Disconnected) => DrainOutcome::Unavailable,
                Err(TryRecvError::Empty) => DrainOutcome::TimedOut,
            };
        };
        match ack_rx.recv_timeout(remaining) {
            Ok(()) => DrainOutcome::Completed,
            Err(RecvTimeoutError::Timeout) => DrainOutcome::TimedOut,
            Err(RecvTimeoutError::Disconnected) => DrainOutcome::Unavailable,
        }
    }
}

/// Most individual diagnostics kept while nobody polls; later failures are only counted.
const MAX_PENDING_ERRORS: usize = 8;

/// Bounded, nonblocking diagnostic mailbox shared by the worker and the poller.
#[derive(Default)]
struct ErrorMailbox {
    pending: VecDeque<String>,
    excess: usize,
}

impl ErrorMailbox {
    fn push(&mut self, message: String) {
        if self.pending.len() < MAX_PENDING_ERRORS {
            self.pending.push_back(message);
        } else {
            self.excess = self.excess.saturating_add(1);
        }
    }

    fn pop(&mut self) -> Option<String> {
        if let Some(message) = self.pending.pop_front() {
            return Some(message);
        }
        let excess = std::mem::take(&mut self.excess);
        (excess > 0).then(|| format!("{excess} additional recovery errors were not retained"))
    }
}

fn lock_mailbox(mailbox: &Mutex<ErrorMailbox>) -> MutexGuard<'_, ErrorMailbox> {
    mailbox.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) struct RecoveryWorker {
    jobs: Option<SyncSender<RecoveryJob>>,
    errors: Arc<Mutex<ErrorMailbox>>,
    handle: Option<JoinHandle<()>>,
}

impl RecoveryWorker {
    #[cfg(test)]
    pub(crate) fn unavailable_for_test() -> Self {
        Self {
            jobs: None,
            errors: Arc::default(),
            handle: None,
        }
    }

    pub(crate) fn spawn() -> Self {
        let (jobs, requests) = mpsc::sync_channel(2);
        let errors = Arc::new(Mutex::new(ErrorMailbox::default()));
        let worker_errors = Arc::clone(&errors);
        let handle = thread::Builder::new()
            .name("editxr-recovery".to_owned())
            .spawn(move || {
                for job in requests {
                    let result = match job {
                        RecoveryJob::Write {
                            path,
                            mut header,
                            rope,
                        } => write_checkpoint(&path, &mut header, rope.len_bytes(), || {
                            rope.to_bytes()
                        })
                        .map_err(|e| e.to_string()),
                        RecoveryJob::Delete(path) => match std::fs::remove_file(path) {
                            Ok(()) => Ok(()),
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                            Err(e) => Err(e.to_string()),
                        },
                        #[cfg(any(unix, test))]
                        RecoveryJob::Barrier(ack) => {
                            let _ = ack.try_send(());
                            Ok(())
                        }
                    };
                    if let Err(message) = result {
                        lock_mailbox(&worker_errors).push(message);
                    }
                }
            })
            .ok();
        Self {
            jobs: handle.as_ref().map(|_| jobs),
            errors,
            handle,
        }
    }

    pub(crate) fn try_submit(&self, job: RecoveryJob) -> Result<(), Box<RecoveryJob>> {
        let Some(jobs) = self.jobs.as_ref() else {
            return Err(Box::new(job));
        };
        jobs.try_send(job).map_err(|e| match e {
            TrySendError::Full(job) | TrySendError::Disconnected(job) => Box::new(job),
        })
    }

    pub(crate) fn try_error(&self) -> Option<String> {
        lock_mailbox(&self.errors).pop()
    }

    #[cfg(any(unix, test))]
    pub(crate) fn handle(&self) -> RecoveryHandle {
        RecoveryHandle {
            jobs: self.jobs.clone(),
        }
    }
}

impl Drop for RecoveryWorker {
    fn drop(&mut self) {
        self.jobs.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

// Keep snapshot length inspection separate from materialization so the worker
// can reject an oversized immutable rope before allocating its byte vector.
fn write_checkpoint(
    path: &Path,
    header: &mut RecoveryEnvelopeHeader,
    payload_bytes: usize,
    materialize: impl FnOnce() -> Vec<u8>,
) -> Result<(), editxr_fs::RecoveryError> {
    editxr_fs::recovery::check_recovery_payload_size(payload_bytes as u64)?;
    let payload = materialize();
    header.payload_bytes = payload.len() as u64;
    header.payload_checksum = format!("{:016x}", checksum(&payload));
    write_recovery_envelope(path, header, &payload)
}

/// Stable location for one canonical path, under the user's state directory.
pub(crate) fn record_path(path: &Path) -> Option<PathBuf> {
    let root = state_root(
        std::env::var_os("XDG_STATE_HOME"),
        std::env::var_os("HOME"),
        std::env::var_os("LOCALAPPDATA"),
        std::env::var_os("USERPROFILE"),
    )?;
    let key = checksum(path.to_string_lossy().as_bytes());
    Some(root.join("editxr/recovery").join(format!("{key:016x}.exr")))
}

fn absolute_state_dir(value: Option<OsString>) -> Option<PathBuf> {
    value
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty() && path.is_absolute())
}

#[cfg(windows)]
fn state_root(
    _xdg_state: Option<OsString>,
    _home: Option<OsString>,
    local_app_data: Option<OsString>,
    user_profile: Option<OsString>,
) -> Option<PathBuf> {
    // ADR-014: Windows recovery belongs in the user's state directory,
    // never in a Unix HOME path or beside the open document.
    absolute_state_dir(local_app_data).or_else(|| {
        absolute_state_dir(user_profile).map(|profile| profile.join("AppData").join("Local"))
    })
}

#[cfg(target_os = "macos")]
fn state_root(
    _xdg_state: Option<OsString>,
    home: Option<OsString>,
    _local_app_data: Option<OsString>,
    _user_profile: Option<OsString>,
) -> Option<PathBuf> {
    absolute_state_dir(home).map(|home| home.join("Library/Application Support"))
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn state_root(
    xdg_state: Option<OsString>,
    home: Option<OsString>,
    _local_app_data: Option<OsString>,
    _user_profile: Option<OsString>,
) -> Option<PathBuf> {
    absolute_state_dir(xdg_state)
        .or_else(|| absolute_state_dir(home).map(|home| home.join(".local/state")))
}

#[cfg(test)]
mod state_root_tests {
    use super::*;

    // traceability: F-015-UBI-01 - macOS state records use Application Support even when XDG is set.
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_state_root_ignores_xdg_override() {
        let home = crate::test_tmp::temp_dir().join("editxr-recovery-home");
        let xdg = crate::test_tmp::temp_dir().join("editxr-xdg-override");
        assert_eq!(
            state_root(
                Some(xdg.into_os_string()),
                Some(home.clone().into_os_string()),
                None,
                None,
            ),
            Some(home.join("Library/Application Support"))
        );
    }

    // traceability: F-015-UBI-01 - invalid XDG state roots fall back to HOME
    #[cfg(not(windows))]
    #[test]
    fn empty_or_relative_xdg_state_root_uses_home_fallback() {
        let home = crate::test_tmp::temp_dir().join("editxr-home");
        let suffix = if cfg!(target_os = "macos") {
            "Library/Application Support"
        } else {
            ".local/state"
        };
        let expected = Some(home.join(suffix));
        assert_eq!(
            state_root(
                Some(OsString::new()),
                Some(home.clone().into_os_string()),
                None,
                None,
            ),
            expected
        );
        assert_eq!(
            state_root(
                Some(OsString::from("relative")),
                Some(home.into_os_string()),
                None,
                None,
            ),
            expected
        );
        let xdg = crate::test_tmp::temp_dir().join("xdg-state");
        assert_eq!(
            state_root(Some(xdg.clone().into_os_string()), None, None, None),
            if cfg!(target_os = "macos") {
                None
            } else {
                Some(xdg)
            }
        );
    }

    // traceability: F-015-UBI-01 - Windows recovery uses LOCALAPPDATA or USERPROFILE, never HOME/XDG.
    #[cfg(windows)]
    #[test]
    fn windows_state_root_uses_local_app_data_then_profile_fallback() {
        let local = crate::test_tmp::temp_dir().join("editxr-local-state");
        let profile = crate::test_tmp::temp_dir().join("editxr-user-profile");
        assert_eq!(
            state_root(
                None,
                None,
                Some(local.clone().into_os_string()),
                Some(profile.clone().into_os_string()),
            ),
            Some(local)
        );
        assert_eq!(
            state_root(
                None,
                None,
                Some(OsString::from("relative")),
                Some(profile.clone().into_os_string()),
            ),
            Some(profile.join("AppData").join("Local"))
        );
        assert_eq!(
            state_root(
                Some(crate::test_tmp::temp_dir().into_os_string()),
                Some(crate::test_tmp::temp_dir().into_os_string()),
                Some(OsString::from("relative")),
                Some(OsString::from("relative")),
            ),
            None,
            "unsafe Windows roots must not fall back to HOME or XDG"
        );
    }
}

#[cfg(test)]
mod writer_cap_tests {
    use super::*;
    use crate::testutil::ScratchDir;
    use editxr_fs::recovery::{read_recovery_envelope, MAX_RECOVERY_PAYLOAD_BYTES};

    fn header(path: PathBuf) -> RecoveryEnvelopeHeader {
        RecoveryEnvelopeHeader {
            session_id: "r7b-private-session".into(),
            editor_version: "test".into(),
            schema_version: editxr_fs::CURRENT_SCHEMA_VERSION,
            canonical_path: path,
            buffer_revision: 1,
            saved_revision: 0,
            base_disk_len: 0,
            base_disk_modified_secs: None,
            base_disk_checksum: None,
            base_disk_sha256: None,
            payload_bytes: u64::MAX,
            payload_checksum: "stale".into(),
            timestamp_ms: 0,
        }
    }

    // traceability: untraced - R7B-03/04 #253 bounded checkpoint allocation; manifest outside scope.
    #[test]
    fn r7b_worker_refuses_before_materializing_oversized_snapshot() {
        let dir = ScratchDir::new("r7b-worker-refusal");
        let path = dir.write("old.exr", b"previous recovery remains");
        let mut header = header(dir.path().join("document.md"));
        let called = std::cell::Cell::new(false);
        let size = usize::try_from(MAX_RECOVERY_PAYLOAD_BYTES).unwrap() + 1;
        let result = write_checkpoint(&path, &mut header, size, || {
            called.set(true);
            b"must not serialize".to_vec()
        });
        assert!(
            !called.get(),
            "oversize must refuse before serialization or hashing"
        );
        let error = result.unwrap_err();
        assert!(
            matches!(
                &error,
                editxr_fs::RecoveryError::PayloadTooLarge { payload_bytes, limit }
                    if *payload_bytes == size as u64 && *limit == MAX_RECOVERY_PAYLOAD_BYTES
            ),
            "dedicated size refusal required: {error:?}"
        );
        let message = error.to_string();
        assert!(message.contains("recovery unavailable"), "{message}");
        assert!(message.contains(&size.to_string()), "{message}");
        assert!(
            message.contains(&MAX_RECOVERY_PAYLOAD_BYTES.to_string()),
            "{message}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"previous recovery remains");
        assert_eq!(
            header.payload_bytes,
            u64::MAX,
            "refusal leaves header unchanged"
        );
        assert_eq!(header.payload_checksum, "stale");
    }

    // traceability: untraced - R7B-02/06 #253 accepted worker snapshots use actual bytes and checksum.
    #[test]
    fn r7b_worker_accepted_snapshot_updates_header_and_round_trips() {
        let dir = ScratchDir::new("r7b-worker-accepted");
        let path = dir.path().join("checkpoint.exr");
        let mut header = header(dir.path().join("document.md"));
        let bytes = "界 checkpoint\n".as_bytes();
        write_checkpoint(&path, &mut header, bytes.len(), || bytes.to_vec()).unwrap();
        let record = read_recovery_envelope(&path).unwrap();
        assert_eq!(record.payload, bytes);
        assert_eq!(record.header.payload_bytes, bytes.len() as u64);
        assert_eq!(
            record.header.payload_checksum,
            format!("{:016x}", checksum(bytes))
        );
    }
}

#[cfg(test)]
mod barrier_tests {
    use super::*;
    use crate::testutil::ScratchDir;
    use editxr_fs::recovery::read_recovery_envelope;

    fn test_header(path: PathBuf, revision: u64) -> RecoveryEnvelopeHeader {
        RecoveryEnvelopeHeader {
            session_id: "term-eof1-barrier".into(),
            editor_version: "test".into(),
            schema_version: editxr_fs::CURRENT_SCHEMA_VERSION,
            canonical_path: path,
            buffer_revision: revision,
            saved_revision: 0,
            base_disk_len: 0,
            base_disk_modified_secs: None,
            base_disk_checksum: None,
            base_disk_sha256: None,
            payload_bytes: 0,
            payload_checksum: String::new(),
            timestamp_ms: 0,
        }
    }

    // mutant: in RecoveryWorker::spawn skip acknowledging RecoveryJob::Barrier (or acknowledge before earlier writes finish) -> drain_until times out or checkpoints are missing on disk after Completed.
    // traceability: untraced - term-eof1 R5 (#1323) FIFO recovery barrier completes after two earlier Write jobs and still allows subsequent Delete jobs, outside the v1 feature manifest.
    #[test]
    fn r5_recovery_barrier_flushes_two_writes_in_fifo_order_and_allows_subsequent_delete() {
        let dir = ScratchDir::new("r5-barrier-fifo");
        let rec_a = dir.path().join("first.exr");
        let rec_b = dir.path().join("second.exr");
        let stale = dir.write("unrelated.exr", b"stale");
        let doc = dir.path().join("doc.md");

        let worker = RecoveryWorker::spawn();
        let handle = worker.handle();

        assert!(
            worker
                .try_submit(RecoveryJob::Write {
                    path: rec_a.clone(),
                    header: Box::new(test_header(doc.clone(), 1)),
                    rope: DocumentRope::from_bytes(b"first checkpoint\n").expect("first rope"),
                })
                .is_ok(),
            "submit first write"
        );
        assert!(
            worker
                .try_submit(RecoveryJob::Write {
                    path: rec_b.clone(),
                    header: Box::new(test_header(doc, 2)),
                    rope: DocumentRope::from_bytes(b"second checkpoint\n").expect("second rope"),
                })
                .is_ok(),
            "submit second write"
        );

        let outcome = handle.drain_until(Instant::now() + Duration::from_secs(5));
        assert_eq!(outcome, DrainOutcome::Completed);

        let env_a =
            read_recovery_envelope(&rec_a).expect("first checkpoint written before barrier");
        let env_b =
            read_recovery_envelope(&rec_b).expect("second checkpoint written before barrier");
        assert_eq!(env_a.payload, b"first checkpoint\n");
        assert_eq!(env_b.payload, b"second checkpoint\n");

        // An unrelated Delete submitted after the barrier still runs cleanly.
        assert!(
            worker
                .try_submit(RecoveryJob::Delete(stale.clone()))
                .is_ok(),
            "submit delete after barrier"
        );
        assert_eq!(
            handle.drain_until(Instant::now() + Duration::from_secs(5)),
            DrainOutcome::Completed
        );
        assert!(!stale.exists(), "delete after barrier must execute");
        assert_eq!(worker.try_error(), None);

        // Release handle before dropping worker so channel closure lets worker join cleanly.
        drop(handle);
        drop(worker);
    }

    // mutant: use blocking jobs.send(barrier) instead of try_send with shared deadline in RecoveryHandle::drain_until -> full queue or stalled worker blocks forever instead of returning DrainOutcome::TimedOut.
    // traceability: untraced - term-eof1 R4/R5 (#1323) full recovery queue and stalled worker both return TimedOut under one shared deadline, outside the v1 feature manifest.
    #[test]
    fn r5_recovery_handle_bounds_full_queue_and_stalled_worker_with_single_deadline() {
        // Case 1: full bounded queue (capacity 2) with a stalled receiver.
        let (tx, _stalled_rx) = mpsc::sync_channel::<RecoveryJob>(2);
        assert!(
            tx.try_send(RecoveryJob::Delete(PathBuf::from("slot-1")))
                .is_ok(),
            "fill slot 1"
        );
        assert!(
            tx.try_send(RecoveryJob::Delete(PathBuf::from("slot-2")))
                .is_ok(),
            "fill slot 2"
        );
        let full_handle = RecoveryHandle::from_sender_for_test(Some(tx));
        let budget = Duration::from_millis(80);
        let started = Instant::now();
        let outcome = full_handle.drain_until(started + budget);
        let elapsed = started.elapsed();
        assert_eq!(
            outcome,
            DrainOutcome::TimedOut,
            "full queue must report TimedOut, not Completed"
        );
        assert!(elapsed >= budget, "must wait until deadline ({elapsed:?})");
        assert!(
            elapsed < Duration::from_secs(10),
            "full queue must not block past bounded deadline ({elapsed:?})"
        );

        // Case 2: barrier is enqueued, but worker never pops/acknowledges it.
        let (tx2, _stalled_rx2) = mpsc::sync_channel::<RecoveryJob>(2);
        let stalled_handle = RecoveryHandle::from_sender_for_test(Some(tx2));
        let started2 = Instant::now();
        let outcome2 = stalled_handle.drain_until(started2 + budget);
        let elapsed2 = started2.elapsed();
        assert_eq!(
            outcome2,
            DrainOutcome::TimedOut,
            "stalled worker must report TimedOut, not Completed"
        );
        assert!(
            elapsed2 >= budget,
            "must wait until deadline ({elapsed2:?})"
        );
        assert!(
            elapsed2 < Duration::from_secs(10),
            "stalled worker must not block past bounded deadline ({elapsed2:?})"
        );
    }

    // mutant: return DrainOutcome::Completed or sleep until deadline when handle has None or disconnected channel -> returns wrong variant or stalls.
    // traceability: untraced - term-eof1 R4/R5 (#1323) unavailable and disconnected recovery channels return Unavailable immediately without waiting for the deadline, outside the v1 feature manifest.
    #[test]
    fn r5_recovery_handle_skips_unavailable_and_disconnected_channels_immediately() {
        let huge_budget = Duration::from_secs(60);

        let unavailable = RecoveryWorker::unavailable_for_test();
        let started = Instant::now();
        assert_eq!(
            unavailable.handle().drain_until(started + huge_budget),
            DrainOutcome::Unavailable
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "unavailable worker must skip immediately"
        );

        let (tx, rx) = mpsc::sync_channel::<RecoveryJob>(2);
        drop(rx);
        let disconnected = RecoveryHandle::from_sender_for_test(Some(tx));
        let started2 = Instant::now();
        assert_eq!(
            disconnected.drain_until(started2 + huge_budget),
            DrainOutcome::Unavailable
        );
        assert!(
            started2.elapsed() < Duration::from_secs(5),
            "disconnected channel must skip immediately"
        );

        // Worker drops the barrier without acknowledging (simulates mid-drain worker exit).
        let (tx3, rx3) = mpsc::sync_channel::<RecoveryJob>(2);
        let drop_worker = thread::spawn(move || {
            let job = rx3.recv().expect("receive barrier");
            drop(job);
        });
        let mid_drop = RecoveryHandle::from_sender_for_test(Some(tx3));
        let started3 = Instant::now();
        assert_eq!(
            mid_drop.drain_until(started3 + huge_budget),
            DrainOutcome::Unavailable
        );
        assert!(
            started3.elapsed() < Duration::from_secs(5),
            "dropped barrier ack must return Unavailable immediately"
        );
        drop_worker.join().expect("drop worker thread");
    }

    // mutant: forget to release cloned RecoveryHandle before dropping RecoveryWorker -> worker join blocks forever instead of completing promptly.
    // traceability: untraced - term-eof1 R3/R5 (#1323) releasing cloned watcher RecoveryHandle before RecoveryWorker drop allows prompt non-deadlocking shutdown, outside the v1 feature manifest.
    #[test]
    fn r5_normal_shutdown_joins_recovery_worker_promptly_after_watcher_handle_drops() {
        let worker = RecoveryWorker::spawn();
        let watcher_handle = worker.handle();
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        let joiner = thread::spawn(move || {
            drop(watcher_handle);
            drop(worker);
            let _ = done_tx.send(());
        });
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("RecoveryWorker::drop must complete promptly after watcher handle drops");
        joiner.join().expect("joiner thread");
    }
}

#[cfg(test)]
#[path = "recovery_error_queue_tests.rs"]
mod recovery_error_queue_tests;
