//! Process-wide lock and restoring guard for tests that mutate environment
//! variables or the current working directory (`test-env-lock-shared1`, #1318).
//!
//! # Known limit
//!
//! The lock serialises only the tests that hold it. A test that does not hold
//! it and spawns `git` (or any other subprocess that inspects `PATH` or cwd)
//! can still observe another holder's `PATH` or working directory. Closing
//! that gap requires solo test processes and is a separate decision.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// One process-wide mutex shared by every [`ProcessEnvLock`] holder in the
/// test binary.
static PROCESS_ENV_MUTEX: Mutex<()> = Mutex::new(());

/// RAII guard that serialises tests mutating process-global environment
/// variables or the current working directory, and restores every recorded
/// change on drop — including while unwinding from a panic.
///
/// # Known limit
///
/// The lock serialises only the tests that hold it. A test that does not hold
/// it and spawns `git` can still see another holder's `PATH`. Closing that
/// needs solo runs and is a separate decision.
#[derive(Debug)]
pub struct ProcessEnvLock {
    /// Prior values (or `None` when initially absent) captured on first edit.
    saved_vars: Vec<(OsString, Option<OsString>)>,
    /// Prior working directory captured before the first successful cwd change.
    saved_cwd: Option<PathBuf>,
    /// Held until after `Drop::drop` finishes restoring env vars and cwd
    /// (Rust runs `Drop::drop` before dropping struct fields).
    _guard: MutexGuard<'static, ()>,
}

impl ProcessEnvLock {
    /// Acquires the process-wide environment lock, blocking until any current
    /// holder drops.
    ///
    /// Poisoning from an earlier panicking holder is ignored so one failing
    /// test cannot cascade poison failures across every subsequent test.
    #[must_use]
    pub fn acquire() -> Self {
        let guard = PROCESS_ENV_MUTEX
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Self {
            saved_vars: Vec::new(),
            saved_cwd: None,
            _guard: guard,
        }
    }

    /// Sets environment variable `key` to `value`, recording its prior value
    /// (or absence) the first time this guard touches `key`.
    pub fn set_var(&mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) {
        let key = key.as_ref();
        self.record_var_once(key);
        std::env::set_var(key, value);
    }

    /// Removes environment variable `key`, recording its prior value (or
    /// absence) the first time this guard touches `key`.
    pub fn remove_var(&mut self, key: impl AsRef<OsStr>) {
        let key = key.as_ref();
        self.record_var_once(key);
        std::env::remove_var(key);
    }

    /// Changes the process working directory to `path`, recording the prior
    /// working directory on the first successful change.
    ///
    /// # Errors
    ///
    /// Returns any I/O error from querying the current working directory or
    /// calling [`std::env::set_current_dir`]. When changing directory fails,
    /// no prior working directory is recorded.
    pub fn set_current_dir(&mut self, path: impl AsRef<Path>) -> io::Result<()> {
        let prior = if self.saved_cwd.is_none() {
            Some(std::env::current_dir()?)
        } else {
            None
        };
        std::env::set_current_dir(path.as_ref())?;
        if let Some(original) = prior {
            self.saved_cwd = Some(original);
        }
        Ok(())
    }

    fn record_var_once(&mut self, key: &OsStr) {
        // One entry per distinct key mutated by this guard; drained on drop
        // (`saved_vars.clear()` equivalent via `drain(..)`), so size is
        // bounded to the keys one test edits.
        if !self.saved_vars.iter().any(|(saved, _)| saved == key) {
            self.saved_vars
                .push((key.to_os_string(), std::env::var_os(key)));
        }
    }
}

/// Whether `std::env::set_var` and `std::env::remove_var` accept `key`
/// without panicking: it is not empty and holds no `=` and no NUL.
fn is_valid_env_key(key: &OsStr) -> bool {
    !key.is_empty() && !key.to_string_lossy().contains(['=', '\0'])
}

impl Drop for ProcessEnvLock {
    fn drop(&mut self) {
        // Restore while `_guard` is still held so no waiting thread observes
        // half-restored state. Never panic inside `Drop` during an unwind.
        for (key, previous) in self.saved_vars.drain(..).rev() {
            // `std::env::{set_var, remove_var}` panic on an empty name or one
            // holding `=` or NUL. Such a key can be recorded (as absent) when
            // the edit that named it panicked, so skip it: it was never set,
            // and a panic here while unwinding would abort the test binary.
            if !is_valid_env_key(&key) {
                continue;
            }
            match previous {
                Some(value) => std::env::set_var(&key, value),
                None => std::env::remove_var(&key),
            }
        }
        if let Some(dir) = self.saved_cwd.take() {
            let _ = std::env::set_current_dir(dir);
        }
    }
}
