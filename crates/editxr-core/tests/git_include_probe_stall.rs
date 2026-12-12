//! GIT-DIAG1: a stall inside the include probe reports the stall timeout, not "repository config includes".
//! The binary runs in its own process so a stub `git` can be put first on `PATH` before the first spawn.
#![cfg(unix)]

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use editxr_core::git::{load_head_baseline_within, HeadBaselineOutcome, GIT_READ_TIMED_OUT};

mod stub_writer {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../test-support/stub_writer.rs"
    ));
}

// traceability: untraced - GIT-DIAG1 GD1-01 GD1-03 reproduction of the E-2 Linux CI failure without CI
// mutant: map a TimedOut include probe back to the "repository config includes" reason.
#[test]
fn gd1_stalled_include_probe_reports_the_stall_timeout_and_refuses() {
    let real_git = std::env::var_os("PATH")
        .and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|dir| dir.join("git"))
                .find(|candidate| candidate.is_file())
        })
        .expect("git on PATH");
    let root = crate::test_tmp::temp_dir().join(format!("editxr-gd1-stall-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let bin = root.join("bin");
    let repo = root.join("repo");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&repo).unwrap();
    // The stub stalls only the include probe (`config ... --get-regexp`); every other git call is real.
    let stub = bin.join("git");
    stub_writer::write_executable_stub(
        &stub,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = \"--get-regexp\" ] && exec /bin/sleep 30; done\nexec {} \"$@\"\n",
            real_git.display()
        ),
    )
    .unwrap();
    let run = |args: &[&str]| {
        assert!(Command::new(&real_git)
            .current_dir(&repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .status()
            .unwrap()
            .success());
    };
    run(&["init", "-b", "main"]);
    fs::write(repo.join("doc.md"), "alpha\n").unwrap();
    run(&["add", "doc.md"]);
    run(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.invalid",
        "commit",
        "-m",
        "initial",
    ]);

    let path = PathBuf::from(&bin);
    std::env::set_var("PATH", path);
    let started = Instant::now();
    let outcome = load_head_baseline_within(&repo.join("doc.md"), Duration::from_millis(300));
    let elapsed = started.elapsed();
    let _ = fs::remove_dir_all(&root);
    assert!(elapsed < Duration::from_secs(120), "waited {elapsed:?}");
    assert!(
        matches!(&outcome, HeadBaselineOutcome::MetadataError { reason, .. } if reason.starts_with(GIT_READ_TIMED_OUT)),
        "a stalled include probe must report the stall timeout, got {outcome:?}"
    );
}
