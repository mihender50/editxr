//! One in-flight OS credential lookup (ADR-039 section 5).
//!
//! The OS call can block on an unlock dialog and cannot be interrupted.
//! [`LookupSlot`] runs that call on one worker thread. A second submit while
//! it is occupied returns [`LookupError::CredentialBusy`] and does not start
//! another thread. Cancel invalidates the job immediately; the slot stays
//! occupied until the call returns, and a late key is dropped rather than
//! delivered. [`LookupTicket::poll`] reports [`LookupError::CredentialLookupStalled`]
//! after the watchdog deadline while the slot is still held.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Default UI watchdog. The slot stays occupied after this fires.
pub const DEFAULT_STALL: Duration = Duration::from_secs(10);

/// Failures a caller can observe without waiting on the OS call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookupError {
    /// A lookup is already in flight. Nothing was started.
    CredentialBusy,
    /// The watchdog deadline passed and the OS call has not returned.
    CredentialLookupStalled,
    /// [`LookupTicket::cancel`] invalidated this job.
    Cancelled,
    /// The lookup panicked or its worker is unavailable. The slot is released.
    LookupPanicked,
}

/// Monotonic clock used by the watchdog. Tests inject a manual clock.
pub trait Clock: Send + Sync {
    /// Current monotonic instant.
    fn now(&self) -> Instant;
}

/// `Instant::now`.
#[derive(Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// Clock whose instant tests move explicitly.
#[cfg(test)]
#[derive(Debug, Clone)]
struct ManualClock {
    now: Arc<Mutex<Instant>>,
}

#[cfg(test)]
impl ManualClock {
    /// Starts at `Instant::now` so durations against a system instant stay ordered.
    #[must_use]
    fn new() -> Self {
        Self {
            now: Arc::new(Mutex::new(Instant::now())),
        }
    }

    /// Moves the clock forward. A stalled poll observes this on the next call.
    fn advance(&self, by: Duration) {
        let mut guard = self
            .now
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard += by;
    }
}

#[cfg(test)]
impl Default for ManualClock {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
impl Clock for ManualClock {
    fn now(&self) -> Instant {
        *self
            .now
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

type Job = Box<dyn FnOnce() + Send>;

/// Single-slot runner for a blocking credential lookup.
///
/// One worker is created with the slot and reused for accepted lookups. Dropping
/// the slot disconnects its queue without joining a potentially stuck OS call.
pub struct LookupSlot {
    occupied: Arc<AtomicBool>,
    jobs: SyncSender<Job>,
    clock: Arc<dyn Clock>,
    stall_after: Duration,
    #[cfg(test)]
    publication_probe: Option<Arc<AtomicBool>>,
}

impl LookupSlot {
    /// `stall_after` is the watchdog duration. `clock` is read at submit and poll.
    ///
    /// # Panics
    ///
    /// Panics if the worker thread cannot be created.
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>, stall_after: Duration) -> Self {
        let (jobs, rx) = mpsc::sync_channel::<Job>(1);
        thread::Builder::new()
            .name("editxr-lookup-slot".to_owned())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    job();
                }
            })
            .expect("lookup slot thread");
        Self {
            occupied: Arc::new(AtomicBool::new(false)),
            jobs,
            clock,
            stall_after,
            #[cfg(test)]
            publication_probe: None,
        }
    }

    /// System clock and [`DEFAULT_STALL`].
    #[must_use]
    pub fn with_defaults() -> Self {
        Self::new(Arc::new(SystemClock), DEFAULT_STALL)
    }

    /// True until the lookup returns and its result is stored or discarded.
    #[must_use]
    pub fn occupied(&self) -> bool {
        self.occupied.load(Ordering::Acquire)
    }

    /// Submits `job` to the existing worker without waiting on an OS call.
    ///
    /// Busy rejection does not invoke `job`. The closure must perform any
    /// permit/attempt consumption itself; evaluating arguments happens before
    /// this method can reject them. Its captures are dropped on rejection.
    /// Accepted closures run even if cancelled before the worker starts them;
    /// cancellation invalidates delivery, not the OS call.
    ///
    /// Lookup panics are caught when unwinding is enabled, but Rust still runs
    /// the process panic hook. Abort-mode panics cannot be caught. Values and
    /// captures should have nonpanicking destructors, as `ApiKey` does; a
    /// destructor panic can disconnect the worker permanently.
    ///
    /// # Errors
    ///
    /// Returns [`LookupError::CredentialBusy`] while a lookup is in flight, or
    /// [`LookupError::LookupPanicked`] if the worker is unavailable. No replacement
    /// worker is created.
    pub fn submit<T, F>(&self, job: F) -> Result<LookupTicket<T>, LookupError>
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        if self
            .occupied
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(LookupError::CredentialBusy);
        }
        let release = SlotRelease(Arc::clone(&self.occupied));
        let started = self.clock.now();
        let state = Arc::new(Mutex::new(JobState {
            cancelled: false,
            result: None,
        }));
        let worker_state = Arc::clone(&state);
        #[cfg(test)]
        let publication_probe = self.publication_probe.clone();
        #[cfg(test)]
        let occupied = Arc::clone(&self.occupied);
        self.jobs
            .try_send(Box::new(move || {
                let result =
                    catch_unwind(AssertUnwindSafe(job)).map_err(|_| LookupError::LookupPanicked);
                let mut state = worker_state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if state.cancelled {
                    drop(state);
                    // Dispose of a late key before advertising the slot as free.
                    drop(result);
                    drop(release);
                } else {
                    state.result = Some(result);
                    // Observe publication ordering without changing synchronization.
                    #[cfg(test)]
                    if let Some(probe) = publication_probe {
                        probe.store(occupied.load(Ordering::Acquire), Ordering::Release);
                    }
                    // Poll cannot take the result until both publication and release
                    // are complete. No user closure or key destructor holds this lock.
                    drop(release);
                }
            }))
            .map_err(|_| LookupError::LookupPanicked)?;
        Ok(LookupTicket {
            state,
            clock: Arc::clone(&self.clock),
            started,
            stall_after: self.stall_after,
            delivered: false,
        })
    }
}

struct SlotRelease(Arc<AtomicBool>);

impl Drop for SlotRelease {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct JobState<T> {
    cancelled: bool,
    result: Option<Result<T, LookupError>>,
}

/// Handle for a lookup. `poll` and `cancel` do not wait on the OS call.
/// Dropping the ticket invalidates an undelivered result just like cancellation.
pub struct LookupTicket<T> {
    state: Arc<Mutex<JobState<T>>>,
    clock: Arc<dyn Clock>,
    started: Instant,
    stall_after: Duration,
    delivered: bool,
}

impl<T> LookupTicket<T> {
    /// Invalidates the job and drops a queued result. The slot remains occupied
    /// until the worker returns; a result already taken by `poll` belongs to its
    /// caller and cannot be revoked.
    pub fn cancel(&self) {
        let result = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.cancelled = true;
            state.result.take()
        };
        drop(result);
    }

    /// Observes the job without waiting on the OS call.
    ///
    /// A result is returned at most once; later polls return `Ok(None)`.
    /// Cancellation reports `Cancelled` on subsequent polls. A stalled lookup
    /// stays occupied and can still return a result unless cancelled.
    ///
    /// # Errors
    ///
    /// Returns [`LookupError::Cancelled`] if the ticket was cancelled,
    /// [`LookupError::CredentialLookupStalled`] at or past the watchdog deadline,
    /// or [`LookupError::LookupPanicked`] if the lookup panicked.
    pub fn poll(&mut self) -> Result<Option<T>, LookupError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.cancelled {
            return Err(LookupError::Cancelled);
        }
        if self.delivered {
            return Ok(None);
        }
        if let Some(result) = state.result.take() {
            self.delivered = true;
            return result.map(Some);
        }
        drop(state);
        let elapsed = self.clock.now().saturating_duration_since(self.started);
        if elapsed >= self.stall_after {
            Err(LookupError::CredentialLookupStalled)
        } else {
            Ok(None)
        }
    }
}

impl<T> Drop for LookupTicket<T> {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secret::ApiKey;
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc::{Receiver, Sender};

    const NORMAL_KEY: &str = "once-key-material";

    #[derive(Debug)]
    struct Canary {
        _key: ApiKey,
        drops: Arc<AtomicUsize>,
        occupied: Arc<AtomicBool>,
        dropped_while_occupied: Arc<AtomicBool>,
    }

    impl Drop for Canary {
        fn drop(&mut self) {
            self.dropped_while_occupied
                .store(self.occupied.load(Ordering::Acquire), Ordering::Release);
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn slot(clock: &ManualClock, stall: Duration) -> LookupSlot {
        LookupSlot::new(Arc::new(clock.clone()), stall)
    }

    fn wait_until(mut pred: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !pred() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for lookup slot"
            );
            thread::yield_now();
        }
    }

    // traceability: untraced - ADR-039 slot behaviour is mapped by the attested #471 closeout slice
    #[test]
    fn never_returning_lookup_keeps_one_worker_and_stalls() {
        let clock = ManualClock::new();
        let slot = slot(&clock, Duration::from_secs(10));
        let spawns = Arc::new(AtomicUsize::new(0));
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let gate_rx = Mutex::new(gate_rx);
        let counter = Arc::clone(&spawns);

        let mut ticket = slot
            .submit(move || {
                counter.fetch_add(1, Ordering::SeqCst);
                let _ = gate_rx
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .recv();
            })
            .expect("first submit");
        wait_until(|| spawns.load(Ordering::SeqCst) == 1);

        let spawns_clone = Arc::clone(&spawns);
        let busy = slot.submit(move || {
            spawns_clone.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(busy.err(), Some(LookupError::CredentialBusy));
        assert_eq!(spawns.load(Ordering::SeqCst), 1);
        assert_eq!(ticket.poll(), Ok(None));
        assert!(slot.occupied());

        clock.advance(Duration::from_secs(10) - Duration::from_nanos(1));
        assert_eq!(ticket.poll(), Ok(None));
        clock.advance(Duration::from_nanos(1));
        assert_eq!(ticket.poll(), Err(LookupError::CredentialLookupStalled));
        assert!(slot.occupied());
        clock.advance(Duration::from_nanos(1));
        assert_eq!(ticket.poll(), Err(LookupError::CredentialLookupStalled));
        assert_eq!(slot.submit(|| ()).err(), Some(LookupError::CredentialBusy));
        assert_eq!(spawns.load(Ordering::SeqCst), 1);
        // A join regression fails within a bound instead of hanging this test.
        let (finished_tx, finished_rx) = mpsc::channel();
        thread::spawn(move || {
            drop(ticket);
            drop(slot);
            finished_tx.send(()).unwrap();
        });
        let finished = finished_rx.recv_timeout(Duration::from_secs(2));
        drop(gate_tx);
        assert!(finished.is_ok(), "UI handle drop waited for the OS call");
    }

    // traceability: untraced - ADR-039 slot behaviour is mapped by the attested #471 closeout slice
    #[test]
    fn cancel_then_late_return_drops_the_key_and_frees_only_after_return() {
        let clock = ManualClock::new();
        let slot = slot(&clock, DEFAULT_STALL);
        let drops = Arc::new(AtomicUsize::new(0));
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let drops_job = Arc::clone(&drops);
        let occupied_job = Arc::clone(&slot.occupied);
        let dropped_while_occupied = Arc::new(AtomicBool::new(false));
        let dropped_job = Arc::clone(&dropped_while_occupied);

        let mut ticket = slot
            .submit(move || {
                let _ = gate_rx.recv();
                Canary {
                    _key: ApiKey::new(String::from("late-key-material")),
                    drops: drops_job,
                    occupied: occupied_job,
                    dropped_while_occupied: dropped_job,
                }
            })
            .expect("submit");

        ticket.cancel();
        assert!(matches!(ticket.poll(), Err(LookupError::Cancelled)));
        assert!(slot.occupied());
        let busy = slot.submit(|| ());
        assert_eq!(busy.err(), Some(LookupError::CredentialBusy));
        assert_eq!(drops.load(Ordering::SeqCst), 0);

        gate_tx.send(()).unwrap();
        wait_until(|| !slot.occupied());
        assert!(dropped_while_occupied.load(Ordering::Acquire));
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert!(matches!(ticket.poll(), Err(LookupError::Cancelled)));
        assert!(slot.submit(|| ()).is_ok());
    }

    // traceability: untraced - ADR-039 slot behaviour is mapped by the attested #471 closeout slice
    #[test]
    fn normal_return_yields_the_key_once_then_frees_the_slot() {
        let clock = ManualClock::new();
        let mut slot = slot(&clock, DEFAULT_STALL);
        let published_while_occupied = Arc::new(AtomicBool::new(false));
        slot.publication_probe = Some(Arc::clone(&published_while_occupied));
        let (ready_tx, ready_rx): (Sender<()>, Receiver<()>) = mpsc::channel();

        let mut ticket = slot
            .submit(move || {
                ready_tx.send(()).unwrap();
                (
                    ApiKey::new(String::from(NORMAL_KEY)),
                    thread::current().id(),
                )
            })
            .unwrap();

        wait_until(|| ready_rx.try_recv().is_ok());
        wait_until(|| !slot.occupied());
        assert!(published_while_occupied.load(Ordering::Acquire));
        let (key, worker_id) = ticket.poll().unwrap().unwrap();
        assert_eq!(key.expose(), NORMAL_KEY);
        clock.advance(DEFAULT_STALL + Duration::from_nanos(1));
        assert!(matches!(ticket.poll(), Ok(None)));
        assert!(!slot.occupied());
        let mut second = slot.submit(|| thread::current().id()).unwrap();
        wait_until(|| !slot.occupied());
        assert_eq!(second.poll(), Ok(Some(worker_id)));
    }

    // traceability: untraced - ADR-039 slot behaviour is mapped by the attested #471 closeout slice
    #[test]
    fn panic_in_lookup_releases_the_slot_with_lookup_panicked() {
        let slot = LookupSlot::with_defaults();
        assert_eq!(slot.stall_after, Duration::from_secs(10));
        let (worker_tx, worker_rx) = mpsc::channel();
        let mut ticket = slot
            .submit(move || -> () {
                worker_tx.send(thread::current().id()).unwrap();
                panic!("lookup failed closed");
            })
            .expect("submit");

        wait_until(|| !slot.occupied());
        assert_eq!(ticket.poll(), Err(LookupError::LookupPanicked));
        assert_eq!(ticket.poll(), Ok(None));
        let worker_id = worker_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let mut next = slot.submit(|| thread::current().id()).unwrap();
        wait_until(|| !slot.occupied());
        assert_eq!(next.poll(), Ok(Some(worker_id)));
    }

    // traceability: untraced - ADR-039 slot behaviour is mapped by the attested #471 closeout slice
    #[test]
    fn cancel_completed_lookup_drops_queued_key_without_polling() {
        let slot = LookupSlot::with_defaults();
        let drops = Arc::new(AtomicUsize::new(0));
        let drops_job = Arc::clone(&drops);
        let occupied_job = Arc::clone(&slot.occupied);
        let dropped_while_occupied = Arc::new(AtomicBool::new(false));
        let dropped_job = Arc::clone(&dropped_while_occupied);
        let mut ticket = slot
            .submit(move || Canary {
                _key: ApiKey::new("queued-key-material".into()),
                drops: drops_job,
                occupied: occupied_job,
                dropped_while_occupied: dropped_job,
            })
            .unwrap();
        wait_until(|| !slot.occupied());
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        ticket.cancel();
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        ticket.cancel();
        assert!(matches!(ticket.poll(), Err(LookupError::Cancelled)));
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    // traceability: untraced - ADR-039 slot behaviour is mapped by the attested #471 closeout slice
    #[test]
    fn dropping_ticket_invalidates_job_without_releasing_slot() {
        let slot = LookupSlot::with_defaults();
        let drops = Arc::new(AtomicUsize::new(0));
        let drops_job = Arc::clone(&drops);
        let occupied_job = Arc::clone(&slot.occupied);
        let dropped_while_occupied = Arc::new(AtomicBool::new(false));
        let dropped_job = Arc::clone(&dropped_while_occupied);
        let (tx, rx) = mpsc::channel();
        let ticket = slot
            .submit(move || {
                rx.recv().unwrap();
                Canary {
                    _key: ApiKey::new("abandoned-key".into()),
                    drops: drops_job,
                    occupied: occupied_job,
                    dropped_while_occupied: dropped_job,
                }
            })
            .unwrap();
        let state = Arc::clone(&ticket.state);
        drop(ticket);
        assert!(state.lock().unwrap().cancelled);
        assert!(slot.occupied());
        assert_eq!(slot.submit(|| ()).err(), Some(LookupError::CredentialBusy));
        let occupied = Arc::clone(&slot.occupied);
        drop(slot);
        tx.send(()).unwrap();
        wait_until(|| !occupied.load(Ordering::Acquire));
        assert!(dropped_while_occupied.load(Ordering::Acquire));
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    // traceability: untraced - ADR-039 slot behaviour is mapped by the attested #471 closeout slice
    #[test]
    fn stalled_lookup_can_complete_until_cancelled() {
        let clock = ManualClock::new();
        let slot = slot(&clock, Duration::from_secs(3));
        let (tx, rx) = mpsc::channel();
        let mut ticket = slot
            .submit(move || {
                rx.recv().unwrap();
                9
            })
            .unwrap();
        clock.advance(Duration::from_secs(3));
        assert_eq!(ticket.poll(), Err(LookupError::CredentialLookupStalled));
        tx.send(()).unwrap();
        wait_until(|| !slot.occupied());
        assert_eq!(ticket.poll(), Ok(Some(9)));
        assert_eq!(ticket.poll(), Ok(None));
    }

    // traceability: untraced - ADR-039 slot behaviour is mapped by the attested #471 closeout slice
    #[test]
    fn unavailable_worker_rejects_without_running_job_or_holding_slot() {
        let mut slot = LookupSlot::with_defaults();
        let (tx, rx) = mpsc::sync_channel(1);
        drop(rx);
        slot.jobs = tx;
        let calls = Arc::new(AtomicUsize::new(0));
        let called = Arc::clone(&calls);
        assert_eq!(
            slot.submit(move || {
                called.fetch_add(1, Ordering::SeqCst);
            })
            .err(),
            Some(LookupError::LookupPanicked)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(!slot.occupied());
    }
}
