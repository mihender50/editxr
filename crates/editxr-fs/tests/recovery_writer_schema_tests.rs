//! #253 RWS: the recovery writer admits only `CURRENT_SCHEMA_VERSION`, and refuses every other version before any
//! filesystem effect. Public file API only; private unique fixture directories under the process temp dir; no live
//! recovery roots.
#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use editxr_fs::recovery::checksum;
use editxr_fs::{
    read_recovery_envelope, write_recovery_envelope, RecoveryEnvelopeHeader, RecoveryError,
    CURRENT_SCHEMA_VERSION, RECOVERY_MAGIC,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

/// A private fixture directory, removed when dropped. It owns every path the tests create.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let root = crate::test_tmp::temp_dir().join(format!(
            "rws-{label}-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        Self { root }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn header(version: u32, payload: &[u8]) -> RecoveryEnvelopeHeader {
    RecoveryEnvelopeHeader {
        session_id: "rws-session".into(),
        editor_version: "0.1.0".into(),
        schema_version: version,
        canonical_path: PathBuf::from("/rws/doc.md"),
        buffer_revision: 3,
        saved_revision: 1,
        base_disk_len: 10,
        base_disk_modified_secs: Some(1_700_000_000),
        base_disk_checksum: None,
        base_disk_sha256: None,
        payload_bytes: payload.len() as u64,
        payload_checksum: format!("{:016x}", checksum(payload)),
        timestamp_ms: 1_700_000_000_000,
    }
}

/// Every entry directly under `dir` with its bytes: the complete parent entry set.
fn entries(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (
                entry.file_name().to_string_lossy().into_owned(),
                fs::read(entry.path()).unwrap(),
            )
        })
        .collect()
}

const UNSUPPORTED: [u32; 5] = [0, 1, CURRENT_SCHEMA_VERSION + 1, 99, u32::MAX];

// traceability: untraced - #253 RWS-01 a future writer cannot replace a good recovery record.
#[test]
fn rws_01_future_writer_preserves_existing_record() {
    let scratch = Scratch::new("future");
    let target = scratch.root.join("doc.checkpoint");
    fs::write(scratch.root.join("neighbor"), b"neighbor bytes").unwrap();
    let good = b"good checkpoint payload\n";
    write_recovery_envelope(&target, &header(CURRENT_SCHEMA_VERSION, good), good).unwrap();
    let before_target = fs::read(&target).unwrap();
    let before_entries = entries(&scratch.root);
    assert!(
        read_recovery_envelope(&target).is_ok(),
        "control: the old record is readable"
    );

    let replacement = b"replacement from a future writer\n";
    let result = write_recovery_envelope(&target, &header(99, replacement), replacement);

    assert!(
        matches!(result, Err(RecoveryError::IncompatibleSchema(99))),
        "a version-99 writer call must be refused by name: {result:?}"
    );
    assert_eq!(fs::read(&target).unwrap(), before_target, "target bytes");
    assert_eq!(
        entries(&scratch.root),
        before_entries,
        "the parent entry set"
    );
    assert_eq!(read_recovery_envelope(&target).unwrap().payload, good);
}

// traceability: untraced - #253 RWS-02 an unsupported writer version has no filesystem effect, existing or absent parent.
#[test]
fn rws_02_unsupported_versions_create_nothing() {
    let payload = b"p\n";
    for version in UNSUPPORTED {
        // Existing parent: nothing created, nothing changed.
        let scratch = Scratch::new("existing");
        fs::write(scratch.root.join("neighbor"), b"neighbor bytes").unwrap();
        let target = scratch.root.join("absent.checkpoint");
        let before = entries(&scratch.root);
        let result = write_recovery_envelope(&target, &header(version, payload), payload);
        assert!(
            matches!(result, Err(RecoveryError::IncompatibleSchema(v)) if v == version),
            "version {version}: {result:?}"
        );
        assert!(!target.exists(), "version {version}: no target created");
        assert_eq!(
            entries(&scratch.root),
            before,
            "version {version}: entry set"
        );

        // Absent parent: the parent directory itself must not be created.
        let scratch = Scratch::new("absent");
        let parent = scratch.root.join("not-yet").join("nested");
        let target = parent.join("doc.checkpoint");
        let before = entries(&scratch.root);
        let result = write_recovery_envelope(&target, &header(version, payload), payload);
        assert!(
            matches!(result, Err(RecoveryError::IncompatibleSchema(v)) if v == version),
            "version {version}: {result:?}"
        );
        assert!(
            !scratch.root.join("not-yet").exists(),
            "version {version}: no parent directory created"
        );
        assert_eq!(
            entries(&scratch.root),
            before,
            "version {version}: entry set"
        );
    }
}

// traceability: untraced - #253 RWS-03 the current schema still round-trips byte-exactly.
#[test]
fn rws_03_current_version_roundtrips() {
    let scratch = Scratch::new("current");
    let target = scratch.root.join("sub").join("doc.checkpoint");
    let payload = b"line one\r\nline two\nline three\r";
    write_recovery_envelope(&target, &header(CURRENT_SCHEMA_VERSION, payload), payload).unwrap();

    let raw = fs::read(&target).unwrap();
    assert_eq!(&raw[..RECOVERY_MAGIC.len()], RECOVERY_MAGIC, "magic");
    let envelope = read_recovery_envelope(&target).unwrap();
    assert_eq!(envelope.header.schema_version, CURRENT_SCHEMA_VERSION);
    assert_eq!(
        envelope.payload, payload,
        "payload bytes, mixed line endings"
    );
    assert_eq!(
        envelope.header,
        header(CURRENT_SCHEMA_VERSION, payload),
        "the whole header"
    );
}
