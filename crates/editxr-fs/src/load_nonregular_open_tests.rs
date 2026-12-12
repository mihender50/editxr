//! LFS-01..03 (Refs #253): nonblocking acquisition and nonregular descriptor refusal for public `load`.

use std::fs;
use std::path::Path;

use editxr_document::{Bom, LineEnding, SourceRejection, UTF8_BOM};

use super::{identity, load, named_change, with_hook, Stage};
use crate::error::{FsError, NotAFileKind};
use crate::identity::content_fingerprint;
use crate::save::{save, Expected};
use crate::testutil::{bytes_at, ScratchDir};

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
    target_os = "linux",
    target_os = "android"
))]
mod supported_unix_fifo {
    use std::cell::{Cell, RefCell};
    use std::fs::{self, File};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::rc::Rc;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::super::{install, load, with_hook, Stage};
    use crate::error::{FsError, NotAFileKind};
    use crate::testutil::{bytes_at, ScratchDir};

    const CHILD_ENV: &str = "EDITXR_LFS01_FIFO_CHILD";
    const CHILD_DIR_ENV: &str = "EDITXR_LFS01_FIFO_DIR";
    const CHILD_READY_DEADLINE: Duration = Duration::from_secs(20);
    const CHILD_POST_READY_DEADLINE: Duration = Duration::from_secs(3);

    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    const TEST_O_NONBLOCK: i32 = 0x0004;

    #[cfg(any(target_os = "linux", target_os = "android"))]
    const TEST_O_NONBLOCK: i32 = 0x0800;

    pub(super) fn create_fifo(path: &Path) {
        let status = Command::new("mkfifo")
            .arg(path)
            .status()
            .expect("spawn mkfifo for private test fixture");
        assert!(
            status.success(),
            "mkfifo failed for {}: {status}",
            path.display()
        );
    }

    pub(super) fn open_nonblocking_fifo(path: &Path, write: bool) -> std::io::Result<File> {
        fs::OpenOptions::new()
            .read(!write)
            .write(write)
            .custom_flags(TEST_O_NONBLOCK)
            .open(path)
    }

    pub(super) fn count_open_fds() -> usize {
        for fd_dir in ["/dev/fd", "/proc/self/fd"] {
            if let Ok(entries) = fs::read_dir(fd_dir) {
                return entries.count();
            }
        }
        0
    }

    pub(super) fn with_fd_delta<T>(body: impl FnOnce() -> T) -> (T, i64) {
        let before = count_open_fds();
        let out = body();
        let after = count_open_fds();
        let delta = i64::try_from(after).expect("fd count fits i64")
            - i64::try_from(before).expect("fd count fits i64");
        (out, delta)
    }

    fn emit_child_line(line: &str) {
        let mut stdout = std::io::stdout().lock();
        writeln!(stdout, "{line}").expect("write child coordination line");
        stdout.flush().expect("flush child coordination line");
    }

    struct OwnedChildGuard(Child);

    impl Drop for OwnedChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    pub(super) fn is_child_mode() -> bool {
        std::env::var_os(CHILD_ENV).is_some()
    }

    pub(super) fn run_lfs_01_child() {
        let dir = PathBuf::from(std::env::var_os(CHILD_DIR_ENV).expect("child fixture dir env"));
        let doc = dir.join("doc.md");
        let aside = dir.join("original.md");
        let staged_fifo = dir.join("staged.fifo");
        create_fifo(&staged_fifo);

        let moved = aside.clone();
        let fifo_to_swap = staged_fifo;
        let (result, fd_delta) = with_fd_delta(|| {
            with_hook(
                Stage::BeforeOpen,
                move |path| {
                    fs::rename(path, &moved).expect("move regular file aside at BeforeOpen");
                    fs::rename(&fifo_to_swap, path)
                        .expect("swap FIFO into target path at BeforeOpen");
                    emit_child_line("@@READY");
                },
                || load(&doc),
            )
        });

        let err = result.expect_err("LFS-01: FIFO swapped in at BeforeOpen must be refused");
        assert_eq!(err.path(), doc.as_path());
        assert!(
            matches!(
                err,
                FsError::NotAFile {
                    kind: NotAFileKind::Other,
                    ..
                }
            ),
            "LFS-01: expected NotAFile(Other) for swapped FIFO, got {err:?}"
        );
        assert_eq!(
            fd_delta, 0,
            "LFS-01: nonregular FIFO descriptor must be closed before load returns"
        );
        assert!(
            open_nonblocking_fifo(&doc, true).is_err(),
            "LFS-01: nonblocking writer open must fail with ENXIO once reader descriptor is released"
        );
        assert_eq!(bytes_at(&aside), b"# original regular file\n");
        emit_child_line(&format!(
            "@@RESULT refused_not_a_file_other fd_delta={fd_delta}"
        ));
        emit_child_line("@@DONE");
    }

    pub(super) fn run_lfs_01_parent() {
        let dir = ScratchDir::new("lfs01-fifo-swap");

        // Honestly already-green control: an upfront FIFO is rejected by the
        // preliminary pathname metadata check before Stage::BeforeOpen runs.
        let upfront_fifo = dir.path().join("upfront.fifo");
        create_fifo(&upfront_fifo);
        let upfront_hook_ran = Rc::new(Cell::new(false));
        let upfront_flag = Rc::clone(&upfront_hook_ran);
        let upfront_err = with_hook(
            Stage::BeforeOpen,
            move |_| upfront_flag.set(true),
            || load(&upfront_fifo),
        )
        .expect_err("upfront FIFO control must be refused by preliminary check");
        assert!(
            !upfront_hook_ran.get(),
            "upfront FIFO control must refuse before Stage::BeforeOpen"
        );
        assert!(
            matches!(
                upfront_err,
                FsError::NotAFile {
                    kind: NotAFileKind::Other,
                    ..
                }
            ),
            "upfront FIFO control expected NotAFile(Other), got {upfront_err:?}"
        );

        // Counterexample (LFS-01): target starts as a regular file, passes the
        // preliminary pathname check, and is replaced by a no-peer FIFO at
        // Stage::BeforeOpen inside an owned readiness-signaled child process.
        let doc = dir.write("doc.md", b"# original regular file\n");
        assert!(doc.is_file());

        let exe = std::env::current_exe().expect("current test executable");
        let mut child = Command::new(exe)
            .args([
                "--exact",
                "load::load_open_handle_identity_tests::load_nonregular_open_tests::lfs_01_regular_to_fifo_before_open_needs_no_writer",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .env(CHILD_DIR_ENV, dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn owned LFS-01 child process");

        let stdout = child.stdout.take().expect("child stdout pipe");
        let guard = OwnedChildGuard(child);
        let (tx, rx) = mpsc::channel::<String>();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });

        let mut ready = false;
        let mut result_line: Option<String> = None;
        let mut timed_out = false;
        loop {
            let timeout = if ready {
                CHILD_POST_READY_DEADLINE
            } else {
                CHILD_READY_DEADLINE
            };
            match rx.recv_timeout(timeout) {
                Ok(line) if line.ends_with("@@READY") => {
                    ready = true;
                }
                Ok(line) if line.contains("@@RESULT ") => {
                    let pos = line.find("@@RESULT ").expect("result marker") + "@@RESULT ".len();
                    result_line = Some(line[pos..].to_owned());
                }
                Ok(line) if line.ends_with("@@DONE") => break,
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    timed_out = true;
                    break;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }

        drop(guard);
        let _ = reader.join();

        assert!(
            ready,
            "LFS-01: child never reached Stage::BeforeOpen readiness marker"
        );
        assert!(
            !timed_out,
            "LFS-01: public load blocked waiting for a FIFO writer after BeforeOpen swap"
        );
        assert_eq!(
            result_line.as_deref(),
            Some("refused_not_a_file_other fd_delta=0"),
            "LFS-01: child must report NotAFile(Other) refusal and zero fd delta"
        );
        assert_eq!(
            bytes_at(&dir.path().join("original.md")),
            b"# original regular file\n"
        );
    }

    pub(super) fn run_lfs_02_cooperating_fifo_and_nonregular_descriptors() {
        let dir = ScratchDir::new("lfs02-cooperating-fifo");
        let doc = dir.write("doc.md", b"# regular before swap\n");
        let aside = dir.path().join("aside.md");
        let staged_fifo = dir.path().join("cooperating.fifo");
        create_fifo(&staged_fifo);

        let payload = b"# cooperating fifo payload\nsecond line\n";
        let mut peer_reader = open_nonblocking_fifo(&staged_fifo, false)
            .expect("open nonblocking peer reader to keep FIFO buffer alive");
        let mut writer = open_nonblocking_fifo(&staged_fifo, true)
            .expect("open nonblocking writer while peer reader is open");
        writer
            .write_all(payload)
            .expect("seed valid UTF-8 payload into cooperating FIFO");
        writer.flush().expect("flush cooperating FIFO payload");

        let writer_slot = Rc::new(RefCell::new(Some(writer)));
        let writer_for_hook = Rc::clone(&writer_slot);
        let before_read_reached = Rc::new(Cell::new(false));
        let before_read_flag = Rc::clone(&before_read_reached);
        let moved = aside.clone();
        let fifo_to_swap = staged_fifo;

        let result = with_hook(
            Stage::BeforeOpen,
            move |path| {
                fs::rename(path, &moved).expect("move original regular file aside");
                fs::rename(&fifo_to_swap, path)
                    .expect("swap cooperating FIFO into target path at BeforeOpen");
                install(Stage::BeforeRead, move |_| {
                    before_read_flag.set(true);
                    let _ = writer_for_hook.borrow_mut().take();
                });
            },
            || load(&doc),
        );
        let _ = writer_slot.borrow_mut().take();
        drop(writer_slot);

        let err = result.expect_err("LFS-02: cooperating FIFO with valid UTF-8 must be refused");
        assert_eq!(err.path(), doc.as_path());
        assert!(
            matches!(
                err,
                FsError::NotAFile {
                    kind: NotAFileKind::Other,
                    ..
                }
            ),
            "LFS-02: cooperating FIFO must refuse as NotAFile(Other), got {err:?}"
        );
        assert!(
            !before_read_reached.get(),
            "LFS-02: cooperating FIFO must be rejected at the acquired-descriptor check before Stage::BeforeRead"
        );

        let mut remaining = Vec::new();
        let _ = peer_reader.read_to_end(&mut remaining);
        assert_eq!(
            remaining.as_slice(),
            payload,
            "LFS-02: refused load must not consume any source bytes from the cooperating FIFO"
        );
        assert!(
            open_nonblocking_fifo(&doc, true).is_ok(),
            "LFS-02: positive control while peer_reader is open"
        );
        drop(peer_reader);
        let release_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if open_nonblocking_fifo(&doc, true).is_err() {
                break;
            }
            assert!(
                Instant::now() < release_deadline,
                "LFS-02: acquired nonregular FIFO descriptor must be released before load returns"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(bytes_at(&aside), b"# regular before swap\n");
    }
}

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
    target_os = "linux",
    target_os = "android"
))]
// traceability: untraced - LFS-01 regular load target swapped to a FIFO at BeforeOpen refuses via nonblocking open without waiting for a writer (EX-253).
// mutant: M1 restore blocking File::open at the load acquisition site in crates/editxr-fs/src/load.rs.
#[test]
fn lfs_01_regular_to_fifo_before_open_needs_no_writer() {
    if supported_unix_fifo::is_child_mode() {
        supported_unix_fifo::run_lfs_01_child();
        return;
    }
    supported_unix_fifo::run_lfs_01_parent();
}

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
    target_os = "linux",
    target_os = "android"
))]
// traceability: untraced - LFS-02 acquired nonregular descriptor (including a cooperating FIFO with valid UTF-8 payload) is rejected before reading bytes and released (EX-253).
// mutant: M2 bypass require_regular_file(path, &opened_metadata) on the acquired descriptor in crates/editxr-fs/src/load.rs.
#[test]
fn lfs_02_cooperating_fifo_does_not_become_source() {
    supported_unix_fifo::run_lfs_02_cooperating_fifo_and_nonregular_descriptors();
}

fn assert_lfs_03_refusal_controls(dir: &ScratchDir) {
    let missing = dir.path().join("missing.md");
    let missing_err = load(&missing).expect_err("LFS-03: missing path must refuse");
    assert!(matches!(missing_err, FsError::NotFound { .. }));
    assert_eq!(missing_err.path(), missing.as_path());

    let dir_err = load(dir.path()).expect_err("LFS-03: directory path must refuse");
    assert!(matches!(
        dir_err,
        FsError::NotAFile {
            kind: NotAFileKind::Directory,
            ..
        }
    ));
    assert_eq!(dir_err.path(), Path::new(dir.path()));

    let bad_utf8 = dir.write("bad_utf8.md", b"ok\xffbad\n");
    let utf8_err = load(&bad_utf8).expect_err("LFS-03: invalid UTF-8 must refuse");
    assert!(matches!(
        utf8_err,
        FsError::Rejected {
            rejection: SourceRejection::InvalidUtf8 { valid_up_to: 2 },
            ..
        }
    ));
    assert_eq!(utf8_err.path(), bad_utf8.as_path());
    assert_eq!(bytes_at(&bad_utf8), b"ok\xffbad\n");

    let utf16 = dir.write("utf16.md", &[0xFF, 0xFE, 0x61, 0x00]);
    let utf16_err = load(&utf16).expect_err("LFS-03: UTF-16 BOM must refuse");
    assert!(matches!(
        utf16_err,
        FsError::Rejected {
            rejection: SourceRejection::UnsupportedEncoding { bom: true, .. },
            ..
        }
    ));
    assert_eq!(utf16_err.path(), utf16.as_path());
    assert_eq!(bytes_at(&utf16), &[0xFF, 0xFE, 0x61, 0x00]);

    let mid_read = dir.write("mid_read.md", b"short\n");
    let mid_read_err = with_hook(
        Stage::BeforeRead,
        |path| {
            fs::write(path, b"mutated to a longer payload during read\n")
                .expect("mutate file at BeforeRead");
        },
        || load(&mid_read),
    )
    .expect_err("LFS-03: mid-read identity change must refuse");
    named_change(mid_read_err, &mid_read);
}

// traceability: untraced - LFS-03 regular files, legitimate symlinks, BOM/line-ending policy, resolved paths, fingerprint identities, and refusal categories remain unchanged (EX-253).
// mutant: M3 reject regular descriptors at the acquired-type gate in crates/editxr-fs/src/load.rs.
#[test]
fn lfs_03_regular_symlink_identity_and_encoding_controls() {
    let dir = ScratchDir::new("lfs03-controls");

    for (name, payload, expected_bom, expected_le) in [
        ("empty.md", Vec::new(), Bom::Absent, LineEnding::Lf),
        (
            "plain_lf.md",
            b"# Heading\nparagraph\n".to_vec(),
            Bom::Absent,
            LineEnding::Lf,
        ),
        (
            "bom_crlf.md",
            [UTF8_BOM.as_slice(), b"alpha\r\nbeta\r\n"].concat(),
            Bom::Present,
            LineEnding::CrLf,
        ),
    ] {
        let path = dir.write(name, &payload);
        let expected_id = identity(&path);
        let loaded = load(&path).expect("LFS-03: regular file load must succeed");
        assert_eq!(loaded.rope().to_bytes(), payload);
        assert_eq!(loaded.rope().encoding().bom(), expected_bom);
        assert_eq!(loaded.rope().line_endings().dominant(), expected_le);
        assert_eq!(loaded.path(), path.as_path());
        assert_eq!(
            loaded.resolved_path(),
            fs::canonicalize(&path).expect("canonicalize regular file")
        );
        assert_eq!(loaded.identity(), expected_id);
        assert_eq!(
            loaded.identity().content_sha256(),
            Some(content_fingerprint(&payload))
        );
        assert_eq!(bytes_at(&path), payload);
    }

    let save_path = dir.write("save_roundtrip.md", b"before save\n");
    let loaded_for_save = load(&save_path).expect("LFS-03: load before save");
    let updated_rope =
        editxr_document::DocumentRope::from_bytes(b"after save\n").expect("valid replacement rope");
    save(
        &save_path,
        &updated_rope,
        Expected::Existing(loaded_for_save.identity()),
    )
    .expect("LFS-03: save with loaded identity must succeed");
    assert_eq!(bytes_at(&save_path), b"after save\n");

    #[cfg(unix)]
    {
        let target = dir.write("symlink_target.md", b"symlink target bytes\n");
        let link = dir.path().join("symlink_doc.md");
        std::os::unix::fs::symlink(&target, &link).expect("create symlink fixture");
        let loaded_link = load(&link).expect("LFS-03: legitimate symlink load must succeed");
        assert_eq!(loaded_link.path(), link.as_path());
        assert_eq!(
            loaded_link.resolved_path(),
            fs::canonicalize(&target).expect("canonicalize symlink target")
        );
        assert_eq!(loaded_link.identity(), identity(&target));
        assert_eq!(
            loaded_link.identity().content_sha256(),
            Some(content_fingerprint(b"symlink target bytes\n"))
        );
        assert_eq!(loaded_link.rope().to_bytes(), b"symlink target bytes\n");
    }

    assert_lfs_03_refusal_controls(&dir);
}
