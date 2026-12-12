//! Job-control signals for the interactive editor (EX-SIGCONT-INVALIDATE).
//!
//! # Why this exists
//!
//! The per-cell painter (#208) keeps the previous frame and diffs against it.
//! Anything that writes to the terminal without going through the painter makes
//! that buffer a lie. A job-control stop is exactly such an event: while the
//! process is stopped the shell owns the tty and may print a prompt, run
//! another command, or scroll the screen. On resume the painter still believes
//! it painted our frame, so it emits a diff onto a screen that no longer exists
//! and the reader is left with fragments.
//!
//! `CrosstermRenderer::invalidate` (#216) is the mechanism for saying "the
//! screen is no longer what I painted". This module is its **first production
//! caller**.
//!
//! # Why a flag and not work in the handler
//!
//! A signal handler may only call async-signal-safe functions. Entering raw
//! mode, writing escape sequences and repainting are none of those, and doing
//! them from a handler risks a deadlock in the allocator or in stdout's lock.
//! So the handler does one thing: store `true` into an `AtomicBool`.
//! `signal_hook::flag::register` installs exactly that handler. The event loop
//! observes the flag on its next poll tick -- at most `IDLE_POLL` away -- and
//! performs every terminal transition on the main thread.
//!
//! # Unix only
//!
//! `SIGTSTP` and `SIGCONT` do not exist on Windows. The whole module is
//! `cfg(unix)`; the Windows build carries a stub whose observable behaviour is
//! "no job-control handling", and the Windows leg of CI is the control that the
//! stub compiles and the app still runs.

#[cfg(unix)]
pub use unix::JobControl;

#[cfg(not(unix))]
pub use other::JobControl;

/// What the event loop should do about job-control signals this tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobControlAction {
    /// Nothing arrived.
    None,
    /// A stop was requested: give the terminal back, then stop the process.
    Suspend,
    /// The process was resumed: take the terminal back and repaint in full.
    Resume,
}

#[cfg(unix)]
mod unix {
    use std::io;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use super::JobControlAction;

    /// Registered job-control flags.
    ///
    /// Registration is process-global and permanent for the process's life,
    /// which is why this is created once in `run_interactive` and not per frame.
    #[derive(Debug)]
    pub struct JobControl {
        stop: Arc<AtomicBool>,
        cont: Arc<AtomicBool>,
    }

    impl JobControl {
        /// Install the flag handlers for `SIGTSTP` and `SIGCONT`.
        ///
        /// # Errors
        ///
        /// Returns the registration error if the handler cannot be installed.
        pub fn register() -> io::Result<Self> {
            let stop = Arc::new(AtomicBool::new(false));
            let cont = Arc::new(AtomicBool::new(false));
            signal_hook::flag::register(signal_hook::consts::SIGTSTP, Arc::clone(&stop))?;
            signal_hook::flag::register(signal_hook::consts::SIGCONT, Arc::clone(&cont))?;
            Ok(Self { stop, cont })
        }

        /// Take whichever action is pending, clearing the flag.
        ///
        /// A resume is reported before a stop when both are set. That ordering
        /// is deliberate: the pair only both appear when the process was stopped
        /// and resumed between two ticks, and in that case the screen is already
        /// suspect while the stop has already happened, so repainting is right
        /// and stopping again would be wrong.
        pub fn take(&self) -> JobControlAction {
            if self.cont.swap(false, Ordering::SeqCst) {
                // A resume supersedes the stop that must have preceded it.
                self.stop.store(false, Ordering::SeqCst);
                return JobControlAction::Resume;
            }
            if self.stop.swap(false, Ordering::SeqCst) {
                return JobControlAction::Suspend;
            }
            JobControlAction::None
        }

        /// Stop this process with the default `SIGTSTP` disposition.
        ///
        /// Called *after* the terminal has been handed back. `emulate_default_handler`
        /// temporarily restores the default action and re-raises, so the process
        /// really stops and the shell sees a stopped job -- unlike a bare
        /// `raise`, which our own handler would swallow.
        ///
        /// # Errors
        ///
        /// Returns the error from the low-level re-raise.
        pub fn stop_self(&self) -> io::Result<()> {
            signal_hook::low_level::emulate_default_handler(signal_hook::consts::SIGTSTP)
        }
    }
}

#[cfg(not(unix))]
mod other {
    use std::io;

    use super::JobControlAction;

    /// Job control on a platform without `SIGTSTP`/`SIGCONT`.
    ///
    /// Present so `run_interactive` needs no `cfg` of its own, and so the
    /// Windows build exercises the same call sites.
    #[derive(Debug)]
    pub struct JobControl;

    impl JobControl {
        /// Always succeeds; there is nothing to register.
        ///
        /// # Errors
        ///
        /// Never returns an error on this platform.
        pub fn register() -> io::Result<Self> {
            Ok(Self)
        }

        /// Never reports an action: this platform has no job-control stop.
        pub fn take(&self) -> JobControlAction {
            JobControlAction::None
        }

        /// Unreachable on this platform, because `take` never reports a suspend.
        ///
        /// # Errors
        ///
        /// Never returns an error on this platform.
        pub fn stop_self(&self) -> io::Result<()> {
            Ok(())
        }
    }
}

// Tests sit BELOW every production item in this file, deliberately: the standing
// ruling of 2026-09-27 is that the reachability checker counts feature witnesses
// above `#[cfg(test)]`, and that production implementations must not carry test
// accessors under `#[cfg(test)]`. So there are none -- these tests send REAL
// signals to this process and observe the real handler, which is a better test
// than a flag setter would have been.
#[cfg(all(test, unix))]
mod tests {
    use super::{JobControl, JobControlAction};

    /// SIGCONT only, never SIGTSTP.
    ///
    /// Raising SIGTSTP here would stop the test process itself, and nothing in
    /// the harness would resume it -- the run would hang until the battery's
    /// timeout. SIGCONT's default disposition is "continue", so raising it in a
    /// running process is harmless: it is delivered, our handler sets the flag,
    /// and execution carries on.
    fn raise_sigcont() {
        signal_hook::low_level::raise(signal_hook::consts::SIGCONT)
            .expect("raising SIGCONT to self should succeed");
    }

    // traceability: untraced - the flag path, end to end, through a real signal
    #[test]
    fn a_real_sigcont_is_observed_as_a_resume() {
        let job_control = JobControl::register().expect("registering handlers should succeed");
        assert_eq!(
            job_control.take(),
            JobControlAction::None,
            "nothing is pending before any signal arrives"
        );

        raise_sigcont();

        assert_eq!(
            job_control.take(),
            JobControlAction::Resume,
            "the handler set the flag and the loop observes it as a resume"
        );
    }

    // traceability: untraced - control: the flag is consumed, not sticky
    #[test]
    fn a_resume_is_reported_once_and_then_cleared() {
        let job_control = JobControl::register().expect("registering handlers should succeed");
        raise_sigcont();

        assert_eq!(job_control.take(), JobControlAction::Resume);
        assert_eq!(
            job_control.take(),
            JobControlAction::None,
            "a sticky flag would repaint in full on every tick forever, which is \
             the #170 cost regression wearing a different hat"
        );
    }

    // traceability: untraced - control: a spurious resume is harmless
    #[test]
    fn a_sigcont_with_no_preceding_stop_still_reports_a_resume() {
        // A shell sends SIGCONT to a process group on `fg` even for members that
        // were never stopped, and a user can send one by hand. The action is a
        // full repaint, which costs one frame and is always safe -- the
        // alternative, trying to tell a "real" resume from a spurious one, would
        // mean keeping state that the stop path cannot reliably set.
        let job_control = JobControl::register().expect("registering handlers should succeed");
        raise_sigcont();
        assert_eq!(job_control.take(), JobControlAction::Resume);
    }

    // traceability: untraced - control: several signals coalesce into one action
    #[test]
    fn three_resumes_between_ticks_are_one_repaint() {
        let job_control = JobControl::register().expect("registering handlers should succeed");
        raise_sigcont();
        raise_sigcont();
        raise_sigcont();

        assert_eq!(job_control.take(), JobControlAction::Resume);
        assert_eq!(
            job_control.take(),
            JobControlAction::None,
            "an AtomicBool coalesces: three signals between two ticks are one \
             repaint, not three"
        );
    }
}
