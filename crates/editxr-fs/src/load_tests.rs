//! F-001 at the filesystem boundary.
//!
//! **Each refusal here is paired with the acceptance it must be distinguished
//! from.** A test that only shows `load` rejecting UTF-16 cannot tell a working
//! guard from a `load` that rejects everything; the paired positive is named in
//! each test's comment. This crate is greenfield, so there is no existing
//! behaviour for a broken assertion to contradict — the pairing is the only
//! thing standing in for that.

use editxr_document::{Bom, LineEnding, SourceRejection, UTF8_BOM};

use super::error::{FsError, NotAFileKind};
use super::load::load;
use super::testutil::{bytes_at, ScratchDir};

#[test]
fn loads_a_plain_utf8_file() {
    let dir = ScratchDir::new("plain");
    let p = dir.write("a.md", b"# Title\n\nbody\n");
    let loaded = load(&p).expect("load");
    assert_eq!(loaded.rope().to_bytes(), b"# Title\n\nbody\n".to_vec());
    assert_eq!(loaded.path(), p.as_path());
}

// traceability: untraced - FileIdentity is this crate's own conflict-detection detail; the F-002 clauses it serves are proven by the save tests that consume it
#[test]
fn records_the_identity_of_the_bytes_it_read() {
    let dir = ScratchDir::new("identity");
    let p = dir.write("a.md", b"hello\n");
    let loaded = load(&p).expect("load");
    assert_eq!(
        loaded.identity().len(),
        6,
        "identity must describe the bytes actually read"
    );
    assert!(!loaded.identity().is_empty());
}

// traceability: untraced - exercises editxr-document's BOM detection through the load boundary; the F-001 clause that would govern it also requires render, which this crate does not do
#[test]
fn a_bom_survives_into_the_encoding_policy() {
    let dir = ScratchDir::new("bom");
    let mut bytes = UTF8_BOM.to_vec();
    bytes.extend_from_slice(b"x\n");
    let p = dir.write("bom.md", &bytes);
    let loaded = load(&p).expect("load");
    assert_eq!(loaded.rope().encoding().bom(), Bom::Present);
}

// traceability: untraced - the positive control for the BOM test above, and untraced for the same reason it is
#[test]
fn a_file_without_a_bom_is_not_given_one() {
    // The positive control for `a_bom_survives_into_the_encoding_policy`: if
    // the policy reported Present unconditionally, this test is what catches it.
    let dir = ScratchDir::new("nobom");
    let p = dir.write("plain.md", b"x\n");
    let loaded = load(&p).expect("load");
    assert_eq!(loaded.rope().encoding().bom(), Bom::Absent);
}

// traceability: untraced - exercises editxr-document's line-ending detection through the load boundary; no F- clause covers detection alone without the render half
#[test]
fn crlf_is_detected_as_the_dominant_style() {
    let dir = ScratchDir::new("crlf");
    let p = dir.write("w.md", b"a\r\nb\r\nc\r\n");
    let loaded = load(&p).expect("load");
    assert_eq!(loaded.rope().line_endings().dominant(), LineEnding::CrLf);
}

// traceability: untraced - the positive control for the CRLF test above, and untraced for the same reason it is
#[test]
fn lf_is_detected_as_the_dominant_style() {
    // Positive control for the CRLF test above.
    let dir = ScratchDir::new("lf");
    let p = dir.write("u.md", b"a\nb\nc\n");
    let loaded = load(&p).expect("load");
    assert_eq!(loaded.rope().line_endings().dominant(), LineEnding::Lf);
}

#[test]
fn invalid_utf8_is_refused_and_the_file_is_left_alone() {
    // F-001-EVT-02: reject editable open and show encoding diagnostics WITHOUT
    // modifying the file. The second half is the one a test usually forgets, so
    // the original bytes are compared afterwards.
    let dir = ScratchDir::new("badutf8");
    let original: &[u8] = b"ok\xffbad\n";
    let p = dir.write("bad.md", original);

    let err = load(&p).expect_err("invalid UTF-8 must be refused");
    match err {
        FsError::Rejected {
            rejection: SourceRejection::InvalidUtf8 { valid_up_to },
            ..
        } => assert_eq!(
            valid_up_to, 2,
            "the diagnostic must locate the first bad byte"
        ),
        other => panic!("expected an InvalidUtf8 rejection, got {other:?}"),
    }
    assert_eq!(
        bytes_at(&p),
        original,
        "a refused open must not modify the file"
    );
    assert_eq!(
        dir.entries(),
        vec!["bad.md".to_string()],
        "and must leave nothing behind"
    );
}

#[test]
fn utf16_is_refused_by_its_bom() {
    let dir = ScratchDir::new("utf16");
    let original: &[u8] = &[0xFF, 0xFE, 0x61, 0x00];
    let p = dir.write("u16.md", original);

    let err = load(&p).expect_err("UTF-16 must be refused");
    match err {
        FsError::Rejected {
            rejection: SourceRejection::UnsupportedEncoding { bom, .. },
            ..
        } => assert!(
            bom,
            "a BOM identified this one, and the diagnostic should say so"
        ),
        other => panic!("expected an UnsupportedEncoding rejection, got {other:?}"),
    }
    assert_eq!(
        bytes_at(&p),
        original,
        "a refused open must not modify the file"
    );
}

#[test]
fn a_missing_file_is_not_found_rather_than_a_generic_io_error() {
    let dir = ScratchDir::new("missing");
    let err = load(dir.path().join("nope.md")).expect_err("must fail");
    assert!(
        matches!(err, FsError::NotFound { .. }),
        "a caller branches on this, so it must not be buried in Io: got {err:?}"
    );
}

#[test]
fn a_directory_is_refused_as_not_a_file() {
    // Without the explicit is_file() check this surfaces as a platform-specific
    // read error, and the message a user sees depends on the OS.
    let dir = ScratchDir::new("isdir");
    let err = load(dir.path()).expect_err("a directory is not a document");
    match err {
        FsError::NotAFile { kind, .. } => assert_eq!(kind, NotAFileKind::Directory),
        other => panic!("expected NotAFile, got {other:?}"),
    }
}

#[test]
fn the_error_always_names_the_path_it_concerns() {
    let dir = ScratchDir::new("errpath");
    let missing = dir.path().join("gone.md");
    let err = load(&missing).expect_err("must fail");
    assert_eq!(err.path(), missing.as_path());
    assert!(
        err.to_string().contains("gone.md"),
        "the rendered message must name the file: {err}"
    );
}
