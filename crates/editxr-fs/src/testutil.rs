//! A scratch directory per test, removed when the test ends.
//!
//! No `tempfile` crate: adding an external dependency needs an ADR or a
//! dependency-review record (spec §30), and this is twenty lines.

use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A unique directory that deletes itself and everything in it on drop.
pub(crate) struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    /// Creates a new scratch directory. `label` only makes failures readable.
    pub(crate) fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        // pid + nanos + counter: tests run in parallel threads inside one
        // process, so the pid alone is not unique and the clock alone can
        // repeat within its resolution.
        let path = crate::test_tmp::temp_dir()
            .join(format!("editxr-fs-{label}-{}-{nanos}-{n}", process::id()));
        fs::create_dir_all(&path).expect("create scratch dir");
        Self { path }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Writes `bytes` to `name` inside the scratch directory.
    pub(crate) fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.path.join(name);
        fs::write(&p, bytes).expect("write fixture");
        p
    }

    /// Every entry in the directory, sorted, as file names.
    pub(crate) fn entries(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.path)
            .expect("read scratch dir")
            .map(|e| {
                e.expect("dir entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        // A test that leaves a read-only file behind would otherwise fail the
        // cleanup and mask its own result, so this is best effort.
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Reads a file's bytes, for asserting a target was NOT modified.
pub(crate) fn bytes_at(path: &Path) -> Vec<u8> {
    fs::read(path).expect("read back")
}
