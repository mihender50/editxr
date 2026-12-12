//! PSA-01..04 (#669): the store's checked read validates the descriptor it reads from.
//!
//! This secures the bytes `read_verified` returns. It does not secure an external consumer that
//! opens the pathname, and it does not detect in-place mutation of the same inode.
#![cfg(unix)]
#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use editxr_fs::html_preview::{
    PreviewStore, PreviewStoreError, PreviewTarget, ReadStage, MAX_PREVIEW_ARTIFACTS,
    MAX_PREVIEW_ARTIFACT_BYTES,
};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let p = crate::test_tmp::temp_dir().join(format!(
            "psa-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
    fn store(&self) -> PreviewStore {
        PreviewStore::with_temp_root(self.0.clone())
    }
    /// Renames the owned artifact aside (kept alive, so its inode cannot be reused) and installs
    /// `FOREIGN FILE` at its pathname. Returns the renamed original.
    fn replace_with_foreign_file(&self, target: &PreviewTarget) -> PathBuf {
        let original = self.0.join("original-artifact");
        fs::rename(target.path(), &original).unwrap();
        fs::write(target.path(), b"FOREIGN FILE").unwrap();
        original
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn unsafe_reason<T: std::fmt::Debug>(result: Result<T, PreviewStoreError>, reason: &str) {
    match result {
        Err(PreviewStoreError::Unsafe(actual)) => assert_eq!(actual, reason),
        other => panic!("expected named Unsafe({reason}), got {other:?}"),
    }
}

/// The pre-slice consumer pattern, kept only as a disclosed test adapter around the predecessor's
/// real `verify` API: a pathname check followed by a fresh pathname read.
fn verify_then_path_read(
    store: &PreviewStore,
    target: &PreviewTarget,
    between: impl FnOnce(),
) -> Result<Vec<u8>, PreviewStoreError> {
    store.verify(target)?;
    between();
    Ok(fs::read(target.path()).unwrap())
}

// traceability: untraced - PSA baseline: verify followed by a pathname read can read a replacement (EX-669)
// mutant: none (a disclosed adapter reproducing the defect this slice addresses, not a claim about read_verified)
#[test]
fn psa_00_baseline_verify_then_path_read_returns_foreign_bytes() {
    let f = Fixture::new();
    let mut s = f.store();
    let t = s.publish(1, b"owned original").unwrap();
    let got = verify_then_path_read(&s, &t, || {
        f.replace_with_foreign_file(&t);
    })
    .unwrap();
    assert_eq!(
        got, b"FOREIGN FILE",
        "the baseline pattern reads the replacement"
    );
}

// traceability: untraced - PSA-01 ordinary, empty and repeated reads return exact bytes (EX-669)
// mutant: reopen the pathname after validation; validate by path instead of the descriptor
#[test]
fn psa_01_positive_controls_return_exact_bytes_repeatedly() {
    let f = Fixture::new();
    let mut s = f.store();
    let a = s.publish(1, b"alpha bytes").unwrap();
    let empty = s.publish(2, b"").unwrap();
    let b = s
        .publish(3, b"second artifact, longer than the first")
        .unwrap();
    for _ in 0..3 {
        assert_eq!(s.read_verified(&a).unwrap(), b"alpha bytes");
        assert_eq!(s.read_verified(&empty).unwrap(), b"");
        assert_eq!(
            s.read_verified(&b).unwrap(),
            b"second artifact, longer than the first"
        );
        assert_eq!(s.read_verified(&a).unwrap(), b"alpha bytes");
    }
    assert_eq!(s.artifact_count(), 3);
}

// traceability: untraced - PSA-01 the read is bounded by the recorded allocation, not the current file length (EX-669)
// mutant: read to end of file instead of the recorded size
#[test]
fn psa_01_read_is_bounded_by_the_recorded_artifact_size() {
    use std::io::Write;
    let f = Fixture::new();
    let mut s = f.store();
    let t = s.publish(1, b"recorded bytes").unwrap();
    // Same-inode growth is out of scope for detection; the bound must still hold.
    fs::set_permissions(t.path(), fs::Permissions::from_mode(0o600)).unwrap();
    let mut file = fs::OpenOptions::new().append(true).open(t.path()).unwrap();
    file.write_all(&vec![b'x'; 4 * 1024 * 1024]).unwrap();
    drop(file);
    let got = s.read_verified(&t).unwrap();
    assert_eq!(got, b"recorded bytes");
    assert!(got.len() <= MAX_PREVIEW_ARTIFACT_BYTES);
    assert_eq!(s.total_bytes(), b"recorded bytes".len());
}

// traceability: untraced - PSA-01 a truncated owned object is refused, not returned short (EX-669)
// mutant: return the short read as success
#[test]
fn psa_01_truncated_artifact_is_refused() {
    let f = Fixture::new();
    let mut s = f.store();
    let t = s.publish(1, b"recorded bytes").unwrap();
    fs::set_permissions(t.path(), fs::Permissions::from_mode(0o600)).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(t.path())
        .unwrap()
        .set_len(3)
        .unwrap();
    unsafe_reason(s.read_verified(&t), "artifact was truncated");
}

// traceability: untraced - PSA-02 completed regular-file substitution is refused before any foreign byte (EX-669)
// mutant: bypass descriptor identity validation
#[test]
fn psa_02_completed_foreign_file_is_refused_and_untouched() {
    let f = Fixture::new();
    let mut s = f.store();
    let t = s.publish(1, b"owned").unwrap();
    let (count, bytes) = (s.artifact_count(), s.total_bytes());
    let original = f.replace_with_foreign_file(&t);
    unsafe_reason(s.read_verified(&t), "artifact was replaced");
    assert_eq!(fs::read(t.path()).unwrap(), b"FOREIGN FILE");
    assert_eq!(fs::read(original).unwrap(), b"owned");
    assert_eq!((s.artifact_count(), s.total_bytes()), (count, bytes));
}

// traceability: untraced - PSA-02 completed symlink substitution keeps the predecessor's refusal class (EX-669)
// mutant: bypass descriptor identity validation
#[test]
fn psa_02_completed_symlink_is_refused_and_target_untouched() {
    let f = Fixture::new();
    let mut s = f.store();
    let t = s.publish(1, b"owned").unwrap();
    let foreign = f.0.join("foreign-target");
    fs::write(&foreign, b"FOREIGN TARGET").unwrap();
    let original = f.0.join("original-artifact");
    fs::rename(t.path(), &original).unwrap();
    std::os::unix::fs::symlink(&foreign, t.path()).unwrap();
    unsafe_reason(s.read_verified(&t), "artifact is not a regular file");
    assert_eq!(fs::read(&foreign).unwrap(), b"FOREIGN TARGET");
    assert_eq!(fs::read_link(t.path()).unwrap(), foreign);
    assert_eq!(fs::read(original).unwrap(), b"owned");
    assert_eq!(s.artifact_count(), 1);
}

// traceability: untraced - PSA-02 a replaced private directory stays refused (EX-669)
// mutant: skip the directory check before the read
#[test]
fn psa_02_replaced_directory_stays_refused() {
    let f = Fixture::new();
    let mut s = f.store();
    let t = s.publish(1, b"owned").unwrap();
    let original = f.0.join("original-directory");
    fs::rename(s.dir().unwrap(), &original).unwrap();
    fs::create_dir(s.dir().unwrap()).unwrap();
    unsafe_reason(s.read_verified(&t), "private directory was replaced");
    assert!(original.exists());
}

// traceability: untraced - PSA-02 a target this store does not own is refused (EX-669)
// mutant: read an unowned target
#[test]
fn psa_02_unowned_target_is_not_owned() {
    let f = Fixture::new();
    let mut s = f.store();
    let mut other = f.store();
    let foreign = other.publish(1, b"someone else").unwrap();
    let _own = s.publish(1, b"mine").unwrap();
    assert_eq!(s.read_verified(&foreign), Err(PreviewStoreError::NotOwned));
}

// traceability: untraced - PSA-03 replacement after the pathname checks and before the open is refused (EX-669)
// mutant: validate by path instead of fstat on the descriptor; skip descriptor identity validation
#[test]
fn psa_03_replacement_before_open_cannot_pass_the_pathname_checks_alone() {
    let f = Fixture::new();
    let mut s = f.store();
    let t = s.publish(1, b"owned original").unwrap();
    let mut done = false;
    let result = s.read_verified_interposed(&t, &mut |stage| {
        if stage == ReadStage::AfterPathChecks && !done {
            done = true;
            f.replace_with_foreign_file(&t);
        }
    });
    unsafe_reason(result, "artifact was replaced");
    assert_eq!(fs::read(t.path()).unwrap(), b"FOREIGN FILE");
    assert_eq!(
        fs::read(f.0.join("original-artifact")).unwrap(),
        b"owned original"
    );
}

// traceability: untraced - PSA-03 a symlink installed between the checks and the open exposes no foreign byte (EX-669)
// mutant: skip descriptor identity validation
#[test]
fn psa_03_symlink_installed_before_open_is_refused() {
    let f = Fixture::new();
    let mut s = f.store();
    let t = s.publish(1, b"owned original").unwrap();
    let foreign = f.0.join("foreign-target");
    fs::write(&foreign, b"FOREIGN TARGET").unwrap();
    let original = f.0.join("original-artifact");
    let result = s.read_verified_interposed(&t, &mut |stage| {
        if stage == ReadStage::AfterPathChecks {
            fs::rename(t.path(), &original).unwrap();
            std::os::unix::fs::symlink(&foreign, t.path()).unwrap();
        }
    });
    unsafe_reason(result, "artifact was replaced");
    assert_eq!(fs::read(&foreign).unwrap(), b"FOREIGN TARGET");
    assert_eq!(fs::read(original).unwrap(), b"owned original");
}

// traceability: untraced - PSA-02 a final symlink to the retained inode is refused (EX-669)
// mutant: remove O_NOFOLLOW from the artifact open
#[test]
fn psa_03_final_symlink_to_retained_inode_is_refused() {
    let f = Fixture::new();
    let mut s = f.store();
    let t = s.publish(1, b"owned original").unwrap();
    let original = f.0.join("original-artifact");
    let (count, bytes) = (s.artifact_count(), s.total_bytes());
    let mut swapped = false;
    let result = s.read_verified_interposed(&t, &mut |stage| {
        if stage == ReadStage::AfterPathChecks && !swapped {
            swapped = true;
            fs::rename(t.path(), &original).unwrap();
            std::os::unix::fs::symlink(&original, t.path()).unwrap();
        }
    });
    assert!(swapped, "path-check interposition was not reached");
    unsafe_reason(result, "artifact was replaced");
    assert_eq!(fs::read(&original).unwrap(), b"owned original");
    assert_eq!(fs::read_link(t.path()).unwrap(), original);
    assert_eq!((s.artifact_count(), s.total_bytes()), (count, bytes));
}

// traceability: untraced - PSA-02 unrelated open failures retain the I/O error class (EX-669)
// mutant: map every artifact-open error to Unsafe
#[test]
fn psa_02_unrelated_open_failure_remains_io() {
    let f = Fixture::new();
    let mut s = f.store();
    let t = s.publish(1, b"owned").unwrap();
    let mut removed = false;
    let result = s.read_verified_interposed(&t, &mut |stage| {
        if stage == ReadStage::AfterPathChecks && !removed {
            removed = true;
            fs::remove_file(t.path()).unwrap();
        }
    });
    assert!(removed, "open interposition was not reached");
    assert!(matches!(
        result,
        Err(PreviewStoreError::Io {
            action: "opening the artifact",
            ..
        })
    ));
}

// traceability: untraced - PSA-02 replacement FIFOs never block artifact reads (EX-669)
// mutant: remove O_NONBLOCK from the artifact open flags
#[test]
fn psa_02_fifo_replacement_refuses_without_blocking() {
    const CHILD_ENV: &str = "EDITXR_PSA_FIFO_CHILD";
    if std::env::var_os(CHILD_ENV).is_some() {
        let f = Fixture::new();
        let mut s = f.store();
        let t = s.publish(1, b"owned").unwrap();
        let mut replaced = false;
        let result = s.read_verified_interposed(&t, &mut |stage| {
            if stage == ReadStage::AfterPathChecks && !replaced {
                fs::remove_file(t.path()).unwrap();
                let status = Command::new("mkfifo").arg(t.path()).status().unwrap();
                assert!(status.success(), "mkfifo failed: {status}");
                replaced = true;
            }
        });
        assert!(replaced, "path-check interposition was not reached");
        assert!(matches!(result, Err(PreviewStoreError::Unsafe(_))));
        return;
    }

    let mut child = Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("psa_02_fifo_replacement_refuses_without_blocking")
        .arg("--nocapture")
        .env(CHILD_ENV, "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn bounded FIFO probe");
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(status) = child.try_wait().expect("poll FIFO probe") {
            assert!(status.success(), "FIFO probe child failed: {status}");
            return;
        }
        if Instant::now() >= deadline {
            child.kill().expect("kill blocked FIFO probe");
            let _ = child.wait();
            // The child is this test binary, so its fixture lives under its own per-run root.
            let leaked = std::env::temp_dir().join(format!("etr-{}", child.id()));
            let _ = fs::remove_dir_all(leaked);
            panic!("opening a substituted FIFO blocked; O_NONBLOCK was not applied");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

// traceability: untraced - PSA-03 replacement after the open still reads the owned object (EX-669)
// mutant: reopen the path after validation; validate by path instead of fstat on the descriptor
#[test]
fn psa_03_replacement_after_open_or_check_reads_only_the_owned_object() {
    for stage_to_swap in [ReadStage::AfterOpen, ReadStage::AfterDescriptorCheck] {
        let f = Fixture::new();
        let mut s = f.store();
        let t = s.publish(1, b"owned original").unwrap();
        let (count, total) = (s.artifact_count(), s.total_bytes());
        let mut swapped = false;
        let got = s
            .read_verified_interposed(&t, &mut |stage| {
                if stage == stage_to_swap && !swapped {
                    swapped = true;
                    f.replace_with_foreign_file(&t);
                }
            })
            .unwrap();
        assert!(swapped, "{stage_to_swap:?} was never reached");
        assert_eq!(got, b"owned original", "{stage_to_swap:?}");
        assert!(!got.windows(7).any(|w| w == b"FOREIGN"));
        assert_eq!(fs::read(t.path()).unwrap(), b"FOREIGN FILE");
        assert_eq!((s.artifact_count(), s.total_bytes()), (count, total));
    }
}

// traceability: untraced - PSA-04 chmod of the same inode to another owner-readable mode is still accepted (EX-669)
// mutant: add a false mode refusal
#[test]
fn psa_04_same_inode_chmod_is_still_accepted() {
    for mode in [0o600, 0o660, 0o666, 0o444] {
        let f = Fixture::new();
        let mut s = f.store();
        let t = s.publish(1, b"owned original").unwrap();
        fs::set_permissions(t.path(), fs::Permissions::from_mode(mode)).unwrap();
        assert_eq!(s.read_verified(&t).unwrap(), b"owned original", "{mode:o}");
        assert_eq!(s.artifact_count(), 1);
    }
}

// traceability: untraced - PSA-04 capacity, accounting and discard are unchanged by reading (EX-669)
// mutant: release or alter accounting during a read
#[test]
fn psa_04_reads_do_not_change_accounting_or_discard() {
    let f = Fixture::new();
    let mut s = f.store();
    let mut targets = Vec::new();
    for n in 0..MAX_PREVIEW_ARTIFACTS {
        targets.push(s.publish(n as u64, b"payload").unwrap());
    }
    let before = (s.artifact_count(), s.total_bytes());
    for t in &targets {
        assert_eq!(s.read_verified(t).unwrap(), b"payload");
    }
    assert_eq!((s.artifact_count(), s.total_bytes()), before);
    assert!(matches!(
        s.publish(99, b"x"),
        Err(PreviewStoreError::Capacity)
    ));
    s.discard(&targets[0]).unwrap();
    assert_eq!(s.artifact_count(), MAX_PREVIEW_ARTIFACTS - 1);
}
