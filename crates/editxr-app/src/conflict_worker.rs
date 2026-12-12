//! Bounded conflict reads off the terminal thread (ADR-013, F-014).

use std::io::Read;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread::JoinHandle;

use editxr_core::state::{DiskIdentity, DocumentKey, PathKey};
use editxr_document::BufferRevision;

pub(crate) const MAX_CONFLICT_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone)]
pub(crate) struct ConflictRead {
    pub document_key: DocumentKey,
    pub path_key: PathKey,
    pub revision: BufferRevision,
    pub identity: DiskIdentity,
    pub reload: bool,
}

pub(crate) struct ConflictReadDone {
    pub request: ConflictRead,
    pub result: Result<String, String>,
}

pub(crate) struct ConflictWorker {
    jobs: Option<SyncSender<ConflictRead>>,
    results: Option<Receiver<ConflictReadDone>>,
    handle: Option<JoinHandle<()>>,
}

impl ConflictWorker {
    pub fn spawn() -> Self {
        let (jobs, requests) = mpsc::sync_channel::<ConflictRead>(1);
        let (done, results) = mpsc::sync_channel(1);
        let handle = std::thread::Builder::new()
            .name("editxr-conflict-read".into())
            .spawn(move || {
                for request in requests {
                    let result = read_verified(&request.path_key.canonical_path, request.identity);
                    if done.send(ConflictReadDone { request, result }).is_err() {
                        break;
                    }
                }
            })
            .ok();
        Self {
            jobs: handle.as_ref().map(|_| jobs),
            results: Some(results),
            handle,
        }
    }

    pub fn submit(&self, request: ConflictRead) -> Result<(), String> {
        self.jobs
            .as_ref()
            .ok_or("conflict reader unavailable")?
            .try_send(request)
            .map_err(|_| "conflict reader busy or unavailable".to_string())
    }

    pub fn try_result(&self) -> Option<ConflictReadDone> {
        self.results.as_ref()?.try_recv().ok()
    }
}

impl Drop for ConflictWorker {
    fn drop(&mut self) {
        self.jobs.take();
        self.results.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn read_verified(path: &PathBuf, expected: DiskIdentity) -> Result<String, String> {
    if !std::fs::metadata(path)
        .map_err(|error| error.to_string())?
        .is_file()
    {
        return Err("conflict target must be a regular file".into());
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|error| error.to_string())?;
    if !file
        .metadata()
        .map_err(|error| error.to_string())?
        .is_file()
    {
        return Err("conflict target must be a regular file".into());
    }
    let before = editxr_fs::FileIdentity::from_metadata(
        &file.metadata().map_err(|error| error.to_string())?,
    );
    if before != editxr_fs::FileIdentity::from_disk_identity(&expected) {
        return Err("disk changed again; refresh the conflict before reading".into());
    }
    let mut text = String::new();
    file.take((MAX_CONFLICT_BYTES + 1) as u64)
        .read_to_string(&mut text)
        .map_err(|error| error.to_string())?;
    if text.len() > MAX_CONFLICT_BYTES {
        return Err("conflict read exceeds 1 MiB limit".into());
    }
    let after = editxr_fs::FileIdentity::from_metadata(
        &std::fs::metadata(path).map_err(|error| error.to_string())?,
    );
    if before != after {
        return Err("disk changed during conflict read".into());
    }
    if let Some(expected_sha) = expected.content_sha256 {
        if editxr_fs::identity::content_fingerprint(text.as_bytes()) != expected_sha {
            return Err("disk changed during conflict read".into());
        }
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::read_verified;

    // traceability: F-014-UNW-01 - directories and non-regular targets cannot enter the conflict read path.
    #[test]
    fn conflict_reader_rejects_non_regular_files_before_reading() {
        let dir = crate::testutil::ScratchDir::new("conflict-special");
        let path = dir.path().to_path_buf();
        let identity = editxr_fs::FileIdentity::from_metadata(&std::fs::metadata(&path).unwrap())
            .to_disk_identity();
        let error = read_verified(&path, identity).unwrap_err();
        assert!(error.contains("regular file"), "{error}");
    }

    // traceability: untraced - R253FP-02 conflict reader verifies expected content fingerprint when present (#253)
    #[test]
    fn r253fp_conflict_reader_rejects_same_size_same_mtime_fingerprint_mismatch() {
        let dir = crate::testutil::ScratchDir::new("conflict-r253fp");
        let path = dir.write("a.md", b"world\n");
        let mut expected =
            editxr_fs::FileIdentity::from_metadata(&std::fs::metadata(&path).unwrap())
                .to_disk_identity();
        expected.content_sha256 = Some(editxr_fs::identity::content_fingerprint(b"world\n"));
        assert_eq!(read_verified(&path, expected).unwrap(), "world\n");

        expected.content_sha256 = Some(editxr_fs::identity::content_fingerprint(b"other\n"));
        let error = read_verified(&path, expected).unwrap_err();
        assert!(error.contains("disk changed"), "{error}");
    }
}
