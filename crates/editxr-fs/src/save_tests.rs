//! F-002 at the filesystem boundary.
//!
//! The load-bearing property is **round-trip byte identity**: a file opened and
//! saved without an edit must be byte-for-byte what it was. It is the single
//! assertion that covers BOM re-emission, line-ending preservation and the
//! write path at once, and it is the one a user notices immediately when it
//! breaks, because their diff fills with whitespace changes.
//!
//! Every refusal below is paired with the acceptance it must be told apart
//! from. `save_replaces_the_content_when_the_identity_matches` is the positive
//! control for all four conflict tests: without it, a `save` that refused
//! unconditionally would pass every one of them.

use editxr_document::{DocumentRope, UTF8_BOM};
use proptest::prelude::*;

use super::error::FsError;
use super::load::load;
use super::save::{
    save, save_core, save_inner, save_inner_with, save_new_noclobber, save_new_noclobber_inner,
    save_new_noclobber_with, save_with_fingerprint, save_with_streamed_fingerprint,
    unpredictable_temp_path, Expected,
};
use super::testutil::{bytes_at, ScratchDir};

/// Opens `original`, saves it back unedited, and returns what is on disk.
fn round_trip(label: &str, original: &[u8]) -> Vec<u8> {
    let dir = ScratchDir::new(label);
    let p = dir.write("doc.md", original);
    let loaded = load(&p).expect("load");
    save(&p, loaded.rope(), Expected::Existing(loaded.identity())).expect("save");
    bytes_at(&p)
}

#[test]
fn round_trip_preserves_lf_bytes_exactly() {
    let original: &[u8] = b"# H\n\npara\n\n- a\n- b\n";
    assert_eq!(round_trip("rt-lf", original), original);
}

#[test]
fn round_trip_preserves_crlf_bytes_exactly() {
    // The one users see first: saving a Windows file must not silently convert
    // every line in the diff.
    let original: &[u8] = b"# H\r\n\r\npara\r\n";
    assert_eq!(round_trip("rt-crlf", original), original);
}

#[test]
fn round_trip_preserves_a_bom() {
    let mut original = UTF8_BOM.to_vec();
    original.extend_from_slice(b"# H\n");
    assert_eq!(round_trip("rt-bom", &original), original);
}

#[test]
fn round_trip_does_not_add_a_bom_to_a_file_without_one() {
    // Positive control for the BOM test: a save that always emitted a BOM
    // would pass `round_trip_preserves_a_bom` and fail here.
    let original: &[u8] = b"# H\n";
    assert_eq!(round_trip("rt-nobom", original), original);
}

#[test]
fn round_trip_preserves_mixed_line_endings() {
    // Mixed endings are where a naive "normalise on write" implementation
    // shows up: it would rewrite the minority style to the dominant one.
    let original: &[u8] = b"a\r\nb\nc\r\n";
    assert_eq!(round_trip("rt-mixed", original), original);
}

#[test]
fn round_trip_preserves_a_file_with_no_trailing_newline() {
    let original: &[u8] = b"no trailing newline";
    assert_eq!(round_trip("rt-notrail", original), original);
}

#[test]
fn round_trip_preserves_an_empty_file() {
    assert_eq!(round_trip("rt-empty", b""), Vec::<u8>::new());
}

proptest! {
    /// Round-trip identity over arbitrary text, not just the cases I thought of.
    ///
    /// Inputs `editxr-document` legitimately refuses - a BOM-less byte pattern
    /// its bounded sniffer reads as UTF-16, for instance - are skipped rather
    /// than asserted on: this property is about the write path, and a refused
    /// open never reaches it.
    #[test]
    fn round_trip_is_byte_identical_for_any_text(text in ".{0,400}") {
        let bytes = text.as_bytes().to_vec();
        prop_assume!(DocumentRope::from_bytes(&bytes).is_ok());
        let dir = ScratchDir::new("rt-prop");
        let p = dir.write("doc.md", &bytes);
        let loaded = load(&p).expect("load");
        save(&p, loaded.rope(), Expected::Existing(loaded.identity())).expect("save");
        prop_assert_eq!(bytes_at(&p), bytes);
    }
}

#[test]
fn save_replaces_the_content_when_the_identity_matches() {
    // THE POSITIVE CONTROL for every conflict test below. A `save` that refused
    // unconditionally would pass all of them and fail only here.
    let dir = ScratchDir::new("replace");
    let p = dir.write("doc.md", b"old\n");
    let loaded = load(&p).expect("load");
    let new = DocumentRope::from_bytes(b"new content\n").expect("decode");

    let identity = save(&p, &new, Expected::Existing(loaded.identity())).expect("save");
    assert_eq!(bytes_at(&p), b"new content\n".to_vec());
    assert_eq!(
        identity.len(),
        12,
        "the returned identity must describe what was written"
    );
}

#[test]
fn save_refuses_a_target_that_changed_and_leaves_it_alone() {
    let dir = ScratchDir::new("changed");
    let p = dir.write("doc.md", b"old\n");
    let loaded = load(&p).expect("load");

    // Something else writes a different length, so the refusal does not depend
    // on filesystem timestamp granularity.
    std::fs::write(&p, b"changed by someone else\n").expect("external write");

    let new = DocumentRope::from_bytes(b"mine\n").expect("decode");
    let err = save(&p, &new, Expected::Existing(loaded.identity())).expect_err("must refuse");
    assert!(matches!(err, FsError::Conflict { .. }), "got {err:?}");
    assert_eq!(
        bytes_at(&p),
        b"changed by someone else\n".to_vec(),
        "a refused save must not overwrite the other writer"
    );
}

#[test]
fn save_refuses_a_target_that_was_deleted() {
    let dir = ScratchDir::new("deleted");
    let p = dir.write("doc.md", b"old\n");
    let loaded = load(&p).expect("load");
    std::fs::remove_file(&p).expect("external delete");

    let new = DocumentRope::from_bytes(b"mine\n").expect("decode");
    let err = save(&p, &new, Expected::Existing(loaded.identity())).expect_err("must refuse");
    match err {
        FsError::Conflict { found, .. } => {
            assert!(
                found.is_none(),
                "a deleted target must report no found identity"
            );
        }
        other => panic!("expected Conflict, got {other:?}"),
    }
    assert!(!p.exists(), "a refused save must not resurrect the file");
}

#[cfg(unix)]
#[test]
fn save_refuses_a_target_that_was_swapped_for_another_file_of_the_same_length() {
    // F-002-UNW-02's "target has been swapped". Length and mtime can both
    // match; the inode is what catches it.
    let dir = ScratchDir::new("swapped");
    let p = dir.write("doc.md", b"aaaa\n");
    let loaded = load(&p).expect("load");

    let other = dir.write("other.md", b"bbbb\n");
    std::fs::rename(&other, &p).expect("swap the file underneath");

    let new = DocumentRope::from_bytes(b"mine\n").expect("decode");
    let err = save(&p, &new, Expected::Existing(loaded.identity())).expect_err("must refuse");
    assert!(matches!(err, FsError::Conflict { .. }), "got {err:?}");
    assert_eq!(
        bytes_at(&p),
        b"bbbb\n".to_vec(),
        "the swapped-in file must be untouched"
    );
}

#[test]
fn save_new_creates_a_file_that_did_not_exist() {
    let dir = ScratchDir::new("new");
    let p = dir.path().join("fresh.md");
    let rope = DocumentRope::from_bytes(b"fresh\n").expect("decode");
    save(&p, &rope, Expected::New).expect("save");
    assert_eq!(bytes_at(&p), b"fresh\n".to_vec());
}

#[test]
fn save_new_refuses_a_path_that_already_exists() {
    // Positive control is `save_new_creates_a_file_that_did_not_exist`.
    let dir = ScratchDir::new("newexists");
    let p = dir.write("taken.md", b"someone elses file\n");
    let rope = DocumentRope::from_bytes(b"mine\n").expect("decode");

    let err = save(&p, &rope, Expected::New).expect_err("must refuse");
    assert!(matches!(err, FsError::AlreadyExists { .. }), "got {err:?}");
    assert_eq!(
        bytes_at(&p),
        b"someone elses file\n".to_vec(),
        "must not clobber it"
    );
}

#[test]
fn a_successful_save_leaves_no_temporary_behind() {
    let dir = ScratchDir::new("notemp-ok");
    let p = dir.write("doc.md", b"old\n");
    let loaded = load(&p).expect("load");
    let new = DocumentRope::from_bytes(b"new\n").expect("decode");
    save(&p, &new, Expected::Existing(loaded.identity())).expect("save");
    assert_eq!(
        dir.entries(),
        vec!["doc.md".to_string()],
        "the temp must have been renamed away, not left beside the document"
    );
}

#[test]
fn a_refused_save_leaves_no_temporary_behind() {
    // NOT the TempGuard control, though it said it was at b308080. This
    // conflict is caught at step 1, BEFORE any temp is created, so deleting
    // TempGuard::drop leaves it green - review proved exactly that (F-65-03).
    // It still earns its place: it pins that an early refusal writes nothing
    // and litters nothing. The real TempGuard control is
    // `a_change_after_the_temp_is_written_is_still_refused`, below.
    let dir = ScratchDir::new("notemp-conflict");
    let p = dir.write("doc.md", b"old\n");
    let loaded = load(&p).expect("load");
    std::fs::write(&p, b"externally changed\n").expect("external write");

    let new = DocumentRope::from_bytes(b"mine\n").expect("decode");
    let _ = save(&p, &new, Expected::Existing(loaded.identity())).expect_err("must refuse");

    assert_eq!(
        dir.entries(),
        vec!["doc.md".to_string()],
        "a refused save must not litter the user's directory"
    );
}

#[cfg(unix)]
#[test]
fn save_preserves_the_files_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let dir = ScratchDir::new("mode");
    let p = dir.write("private.md", b"secret\n");
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).expect("chmod");

    let loaded = load(&p).expect("load");
    let new = DocumentRope::from_bytes(b"still secret\n").expect("decode");
    save(&p, &new, Expected::Existing(loaded.identity())).expect("save");

    let mode = std::fs::metadata(&p).expect("stat").permissions().mode() & 0o777;
    assert_eq!(
        mode, 0o600,
        "write-then-rename must carry the mode across, or a private file \
         silently becomes umask-visible on first save"
    );
}

// ---------------------------------------------------------------------------
// The controls the b308080 review required. Each one exists because a cut was
// replayed and the suite stayed green.
// ---------------------------------------------------------------------------

/// F-65-02 and F-65-03, which are one blind spot: no test could reach the code
/// that runs AFTER the temporary is written.
///
/// Every conflict fixture above changes the target before `save` is called, so
/// step 1 catches them and steps 2-4 are never exercised. This drives the
/// change through the seam instead, so it lands after the temp is on disk and
/// before the pre-rename check.
///
/// **It must red on two independent cuts**: remove the second identity check
/// and the save succeeds, so `expect_err` fails; remove `TempGuard::drop` and
/// the temporary survives, so the directory assertion fails.
#[test]
fn a_change_after_the_temp_is_written_is_still_refused() {
    let dir = ScratchDir::new("late-conflict");
    let p = dir.write("doc.md", b"old\n");
    let loaded = load(&p).expect("load");
    let new = DocumentRope::from_bytes(b"mine\n").expect("decode");

    let err = save_inner(&p, &new, Expected::Existing(loaded.identity()), || {
        // Lands between the temp write and the pre-rename check. A different
        // length, so the refusal does not rest on timestamp granularity.
        std::fs::write(&p, b"landed between the checks\n").expect("late external write");
    })
    .expect_err("a change after the temp is written must still be refused");

    assert!(matches!(err, FsError::Conflict { .. }), "got {err:?}");
    assert_eq!(
        bytes_at(&p),
        b"landed between the checks\n".to_vec(),
        "the late writer must not be overwritten"
    );
    assert_eq!(
        dir.entries(),
        vec!["doc.md".to_string()],
        "and the temporary must have been removed on the way out"
    );
}

/// The positive control for the seam itself.
///
/// Without it, a `save_inner` that refused whenever a seam was supplied would
/// pass the test above for entirely the wrong reason.
#[test]
fn the_seam_does_not_by_itself_cause_a_refusal() {
    let dir = ScratchDir::new("seam-noop");
    let p = dir.write("doc.md", b"old\n");
    let loaded = load(&p).expect("load");
    let new = DocumentRope::from_bytes(b"mine\n").expect("decode");

    let mut fired = false;
    save_inner(&p, &new, Expected::Existing(loaded.identity()), || {
        fired = true;
    })
    .expect("a seam that changes nothing must not change the outcome");

    assert!(
        fired,
        "the seam must actually be called, or the test above proves nothing"
    );
    assert_eq!(bytes_at(&p), b"mine\n".to_vec());
}

/// F-65-01, the P1. Saving a document opened through a symlink replaced the
/// LINK with a regular file and left the document untouched.
#[cfg(unix)]
#[test]
fn saving_through_a_symlink_preserves_the_link_and_writes_the_target() {
    use std::os::unix::fs::symlink;

    let dir = ScratchDir::new("symlink");
    let target = dir.write("target.md", b"original\n");
    let link = dir.path().join("link.md");
    symlink(&target, &link).expect("create the symlink");

    let loaded = load(&link).expect("load through the link");
    assert_eq!(
        loaded.resolved_path(),
        std::fs::canonicalize(&target)
            .expect("canonicalize")
            .as_path(),
        "the load must report the file it actually read"
    );

    let new = DocumentRope::from_bytes(b"edited\n").expect("decode");
    save(&link, &new, Expected::Existing(loaded.identity())).expect("save through the link");

    assert!(
        std::fs::symlink_metadata(&link)
            .expect("lstat the link")
            .file_type()
            .is_symlink(),
        "the link must survive the save; replacing it is F-65-01"
    );
    assert_eq!(
        bytes_at(&target),
        b"edited\n".to_vec(),
        "and the TARGET must be the file that received the bytes"
    );
}

/// A link repointed between load and save must fail closed rather than write
/// silently to a file the user never opened.
#[cfg(unix)]
#[test]
fn a_symlink_retargeted_between_load_and_save_is_a_conflict() {
    use std::os::unix::fs::symlink;

    let dir = ScratchDir::new("retarget");
    let a = dir.write("a.md", b"aaaa\n");
    let b = dir.write("b.md", b"bbbb\n");
    let link = dir.path().join("link.md");
    symlink(&a, &link).expect("create the symlink");

    let loaded = load(&link).expect("load through the link");

    // Same length on both targets, so only the inode separates them.
    std::fs::remove_file(&link).expect("unlink");
    symlink(&b, &link).expect("re-point the link");

    let new = DocumentRope::from_bytes(b"mine\n").expect("decode");
    let err = save(&link, &new, Expected::Existing(loaded.identity()))
        .expect_err("a retargeted link must be refused");

    assert!(matches!(err, FsError::Conflict { .. }), "got {err:?}");
    assert_eq!(
        bytes_at(&a),
        b"aaaa\n".to_vec(),
        "the original target is untouched"
    );
    assert_eq!(bytes_at(&b), b"bbbb\n".to_vec(), "and so is the new one");
}

/// A symlink pointing at nothing is a failed open, not a save target.
#[cfg(unix)]
#[test]
fn a_broken_symlink_is_not_found_rather_than_opened() {
    use std::os::unix::fs::symlink;

    let dir = ScratchDir::new("broken-link");
    let link = dir.path().join("dangling.md");
    symlink(dir.path().join("does-not-exist.md"), &link).expect("create the dangling link");

    let err = load(&link).expect_err("a dangling link has no document behind it");
    assert!(matches!(err, FsError::NotFound { .. }), "got {err:?}");
}

// traceability: untraced - #253 OQ11 the no-clobber publish is atomic: a destination created between the temp write and the publish is never modified
#[test]
fn noclobber_publish_never_modifies_a_destination_created_mid_save() {
    let dir = ScratchDir::new("noclobber-race");
    let dest = dir.path().join("copy.md");
    let rope = DocumentRope::from_bytes(b"mine\n").unwrap();
    let err = save_new_noclobber_inner(&dest, &rope, || {
        std::fs::write(&dest, b"theirs\n").unwrap();
    })
    .expect_err("a destination that appeared mid-save must be refused");
    assert!(matches!(err, FsError::AlreadyExists { .. }), "got {err:?}");
    assert_eq!(bytes_at(&dest), b"theirs\n");
    let leftovers = std::fs::read_dir(dir.path()).unwrap().count();
    assert_eq!(leftovers, 1, "the temporary must be removed");
}

// traceability: untraced - #253 OQ11 positive control for the no-clobber publish
#[test]
fn noclobber_publish_writes_a_fresh_destination_and_removes_the_temp() {
    let dir = ScratchDir::new("noclobber-fresh");
    let dest = dir.path().join("copy.md");
    let rope = DocumentRope::from_bytes(b"mine\n").unwrap();
    save_new_noclobber_inner(&dest, &rope, || {}).expect("fresh destination");
    assert_eq!(bytes_at(&dest), b"mine\n");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

// ---- #253 OQ11 security: the no-clobber temp is created exclusively --------

/// Name source for tests: hands out `names` in order, then fresh unique names.
fn names_then_unique(
    names: Vec<std::path::PathBuf>,
) -> impl FnMut(&std::path::Path) -> Result<std::path::PathBuf, FsError> {
    let mut queue = names.into_iter();
    move |target| match queue.next() {
        Some(p) => Ok(p),
        None => unpredictable_temp_path(target),
    }
}

fn copy_with(
    dest: &std::path::Path,
    names: Vec<std::path::PathBuf>,
) -> Result<crate::identity::FileIdentity, FsError> {
    save_new_noclobber_with(
        dest,
        |w| {
            use std::io::Write;
            w.write_all(b"mine\n")
        },
        || {},
        names_then_unique(names),
    )
}

// Windows note: creating a symlink needs a privilege CI may lack, so the
// symlink tests are unix-only; the O_EXCL-equivalent (CREATE_NEW) semantics are
// the same std call and are covered on Windows by the non-symlink tests.
// traceability: untraced - #253 OQ11 a symlink planted at the temp name is never followed or truncated
#[cfg(unix)]
#[test]
fn noclobber_temp_never_follows_a_symlink_planted_at_the_temp_name() {
    use std::os::unix::fs::symlink;
    let dir = ScratchDir::new("noclobber-symlink");
    let victim = dir.write("victim.txt", b"precious victim bytes\n");
    let planted = dir.path().join(".planted-tmp");
    symlink(&victim, &planted).unwrap();
    let dest = dir.path().join("copy.md");

    copy_with(&dest, vec![planted.clone()]).expect("retry with a fresh name succeeds");

    assert_eq!(
        bytes_at(&victim),
        b"precious victim bytes\n",
        "victim untouched"
    );
    assert_eq!(bytes_at(&dest), b"mine\n");
    assert!(
        std::fs::symlink_metadata(&planted)
            .unwrap()
            .file_type()
            .is_symlink(),
        "the attacker's link is left alone, not followed and not deleted"
    );
}

// traceability: untraced - #253 OQ11 when every temp name is taken by a symlink the copy fails cleanly with no clobber
#[cfg(unix)]
#[test]
fn noclobber_temp_fails_cleanly_when_every_name_is_a_planted_symlink() {
    use std::os::unix::fs::symlink;
    let dir = ScratchDir::new("noclobber-symlink-all");
    let victim = dir.write("victim.txt", b"precious victim bytes\n");
    let planted: Vec<_> = (0..16)
        .map(|i| {
            let p = dir.path().join(format!(".planted-{i}"));
            symlink(&victim, &p).unwrap();
            p
        })
        .collect();
    let dest = dir.path().join("copy.md");

    let err = copy_with(&dest, planted).expect_err("no name is usable");
    assert!(
        matches!(err, FsError::Io { .. } | FsError::PermissionDenied { .. }),
        "got {err:?}"
    );
    assert_eq!(bytes_at(&victim), b"precious victim bytes\n");
    assert!(!dest.exists(), "nothing published");
}

// traceability: untraced - #253 OQ11 a dangling symlink at the temp name is not followed (its target is not created)
#[cfg(unix)]
#[test]
fn noclobber_temp_does_not_create_through_a_dangling_symlink() {
    use std::os::unix::fs::symlink;
    let dir = ScratchDir::new("noclobber-dangling");
    let ghost = dir.path().join("ghost-target.txt");
    let planted = dir.path().join(".planted-dangling");
    symlink(&ghost, &planted).unwrap();
    let dest = dir.path().join("copy.md");

    copy_with(&dest, vec![planted]).expect("retry with a fresh name succeeds");

    assert!(!ghost.exists(), "the dangling target must not be created");
    assert_eq!(bytes_at(&dest), b"mine\n");
}

// traceability: untraced - #253 OQ11 the temp (and so the published copy) is private, 0o600 from creation
#[cfg(unix)]
#[test]
fn noclobber_temp_is_mode_0600_before_any_data_is_written() {
    use std::os::unix::fs::PermissionsExt;
    let dir = ScratchDir::new("noclobber-mode");
    let dest = dir.path().join("copy.md");
    let seen = std::cell::Cell::new(0u32);
    save_new_noclobber_with(
        &dest,
        |w| {
            seen.set(w.get_ref().metadata()?.permissions().mode() & 0o777);
            Ok(())
        },
        || {},
        unpredictable_temp_path,
    )
    .unwrap();
    assert_eq!(
        seen.get(),
        0o600,
        "mode at the moment before the first byte"
    );
    assert_eq!(
        std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

// traceability: untraced - #253 OQ11 the temp is removed when the write fails
#[test]
fn noclobber_temp_is_removed_on_a_write_error() {
    let dir = ScratchDir::new("noclobber-write-err");
    let dest = dir.path().join("copy.md");
    let err = save_new_noclobber_with(
        &dest,
        |w| {
            use std::io::Write;
            w.write_all(b"partial")?;
            Err(std::io::Error::other("injected write failure"))
        },
        || {},
        unpredictable_temp_path,
    )
    .expect_err("a failed write is an error");
    assert!(matches!(err, FsError::Io { .. }), "got {err:?}");
    assert!(
        dir.entries().is_empty(),
        "no temp left: {:?}",
        dir.entries()
    );
}

// traceability: untraced - #253 OQ11 two sequential copies do not collide and temp names differ
#[test]
fn noclobber_sequential_copies_do_not_collide() {
    let dir = ScratchDir::new("noclobber-seq");
    let a = dir.path().join("a.md");
    let b = dir.path().join("b.md");
    copy_with(&a, vec![]).unwrap();
    copy_with(&b, vec![]).unwrap();
    assert_eq!(bytes_at(&a), b"mine\n");
    assert_eq!(bytes_at(&b), b"mine\n");
    assert_eq!(dir.entries(), vec!["a.md".to_string(), "b.md".to_string()]);
    let n1 = unpredictable_temp_path(&a).unwrap();
    let n2 = unpredictable_temp_path(&a).unwrap();
    assert_ne!(n1, n2, "back-to-back names must differ");
}

// traceability: untraced - #253 OQ11 a maximal-length destination name still gets a legal temp name
#[test]
fn noclobber_long_destination_name_still_copies() {
    let dir = ScratchDir::new("noclobber-long");
    let dest = dir.path().join(format!("{}.md", "n".repeat(240)));
    copy_with(&dest, vec![])
        .expect("a 243-byte name is legal and must not make the temp name overflow");
    assert_eq!(bytes_at(&dest), b"mine\n");
}

const COLLISION_WINDOW_FIXTURE_MARGIN: std::time::Duration =
    std::time::Duration::from_secs(60 * 60);

/// Pins `path`'s fixture mtime to `base_now + COLLISION_WINDOW_FIXTURE_MARGIN`
/// so `FileIdentity::is_within_collision_window` is controlled by the pinned
/// fixture timestamp rather than wall-clock scheduling across temp writes,
/// `sync_all`, `after_temp`, and pre-rename validation.
fn set_fixture_mtime_inside_window_at(
    path: &std::path::Path,
    base_now: std::time::SystemTime,
) -> std::time::SystemTime {
    let fixture_mtime = base_now + COLLISION_WINDOW_FIXTURE_MARGIN;
    let file = std::fs::File::options()
        .write(true)
        .open(path)
        .expect("open fixture to set mtime inside the window");
    file.set_modified(fixture_mtime)
        .expect("set fixture mtime inside the window");
    file.sync_all().expect("sync fixture mtime");
    std::fs::metadata(path)
        .expect("stat fixture")
        .modified()
        .expect("fixture mtime")
}

fn set_fixture_mtime_inside_window(path: &std::path::Path) -> std::time::SystemTime {
    set_fixture_mtime_inside_window_at(path, std::time::SystemTime::now())
}

// traceability: untraced - R253FP-01, R253FP-02 pre-rename save check refuses same-length same-mtime external write (#253)
// mutant: set_fixture_mtime_inside_window leaving real write time under stall or setting mtime outside the window lets save succeed without conflict
#[test]
fn r253fp_01_02_pre_rename_seam_refuses_same_size_same_mtime_external_write() {
    use std::io::Write;

    let dir = ScratchDir::new("r253fp-late-collision");
    let p = dir.write("doc.md", b"before\n");
    let mtime = set_fixture_mtime_inside_window(&p);
    let loaded = load(&p).expect("load");
    let new = DocumentRope::from_bytes(b"edited\n").expect("decode");

    let err = save_inner(&p, &new, Expected::Existing(loaded.identity()), || {
        let mut f = std::fs::File::options()
            .write(true)
            .truncate(true)
            .open(&p)
            .expect("open target in place");
        f.write_all(b"theirs\n").expect("write same-length bytes");
        f.sync_all().expect("sync");
        f.set_modified(mtime).expect("restore identical mtime");
    })
    .expect_err("a same-length same-mtime write before rename must be refused");

    assert!(matches!(err, FsError::Conflict { .. }), "got {err:?}");
    assert_eq!(
        bytes_at(&p),
        b"theirs\n".to_vec(),
        "external writer's bytes must survive"
    );
    assert_eq!(
        dir.entries(),
        vec!["doc.md".to_string()],
        "temporary file must be cleaned up on conflict"
    );
}

// traceability: untraced - R253FP-03, R253FP-05 saving 2 MiB and 50 MiB files outside collision window succeeds with zero content reads (#253)
#[test]
fn r253fp_03_05_save_2mib_and_50mib_outside_collision_window_succeeds_with_zero_reads() {
    use std::time::{Duration, SystemTime};

    let dir = ScratchDir::new("r253fp-large-outside-window");
    let old_mtime =
        SystemTime::now() - super::identity::IDENTITY_COLLISION_WINDOW - Duration::from_secs(30);

    for (name, size) in [
        ("two_mib.md", 2 * 1024 * 1024usize),
        ("fifty_mib.md", 50 * 1024 * 1024usize),
    ] {
        let mut initial = vec![b'a'; size - 1];
        initial.push(b'\n');
        let p = dir.write(name, &initial);
        std::fs::File::options()
            .write(true)
            .open(&p)
            .expect("open")
            .set_modified(old_mtime)
            .expect("set old mtime");

        let loaded = load(&p).expect("load large file");
        assert_eq!(
            loaded.identity().content_sha256(),
            Some(super::identity::content_fingerprint(&initial)),
            "loaded identity must carry SHA-256 of in-memory bytes without size cap"
        );

        let mut updated_bytes = initial;
        updated_bytes[0] = b'Z';
        let updated_rope = DocumentRope::from_bytes(&updated_bytes).expect("decode updated");

        let mut reads = 0usize;
        let saved_id = save_with_fingerprint(
            &p,
            &updated_rope,
            Expected::Existing(loaded.identity()),
            || {},
            |target| {
                reads += 1;
                super::identity::file_content_fingerprint(target)
            },
        )
        .expect("save outside collision window must succeed");

        assert_eq!(
            reads, 0,
            "{name} outside collision window must perform zero content reads (R253FP-03)"
        );
        assert_eq!(saved_id.len(), size as u64);
        assert_eq!(
            saved_id.content_sha256(),
            Some(super::identity::content_fingerprint(&updated_bytes)),
            "saved identity must carry SHA-256 of written bytes (R253FP-05)"
        );
        std::fs::remove_file(&p).expect("clean up large fixture");
    }
}

// traceability: untraced - R253FP-03, R253FP-05 over-cap (>1 MiB) file inside collision window saves without conflict and with zero content reads (#253)
// mutant: set_fixture_mtime_inside_window leaving real write time under stall or setting mtime outside the window fails the inside-window precondition
#[test]
fn r253fp_03_05_save_over_cap_inside_collision_window_succeeds_without_conflict() {
    let dir = ScratchDir::new("r253fp-large-inside-window");
    let size = 2 * 1024 * 1024usize;
    let mut initial = vec![b'b'; size - 1];
    initial.push(b'\n');
    let p = dir.write("over_cap.md", &initial);
    set_fixture_mtime_inside_window(&p);

    let loaded = load(&p).expect("load over-cap file");
    assert!(
        loaded
            .identity()
            .is_within_collision_window(std::time::SystemTime::now()),
        "precondition: freshly written file must be inside collision window"
    );

    let mut updated_bytes = initial;
    updated_bytes[0] = b'Y';
    let updated_rope = DocumentRope::from_bytes(&updated_bytes).expect("decode updated");

    // Not vacuous (R253D-03): save_with_fingerprint intercepts only the unstreamed <= 1 MiB
    // file_content_fingerprint reader, which cannot be called for a >1 MiB file (the bounded
    // streamed reader runs for the initial and fresh final checks in
    // r253d_01_03_04_save_above_1mib_inside_collision_window_streams_initial_and_fresh_final_checks;
    // contrast the <= 1 MiB filesystem witnesses below).
    let mut reads = 0usize;
    let saved_id = save_with_fingerprint(
        &p,
        &updated_rope,
        Expected::Existing(loaded.identity()),
        || {},
        |target| {
            reads += 1;
            super::identity::file_content_fingerprint(target)
        },
    )
    .expect("over-cap file inside collision window must save via streamed fingerprint");

    assert_eq!(
        reads, 0,
        "over-cap file inside collision window must not invoke the unstreamed <= 1 MiB fingerprint reader"
    );
    assert_eq!(
        saved_id.content_sha256(),
        Some(super::identity::content_fingerprint(&updated_bytes))
    );

    // Also verify save_new_noclobber populates content_sha256 so a follow-up Existing save succeeds.
    let copy_path = dir.path().join("published.md");
    let small_rope = DocumentRope::from_bytes(b"published\n").expect("decode small");
    let published_id = save_new_noclobber(&copy_path, &small_rope).expect("noclobber save");
    assert_eq!(
        published_id.content_sha256(),
        Some(super::identity::content_fingerprint(b"published\n"))
    );
    let follow_up = DocumentRope::from_bytes(b"next\n").expect("decode next");
    save(&copy_path, &follow_up, Expected::Existing(published_id))
        .expect("follow-up Existing save after save_new_noclobber must succeed");
}

// ---- #253 R5: the main save path writes through a private, exclusive temp ----

fn save_with_names(
    p: &std::path::Path,
    expected: Expected,
    names: Vec<std::path::PathBuf>,
) -> Result<crate::identity::FileIdentity, FsError> {
    let new = DocumentRope::from_bytes(b"new\n").expect("decode");
    save_inner_with(p, &new, expected, || {}, names_then_unique(names))
}

// traceability: untraced - R5-SAVE-01 the Existing save temp is mode 0600 before the first byte
#[cfg(unix)]
#[test]
fn existing_save_temp_is_mode_0600_before_the_first_byte() {
    use std::os::unix::fs::PermissionsExt;
    let dir = ScratchDir::new("r5-mode");
    let p = dir.write("doc.md", b"old\n");
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
    let loaded = load(&p).expect("load");
    let seen = std::cell::Cell::new(0u32);
    save_core(
        &p,
        |w| {
            use std::io::Write;
            seen.set(w.get_ref().metadata()?.permissions().mode() & 0o777);
            w.write_all(b"new\n")
        },
        Expected::Existing(loaded.identity()),
        || {},
        unpredictable_temp_path,
    )
    .expect("save");
    assert_eq!(seen.get(), 0o600, "temp mode before the first byte");
    assert_eq!(
        std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
        0o644,
        "the original's mode is still carried over"
    );
}

// traceability: untraced - R5-SAVE-02 a symlink planted at the temp name is not written through
#[cfg(unix)]
#[test]
fn save_does_not_write_through_a_symlink_planted_at_the_temp_name() {
    use std::os::unix::fs::symlink;
    let dir = ScratchDir::new("r5-symlink");
    let p = dir.write("doc.md", b"old\n");
    let victim = dir.write("victim.txt", b"precious victim bytes\n");
    let planted = dir.path().join(".planted-tmp");
    symlink(&victim, &planted).unwrap();
    let loaded = load(&p).expect("load");

    save_with_names(
        &p,
        Expected::Existing(loaded.identity()),
        vec![planted.clone()],
    )
    .expect("second name succeeds");

    assert_eq!(bytes_at(&victim), b"precious victim bytes\n");
    assert_eq!(bytes_at(&p), b"new\n");
    assert!(std::fs::symlink_metadata(&planted)
        .unwrap()
        .file_type()
        .is_symlink());
}

// traceability: untraced - R5-SAVE-02 a taken temp name (plain file, dangling link) is retried and left alone
#[cfg(unix)]
#[test]
fn save_retries_a_fresh_temp_name_when_the_first_is_taken() {
    use std::os::unix::fs::symlink;
    let dir = ScratchDir::new("r5-retry");
    let p = dir.write("doc.md", b"old\n");
    let taken = dir.write(".taken-tmp", b"someone elses temp\n");
    let ghost = dir.path().join("ghost.txt");
    let dangling = dir.path().join(".dangling-tmp");
    symlink(&ghost, &dangling).unwrap();
    let loaded = load(&p).expect("load");

    save_with_names(
        &p,
        Expected::Existing(loaded.identity()),
        vec![taken.clone(), dangling.clone()],
    )
    .expect("third name succeeds");

    assert_eq!(bytes_at(&p), b"new\n");
    assert_eq!(bytes_at(&taken), b"someone elses temp\n");
    assert!(!ghost.exists(), "dangling target must not be created");
    assert!(std::fs::symlink_metadata(&dangling).is_ok());
}

// traceability: untraced - R5-SAVE-02 when all 16 names are taken the save fails cleanly
#[cfg(unix)]
#[test]
fn save_fails_cleanly_when_every_temp_name_is_taken() {
    use std::os::unix::fs::symlink;
    let dir = ScratchDir::new("r5-all-taken");
    let p = dir.write("doc.md", b"old\n");
    let victim = dir.write("victim.txt", b"precious victim bytes\n");
    let planted: Vec<_> = (0..16)
        .map(|i| {
            let l = dir.path().join(format!(".planted-{i}"));
            symlink(&victim, &l).unwrap();
            l
        })
        .collect();
    let loaded = load(&p).expect("load");

    let err = save_with_names(&p, Expected::Existing(loaded.identity()), planted)
        .expect_err("no name usable");
    assert!(
        matches!(err, FsError::Io { .. } | FsError::PermissionDenied { .. }),
        "got {err:?}"
    );
    assert_eq!(bytes_at(&victim), b"precious victim bytes\n");
    assert_eq!(bytes_at(&p), b"old\n", "target untouched");
}

// traceability: untraced - R5-SAVE-03 a 255-byte target name saves
#[test]
fn save_succeeds_for_a_255_byte_file_name() {
    let dir = ScratchDir::new("r5-long");
    let name = format!("{}.md", "n".repeat(252));
    assert_eq!(name.len(), 255);
    let p = dir.path().join(&name);
    if std::fs::write(&p, b"old\n").is_err() {
        eprintln!("skipped: this filesystem refuses a 255-byte file name");
        return;
    }
    let loaded = load(&p).expect("load");
    let new = DocumentRope::from_bytes(b"new\n").expect("decode");
    save(&p, &new, Expected::Existing(loaded.identity())).expect("255-byte name saves");
    assert_eq!(bytes_at(&p), b"new\n");
    assert_eq!(dir.entries(), vec![name], "no temp remains");
    let temp = unpredictable_temp_path(&p).unwrap();
    assert!(temp.file_name().unwrap().len() < 255);
}

// traceability: untraced - R5-SAVE-05 a New save has the mode a plain create gets under the same umask
#[cfg(unix)]
#[test]
fn new_file_save_mode_matches_a_plain_create() {
    use std::os::unix::fs::PermissionsExt;
    let dir = ScratchDir::new("r5-newmode");
    let plain = dir.write("plain.md", b"x\n");
    let p = dir.path().join("fresh.md");
    save(
        &p,
        &DocumentRope::from_bytes(b"new\n").unwrap(),
        Expected::New,
    )
    .expect("save");
    let mode = |f: &std::path::Path| std::fs::metadata(f).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&p), mode(&plain), "umask-default, not 0600");
}

// traceability: untraced - R5-SAVE-06 refused, failed and crashed saves leave no temp and the original intact
#[test]
fn refused_and_failed_saves_leave_no_temporary_behind() {
    let dir = ScratchDir::new("r5-notemp");
    let p = dir.write("doc.md", b"old\n");
    let loaded = load(&p).expect("load");

    // Crash mid-write: partial bytes written, then the write fails.
    let err = save_core(
        &p,
        |w| {
            use std::io::Write;
            w.write_all(b"partial")?;
            Err(std::io::Error::other("injected crash"))
        },
        Expected::Existing(loaded.identity()),
        || {},
        unpredictable_temp_path,
    )
    .expect_err("failed write");
    assert!(matches!(err, FsError::Io { .. }), "got {err:?}");
    assert_eq!(bytes_at(&p), b"old\n", "original intact");
    assert_eq!(dir.entries(), vec!["doc.md".to_string()]);

    // Refused after the temp exists (target changes via the seam).
    let new = DocumentRope::from_bytes(b"mine\n").unwrap();
    let pc = p.clone();
    save_inner_with(
        &p,
        &new,
        Expected::Existing(loaded.identity()),
        move || std::fs::write(&pc, b"externally changed, longer\n").unwrap(),
        unpredictable_temp_path,
    )
    .expect_err("refused");
    assert_eq!(dir.entries(), vec!["doc.md".to_string()]);
}

// ---- #253 r253b: streamed bounded-buffer fingerprint for files over 1 MiB inside the collision window ----

// traceability: untraced - R253B-01 save above 1 MiB inside the collision window compares a streamed fingerprint and refuses same-length in-place edits as a conflict (#253)
// mutant: set_fixture_mtime_inside_window leaving real write time under stall or setting mtime outside the window fails the inside-window precondition or skips the streamed conflict check
#[test]
fn r253b_01_save_above_1mib_inside_collision_window_refuses_in_place_same_length_modification() {
    use std::io::{Seek, SeekFrom, Write};

    let dir = ScratchDir::new("r253b-01-large-conflict");
    let size = 2 * 1024 * 1024usize;
    let mut initial = vec![b'a'; size - 1];
    initial.push(b'\n');
    let p = dir.write("two_mib.md", &initial);
    let mtime = set_fixture_mtime_inside_window(&p);

    let loaded = load(&p).expect("load 2 MiB file");
    assert!(
        loaded.identity().len() > super::identity::MAX_FINGERPRINT_BYTES,
        "precondition: fixture must exceed 1 MiB"
    );
    assert!(
        loaded
            .identity()
            .is_within_collision_window(std::time::SystemTime::now()),
        "precondition: fixture must be inside the 2 s collision window"
    );

    // Another writer modifies one byte in place without changing length or mtime.
    {
        let mut f = std::fs::File::options()
            .write(true)
            .open(&p)
            .expect("open target in place");
        f.seek(SeekFrom::Start(1_500_000)).expect("seek");
        f.write_all(b"X").expect("overwrite one byte in place");
        f.sync_all().expect("sync");
        f.set_modified(mtime).expect("restore identical mtime");
    }
    assert_eq!(
        super::identity::FileIdentity::from_metadata(&std::fs::metadata(&p).expect("stat")),
        loaded.identity(),
        "precondition: cheap metadata identity (len, mtime, ino) must still match"
    );

    let mut user_bytes = initial.clone();
    user_bytes[0] = b'U';
    let user_rope = DocumentRope::from_bytes(&user_bytes).expect("decode user edit");

    let err = save(&p, &user_rope, Expected::Existing(loaded.identity()))
        .expect_err("same-length same-mtime edit of a 2 MiB file inside the window must conflict");
    assert!(matches!(err, FsError::Conflict { .. }), "got {err:?}");

    let disk = bytes_at(&p);
    assert_eq!(disk.len(), size);
    assert_eq!(
        disk[0], b'a',
        "user edit must not overwrite the target file"
    );
    assert_eq!(
        disk[1_500_000], b'X',
        "external writer's byte must survive on disk"
    );
    assert_eq!(
        dir.entries(),
        vec!["two_mib.md".to_string()],
        "no temporary file may remain after conflict"
    );

    // Also verify the pre-rename check (after_temp seam) catches a late in-place change on a >1 MiB file.
    let reloaded = load(&p).expect("reload 2 MiB file");
    let reloaded_mtime = std::fs::metadata(&p)
        .expect("stat")
        .modified()
        .expect("mtime");
    let pc = p.clone();
    let late_err = save_inner(
        &p,
        &user_rope,
        Expected::Existing(reloaded.identity()),
        move || {
            let mut f = std::fs::File::options()
                .write(true)
                .open(&pc)
                .expect("open target in place at seam");
            f.seek(SeekFrom::Start(1_500_000)).expect("seek");
            f.write_all(b"Z").expect("overwrite one byte at seam");
            f.sync_all().expect("sync");
            f.set_modified(reloaded_mtime + std::time::Duration::from_millis(1))
                .expect("advance mtime at seam");
        },
    )
    .expect_err("late in-place change before rename on a 2 MiB file must conflict");
    assert!(
        matches!(late_err, FsError::Conflict { .. }),
        "got {late_err:?}"
    );
    assert_eq!(bytes_at(&p)[1_500_000], b'Z');
    assert_eq!(dir.entries(), vec!["two_mib.md".to_string()]);
}

// traceability: untraced - R253B-02 while a file above 1 MiB is outside the collision window its content is not read for identity (#253)
#[test]
fn r253b_02_file_above_1mib_outside_collision_window_does_not_read_content_for_identity() {
    use std::time::{Duration, SystemTime};

    let dir = ScratchDir::new("r253b-02-outside-window");
    let size = 2 * 1024 * 1024usize;
    let mut initial = vec![b'c'; size - 1];
    initial.push(b'\n');
    let p = dir.write("large_old.md", &initial);

    let now = SystemTime::now();
    let old_mtime = now - super::identity::IDENTITY_COLLISION_WINDOW - Duration::from_secs(30);
    std::fs::File::options()
        .write(true)
        .open(&p)
        .expect("open")
        .set_modified(old_mtime)
        .expect("set old mtime");

    let loaded = load(&p).expect("load 2 MiB file");
    assert!(!loaded.identity().is_within_collision_window(now));

    let mut watcher_reads = 0usize;
    let observed = super::identity::observe_disk_identity_with(
        &p,
        Some(loaded.identity().to_disk_identity()),
        now,
        |target| {
            watcher_reads += 1;
            super::identity::file_content_fingerprint(target)
        },
    )
    .expect("observe disk identity outside window");
    assert_eq!(
        watcher_reads, 0,
        "watcher identity check must not read content outside the collision window"
    );
    assert_eq!(observed, loaded.identity().to_disk_identity());

    let mut updated = initial;
    updated[0] = b'D';
    let updated_rope = DocumentRope::from_bytes(&updated).expect("decode");
    let mut save_reads = 0usize;
    let saved_id = save_with_streamed_fingerprint(
        &p,
        &updated_rope,
        Expected::Existing(loaded.identity()),
        || {},
        |target| {
            save_reads += 1;
            super::identity::streamed_file_content_fingerprint(target)
        },
    )
    .expect("save outside collision window must succeed without reading content");
    assert_eq!(
        save_reads, 0,
        "save path must not read content for a >1 MiB file outside the collision window"
    );
    assert_eq!(
        saved_id.content_sha256(),
        Some(super::identity::content_fingerprint(&updated))
    );
}

// traceability: untraced - R253B-03 streamed fingerprint uses a bounded buffer and does not read above-1-MiB files on the watcher path (#253)
#[test]
fn r253b_03_streamed_fingerprint_uses_bounded_buffer_and_never_reads_on_watcher_path() {
    use std::time::Duration;

    let dir = ScratchDir::new("r253b-03-bounded-stream");
    let size = 2 * 1024 * 1024 + 37;
    let mut initial = vec![b'd'; size - 1];
    initial.push(b'\n');
    let p = dir.write("streamed.md", &initial);
    let mtime = std::fs::metadata(&p)
        .expect("stat")
        .modified()
        .expect("mtime");

    let mut chunk_count = 0usize;
    let mut max_chunk = 0usize;
    let mut total_bytes = 0usize;
    let sha = super::identity::streamed_file_content_fingerprint_observing(&p, |n| {
        chunk_count += 1;
        max_chunk = max_chunk.max(n);
        total_bytes += n;
    })
    .expect("streamed fingerprint must succeed on >1 MiB file");

    assert_eq!(sha, super::identity::content_fingerprint(&initial));
    assert_eq!(total_bytes, size);
    assert!(
        max_chunk <= super::identity::STREAM_FINGERPRINT_BUF_BYTES,
        "chunk size {max_chunk} exceeded bounded buffer {}",
        super::identity::STREAM_FINGERPRINT_BUF_BYTES
    );
    assert!(
        chunk_count >= size / super::identity::STREAM_FINGERPRINT_BUF_BYTES,
        "must stream in multiple bounded chunks, got {chunk_count}"
    );

    let loaded = load(&p).expect("load");
    let mut watcher_reads = 0usize;
    let observed = super::identity::observe_disk_identity_with(
        &p,
        Some(loaded.identity().to_disk_identity()),
        mtime + Duration::from_millis(10),
        |target| {
            watcher_reads += 1;
            super::identity::file_content_fingerprint(target)
        },
    )
    .expect("watcher observation inside window for >1 MiB file");
    assert_eq!(
        watcher_reads, 0,
        "UI-thread watcher observation must never read >1 MiB file contents"
    );
    assert_eq!(observed, loaded.identity().to_disk_identity());
}

// traceability: untraced - R253B-04 files of 1 MiB or less keep the r253 behaviour exactly (#253)
// mutant: set_fixture_mtime_inside_window leaving real write time under stall or setting mtime outside the window leaves small_reads < 2 or skips the conflict check
#[test]
fn r253b_04_files_at_or_below_1mib_keep_r253_behaviour_exactly() {
    use std::io::{Seek, SeekFrom, Write};

    let dir = ScratchDir::new("r253b-04-at-1mib");
    let size = usize::try_from(super::identity::MAX_FINGERPRINT_BYTES).expect("fits in usize");
    let mut initial = vec![b'e'; size - 1];
    initial.push(b'\n');
    let p = dir.write("exact_1mib.md", &initial);
    set_fixture_mtime_inside_window(&p);

    let loaded = load(&p).expect("load 1 MiB file");
    assert!(
        loaded
            .identity()
            .is_within_collision_window(std::time::SystemTime::now()),
        "precondition: 1 MiB fixture must be inside the 2 s collision window"
    );
    let mut updated = initial.clone();
    updated[0] = b'F';
    let updated_rope = DocumentRope::from_bytes(&updated).expect("decode");

    let mut small_reads = 0usize;
    let saved_id = save_with_fingerprint(
        &p,
        &updated_rope,
        Expected::Existing(loaded.identity()),
        || {},
        |target| {
            small_reads += 1;
            super::identity::file_content_fingerprint(target)
        },
    )
    .expect("unchanged 1 MiB file inside collision window must save");
    assert_eq!(
        small_reads, 2,
        "1 MiB file inside collision window must consult file_content_fingerprint at both save checks"
    );
    assert_eq!(
        saved_id.content_sha256(),
        Some(super::identity::content_fingerprint(&updated))
    );

    // Keep the chained save_with_fingerprint -> Expected::Existing(saved_id) proof, then re-pin
    // inside the window so the streamed_reads == 0 check is also guaranteed inside the window.
    let chained_id = save_with_streamed_fingerprint(
        &p,
        &updated_rope,
        Expected::Existing(saved_id),
        || {},
        super::identity::streamed_file_content_fingerprint,
    )
    .expect("chained identity returned by save_with_fingerprint must be usable directly");
    assert_eq!(
        chained_id.content_sha256(),
        Some(super::identity::content_fingerprint(&updated))
    );

    // Verify the >1 MiB streamed reader is not used for a 1 MiB file inside the collision window.
    set_fixture_mtime_inside_window(&p);
    let saved_id = load(&p)
        .expect("reload 1 MiB file inside the window")
        .identity();
    let mut streamed_reads = 0usize;
    let saved_id_2 = save_with_streamed_fingerprint(
        &p,
        &updated_rope,
        Expected::Existing(saved_id),
        || {},
        |target| {
            streamed_reads += 1;
            super::identity::streamed_file_content_fingerprint(target)
        },
    )
    .expect("second save of 1 MiB file");
    assert_eq!(
        streamed_reads, 0,
        "files <= 1 MiB must not use the over-1-MiB streamed reader"
    );
    assert_eq!(
        saved_id_2.content_sha256(),
        Some(super::identity::content_fingerprint(&updated))
    );

    // Same-length in-place edit at <= 1 MiB is still refused as Conflict.
    let saved_mtime = set_fixture_mtime_inside_window(&p);
    let saved_id_2 = load(&p)
        .expect("reload 1 MiB file inside the window")
        .identity();
    {
        let mut f = std::fs::File::options()
            .write(true)
            .open(&p)
            .expect("open 1 MiB file in place");
        f.seek(SeekFrom::Start(500_000)).expect("seek");
        f.write_all(b"Q").expect("write");
        f.sync_all().expect("sync");
        f.set_modified(saved_mtime).expect("restore mtime");
    }
    let err = save(&p, &updated_rope, Expected::Existing(saved_id_2))
        .expect_err("1 MiB in-place modification inside collision window must conflict");
    assert!(matches!(err, FsError::Conflict { .. }), "got {err:?}");
}

// traceability: untraced - R253D-01, R253D-03, R253D-04 unchanged >1 MiB save inside collision window performs one initial streamed read and one independent fresh final streamed read (#253)
// mutant: set_fixture_mtime_inside_window leaving real write time under stall or setting mtime outside the window fails the inside-window precondition or leaves streamed_reads < 2
#[test]
fn r253d_01_03_04_save_above_1mib_inside_collision_window_streams_initial_and_fresh_final_checks() {
    let dir = ScratchDir::new("r253d-01-two-streams");
    let size = 2 * 1024 * 1024usize;
    let mut initial = vec![b'm'; size - 1];
    initial.push(b'\n');
    let p = dir.write("two_mib_two_streams.md", &initial);
    set_fixture_mtime_inside_window(&p);

    let loaded = load(&p).expect("load 2 MiB file");
    assert!(
        loaded.identity().len() > super::identity::MAX_FINGERPRINT_BYTES,
        "precondition: fixture must exceed 1 MiB"
    );
    assert!(
        loaded
            .identity()
            .is_within_collision_window(std::time::SystemTime::now()),
        "precondition: fixture must be inside the 2 s collision window"
    );

    let mut updated = initial;
    updated[0] = b'N';
    let updated_rope = DocumentRope::from_bytes(&updated).expect("decode updated");

    let streamed_reads = std::cell::Cell::new(0usize);
    let mut reads_at_seam = 0usize;
    let saved_id = save_with_streamed_fingerprint(
        &p,
        &updated_rope,
        Expected::Existing(loaded.identity()),
        || {
            reads_at_seam = streamed_reads.get();
        },
        |target| {
            streamed_reads.set(streamed_reads.get() + 1);
            super::identity::streamed_file_content_fingerprint(target)
        },
    )
    .expect("save inside collision window with no external writer must succeed");

    // mutant: omitting step-1 check_expectation leaves reads_at_seam == 0; reusing the step-1 digest or omitting step-4 check_expectation leaves streamed_reads == 1 (R253D-01, R253D-03)
    assert_eq!(
        reads_at_seam, 1,
        "filesystem initial pre-temp check must perform one content stream before after_temp (R253D-01, R253D-03)"
    );
    assert_eq!(
        streamed_reads.get(),
        2,
        "successful colliding >1 MiB save must perform one initial stream plus one independent fresh final stream (2 total FS reads, R253D-01, R253D-03, R253D-04)"
    );
    assert_eq!(bytes_at(&p), updated);
    assert_eq!(
        saved_id.content_sha256(),
        Some(super::identity::content_fingerprint(&updated))
    );
    assert_eq!(dir.entries(), vec!["two_mib_two_streams.md".to_string()]);
}

// traceability: untraced - R253D-01, R253D-03, R253D-04 unchanged <=1 MiB colliding save performs one initial FS fingerprint read and one fresh final FS fingerprint read (#253)
// mutant: set_fixture_mtime_inside_window leaving real write time under stall or setting mtime outside the window fails the inside-window precondition or leaves reads < 2
#[test]
fn r253d_01_03_04_fs_unchanged_small_colliding_save_reads_initial_and_final_fingerprints() {
    let dir = ScratchDir::new("r253d-03-small-two-reads");
    let p = dir.write("small.md", b"hello\n");
    set_fixture_mtime_inside_window(&p);
    let loaded = load(&p).expect("load");
    assert!(
        loaded
            .identity()
            .is_within_collision_window(std::time::SystemTime::now()),
        "precondition: fixture must be inside the 2 s collision window"
    );
    let updated = DocumentRope::from_bytes(b"edited\n").expect("decode");
    let reads = std::cell::Cell::new(0usize);
    let mut reads_at_seam = 0usize;
    let saved_id = save_with_fingerprint(
        &p,
        &updated,
        Expected::Existing(loaded.identity()),
        || {
            reads_at_seam = reads.get();
        },
        |target| {
            reads.set(reads.get() + 1);
            super::identity::file_content_fingerprint(target)
        },
    )
    .expect("unchanged colliding small target must save successfully");

    // mutant: omitting step-1 check leaves reads_at_seam == 0; omitting step-4 final check leaves reads == 1 (R253D-01, R253D-03)
    assert_eq!(
        reads_at_seam, 1,
        "filesystem initial pre-temp check must perform one fingerprint read before after_temp (R253D-01, R253D-03)"
    );
    assert_eq!(
        reads.get(),
        2,
        "successful colliding <=1 MiB save must perform one initial FS read plus one fresh final FS validation read (2 total FS reads, R253D-01, R253D-03, R253D-04)"
    );
    assert_eq!(bytes_at(&p), b"edited\n");
    assert_eq!(
        saved_id.content_sha256(),
        Some(super::identity::content_fingerprint(b"edited\n"))
    );
    assert_eq!(dir.entries(), vec!["small.md".to_string()]);
}

// traceability: untraced - R253D-02, R253D-03 when a save runs while the target's identity already collides with changed bytes inside the 2 s window, the filesystem initial early-refusal check reads the fingerprint once and refuses before temp creation (#253)
// mutant: set_fixture_mtime_inside_window leaving real write time under stall or setting mtime outside the window fails the inside-window precondition
#[test]
fn r253d_02_03_fs_early_refusal_on_colliding_save_reads_initial_fingerprint_once() {
    use std::io::Write;

    let dir = ScratchDir::new("r253d-02-fs-early-refusal");
    let p = dir.write("colliding.md", b"hello\n");
    let mtime = set_fixture_mtime_inside_window(&p);
    let loaded = load(&p).expect("load");
    assert!(
        loaded
            .identity()
            .is_within_collision_window(std::time::SystemTime::now()),
        "precondition: fixture must be inside the 2 s collision window"
    );

    // Force an identity collision inside the 2 s window (same length and mtime as loaded.identity()).
    {
        let mut f = std::fs::File::options()
            .write(true)
            .truncate(true)
            .open(&p)
            .expect("open target in place");
        f.write_all(b"world\n").expect("write same-length bytes");
        f.sync_all().expect("sync");
        f.set_modified(mtime).expect("restore identical mtime");
    }
    let have_before =
        super::identity::FileIdentity::from_metadata(&std::fs::metadata(&p).expect("stat"));
    assert_eq!(
        have_before,
        loaded.identity(),
        "precondition: disk identity (len, mtime, ino) must collide with stored identity"
    );
    assert!(
        have_before.is_within_collision_window(std::time::SystemTime::now()),
        "precondition: collision must still be inside the 2 s window at save boundary"
    );

    let updated = DocumentRope::from_bytes(b"edited\n").expect("decode");
    let mut reads = 0usize;
    let mut after_temp_ran = false;
    let result = save_with_fingerprint(
        &p,
        &updated,
        Expected::Existing(loaded.identity()),
        || {
            after_temp_ran = true;
        },
        |target| {
            reads += 1;
            super::identity::file_content_fingerprint(target)
        },
    );

    // mutant: omitting the initial pre-temp check_expectation allows temp creation (after_temp_ran == true) or leaves initial reads == 0 (R253D-02, R253D-03)
    assert!(
        !after_temp_ran,
        "early conflict must refuse at the initial check before creating a replacement temp (R253D-02, R253D-03)"
    );
    assert_eq!(
        reads, 1,
        "filesystem initial early-refusal check on colliding save inside the 2 s window must perform exactly one fingerprint read before refusing (R253D-02, R253D-03)"
    );
    let err =
        result.expect_err("colliding save with changed bytes inside 2 s window must be refused");
    assert!(matches!(err, FsError::Conflict { .. }), "got {err:?}");
    assert_eq!(bytes_at(&p), b"world\n".to_vec());
    assert_eq!(dir.entries(), vec!["colliding.md".to_string()]);
}

// traceability: untraced - R253D-01, R253D-02, R253D-04 matched small-file late same-metadata write at after_temp seam is caught by final validation and preserves external bytes (#253)
// mutant: set_fixture_mtime_inside_window leaving real write time under stall or setting mtime outside the window fails the late inside-window assertion
#[test]
fn review_r253d_small_late_collision_preserves_external_bytes() {
    use std::io::Write;

    let dir = ScratchDir::new("review-r253d-small-late");
    let p = dir.write("small.md", b"hello\n");
    let mtime = set_fixture_mtime_inside_window(&p);
    let loaded = load(&p).expect("load");
    let updated = DocumentRope::from_bytes(b"edited\n").expect("decode");
    let result = save_inner(&p, &updated, Expected::Existing(loaded.identity()), || {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .open(&p)
            .expect("open small target at seam");
        f.write_all(b"world\n").expect("write small late bytes");
        f.sync_all().expect("sync small late bytes");
        f.set_modified(mtime).expect("restore small mtime");
        let have =
            super::identity::FileIdentity::from_metadata(&std::fs::metadata(&p).expect("stat"));
        assert_eq!(
            have,
            loaded.identity(),
            "late small writer must preserve cheap identity"
        );
        assert!(
            have.is_within_collision_window(std::time::SystemTime::now()),
            "late small collision must still be in window"
        );
    });
    // mutant: omitting the final pre-rename check_expectation in save_core_with lets save succeed and overwrites "world\n" (R253D-02)
    assert!(
        matches!(result, Err(FsError::Conflict { .. })),
        "late same-metadata small-file write must conflict: {result:?}"
    );
    assert_eq!(bytes_at(&p), b"world\n");
    assert_eq!(dir.entries(), vec!["small.md".to_string()]);
}

// traceability: untraced - R253D-01, R253D-02, R253D-04 large >1 MiB late same-metadata write at after_temp seam is caught by fresh final content check, preserves external bytes, and cleans up temp (#253)
// mutant: set_fixture_mtime_inside_window leaving real write time under stall or setting mtime outside the window fails the late inside-window assertion
#[test]
fn review_r253d_large_late_collision_preserves_external_bytes() {
    use std::io::{Seek, SeekFrom, Write};

    let dir = ScratchDir::new("review-r253d-large-late");
    let initial = vec![b'a'; 2 * 1024 * 1024];
    let p = dir.write("large.md", &initial);
    let mtime = set_fixture_mtime_inside_window(&p);
    let loaded = load(&p).expect("load");
    let mut edited = initial.clone();
    edited[0] = b'U';
    let updated = DocumentRope::from_bytes(&edited).expect("decode");
    let result = save_inner(&p, &updated, Expected::Existing(loaded.identity()), || {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .open(&p)
            .expect("open large target at seam");
        f.seek(SeekFrom::Start(1_500_000))
            .expect("seek to 1_500_000");
        f.write_all(b"X").expect("write late byte X");
        f.sync_all().expect("sync late byte X");
        f.set_modified(mtime).expect("restore original mtime");
        let have =
            super::identity::FileIdentity::from_metadata(&std::fs::metadata(&p).expect("stat"));
        assert_eq!(
            have,
            loaded.identity(),
            "late writer must preserve cheap identity"
        );
        assert!(
            have.is_within_collision_window(std::time::SystemTime::now()),
            "late collision must still be in window"
        );
    });
    let disk = bytes_at(&p);
    // mutant: reusing step-1 streamed digest when just_before == current or omitting step-4 check_expectation returns (false, b'U', b'a') instead of (true, b'a', b'X') (R253D-01, R253D-02)
    assert_eq!(
        (
            matches!(result, Err(FsError::Conflict { .. })),
            disk[0],
            disk[1_500_000]
        ),
        (true, b'a', b'X'),
        "late same-metadata writer must survive; result={result:?}"
    );
    if let Err(FsError::Conflict {
        found: Some(found), ..
    }) = &result
    {
        assert_eq!(
            found.content_sha256(),
            Some(super::identity::content_fingerprint(&disk)),
            "typed Conflict must carry fresh on-disk content_sha256 from final check"
        );
    } else {
        panic!("expected FsError::Conflict with Some(found), got {result:?}");
    }
    assert_eq!(dir.entries(), vec!["large.md".to_string()]);
}

// traceability: untraced - #253 FLAKE-TIMING1-01, FLAKE-TIMING1-02 controlled fixture mtime keeps both streamed checks and late-collision detection inside the window across a 59-minute simulated stall without sleeping
// mutant: set_fixture_mtime_inside_window_at leaving the initial mtime or using a margin <= IDENTITY_COLLISION_WINDOW fails streamed_reads == 2 and the late-collision window assertion
#[test]
fn flake_timing1_controlled_window_survives_stalled_save_and_late_collision_without_sleep() {
    use std::io::{Seek, SeekFrom, Write};
    use std::time::{Duration, SystemTime};

    assert!(
        COLLISION_WINDOW_FIXTURE_MARGIN >= super::identity::IDENTITY_COLLISION_WINDOW * 10,
        "fixture margin must exceed 10x IDENTITY_COLLISION_WINDOW"
    );

    let dir = ScratchDir::new("flake-timing1-controlled-window");
    let size = 2 * 1024 * 1024usize;
    let mut initial = vec![b's'; size - 1];
    initial.push(b'\n');
    let p = dir.write("stalled_two_mib.md", &initial);

    let now = SystemTime::now();
    let simulated_start = now - Duration::from_secs(59 * 60);
    std::fs::File::options()
        .write(true)
        .open(&p)
        .expect("open")
        .set_modified(simulated_start)
        .expect("seed old write mtime before helper");

    let _mtime = set_fixture_mtime_inside_window_at(&p, simulated_start);
    let loaded = load(&p).expect("load 2 MiB fixture");
    assert!(
        loaded
            .identity()
            .is_within_collision_window(SystemTime::now()),
        "fixture mtime pinned from simulated_start (59m ago) must remain inside the window now"
    );
    assert!(
        !loaded.identity().is_within_collision_window(
            simulated_start
                + COLLISION_WINDOW_FIXTURE_MARGIN
                + super::identity::IDENTITY_COLLISION_WINDOW
                + Duration::from_secs(1)
        ),
        "fixture mtime must expire past simulated_start + margin + IDENTITY_COLLISION_WINDOW"
    );

    let mut updated = initial.clone();
    updated[0] = b'T';
    let updated_rope = DocumentRope::from_bytes(&updated).expect("decode updated");
    let streamed_reads = std::cell::Cell::new(0usize);
    let mut reads_at_seam = 0usize;
    let saved_id = save_with_streamed_fingerprint(
        &p,
        &updated_rope,
        Expected::Existing(loaded.identity()),
        || {
            reads_at_seam = streamed_reads.get();
        },
        |target| {
            streamed_reads.set(streamed_reads.get() + 1);
            super::identity::streamed_file_content_fingerprint(target)
        },
    )
    .expect("save after simulated 59m stall must run both streamed collision checks and succeed");
    assert_eq!(reads_at_seam, 1);
    assert_eq!(streamed_reads.get(), 2);
    assert_eq!(
        saved_id.content_sha256(),
        Some(super::identity::content_fingerprint(&updated))
    );

    let mtime_2 = set_fixture_mtime_inside_window_at(&p, simulated_start);
    let reloaded = load(&p).expect("reload 2 MiB fixture");
    let mut edited_2 = updated;
    edited_2[0] = b'V';
    let rope_2 = DocumentRope::from_bytes(&edited_2).expect("decode second edit");
    let late_res = save_inner(&p, &rope_2, Expected::Existing(reloaded.identity()), || {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .open(&p)
            .expect("open target at seam");
        f.seek(SeekFrom::Start(1_500_000)).expect("seek");
        f.write_all(b"W").expect("write late byte");
        f.sync_all().expect("sync late byte");
        f.set_modified(mtime_2).expect("restore pinned mtime");
        let have =
            super::identity::FileIdentity::from_metadata(&std::fs::metadata(&p).expect("stat"));
        assert!(
            have.is_within_collision_window(SystemTime::now()),
            "late collision must still be in window after simulated 59m stall"
        );
    });
    assert!(matches!(late_res, Err(FsError::Conflict { .. })));
}

// traceability: untraced - #253 FLAKE-TIMING1-03 every colliding-save test in save_tests.rs pins its fixture mtime through set_fixture_mtime_inside_window
// mutant: dropping set_fixture_mtime_inside_window from any of the nine colliding-save tests fails this scan on an idle host
#[test]
fn flake_timing1_every_colliding_save_test_pins_fixture_mtime() {
    let src = include_str!("save_tests.rs");
    let required = [
        ("r253fp_01_02_pre_rename_seam_refuses_same_size_same_mtime_external_write", 1usize),
        ("r253fp_03_05_save_over_cap_inside_collision_window_succeeds_without_conflict", 1usize),
        ("r253b_01_save_above_1mib_inside_collision_window_refuses_in_place_same_length_modification", 1usize),
        ("r253b_04_files_at_or_below_1mib_keep_r253_behaviour_exactly", 3usize),
        ("r253d_01_03_04_save_above_1mib_inside_collision_window_streams_initial_and_fresh_final_checks", 1usize),
        ("r253d_01_03_04_fs_unchanged_small_colliding_save_reads_initial_and_final_fingerprints", 1usize),
        ("r253d_02_03_fs_early_refusal_on_colliding_save_reads_initial_fingerprint_once", 1usize),
        ("review_r253d_small_late_collision_preserves_external_bytes", 1usize),
        ("review_r253d_large_late_collision_preserves_external_bytes", 1usize),
    ];
    for (name, min_calls) in required {
        let marker = format!("fn {name}(");
        let start = src
            .find(&marker)
            .unwrap_or_else(|| panic!("missing test {name}"));
        let rest = &src[start + marker.len()..];
        let end = rest.find("\nfn ").unwrap_or(rest.len());
        let body = &rest[..end];
        let count = body.matches("set_fixture_mtime_inside_window(&p)").count();
        assert!(
            count >= min_calls,
            "test {name} must call set_fixture_mtime_inside_window(&p) at least {min_calls} time(s), found {count}"
        );
    }
}
