//! Unix dead-terminal watchdog (term-eof1, #1323).
//!
//! When the controlling PTY master closes while `editxr` is parked in crossterm's
//! `event::poll`, crossterm 0.29.0's mio event source loops inside `try_read` on
//! 0-byte EOF / non-`WouldBlock` errors and never returns control to the main
//! event loop. This module runs an independent std-only watchdog thread
//! (`editxr-term-watch`) that probes the session's input terminal every 250 ms
//! using an unbuffered zero-length `File::write(&[])` (emitting no bytes and
//! reading no input).
//!
//! Two consecutive `EIO` (raw OS error 5) probes declare the terminal gone. The
//! watchdog emits no terminal bytes, gives the recovery worker one shared 2 s
//! deadline to flush already-queued jobs via a nonblocking FIFO barrier, and
//! exits the process with status **129** (`128 + SIGHUP`). `crates/editxr-app/src/main.rs`
//! uses exit codes `0`, `1`, `2`, `126`, and `127`, so `129` is distinct and
//! nonzero.
//!
//! Neither `isatty` (`IsTerminal`) nor `POLLNVAL` is used as a terminal-loss
//! signal: `isatty` stays true after master closure on macOS, and `POLLNVAL` is
//! reported for a live `/dev/tty` on macOS.
#![cfg(unix)]

use std::fs::{File, OpenOptions};
use std::io::{self, IsTerminal, Write};
use std::os::fd::AsFd;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::recovery_worker::{DrainOutcome, RecoveryHandle};

/// Exit status emitted when the session's terminal is gone (`128 + SIGHUP`).
/// Distinct from `0`, `1`, `2`, `126`, and `127` used in `main.rs`.
pub(crate) const EXIT_CODE_TERMINAL_LOST: i32 = 129;

/// Interval between consecutive zero-length write probes.
pub(crate) const PROBE_PERIOD: Duration = Duration::from_millis(250);

/// Single total deadline shared across recovery-barrier enqueue and acknowledgement
/// after terminal loss is declared (matches `save_worker::CLOSE_DRAIN`).
pub(crate) const RECOVERY_DRAIN_DEADLINE: Duration = Duration::from_secs(2);

/// POSIX `EIO` raw OS error code (5 on both macOS and Linux).
const EIO_RAW_OS_ERROR: i32 = 5;

/// Number of consecutive `EIO` probes required before declaring terminal loss.
const CONSECUTIVE_EIO_STRIKES: u8 = 2;

const WATCHER_THREAD_NAME: &str = "editxr-term-watch";

/// Classification of one zero-length `File::write(&[])` probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProbeOutcome {
    /// Empty write succeeded (`Ok(_)`).
    Alive,
    /// Empty write failed with raw OS error 5 (`EIO`).
    Eio,
    /// Empty write failed with any other error (`EBADF`, `EINTR`, `EAGAIN`, ...).
    /// Resets the strike count; never counts as `EIO` and does not prove health.
    OtherError(Option<i32>),
}

/// Which descriptor was chosen for probing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProbeSource {
    Stdin,
    ControllingTty,
}

/// Selected unbuffered probe handle.
pub(crate) struct SelectedProbe {
    #[allow(dead_code)]
    pub(crate) source: ProbeSource,
    pub(crate) file: File,
}

/// Result returned when [`run_watch_loop`] exits (observed by unit tests where
/// `on_dead` records the exit code instead of calling `std::process::exit`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WatchExit {
    Stopped,
    TerminalLost {
        probes_run: usize,
        drain: DrainOutcome,
        exit_code: i32,
    },
}

/// Executes the production unbuffered zero-length write probe on `file`.
///
/// Emits no bytes, reads no input, and does not inspect `isatty` or `POLLNVAL`.
pub(crate) fn probe_file(file: &mut File) -> io::Result<usize> {
    file.write(&[])
}

/// Classifies the raw result of [`probe_file`].
pub(crate) fn classify_probe(result: io::Result<usize>) -> ProbeOutcome {
    match result {
        Ok(_) => ProbeOutcome::Alive,
        Err(err) if err.raw_os_error() == Some(EIO_RAW_OS_ERROR) => ProbeOutcome::Eio,
        Err(err) => ProbeOutcome::OtherError(err.raw_os_error()),
    }
}

/// Selects the probe handle matching crossterm's Unix input descriptor choice:
/// - When `stdin().is_terminal()` is true (crossterm reads stdin), duplicates
///   stdin to an owned `File` and requires an initial zero-length write to
///   succeed. Does not fall back to `/dev/tty` when stdin is already a terminal,
///   avoiding silently watching a different controlling terminal if stdin is
///   read-only (`EBADF`).
/// - Otherwise (non-terminal stdin such as a pipe), opens `/dev/tty` read-write
///   (matching crossterm) and requires an initial zero-length write to succeed.
/// - Otherwise returns `None` and starts no watchdog thread.
pub(crate) fn select_probe_handle() -> Option<SelectedProbe> {
    select_probe_handle_with(
        io::stdin().is_terminal(),
        || io::stdin().as_fd().try_clone_to_owned().map(File::from),
        || OpenOptions::new().read(true).write(true).open("/dev/tty"),
        |file| probe_file(file).is_ok(),
    )
}

pub(crate) fn select_probe_handle_with<FStdin, FDevTty, FProbe>(
    stdin_is_terminal: bool,
    open_stdin: FStdin,
    open_dev_tty: FDevTty,
    mut initial_probe_ok: FProbe,
) -> Option<SelectedProbe>
where
    FStdin: FnOnce() -> io::Result<File>,
    FDevTty: FnOnce() -> io::Result<File>,
    FProbe: FnMut(&mut File) -> bool,
{
    if stdin_is_terminal {
        let mut file = open_stdin().ok()?;
        return initial_probe_ok(&mut file).then_some(SelectedProbe {
            source: ProbeSource::Stdin,
            file,
        });
    }
    let mut file = open_dev_tty().ok()?;
    initial_probe_ok(&mut file).then_some(SelectedProbe {
        source: ProbeSource::ControllingTty,
        file,
    })
}

/// Core watchdog loop, parameterized over wait, probe, clock, and exit action
/// so unit tests can drive deterministic strike sequences and drain deadlines.
pub(crate) fn run_watch_loop<FWait, FProbe, FNow, FOnDead>(
    period: Duration,
    drain_budget: Duration,
    mut wait_period: FWait,
    mut probe: FProbe,
    mut now: FNow,
    recovery: RecoveryHandle,
    mut on_dead: FOnDead,
) -> WatchExit
where
    FWait: FnMut(Duration) -> bool,
    FProbe: FnMut() -> ProbeOutcome,
    FNow: FnMut() -> Instant,
    FOnDead: FnMut(i32),
{
    let mut consecutive_eio: u8 = 0;
    let mut probes_run: usize = 0;
    loop {
        if wait_period(period) {
            drop(recovery);
            return WatchExit::Stopped;
        }
        probes_run = probes_run.saturating_add(1);
        match probe() {
            ProbeOutcome::Eio => {
                consecutive_eio = consecutive_eio.saturating_add(1);
                if consecutive_eio >= CONSECUTIVE_EIO_STRIKES {
                    let deadline = now() + drain_budget;
                    let drain = recovery.drain_until(deadline);
                    drop(recovery);
                    on_dead(EXIT_CODE_TERMINAL_LOST);
                    return WatchExit::TerminalLost {
                        probes_run,
                        drain,
                        exit_code: EXIT_CODE_TERMINAL_LOST,
                    };
                }
            }
            ProbeOutcome::Alive | ProbeOutcome::OtherError(_) => {
                consecutive_eio = 0;
            }
        }
    }
}

fn wait_for_stop_or_period(stop: &(Mutex<bool>, Condvar), period: Duration) -> bool {
    let (lock, cvar) = stop;
    let deadline = Instant::now() + period;
    let mut stopped = lock.lock().unwrap_or_else(PoisonError::into_inner);
    while !*stopped {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        if remaining.is_zero() {
            return false;
        }
        let (guard, result) = cvar
            .wait_timeout(stopped, remaining)
            .unwrap_or_else(PoisonError::into_inner);
        stopped = guard;
        if *stopped {
            return true;
        }
        if result.timed_out() {
            return false;
        }
    }
    true
}

/// Handle to the running `editxr-term-watch` background thread.
///
/// Stopping or dropping `TerminalWatch` wakes the thread promptly, joins it,
/// and releases its cloned [`RecoveryHandle`] before [`crate::recovery_worker::RecoveryWorker`]
/// waits for channel closure.
pub(crate) struct TerminalWatch {
    stop: Arc<(Mutex<bool>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl TerminalWatch {
    /// Starts the watchdog if a trustworthy probe handle can be selected.
    /// Returns `None` (no thread spawned) for headless or unprobeable sessions.
    pub(crate) fn start(recovery: RecoveryHandle) -> Option<Self> {
        let selected = select_probe_handle()?;
        Self::spawn_with_file(selected.file, recovery)
    }

    pub(crate) fn spawn_with_file(mut file: File, recovery: RecoveryHandle) -> Option<Self> {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let thread_stop = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name(WATCHER_THREAD_NAME.to_owned())
            .spawn(move || {
                let _ = run_watch_loop(
                    PROBE_PERIOD,
                    RECOVERY_DRAIN_DEADLINE,
                    |period| wait_for_stop_or_period(&thread_stop, period),
                    || classify_probe(probe_file(&mut file)),
                    Instant::now,
                    recovery,
                    |code| std::process::exit(code),
                );
            })
            .ok()?;
        Some(Self {
            stop,
            handle: Some(handle),
        })
    }

    /// Signals the watchdog thread to exit promptly and joins it so its cloned
    /// `RecoveryHandle` is dropped before `RecoveryWorker` drops.
    pub(crate) fn stop(&mut self) {
        let (lock, cvar) = &*self.stop;
        {
            let mut stopped = lock.lock().unwrap_or_else(PoisonError::into_inner);
            *stopped = true;
        }
        cvar.notify_all();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for TerminalWatch {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
#[path = "terminal_watch_tests.rs"]
mod tests;
