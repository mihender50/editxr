//! Polling watcher tests (F-013; ADR-390-001 degrade-to-poll fallback).

use std::fs;
use std::thread;
use std::time::Duration;

use editxr_core::command::FsEvent;

use super::testutil::ScratchDir;
use super::watch::{PollingWatcher, Watcher};

/// An interval of zero: every poll stats. Tests that care about rate
/// limiting set a real interval.
fn watcher() -> PollingWatcher {
    PollingWatcher::new(Duration::ZERO)
}

// traceability: F-013 - a poll with no disk change reports nothing (Clean reload; paired negative for every positive below)
#[test]
fn polling_watcher_is_silent_without_change() {
    let dir = ScratchDir::new("silent");
    let p = dir.write("a.md", b"# Title\n");
    let mut w = watcher();
    w.track(&p);
    assert_eq!(w.poll(), Vec::<FsEvent>::new());
    assert_eq!(w.poll(), Vec::<FsEvent>::new());
}

// traceability: F-013 - an external write on a tracked file reports Modified once (External write on clean buffer)
#[test]
fn polling_watcher_reports_modified_after_external_write() {
    let dir = ScratchDir::new("modified");
    let p = dir.write("a.md", b"# Title\n");
    let mut w = watcher();
    w.track(&p);
    // mtime resolution differs per filesystem; make the change unmissable.
    thread::sleep(Duration::from_millis(20));
    fs::write(&p, b"# Title\n\nexternal\n").expect("external write");
    assert_eq!(w.poll(), vec![FsEvent::Modified(p.clone())]);
    // The fingerprint was consumed: the same state reports nothing again.
    assert_eq!(w.poll(), Vec::<FsEvent>::new());
}

// traceability: F-013 - a watched file that disappears reports Removed (Delete/recreate)
#[test]
fn polling_watcher_reports_removed_when_file_disappears() {
    let dir = ScratchDir::new("removed");
    let p = dir.write("a.md", b"# Title\n");
    let mut w = watcher();
    w.track(&p);
    fs::remove_file(&p).expect("delete");
    assert_eq!(w.poll(), vec![FsEvent::Removed(p.clone())]);
    // Absence is the new known state: no duplicate Removed.
    assert_eq!(w.poll(), Vec::<FsEvent>::new());
}

// traceability: F-013 - delete-then-recreate reports Modified, not silence (Delete/recreate)
#[test]
fn polling_watcher_reports_recreate_as_modified() {
    let dir = ScratchDir::new("recreate");
    let p = dir.write("a.md", b"# Title\n");
    let mut w = watcher();
    w.track(&p);
    fs::remove_file(&p).expect("delete");
    assert_eq!(w.poll(), vec![FsEvent::Removed(p.clone())]);
    thread::sleep(Duration::from_millis(20));
    fs::write(&p, b"# Title\n\nrecreated\n").expect("recreate");
    assert_eq!(w.poll(), vec![FsEvent::Modified(p.clone())]);
}

// traceability: F-013 - a poll inside the interval is free and notices nothing (Duplicate watcher events)
#[test]
fn polling_watcher_rate_limits_polls_to_the_interval() {
    let dir = ScratchDir::new("interval");
    let p = dir.write("a.md", b"# Title\n");
    let mut w = PollingWatcher::new(Duration::from_secs(3600));
    w.track(&p);
    fs::write(&p, b"# Title\n\nchanged\n").expect("external write");
    assert_eq!(
        w.poll(),
        Vec::<FsEvent>::new(),
        "a poll before the interval must not stat"
    );
}

// traceability: F-013 - an untracked path produces no events (Clean reload; paired negative)
#[test]
fn polling_watcher_ignores_untracked_paths() {
    let dir = ScratchDir::new("untracked");
    let p = dir.write("a.md", b"# Title\n");
    let mut w = watcher();
    fs::write(&p, b"# Title\n\nchanged\n").expect("external write");
    assert_eq!(w.poll(), Vec::<FsEvent>::new());
}

/// Restores a directory's mode on drop so the scratch dir can be cleaned up
/// even when an assertion fails.
#[cfg(unix)]
struct ModeGuard(std::path::PathBuf);

#[cfg(unix)]
impl ModeGuard {
    fn deny(dir: &std::path::Path) -> Self {
        Self::set(dir, 0o000);
        Self(dir.to_path_buf())
    }

    fn set(dir: &std::path::Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(mode)).expect("chmod");
    }

    fn restore(&self) {
        Self::set(&self.0, 0o755);
    }
}

#[cfg(unix)]
impl Drop for ModeGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

/// A tracked file inside a subdirectory, plus the watcher tracking it.
#[cfg(unix)]
fn tracked_in_subdir(
    label: &str,
) -> (
    ScratchDir,
    std::path::PathBuf,
    std::path::PathBuf,
    PollingWatcher,
) {
    let dir = ScratchDir::new(label);
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).expect("mkdir");
    let p = sub.join("a.md");
    fs::write(&p, b"# Title\n").expect("write");
    let mut w = watcher();
    w.track(&p);
    (dir, sub, p, w)
}

/// True when mode 000 does not deny (running as root); prints the reason.
#[cfg(unix)]
fn permission_not_enforced(p: &std::path::Path) -> bool {
    if fs::metadata(p).is_ok() {
        eprintln!("skipping: mode 000 does not deny access (running as root)");
        return true;
    }
    false
}

// traceability: untraced - R6-WATCH-01 - a non-NotFound stat error emits no event (permission error is not a deletion)
#[cfg(unix)]
#[test]
fn polling_watcher_ignores_permission_error_on_tracked_path() {
    let (_dir, sub, p, mut w) = tracked_in_subdir("perm-ignored");
    let guard = ModeGuard::deny(&sub);
    if permission_not_enforced(&p) {
        return;
    }
    assert_eq!(w.poll(), Vec::<FsEvent>::new());
    assert_eq!(w.poll(), Vec::<FsEvent>::new());
    drop(guard);
}

// traceability: untraced - R6-WATCH-02 - unknown keeps the last fingerprint, so restored-and-unchanged is silent
#[cfg(unix)]
#[test]
fn polling_watcher_keeps_fingerprint_across_unknown_poll() {
    let (_dir, sub, p, mut w) = tracked_in_subdir("perm-keeps");
    let guard = ModeGuard::deny(&sub);
    if permission_not_enforced(&p) {
        return;
    }
    assert_eq!(w.poll(), Vec::<FsEvent>::new());
    guard.restore();
    assert_eq!(w.poll(), Vec::<FsEvent>::new());
    drop(guard);
}

// traceability: untraced - R6-WATCH-03 - not-found on a present tracked path still reports Removed once
#[test]
fn polling_watcher_still_reports_removed_on_not_found() {
    let dir = ScratchDir::new("nf-removed");
    let p = dir.write("a.md", b"# Title\n");
    let mut w = watcher();
    w.track(&p);
    fs::remove_file(&p).expect("delete");
    assert_eq!(w.poll(), vec![FsEvent::Removed(p.clone())]);
    assert_eq!(w.poll(), Vec::<FsEvent>::new());
}

// traceability: untraced - R6-WATCH-04 - a changed mtime or length still reports Modified
#[test]
fn polling_watcher_still_reports_modified_after_write() {
    let dir = ScratchDir::new("nf-modified");
    let p = dir.write("a.md", b"# Title\n");
    let mut w = watcher();
    w.track(&p);
    thread::sleep(Duration::from_millis(20));
    fs::write(&p, b"# Title\n\nmore\n").expect("write");
    assert_eq!(w.poll(), vec![FsEvent::Modified(p.clone())]);
    assert_eq!(w.poll(), Vec::<FsEvent>::new());
}

// traceability: untraced - R6-WATCH-05 - a tracked path that becomes a directory is absent (Removed)
#[test]
fn polling_watcher_treats_directory_replacement_as_absent() {
    let dir = ScratchDir::new("nf-dir");
    let p = dir.write("a.md", b"# Title\n");
    let mut w = watcher();
    w.track(&p);
    fs::remove_file(&p).expect("delete");
    fs::create_dir(&p).expect("mkdir");
    assert_eq!(w.poll(), vec![FsEvent::Removed(p.clone())]);
}

// traceability: untraced - R6-WATCH-02 - re-tracking while the state is unknown keeps the prior fingerprint
#[cfg(unix)]
#[test]
fn polling_watcher_retrack_during_unknown_keeps_prior_fingerprint() {
    let (_dir, sub, p, mut w) = tracked_in_subdir("perm-retrack");
    let guard = ModeGuard::deny(&sub);
    if permission_not_enforced(&p) {
        return;
    }
    w.track(&p);
    guard.restore();
    assert_eq!(w.poll(), Vec::<FsEvent>::new());
    drop(guard);
}

// traceability: untraced - R6-WATCH-01 - a parent replaced by a regular file (ENOTDIR) is a definite removal
#[test]
fn polling_watcher_reports_removed_when_parent_becomes_a_file() {
    let dir = ScratchDir::new("enotdir");
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).expect("mkdir");
    let p = sub.join("a.md");
    fs::write(&p, b"# Title\n").expect("write");
    let mut w = watcher();
    w.track(&p);
    fs::remove_file(&p).expect("delete");
    fs::remove_dir(&sub).expect("rmdir");
    fs::write(&sub, b"now a file").expect("replace parent");
    assert_eq!(w.poll(), vec![FsEvent::Removed(p.clone())]);
    assert_eq!(w.poll(), Vec::<FsEvent>::new());
}

// traceability: untraced - R6-WATCH-02 - a genuine deletion after the unknown state clears is reported once
#[cfg(unix)]
#[test]
fn polling_watcher_reports_removed_after_unknown_clears() {
    let (_dir, sub, p, mut w) = tracked_in_subdir("perm-then-delete");
    let guard = ModeGuard::deny(&sub);
    if permission_not_enforced(&p) {
        return;
    }
    assert_eq!(w.poll(), Vec::<FsEvent>::new());
    guard.restore();
    fs::remove_file(&p).expect("delete");
    assert_eq!(w.poll(), vec![FsEvent::Removed(p.clone())]);
    assert_eq!(w.poll(), Vec::<FsEvent>::new());
    drop(guard);
}
