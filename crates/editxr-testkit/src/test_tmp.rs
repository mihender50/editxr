//! The per-run root every test temp dir lives under (TMPDIR-CLEAN1, #253).
//!
//! Tests used to make their dirs straight in the process temp dir. A passing
//! run left them behind and thousands piled up. Now each test process makes one
//! root, `<temp dir>/etr-<pid>`, and every test dir is a child of it.
//!
//! This file is shared by path. `editxr-testkit` owns it. Crates that do not
//! dev-depend on the testkit include it as `#[cfg(test)] mod test_tmp;` with a
//! `#[path]` attribute. Integration tests do the same. Each test binary gets
//! its own copy and so its own root.
//!
//! The root is removed after the process exits, passed or failed. Rust has no
//! at-exit hook for tests, and `unsafe` is forbidden here, so a small detached
//! `sh` watches the pid and then runs `rm -rf`. It also fires if the process is
//! aborted. It does not fire if the whole process group is killed. On targets
//! without `/bin/sh` the root is created and not reaped.
//!
//! Set `EDITXR_KEEP_TEST_TMP=1` to keep the root. Its path is printed to
//! stderr when it is made.

// Some test binaries only use it inside `cfg(unix)` modules.
#![allow(dead_code)]

use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;

/// Opt-in switch that keeps the per-run root and prints its path.
const KEEP_VAR: &str = "EDITXR_KEEP_TEST_TMP";

static ROOT: OnceLock<PathBuf> = OnceLock::new();

/// The per-run root. Use it in place of `std::env::temp_dir()` in tests.
pub(crate) fn temp_dir() -> PathBuf {
    ROOT.get_or_init(make_root).clone()
}

fn keep_requested() -> bool {
    std::env::var_os(KEEP_VAR).is_some_and(|value| value == "1")
}

fn make_root() -> PathBuf {
    let root = std::env::temp_dir().join(format!("etr-{}", std::process::id()));
    std::fs::create_dir_all(&root).expect("create per-run test temp root");
    if keep_requested() {
        // Written to the real stderr handle: the test harness captures only
        // `eprintln!`, and this line must reach the person running the tests.
        let _ = writeln!(
            std::io::stderr(),
            "{KEEP_VAR}=1: keeping test temp root {}",
            root.display()
        );
    } else {
        reap_after_exit(&root);
    }
    root
}

/// Hands `root` to a detached shell that removes it once this process is gone.
///
/// The shell forks its watcher into the background and exits at once, so the
/// test process is left with no child. All three stdio handles go to the null
/// device, so no pipe of the caller (cargo, a wrapper) is held open by it.
#[cfg(unix)]
fn reap_after_exit(root: &std::path::Path) {
    use std::process::{Command, Stdio};

    const WATCHER: &str = "( while kill -0 \"$1\" 2>/dev/null; do /bin/sleep 0.05; done; \
         /bin/rm -rf \"$2\" ) </dev/null >/dev/null 2>&1 &";
    let spawned = Command::new("/bin/sh")
        .args(["-c", WATCHER, "etr-reaper"])
        .arg(std::process::id().to_string())
        .arg(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if !spawned.is_ok_and(|status| status.success()) {
        let _ = writeln!(
            std::io::stderr(),
            "test temp root {} will not be removed at exit: /bin/sh watcher did not start",
            root.display()
        );
    }
}

#[cfg(not(unix))]
fn reap_after_exit(_root: &std::path::Path) {}
