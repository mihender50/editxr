//! WRI-01..03: Unix replacement identity without timestamp/length changes.

use super::{PollingWatcher, Watcher};
use editxr_core::command::FsEvent;
use std::fs::{self, File, FileTimes};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        loop {
            let path = crate::test_tmp::temp_dir().join(format!(
                "wri-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => panic!("create private fixture: {e}"),
            }
        }
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, bytes).expect("write private fixture");
        path
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn identity(path: &Path) -> (u64, u64) {
    let metadata = fs::metadata(path).expect("stat fixture");
    (metadata.dev(), metadata.ino())
}

fn replacement_is_noticed(bytes: &[u8]) {
    let fixture = Fixture::new();
    let path = fixture.write("tracked", b"before");
    let original = fs::metadata(&path).expect("original metadata");
    let mut watcher = PollingWatcher::new(Duration::ZERO);
    watcher.track(&path);
    assert_eq!(watcher.poll(), vec![]);
    let replacement = fixture.write("replacement", bytes);
    File::open(&replacement)
        .expect("open replacement")
        .set_times(FileTimes::new().set_modified(original.modified().unwrap()))
        .expect("preserve modification time");
    assert_ne!(identity(&replacement), (original.dev(), original.ino()));
    fs::rename(replacement, &path).expect("atomic replacement");
    let replaced = fs::metadata(&path).expect("replacement metadata");
    // These are preconditions: changing either would make the old watcher pass.
    assert_eq!(replaced.len(), original.len());
    assert_eq!(replaced.modified().unwrap(), original.modified().unwrap());
    assert_ne!(
        (replaced.dev(), replaced.ino()),
        (original.dev(), original.ino())
    );
    assert_eq!(watcher.poll(), vec![FsEvent::Modified(path)]);
    assert_eq!(
        watcher.poll(),
        vec![],
        "consume the replacement fingerprint"
    );
}

// traceability: untraced - WRI-01/02 slice-local equal-metadata replacement contract; no manifest scope
#[test]
fn wri_different_bytes_equal_metadata_replacement_emits_once() {
    replacement_is_noticed(b"after!");
}

// traceability: untraced - WRI-01 identity changes matter even for equal bytes; no manifest scope
#[test]
fn wri_equal_bytes_new_identity_replacement_emits_once() {
    replacement_is_noticed(b"before");
}

// traceability: untraced - WRI-02 same-inode alias and unchanged paths remain silent; no manifest scope
#[test]
fn wri_same_identity_hardlink_and_unchanged_are_silent() {
    let fixture = Fixture::new();
    let path = fixture.write("tracked", b"before");
    let alias = fixture.0.join("alias");
    fs::hard_link(&path, &alias).expect("hardlink");
    let original = fs::metadata(&path).unwrap();
    let mut watcher = PollingWatcher::new(Duration::ZERO);
    watcher.track(&path);
    assert_eq!(watcher.poll(), vec![]);
    fs::remove_file(&path).unwrap();
    fs::rename(alias, &path).unwrap();
    let current = fs::metadata(&path).unwrap();
    assert_eq!(identity(&path), (original.dev(), original.ino()));
    assert_eq!(current.len(), original.len());
    assert_eq!(current.modified().unwrap(), original.modified().unwrap());
    assert_eq!(watcher.poll(), vec![]);
    assert_eq!(watcher.poll(), vec![]);
}

// traceability: untraced - WRI-02 removal and recreation retain one event per transition; no manifest scope
#[test]
fn wri_removal_and_recreation_keep_their_events() {
    let fixture = Fixture::new();
    let path = fixture.write("tracked", b"before");
    let mut watcher = PollingWatcher::new(Duration::ZERO);
    watcher.track(&path);
    fs::remove_file(&path).unwrap();
    assert_eq!(watcher.poll(), vec![FsEvent::Removed(path.clone())]);
    assert_eq!(watcher.poll(), vec![]);
    fs::write(&path, b"before").unwrap();
    assert_eq!(watcher.poll(), vec![FsEvent::Modified(path)]);
    assert_eq!(watcher.poll(), vec![]);
}

// traceability: untraced - WRI-01 shared PartialEq must compare device as well as inode; no manifest scope
#[test]
fn wri_shared_fingerprint_comparison_includes_device_and_inode() {
    let fingerprint = super::Fingerprint {
        modified: std::time::SystemTime::UNIX_EPOCH,
        len: 6,
        identity: (7, 11),
    };
    // Option< Fingerprint > equality is the actual comparator used by poll_tick.
    // Synthetic devices exercise it without claiming a native cross-device rename.
    assert_eq!(Some(fingerprint), Some(fingerprint));
    assert_ne!(Some(fingerprint), None);
    assert_ne!(
        Some(fingerprint),
        Some(super::Fingerprint {
            identity: (8, 11),
            ..fingerprint
        })
    );
    assert_ne!(
        Some(fingerprint),
        Some(super::Fingerprint {
            identity: (7, 12),
            ..fingerprint
        })
    );
}
