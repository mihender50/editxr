//! Completed Unix substitutions, not atomic concurrent path operations.
#![cfg(unix)]
#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use editxr_fs::html_preview::{
    PreviewStore, PreviewStoreError, PreviewTarget, MAX_PREVIEW_ARTIFACTS,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
static NEXT: AtomicU64 = AtomicU64::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let p = crate::test_tmp::temp_dir().join(format!(
            "pso-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
    fn store(&self) -> PreviewStore {
        PreviewStore::with_temp_root(self.0.clone())
    }
    fn replace_file(&self, target: &PreviewTarget) -> PathBuf {
        let original = self.0.join("original-artifact");
        fs::rename(target.path(), &original).unwrap();
        fs::write(target.path(), b"FOREIGN FILE").unwrap();
        original
    }
    fn replace_dir(&self, store: &PreviewStore) -> PathBuf {
        let original = self.0.join("original-directory");
        fs::rename(store.dir().unwrap(), &original).unwrap();
        fs::create_dir(store.dir().unwrap()).unwrap();
        original
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn unsafe_reason<T: std::fmt::Debug>(result: Result<T, PreviewStoreError>, reason: &str) {
    match result {
        Err(PreviewStoreError::Unsafe(actual)) => assert_eq!(actual, reason),
        other => panic!("expected named Unsafe({reason}), got {other:?}"),
    }
}
fn names(path: &Path) -> Vec<std::ffi::OsString> {
    let mut entries: Vec<_> = fs::read_dir(path)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    entries.sort();
    entries
}
// traceability: untraced - PSO-02 completed regular-file substitution (EX-669)
// mutant: bypass artifact identity validation
#[test]
fn verify_refuses_foreign_regular_file() {
    let f = Fixture::new();
    let mut s = f.store();
    let t = s.publish(1, b"owned").unwrap();
    let original = f.replace_file(&t);
    unsafe_reason(s.verify(&t), "artifact was replaced");
    assert_eq!(fs::read(t.path()).unwrap(), b"FOREIGN FILE");
    assert_eq!(fs::read(original).unwrap(), b"owned");
}
// traceability: untraced - PSO-02 refusal retains foreign bytes and capacity (EX-669)
// mutant: bypass identity validation before discard
#[test]
fn discard_refuses_foreign_file_without_releasing_capacity() {
    let f = Fixture::new();
    let mut s = f.store();
    let t = s.publish(1, b"owned").unwrap();
    for n in 0..MAX_PREVIEW_ARTIFACTS - 1 {
        s.publish(n as u64, b"more").unwrap();
    }
    assert_eq!(s.artifact_count(), MAX_PREVIEW_ARTIFACTS);
    let original = f.replace_file(&t);
    let before = (s.artifact_count(), s.total_bytes(), s.check_capacity(1));
    unsafe_reason(s.discard(&t), "artifact was replaced");
    assert_eq!(
        (s.artifact_count(), s.total_bytes(), s.check_capacity(1)),
        before
    );
    assert_eq!(s.check_capacity(1), Err(PreviewStoreError::Capacity));
    assert_eq!(fs::read(t.path()).unwrap(), b"FOREIGN FILE");
    assert_eq!(fs::read(original).unwrap(), b"owned");
}
// traceability: untraced - PSO-01 publish cannot allocate in a foreign directory (EX-669)
// mutant: bypass directory identity validation
#[test]
fn publish_refuses_foreign_directory_without_allocation() {
    let f = Fixture::new();
    let mut s = f.store();
    let t = s.publish(1, b"owned").unwrap();
    let original = f.replace_dir(&s);
    fs::write(t.path(), b"FOREIGN DIRECTORY").unwrap();
    let d = s.dir().unwrap().to_path_buf();
    let before = names(&d);
    unsafe_reason(s.publish(2, b"new"), "private directory was replaced");
    assert_eq!(names(&d), before);
    assert_eq!(fs::read(t.path()).unwrap(), b"FOREIGN DIRECTORY");
    assert_eq!(
        fs::read(original.join(t.path().file_name().unwrap())).unwrap(),
        b"owned"
    );
    assert_eq!((s.artifact_count(), s.total_bytes()), (1, 5));
}
// traceability: untraced - PSO-01 verify rejects a foreign directory despite matching artifact basename (EX-669)
// mutant: bypass directory identity validation
#[test]
fn verify_refuses_foreign_directory() {
    let f = Fixture::new();
    let mut s = f.store();
    let t = s.publish(1, b"owned").unwrap();
    let _original = f.replace_dir(&s);
    fs::write(t.path(), b"FOREIGN DIRECTORY").unwrap();
    unsafe_reason(s.verify(&t), "private directory was replaced");
    assert_eq!(fs::read(t.path()).unwrap(), b"FOREIGN DIRECTORY");
}
// traceability: untraced - PSO-01 discard preserves replacement directory and accounting (EX-669)
// mutant: bypass directory validation before discard
#[test]
fn discard_refuses_foreign_directory() {
    let f = Fixture::new();
    let mut s = f.store();
    let t = s.publish(1, b"owned").unwrap();
    let original = f.replace_dir(&s);
    fs::write(t.path(), b"FOREIGN DIRECTORY").unwrap();
    let before = (s.artifact_count(), s.total_bytes());
    unsafe_reason(s.discard(&t), "private directory was replaced");
    assert_eq!((s.artifact_count(), s.total_bytes()), before);
    assert_eq!(fs::read(t.path()).unwrap(), b"FOREIGN DIRECTORY");
    assert_eq!(
        fs::read(original.join(t.path().file_name().unwrap())).unwrap(),
        b"owned"
    );
}
// traceability: untraced - PSO-03 Drop preserves foreign files and cleans owned siblings (EX-669)
// mutant: unconditionally unlink tracked artifact paths in Drop
#[test]
fn drop_preserves_foreign_file_and_cleans_owned_sibling() {
    let f = Fixture::new();
    let mut s = f.store();
    let t = s.publish(1, b"owned").unwrap();
    let sibling = s.publish(2, b"sibling").unwrap();
    let original = f.replace_file(&t);
    drop(s);
    assert_eq!(fs::read(t.path()).unwrap(), b"FOREIGN FILE");
    assert_eq!(fs::read(original).unwrap(), b"owned");
    assert!(!sibling.path().exists());
}
// traceability: untraced - PSO-03 Drop preserves even an empty foreign directory (EX-669)
// mutant: bypass directory identity before Drop cleanup
#[test]
fn drop_preserves_foreign_directory_and_original_artifacts() {
    for populated in [false, true] {
        let f = Fixture::new();
        let mut s = f.store();
        let t = s.publish(1, b"owned").unwrap();
        let original = f.replace_dir(&s);
        let d = s.dir().unwrap().to_path_buf();
        if populated {
            fs::write(t.path(), b"FOREIGN DIRECTORY").unwrap();
        }
        let before = names(&d);
        drop(s);
        assert!(d.is_dir(), "even an empty foreign directory must survive");
        assert_eq!(names(&d), before);
        if populated {
            assert_eq!(fs::read(t.path()).unwrap(), b"FOREIGN DIRECTORY");
        }
        assert_eq!(
            fs::read(original.join(t.path().file_name().unwrap())).unwrap(),
            b"owned"
        );
    }
}
// traceability: untraced - PSO-04 link-only discard preserves target and releases capacity (EX-669)
// mutant: falsely refuse all discards including the symlink exception
#[test]
fn symlink_discard_removes_only_link_and_releases_budget() {
    let f = Fixture::new();
    let mut s = f.store();
    let t = s.publish(1, b"owned").unwrap();
    let original = f.0.join("original-artifact");
    fs::rename(t.path(), &original).unwrap();
    let outside = f.0.join("outside");
    fs::write(&outside, b"OUTSIDE").unwrap();
    std::os::unix::fs::symlink(&outside, t.path()).unwrap();
    unsafe_reason(s.verify(&t), "artifact is not a regular file");
    assert_eq!((s.artifact_count(), s.total_bytes()), (1, 5));
    s.discard(&t).unwrap();
    assert!(fs::symlink_metadata(t.path()).is_err());
    assert_eq!(fs::read(outside).unwrap(), b"OUTSIDE");
    assert_eq!(fs::read(original).unwrap(), b"owned");
    assert_eq!((s.artifact_count(), s.total_bytes()), (0, 0));
    assert!(s.check_capacity(1).is_ok());
}
// traceability: untraced - PSO-03/04 unchanged identities accept and clean normally (EX-669)
// mutant: falsely refuse every artifact identity
#[test]
fn unchanged_artifacts_verify_discard_republish_and_drop() {
    let f = Fixture::new();
    let mut s = f.store();
    let t = s.publish(1, b"owned").unwrap();
    s.verify(&t).unwrap();
    s.discard(&t).unwrap();
    assert_eq!((s.artifact_count(), s.total_bytes()), (0, 0));
    assert!(!t.path().exists());
    let next = s.publish(2, b"next").unwrap();
    s.verify(&next).unwrap();
    let d = s.dir().unwrap().to_path_buf();
    drop(s);
    assert!(!next.path().exists());
    assert!(!d.exists());
}
