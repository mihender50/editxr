//! WINDOWS-COMMENT1 (#1326): the job-control comment in `crates/editxr-app/Cargo.toml` shall not claim a Windows CI leg.
//!
//! The Windows leg of `ci.yml` is paused and pull requests run Ubuntu only, and `README.md` already says Windows is not
//! built or tested in CI. R1 and R2 pin the comment's wording; R3 pins that the edit stayed comment-only by comparing the
//! non-comment lines of the file with the hash recorded from main c2c39877 before the edit.
//!
//! mutant: restoring "the Windows leg of CI is its positive control" in the comment fails R1 and R2.
//! mutant: dropping `cfg(unix)` from the comment fails R2.
//! mutant: changing any dependency, version or feature line of the manifest fails R3.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonicalize workspace root")
}

fn read(rel: &str) -> String {
    fs::read_to_string(workspace_root().join(rel))
        .unwrap_or_else(|e| panic!("{rel} must exist and be UTF-8 text: {e}"))
}

/// The manifest's comment lines (first non-space character `#`), without the `#`, one line per line.
fn comment_text(manifest: &str) -> String {
    manifest
        .lines()
        .filter_map(|l| l.trim_start().strip_prefix('#'))
        .map(str::trim)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The non-comment lines of the manifest joined with a newline: every line whose first non-space character is not `#`.
fn non_comment_lines(manifest: &str) -> String {
    manifest
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n")
}

/// FNV-1a, 64 bit: a change detector for the recorded text, not a security hash.
fn fnv1a_64(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// FNV-1a 64 of the manifest's non-comment lines on main c2c39877, before this edit.
const NON_COMMENT_HASH_ON_MAIN: u64 = 0xe0a4_1e06_06a7_aced;
const NON_COMMENT_LINES_ON_MAIN: usize = 45;

// R1: the comment no longer claims a Windows CI leg.
// mutant: restoring "the Windows leg of CI is its positive control" in crates/editxr-app/Cargo.toml.
// traceability: untraced - WINDOWS-COMMENT1-R1 (#1326) comment wording; no manifest row changed.
#[test]
fn the_manifest_comment_does_not_claim_a_windows_ci_leg() {
    let manifest = read("crates/editxr-app/Cargo.toml");
    assert!(
        !manifest.contains("Windows leg of CI"),
        "the manifest comment still says there is a Windows leg of CI"
    );
    assert!(
        !comment_text(&manifest).contains("positive control"),
        "the manifest comment still calls a CI leg a positive control"
    );
}

// R2: the comment still says the wiring is cfg(unix) and says Windows is not built in CI, as README.md does.
// mutant: dropping `cfg(unix)` or the Windows sentence from the comment.
// traceability: untraced - WINDOWS-COMMENT1-R2 (#1326) comment wording; no manifest row changed.
#[test]
fn the_manifest_comment_says_cfg_unix_and_that_windows_is_not_built_in_ci() {
    let manifest = read("crates/editxr-app/Cargo.toml");
    let comment = comment_text(&manifest);
    assert!(
        comment.contains("cfg(unix)"),
        "the job-control comment must say the wiring is cfg(unix)"
    );
    assert!(
        comment.contains("Windows is not built in CI"),
        "the job-control comment must say Windows is not built in CI"
    );
    let readme = read("README.md");
    assert!(
        readme.contains("Windows is not built or tested in CI"),
        "README.md is the statement the comment must agree with"
    );
}

// R3: the edit is comment-only: the non-comment lines are the ones recorded from main, and Cargo.lock is not part of it.
// mutant: changing a dependency, version, feature or section line of crates/editxr-app/Cargo.toml.
// traceability: untraced - WINDOWS-COMMENT1-R3 (#1326) comment-only edit; no manifest row changed.
#[test]
fn the_manifest_edit_is_comment_only() {
    let manifest = read("crates/editxr-app/Cargo.toml");
    let body = non_comment_lines(&manifest);
    assert_eq!(
        body.lines().count(),
        NON_COMMENT_LINES_ON_MAIN,
        "the number of non-comment lines changed"
    );
    assert_eq!(
        fnv1a_64(&body),
        NON_COMMENT_HASH_ON_MAIN,
        "a non-comment line of crates/editxr-app/Cargo.toml changed"
    );
}
