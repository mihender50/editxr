//! What [`FileIdentity`] can and cannot tell apart.
//!
//! The negative case is deliberately absent: there is no test asserting that a
//! same-length, same-timestamp-tick modification goes undetected. That is a
//! known limitation, stated in `identity.rs` with the condition that would
//! falsify the decision — and a test that pinned it would turn a limitation
//! into a guarantee, so that when someone later fixes it the suite would call
//! the fix a regression.

use std::fs;

use super::identity::FileIdentity;
use super::testutil::ScratchDir;

fn identity_of(path: &std::path::Path) -> FileIdentity {
    FileIdentity::from_metadata(&fs::metadata(path).expect("stat"))
}

// traceability: untraced - unit test of FileIdentity, an internal type with no F- contract of its own; it is what makes the save conflict tests non-vacuous
#[test]
fn the_same_untouched_file_compares_equal_to_itself() {
    // Without this, every conflict test below is vacuous: a FileIdentity that
    // never compared equal would make every save refuse, and each refusal test
    // would pass for the wrong reason.
    let dir = ScratchDir::new("id-same");
    let p = dir.write("a.md", b"hello\n");
    assert_eq!(identity_of(&p), identity_of(&p));
}

// traceability: untraced - unit test of FileIdentity, an internal type with no F- contract of its own
#[test]
fn a_different_length_compares_unequal() {
    let dir = ScratchDir::new("id-len");
    let p = dir.write("a.md", b"hello\n");
    let before = identity_of(&p);
    fs::write(&p, b"hello there\n").expect("rewrite");
    assert_ne!(before, identity_of(&p));
    assert_eq!(before.len(), 6);
}

#[cfg(unix)]
// traceability: untraced - unit test of FileIdentity, an internal type with no F- contract of its own; the swap case it supports is traced at the save test
#[test]
fn two_different_files_of_the_same_length_compare_unequal() {
    // This is the case length and mtime can both miss and the inode catches.
    let dir = ScratchDir::new("id-ino");
    let a = dir.write("a.md", b"aaaa\n");
    let b = dir.write("b.md", b"bbbb\n");
    let (ia, ib) = (identity_of(&a), identity_of(&b));
    assert_eq!(ia.len(), ib.len(), "the fixture must hold length constant");
    assert_ne!(
        ia, ib,
        "same length, different file: the inode must separate them"
    );
}

// traceability: untraced - unit test of FileIdentity, an internal type with no F- contract of its own
#[test]
fn an_empty_file_reports_itself_empty() {
    let dir = ScratchDir::new("id-empty");
    let p = dir.write("e.md", b"");
    let id = identity_of(&p);
    assert!(id.is_empty());
    assert_eq!(id.len(), 0);
}

// traceability: untraced - unit test of the FileIdentity Display impl, an internal type with no F- contract of its own
#[test]
fn the_rendering_names_the_length() {
    let dir = ScratchDir::new("id-display");
    let p = dir.write("a.md", b"hello\n");
    let rendered = identity_of(&p).to_string();
    assert!(
        rendered.contains("6 bytes"),
        "a conflict message quotes this, so it must carry the number: {rendered}"
    );
}

// traceability: untraced - the round trip save.rs:303's whole-struct compare relies on
#[test]
fn round_tripping_through_disk_identity_preserves_equality() {
    // `to_disk_identity` does not exist yet: this is a missing-API red, the
    // same kind `crates/editxr-app/tests/effect_executor.rs` used for its
    // first commit, because there is no behaviour to assert on until the
    // accessor is added.
    //
    // This is the assertion that matters: a FileIdentity hand-built from only
    // the public getters would silently carry `unix_ids: None`, and save.rs's
    // whole-struct comparison would then call every honest round trip a
    // conflict on Unix while passing on Windows. Round-tripping through the
    // real accessor is what proves that trap is closed.
    let dir = ScratchDir::new("id-roundtrip");
    let p = dir.write("a.md", b"round trip me\n");
    let original = identity_of(&p);

    let disk = original.to_disk_identity();
    let restored = FileIdentity::from_disk_identity(&disk);

    assert_eq!(
        original, restored,
        "an honest round trip must compare equal to itself"
    );
}

// traceability: untraced - R253FP-01 unit test of collision-window fingerprint comparison (#253)
#[test]
fn r253fp_01_collision_window_consults_content_fingerprint_when_cheap_identity_matches() {
    use super::identity::{content_fingerprint, observe_disk_identity_with};
    use std::time::{Duration, SystemTime};

    let dir = ScratchDir::new("id-r253fp-01");
    let p = dir.write("a.md", b"hello\n");
    let fixed_mtime = SystemTime::now();
    fs::File::options()
        .write(true)
        .open(&p)
        .expect("open")
        .set_modified(fixed_mtime)
        .expect("set mtime");

    let mut stored = identity_of(&p).to_disk_identity();
    stored.content_sha256 = Some(content_fingerprint(b"hello\n"));

    // Overwrite in place with same byte length and restore identical mtime.
    {
        use std::io::Write;
        let mut f = fs::File::options()
            .write(true)
            .truncate(true)
            .open(&p)
            .expect("open for in-place write");
        f.write_all(b"world\n").expect("write");
        f.set_modified(fixed_mtime)
            .expect("restore identical mtime");
    }
    assert_eq!(
        identity_of(&p),
        FileIdentity::from_disk_identity(&stored),
        "precondition: cheap identity (len, mtime, ino) must be identical"
    );

    let mut reads = 0usize;
    let observed = observe_disk_identity_with(
        &p,
        Some(stored),
        fixed_mtime + Duration::from_millis(50),
        |path| {
            reads += 1;
            super::identity::file_content_fingerprint(path)
        },
    )
    .expect("observe disk identity");

    assert_eq!(
        reads, 1,
        "must consult content fingerprint within collision window"
    );
    assert_eq!(
        observed.content_sha256,
        Some(content_fingerprint(b"world\n"))
    );
    assert_ne!(
        observed, stored,
        "differing content fingerprint must distinguish identity"
    );
}

// traceability: untraced - R253FP-03 unit test that unchanged file outside collision window does not read content (#253)
#[test]
fn r253fp_03_outside_collision_window_does_not_read_file_contents() {
    use super::identity::{
        content_fingerprint, observe_disk_identity_with, IDENTITY_COLLISION_WINDOW,
    };
    use std::time::{Duration, SystemTime};

    let dir = ScratchDir::new("id-r253fp-03");
    let p = dir.write("a.md", b"hello\n");
    let now = SystemTime::now();
    let old_mtime = now - IDENTITY_COLLISION_WINDOW - Duration::from_secs(30);
    fs::File::options()
        .write(true)
        .open(&p)
        .expect("open")
        .set_modified(old_mtime)
        .expect("set old mtime");

    let mut stored = identity_of(&p).to_disk_identity();
    stored.content_sha256 = Some(content_fingerprint(b"hello\n"));

    let mut reads = 0usize;
    let observed = observe_disk_identity_with(&p, Some(stored), now, |path| {
        reads += 1;
        super::identity::file_content_fingerprint(path)
    })
    .expect("observe disk identity outside collision window");

    assert_eq!(
        reads, 0,
        "must not read file bytes outside the collision window"
    );
    assert_eq!(
        observed, stored,
        "unchanged file outside collision window must match stored"
    );
}

// traceability: untraced - R253FP-04 unit test that unreadable file during fingerprinting fails closed (#253)
#[test]
fn r253fp_04_unreadable_file_in_collision_window_fails_closed() {
    use super::identity::{content_fingerprint, observe_disk_identity_with};
    use std::time::{Duration, SystemTime};

    let dir = ScratchDir::new("id-r253fp-04");
    let p = dir.write("a.md", b"hello\n");
    let fixed_mtime = SystemTime::now();
    fs::File::options()
        .write(true)
        .open(&p)
        .expect("open")
        .set_modified(fixed_mtime)
        .expect("set mtime");

    let mut stored = identity_of(&p).to_disk_identity();
    stored.content_sha256 = Some(content_fingerprint(b"hello\n"));

    let result = observe_disk_identity_with(
        &p,
        Some(stored),
        fixed_mtime + Duration::from_millis(10),
        |_path| {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "unreadable for fingerprinting",
            ))
        },
    );

    assert!(
        result.is_err(),
        "unreadable file during collision-window fingerprinting must fail closed"
    );
}

// traceability: untraced - R253FP-03, R253FP-04 missing stored digest outside collision window fails closed without reading content (#253)
#[test]
fn r253fp_03_04_missing_stored_digest_outside_window_fails_closed_without_reading() {
    use super::identity::{observe_disk_identity_with, IDENTITY_COLLISION_WINDOW};
    use std::time::{Duration, SystemTime};

    let dir = ScratchDir::new("id-r253fp-missing-digest");
    let p = dir.write("a.md", b"hello\n");
    let now = SystemTime::now();
    let old_mtime = now - IDENTITY_COLLISION_WINDOW - Duration::from_secs(30);
    fs::File::options()
        .write(true)
        .open(&p)
        .expect("open")
        .set_modified(old_mtime)
        .expect("set old mtime");

    let mut stored = identity_of(&p).to_disk_identity();
    stored.content_sha256 = None;

    let mut reads = 0usize;
    let result = observe_disk_identity_with(&p, Some(stored), now, |path| {
        reads += 1;
        super::identity::file_content_fingerprint(path)
    });

    assert_eq!(
        reads, 0,
        "missing stored digest must not permit a content read outside the collision window"
    );
    assert!(
        result.is_err(),
        "missing stored digest on a matching cheap identity must fail closed"
    );
}

// traceability: untraced - R253FP-04 FIFO and oversized files in collision window fail closed without blocking or unbounded reads (#253)
#[test]
fn r253fp_04_non_regular_fifo_and_oversized_file_fail_closed_without_blocking() {
    use super::identity::{
        content_fingerprint, file_content_fingerprint, observe_disk_identity_with,
    };
    use std::time::{Duration, SystemTime};

    let dir = ScratchDir::new("id-r253fp-bounded");

    #[cfg(unix)]
    {
        let fifo = dir.path().join("pipe.md");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("spawn mkfifo");
        assert!(status.success(), "mkfifo must succeed");

        let (tx, rx) = std::sync::mpsc::channel();
        let fifo_for_thread = fifo.clone();
        std::thread::spawn(move || {
            let _ = tx.send(file_content_fingerprint(&fifo_for_thread));
        });
        let fifo_result = rx
            .recv_timeout(Duration::from_millis(500))
            .expect("FIFO fingerprint check must not block awaiting a writer");
        assert!(
            fifo_result.is_err(),
            "non-regular FIFO must fail closed during fingerprinting"
        );
    }

    let oversize_len = 1024 * 1024 + 1;
    let oversize = dir.write("oversize.md", &vec![b'x'; oversize_len]);
    let mtime = SystemTime::now();
    fs::File::options()
        .write(true)
        .open(&oversize)
        .expect("open oversize")
        .set_modified(mtime)
        .expect("set mtime");

    assert!(
        file_content_fingerprint(&oversize).is_err(),
        "direct file_content_fingerprint read stays bounded at MAX_FINGERPRINT_BYTES"
    );

    let mut stored = identity_of(&oversize).to_disk_identity();
    stored.content_sha256 = Some(content_fingerprint(b"placeholder"));

    let mut reads = 0usize;
    let observed = observe_disk_identity_with(
        &oversize,
        Some(stored),
        mtime + Duration::from_millis(10),
        |path| {
            reads += 1;
            file_content_fingerprint(path)
        },
    )
    .expect("over-cap file inside collision window must fall back to cheap identity without error");
    assert_eq!(
        reads, 0,
        "over-cap file inside collision window must not read content bytes"
    );
    assert_eq!(
        observed, stored,
        "over-cap file with matching cheap metadata must compare equal to stored"
    );
}

// traceability: untraced - R253FP-01..05 identity.rs module and conversion docs describe SHA-256 content fingerprinting (#253)
#[test]
fn r253fp_doc_rationale_describes_sha256_collision_fingerprint() {
    let source = include_str!("identity.rs");
    assert!(
        !source.contains("neither of\n//! which exports a hash"),
        "module docs must not claim editxr-fs lacks a hash implementation"
    );
    assert!(
        !source.contains("# `content_sha256` is always `None`"),
        "to_disk_identity docs must not claim content_sha256 is always None"
    );
    assert!(
        source.contains("IDENTITY_COLLISION_WINDOW"),
        "identity.rs must document the collision window"
    );
}
