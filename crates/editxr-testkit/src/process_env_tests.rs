//! Tests for [`crate::ProcessEnvLock`] (R1..R5, `test-env-lock-shared1`, #1318).

use std::ffi::OsString;
use std::fs;
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Duration;

use crate::process_env::ProcessEnvLock;
use crate::test_tmp::temp_dir;

struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    fn new(label: &str) -> Self {
        let dir = temp_dir().join(format!(
            "pel-{label}-{}-{:?}",
            std::process::id(),
            thread::current().id()
        ));
        fs::create_dir_all(&dir).expect("create scratch dir");
        Self { path: dir }
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn canonical_cwd() -> PathBuf {
    fs::canonicalize(std::env::current_dir().expect("current_dir")).expect("canonical cwd")
}

// traceability: untraced - ProcessEnvLock R1/R4 concurrent PATH serialisation (test-env-lock-shared1); no features.yaml row owns test lock hygiene.
// mutant: lock a fresh per-call `Mutex::new(())` instead of the shared `PROCESS_ENV_MUTEX` in `ProcessEnvLock::acquire`.
#[test]
fn pel_01_serializes_concurrent_path_mutators_across_threads() {
    // Capture baseline under the lock so no peer test is mid-edit.
    let original_path = {
        let _baseline = ProcessEnvLock::acquire();
        std::env::var_os("PATH")
    };

    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();
    for (idx, sentinel) in ["editxr-testkit-pel-thread-a", "editxr-testkit-pel-thread-b"]
        .into_iter()
        .enumerate()
    {
        let start = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            start.wait();
            let mut lock = ProcessEnvLock::acquire();
            lock.set_var("PATH", sentinel);
            thread::sleep(Duration::from_millis(50));
            let observed = std::env::var("PATH").expect("PATH must remain set while held");
            (idx, sentinel, observed)
        }));
    }

    for handle in handles {
        let (idx, expected, observed) = handle.join().expect("worker thread must not panic");
        assert_eq!(
            observed, expected,
            "thread {idx} observed another holder's PATH"
        );
    }

    let _check = ProcessEnvLock::acquire();
    assert_eq!(
        std::env::var_os("PATH"),
        original_path,
        "PATH must be restored after both holders drop"
    );
}

// traceability: untraced - ProcessEnvLock R2/R3 restore of present/absent vars and cwd across single and repeated edits (test-env-lock-shared1).
// mutant: skip restoring `saved_vars` and `saved_cwd` in `ProcessEnvLock::drop`.
#[test]
fn pel_02_restores_present_and_absent_vars_and_cwd_on_drop() {
    let dir_a = ScratchDir::new("cwd-a");
    let dir_b = ScratchDir::new("cwd-b");
    let missing_dir = dir_a.path.join("does-not-exist");
    let absent_var = "EDITXR_TESTKIT_PEL_ABSENT_VAR";
    let remove_var = "EDITXR_TESTKIT_PEL_REMOVE_VAR";

    let (original_path, original_cwd) = {
        let mut setup = ProcessEnvLock::acquire();
        assert!(
            std::env::var_os(absent_var).is_none(),
            "test sentinel var must start absent"
        );
        // Also seed a variable to exercise removing an already-present var in a nested scope:
        // first establish the outer state with `setup`, then test drop-restoration below.
        setup.remove_var(remove_var);
        (std::env::var_os("PATH"), canonical_cwd())
    };

    // Exercise: (a) absent var set once and twice, (b) absent var removed,
    // (c) present PATH set twice and removed, (d) cwd changed twice plus a failing cwd call.
    {
        let mut lock = ProcessEnvLock::acquire();

        // Initially absent -> set twice -> must be removed on drop (first-change snapshot is None).
        lock.set_var(absent_var, "first");
        assert_eq!(std::env::var_os(absent_var), Some(OsString::from("first")));
        lock.set_var(absent_var, "second");
        assert_eq!(std::env::var_os(absent_var), Some(OsString::from("second")));

        // Initially absent -> remove_var is a safe no-op that stays absent on drop.
        lock.remove_var(remove_var);
        assert!(std::env::var_os(remove_var).is_none());

        // Initially present -> set twice then remove -> must restore original PATH on drop.
        lock.set_var("PATH", "first-override");
        lock.set_var("PATH", "second-override");
        lock.remove_var("PATH");
        assert!(std::env::var_os("PATH").is_none());

        // Failing cwd change before any success must return Err and leave cwd unchanged.
        assert!(
            lock.set_current_dir(&missing_dir).is_err(),
            "nonexistent dir must fail"
        );
        assert_eq!(canonical_cwd(), original_cwd);

        // Two successful cwd changes -> must restore original cwd, not `dir_a`.
        lock.set_current_dir(&dir_a.path).expect("chdir dir_a");
        assert_eq!(
            canonical_cwd(),
            fs::canonicalize(&dir_a.path).expect("canon dir_a")
        );
        lock.set_current_dir(&dir_b.path).expect("chdir dir_b");
        assert_eq!(
            canonical_cwd(),
            fs::canonicalize(&dir_b.path).expect("canon dir_b")
        );
    }

    let verify = ProcessEnvLock::acquire();
    assert_eq!(std::env::var_os("PATH"), original_path);
    assert_eq!(std::env::var_os(absent_var), None);
    assert_eq!(std::env::var_os(remove_var), None);
    assert_eq!(canonical_cwd(), original_cwd);
    drop(verify);

    // Also verify `remove_var` as the first operation on an already-present variable.
    {
        let mut lock = ProcessEnvLock::acquire();
        lock.remove_var("PATH");
        assert!(std::env::var_os("PATH").is_none());
    }
    let _verify_remove = ProcessEnvLock::acquire();
    assert_eq!(
        std::env::var_os("PATH"),
        original_path,
        "remove_var as first edit must still restore original PATH"
    );
}

// traceability: untraced - ProcessEnvLock R2/R3 first-change snapshot preserves pre-existing value across repeated edits (test-env-lock-shared1).
// mutant: overwrite an existing `saved_vars` entry on the second `set_var` instead of recording only on first change.
#[test]
fn pel_03_repeated_edits_keep_first_recorded_value() {
    let key = "EDITXR_TESTKIT_PEL_REPEAT_VAR";
    let before_path = {
        let _baseline = ProcessEnvLock::acquire();
        assert!(std::env::var_os(key).is_none());
        std::env::var_os("PATH")
    };

    {
        let mut lock = ProcessEnvLock::acquire();
        lock.set_var("PATH", "step-1");
        lock.set_var("PATH", "step-2");
        assert_eq!(std::env::var_os("PATH"), Some(OsString::from("step-2")));
        lock.set_var(key, "ephemeral-1");
        lock.set_var(key, "ephemeral-2");
        assert_eq!(std::env::var_os(key), Some(OsString::from("ephemeral-2")));
    }

    let _verify = ProcessEnvLock::acquire();
    assert_eq!(
        std::env::var_os("PATH"),
        before_path,
        "second set_var must not overwrite the original pre-guard PATH"
    );
    assert_eq!(
        std::env::var_os(key),
        None,
        "second set_var must not overwrite the original None snapshot"
    );
}

// traceability: untraced - ProcessEnvLock R1/R3/R5 poison recovery and unwind restoration of PATH and cwd (test-env-lock-shared1).
// mutant: call `PROCESS_ENV_MUTEX.lock().unwrap()` instead of ignoring poisoning in `ProcessEnvLock::acquire`.
#[test]
fn pel_04_panic_restores_path_and_cwd_and_recovers_from_poison() {
    let dir = ScratchDir::new("panic-cwd");
    let absent_var = "EDITXR_TESTKIT_PEL_PANIC_VAR";
    let (original_path, original_cwd) = {
        let _baseline = ProcessEnvLock::acquire();
        assert!(std::env::var_os(absent_var).is_none());
        (std::env::var_os("PATH"), canonical_cwd())
    };

    let target_dir = dir.path.clone();
    let panicked = thread::spawn(move || {
        let mut lock = ProcessEnvLock::acquire();
        lock.set_var("PATH", "panicking-holder-path");
        lock.set_var(absent_var, "must-not-survive-panic");
        lock.set_current_dir(&target_dir)
            .expect("chdir into scratch dir");
        panic!("intentional panic while holding ProcessEnvLock");
    })
    .join();
    assert!(panicked.is_err(), "holder thread must have panicked");

    // Must recover cleanly from the poisoned mutex and observe restored state.
    let _recovered = ProcessEnvLock::acquire();
    assert_eq!(
        std::env::var_os("PATH"),
        original_path,
        "PATH must be restored after panic unwind"
    );
    assert_eq!(
        std::env::var_os(absent_var),
        None,
        "initially absent var must be removed after panic unwind"
    );
    assert_eq!(
        canonical_cwd(),
        original_cwd,
        "cwd must be restored after panic unwind"
    );
}

// traceability: untraced - ProcessEnvLock PEV-P3-01 (#1318): restoring a recorded absent key with an invalid name must not panic in `drop`.
// mutant: PEV-P3-01 remove the `is_valid_env_key` skip in `ProcessEnvLock::drop`, so an absent key named "", "A=B" or "A\0B" is passed to `std::env::remove_var`.
#[test]
fn pel_05_restore_skips_absent_key_with_invalid_name_without_panic() {
    let sibling = "EDITXR_TESTKIT_PEL_INVALID_SIBLING_VAR";
    for bad in ["PEL=BAD", "", "PEL\0BAD"] {
        let mut lock = ProcessEnvLock::acquire();
        assert!(
            std::env::var_os(sibling).is_none(),
            "sibling sentinel must start absent"
        );
        lock.set_var(sibling, "sibling-value");
        // `std` rejects the name by panicking, after the guard recorded it as absent.
        let rejected = panic::catch_unwind(AssertUnwindSafe(|| lock.set_var(bad, "value")));
        assert!(rejected.is_err(), "std must reject the name {bad:?}");

        let dropped = panic::catch_unwind(AssertUnwindSafe(move || drop(lock)));
        assert!(
            dropped.is_ok(),
            "drop must not panic restoring the absent key {bad:?}"
        );

        let verify = ProcessEnvLock::acquire();
        assert_eq!(
            std::env::var_os(sibling),
            None,
            "valid sibling key must still be restored when {bad:?} was recorded"
        );
        drop(verify);
    }
}
