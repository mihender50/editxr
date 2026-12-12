//! TMPDIR-CLEAN1 (#253): the per-run test temp root.
//!
//! Each case re-runs this test binary as a child with `TMPDIR` pointed at an
//! empty sandbox, so the child's root is made and (or not) removed where the
//! parent can look at it.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use crate::test_tmp;

const CHILD_OUT: &str = "EDITXR_TEST_TMP_CHILD_OUT";
const CHILD_FAIL: &str = "EDITXR_TEST_TMP_CHILD_FAIL";
const KEEP_VAR: &str = "EDITXR_KEEP_TEST_TMP";

/// Does nothing unless a parent test runs it as a child. As a child it makes a
/// test dir, tells the parent where the root is, and optionally fails.
// traceability: untraced - TMPDIR-CLEAN1 (#253) test-support helper; manifest is protected and outside Touches.
#[test]
fn child_probe() {
    let Some(out) = std::env::var_os(CHILD_OUT) else {
        return;
    };
    let dir = test_tmp::temp_dir().join("probe-dir");
    std::fs::create_dir_all(&dir).expect("probe dir");
    std::fs::write(dir.join("file"), b"left behind unless reaped").expect("probe file");
    let root = dir.parent().expect("root").to_path_buf();
    std::fs::write(out, root.to_string_lossy().as_bytes()).expect("report root");
    assert!(
        std::env::var_os(CHILD_FAIL).is_none(),
        "child asked to fail"
    );
}

struct Child {
    output: Output,
    root: PathBuf,
    sandbox: PathBuf,
}

fn run_child(tag: &str, env: &[(&str, &str)]) -> Child {
    let base = test_tmp::temp_dir();
    let sandbox = base.join(format!("{tag}-sandbox"));
    let out = base.join(format!("{tag}-out"));
    std::fs::create_dir_all(&sandbox).expect("sandbox");
    let mut command = Command::new(std::env::current_exe().expect("test exe"));
    command
        .args(["--exact", "test_tmp_tests::child_probe", "--test-threads=1"])
        .env("TMPDIR", &sandbox)
        .env(CHILD_OUT, &out)
        .env_remove(KEEP_VAR)
        .env_remove(CHILD_FAIL);
    for (key, value) in env {
        command.env(key, value);
    }
    let output = command.output().expect("run child");
    let root = PathBuf::from(std::fs::read_to_string(&out).expect("child reported its root"));
    Child {
        output,
        root,
        sandbox,
    }
}

fn wait_until_gone(path: &Path) -> bool {
    let deadline = Instant::now() + Duration::from_secs(15);
    while path.exists() {
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

fn entries(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .expect("read sandbox")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect()
}

// traceability: untraced - TMPDIR-CLEAN1 (#253) test-support helper; manifest is protected and outside Touches.
#[test]
fn tc1_01_the_root_is_one_dir_inside_tmpdir() {
    let child = run_child("tc101", &[]);
    assert!(child.output.status.success());
    assert_eq!(child.root.parent(), Some(child.sandbox.as_path()));
    assert!(wait_until_gone(&child.root));
}

// traceability: untraced - TMPDIR-CLEAN1 (#253) test-support helper; manifest is protected and outside Touches.
#[test]
fn tc1_02_a_passing_run_leaves_tmpdir_empty() {
    let child = run_child("tc102", &[]);
    assert!(child.output.status.success());
    assert!(
        wait_until_gone(&child.root),
        "root {} still exists",
        child.root.display()
    );
    assert_eq!(entries(&child.sandbox), Vec::<String>::new());
}

// traceability: untraced - TMPDIR-CLEAN1 (#253) test-support helper; manifest is protected and outside Touches.
#[test]
fn tc1_02_a_failing_run_leaves_tmpdir_empty() {
    let child = run_child("tc102f", &[(CHILD_FAIL, "1")]);
    assert!(!child.output.status.success(), "the child must fail");
    assert!(
        wait_until_gone(&child.root),
        "root {} still exists",
        child.root.display()
    );
    assert_eq!(entries(&child.sandbox), Vec::<String>::new());
}

// traceability: untraced - TMPDIR-CLEAN1 (#253) test-support helper; manifest is protected and outside Touches.
#[test]
fn tc1_03_keep_flag_keeps_the_root_and_prints_its_path() {
    let child = run_child("tc103", &[(KEEP_VAR, "1")]);
    assert!(child.output.status.success());
    std::thread::sleep(Duration::from_millis(1500));
    let kept = child.root.join("probe-dir").join("file").is_file();
    let printed = String::from_utf8_lossy(&child.output.stderr).into_owned();
    let _ = std::fs::remove_dir_all(&child.root);
    assert!(kept, "root {} was removed", child.root.display());
    assert!(
        printed.contains(&child.root.to_string_lossy().into_owned()),
        "stderr did not print the root: {printed}"
    );
}

// traceability: untraced - TMPDIR-CLEAN1 (#253) test-support helper; manifest is protected and outside Touches.
#[test]
fn keep_flag_other_than_one_does_not_keep_the_root() {
    let child = run_child("tc103z", &[(KEEP_VAR, "0")]);
    assert!(child.output.status.success());
    assert!(wait_until_gone(&child.root));
}
