//! Real-repository witnesses for bounded HEAD baseline diagnostics.
#![cfg(unix)]
#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use editxr_core::git::{load_head_baseline, HeadBaselineOutcome};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

mod stub_writer {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../test-support/stub_writer.rs"
    ));
}

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Repo(PathBuf);
impl Repo {
    fn new() -> Self {
        let root = crate::test_tmp::temp_dir().join(format!(
            "editxr-hbd-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        // FHB3-03: pin the canonical path (macOS reaches /var through /private/var).
        let root = fs::canonicalize(&root).unwrap();
        let repo = Self(root);
        repo.git(&["init", "-b", "main"]);
        repo
    }
    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(&self.0)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            // FHB3-03: no detached auto-maintenance may write into .git after a command returns.
            .args([
                "-c",
                "maintenance.auto=false",
                "-c",
                "gc.auto=0",
                "-c",
                "core.fsmonitor=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }
    fn commit(&self) {
        self.git(&["add", "--all"]);
        self.git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-m",
            "fixture",
        ]);
    }
}
impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn reason(path: &Path) -> String {
    match load_head_baseline(path) {
        HeadBaselineOutcome::MetadataError { reason, .. } => reason,
        other => panic!("expected MetadataError, got {other:?}"),
    }
}
fn assert_safe(s: &str) {
    assert!(!s.is_empty());
    assert!(s.len() <= 200, "reason is {} bytes: {s:?}", s.len());
    assert!(!s.chars().any(|ch| ch.is_control() || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')), "unsafe reason: {s:?}");
}
fn long_prefix() -> String {
    format!("{}/{}/", "a".repeat(100), "b".repeat(100))
}

fn git_files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    fn visit(root: &Path, path: &Path, files: &mut Vec<(PathBuf, Vec<u8>)>) {
        for entry in fs::read_dir(path).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(root, &path, files);
            } else if path.is_file() {
                files.push((
                    path.strip_prefix(root).unwrap().to_owned(),
                    fs::read(path).unwrap(),
                ));
            }
        }
    }
    let mut files = Vec::new();
    visit(dir, dir, &mut files);
    files.sort();
    files
}

/// FHB3-01: name the added, removed and content-changed `.git` entries, so a failure shows which file changed.
/// Both listings come from `git_files`, which sorts by path, so directory order cannot matter.
fn assert_git_files_eq(before: &[(PathBuf, Vec<u8>)], after: &[(PathBuf, Vec<u8>)]) {
    let find = |v: &[(PathBuf, Vec<u8>)], p: &PathBuf| {
        v.iter().find(|(q, _)| q == p).map(|(_, b)| b.clone())
    };
    let removed: Vec<_> = before
        .iter()
        .map(|(p, _)| p)
        .filter(|p| find(after, p).is_none())
        .collect();
    let added: Vec<_> = after
        .iter()
        .map(|(p, _)| p)
        .filter(|p| find(before, p).is_none())
        .collect();
    let changed: Vec<_> = before
        .iter()
        .filter(|(p, b)| find(after, p).is_some_and(|c| &c != b))
        .map(|(p, _)| p)
        .collect();
    assert!(
        removed.is_empty() && added.is_empty() && changed.is_empty(),
        ".git changed: removed {removed:?} added {added:?} content-changed {changed:?}"
    );
}

#[cfg(unix)]
fn stub_probe(repo: &Repo, path: &Path, test: &str, mode: &str) {
    let real_git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .filter(|p| p.is_absolute())
        .map(|p| p.join("git"))
        .find(|p| p.is_file())
        .unwrap();
    let bin = repo.0.join("stub-bin");
    fs::create_dir_all(&bin).unwrap();
    let stub = bin.join("git");
    let noisy = format!("fatal: \u{202e}\u{0007}{}", "x".repeat(240));
    let script = format!("#!/bin/sh\ncase \" $* \" in\n  *\" cat-file -s \"*) case \"$HBD_TEST_MODE\" in long-size) printf '%s' '{noisy}' >&2; exit 1;; 199|200|201) printf '%s' \"$HBD_TEST_TEXT\" >&2; exit 1;; empty-size) exit 1;; esac;;\n  *\" cat-file blob \"*) [ \"$HBD_TEST_MODE\" = empty-blob ] && exit 1;;\nesac\nexec '{}' \"$@\"\n", real_git.display());
    stub_writer::write_executable_stub(&stub, script).unwrap();
    let path_env = std::env::join_paths(
        std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env("PATH", path_env)
        .env("HBD_TEST_MODE", mode)
        .env("HBD_TEST_TEXT", "x".repeat(mode.parse().unwrap_or(0)))
        .env("HBD_TEST_PATH", path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stub {mode} failed: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

// Run each case in a subprocess so its fixture PATH and stderr never affect
// concurrent tests or the user's Git configuration.
fn escaped_gap_case(test: &str, input: &str, expected: &str) {
    if let Some(path) = std::env::var_os("R1204B_PATH") {
        assert_eq!(reason(Path::new(&path)), expected);
        return;
    }
    let repo = Repo::new();
    let path = repo.0.join("doc.md");
    fs::write(&path, "fixture\n").unwrap();
    repo.commit();
    let real_git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .filter(|p| p.is_absolute())
        .map(|p| p.join("git"))
        .find(|p| p.is_file())
        .unwrap();
    let bin = repo.0.join("stub-bin");
    fs::create_dir_all(&bin).unwrap();
    let script = format!(
        "#!/bin/sh\ncase \" $* \" in *\" cat-file -s \"*) printf '%s' \"$R1204B_STDERR\" >&2; exit 1;; esac\nexec '{}' \"$@\"\n",
        real_git.display()
    );
    stub_writer::write_executable_stub(&bin.join("git"), script).unwrap();
    let path_env = std::env::join_paths(
        std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env("PATH", path_env)
        .env("R1204B_PATH", path)
        .env("R1204B_STDERR", input)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

// traceability: untraced - R1204B-01 C1 diagnostic escaping (#662)
// mutant: classify only ASCII controls as controls.
#[test]
fn r1204b_01_c1_control_is_escaped() {
    escaped_gap_case(
        "r1204b_01_c1_control_is_escaped",
        "before\u{85}after",
        "before\\u{85}after",
    );
}

// traceability: untraced - R1204B-02 trim stderr before escaping (#662)
// mutant: escape untrimmed stderr.
#[test]
fn r1204b_02_trim_precedes_escaping() {
    escaped_gap_case(
        "r1204b_02_trim_precedes_escaping",
        "\n\n fatal: x \n",
        "fatal: x",
    );
}

// traceability: untraced - R1204B-03 stop on the first oversized escaped unit (#662)
// mutant: continue after an escaped unit exceeds the byte ceiling.
#[test]
fn r1204b_03_overflow_stops_before_later_characters() {
    let prefix = "x".repeat(195);
    escaped_gap_case(
        "r1204b_03_overflow_stops_before_later_characters",
        &format!("{prefix}\u{202e}yyyy"),
        &prefix,
    );
}

// traceability: untraced - HBD-01 non-blob HEAD failure diagnostics (#662)
#[test]
fn hbd_01_non_blob_tree_at_head_path_escapes_controls_and_bidi_in_metadata_error() {
    for prefix in [String::new(), long_prefix()] {
        let repo = Repo::new();
        let relative = format!("{prefix}sub\u{202e}\u{0007}dir");
        let path = repo.0.join(&relative);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("nested.txt"), "tracked\n").unwrap();
        repo.commit();
        fs::remove_dir_all(&path).unwrap();
        fs::write(&path, "working file\n").unwrap();
        let message = reason(&path);
        assert_safe(&message);
        if prefix.is_empty() {
            assert!(message.contains("\\u{202e}"), "{message:?}");
        }
    }
}

// traceability: untraced - HBD-01 missing local blob and bounded stderr (#662)
#[test]
fn hbd_02_missing_corrupt_blob_with_long_path_caps_reason_at_200_bytes() {
    if let Ok(mode) = std::env::var("HBD_TEST_MODE") {
        let message = reason(Path::new(&std::env::var_os("HBD_TEST_PATH").unwrap()));
        assert_safe(&message);
        if let Ok(len) = mode.parse::<usize>() {
            assert_eq!(message, "x".repeat(len.min(200)));
            return;
        }
        assert!(message.contains("\\u{202e}"), "{message:?}");
        assert!(message.contains("\\u{7}"), "{message:?}");
        return;
    }
    let repo = Repo::new();
    let relative = format!("{}missing\u{202e}\u{0007}.txt", long_prefix());
    let path = repo.0.join(&relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "unique blob for hbd 02\n").unwrap();
    repo.commit();
    let oid = repo.git(&["rev-parse", &format!("HEAD:{relative}")]);
    fs::remove_file(repo.0.join(".git/objects").join(&oid[..2]).join(&oid[2..])).unwrap();
    let message = reason(&path);
    assert_safe(&message);
    assert!(message.contains("fatal:"), "{message:?}");
    #[cfg(unix)]
    stub_probe(
        &repo,
        &path,
        "hbd_02_missing_corrupt_blob_with_long_path_caps_reason_at_200_bytes",
        "long-size",
    );
    for len in [199, 200, 201] {
        stub_probe(
            &repo,
            &path,
            "hbd_02_missing_corrupt_blob_with_long_path_caps_reason_at_200_bytes",
            &len.to_string(),
        );
    }
}

// traceability: untraced - HBD-03 retained baseline states (#662)
#[test]
fn hbd_03_bound_untracked_unborn_and_include_controls_unchanged() {
    if std::env::var_os("HBD_TEST_MODE").is_some() {
        let message = reason(Path::new(&std::env::var_os("HBD_TEST_PATH").unwrap()));
        assert_eq!(message, "local git object unavailable");
        return;
    }
    let repo = Repo::new();
    let path = repo.0.join("doc.md");
    fs::write(&path, "committed\n").unwrap();
    let unborn_git = git_files(&repo.0.join(".git"));
    assert!(matches!(
        load_head_baseline(&path),
        HeadBaselineOutcome::UnbornHead { .. }
    ));
    assert_git_files_eq(&git_files(&repo.0.join(".git")), &unborn_git);
    repo.commit();
    fs::write(&path, "working\n").unwrap();
    let committed_git = git_files(&repo.0.join(".git"));
    assert!(
        matches!(load_head_baseline(&path), HeadBaselineOutcome::Bound(b) if b.content == "committed\n")
    );
    let untracked = repo.0.join("untracked.md");
    fs::write(&untracked, "new\n").unwrap();
    assert!(matches!(
        load_head_baseline(&untracked),
        HeadBaselineOutcome::Untracked { .. }
    ));
    #[cfg(unix)]
    for mode in ["empty-size", "empty-blob"] {
        stub_probe(
            &repo,
            &path,
            "hbd_03_bound_untracked_unborn_and_include_controls_unchanged",
            mode,
        );
    }
    assert_git_files_eq(&git_files(&repo.0.join(".git")), &committed_git);
}

// traceability: untraced - HBD-04 listing helper is order independent and its diagnostic names entries (#662)
#[test]
fn hbd_04_git_files_ignores_creation_order_and_the_diagnostic_names_entries() {
    let root = fs::canonicalize(crate::test_tmp::temp_dir())
        .unwrap()
        .join(format!(
            "editxr-hbd04-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
    let names = ["a", "b", "objects/c", "objects/d", "z"];
    let build = |dir: &Path, order: Vec<&str>| {
        for n in order {
            let f = dir.join(n);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, n).unwrap();
        }
    };
    let (one, two) = (root.join("one"), root.join("two"));
    build(&one, names.to_vec());
    build(&two, names.iter().rev().copied().collect());
    assert_eq!(git_files(&one), git_files(&two));
    let before = git_files(&one);
    fs::write(one.join("a"), "changed").unwrap();
    fs::remove_file(one.join("z")).unwrap();
    fs::write(one.join("new"), "n").unwrap();
    let after = git_files(&one);
    let panic = std::panic::catch_unwind(|| assert_git_files_eq(&before, &after)).unwrap_err();
    let message = panic.downcast_ref::<String>().cloned().unwrap_or_default();
    assert!(message.contains("removed [\"z\"]"), "{message}");
    assert!(message.contains("added [\"new\"]"), "{message}");
    assert!(message.contains("content-changed [\"a\"]"), "{message}");
    let _ = fs::remove_dir_all(&root);
}
