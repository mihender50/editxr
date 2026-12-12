//! B13-04 (#661): `read_target_bounded` refuses nonregular definition preview inputs on the
//! acquired descriptor, without waiting for a FIFO peer, before any preview byte is consumed.
//!
//! The FIFO cases run the REAL `read_target_bounded` in an owned child process (this same test
//! binary re-run on [`child_entry`]). The child prints `READY` after its fixture exists and
//! before the call, so a hang is the call itself, not the setup. The parent bounds the child with
//! a generous deadline, kills only the child it spawned, and always reaps it. No assertion
//! depends on elapsed speed; the counters are descriptor counts and the result text.

use super::{build_preview_lines, read_target_bounded, resolve_definition_target};
use super::{LspDefinitionTarget, MAX_LSP_PREVIEW_READ_BYTES};
use std::cell::RefCell;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

const CASE_ENV: &str = "EDITXR_B1304_CHILD_CASE";
const DIR_ENV: &str = "EDITXR_B1304_CHILD_DIR";
/// Generous bound: a hang (main, or the no-O_NONBLOCK mutant) is killed here, never raced.
const CHILD_DEADLINE: Duration = Duration::from_secs(60);

thread_local! {
    static BEFORE_READ: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

/// Test seam called by `read_target_bounded` after the type/size checks, before the byte read.
pub(super) fn before_read(_file: &File) {
    if let Some(hook) = BEFORE_READ.with(|slot| slot.borrow_mut().take()) {
        hook();
    }
}

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let root = crate::test_tmp::temp_dir().join(format!(
            "editxr-b1304-{tag}-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&root).unwrap();
        Self(root.canonicalize().unwrap())
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn mkfifo(path: &Path) {
    let status = Command::new("/usr/bin/mkfifo").arg(path).status().unwrap();
    assert!(status.success(), "mkfifo fixture failed");
}

fn open_fds() -> usize {
    std::fs::read_dir("/dev/fd").map_or(0, Iterator::count)
}

/// Runs `body`, returning the call result and the descriptor delta across it.
fn counted<T>(body: impl FnOnce() -> T) -> (T, i64) {
    let before = open_fds();
    let out = body();
    let after = open_fds();
    (
        out,
        i64::try_from(after).unwrap() - i64::try_from(before).unwrap(),
    )
}

// ---------------------------------------------------------------------------------------------
// Child side
// ---------------------------------------------------------------------------------------------

fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{line}").unwrap();
    out.flush().unwrap();
}

fn report(result: &Result<Vec<u8>, String>, fd_delta: i64) {
    match result {
        Ok(bytes) => say(&format!("@@RESULT ok {} fd_delta={fd_delta}", bytes.len())),
        Err(msg) => say(&format!("@@RESULT err {msg} fd_delta={fd_delta}")),
    }
}

/// Entry point for the owned child. A no-op unless the parent set [`CASE_ENV`].
// traceability: untraced - slice-local B13-04 (#661) reader hardening; no features.yaml row owns it (EX-661).
#[test]
fn child_entry() {
    let Ok(case) = std::env::var(CASE_ENV) else {
        return;
    };
    let dir = PathBuf::from(std::env::var(DIR_ENV).unwrap());
    match case.as_str() {
        "direct" | "coop" => {
            let path = dir.join("fifo");
            say("@@READY");
            if case == "coop" {
                // Reached only when the descriptor is accepted: after open and the type/size
                // checks, before the byte read. The parent then closes its writer so an
                // unguarded read ends at EOF instead of hanging.
                BEFORE_READ.with(|slot| {
                    *slot.borrow_mut() = Some(Box::new(|| {
                        say("@@OPENED");
                        let mut go = String::new();
                        std::io::stdin().read_line(&mut go).unwrap();
                    }));
                });
            }
            let (result, delta) = counted(|| read_target_bounded(&path));
            report(&result, delta);
        }
        "directory" => {
            say("@@READY");
            let target = dir.clone();
            let (result, delta) = counted(|| read_target_bounded(&target));
            report(&result, delta);
        }
        "replaced" => {
            let uri = format!("file://{}", dir.join("target.md").display());
            std::fs::write(dir.join("target.md"), b"fn a() {}\n").unwrap();
            // The route: resolve first (a regular file, so it passes), THEN swap in a FIFO,
            // THEN open. An earlier missing/type refusal cannot satisfy this case.
            let resolved = resolve_definition_target(&uri, &dir).unwrap();
            std::fs::remove_file(&resolved).unwrap();
            mkfifo(&resolved);
            say("@@READY");
            let (result, delta) = counted(|| read_target_bounded(&resolved));
            report(&result, delta);
        }
        other => panic!("unknown child case {other}"),
    }
    say("@@DONE");
}

// ---------------------------------------------------------------------------------------------
// Parent side
// ---------------------------------------------------------------------------------------------

struct Outcome {
    ready: bool,
    result: Option<String>,
    timed_out: bool,
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run_child(case: &str, dir: &Path, release_when_opened: impl FnOnce()) -> Outcome {
    let exe = std::env::current_exe().unwrap();
    let mut child = Command::new(exe)
        .args([
            "--exact",
            "editor::lsp_client::lsp_preview_regular_file_tests::child_entry",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CASE_ENV, case)
        .env(DIR_ENV, dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let guard = ChildGuard(child);
    let (tx, rx) = mpsc::channel::<String>();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut outcome = Outcome {
        ready: false,
        result: None,
        timed_out: false,
    };
    let mut release = Some(release_when_opened);
    loop {
        match rx.recv_timeout(CHILD_DEADLINE) {
            Ok(line) if line.ends_with("@@READY") => outcome.ready = true,
            Ok(line) if line.ends_with("@@OPENED") => {
                if let Some(release) = release.take() {
                    release();
                }
                let _ = writeln!(stdin, "GO");
                let _ = stdin.flush();
            }
            Ok(line) if line.contains("@@RESULT ") => {
                let at = line.find("@@RESULT ").unwrap() + "@@RESULT ".len();
                outcome.result = Some(line[at..].to_owned());
            }
            Ok(line) if line.ends_with("@@DONE") => break,
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                outcome.timed_out = true;
                break;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    drop(guard); // kill (a no-op once exited) and reap the one child this test owns
    drop(stdin);
    let _ = reader.join();
    outcome
}

fn assert_refused_without_waiting(outcome: &Outcome, why: &str) {
    assert!(outcome.ready, "{why}: the child never reached READY");
    assert!(
        !outcome.timed_out,
        "{why}: read_target_bounded blocked (killed at the harness deadline)"
    );
    let result = outcome.result.as_deref().expect("child reported a result");
    assert!(
        result.starts_with("err "),
        "{why}: expected a refusal, got {result}"
    );
    assert!(
        result.ends_with("fd_delta=0"),
        "{why}: the acquired descriptor must be released: {result}"
    );
}

// traceability: untraced - slice-local B13-04 (#661) reader hardening; no features.yaml row owns it (EX-661).
#[test]
fn direct_fifo_without_writer_refuses_and_reaps_owned_child() {
    let dir = Dir::new("direct");
    mkfifo(&dir.0.join("fifo"));
    let outcome = run_child("direct", &dir.0, || {});
    assert_refused_without_waiting(&outcome, "FIFO with no writer");
}

// traceability: untraced - slice-local B13-04 (#661) reader hardening; no features.yaml row owns it (EX-661).
#[test]
fn resolved_regular_replaced_by_fifo_refuses_and_reaps_owned_child() {
    let dir = Dir::new("replaced");
    let outcome = run_child("replaced", &dir.0, || {});
    assert_refused_without_waiting(&outcome, "regular replaced by FIFO after resolve");
}

// traceability: untraced - slice-local B13-04 (#661) reader hardening; no features.yaml row owns it (EX-661).
#[test]
fn cooperating_fifo_with_valid_text_is_refused_before_consuming_it() {
    let dir = Dir::new("coop");
    let fifo = dir.0.join("fifo");
    mkfifo(&fifo);
    // The parent is the cooperating peer: a non-blocking reader keeps the FIFO alive and a
    // non-blocking writer queues valid UTF-8 text. The writer stays open until the child reports
    // it got past the type gate (OPENED), then closes so an unguarded read sees text and EOF.
    let open_nb = |write: bool| {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(!write)
            .write(write)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo)
            .unwrap()
    };
    let peer = open_nb(false);
    let writer = {
        let mut w = open_nb(true);
        w.write_all(b"fn a() {}\n").unwrap();
        w
    };
    let outcome = run_child("coop", &dir.0, move || drop(writer));
    assert_refused_without_waiting(&outcome, "cooperating FIFO");
    // The payload was not consumed by the refused read.
    let mut left = Vec::new();
    std::io::Read::read_to_end(&mut &peer, &mut left).ok();
    assert_eq!(left, b"fn a() {}\n", "the refused read consumed FIFO bytes");
}

// traceability: untraced - slice-local B13-04 (#661) reader hardening; no features.yaml row owns it (EX-661).
#[test]
fn directory_refuses_before_read_and_releases_descriptor() {
    let dir = Dir::new("dir");
    let outcome = run_child("directory", &dir.0, || {});
    assert_refused_without_waiting(&outcome, "directory");
}

// traceability: untraced - slice-local B13-04 (#661) reader hardening; no features.yaml row owns it (EX-661).
#[test]
fn ordinary_regular_symlink_and_empty_bytes_are_preserved() {
    let dir = Dir::new("regular");
    let file = dir.0.join("a.md");
    std::fs::write(&file, b"alpha\nbeta\n").unwrap();
    let link = dir.0.join("link.md");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    let empty = dir.0.join("empty.md");
    std::fs::write(&empty, b"").unwrap();
    assert_eq!(read_target_bounded(&file).unwrap(), b"alpha\nbeta\n");
    assert_eq!(read_target_bounded(&link).unwrap(), b"alpha\nbeta\n");
    assert_eq!(read_target_bounded(&empty).unwrap(), b"");
    let target = LspDefinitionTarget {
        uri: String::new(),
        start_line: 1,
        start_char: 0,
        end_line: 1,
        end_char: 4,
    };
    let lines = build_preview_lines(&read_target_bounded(&file).unwrap(), &target).unwrap();
    assert!(lines.iter().any(|l| l.contains("beta")), "{lines:?}");
}

// traceability: untraced - slice-local B13-04 (#661) reader hardening; no features.yaml row owns it (EX-661).
#[test]
fn exact_byte_limit_is_accepted_and_limit_plus_one_refuses_before_read() {
    let dir = Dir::new("limit");
    let cap = usize::try_from(MAX_LSP_PREVIEW_READ_BYTES).unwrap();
    let at = dir.0.join("at.bin");
    std::fs::write(&at, vec![b'a'; cap]).unwrap();
    assert_eq!(read_target_bounded(&at).unwrap().len(), cap);
    let over = dir.0.join("over.bin");
    std::fs::write(&over, vec![b'a'; cap + 1]).unwrap();
    let err = read_target_bounded(&over).unwrap_err();
    assert!(err.starts_with("size limit:"), "{err}");
    // The refusal happens at the metadata check, before the byte read runs.
    let read_ran = std::rc::Rc::new(std::cell::Cell::new(false));
    let flag = read_ran.clone();
    BEFORE_READ.with(|slot| *slot.borrow_mut() = Some(Box::new(move || flag.set(true))));
    let _ = read_target_bounded(&over);
    assert!(!read_ran.get(), "limit+1 reached the byte read");
    BEFORE_READ.with(|slot| slot.borrow_mut().take());
}

// traceability: untraced - slice-local B13-04 (#661) reader hardening; no features.yaml row owns it (EX-661).
#[test]
fn growth_after_metadata_is_refused_by_the_actual_byte_cap() {
    let dir = Dir::new("growth");
    let file = dir.0.join("grow.bin");
    std::fs::write(&file, b"small").unwrap();
    let cap = usize::try_from(MAX_LSP_PREVIEW_READ_BYTES).unwrap();
    let grow = file.clone();
    BEFORE_READ.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&grow)
                .unwrap();
            f.write_all(&vec![b'z'; cap]).unwrap();
        }));
    });
    let err = read_target_bounded(&file).unwrap_err();
    assert!(err.starts_with("size limit:"), "{err}");
}
