//! OSG-01..04: the open size cap, with a 1 KiB limit so no test writes a large file.
use std::cell::Cell;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::rc::Rc;

use super::load_open_handle_identity_tests::{with_hook, Stage};
use super::{load_bounded, MAX_OPEN_BYTES};
use crate::error::FsError;
use crate::testutil::ScratchDir;

const LIMIT: u64 = 1024;

fn text_of(len: u64) -> Vec<u8> {
    let mut bytes = vec![b'a'; usize::try_from(len).expect("fixture length")];
    if let Some(last) = bytes.last_mut() {
        *last = b'\n';
    }
    bytes
}

fn too_large(error: FsError) -> (u64, u64) {
    match error {
        FsError::TooLarge { bytes, limit, .. } => (bytes, limit),
        other => panic!("expected TooLarge, got {other:?}"),
    }
}

// traceability: untraced - supplemental open-size boundary (open-size-guard1 R1); no features.yaml row owns the cap.
// mutant: drop the metadata size check before the read (the bounded read alone then reports a size one byte over).
#[test]
fn osg_01_one_byte_over_the_cap_is_refused_before_any_read() {
    let dir = ScratchDir::new("osg-over");
    let path = dir.write("over.md", &text_of(LIMIT + 1));
    let read_started = Rc::new(Cell::new(false));
    let seen = Rc::clone(&read_started);
    let result = with_hook(
        Stage::BeforeRead,
        move |_| seen.set(true),
        || load_bounded(&path, LIMIT),
    );
    let (bytes, limit) = too_large(result.expect_err("one byte over must be refused"));
    assert_eq!((bytes, limit), (LIMIT + 1, LIMIT));
    assert!(
        !read_started.get(),
        "the size check must run before the read stage"
    );
}

// traceability: untraced - supplemental open-size boundary (open-size-guard1 R4); the paired acceptance for OSG-01.
// mutant: change `> limit` to `>= limit` in the metadata check.
#[test]
fn osg_02_exactly_at_the_cap_and_one_below_still_load() {
    let dir = ScratchDir::new("osg-exact");
    for len in [LIMIT - 1, LIMIT] {
        let path = dir.write(&format!("len-{len}.md"), &text_of(len));
        let loaded = load_bounded(&path, LIMIT).expect("a file at or under the cap loads");
        assert_eq!(loaded.rope().to_bytes(), text_of(len));
        assert_eq!(loaded.identity().len(), len);
    }
}

// traceability: untraced - supplemental open-size boundary (open-size-guard1 R2); no features.yaml row owns the cap.
// mutant: replace the `take(limit + 1)` bounded read with an unbounded `read_to_end`.
#[test]
fn osg_03_a_file_that_grows_past_the_cap_during_the_read_is_refused() {
    let dir = ScratchDir::new("osg-grow");
    let path = dir.write("grow.md", &text_of(LIMIT));
    let result = with_hook(
        Stage::BeforeRead,
        |p: &Path| {
            let mut file = OpenOptions::new().append(true).open(p).expect("append");
            file.write_all(&text_of(LIMIT)).expect("grow");
        },
        || load_bounded(&path, LIMIT),
    );
    let (bytes, limit) = too_large(result.expect_err("growth past the cap must be refused"));
    // The read stopped at `limit + 1`: an unbounded read would have seen the
    // whole 2 * LIMIT bytes.
    assert_eq!((bytes, limit), (LIMIT + 1, LIMIT));
}

// traceability: untraced - supplemental open-size message (open-size-guard1 R3, R6).
// mutant: drop the MiB conversion so the message prints raw byte counts.
#[test]
fn osg_04_message_names_path_size_limit_and_that_nothing_changed() {
    let mib = 1024 * 1024;
    let text = FsError::TooLarge {
        path: "big.md".into(),
        bytes: 300 * mib,
        limit: MAX_OPEN_BYTES,
    }
    .to_string();
    for needle in ["big.md", "300 MiB", "256 MiB", "nothing"] {
        assert!(text.contains(needle), "{needle:?} missing from {text:?}");
    }
    assert_eq!(MAX_OPEN_BYTES, 256 * mib, "R6: the cap is 256 MiB");
    // One byte over still reads as larger than the limit.
    let one_over = FsError::TooLarge {
        path: "big.md".into(),
        bytes: MAX_OPEN_BYTES + 1,
        limit: MAX_OPEN_BYTES,
    }
    .to_string();
    assert!(one_over.contains("257 MiB"), "{one_over}");
}
