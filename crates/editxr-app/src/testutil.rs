//! Scratch files and a way to make one edit.
//!
//! The `ScratchDir` here is the same twenty lines `editxr-fs` uses. It is
//! duplicated rather than shared because sharing it would mean either a new
//! dev-dependency edge or a public test helper on a shipping crate, and a
//! twenty-line temp directory is not worth either.

use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use editxr_document::{
    Affinity, AnchorId, AnchorRef, AnchorTable, DocumentState, EditOp, MutationOrigin, Transaction,
    TransactionId, TransactionMetadata,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A unique directory that deletes itself and everything in it on drop.
pub(crate) struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    pub(crate) fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = crate::test_tmp::temp_dir()
            .join(format!("editxr-app-{label}-{}-{nanos}-{n}", process::id()));
        fs::create_dir_all(&path).expect("create scratch dir");
        Self { path }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.path.join(name);
        fs::write(&p, bytes).expect("write fixture");
        p
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Reads a file's bytes, for asserting a target was or was not modified.
pub(crate) fn bytes_at(path: &Path) -> Vec<u8> {
    fs::read(path).expect("read back")
}

/// Commits one insertion at the start of the document, advancing the revision
/// by exactly one.
///
/// Goes through `DocumentState::commit`, the single writer, rather than
/// reaching for a shortcut: a test that moved the revision by any other means
/// would not be exercising the thing the session's bookkeeping is about.
pub(crate) fn insert_at_start(document: &mut DocumentState, text: &str) {
    let mut anchors = AnchorTable::new();
    anchors.insert_byte_offset("cursor", 0);
    let transaction = Transaction {
        id: TransactionId("test-edit".to_owned()),
        origin: MutationOrigin::HumanInput,
        base_revision: document.revision(),
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("cursor".to_owned()),
                affinity: Affinity::After,
            },
            text: text.to_owned(),
        }],
        metadata: TransactionMetadata::default(),
    };
    document
        .commit(&transaction, &mut anchors)
        .expect("the fixture edit must commit");
}
